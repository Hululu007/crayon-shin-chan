// Independently implements the Czsapp HTTP/HTML protocol described by:
// https://github.com/gzlinz2/TVBox-jar/blob/39482d28784bcef514874394b898fcd132058230/app/src/main/java/com/github/catvod/spider/Czsapp.java
// JavaScript text is parsed as data; no script or external runtime is executed.
use super::*;
use aes::cipher::{
    BlockDecryptMut, BlockEncryptMut, KeyIvInit,
    block_padding::{NoPadding, Pkcs7},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use scraper::{Html, Selector};
use std::{collections::HashSet, sync::LazyLock};

static ENCRYPTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)["']([A-Za-z0-9+/=\s]+)["']\s*;\s*var\s+[\w$]+\s*=\s*function\s+dncry.*?md5\.enc\.Utf8\.parse\(["']([\w]+)["']\).*?md5\.enc\.Utf8\.parse\(["']?(\d+)["']?\)"#).expect("constant player pattern")
});
static QUOTED_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)\bvideo\s*:\s*\{\s*url\s*:\s*("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')"#)
        .expect("constant video pattern")
});
static SUBTITLE_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)\bsubtitle\s*:\s*\{\s*url\s*:\s*("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')"#)
        .expect("constant subtitle pattern")
});
static IFRAME_MEDIA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)\bsrc\s*:\s*("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')"#)
        .expect("constant iframe pattern")
});
static PAGE_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/page/(\d+)").expect("constant pagination pattern"));

pub(super) struct Czsapp {
    base: Url,
}
impl Czsapp {
    pub fn new(site: &Value) -> Result<Self> {
        let mut config = site.clone();
        let ext = s(site, "ext");
        if s(&site["native"], "baseUrl").is_empty() && !ext.is_empty() {
            if !crate::http::is_http_url(&ext) {
                bail!("Czsapp ext 必须是 HTTP 站点地址");
            }
            config["native"] = json!({"baseUrl":ext});
        }
        Ok(Self {
            base: base_url(&config, "baseUrl", "https://czspp.com/")?,
        })
    }
    fn selector(css: &str) -> Selector {
        Selector::parse(css).expect("constant source selector")
    }
    fn document(html: &str) -> Result<Html> {
        let doc = Html::parse_document(html);
        let title = Self::text(&doc, "title").to_ascii_lowercase();
        if doc
            .select(&Self::selector(
                "#challenge-form, #cf-challenge-running, .cf-browser-verification",
            ))
            .next()
            .is_some()
            || title.contains("just a moment")
            || title == "loading..."
        {
            bail!("Czsapp 返回验证或跳转页面，不能读取业务内容");
        }
        Ok(doc)
    }
    fn text(doc: &Html, css: &str) -> String {
        doc.select(&Self::selector(css))
            .flat_map(|node| node.text())
            .collect::<String>()
            .trim()
            .to_owned()
    }
    fn headers(&self) -> Value {
        json!({"User-Agent":DEFAULT_UA,"Referer":self.base.as_str()})
    }
    fn address(&self, value: &str) -> Result<Url> {
        let url = self.base.join(value)?;
        validate_url(&url)?;
        if url.origin() != self.base.origin() {
            bail!("Czsapp 页面地址越过源站点");
        }
        Ok(url)
    }
    fn public_address(&self, value: &str, current: &Url) -> Result<Url> {
        let url = current.join(value)?;
        validate_url(&url)?;
        if url.origin() != self.base.origin() {
            let host = url.host_str().context("Czsapp 外部地址没有域名")?;
            if url.scheme() != "https"
                || url.port_or_known_default() != Some(443)
                || host == "localhost"
                || host.ends_with(".localhost")
                || host.ends_with(".local")
                || host.parse::<std::net::IpAddr>().is_ok()
            {
                bail!("Czsapp 外部地址必须是公开 HTTPS 域名");
            }
        }
        Ok(url)
    }
    fn path_id<'a>(path: &'a str, prefix: &str, suffix: &str) -> Option<&'a str> {
        let (_, tail) = path.rsplit_once(prefix)?;
        let id = tail.strip_suffix(suffix)?;
        (!id.is_empty()
            && id.len() <= 256
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')))
        .then_some(id)
    }
    fn cards(&self, doc: &Html) -> Result<Vec<Value>> {
        let mut seen = HashSet::new();
        let mut list = Vec::new();
        for card in doc.select(&Self::selector("div.mi_ne_kd > ul > li")) {
            let Some(anchor) = card.select(&Self::selector("a[href]")).next() else {
                continue;
            };
            let url = self.address(anchor.value().attr("href").unwrap_or(""))?;
            let Some(id) = Self::path_id(url.path(), "/movie/", ".html") else {
                continue;
            };
            if !seen.insert(id.to_owned()) {
                continue;
            }
            let Some(img) = card.select(&Self::selector("img")).next() else {
                continue;
            };
            let name = img.value().attr("alt").unwrap_or("").trim();
            if name.is_empty() {
                bail!("Czsapp 影片缺少标题");
            }
            let cover = img
                .value()
                .attr("data-original")
                .filter(|s| !s.is_empty())
                .or_else(|| img.value().attr("src"))
                .unwrap_or("");
            let pic = if cover.is_empty() {
                String::new()
            } else {
                self.public_address(cover, &self.base)?.to_string()
            };
            let remarks = card
                .select(&Self::selector("div.hdinfo > span, .jidi span"))
                .flat_map(|n| n.text())
                .collect::<String>();
            list.push(json!({"vod_id":id,"vod_name":name,"vod_pic":pic,"vod_remarks":remarks}));
        }
        Ok(list)
    }
    fn classes(&self, doc: &Html) -> Result<Vec<Value>> {
        let mut seen = HashSet::new();
        let mut classes = Vec::new();
        for node in doc.select(&Self::selector(".navlist > li > a[href]")) {
            let href = node.value().attr("href").unwrap_or("");
            let Ok(url) = self.address(href) else {
                continue;
            };
            let Some(id) = url.path().strip_prefix(self.base.path()) else {
                continue;
            };
            let id = id.trim_matches('/');
            let name = node.text().collect::<String>().trim().to_owned();
            if id.is_empty()
                || name.is_empty()
                || url.query().is_some()
                || !seen.insert(id.to_owned())
            {
                continue;
            }
            classes.push(json!({"type_id":id,"type_name":name}));
        }
        Ok(classes)
    }
    fn page_count(doc: &Html, page: usize) -> usize {
        doc.select(&Self::selector("div.pagenavi_txt a[href]"))
            .filter_map(|a| {
                PAGE_NUMBER
                    .captures(a.value().attr("href")?)
                    .and_then(|c| c[1].parse::<usize>().ok())
            })
            .max()
            .unwrap_or(page)
            .max(page)
    }
    fn next_page(&self, doc: &Html, current: &Url) -> Result<Option<Url>> {
        for node in doc.select(&Self::selector("a[rel=next], .pagenavi_txt a, a.next")) {
            let text = node.text().collect::<String>();
            if (node.value().attr("rel") == Some("next")
                || node.value().classes().any(|c| c == "next")
                || text.contains("下一页"))
                && let Some(href) = node.value().attr("href")
            {
                let url = current.join(href)?;
                validate_url(&url)?;
                if url.origin() != self.base.origin() {
                    bail!("Czsapp 分页越过源站点");
                }
                return Ok(Some(url));
            }
        }
        Ok(None)
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        if !id.bytes().all(|c| c.is_ascii_digit()) {
            bail!("Czsapp 详情 ID 必须为数字");
        }
        let html = request
            .text(self.address(&format!("movie/{id}.html"))?, &self.headers())
            .await?;
        let doc = Self::document(&html)?;
        let name = Self::text(&doc, "div.moviedteail_tt > h1");
        if name.is_empty() {
            bail!("Czsapp 详情缺少标题");
        }
        let mut vod =
            json!({"vod_id":id,"vod_name":name,"vod_content":Self::text(&doc,"div.yp_context")});
        if let Some(pic) = doc
            .select(&Self::selector("div.dyimg > img"))
            .next()
            .and_then(|n| n.value().attr("src"))
        {
            vod["vod_pic"] = json!(self.public_address(pic, &self.base)?.to_string());
        }
        for item in doc.select(&Self::selector("ul.moviedteail_list > li")) {
            let field = item.text().collect::<String>();
            let Some((key, value)) = field.split_once(['：', ':']) else {
                continue;
            };
            let key = match key.trim() {
                "类型" => "type_name",
                "地区" => "vod_area",
                "年份" => "vod_year",
                "导演" => "vod_director",
                "主演" => "vod_actor",
                "豆瓣" => "vod_remarks",
                _ => continue,
            };
            vod[key] = json!(value.trim());
        }
        let mut episodes = Vec::new();
        let mut seen = HashSet::new();
        for item in doc.select(&Self::selector("div.paly_list_btn > a[href]")) {
            let url = self.address(item.value().attr("href").unwrap_or(""))?;
            let Some(play) = Self::path_id(url.path(), "/v_play/", ".html") else {
                continue;
            };
            if !seen.insert(play.to_owned()) {
                continue;
            }
            let name = item.text().collect::<String>().trim().to_owned();
            if name.is_empty() || name.contains(['#', '$']) {
                bail!("Czsapp 剧集名称无效");
            }
            episodes.push(format!("{name}${play}"));
        }
        if episodes.is_empty() {
            bail!("Czsapp 详情没有播放剧集");
        }
        vod["vod_play_from"] = json!("厂长资源");
        vod["vod_play_url"] = json!(episodes.join("#"));
        Ok(json!({"list":[vod]}))
    }
    fn quoted(value: &str) -> Result<String> {
        if value.starts_with('"') {
            return serde_json::from_str(value).context("Czsapp URL 字符串无效");
        }
        let body = value
            .strip_prefix("'")
            .and_then(|s| s.strip_suffix("'"))
            .context("Czsapp URL 缺少引号")?;
        let mut out = String::new();
        let mut chars = body.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next().context("Czsapp URL 转义不完整")? {
                    '\\' => out.push('\\'),
                    '\'' => out.push('\''),
                    '"' => out.push('"'),
                    '/' => out.push('/'),
                    _ => bail!("Czsapp URL 使用未支持转义"),
                }
            } else {
                out.push(c)
            }
        }
        Ok(out)
    }
    fn variable(html: &str, name: &str) -> Result<String> {
        let pattern = Regex::new(&format!(
            r#"\bvar\s+{}\s*=\s*("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')"#,
            regex::escape(name)
        ))?;
        let matched = pattern
            .captures(html)
            .context("Czsapp iframe 缺少协议字段")?;
        Self::quoted(&matched[1])
    }
    fn decrypt(mut bytes: Vec<u8>, key: &[u8], iv: &[u8]) -> Result<Vec<u8>> {
        if iv.len() != 16 || bytes.is_empty() || !bytes.len().is_multiple_of(16) {
            bail!("Czsapp AES 参数或密文长度无效");
        }
        let plaintext = match key.len() {
            16 => cbc::Decryptor::<aes::Aes128>::new_from_slices(key, iv)
                .expect("validated AES sizes")
                .decrypt_padded_mut::<Pkcs7>(&mut bytes),
            24 => cbc::Decryptor::<aes::Aes192>::new_from_slices(key, iv)
                .expect("validated AES sizes")
                .decrypt_padded_mut::<Pkcs7>(&mut bytes),
            32 => cbc::Decryptor::<aes::Aes256>::new_from_slices(key, iv)
                .expect("validated AES sizes")
                .decrypt_padded_mut::<Pkcs7>(&mut bytes),
            _ => bail!("Czsapp AES 密钥长度无效"),
        }
        .map_err(|_| anyhow::anyhow!("Czsapp AES 解密或填充校验失败"))?;
        Ok(plaintext.to_vec())
    }
    async fn iframe(&self, address: Url, request: &mut Request<'_>) -> Result<String> {
        if address.origin() != self.base.origin() {
            bail!("Czsapp 外域 iframe 解析分支未原生迁移");
        }
        let html = request.text(address.clone(), &self.headers()).await?;
        Self::document(&html)?;
        if let Ok(time) = Self::variable(&html, "time") {
            let target = Self::variable(&html, "url")?;
            let mut player = address.join("/player.php")?;
            player
                .query_pairs_mut()
                .extend_pairs([("time", time.as_str()), ("url", target.as_str())]);
            let page = request.text(player, &self.headers()).await?;
            Self::document(&page)?;
            let fvkey = Self::variable(&page, "fvkey")?;
            if fvkey.len() > 4096 || fvkey.is_empty() || fvkey.len() % 16 != 0 {
                bail!("Czsapp iframe fvkey 长度无效");
            }
            let key = format!("{:x}", md5::compute(fvkey.as_bytes()));
            let mut bytes = fvkey.as_bytes().to_vec();
            let len = bytes.len();
            let encrypted =
                cbc::Encryptor::<aes::Aes256>::new_from_slices(key.as_bytes(), b"UVE1NTY4MDY2NQ==")
                    .expect("protocol-defined AES sizes")
                    .encrypt_padded_mut::<NoPadding>(&mut bytes, len)
                    .map_err(|_| anyhow::anyhow!("Czsapp iframe 参数加密失败"))?;
            let form = vec![
                ("url".to_owned(), target),
                ("time".to_owned(), Self::variable(&page, "time")?),
                ("ua".to_owned(), Self::variable(&page, "ua")?),
                ("cip".to_owned(), Self::variable(&page, "cip")?),
                ("vkey".to_owned(), Self::variable(&page, "vkey")?),
                ("fvkey".to_owned(), STANDARD.encode(encrypted)),
            ];
            let data = request
                .post_form(address.join("/xmflv-1.SVG")?, &self.headers(), &form)
                .await?;
            return http_media(&s(&data, "url"));
        }
        let matched = IFRAME_MEDIA
            .captures(&html)
            .context("Czsapp iframe 播放器缺少媒体地址")?;
        Ok(self
            .public_address(&Self::quoted(&matched[1])?, &address)?
            .to_string())
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = s(params, "id");
        if id.is_empty()
            || id.len() > 256
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            bail!("Czsapp 播放器 ID 无效");
        }
        let address = self.address(&format!("v_play/{id}.html"))?;
        let html = request.text(address.clone(), &self.headers()).await?;
        Self::document(&html)?;
        let (media, subtitle) = if let Some(capture) = ENCRYPTED.captures(&html) {
            let bytes = STANDARD
                .decode(
                    capture[1]
                        .bytes()
                        .filter(|c| !c.is_ascii_whitespace())
                        .collect::<Vec<_>>(),
                )
                .context("Czsapp 播放器密文不是 Base64")?;
            let plain = String::from_utf8(Self::decrypt(
                bytes,
                capture[2].as_bytes(),
                capture[3].as_bytes(),
            )?)
            .context("Czsapp 播放器明文不是 UTF-8")?;
            let media = QUOTED_URL
                .captures(&plain)
                .context("Czsapp 播放器明文没有媒体地址")?;
            let media = Self::quoted(&media[1])?;
            let subtitle = SUBTITLE_URL
                .captures(&plain)
                .map(|v| Self::quoted(&v[1]))
                .transpose()?
                .filter(|s| !s.is_empty());
            (media, subtitle)
        } else {
            let iframe = {
                let doc = Self::document(&html)?;
                doc.select(&Self::selector("iframe.viframe[src]"))
                    .next()
                    .and_then(|n| n.value().attr("src"))
                    .map(str::to_owned)
                    .context("Czsapp 播放器没有受支持的 AES 或 iframe 协议")?
            };
            (
                self.iframe(self.public_address(&iframe, &address)?, request)
                    .await?,
                None,
            )
        };
        let mut out = json!({"parse":0,"url":http_media(&media)?,"header":self.headers()});
        if let Some(subtitle) = subtitle {
            let result = async {
                subtitles::load(
                    self.public_address(&subtitle, &address)?,
                    &self.headers(),
                    request,
                )
                .await
            }
            .await;
            match result {
                Ok(value) => {
                    out["subt"] = json!(value);
                    out["subf"] = json!("/vtt/utf-8");
                }
                Err(error) if request.cancel.is_cancelled() => return Err(error),
                Err(error) => {
                    out["subt"] = Value::Null;
                    out["subtitleError"] = json!(format!("{error:#}"));
                }
            }
        }
        Ok(out)
    }
}

impl SourceAdapter for Czsapp {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" | "homeVideo" => {
                    let html = request.text(self.base.clone(), &self.headers()).await?;
                    let doc = Self::document(&html)?;
                    let list = self.cards(&doc)?;
                    if list.is_empty() {
                        bail!("Czsapp 首页没有影片，页面结构可能已变化");
                    }
                    let mut out = json!({"list":list});
                    if method == "home" {
                        let classes = self.classes(&doc)?;
                        if classes.is_empty() {
                            bail!("Czsapp 首页没有分类");
                        }
                        out["class"] = json!(classes);
                    }
                    Ok(out)
                }
                "category" => {
                    let id = s(params, "tid");
                    if id.is_empty()
                        || id.len() > 256
                        || !id
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'/'))
                        || id.split('/').any(str::is_empty)
                    {
                        bail!("Czsapp 分类 ID 无效");
                    }
                    let page = page(params)?;
                    let html = request
                        .text(self.address(&format!("{id}/page/{page}"))?, &self.headers())
                        .await?;
                    let doc = Self::document(&html)?;
                    Ok(
                        json!({"page":page,"pagecount":Self::page_count(&doc,page),"limit":24,"list":self.cards(&doc)?}),
                    )
                }
                "search" => {
                    let key = s(params, "key");
                    if key.trim().is_empty() || key.len() > 2048 {
                        bail!("搜索词为空或过长");
                    }
                    let target = page(params)?;
                    let mut url = self.address("xssearch")?;
                    url.query_pairs_mut().append_pair("q", &key);
                    let mut visited = HashSet::new();
                    for page in 1..=target {
                        if !visited.insert(url.to_string()) {
                            bail!("Czsapp 搜索分页循环");
                        }
                        let html = request.text(url.clone(), &self.headers()).await?;
                        let next;
                        {
                            let doc = Self::document(&html)?;
                            next = self.next_page(&doc, &url)?;
                            if page == target {
                                return Ok(
                                    json!({"page":page,"pagecount":if next.is_some(){page+1}else{page},"list":self.cards(&doc)?}),
                                );
                            }
                        }
                        url = next.context("Czsapp 搜索没有请求的后续页")?;
                    }
                    bail!("Czsapp 搜索页数无效")
                }
                "detail" => self.detail(params, request).await,
                "player" => self.player(params, request).await,
                _ => bail!("Czsapp 不支持 {method} 能力"),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::get};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn external_iframe_is_rejected_before_any_https_proxy_request() {
        let source_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/cz/", source_listener.local_addr().unwrap());
        let source_requests = Arc::new(AtomicUsize::new(0));
        let app = Router::new().route(
            "/cz/v_play/external.html",
            get({
                let source_requests = source_requests.clone();
                move || {
                    source_requests.fetch_add(1, Ordering::SeqCst);
                    async {
                        "<iframe class='viframe' src='https://parser.invalid/embed?url=https%3A%2F%2Fmedia.invalid%2Fraw'></iframe>"
                    }
                }
            }),
        );
        let source_task = tokio::spawn(async move {
            axum::serve(source_listener, app).await.unwrap();
        });

        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_url = format!("http://{}", proxy_listener.local_addr().unwrap());
        let proxy_requests = Arc::new(Mutex::new(Vec::new()));
        let proxy_task = tokio::spawn({
            let proxy_requests = proxy_requests.clone();
            async move {
                loop {
                    let (mut socket, _) = proxy_listener.accept().await.unwrap();
                    let mut bytes = [0; 4096];
                    let length = socket.read(&mut bytes).await.unwrap();
                    let first_line = String::from_utf8_lossy(&bytes[..length])
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_owned();
                    proxy_requests.lock().unwrap().push(first_line);
                    socket
                        .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await
                        .unwrap();
                }
            }
        });
        let site = json!({
            "spiderClass":"com.github.catvod.spider.Czsapp",
            "native":{"baseUrl":base}
        });
        let cancel = CancellationToken::new();
        let mut request = Request::new(&site, 5.0, &cancel).unwrap();
        // Only HTTPS uses the rejecting local proxy; no public DNS or TLS is needed.
        request.client = Client::builder()
            .proxy(reqwest::Proxy::https(proxy_url).unwrap())
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let source = Czsapp::new(&site).unwrap();
        let result = source.player(&json!({"id":"external"}), &mut request).await;
        source_task.abort();
        proxy_task.abort();
        assert!(source_task.await.unwrap_err().is_cancelled());
        assert!(proxy_task.await.unwrap_err().is_cancelled());

        let error = result.unwrap_err();
        let proxy_requests = proxy_requests.lock().unwrap();
        assert!(
            proxy_requests.is_empty(),
            "external iframe requests must be rejected before CONNECT: {proxy_requests:?}; {error:#}"
        );
        let error = format!("{error:#}");
        assert!(error.contains("外域 iframe"), "{error}");
        assert!(error.contains("未原生迁移"), "{error}");
        assert_eq!(source_requests.load(Ordering::SeqCst), 1);
        assert_eq!(request.remaining, MAX_HTTP_REQUESTS - 1);
    }
}
