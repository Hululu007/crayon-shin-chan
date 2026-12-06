// Exact KubaCL translation from XYQ.jar SHA-256
// ace8cb39979597eaa8121b540994a31d9b78ebe965613d13dad6a3da07003137.
// GvodUrls1 is parsed as data; no script, remote parser or download runtime is run.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use scraper::{ElementRef, Html, Selector};
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/94.0.4606.54 Safari/537.36";
const PLAYER_UA: &str = "Mozilla/5.0 (Linux; Android 13; Xiaomi 13 Pro) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/113.0.5672.131 Mobile Safari/537.36";
const MAX_RESPONSE: usize = 2 * 1024 * 1024;
const MAX_FIELD: usize = 8192;
const MAX_ITEMS: usize = 2048;
fn field(raw: &str, max: usize) -> Result<&str> {
    anyhow::ensure!(
        raw.len() <= max && !raw.chars().any(char::is_control),
        "KubaCL 字段超过预算或包含控制字符"
    );
    Ok(raw)
}
fn address_field(raw: &str) -> Result<&str> {
    field(raw, MAX_FIELD)?;
    anyhow::ensure!(
        !raw.is_empty() && raw.trim() == raw && !raw.contains(char::from(92)),
        "KubaCL 地址格式无效"
    );
    Ok(raw)
}
pub(super) fn configured_root(site: &Value) -> Result<String> {
    let raw = if let Some(v) = site["native"].get("baseUrl") {
        v.as_str().context("KubaCL baseUrl 必须为字符串")?
    } else {
        site["ext"]
            .as_str()
            .context("KubaCL 需要 ext 根地址或 native.baseUrl")?
    };
    address_field(raw)?;
    Ok(base_url(&json!({}), "baseUrl", raw)?.to_string())
}
fn page(params: &Value) -> Result<String> {
    let v = match params.get("pg").or_else(|| params.get("page")) {
        None => "1".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => bail!("KubaCL 分页必须为正整数"),
    };
    anyhow::ensure!(
        v.len() <= 6 && !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()),
        "KubaCL 分页无效"
    );
    anyhow::ensure!(
        (1..=100_000).contains(&v.parse::<usize>()?),
        "KubaCL 分页超过预算"
    );
    Ok(v)
}
fn playback_address(raw: &str) -> Result<()> {
    playback_address_depth(raw, 0)
}
fn playback_address_depth(raw: &str, depth: usize) -> Result<()> {
    field(raw, 16 * 1024)?;
    anyhow::ensure!(
        !raw.is_empty()
            && raw.trim() == raw
            && !raw.contains(char::from(92))
            && !raw.contains(['#', '$']),
        "KubaCL 播放地址格式无效"
    );
    if raw.starts_with("ed2k:") {
        let p = raw
            .strip_prefix("ed2k://|file|")
            .context("KubaCL ed2k 不是文件资源")?
            .split('|')
            .collect::<Vec<_>>();
        anyhow::ensure!(
            p.len() >= 4
                && p.len() <= 32
                && p.last() == Some(&"/")
                && !p[0].is_empty()
                && p[1].parse::<u64>().is_ok()
                && p[2].len() == 32
                && p[2].bytes().all(|b| b.is_ascii_hexdigit()),
            "KubaCL ed2k 文件标识无效"
        );
        return Ok(());
    }
    if let Some(payload) = raw.strip_prefix("thunder://") {
        anyhow::ensure!(depth == 0, "KubaCL 不允许嵌套下载协议");
        let bytes = STANDARD
            .decode(payload)
            .context("KubaCL thunder Base64 无效")?;
        let decoded = std::str::from_utf8(&bytes).context("KubaCL thunder 不是 UTF-8")?;
        let inner = decoded
            .strip_prefix("AA")
            .and_then(|s| s.strip_suffix("ZZ"))
            .context("KubaCL thunder 缺少 AA/ZZ 封装")?;
        return playback_address_depth(inner, depth + 1);
    }
    let u = Url::parse(raw)?;
    anyhow::ensure!(
        u.username().is_empty() && u.password().is_none() && u.fragment().is_none(),
        "KubaCL 播放地址包含凭据或片段"
    );
    match u.scheme() {
        "http" | "https" => validate_url(&u)?,
        "magnet" => anyhow::ensure!(
            raw.starts_with("magnet:?") && u.query_pairs().any(|(k, v)| k == "xt" && !v.is_empty()),
            "KubaCL magnet 缺少资源标识"
        ),
        "tvbox" => anyhow::ensure!(
            u.host_str().is_some() || !u.path().is_empty(),
            "KubaCL tvbox 标识为空"
        ),
        _ => bail!("KubaCL 播放协议尚未验证"),
    };
    Ok(())
}
pub(super) struct KubaCL {
    root: Url,
}
impl KubaCL {
    pub fn new(site: &Value) -> Result<Self> {
        Ok(Self {
            root: Url::parse(&configured_root(site)?)?,
        })
    }
    fn selector(css: &str) -> Selector {
        Selector::parse(css).expect("constant KubaCL selector")
    }
    fn text(node: ElementRef<'_>, css: &str) -> Result<String> {
        let mut v = Vec::new();
        for n in node.select(&Self::selector(css)) {
            v.push(
                n.text()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        }
        let s = v.join(" ");
        field(&s, MAX_FIELD)?;
        Ok(s)
    }
    fn attr<'a>(node: ElementRef<'a>, css: &str, key: &str) -> &'a str {
        node.select(&Self::selector(css))
            .find_map(|n| n.value().attr(key))
            .unwrap_or_default()
    }
    fn address(&self, raw: &str) -> Result<Url> {
        address_field(raw)?;
        let u = self.root.join(raw)?;
        validate_url(&u)?;
        anyhow::ensure!(
            u.origin() == self.root.origin() && u.path().starts_with(self.root.path()),
            "KubaCL 地址必须在配置源同源路径内"
        );
        Ok(u)
    }
    fn picture(&self, raw: &str) -> Result<String> {
        address_field(raw)?;
        anyhow::ensure!(!raw.contains("@Headers="), "KubaCL 封面不能注入请求头");
        let u = self.root.join(raw)?;
        validate_url(&u)?;
        Ok(format!("{u}@Headers={}", json!({"User-Agent":UA})))
    }
    async fn fetch(
        &self,
        url: Url,
        body: Option<Vec<u8>>,
        request: &mut Request<'_>,
    ) -> Result<Html> {
        let method = if body.is_some() {
            reqwest::Method::POST
        } else {
            reqwest::Method::GET
        };
        let (bytes, _) = request
            .send_bytes(
                url,
                &json!({"User-Agent":UA,"Referer":self.root.as_str()}),
                method,
                body.map(|b| (b, "application/x-www-form-urlencoded")),
                MAX_RESPONSE,
            )
            .await?;
        let raw = std::str::from_utf8(&bytes).context("KubaCL 页面不是 UTF-8")?;
        let h = Html::parse_document(raw);
        anyhow::ensure!(
            h.select(&Self::selector(
                "#challenge-form,#cf-challenge-running,.geetest_panel"
            ))
            .next()
            .is_none(),
            "KubaCL 返回访问验证页面"
        );
        Ok(h)
    }
    fn home(&self, params: &Value) -> Result<Value> {
        let mut v = json!({"class":[{"type_id":"topichtml/11","type_name":"4K"},{"type_id":"typehtml/1","type_name":"电影"},{"type_id":"typehtml/31","type_name":"电视剧"},{"type_id":"typehtml/4","type_name":"动漫"},{"type_id":"typehtml/16","type_name":"纪录片"}]});
        if params
            .get("filter")
            .map(|v| v.as_bool().context("KubaCL filter 必须为布尔值"))
            .transpose()?
            .unwrap_or(true)
        {
            v["filters"] = json!({});
        }
        Ok(v)
    }
    fn cards(&self, h: &Html, search: bool, r: &Request<'_>) -> Result<Vec<Value>> {
        let mut list = Vec::new();
        for item in h.select(&Self::selector(if search {
            "ul.stui-vodlist__media li"
        } else {
            "ul.stui-vodlist li"
        })) {
            anyhow::ensure!(!r.cancel.is_cancelled(), "请求已取消");
            anyhow::ensure!(list.len() < MAX_ITEMS, "KubaCL 卡片数量超过预算");
            let id = Self::attr(item, "a", "href");
            self.address(id)?;
            let name = Self::text(item, if search { "h3" } else { "h4" })?;
            anyhow::ensure!(!name.is_empty(), "KubaCL 卡片缺少名称");
            list.push(json!({"vod_id":id,"vod_name":name,"vod_pic":self.picture(Self::attr(item,".lazyload","data-original"))?,"vod_remarks":Self::text(item,".pic-text")?}));
        }
        Ok(list)
    }
    async fn category(&self, params: &Value, r: &mut Request<'_>) -> Result<Value> {
        let tid = params["tid"].as_str().context("KubaCL 分类需要 tid")?;
        anyhow::ensure!(!tid.contains("vodhtml"), "KubaCL 原类不展开 vodhtml 分类");
        anyhow::ensure!(
            matches!(
                tid,
                "topichtml/11" | "typehtml/1" | "typehtml/31" | "typehtml/4" | "typehtml/16"
            ),
            "KubaCL 分类 ID 未在精确源中验证"
        );
        let pg = page(params)?;
        let path = if pg == "1" {
            format!("vod{tid}.html")
        } else {
            format!("vod{tid}-{pg}.html")
        };
        let h = self.fetch(self.address(&path)?, None, r).await?;
        let list = self.cards(&h, false, r)?;
        Ok(json!({"page":pg,"pagecount":i32::MAX,"limit":list.len(),"total":i32::MAX,"list":list}))
    }
    async fn search(&self, params: &Value, r: &mut Request<'_>) -> Result<Value> {
        anyhow::ensure!(page(params)? == "1", "KubaCL 原类搜索没有已验证分页");
        let key = params["key"].as_str().context("KubaCL 搜索需要 key")?;
        field(key, 256)?;
        anyhow::ensure!(!key.trim().is_empty(), "KubaCL 搜索词不能为空");
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("wd", key)
            .append_pair("submit", "")
            .finish()
            .into_bytes();
        let h = self
            .fetch(self.address("index.php?m=vod-search")?, Some(body), r)
            .await?;
        Ok(json!({"list":self.cards(&h,true,r)?}))
    }
    async fn detail(&self, params: &Value, r: &mut Request<'_>) -> Result<Value> {
        let ids = params["ids"].as_array().context("KubaCL 详情需要 ids")?;
        anyhow::ensure!(ids.len() == 1, "KubaCL 每次详情需要一个 ID");
        let id = ids[0].as_str().context("KubaCL ID 必须为字符串")?;
        let h = self.fetch(self.address(id)?, None, r).await?;
        let root = h.root_element();
        let name = Self::text(root, "div.stui-content__detail>h3")?;
        anyhow::ensure!(!name.is_empty(), "KubaCL 详情缺少名称");
        let pic = self.picture(Self::attr(
            root,
            "div.stui-content__thumb>a>img.lazyload",
            "data-original",
        ))?;
        let mut groups = Vec::new();
        let mut names = Vec::new();
        let mut count = 0;
        for item in root.select(&Self::selector("ul.downlist")) {
            anyhow::ensure!(!r.cancel.is_cancelled(), "请求已取消");
            anyhow::ensure!(groups.len() < 64, "KubaCL 下载分组超过预算");
            let script = item
                .select(&Self::selector("script"))
                .map(|n| n.text().collect::<String>())
                .collect::<Vec<_>>()
                .join("");
            anyhow::ensure!(script.len() <= MAX_RESPONSE, "KubaCL 脚本文本超过预算");
            let content = script
                .split_once("GvodUrls1 =\"")
                .and_then(|(_, s)| s.split_once('\"').map(|(s, _)| s))
                .context("KubaCL 下载组缺少精确 GvodUrls1 字面量")?;
            let mut episodes = content.split("###").collect::<Vec<_>>();
            while episodes.last() == Some(&"") {
                episodes.pop();
            }
            anyhow::ensure!(
                !episodes.is_empty() && count + episodes.len() <= MAX_ITEMS,
                "KubaCL 剧集数量为空或超过预算"
            );
            count += episodes.len();
            for episode in &episodes {
                field(episode, MAX_FIELD + 16 * 1024)?;
                let (label, url) = episode
                    .split_once('$')
                    .context("KubaCL 剧集缺少名称分隔符")?;
                anyhow::ensure!(
                    !label.is_empty() && !label.contains(['#', '$']),
                    "KubaCL 剧集名称无效"
                );
                field(label, MAX_FIELD)?;
                playback_address(url)?;
            }
            episodes.reverse();
            names.push(format!("酷吧列表{}", groups.len() + 1));
            groups.push(episodes.join("#"));
        }
        anyhow::ensure!(!groups.is_empty(), "KubaCL 详情没有已验证下载组");
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":name,"vod_pic":pic,"vod_content":"","type_name":"","vod_play_from":names.join("$$$"),"vod_play_url":groups.join("$$$")}]}),
        )
    }
    fn player(params: &Value) -> Result<Value> {
        let id = params["id"].as_str().context("KubaCL 播放需要 id")?;
        playback_address(id)?;
        let direct = id.starts_with("tvbox") || id.starts_with("ed2k");
        let mut v = json!({"url":id,"parse":if direct{0}else{1},"playUrl":""});
        if !direct {
            v["header"] = json!(json!({"User-Agent":PLAYER_UA}).to_string());
        }
        Ok(v)
    }
}
impl SourceAdapter for KubaCL {
    fn call<'a>(
        &'a self,
        m: &'a str,
        p: &'a Value,
        r: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            anyhow::ensure!(!r.cancel.is_cancelled(), "请求已取消");
            match m {
                "home" => self.home(p),
                "category" => self.category(p, r).await,
                "search" => self.search(p, r).await,
                "detail" => self.detail(p, r).await,
                "player" => Self::player(p),
                _ => bail!("KubaCL 不支持该方法"),
            }
        })
    }
}
#[cfg(test)]
#[path = "kuba_cl_tests.rs"]
mod tests;
