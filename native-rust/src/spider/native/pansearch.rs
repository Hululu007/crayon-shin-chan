// PanSearch inherits Ali detail/player; the installed class owns search only.
use super::*;
use crate::storage::Store;
use regex::Regex;
use scraper::{Html, Selector};
use std::sync::LazyLock;
pub(super) const DEFAULT_ROOT: &str = "https://www.pansearch.me/";
const MAX_ITEMS: usize = 20_000;
const MAX_FIELD: usize = 8192;
pub(super) struct PanSearch {
    root: Url,
    ali: ali::Ali,
}
impl PanSearch {
    pub fn new(site: &Value, store: Arc<Store>) -> Result<Self> {
        let mut root = base_url(site, "baseUrl", DEFAULT_ROOT)?;
        if root.query().is_some() || root.fragment().is_some() {
            bail!("PanSearch 根地址不能含查询或片段");
        }
        if !root.path().ends_with('/') {
            root.set_path(&format!("{}/", root.path()));
        }
        let mut ali_site = site.clone();
        if ali_site.get("native").is_none_or(Value::is_null) {
            ali_site["native"] = json!({});
        }
        let native = ali_site["native"]
            .as_object_mut()
            .context("PanSearch native 配置必须为对象")?;
        for (from, to) in [
            ("aliBaseUrl", "baseUrl"),
            ("aliAuthBaseUrl", "authBaseUrl"),
            ("aliOpenBaseUrl", "openBaseUrl"),
            ("aliUserBaseUrl", "userBaseUrl"),
        ] {
            if let Some(value) = native.remove(from) {
                native.insert(to.to_owned(), value);
            } else {
                native.remove(to);
            }
        }
        Ok(Self {
            root,
            ali: ali::Ali::new(&ali_site, store)?,
        })
    }
    async fn get(&self, address: Url, data: bool, request: &mut Request<'_>) -> Result<String> {
        let saved = std::mem::replace(&mut request.headers, json!({}));
        let origin = std::mem::replace(&mut request.header_origin, address.origin());
        let mut headers = json!({"User-Agent":ali::UA});
        if data {
            headers["x-nextjs-data"] = json!("1");
            headers["referer"] = json!(self.root.as_str());
        }
        let result = request.text(address, &headers).await;
        request.headers = saved;
        request.header_origin = origin;
        result
    }
    async fn search(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        if page(params)? != 1 {
            bail!("PanSearch 已安装搜索协议没有分页");
        }
        let keyword = params["key"]
            .as_str()
            .context("PanSearch 搜索需要 key 字符串")?;
        if keyword.len() > MAX_FIELD {
            bail!("PanSearch 关键词超过预算");
        }
        let html = self.get(self.root.clone(), false, request).await?;
        let build = {
            let page = Html::parse_document(&html);
            let selector =
                Selector::parse("script[id=__NEXT_DATA__]").expect("constant Next selector");
            let script = page
                .select(&selector)
                .next()
                .context("PanSearch 缺少 __NEXT_DATA__")?;
            let data: Value = serde_json::from_str(&script.inner_html())
                .context("PanSearch 首页 Next 数据不是 JSON")?;
            ali::field(&data, "buildId")?
        };
        if build.is_empty()
            || build.len() > 256
            || !build
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            bail!("PanSearch buildId 无效");
        }
        let mut address = self.root.join(&format!("_next/data/{build}/search.json"))?;
        address
            .query_pairs_mut()
            .append_pair("keyword", keyword)
            .append_pair("pan", "aliyundrive");
        let raw = self.get(address, true, request).await?;
        let data: Value = serde_json::from_str(&raw).context("PanSearch 搜索接口不是 JSON")?;
        let rows = data["pageProps"]["data"]["data"]
            .as_array()
            .context("PanSearch 搜索 data 必须为数组")?;
        if rows.len() > MAX_ITEMS {
            bail!("PanSearch 搜索数量超过预算");
        }
        static TAG: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"</?[^>]+>").expect("constant PanSearch tag regex"));
        let link = Selector::parse("a").expect("constant anchor selector");
        let mut list = Vec::new();
        for row in rows {
            if !row.is_object() {
                bail!("PanSearch 结果项必须为对象");
            }
            let content = ali::field(row, "content")?;
            let title = TAG
                .replace_all(content.split('\n').next().unwrap_or_default(), "")
                .into_owned();
            let fragment = Html::parse_fragment(&content);
            let id = fragment
                .select(&link)
                .next()
                .and_then(|a| a.value().attr("href"))
                .unwrap_or_default();
            if id.len() > MAX_FIELD {
                bail!("PanSearch 分享地址超过预算");
            }
            list.push(json!({"vod_id":id,"vod_name":title,"vod_pic":ali::field(row,"image")?,"vod_remarks":ali::field(row,"time")?}));
        }
        Ok(json!({"list":list,"parse":0,"jx":0}))
    }
}
impl SourceAdapter for PanSearch {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "search" => self.search(params, request).await,
                "detail" | "player" | "media" => self.ali.call(method, params, request).await,
                _ => bail!("PanSearch 没有 {method} 的已安装协议实现"),
            }
        })
    }
}
