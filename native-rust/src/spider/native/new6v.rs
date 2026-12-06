// Exact com.github.catvod.spider.New6v, XYQ.jar SHA-256:
// ace8cb39979597eaa8121b540994a31d9b78ebe965613d13dad6a3da07003137.
// The class enumerates downloads; its parse flags do not implement their transport.
use super::*;
use scraper::{ElementRef, Html, Selector};
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/94.0.4606.54 Safari/537.36";
const MAX_RESPONSE: usize = 2 * 1024 * 1024;
const MAX_ITEMS: usize = 2048;
const MAX_FIELD: usize = 8192;
const MAX_MEDIA: usize = 16 * 1024;
const MAX_KEY: usize = 2048;
fn bounded(raw: &str, max: usize) -> Result<&str> {
    anyhow::ensure!(
        raw.len() <= max && !raw.chars().any(char::is_control),
        "New6v 字段超过预算或含控制字符"
    );
    Ok(raw)
}
fn address_field(raw: &str, max: usize) -> Result<&str> {
    bounded(raw, max)?;
    anyhow::ensure!(
        !raw.is_empty() && raw.trim() == raw && !raw.contains('\\'),
        "New6v 地址为空或格式无效"
    );
    Ok(raw)
}
pub(super) fn configured_root(site: &Value) -> Result<String> {
    // The exact class has no default host: init stores only a nonempty ext.
    let value = site["native"].get("baseUrl").unwrap_or(&site["ext"]);
    let raw = value
        .as_str()
        .context("New6v 需要 ext 根地址或 native.baseUrl")?;
    address_field(raw, MAX_FIELD)?;
    Ok(base_url(&json!({}), "baseUrl", raw)?.to_string())
}
fn page_value(params: &Value) -> Result<String> {
    let value = match params.get("pg").or_else(|| params.get("page")) {
        None => "1".into(),
        Some(Value::String(value)) => value.clone(),
        Some(Value::Number(value)) => value.to_string(),
        _ => bail!("New6v 分页必须为正整数"),
    };
    anyhow::ensure!(
        !value.is_empty() && value.len() <= 6 && value.bytes().all(|b| b.is_ascii_digit()),
        "New6v 分页无效"
    );
    anyhow::ensure!(
        (1..=100_000).contains(&value.parse::<usize>()?),
        "New6v 分页超过预算"
    );
    Ok(value)
}
fn filter_value(params: &Value) -> Result<bool> {
    match params.get("filter") {
        None => Ok(true),
        Some(value) => value.as_bool().context("New6v filter 必须为布尔值"),
    }
}
fn decode_form(raw: &str) -> Result<String> {
    bounded(raw, MAX_MEDIA)?;
    let mut result = Vec::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                let pair = bytes
                    .get(index + 1..index + 3)
                    .context("New6v 百分号编码不完整")?;
                let hi = (pair[0] as char)
                    .to_digit(16)
                    .context("New6v 百分号编码无效")?;
                let lo = (pair[1] as char)
                    .to_digit(16)
                    .context("New6v 百分号编码无效")?;
                result.push((hi * 16 + lo) as u8);
                index += 3;
            }
            b'+' => {
                result.push(b' ');
                index += 1;
            }
            byte => {
                result.push(byte);
                index += 1;
            }
        }
    }
    let result = String::from_utf8(result).context("New6v URL 解码不是 UTF-8")?;
    bounded(&result, MAX_MEDIA)?;
    Ok(result)
}
fn playback_address(raw: &str) -> Result<()> {
    address_field(raw, MAX_MEDIA)?;
    anyhow::ensure!(!raw.contains(['#', '$']), "New6v 播放地址含剧集分隔符");
    if let Some(file) = raw.strip_prefix("ed2k://|file|") {
        let parts = file.split('|').collect::<Vec<_>>();
        anyhow::ensure!(
            (4..=32).contains(&parts.len())
                && !parts[0].is_empty()
                && parts[1].parse::<u64>().is_ok()
                && parts[2].len() == 32
                && parts[2].bytes().all(|b| b.is_ascii_hexdigit())
                && parts.last() == Some(&"/"),
            "New6v ed2k 文件标识无效"
        );
        decode_form(raw)?;
    } else {
        let url = Url::parse(raw).context("New6v 播放地址无效")?;
        match url.scheme() {
            "http" | "https" => validate_url(&url)?,
            "magnet" => {
                anyhow::ensure!(
                    raw.starts_with("magnet:?")
                        && url.query_pairs().any(|(k, v)| k == "xt" && !v.is_empty()),
                    "New6v magnet 缺少资源标识"
                );
                decode_form(raw)?;
            }
            "tvbox" => anyhow::ensure!(
                url.username().is_empty()
                    && url.password().is_none()
                    && url.fragment().is_none()
                    && (url.host_str().is_some() || !url.path().is_empty()),
                "New6v tvbox 标识无效"
            ),
            _ => bail!("New6v 未在精确源中验证此播放协议"),
        }
    }
    Ok(())
}
fn selector(css: &str) -> Selector {
    Selector::parse(css).expect("constant New6v selector")
}
fn node_text(node: ElementRef<'_>) -> Result<String> {
    let value = node
        .text()
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    bounded(&value, MAX_FIELD)?;
    Ok(value)
}
fn text_at(node: ElementRef<'_>, css: &str) -> Result<String> {
    let value = node
        .select(&selector(css))
        .map(node_text)
        .collect::<Result<Vec<_>>>()?
        .join(" ");
    bounded(&value, MAX_FIELD)?;
    Ok(value)
}
fn attribute<'a>(node: ElementRef<'a>, css: &str, name: &str) -> &'a str {
    node.select(&selector(css))
        .find_map(|node| node.value().attr(name))
        .unwrap_or_default()
}
fn film_name(raw: String) -> String {
    if raw.contains('》')
        && let Some(index) = raw.find('《')
    {
        return raw[index..].into();
    }
    raw
}

pub(super) struct New6v {
    root: Url,
}
impl New6v {
    pub fn new(site: &Value) -> Result<Self> {
        Ok(Self {
            root: Url::parse(&configured_root(site)?)?,
        })
    }
    fn address(&self, raw: &str) -> Result<Url> {
        address_field(raw, MAX_FIELD)?;
        let url = self.root.join(raw).context("New6v 源地址无效")?;
        validate_url(&url)?;
        anyhow::ensure!(
            url.origin() == self.root.origin() && url.path().starts_with(self.root.path()),
            "New6v 目录详情必须在配置源同源路径内"
        );
        Ok(url)
    }
    fn picture(&self, raw: &str) -> Result<String> {
        bounded(raw, MAX_FIELD)?;
        if !raw.is_empty() {
            address_field(raw, MAX_FIELD)?;
            anyhow::ensure!(!raw.contains("@Headers="), "New6v 图片不能注入请求头");
            validate_url(&self.root.join(raw)?)?;
        }
        Ok(format!("{raw}@Headers={}", json!({"User-Agent":UA})))
    }
    async fn fetch(
        &self,
        url: Url,
        form: Option<Vec<(&str, String)>>,
        request: &mut Request<'_>,
    ) -> Result<Html> {
        let body = form.map(|pairs| {
            let mut encoded = url::form_urlencoded::Serializer::new(String::new());
            for (k, v) in pairs {
                encoded.append_pair(k, &v);
            }
            (
                encoded.finish().into_bytes(),
                "application/x-www-form-urlencoded",
            )
        });
        let inherited = std::mem::replace(&mut request.headers, json!({}));
        let origin = std::mem::replace(&mut request.header_origin, self.root.origin());
        let result = request
            .send_bytes(
                url,
                &json!({"User-Agent":UA,"Referer":self.root.as_str()}),
                if body.is_some() {
                    reqwest::Method::POST
                } else {
                    reqwest::Method::GET
                },
                body,
                MAX_RESPONSE,
            )
            .await;
        request.headers = inherited;
        request.header_origin = origin;
        let (bytes, _) = result?;
        let raw = std::str::from_utf8(&bytes).context("New6v 页面不是 UTF-8")?;
        let doc = Html::parse_document(raw);
        let title = text_at(doc.root_element(), "title")?.to_ascii_lowercase();
        anyhow::ensure!(
            !title.contains("just a moment")
                && !title.contains("access denied")
                && doc
                    .select(&selector(
                        "#challenge-form, #cf-challenge-running, .geetest_panel"
                    ))
                    .next()
                    .is_none(),
            "New6v 返回访问验证页面"
        );
        Ok(doc)
    }
    async fn home(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let filter = filter_value(params)?;
        let doc = self.fetch(self.root.clone(), None, request).await?;
        anyhow::ensure!(
            doc.select(&selector("ul#menus")).next().is_some(),
            "New6v 首页缺少菜单"
        );
        let mut classes = Vec::new();
        for item in doc.select(&selector("ul#menus a")) {
            anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
            anyhow::ensure!(classes.len() < MAX_ITEMS, "New6v 分类数量超过预算");
            let name = node_text(item)?;
            if ["首页", "最新", "旧版"]
                .iter()
                .any(|word| name.contains(word))
            {
                continue;
            }
            anyhow::ensure!(!name.is_empty(), "New6v 分类缺少名称");
            let href = item.value().attr("href").unwrap_or_default();
            self.address(href)?;
            classes.push(json!({"type_id":href,"type_name":name}));
        }
        let mut out = json!({"class":classes});
        if filter {
            out["filters"] = json!({});
        }
        Ok(out)
    }
    fn cards(
        &self,
        doc: &Html,
        qian: bool,
        search: bool,
        request: &Request<'_>,
    ) -> Result<Vec<Value>> {
        let container = if qian {
            "div#tab-content"
        } else {
            "ul#post_container"
        };
        anyhow::ensure!(
            doc.select(&selector(container)).next().is_some(),
            "New6v 页面缺少目录容器"
        );
        let css = if qian {
            "div#tab-content li"
        } else {
            "ul#post_container li"
        };
        let mut list = Vec::new();
        for row in doc.select(&selector(css)) {
            anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
            anyhow::ensure!(list.len() < MAX_ITEMS, "New6v 卡片数量超过预算");
            let id = attribute(row, "a", "href");
            self.address(id)?;
            let mut name = text_at(row, if qian { "a" } else { "h2" })?;
            if qian || search {
                name = film_name(name);
            }
            anyhow::ensure!(!name.is_empty(), "New6v 卡片缺少名称");
            let pic = if qian {
                String::new()
            } else {
                self.picture(attribute(row, "img", "src"))?
            };
            let remarks = if qian {
                String::new()
            } else {
                text_at(row, ".info_date")?
            };
            list.push(json!({"vod_id":id,"vod_name":name,"vod_pic":pic,"vod_remarks":remarks}));
        }
        Ok(list)
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let filter = filter_value(params)?;
        let tid = params["tid"].as_str().context("New6v 分类需要字符串 tid")?;
        address_field(tid, MAX_FIELD)?;
        let pg = page_value(params)?;
        anyhow::ensure!(
            pg == "1" || !tid.contains(".html"),
            "New6v 原类静态专题页没有第二页协议"
        );
        let mut target = if pg == "1" {
            "{cateId}".into()
        } else {
            format!("{{cateId}}index_{pg}.html")
        };
        if let Some(extend) = params.get("extend").filter(|value| !value.is_null()) {
            let extend = extend.as_object().context("New6v extend 必须为对象")?;
            anyhow::ensure!(extend.len() <= 32, "New6v 筛选数量超过预算");
            for (key, value) in extend {
                anyhow::ensure!(
                    !key.is_empty()
                        && key.len() <= 64
                        && key
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
                    "New6v 筛选 key 无效"
                );
                let value = value.as_str().context("New6v 筛选值必须为字符串")?;
                bounded(value, 1024)?;
                anyhow::ensure!(
                    !value.contains([':', '@', '?', '#', '\\', '{', '}']),
                    "New6v 筛选值含非法地址字符"
                );
                if filter && !value.is_empty() {
                    target = target.replace(&format!("{{{key}}}"), value);
                }
            }
        }
        // The DEX substitutes extend first, then cateId. Preserve that ordering.
        target = target.replace("{cateId}", tid);
        anyhow::ensure!(!target.contains(['{', '}']), "New6v 分类模板含未替换字段");
        let doc = self.fetch(self.address(&target)?, None, request).await?;
        let list = self.cards(&doc, tid.contains("/qian"), false, request)?;
        Ok(json!({"page":pg,"pagecount":i32::MAX,"limit":list.len(),"total":i32::MAX,"list":list}))
    }
    async fn search(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        anyhow::ensure!(
            page_value(params)?.parse::<usize>()? == 1,
            "New6v 原类搜索没有分页协议"
        );
        let key = params["key"].as_str().context("New6v 搜索需要字符串 key")?;
        bounded(key, MAX_KEY)?;
        anyhow::ensure!(!key.trim().is_empty(), "New6v 搜索词为空");
        let form = vec![
            ("show", "title".into()),
            ("tempid", "1".into()),
            ("tbname", "article".into()),
            ("mid", "1".into()),
            ("dopost", "search".into()),
            ("submit", "".into()),
            ("keyboard", key.into()),
        ];
        let doc = self
            .fetch(self.root.join("e/search/index.php")?, Some(form), request)
            .await?;
        Ok(json!({"list":self.cards(&doc,false,true,request)?}))
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let ids = params["ids"]
            .as_array()
            .context("New6v 详情需要 ids 数组")?;
        anyhow::ensure!(ids.len() == 1, "New6v 详情每次需要一个 ID");
        let id = ids[0].as_str().context("New6v 详情 ID 必须为字符串")?;
        let doc = self.fetch(self.address(id)?, None, request).await?;
        let root = doc.root_element();
        let image = root
            .select(&selector("div#post_content img"))
            .next()
            .context("New6v 详情缺少封面")?;
        let pic = self.picture(image.value().attr("src").unwrap_or_default())?;
        let name = text_at(root, "div#content>div>h1")?;
        anyhow::ensure!(!name.is_empty(), "New6v 详情缺少标题");
        let mut episodes = Vec::new();
        for anchor in root.select(&selector("div#post_content a[href^=magnet],a[href^=ed2k]")) {
            anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
            anyhow::ensure!(episodes.len() < MAX_ITEMS, "New6v 剧集数量超过预算");
            let href = anchor.value().attr("href").unwrap_or_default();
            playback_address(href)?;
            let mut label = node_text(anchor)?;
            let decoded = decode_form(href)?;
            if href.starts_with("ed2k:") {
                if let Some(name) = decoded
                    .split_once("|file|")
                    .and_then(|(_, v)| v.split('|').next())
                {
                    label = name.into();
                }
            } else if href.starts_with("magnet:")
                && let Some(name) = decoded.split('&').find_map(|part| part.strip_prefix("dn="))
            {
                label = name.into();
            }
            bounded(&label, MAX_FIELD)?;
            anyhow::ensure!(!label.contains(['#', '$']), "New6v 剧集名称含分隔符");
            episodes.push(format!("{label}${href}"));
        }
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":name,"vod_pic":pic,"vod_content":"","vod_play_from":"新6V","vod_play_url":episodes.join("#")}]}),
        )
    }
    fn player(params: &Value) -> Result<Value> {
        let id = params["id"].as_str().context("New6v 播放需要字符串 ID")?;
        playback_address(id)?;
        let direct = id.starts_with("tvbox") || id.starts_with("ed2k");
        let mut out = json!({"url":id,"parse":if direct{0}else{1},"playUrl":""});
        if !direct {
            out["header"] = json!(json!({"User-Agent":UA}).to_string());
        }
        Ok(out)
    }
}
impl SourceAdapter for New6v {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
            anyhow::ensure!(params.is_object(), "New6v 参数必须为对象");
            match method {
                "home" => self.home(params, request).await,
                "category" => self.category(params, request).await,
                "search" => self.search(params, request).await,
                "detail" => self.detail(params, request).await,
                "player" => Self::player(params),
                _ => bail!("New6v 不支持该方法"),
            }
        })
    }
}
#[cfg(test)]
#[path = "new6v_tests.rs"]
mod tests;
