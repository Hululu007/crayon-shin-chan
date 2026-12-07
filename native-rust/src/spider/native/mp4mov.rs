// Exact com.github.catvod.spider.Mp4Mov, XYQ.jar SHA-256:
// ace8cb39979597eaa8121b540994a31d9b78ebe965613d13dad6a3da07003137.
// Download URIs and parse=0 are source handoff values, not implemented decoders.
use super::*;
use aes::cipher::{BlockEncrypt, KeyInit};
use base64::{Engine, engine::general_purpose::STANDARD};
use scraper::{ElementRef, Html, Selector};

pub(super) const DEFAULT_ROOT: &str = "https://www.mp4us.com/";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/94.0.4606.54 Safari/537.36";
const SEARCH_KEY: &[u8; 16] = b"7890789078907890";
const MAX_RESPONSE: usize = 2 * 1024 * 1024;
const MAX_ITEMS: usize = 2048;
const MAX_GROUPS: usize = 64;
const MAX_FIELD: usize = 8192;
const MAX_MEDIA: usize = 16 * 1024;
const MAX_KEY: usize = 2048;
const CLASSES: [(&str, &str); 11] = [
    ("10", "电视剧"),
    ("99", "最新电影"),
    ("1", "动作片"),
    ("2", "科幻片"),
    ("3", "爱情片"),
    ("4", "喜剧片"),
    ("5", "恐怖片"),
    ("6", "战争片"),
    ("7", "剧情片"),
    ("8", "纪录片"),
    ("9", "动画片"),
];
fn bounded(raw: &str, max: usize) -> Result<&str> {
    anyhow::ensure!(
        raw.len() <= max && !raw.chars().any(char::is_control),
        "Mp4Mov 字段超过预算或含控制字符"
    );
    Ok(raw)
}
fn address_field(raw: &str, max: usize) -> Result<&str> {
    bounded(raw, max)?;
    anyhow::ensure!(
        !raw.is_empty() && raw.trim() == raw && !raw.contains('\\'),
        "Mp4Mov 地址为空或格式无效"
    );
    Ok(raw)
}
pub(super) fn configured_root(site: &Value) -> Result<String> {
    let raw = match site["native"].get("baseUrl") {
        Some(value) => value.as_str().context("Mp4Mov baseUrl 必须为字符串")?,
        None => match &site["ext"] {
            Value::Null => DEFAULT_ROOT,
            Value::String(value) if value.is_empty() => DEFAULT_ROOT,
            Value::String(value) => value,
            _ => bail!("Mp4Mov ext 必须为站点地址"),
        },
    };
    address_field(raw, MAX_FIELD)?;
    Ok(base_url(&json!({}), "baseUrl", raw)?.to_string())
}
fn page_value(params: &Value) -> Result<String> {
    let value = match params.get("pg").or_else(|| params.get("page")) {
        None => "1".into(),
        Some(Value::String(v)) => v.clone(),
        Some(Value::Number(v)) => v.to_string(),
        _ => bail!("Mp4Mov 分页必须为正整数"),
    };
    anyhow::ensure!(
        !value.is_empty() && value.len() <= 6 && value.bytes().all(|b| b.is_ascii_digit()),
        "Mp4Mov 分页无效"
    );
    anyhow::ensure!(
        (1..=100_000).contains(&value.parse::<usize>()?),
        "Mp4Mov 分页超过预算"
    );
    Ok(value)
}
fn unix_seconds() -> Result<u64> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .context("Mp4Mov 系统时间早于 Unix epoch")?
        .as_secs())
}
fn search_token(seconds: &str) -> Result<String> {
    anyhow::ensure!(
        !seconds.is_empty() && seconds.len() <= 20 && seconds.bytes().all(|b| b.is_ascii_digit()),
        "Mp4Mov 时间戳无效"
    );
    let pad = 16 - seconds.len() % 16;
    let mut bytes = seconds.as_bytes().to_vec();
    bytes.resize(bytes.len() + pad, pad as u8);
    let cipher = aes::Aes128::new_from_slice(SEARCH_KEY).context("Mp4Mov AES 初始化失败")?;
    for block in bytes.as_chunks_mut::<16>().0 {
        cipher.encrypt_block(block.into());
    }
    Ok(STANDARD.encode(bytes))
}
fn playback_address(raw: &str) -> Result<()> {
    address_field(raw, MAX_MEDIA)?;
    anyhow::ensure!(!raw.contains(['#', '$']), "Mp4Mov 播放地址含剧集分隔符");
    if let Some(rest) = raw.strip_prefix("ed2k://|file|") {
        let parts = rest.split('|').collect::<Vec<_>>();
        anyhow::ensure!(
            (4..=32).contains(&parts.len())
                && !parts[0].is_empty()
                && parts[1].parse::<u64>().is_ok()
                && parts[2].len() == 32
                && parts[2].bytes().all(|b| b.is_ascii_hexdigit())
                && parts.last() == Some(&"/"),
            "Mp4Mov ed2k 文件标识无效"
        );
    } else {
        let url = Url::parse(raw).context("Mp4Mov 播放地址无效")?;
        match url.scheme() {
            "http" | "https" => validate_url(&url)?,
            "magnet" => anyhow::ensure!(
                raw.starts_with("magnet:?")
                    && url.query_pairs().any(|(k, v)| k == "xt" && !v.is_empty()),
                "Mp4Mov magnet 缺少资源标识"
            ),
            _ => bail!("Mp4Mov 未在精确源中验证此播放协议"),
        }
    }
    Ok(())
}
fn selector(css: &str) -> Selector {
    Selector::parse(css).expect("constant Mp4Mov selector")
}
fn node_text(node: ElementRef<'_>) -> Result<String> {
    let text = node
        .text()
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    bounded(&text, MAX_FIELD)?;
    Ok(text)
}
fn text_at(node: ElementRef<'_>, css: &str) -> Result<String> {
    let text = node
        .select(&selector(css))
        .map(node_text)
        .collect::<Result<Vec<_>>>()?
        .join(" ");
    bounded(&text, MAX_FIELD)?;
    Ok(text)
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

pub(super) struct Mp4Mov {
    root: Url,
}
impl Mp4Mov {
    pub fn new(site: &Value) -> Result<Self> {
        Ok(Self {
            root: Url::parse(&configured_root(site)?)?,
        })
    }
    fn address(&self, raw: &str) -> Result<Url> {
        address_field(raw, MAX_FIELD)?;
        let url = self.root.join(raw).context("Mp4Mov 源地址无效")?;
        validate_url(&url)?;
        anyhow::ensure!(
            url.origin() == self.root.origin() && url.path().starts_with(self.root.path()),
            "Mp4Mov 详情必须在配置源同源路径内"
        );
        Ok(url)
    }
    fn picture(&self, raw: &str) -> Result<String> {
        bounded(raw, MAX_FIELD)?;
        if !raw.is_empty() {
            address_field(raw, MAX_FIELD)?;
            anyhow::ensure!(!raw.contains("@Headers="), "Mp4Mov 图片不能注入请求头");
            validate_url(&self.root.join(raw)?)?;
        }
        Ok(raw.into())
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
        let inherited_origin = std::mem::replace(&mut request.header_origin, self.root.origin());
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
        request.header_origin = inherited_origin;
        let (bytes, _) = result?;
        let raw = std::str::from_utf8(&bytes).context("Mp4Mov 页面不是 UTF-8")?;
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
            "Mp4Mov 返回访问验证页面"
        );
        Ok(doc)
    }
    fn home(&self, params: &Value) -> Result<Value> {
        let filter = match params.get("filter") {
            None => true,
            Some(v) => v.as_bool().context("Mp4Mov filter 必须为布尔值")?,
        };
        let mut out = json!({"class":CLASSES.iter().map(|(id,name)|json!({"type_id":id,"type_name":name})).collect::<Vec<_>>()});
        if filter {
            out["filters"] = json!({});
        }
        Ok(out)
    }
    fn cards(&self, doc: &Html, latest: bool, request: &Request<'_>) -> Result<Vec<Value>> {
        let container = if latest {
            "div#list_dy"
        } else {
            "div#list_all"
        };
        anyhow::ensure!(
            doc.select(&selector(container)).next().is_some(),
            "Mp4Mov 页面缺少目录容器"
        );
        let css = if latest {
            "div#list_dy ul>li"
        } else {
            "div#list_all ul>li"
        };
        let mut rows = Vec::new();
        for row in doc.select(&selector(css)) {
            anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
            anyhow::ensure!(rows.len() < MAX_ITEMS, "Mp4Mov 卡片数量超过预算");
            let id = attribute(row, "a", "href");
            self.address(id)?;
            let name = film_name(text_at(row, if latest { "a" } else { "h2" })?);
            anyhow::ensure!(!name.is_empty(), "Mp4Mov 卡片缺少名称");
            let pic = if latest {
                String::new()
            } else {
                self.picture(attribute(row, "img", "data-original"))?
            };
            rows.push(json!({"vod_id":id,"vod_name":name,"vod_pic":pic,"vod_remarks":text_at(row,if latest{".time"}else{".update_time"})?}));
        }
        Ok(rows)
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let tid = params["tid"]
            .as_str()
            .context("Mp4Mov 分类需要字符串 tid")?;
        anyhow::ensure!(
            CLASSES.iter().any(|(id, _)| *id == tid),
            "Mp4Mov 分类 ID 无效"
        );
        let pg = page_value(params)?;
        let doc = self
            .fetch(
                self.root.join(&format!("list/{tid}-{pg}.html"))?,
                None,
                request,
            )
            .await?;
        let list = self.cards(&doc, tid == "99", request)?;
        Ok(json!({"page":pg,"pagecount":i32::MAX,"limit":list.len(),"total":i32::MAX,"list":list}))
    }
    async fn search(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let key = params["key"]
            .as_str()
            .context("Mp4Mov 搜索需要字符串 key")?;
        bounded(key, MAX_KEY)?;
        anyhow::ensure!(!key.trim().is_empty(), "Mp4Mov 搜索词为空");
        let pg = page_value(params)?;
        let token = search_token(&unix_seconds()?.to_string())?;
        let doc = self
            .fetch(
                self.root.join("search/")?,
                Some(vec![("wd", key.into()), ("p", pg), ("t", token)]),
                request,
            )
            .await?;
        Ok(json!({"list":self.cards(&doc,false,request)?}))
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let ids = params["ids"]
            .as_array()
            .context("Mp4Mov 详情需要 ids 数组")?;
        anyhow::ensure!(ids.len() == 1, "Mp4Mov 详情每次需要一个 ID");
        let id = ids[0].as_str().context("Mp4Mov 详情 ID 必须为字符串")?;
        let doc = self.fetch(self.address(id)?, None, request).await?;
        let root = doc.root_element();
        let name = text_at(root, "div.article-header>h1")?;
        anyhow::ensure!(!name.is_empty(), "Mp4Mov 详情缺少标题");
        let pic = self.picture(attribute(root, "div.pic>img", "src"))?;
        let kind = root
            .select(&selector("ul.breadcrumb li"))
            .nth(1)
            .context("Mp4Mov 详情缺少分类导航")?;
        let reverse = node_text(kind)?.contains("电视剧");
        let mut lines = Vec::new();
        let mut urls = Vec::new();
        let mut total = 0;
        for (i, group) in root.select(&selector("ul.down-list")).enumerate() {
            anyhow::ensure!(i < MAX_GROUPS, "Mp4Mov 播放列表超过预算");
            let mut rows = Vec::new();
            for row in group.select(&selector("li")) {
                anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
                if row
                    .select(&selector("a[href^=ed2k],a[href^=magnet]"))
                    .next()
                    .is_some()
                {
                    total += 1;
                    anyhow::ensure!(total <= MAX_ITEMS, "Mp4Mov 剧集数量超过预算");
                    rows.push(row);
                }
            }
            if reverse {
                rows.reverse();
            }
            let mut episodes = Vec::new();
            for row in rows {
                let label = attribute(row, "a", "title");
                bounded(label, MAX_FIELD)?;
                anyhow::ensure!(!label.contains(['#', '$']), "Mp4Mov 剧集名称含分隔符");
                let href = attribute(row, "a", "href");
                playback_address(href)?;
                episodes.push(format!("{label}${href}"));
            }
            lines.push(format!("列表{}", i + 1));
            urls.push(episodes.join("#"));
        }
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":name,"vod_pic":pic,"type_name":"","vod_content":"","vod_play_from":lines.join("$$$"),"vod_play_url":urls.join("$$$")}]}),
        )
    }
    fn player(params: &Value) -> Result<Value> {
        let id = params["id"].as_str().context("Mp4Mov 播放需要字符串 ID")?;
        playback_address(id)?;
        Ok(json!({"url":id,"parse":0,"playUrl":""}))
    }
}
impl SourceAdapter for Mp4Mov {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
            anyhow::ensure!(params.is_object(), "Mp4Mov 参数必须为对象");
            match method {
                "home" => self.home(params),
                "category" => self.category(params, request).await,
                "search" => self.search(params, request).await,
                "detail" => self.detail(params, request).await,
                "player" => Self::player(params),
                _ => bail!("Mp4Mov 不支持该方法"),
            }
        })
    }
}
#[cfg(test)]
#[path = "mp4mov_tests.rs"]
mod tests;
