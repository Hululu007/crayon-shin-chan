// Exact SeedHub translation from XYQ.jar SHA-256
// ace8cb39979597eaa8121b540994a31d9b78ebe965613d13dad6a3da07003137.
// Download identifiers are retained; transport and decoding are not implemented here.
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
        "SeedHub 字段超过预算或包含控制字符"
    );
    Ok(raw)
}
fn address_field(raw: &str) -> Result<&str> {
    field(raw, MAX_FIELD)?;
    anyhow::ensure!(
        !raw.is_empty() && raw.trim() == raw && !raw.contains(char::from(92)),
        "SeedHub 地址格式无效"
    );
    Ok(raw)
}
pub(super) fn configured_root(site: &Value) -> Result<String> {
    let raw = if let Some(v) = site["native"].get("baseUrl") {
        v.as_str().context("SeedHub baseUrl 必须为字符串")?
    } else {
        site["ext"]
            .as_str()
            .context("SeedHub 需要 ext 根地址或 native.baseUrl")?
    };
    address_field(raw)?;
    Ok(base_url(&json!({}), "baseUrl", raw)?.to_string())
}
fn page(params: &Value) -> Result<String> {
    let raw = match params.get("pg").or_else(|| params.get("page")) {
        None => "1".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => bail!("SeedHub 分页必须为正整数"),
    };
    anyhow::ensure!(
        raw.len() <= 6 && !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()),
        "SeedHub 分页无效"
    );
    anyhow::ensure!(
        (1..=100_000).contains(&raw.parse::<usize>()?),
        "SeedHub 分页超过预算"
    );
    Ok(raw)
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
        "SeedHub 播放地址格式无效"
    );
    if raw.starts_with("ed2k:") {
        let p = raw
            .strip_prefix("ed2k://|file|")
            .context("SeedHub ed2k 不是文件资源")?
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
            "SeedHub ed2k 文件标识无效"
        );
        return Ok(());
    }
    if let Some(payload) = raw.strip_prefix("thunder://") {
        anyhow::ensure!(depth == 0, "SeedHub 不允许嵌套下载协议");
        let bytes = STANDARD
            .decode(payload)
            .context("SeedHub thunder Base64 无效")?;
        let decoded = std::str::from_utf8(&bytes).context("SeedHub thunder 不是 UTF-8")?;
        let inner = decoded
            .strip_prefix("AA")
            .and_then(|s| s.strip_suffix("ZZ"))
            .context("SeedHub thunder 缺少 AA/ZZ 封装")?;
        return playback_address_depth(inner, depth + 1);
    }
    let u = Url::parse(raw).context("SeedHub 播放地址无效")?;
    anyhow::ensure!(
        u.username().is_empty() && u.password().is_none() && u.fragment().is_none(),
        "SeedHub 播放地址包含凭据或片段"
    );
    match u.scheme() {
        "http" | "https" => validate_url(&u)?,
        "magnet" => anyhow::ensure!(
            raw.starts_with("magnet:?") && u.query_pairs().any(|(k, v)| k == "xt" && !v.is_empty()),
            "SeedHub magnet 缺少资源标识"
        ),
        "tvbox" => anyhow::ensure!(
            u.host_str().is_some() || !u.path().is_empty(),
            "SeedHub tvbox 标识为空"
        ),
        _ => bail!("SeedHub 播放协议尚未验证"),
    }
    Ok(())
}
pub(super) struct SeedHub {
    root: Url,
    search_root: Url,
}
impl SeedHub {
    pub fn new(site: &Value) -> Result<Self> {
        let root = Url::parse(&configured_root(site)?)?;
        let search_root = if let Some(v) = site["native"].get("searchBaseUrl") {
            let raw = v.as_str().context("SeedHub searchBaseUrl 必须为字符串")?;
            address_field(raw)?;
            base_url(&json!({}), "baseUrl", raw)?
        } else {
            Url::parse("https://cn.bing.com/")?
        };
        Ok(Self { root, search_root })
    }
    fn selector(css: &str) -> Selector {
        Selector::parse(css).expect("constant SeedHub selector")
    }
    fn text(node: ElementRef<'_>) -> Result<String> {
        let v = node
            .text()
            .collect::<Vec<_>>()
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        field(&v, MAX_FIELD)?;
        Ok(v)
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
            "SeedHub 地址必须在配置源同源路径内"
        );
        Ok(u)
    }
    fn picture_url(&self, raw: &str) -> Result<String> {
        address_field(raw)?;
        anyhow::ensure!(
            !raw.contains("@Headers=") && !raw.contains("$$$"),
            "SeedHub 封面不能注入请求头或 ID 分隔符"
        );
        let u = self.root.join(raw)?;
        validate_url(&u)?;
        Ok(u.to_string())
    }
    fn picture(&self, raw: &str) -> Result<String> {
        Ok(format!(
            "{}@Headers={}",
            self.picture_url(raw)?,
            json!({"User-Agent":UA})
        ))
    }
    fn document(bytes: &[u8]) -> Result<Html> {
        let raw = std::str::from_utf8(bytes).context("SeedHub 页面不是 UTF-8")?;
        let h = Html::parse_document(raw);
        anyhow::ensure!(
            h.select(&Self::selector(
                "#challenge-form,#cf-challenge-running,.geetest_panel"
            ))
            .next()
            .is_none(),
            "SeedHub 返回访问验证页面"
        );
        Ok(h)
    }
    async fn fetch(&self, url: Url, referer: &str, request: &mut Request<'_>) -> Result<Html> {
        let (bytes, _) = request
            .send_bytes(
                url,
                &json!({"User-Agent":UA,"Referer":referer}),
                reqwest::Method::GET,
                None,
                MAX_RESPONSE,
            )
            .await?;
        Self::document(&bytes)
    }
    fn home(&self, params: &Value) -> Result<Value> {
        let mut v = json!({"class":[{"type_id":"1","type_name":"电影","type_flag":"2"},{"type_id":"3","type_name":"电视剧","type_flag":"2"},{"type_id":"2","type_name":"动漫","type_flag":"2"}]});
        if params
            .get("filter")
            .map(|v| v.as_bool().context("SeedHub filter 必须为布尔值"))
            .transpose()?
            .unwrap_or(true)
        {
            v["filters"] = json!({});
        }
        Ok(v)
    }
    fn resources(&self, h: &Html, search: bool, request: &Request<'_>) -> Result<Vec<Value>> {
        let root = h.root_element();
        let image = root
            .select(&Self::selector("div.content>div.cover>img"))
            .next()
            .context("SeedHub 资源目录缺少封面")?;
        let name = field(image.value().attr("alt").unwrap_or_default(), MAX_FIELD)?;
        anyhow::ensure!(
            !name.is_empty() && !name.contains("$$$"),
            "SeedHub 影片名称为空或包含 ID 分隔符"
        );
        let pic = self.picture_url(image.value().attr("src").unwrap_or_default())?;
        let mut list = Vec::new();
        for group in root.select(&Self::selector("ul.seeds")).take(MAX_ITEMS + 1) {
            let rows = group
                .select(&Self::selector("li"))
                .take(MAX_ITEMS + 1)
                .collect::<Vec<_>>();
            anyhow::ensure!(rows.len() <= MAX_ITEMS, "SeedHub 资源数量超过预算");
            for row in rows.into_iter().rev() {
                anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
                anyhow::ensure!(list.len() < MAX_ITEMS, "SeedHub 资源数量超过预算");
                let title = field(Self::attr(row, "a", "title"), MAX_FIELD)?;
                anyhow::ensure!(!title.is_empty(), "SeedHub 资源缺少名称");
                let href = Self::attr(row, "a", "href");
                self.address(href)?;
                anyhow::ensure!(!href.contains("$$$"), "SeedHub 资源地址包含 ID 分隔符");
                let id = format!("{name}$$${pic}$$${href}");
                field(&id, 3 * MAX_FIELD)?;
                let mut v = json!({"vod_tag":"file","vod_pic":"","vod_id":id,"vod_name":if search{format!("{name} {title}")}else{title.to_owned()}});
                if search {
                    v["vod_remarks"] = json!("SeedHub");
                }
                list.push(v);
            }
        }
        Ok(list)
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let tid = params["tid"].as_str().context("SeedHub 分类需要 tid")?;
        field(tid, MAX_FIELD)?;
        let pg = page(params)?;
        let list = if tid.contains("movies") {
            anyhow::ensure!(pg == "1", "SeedHub 原类资源目录没有已验证分页");
            let h = self
                .fetch(self.address(tid)?, self.root.as_str(), request)
                .await?;
            self.resources(&h, false, request)?
        } else {
            anyhow::ensure!(
                matches!(tid, "1" | "2" | "3"),
                "SeedHub 分类 ID 未在精确源中验证"
            );
            let mut u = self.address(&format!("categories/{tid}/movies/"))?;
            if pg != "1" {
                u.query_pairs_mut().append_pair("page", &pg);
            }
            let h = self.fetch(u, self.root.as_str(), request).await?;
            let mut list = Vec::new();
            for item in h.select(&Self::selector("div.content div.cover")) {
                anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
                anyhow::ensure!(list.len() < MAX_ITEMS, "SeedHub 卡片数量超过预算");
                let id = Self::attr(item, "a", "href");
                self.address(id)?;
                let name = field(Self::attr(item, "a", "title"), MAX_FIELD)?;
                anyhow::ensure!(!name.is_empty(), "SeedHub 卡片缺少名称");
                let mut ratings = Vec::new();
                for li in item.select(&Self::selector("li")) {
                    if Self::text(li)?.contains("评分: ") {
                        for a in li.select(&Self::selector("a")) {
                            ratings.push(Self::text(a)?);
                        }
                    }
                }
                list.push(json!({"vod_tag":"folder","vod_id":id,"vod_name":name,"vod_pic":self.picture(Self::attr(item,"img","src"))?,"vod_remarks":ratings.join(" ")}));
            }
            list
        };
        Ok(json!({"page":pg,"pagecount":i32::MAX,"limit":list.len(),"total":i32::MAX,"list":list}))
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let ids = params["ids"].as_array().context("SeedHub 详情需要 ids")?;
        anyhow::ensure!(ids.len() == 1, "SeedHub 每次详情需要一个 ID");
        let id = ids[0].as_str().context("SeedHub ID 必须为字符串")?;
        field(id, 3 * MAX_FIELD)?;
        let parts = id.trim().split("$$$").collect::<Vec<_>>();
        anyhow::ensure!(
            parts.len() == 3 && !parts[0].is_empty(),
            "SeedHub ID 需要名称、封面和资源地址三段"
        );
        field(parts[0], MAX_FIELD)?;
        let pic = self.picture(parts[1])?;
        let url = self.address(parts[2])?;
        let h = self.fetch(url.clone(), self.root.as_str(), request).await?;
        let target = Self::attr(h.root_element(), "div.content>p.link-start>a", "href");
        let download = target.starts_with("ed2k:") || target.starts_with("magnet:");
        if download {
            playback_address(target)?;
        } else {
            address_field(target)?;
            validate_url(&self.root.join(target)?)?;
        }
        let address = if download { target } else { url.as_str() };
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":parts[0],"vod_pic":pic,"vod_content":"","type_name":if download{"磁力链接"}else{"其它链接"},"vod_play_from":if download{"magnet"}else{"SeedHub"},"vod_play_url":format!("立即播放${address}")}]}),
        )
    }
    async fn search(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        anyhow::ensure!(page(params)? == "1", "SeedHub 原类搜索没有已验证分页");
        let key = params["key"].as_str().context("SeedHub 搜索需要 key")?;
        field(key, 256)?;
        anyhow::ensure!(!key.trim().is_empty(), "SeedHub 搜索词不能为空");
        let mut u = self.search_root.join("search")?;
        u.query_pairs_mut()
            .append_pair("q", &format!("site:www.seedhub.cc/movies/ {key}"));
        let links = {
            let h = self.fetch(u, self.search_root.as_str(), request).await?;
            let mut links = Vec::new();
            for item in h.select(&Self::selector("ol#b_results li")) {
                anyhow::ensure!(links.len() < 64, "SeedHub 搜索结果数量超过预算");
                let raw = Self::attr(item, "a", "href");
                if let Ok(u) = self.address(raw)
                    && u.path().contains("movies")
                {
                    links.push(u);
                }
            }
            links
        };
        let mut list = Vec::new();
        for url in links {
            let h = self.fetch(url, self.root.as_str(), request).await?;
            let next = self.resources(&h, true, request)?;
            anyhow::ensure!(
                list.len() + next.len() <= MAX_ITEMS,
                "SeedHub 搜索资源数量超过预算"
            );
            list.extend(next);
        }
        Ok(json!({"list":list}))
    }
    fn player(params: &Value) -> Result<Value> {
        let id = params["id"].as_str().context("SeedHub 播放需要 id")?;
        playback_address(id)?;
        let direct = id.starts_with("tvbox") || id.starts_with("ed2k");
        let mut v = json!({"url":id,"parse":if direct{0}else{1},"playUrl":""});
        if !direct {
            v["header"] = json!(json!({"User-Agent":PLAYER_UA}).to_string());
        }
        Ok(v)
    }
}
impl SourceAdapter for SeedHub {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
            match method {
                "home" => self.home(params),
                "category" => self.category(params, request).await,
                "detail" => self.detail(params, request).await,
                "search" => self.search(params, request).await,
                "player" => Self::player(params),
                _ => bail!("SeedHub 不支持该方法"),
            }
        })
    }
}
#[cfg(test)]
#[path = "seed_hub_tests.rs"]
mod tests;
