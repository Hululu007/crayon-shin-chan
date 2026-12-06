// Translated from installed MiSou (archive SHA-256
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f).
// The installed class owns discovery only and inherits WangPan detail/player.
use super::*;

pub(super) const DEFAULT_ROOT: &str = "http://gesoso.fun/";
const ROOTS: [&str; 5] = [
    DEFAULT_ROOT,
    "http://www.gesoso.fun/",
    "http://www.misoso.shop/",
    "http://misoso.shop/",
    "https://www.misopan.fun/",
];
const MAX_FIELD: usize = 8192;
const MAX_ITEMS: usize = 20_000;

pub(super) struct MiSou {
    roots: Vec<Url>,
    active: Mutex<usize>,
    cloud: Arc<dyn SourceAdapter>,
}
impl MiSou {
    pub fn new(site: &Value, cloud: Arc<dyn SourceAdapter>) -> Result<Self> {
        let roots = if site["native"]["baseUrl"].is_null() {
            ROOTS
                .iter()
                .map(|root| base_url(&json!({}), "baseUrl", root))
                .collect::<Result<Vec<_>>>()?
        } else {
            vec![base_url(site, "baseUrl", DEFAULT_ROOT)?]
        };
        Ok(Self {
            roots,
            active: Mutex::new(0),
            cloud,
        })
    }
    fn field(value: &Value, key: &str) -> Result<String> {
        let raw = match value.get(key) {
            Some(Value::String(raw)) => raw.clone(),
            None | Some(Value::Null) => String::new(),
            _ => bail!("MiSou 字段 {key} 必须为字符串"),
        };
        anyhow::ensure!(
            raw.len() <= MAX_FIELD && !raw.chars().any(char::is_control),
            "MiSou 字段无效或超过预算"
        );
        Ok(raw)
    }
    async fn query(
        &self,
        keyword: &str,
        page: usize,
        request: &mut Request<'_>,
    ) -> Result<Vec<Value>> {
        anyhow::ensure!(
            keyword.len() <= MAX_FIELD && !keyword.chars().any(char::is_control),
            "MiSou 关键词无效或超过预算"
        );
        let active = *self.active.lock().await;
        let mut received = None;
        for offset in 0..self.roots.len() {
            anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
            let index = (active + offset) % self.roots.len();
            let root = &self.roots[index];
            let mut address = root.join("api/disks")?;
            address
                .query_pairs_mut()
                .append_pair("page", &page.to_string());
            if !keyword.is_empty() {
                address.query_pairs_mut().append_pair("keyword", keyword);
            }
            let saved = std::mem::replace(&mut request.headers, json!({}));
            let origin = std::mem::replace(&mut request.header_origin, address.origin());
            let response = request.text(address, &json!({})).await;
            request.headers = saved;
            request.header_origin = origin;
            if let Ok(response) = response {
                received = Some((index, response));
                break;
            }
        }
        let (index, response) = received.context("MiSou 候选站点在请求预算内均不可用")?;
        let value: Value =
            serde_json::from_str(&response).context("MiSou 返回的内容不是合法JSON")?;
        let rows = value["list"].as_array().context("MiSou list 必须为数组")?;
        anyhow::ensure!(rows.len() <= MAX_ITEMS, "MiSou 列表超过预算");
        let root = &self.roots[index];
        let mut output = Vec::new();
        for row in rows {
            anyhow::ensure!(row.is_object(), "MiSou 列表项必须为对象");
            let id = Self::field(row, "vod_id")?;
            let name = Self::field(row, "vod_name")?;
            anyhow::ensure!(
                !id.is_empty() && !name.is_empty(),
                "MiSou 列表项缺少标识或标题"
            );
            let mut image = Self::field(row, "vod_pic")?;
            if !image.is_empty() {
                let url = root.join(&image).context("MiSou 图片地址无效")?;
                validate_url(&url)?;
                image = url.to_string();
            }
            output.push(json!({"vod_id":id,"vod_name":name,"vod_pic":image,"vod_remarks":Self::field(row,"vod_remarks")?}));
        }
        *self.active.lock().await = index;
        Ok(output)
    }
}
impl SourceAdapter for MiSou {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" => Ok(
                    json!({"class":[{"type_id":"1","type_name":"所有"}],"list":self.query("",1,request).await?}),
                ),
                "category" => Ok(json!({"list":self.query("",page(params)?,request).await?})),
                "search" => {
                    anyhow::ensure!(page(params)? == 1, "MiSou 已安装搜索协议固定为第1页");
                    let key = params["key"].as_str().context("MiSou 搜索需要key字符串")?;
                    Ok(json!({"list":self.query(key,1,request).await?}))
                }
                "detail" | "player" | "media" => self.cloud.call(method, params, request).await,
                _ => bail!("MiSou 没有{method}的已安装协议实现"),
            }
        })
    }
}
