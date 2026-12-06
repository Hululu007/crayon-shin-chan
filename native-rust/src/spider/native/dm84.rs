// Independently translated from the installed exact Dm84 DEX.
// Cached artifact SHA-256: e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use regex::Regex;
use scraper::{ElementRef, Html, Selector};
use std::{collections::BTreeMap, sync::LazyLock};
mod youku;

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/117.0.0.0 Safari/537.36";
const MAX_ITEMS: usize = 20_000;
const MAX_LINES: usize = 128;
const MAX_FIELD: usize = 8192;
const TOKEN: &str = "dm84:";
static VARIABLES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    ["url", "t", "key", "act", "play"]
        .into_iter()
        .map(|name| {
            Regex::new(&format!(r#"var\s+{name}\s*=\s*"(.*?)";"#)).expect("constant Dm84 pattern")
        })
        .collect()
});

pub(super) struct Dm84 {
    base: Url,
    cookies: Mutex<BTreeMap<String, String>>,
}
impl Dm84 {
    pub fn new(site: &Value) -> Result<Self> {
        let ext = s(site, "ext");
        if s(&site["native"], "baseUrl").is_empty() && ext.is_empty() {
            bail!("Dm84 需要 ext 根地址");
        }
        Ok(Self {
            base: base_url(site, "baseUrl", &ext)?,
            cookies: Mutex::new(BTreeMap::new()),
        })
    }
    fn selector(css: &str) -> Selector {
        Selector::parse(css).expect("constant Dm84 selector")
    }
    fn document(html: &str) -> Result<Html> {
        let doc = Html::parse_document(html);
        let title = doc
            .select(&Self::selector("title"))
            .next()
            .map(|e| e.text().collect::<String>())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if title.contains("just a moment")
            || doc
                .select(&Self::selector(
                    "#challenge-form, #cf-challenge-running, .cf-browser-verification",
                ))
                .next()
                .is_some()
        {
            bail!("Dm84 返回人机验证页面");
        }
        Ok(doc)
    }
    fn field(value: &str) -> Result<String> {
        if value.len() > MAX_FIELD || value.chars().any(char::is_control) {
            bail!("Dm84 文本字段无效或超过大小预算");
        }
        Ok(value.to_owned())
    }
    fn node_text(node: ElementRef<'_>) -> Result<String> {
        Self::field(
            &node
                .text()
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        )
    }
    fn text(doc: &Html, css: &str) -> Result<String> {
        doc.select(&Self::selector(css))
            .next()
            .map(Self::node_text)
            .transpose()
            .map(Option::unwrap_or_default)
    }
    fn label(value: &str) -> String {
        value.replace('$', "＄").replace('#', "＃")
    }
    fn segment(value: &str) -> Result<&str> {
        if value.is_empty()
            || value.len() > 256
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
            || matches!(value, "." | "..")
        {
            bail!("Dm84 标识无效");
        }
        Ok(value)
    }
    fn checked_path(&self, path: &str) -> Result<Url> {
        if path.len() > MAX_FIELD
            || !path.starts_with('/')
            || path.starts_with("//")
            || path.contains('\\')
            || path.chars().any(char::is_control)
        {
            bail!("Dm84 剧集路径无效");
        }
        for part in path.split('?').next().unwrap_or("").split('/').skip(1) {
            let encoded = format!("v={part}");
            let decoded = url::form_urlencoded::parse(encoded.as_bytes())
                .next()
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default();
            if matches!(decoded.as_str(), "." | "..") || decoded.contains(['/', '\\']) {
                bail!("Dm84 路径不能越过源站点");
            }
        }
        let address = self
            .base
            .join(path.trim_start_matches('/'))
            .context("Dm84 路径格式无效")?;
        validate_url(&address)?;
        if address.origin() != self.base.origin() || !address.path().starts_with(self.base.path()) {
            bail!("Dm84 路径越过源站点");
        }
        Ok(address)
    }
    fn browser() -> Value {
        json!({"User-Agent":UA,"Accept":"text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7","accept-language":"zh-CN,zh;q=0.9","Sec-Fetch-User":"?1","Sec-Fetch-Dest":"document","Sec-Fetch-Mode":"navigate","Sec-Fetch-Site":"none"})
    }
    async fn cookie(&self) -> String {
        self.cookies
            .lock()
            .await
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }
    async fn headers(&self) -> Value {
        let mut headers = Self::browser();
        let cookie = self.cookie().await;
        if !cookie.is_empty() {
            headers["Cookie"] = json!(cookie);
        }
        headers
    }
    async fn fetch(&self, path: &str, capture: bool, request: &mut Request<'_>) -> Result<String> {
        let address = self.checked_path(path)?;
        let mut headers = self.headers().await;
        if capture {
            headers["Referer"] = json!(self.base.as_str());
        }
        let html = request.text(address, &headers).await?;
        if capture {
            let mut cookies = self.cookies.lock().await;
            for cookie in &request.response_cookies {
                if let Some((name, value)) = cookie.split_once('=')
                    && !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    cookies.insert(name.to_owned(), value.to_owned());
                }
            }
            if cookies.len() > 32
                || cookies
                    .iter()
                    .map(|(k, v)| k.len() + v.len() + 2)
                    .sum::<usize>()
                    > 8192
            {
                cookies.clear();
                bail!("Dm84 Cookie 超过资源预算");
            }
        }
        Ok(html)
    }
    fn image(&self, raw: &str) -> Result<String> {
        if raw.is_empty() {
            return Ok(String::new());
        }
        Self::field(raw)?;
        let address = self.base.join(raw).context("Dm84 图片地址无效")?;
        validate_url(&address)?;
        Ok(address.to_string())
    }
    fn cards(&self, doc: &Html) -> Result<Vec<Value>> {
        let mut rows = Vec::new();
        for item in doc.select(&Self::selector("div.item")) {
            if rows.len() >= MAX_ITEMS {
                bail!("Dm84 影片数量超过预算");
            }
            let anchor = item
                .select(&Self::selector("a.title"))
                .next()
                .context("Dm84 卡片缺少标题链接")?;
            let name = Self::node_text(anchor)?;
            if name.is_empty() {
                bail!("Dm84 卡片缺少标题");
            }
            let href = anchor
                .value()
                .attr("href")
                .context("Dm84 卡片缺少影片地址")?;
            self.checked_path(href)?;
            let id = href
                .strip_prefix("/v/")
                .context("Dm84 影片地址不是 /v/ 路径")?;
            Self::segment(id)?;
            let picture = item
                .select(&Self::selector("a.cover"))
                .next()
                .and_then(|e| e.value().attr("data-bg"))
                .unwrap_or("");
            let remark = item
                .select(&Self::selector("span.desc"))
                .next()
                .map(Self::node_text)
                .transpose()?
                .unwrap_or_default();
            rows.push(json!({"vod_id":id,"vod_name":name,"vod_pic":self.image(picture)?,"vod_remarks":remark}));
        }
        Ok(rows)
    }
    fn filters(doc: &Html) -> Result<Value> {
        let groups = doc
            .select(&Self::selector("ul.list_filter > li > div"))
            .collect::<Vec<_>>();
        if groups.len() < 3 || groups.len() > 64 {
            bail!("Dm84 筛选分组结构无效");
        }
        let mut filters = Vec::new();
        for (index, key, name) in [(0, "type", "類型"), (1, "year", "時間"), (2, "by", "排序")]
        {
            let mut values = Vec::new();
            for anchor in groups[index].select(&Self::selector("a")) {
                let text = Self::node_text(anchor)?;
                if text.is_empty() {
                    continue;
                }
                if values.len() >= 512 {
                    bail!("Dm84 筛选数量超过预算");
                }
                let value = if key == "by" {
                    text.replace("按时间", "time")
                        .replace("按人气", "hits")
                        .replace("按评分", "score")
                } else {
                    text.clone()
                };
                values.push(json!({"n":text.replace('按',""),"v":value}));
            }
            filters.push(json!({"key":key,"name":name,"value":values}));
        }
        Ok(json!(filters))
    }
    async fn home(&self, request: &mut Request<'_>) -> Result<Value> {
        let html = self.fetch("/", true, request).await?;
        let classes = {
            let doc = Self::document(&html)?;
            let mut classes = Vec::new();
            for anchor in doc.select(&Self::selector("ul.nav_row > li > a")) {
                let href = anchor.value().attr("href").unwrap_or("");
                if !href.starts_with("/list") {
                    continue;
                }
                if classes.len() >= 64 {
                    bail!("Dm84 分类数量超过预算");
                }
                let id = href
                    .split('-')
                    .nth(1)
                    .and_then(|p| p.chars().next())
                    .context("Dm84 分类地址无效")?
                    .to_string();
                Self::segment(&id)?;
                let name = Self::node_text(anchor)?.chars().take(2).collect::<String>();
                if name.is_empty() {
                    bail!("Dm84 分类名称为空");
                }
                classes.push(json!({"type_id":id,"type_name":name}));
            }
            if classes.is_empty() {
                bail!("Dm84 首页没有分类");
            }
            classes
        };
        let mut filters = serde_json::Map::new();
        let mut recommendations = Vec::new();
        // The installed class intentionally reuses the last category document for recommendations.
        for class in &classes {
            let id = s(class, "type_id");
            let html = self
                .fetch(&format!("/list-{id}.html"), false, request)
                .await?;
            let doc = Self::document(&html)?;
            filters.insert(id, Self::filters(&doc)?);
            recommendations = self.cards(&doc)?;
        }
        Ok(json!({"class":classes,"filters":filters,"list":recommendations}))
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let tid = s(params, "tid");
        Self::segment(&tid)?;
        let pg = page(params)?;
        if !params["extend"].is_null() && !params["extend"].is_object() {
            bail!("Dm84 筛选必须为对象");
        }
        if params["extend"].as_object().is_some_and(|map| {
            map.keys()
                .any(|k| !matches!(k.as_str(), "type" | "year" | "by"))
        }) {
            bail!("Dm84 不支持该筛选字段");
        }
        let field = |name: &str| -> Result<String> {
            let value = &params["extend"][name];
            if !value.is_null() && !value.is_string() {
                bail!("Dm84 筛选值必须为字符串");
            }
            Self::field(value.as_str().unwrap_or(""))
        };
        let kind = field("type")?;
        let year = field("year")?;
        let by = field("by")?;
        let by = if by.is_empty() { "time" } else { &by };
        if !matches!(by, "time" | "hits" | "score") || year.chars().any(|c| !c.is_alphanumeric()) {
            bail!("Dm84 排序或年份筛选无效");
        }
        let kind: String = url::form_urlencoded::byte_serialize(kind.as_bytes()).collect();
        let path = format!("/show-{tid}--{by}-{kind}--{year}-{pg}.html");
        let html = self.fetch(&path, false, request).await?;
        let doc = Self::document(&html)?;
        Ok(json!({"list":self.cards(&doc)?}))
    }
    async fn search(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        if page(params)? != 1 {
            bail!("Dm84 安装版搜索没有分页协议，仅支持第一页");
        }
        let keyword = s(params, "key");
        if keyword.trim().is_empty() {
            bail!("Dm84 搜索关键词不能为空");
        }
        Self::field(&keyword)?;
        let query: String = url::form_urlencoded::byte_serialize(keyword.as_bytes()).collect();
        let html = self
            .fetch(&format!("/s----------.html?wd={query}"), false, request)
            .await?;
        let doc = Self::document(&html)?;
        Ok(json!({"list":self.cards(&doc)?}))
    }
    fn token(path: &str) -> String {
        format!("{TOKEN}{}", URL_SAFE_NO_PAD.encode(path))
    }
    fn input(params: &Value) -> Result<String> {
        let id = s(params, "id");
        if id.len() > 24 * 1024 {
            bail!("Dm84 剧集标识超过预算");
        }
        if let Some(token) = id.strip_prefix(TOKEN) {
            let bytes = URL_SAFE_NO_PAD
                .decode(token)
                .context("Dm84 剧集标识编码无效")?;
            String::from_utf8(bytes).context("Dm84 剧集标识不是 UTF-8")
        } else {
            Ok(id)
        }
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        Self::segment(&id)?;
        let html = self.fetch(&format!("/v/{id}"), false, request).await?;
        let doc = Self::document(&html)?;
        let name = Self::text(&doc, "h1.v_title")?;
        if name.is_empty() {
            bail!("Dm84 详情缺少标题");
        }
        let mut vod = json!({"vod_id":id,"vod_name":name,"vod_remarks":Self::text(&doc,"p.v_desc > span.desc")?});
        for (field, css) in [
            ("vod_pic", "meta[property='og:image']"),
            ("vod_area", "meta[name='og:video:area']"),
            ("type_name", "meta[name='og:video:class']"),
            ("vod_actor", "meta[name='og:video:actor']"),
            ("vod_content", "meta[property='og:description']"),
            ("vod_year", "meta[name='og:video:release_date']"),
            ("vod_director", "meta[name='og:video:director']"),
        ] {
            let raw = doc
                .select(&Self::selector(css))
                .next()
                .and_then(|e| e.value().attr("content"))
                .unwrap_or("");
            let value = if field == "vod_pic" {
                self.image(raw)?
            } else {
                Self::field(raw)?
            };
            vod[field] = json!(value);
        }
        let lines = doc
            .select(&Self::selector("ul.tab_control > li"))
            .collect::<Vec<_>>();
        let lists = doc
            .select(&Self::selector("ul.play_list"))
            .collect::<Vec<_>>();
        if lines.is_empty() || lines.len() != lists.len() || lines.len() > MAX_LINES {
            bail!("Dm84 详情播放分组缺失、不匹配或超过预算");
        }
        let mut from = Vec::new();
        let mut urls = Vec::new();
        let mut count = 0;
        for (line, list) in lines.into_iter().zip(lists) {
            let name = Self::node_text(line)?;
            if name.is_empty() {
                bail!("Dm84 播放线路缺少名称");
            }
            let anchors = list.select(&Self::selector("a")).collect::<Vec<_>>();
            if count + anchors.len() > MAX_ITEMS {
                bail!("Dm84 剧集数量超过预算");
            }
            count += anchors.len();
            let mut episodes = Vec::new();
            for anchor in anchors.into_iter().rev() {
                let name = Self::node_text(anchor)?;
                if name.is_empty() {
                    bail!("Dm84 剧集缺少名称");
                }
                let path = anchor.value().attr("href").context("Dm84 剧集缺少路径")?;
                self.checked_path(path)?;
                episodes.push(format!(
                    "{}{}{}",
                    Self::label(&name),
                    '$',
                    Self::token(path)
                ));
            }
            if episodes.is_empty() {
                bail!("Dm84 播放线路没有剧集");
            }
            from.push(Self::label(&name));
            urls.push(episodes.join("#"));
        }
        vod["vod_play_from"] = json!(from.join("$$$"));
        vod["vod_play_url"] = json!(urls.join("$$$"));
        Ok(json!({"list":[vod]}))
    }
    async fn isolated(
        address: Url,
        headers: Value,
        body: Option<(Vec<u8>, &'static str)>,
        request: &mut Request<'_>,
    ) -> Result<Vec<u8>> {
        // Only verified same-origin iframe requests may establish their own Origin/Referer.
        // Temporarily remove configured credentials while retaining the shared request budget.
        let original_headers = std::mem::replace(&mut request.headers, json!({}));
        let original_origin = std::mem::replace(&mut request.header_origin, address.origin());
        let method = if body.is_some() {
            reqwest::Method::POST
        } else {
            reqwest::Method::GET
        };
        let result = request
            .send_bytes(address, &headers, method, body, MAX_RESPONSE_BYTES)
            .await;
        request.headers = original_headers;
        request.header_origin = original_origin;
        result.map(|(body, _)| body)
    }
    fn hhjx_playback(iframe: &Url, media: &str) -> Result<Value> {
        Self::field(media)?;
        let target = Url::parse(media).context("Dm84 媒体地址无效")?;
        validate_url(&target)?;
        let path = target.path().to_ascii_lowercase();
        let hls = path.ends_with(".m3u8") || path.ends_with("/m3u8");
        let headers =
            json!({"User-Agent":UA,"Referer":format!("{}/",iframe.origin().ascii_serialization())});
        let mut playback = json!({"parse":0,"url":media,"header":headers});
        if hls {
            playback["type"] = json!("m3u8");
            playback["hlsTransform"] = json!({"kind":"dm84-ts-prefix-v1"});
        }
        Ok(playback)
    }
    fn hhjx_iframe_input(iframe: &Url) -> Result<String> {
        if iframe.scheme() != "https"
            || iframe.host_str() != Some("hhjx.hhplayer.com")
            || iframe.port_or_known_default() != Some(443)
            || iframe.path() != "/"
        {
            bail!("Dm84 外域 iframe 未经信任；未请求网页或远程解析");
        }
        let mut inputs = iframe.query_pairs().filter(|(key, _)| key == "url");
        let input = inputs
            .next()
            .filter(|(_, value)| !value.is_empty())
            .context("Dm84 HHJX 缺少本地可解析的 url")?
            .1
            .into_owned();
        if inputs.next().is_some() {
            bail!("Dm84 HHJX url 参数重复");
        }
        Self::field(&input)?;
        Ok(input)
    }
    fn hhjx_local_input(input: &str) -> Result<(String, bool)> {
        const GAP: &str = "Dm84 HHJX 远程通用解析尚未迁移；仅支持本地已知直链和优酷视频地址";
        Self::field(input)?;
        let address = Url::parse(input).context(GAP)?;
        validate_url(&address).context(GAP)?;
        if address.scheme() == "https"
            && address.host_str() == Some("v.youku.com")
            && address.port_or_known_default() == Some(443)
            && let Some(vid) = address
                .path()
                .strip_prefix("/v_show/id_")
                .and_then(|value| value.strip_suffix(".html"))
        {
            if !(3..=128).contains(&vid.len())
                || !vid
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'='))
            {
                bail!("{GAP}");
            }
            return Ok((vid.to_owned(), true));
        }
        // Bootstrap input is a general parser target, not an authenticated media result.
        // Recognize only explicit public media paths; never POST unknown targets elsewhere.
        let public_host = matches!(address.host(), Some(url::Host::Domain(host))
            if host.contains('.') && !host.ends_with(".localhost") && !host.ends_with(".local")
                && !host.ends_with(".localdomain"));
        let path = address.path().to_ascii_lowercase();
        if address.scheme() != "https"
            || !public_host
            || !(path.ends_with(".m3u8")
                || path.ends_with("/m3u8")
                || path.ends_with(".mp4")
                || path.ends_with(".webm"))
        {
            bail!("{GAP}");
        }
        Ok((input.to_owned(), false))
    }
    async fn hhjx_local(iframe: &Url, input: &str, request: &mut Request<'_>) -> Result<Value> {
        let (input, is_youku) = Self::hhjx_local_input(input)?;
        let media = if is_youku {
            youku::resolve(&input, request).await?
        } else {
            input
        };
        Self::hhjx_playback(iframe, &media)
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let path = Self::input(params)?;
        let episode = self.checked_path(&path)?;
        let html = self.fetch(&path, false, request).await?;
        let iframe = {
            let doc = Self::document(&html)?;
            let raw = doc
                .select(&Self::selector("iframe"))
                .next()
                .and_then(|e| e.value().attr("src"))
                .filter(|v| !v.is_empty())
                .context("Dm84 播放页缺少 iframe")?;
            Self::field(raw)?;
            let iframe = episode.join(raw).context("Dm84 iframe 地址无效")?;
            validate_url(&iframe)?;
            iframe
        };
        if iframe.origin() != self.base.origin() {
            // The known HHJX URL carries its input in the query. Inspect it locally,
            // without leaking that input through even an initial iframe GET.
            let input = Self::hhjx_iframe_input(&iframe)?;
            return Self::hhjx_local(&iframe, &input, request).await;
        }
        let bytes = Self::isolated(iframe.clone(), json!({"User-Agent":UA}), None, request).await?;
        let text = crate::http::decode(&bytes, "text/html; charset=utf-8");
        let (variables, bootstrap) = {
            let doc = Self::document(&text)?;
            let mut variables = None;
            let mut bootstrap = None;
            for script in doc.select(&Self::selector("script")) {
                let text = script.text().collect::<String>();
                if let Some(raw) = text.trim().strip_prefix("window.__HHJX_BOOTSTRAP__") {
                    if bootstrap.is_some() {
                        bail!("Dm84 HHJX bootstrap 重复");
                    }
                    let raw = raw
                        .trim_start()
                        .strip_prefix('=')
                        .context("Dm84 HHJX bootstrap 不是 JSON 赋值")?
                        .trim()
                        .trim_end_matches(';')
                        .trim();
                    let value: Value =
                        serde_json::from_str(raw).context("Dm84 HHJX bootstrap 不是合法 JSON")?;
                    if !value.is_object()
                        || value
                            .get("error")
                            .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
                    {
                        bail!("Dm84 HHJX 上游返回错误");
                    }
                    let url = value["url"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .context("Dm84 HHJX 缺少 url")?;
                    Self::field(url)?;
                    bootstrap = Some(url.to_owned());
                    continue;
                }
                if text.contains("key") && text.contains("url") {
                    let fields = VARIABLES
                        .iter()
                        .map(|pattern| {
                            let value = pattern
                                .captures(&text)
                                .and_then(|c| c.get(1))
                                .context("Dm84 iframe 变量协议不完整")?;
                            Self::field(value.as_str())
                        })
                        .collect::<Result<Vec<_>>>();
                    variables = Some(fields);
                }
            }
            (variables, bootstrap)
        };
        if let Some(input) = bootstrap {
            return Self::hhjx_local(&iframe, &input, request).await;
        }
        let fields =
            variables.context("Dm84 iframe 需要未迁移的网页解析；未执行脚本或远程兜底")??;
        // The installed Dm84 content protocol posts these escaped strings verbatim.
        // Restrict it to the configured source origin and forbid injected form fields.
        if fields.iter().any(|value| value.contains('&')) {
            bail!("Dm84 iframe 表单字段含有未转义分隔符");
        }
        let body = ["url", "t", "key", "act", "play"]
            .into_iter()
            .zip(fields)
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("&")
            .into_bytes();
        let mut api = iframe.clone();
        api.set_path("/api.php");
        api.set_query(None);
        api.set_fragment(None);
        let origin = iframe.origin().ascii_serialization();
        let mut headers = json!({"accept":"application/json, text/javascript, */*; q=0.01","accept-language":"zh-CN,zh;q=0.9,en;q=0.8","origin":origin,"priority":"u=1, i","sec-ch-ua":"\"Not/A)Brand\";v=\"8\", \"Chromium\";v=\"126\", \"Google Chrome\";v=\"126\"","sec-ch-ua-mobile":"?0","sec-ch-ua-platform":"\"Windows\"","sec-fetch-dest":"empty","sec-fetch-mode":"cors","sec-fetch-site":"same-origin","user-agent":UA,"x-requested-with":"XMLHttpRequest","referer":iframe.as_str()});
        if iframe.origin() == self.base.origin() {
            let cookie = self.cookie().await;
            if !cookie.is_empty() {
                headers["Cookie"] = json!(cookie);
            }
        }
        let bytes = Self::isolated(
            api,
            headers,
            Some((body, "application/x-www-form-urlencoded; charset=UTF-8")),
            request,
        )
        .await?;
        let response: Value =
            serde_json::from_slice(&bytes).context("Dm84 iframe 接口未返回合法 JSON")?;
        let raw = response["url"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("Dm84 iframe 接口没有可播放地址；未返回网页兜底")?;
        Self::field(raw)?;
        let media = http_media(raw)?;
        let target = Url::parse(&media).context("Dm84 媒体地址无效")?;
        let mut headers = Self::browser();
        if target.origin() == self.base.origin() {
            let cookie = self.cookie().await;
            if !cookie.is_empty() {
                headers["Cookie"] = json!(cookie);
            }
        }
        Ok(json!({"parse":0,"url":media,"header":headers}))
    }
}
impl SourceAdapter for Dm84 {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" => self.home(request).await,
                "homeVideo" => Ok(json!({"list":[]})),
                "category" => self.category(params, request).await,
                "search" => self.search(params, request).await,
                "detail" => self.detail(params, request).await,
                "player" => self.player(params, request).await,
                _ => bail!("Dm84 不支持 {method} 能力"),
            }
        })
    }
}

#[cfg(test)]
mod local_playback_tests {
    use super::*;
    use axum::{Router, http::Uri, response::IntoResponse, routing::any};
    use std::sync::{Arc, Mutex as SyncMutex};

    const MEDIA: &str = "https://media.invalid/master.M3U8?sig=a%2Fb+raw&x=1%26two";

    fn iframe() -> Url {
        Url::parse("https://hhjx.hhplayer.com/?url=fixture-private").unwrap()
    }

    #[test]
    fn known_hhjx_iframe_input_is_read_locally_once_and_rejects_other_origins() {
        let mut address = iframe();
        address.set_query(None);
        address.query_pairs_mut().append_pair("url", MEDIA);
        assert_eq!(Dm84::hhjx_iframe_input(&address).unwrap(), MEDIA);
        for raw in [
            "http://hhjx.hhplayer.com/?url=opaque",
            "https://hhjx.hhplayer.com:444/?url=opaque",
            "https://hhjx.hhplayer.com.evil.invalid/?url=opaque",
            "https://evil.invalid/?url=opaque",
            "https://hhjx.hhplayer.com/api/parse?url=opaque",
            "https://hhjx.hhplayer.com/?url=one&url=two",
            "https://hhjx.hhplayer.com/?other=opaque",
        ] {
            assert!(Dm84::hhjx_iframe_input(&Url::parse(raw).unwrap()).is_err());
        }
    }

    #[test]
    fn local_hhjx_extracts_only_official_youku_ids_or_explicit_public_media_paths() {
        assert_eq!(
            Dm84::hhjx_local_input("https://v.youku.com/v_show/id_Xfixture==.html?spm=ignored")
                .unwrap(),
            ("Xfixture==".to_owned(), true)
        );
        for media in [
            MEDIA,
            "https://media.invalid/m3u8",
            "https://media.invalid/file.mp4",
            "https://media.invalid/file.webm",
        ] {
            assert_eq!(
                Dm84::hhjx_local_input(media).unwrap(),
                (media.to_owned(), false)
            );
        }
        for input in [
            "opaque-encrypted-token",
            "https://media.invalid/watch?id=private",
            "https://v.youku.com.evil.invalid/v_show/id_Xfixture.html",
            "https://v.youku.com/v_show/id_Xfixture%26private.html",
            "https://v.youku.com/v_show/id_x.html",
            "http://media.invalid/file.mp4",
            "https://127.0.0.1/file.mp4",
            "https://[::1]/file.mp4",
            "https://localhost/file.mp4",
            "https://service.local/file.mp4",
            "https://service.localhost/file.mp4",
            "https://user:fixture-private@media.invalid/file.mp4",
            "https://media.invalid/file.mp4#fixture-private",
        ] {
            let error = format!("{:#}", Dm84::hhjx_local_input(input).unwrap_err());
            assert!(error.contains("尚未迁移"));
            assert!(!error.contains("fixture-private"));
        }
    }

    #[test]
    fn known_hls_stays_direct_with_native_transform_and_no_remote_proxy() {
        for media in [MEDIA, "https://media.invalid/m3u8?sig=a%2Fb+raw&x=1%26two"] {
            let result = Dm84::hhjx_playback(&iframe(), media).unwrap();
            assert_eq!(result["parse"], 0);
            assert_eq!(result["url"], media);
            assert_eq!(result["type"], "m3u8");
            assert_eq!(result["hlsTransform"], json!({"kind":"dm84-ts-prefix-v1"}));
            assert_eq!(
                result["header"],
                json!({"User-Agent":UA,"Referer":"https://hhjx.hhplayer.com/"})
            );
            assert!(!result.to_string().contains("fixture-private"));
            assert!(!result.to_string().contains("/getts"));
        }
        let media = "https://media.invalid/file.mp4?sig=a%2Fb+raw";
        let result = Dm84::hhjx_playback(&iframe(), media).unwrap();
        assert_eq!(result["url"], media);
        assert!(result["hlsTransform"].is_null());
        for input in [
            "",
            "/relative.m3u8",
            "javascript:fixture-private",
            "https://user:fixture-private@media.invalid/file.m3u8",
            "https://media.invalid/file.m3u8#fixture-private",
        ] {
            assert!(Dm84::hhjx_playback(&iframe(), input).is_err());
        }
    }

    #[tokio::test]
    async fn official_youku_input_reaches_shared_budget_without_general_parser_request() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let calls = Arc::new(SyncMutex::new(Vec::new()));
        let router = Router::new().fallback(any({
            let calls = calls.clone();
            move |uri: Uri| {
                let calls = calls.clone();
                async move {
                    calls.lock().unwrap().push(uri.path().to_owned());
                    match uri.path() {
                        "/p/episode.html" => "<iframe src='/embed'></iframe>".into_response(),
                        "/embed" => r#"<script>window.__HHJX_BOOTSTRAP__={"url":"https://v.youku.com/v_show/id_Xfixture==.html"};</script>"#.into_response(),
                        _ => axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                    }
                }
            }
        }));
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let site = json!({"spiderClass":"com.github.catvod.spider.Dm84","ext":base,"header":{"Authorization":"fixture-private"}});
        let cancel = CancellationToken::new();
        let mut request = Request::new(&site, 2.0, &cancel).unwrap();
        request.remaining = 2;
        let original = request.headers.clone();
        let error = Dm84::new(&site)
            .unwrap()
            .player(&json!({"id":"/p/episode.html"}), &mut request)
            .await
            .unwrap_err();
        task.abort();
        assert_eq!(request.remaining, 0);
        assert_eq!(request.headers, original);
        assert_eq!(*calls.lock().unwrap(), ["/p/episode.html", "/embed"]);
        assert!(format!("{error:#}").contains("HTTP 请求预算"));
        assert!(!format!("{error:#}").contains("fixture-private"));
    }
}
