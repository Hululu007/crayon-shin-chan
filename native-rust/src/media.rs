use crate::{
    catalogue::Catalogue,
    http::{DEFAULT_UA, header_map, match_headers},
    media_probe::{SAMPLE_LIMIT, identify, normalized_mime},
    model::{array, merge, now, number, s},
    spider,
};
use anyhow::{Context, Result, bail};
use axum::{
    Router,
    body::Body,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::{StreamExt, stream};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

mod dash_manifest;
mod download_address;
mod ed2k;
pub(crate) mod flv_segments;
mod hls_context;
mod hls_manifest;
mod local_file;
mod native_context;
mod rtmp;
mod rtsp;
mod torrent;
mod torrent_context;
mod transport_context;
mod ts_prefix;
mod udp_ts;

static MEDIA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\.(m3u8|mp4|flv|mkv|ts|m2ts|mts|mov|avi|webm|m4v|mpd|mp3|m4a|aac|flac|ogg|opus|wav)([?#]|$)")
        .expect("constant regex")
});
static NON_MEDIA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\.(js|mjs|cjs|css|json|xml|html?|png|jpe?g|gif|webp|svg|ico|woff2?|ttf|eot|map|txt|apk|zip)([?#]|$)").expect("constant regex")
});
static DIRECT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(https?|rtmp|rtsp|udp|rtp|file)://").expect("constant regex")
});
pub fn is_direct(input: &str) -> bool {
    let lower = input.trim().to_lowercase();
    ["rtmp:", "rtsp:", "udp:", "rtp:", "file:"]
        .iter()
        .any(|v| lower.starts_with(v))
        || url::Url::parse(&lower).is_ok_and(|url| MEDIA.is_match(url.path()))
}
pub fn is_hls(input: &str) -> bool {
    let lower = input.to_lowercase();
    lower.contains("/hls/")
        || lower
            .split(['?', '#'])
            .next()
            .is_some_and(|v| v.ends_with(".m3u8"))
}
pub fn is_live_transport(input: &str) -> bool {
    live_transport_kind(input).is_some()
}
pub fn live_transport_kind(input: &str) -> Option<&'static str> {
    let (scheme, _) = input.split_once(':')?;
    if scheme.eq_ignore_ascii_case("rtmp") || scheme.eq_ignore_ascii_case("rtsp") {
        Some("flv")
    } else if scheme.eq_ignore_ascii_case("udp") || scheme.eq_ignore_ascii_case("rtp") {
        Some("ts")
    } else {
        None
    }
}
pub(crate) fn validate_live_transport(input: &str) -> Result<()> {
    transport_context::destination(input)
}
fn unescape(input: &str) -> String {
    input
        .replace(r"\/", "/")
        .replace(r"\u002f", "/")
        .replace(r"\u002F", "/")
        .replace(r"\u0026", "&")
        .replace("&amp;", "&")
        .trim()
        .to_owned()
}
fn playable(value: &str, strict: bool) -> Option<String> {
    let url = unescape(value);
    if !DIRECT.is_match(&url) || url.chars().any(char::is_whitespace) {
        return None;
    }
    if if strict {
        is_direct(&url)
    } else {
        !NON_MEDIA.is_match(&url)
    } {
        Some(url)
    } else {
        None
    }
}
fn deep_url(value: &Value, depth: usize) -> Option<String> {
    if depth > 4 {
        return None;
    }
    if let Some(value) = value.as_str() {
        return playable(value, false);
    }
    if let Some(items) = value.as_array() {
        return items.iter().find_map(|v| deep_url(v, depth + 1));
    }
    let object = value.as_object()?;
    for (key, value) in object {
        if [
            "url", "playurl", "play_url", "m3u8", "src", "video", "link", "address",
        ]
        .contains(&key.to_lowercase().as_str())
            && let Some(url) = deep_url(value, depth + 1)
        {
            return Some(url);
        }
    }
    ["data", "result", "info", "content"]
        .iter()
        .find_map(|key| object.get(*key).and_then(|v| deep_url(v, depth + 1)))
}
pub fn extract_url(input: &str, strict: bool) -> Option<String> {
    let input = input.trim();
    if let Some(url) = playable(input, strict) {
        return Some(url);
    }
    if let Ok(payload) = crate::config::parse_json_text(input)
        && let Some(url) = deep_url(&payload, 0).and_then(|v| playable(&v, strict))
    {
        return Some(url);
    }
    static SCAN: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            r#"(?i)https?://[^\s'"<>()]+\.m3u8(?:\?[^\s'"<>()]*)?"#,
            r#"(?i)https?://[^\s'"<>()]+\.(?:mp4|flv|mkv|mov|webm|m4v|mpd)(?:\?[^\s'"<>()]*)?"#,
        ]
        .map(|v| Regex::new(v).expect("constant regex"))
        .into()
    });
    let flat = unescape(input);
    for pattern in SCAN.iter() {
        for found in pattern.find_iter(&flat) {
            if let Some(url) = playable(found.as_str(), strict) {
                return Some(url);
            }
        }
    }
    static PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            r#"(?i)\bvar\s+main\s*=\s*['"]([^'"]+)['"]"#,
            r#"(?i)\bvar\s+url\s*=\s*['"]([^'"]+)['"]"#,
            r#""url"\s*:\s*"([^"]+)""#,
            r#"'url'\s*:\s*'([^']+)'"#,
            r#"(?i)"playUrl"\s*:\s*"([^"]+)""#,
            r#"(?i)<(?:video|source)[^>]+src=["']([^"']+)["']"#,
            r#"(?i)(?:src|url)\s*=\s*["'](https?:\\?/\\?/[^"']+)["']"#,
        ]
        .map(|v| Regex::new(v).expect("constant regex"))
        .into()
    });
    for pattern in PATTERNS.iter() {
        for capture in pattern.captures_iter(input) {
            if let Some(url) = playable(&capture[1], strict) {
                return Some(url);
            }
        }
    }
    None
}
pub fn redirect(input: &str, base: &str) -> Option<String> {
    static PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            r#"(?i)<meta[^>]+http-equiv=["']?refresh["']?[^>]*content=["'][^"']*?url=([^"';\s>]+)"#,
            r#"(?i)content=["'][^"']*?url=([^"';\s>]+)["'][^>]*http-equiv=["']?refresh"#,
            r#"(?i)(?:window\.)?location\.href\s*=\s*['"]([^'"]+)['"]"#,
            r#"(?i)(?:window\.)?location\.replace\(\s*['"]([^'"]+)['"]"#,
            r#"(?i)(?:window\.)?location\s*=\s*['"]([^'"]+)['"]"#,
        ]
        .map(|v| Regex::new(v).expect("constant regex"))
        .into()
    });
    for pattern in PATTERNS.iter() {
        if let Some(capture) = pattern.captures(input) {
            let target = unescape(&capture[1]);
            let target = if crate::http::is_http_url(&target) {
                target
            } else {
                let Some(target) = url::Url::parse(base)
                    .ok()
                    .and_then(|base| base.join(&target).ok())
                    .filter(|target| matches!(target.scheme(), "http" | "https"))
                else {
                    continue;
                };
                target.to_string()
            };
            if target != base {
                return Some(target);
            }
        }
    }
    None
}
pub fn parse_address(template: &str, target: &str) -> Result<String> {
    if template.trim().is_empty() {
        bail!("解析接口地址为空");
    }
    let encoded = spider::encode(target);
    static SLOT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\{url\}").expect("constant regex"));
    static END: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[?&][^=&]*=$").expect("constant regex"));
    let template = template.trim();
    Ok(if SLOT.is_match(template) {
        SLOT.replace_all(template, encoded).to_string()
    } else if END.is_match(template) {
        format!("{template}{encoded}")
    } else {
        format!(
            "{template}{}url={encoded}",
            if template.contains('?') { "&" } else { "?" }
        )
    })
}

fn page_headers(headers: &Value, source: &str, destination: &str) -> Value {
    if origin(source).is_some_and(|source| Some(source) == origin(destination)) {
        return headers.clone();
    }
    let mut scoped = json!({});
    if let Some(headers) = headers.as_object() {
        for (key, value) in headers {
            if ["user-agent", "accept", "accept-language"]
                .contains(&key.to_ascii_lowercase().as_str())
            {
                scoped[key] = value.clone();
            }
        }
    }
    if let Some(source) = origin(source) {
        scoped["Referer"] = json!(format!("{source}/"));
    }
    scoped
}

pub(crate) fn validate_page_destination(source: &str, destination: &str) -> Result<()> {
    let source = url::Url::parse(source).context("播放页起点地址无效")?;
    let target = url::Url::parse(destination).context("播放页目标地址无效")?;
    anyhow::ensure!(
        matches!(target.scheme(), "http" | "https")
            && target.host_str().is_some()
            && target.username().is_empty()
            && target.password().is_none()
            && !destination.contains('\\')
            && !destination.chars().any(char::is_control),
        "播放页需要无凭据的 HTTP(S) 地址"
    );
    // A source page can advertise CDN media, but cannot authorize a foreign page parser.
    anyhow::ensure!(
        target.origin() == source.origin() || is_direct(target.as_str()),
        "native_protocol: 此跨域播放页协议尚未迁移到 Rust；未调用远程解析接口"
    );
    Ok(())
}

pub struct Media {
    pub catalogue: Arc<Catalogue>,
    grants: Mutex<HashMap<String, (u64, Value)>>,
    client: reqwest::Client,
    manifests: dash_manifest::InlineManifests,
    hls_contexts: hls_context::HlsContexts,
    native_contexts: native_context::NativeMediaContexts,
    flv_contexts: flv_segments::FlvContexts,
    transport_contexts: transport_context::TransportContexts,
    torrent_contexts: torrent_context::TorrentContexts,
}
impl Media {
    pub fn new(catalogue: Arc<Catalogue>) -> Result<Self> {
        Ok(Self {
            catalogue,
            grants: Mutex::new(HashMap::new()),
            client: reqwest::Client::builder()
                .user_agent(DEFAULT_UA)
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(15))
                .read_timeout(Duration::from_secs(120))
                .build()?,
            manifests: dash_manifest::InlineManifests::default(),
            hls_contexts: hls_context::HlsContexts::default(),
            native_contexts: native_context::NativeMediaContexts::default(),
            flv_contexts: flv_segments::FlvContexts::default(),
            transport_contexts: transport_context::TransportContexts::default(),
            torrent_contexts: torrent_context::TorrentContexts::default(),
        })
    }
    fn inline_dash_result(&self, payload: &Value, elapsed_ms: u64) -> Result<Value> {
        if payload["type"] != "mpd"
            || number(&payload["parse"], 0.0) != 0.0
            || !s(payload, "url").is_empty()
            || !payload["hlsManifest"].is_null()
            || !payload["hlsTransform"].is_null()
        {
            bail!("原生 DASH 清单的播放协议无效");
        }
        let xml = payload["dashManifest"]
            .as_str()
            .context("原生 DASH 清单必须为文本")?;
        let destinations = dash_manifest::validate(xml)?;
        let headers = dash_manifest::public_headers(&payload["header"])?;
        let address = self.manifests.insert(xml);
        for destination in destinations {
            self.register(&destination, &headers);
        }
        let mut payload = payload.clone();
        payload["header"] = headers;
        let mut result = spider_playback_result(&address, &payload, elapsed_ms);
        result["kind"] = json!("dash");
        Ok(result)
    }
    fn inline_hls_result(&self, payload: &Value, elapsed_ms: u64) -> Result<Value> {
        if payload["type"] != "m3u8"
            || number(&payload["parse"], 0.0) != 0.0
            || !s(payload, "url").is_empty()
            || !payload["dashManifest"].is_null()
            || !payload["urls"].is_null()
            || !payload["hlsTransform"].is_null()
        {
            bail!("原生 HLS 分片列表的播放协议无效");
        }
        let playlist = payload["hlsManifest"]
            .as_str()
            .context("原生 HLS 分片列表必须为文本")?;
        let destinations = hls_manifest::validate(playlist)?;
        let headers = hls_manifest::public_headers(&payload["header"])?;
        for destination in destinations {
            self.register(&destination, &headers);
        }
        let address = self.manifests.insert_hls(playlist);
        let mut payload = payload.clone();
        payload["header"] = headers;
        let mut result = spider_playback_result(&address, &payload, elapsed_ms);
        result["kind"] = json!("hls");
        Ok(result)
    }
    pub fn register(&self, address: &str, input: &Value) {
        let Some(origin) = origin(address) else {
            return;
        };
        let mut grants = self.grants.lock().expect("grants lock");
        grants.remove(&origin);
        let mut headers = json!({});
        if let Some(input) = input.as_object() {
            for (key, value) in input {
                if [
                    "user-agent",
                    "accept",
                    "accept-language",
                    "referer",
                    "origin",
                    "cookie",
                    "authorization",
                ]
                .contains(&key.to_lowercase().as_str())
                    && value.as_str().is_some_and(|v| !v.contains(['\r', '\n']))
                {
                    headers[key] = value.clone();
                }
            }
        }
        if headers.as_object().is_some_and(|v| !v.is_empty()) {
            grants.insert(origin, (now(), headers));
        }
        while grants.len() > 64 {
            let key = grants
                .iter()
                .min_by_key(|(_, v)| v.0)
                .map(|(k, _)| k.clone())
                .expect("grants");
            grants.remove(&key);
        }
    }
    pub fn headers(&self, address: &str) -> Result<Value> {
        let sources = &self.catalogue.sources;
        let rules: Vec<_> = sources
            .configs()?
            .iter()
            .flat_map(|v| array(&v["headers"]))
            .collect();
        let mut headers = json!({"User-Agent":sources.store.settings()?["userAgent"]});
        merge(&mut headers, &match_headers(address, &rules));
        if let Some(origin) = origin(address) {
            let mut grants = self.grants.lock().expect("grants lock");
            grants.retain(|_, v| now().saturating_sub(v.0) < 1_800_000);
            if let Some((_, grant)) = grants.get(&origin) {
                merge(&mut headers, grant);
            }
        }
        merge(&mut headers, &platform_headers(address));
        Ok(headers)
    }
    pub async fn inspect(&self, address: &str, cancel: &CancellationToken) -> Result<Value> {
        self.inspect_with_origin(address, cancel, None).await
    }
    async fn inspect_with_origin(
        &self,
        address: &str,
        cancel: &CancellationToken,
        page_origin: Option<&str>,
    ) -> Result<Value> {
        let timeout =
            number(&self.catalogue.sources.store.settings()?["timeout"], 20.0).clamp(1.0, 8.0);
        self.inspect_timeout_scoped(
            address,
            Duration::from_secs_f64(timeout),
            cancel,
            page_origin,
        )
        .await
    }
    pub(crate) async fn inspect_timeout(
        &self,
        address: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        self.inspect_timeout_scoped(address, timeout, cancel, None)
            .await
    }
    async fn inspect_timeout_scoped(
        &self,
        address: &str,
        timeout: Duration,
        cancel: &CancellationToken,
        page_origin: Option<&str>,
    ) -> Result<Value> {
        let started = Instant::now();
        let mut report = identify(address, "", &[]);
        merge(
            &mut report,
            &json!({
                "ok":false, "http":{"status":null,"contentType":"","redirected":false},
                "sample":{"bytes":0,"limit":SAMPLE_LIMIT,"truncated":false},
                "errorCategory":null,"error":null
            }),
        );
        let invalid = match url::Url::parse(address) {
            Err(_) => Some(("invalid_address", "媒体地址无效")),
            Ok(url) if !matches!(url.scheme(), "http" | "https") => {
                Some(("unsupported_protocol", "浅探测仅支持 HTTP/HTTPS"))
            }
            _ => None,
        };
        let failure = if let Some(invalid) = invalid {
            Some(invalid)
        } else {
            let operation = async {
                let range = format!("bytes=0-{}", SAMPLE_LIMIT - 1);
                let response = self
                    .upstream_with_page_origin(address, Some(&range), timeout, None, page_origin)
                    .await?;
                let status = response.status();
                let final_url = response.url().to_string();
                let content_type = response
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let length = response.content_length();
                report["http"] = json!({
                    "status":status.as_u16(),"contentType":normalized_mime(&content_type),
                    "redirected":url::Url::parse(address).is_ok_and(|v| v.as_str() != final_url)
                });
                if !status.is_success() {
                    merge(&mut report, &identify(&final_url, &content_type, &[]));
                    report["errorCategory"] = json!("http_status");
                    report["error"] = json!(format!("HTTP {}", status.as_u16()));
                    return Ok(());
                }
                let mut bytes = Vec::with_capacity(SAMPLE_LIMIT);
                let mut stopped_early = false;
                let mut stream = response.bytes_stream();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk?;
                    let count = chunk.len().min(SAMPLE_LIMIT - bytes.len());
                    bytes.extend_from_slice(&chunk[..count]);
                    report["sample"]["bytes"] = json!(bytes.len());
                    let found = identify(&final_url, &content_type, &bytes);
                    if bytes.len() == SAMPLE_LIMIT
                        || (found["confidence"] == "signature"
                            && found["kind"] != "hls"
                            && found["kind"] != "dash")
                    {
                        stopped_early = true;
                        break;
                    }
                }
                report["sample"]["truncated"] =
                    json!(stopped_early && length.is_none_or(|v| v > bytes.len() as u64));
                merge(&mut report, &identify(&final_url, &content_type, &bytes));
                let (category, error) = if report["kind"] == "html" {
                    (
                        Some("non_media"),
                        Some("返回的是 HTML 页面，可能是登录页或访问拦截"),
                    )
                } else if bytes.is_empty()
                    || report["kind"] == "unknown"
                    || report["confidence"] == "url"
                {
                    (Some("unknown_media"), Some("未取得足够的媒体内容证据"))
                } else {
                    (None, None)
                };
                report["ok"] = json!(category.is_none());
                report["errorCategory"] = json!(category);
                report["error"] = json!(error);
                Ok::<_, anyhow::Error>(())
            };
            tokio::select! { biased;
                _ = cancel.cancelled() => Some(("cancelled", "媒体诊断已取消")),
                outcome = tokio::time::timeout(timeout, operation) => match outcome {
                    Err(_) => Some(("timeout", "媒体诊断超时")),
                    Ok(Err(error)) => {
                        if error.chain().any(|v| v.is::<tokio::time::error::Elapsed>() || v.downcast_ref::<reqwest::Error>().is_some_and(reqwest::Error::is_timeout)) {
                            Some(("timeout", "媒体诊断超时"))
                        } else {
                            Some(("network", "媒体网络请求或读取失败"))
                        }
                    }
                    Ok(Ok(())) => None,
                }
            }
        };
        if let Some((category, error)) = failure {
            report["ok"] = json!(false);
            report["errorCategory"] = json!(category);
            report["error"] = json!(error);
        }
        report["ms"] = json!(started.elapsed().as_millis() as u64);
        Ok(report)
    }
    pub fn parses(&self) -> Result<Vec<Value>> {
        let store = &self.catalogue.sources.store;
        let stats = store.read("parse-stats", json!({}))?;
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let configs: Vec<_> = self
            .catalogue
            .sources
            .configs()?
            .iter()
            .flat_map(|v| array(&v["parses"]))
            .collect();
        for (list, kind) in [
            (configs, "config"),
            (array(&store.read("parses", json!([]))?), "custom"),
        ] {
            for mut item in list {
                let address = s(&item, "url");
                if address.is_empty() || !seen.insert(address.clone()) {
                    continue;
                }
                item["url"] = json!(address);
                if s(&item, "name").is_empty() {
                    item["name"] = item["url"].clone();
                }
                item["type"] = json!(number(&item["type"], 1.0));
                item["origin"] = json!(kind);
                let flags = if let Some(value) = item["ext"]["flag"].as_str() {
                    value
                        .split([',', '|'])
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(|v| json!(v))
                        .collect::<Vec<_>>()
                } else {
                    array(&item["ext"]["flag"])
                };
                item["flags"] = json!(flags);
                item["stat"] = stats
                    .get(&address)
                    .cloned()
                    .unwrap_or_else(|| json!({"ok":0,"fail":0,"lastOk":0,"lastMs":0}));
                out.push(item);
            }
        }
        Ok(out)
    }
    pub fn remove_parse(&self, address: &str) -> Result<Vec<Value>> {
        self.catalogue
            .sources
            .store
            .update("parses", json!([]), |all| {
                all.as_array_mut()
                    .context("解析接口数据格式无效")?
                    .retain(|v| s(v, "url") != address.trim());
                Ok(())
            })?;
        self.parses()
    }
    async fn walk(
        &self,
        start: &str,
        headers: Value,
        label: &str,
        strict: bool,
        cancel: &CancellationToken,
    ) -> Value {
        let started = Instant::now();
        let mut address = start.to_owned();
        let net = crate::http::Net::with_clients(self.client.clone(), self.client.clone());
        let result = async {
            for _ in 0..6 {
                validate_page_destination(start, &address)?;
                let headers = page_headers(&headers, start, &address);
                let response = net
                    .request_limited(
                        crate::http::Request {
                            url: &address,
                            method: reqwest::Method::GET,
                            headers: &headers,
                            body: None,
                            timeout: 8.0,
                            allow_http_error: true,
                        },
                        cancel,
                        8 * 1024 * 1024,
                    )
                    .await?;
                if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
                    let target = response
                        .headers
                        .get(header::LOCATION)
                        .and_then(|value| value.to_str().ok())
                        .context("播放页跳转缺少目标")?;
                    address = url::Url::parse(&response.url)?.join(target)?.to_string();
                    validate_page_destination(start, &address)?;
                    if is_direct(&address) {
                        return Ok(address);
                    }
                    continue;
                }
                if !(200..300).contains(&response.status) {
                    bail!("播放页 HTTP {}", response.status);
                }
                if response.url != address && is_direct(&response.url) {
                    return Ok(response.url);
                }
                let body = response.text();
                if let Some(found) = extract_url(&body, strict)
                    && found != address
                {
                    validate_page_destination(start, &found)?;
                    return Ok(found);
                }
                if let Some(next) = redirect(&body, &response.url) {
                    validate_page_destination(start, &next)?;
                    if is_direct(&next) {
                        return Ok(next);
                    }
                    address = next;
                } else {
                    break;
                }
            }
            bail!("没有拿到可识别的播放地址")
        };
        let result = tokio::select! { biased;
            _ = cancel.cancelled() => Err(anyhow::anyhow!("请求已取消")),
            result = tokio::time::timeout(Duration::from_secs(24),result) => result.unwrap_or_else(|_|Err(anyhow::anyhow!("Rust 本地播放页解析超时"))),
        };
        match result {
            Ok::<String, anyhow::Error>(url) => {
                json!({"name":label,"ok":true,"ms":started.elapsed().as_millis() as u64,"url":url})
            }
            Err(error) => {
                json!({"name":label,"ok":false,"ms":started.elapsed().as_millis() as u64,"error":format!("{error:#}")})
            }
        }
    }
    fn resolve_headers(&self, address: &str, options: &Value) -> Result<Value> {
        let mut headers = self.headers(address)?;
        let key = s(options, "siteKey");
        if !key.is_empty() {
            let site = self.catalogue.sources.site(&key)?;
            if origin(&s(&site, "api"))
                .is_some_and(|site_origin| Some(site_origin) == origin(address))
            {
                merge(&mut headers, &site["header"]);
            }
        }
        Ok(headers)
    }
    pub async fn resolve(
        &self,
        raw: &str,
        options: &Value,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        let mut result = self.resolve_inner(raw, options, cancel).await?;
        let variants = playback_variants(&result)?;
        if !variants.is_empty() {
            result["urls"] = json!(variants);
        }
        if result["ok"] == true {
            let address = s(&result, "url");
            let key = spider::parse_url(raw)
                .map(|entry| entry.0)
                .unwrap_or_else(|| s(options, "siteKey"));
            // Native adapters scope credentials before returning the media destination.
            let mut headers = if !key.is_empty() && {
                let site = self.catalogue.sources.site(&key)?;
                crate::websites::supported(&site) || spider::native_supported(&site)
            } {
                json!({})
            } else {
                self.resolve_headers(&address, options)?
            };
            merge(&mut headers, &result["header"]);
            if !address.is_empty() {
                self.register(&address, &headers);
            }
            for variant in variants {
                self.register(&s(&variant, "url"), &variant["header"]);
            }
        }
        Ok(result)
    }
    async fn resolve_inner(
        &self,
        raw: &str,
        options: &Value,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        let mut address = raw.trim().to_owned();
        if address.is_empty() {
            bail!("没有播放地址");
        }
        if cancel.is_cancelled() {
            bail!("请求已取消");
        }
        let started = Instant::now();
        if let Some(unwrapped) = download_address::unwrap(&address)? {
            address = unwrapped;
        }
        if address
            .split_once(':')
            .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("ed2k"))
        {
            return self.ed2k_result(&address, cancel, 0).await;
        }
        if torrent_context::is_input(&address) {
            let headers = self.resolve_headers(&address, options)?;
            return self.torrent_result(&address, &headers, cancel, 0).await;
        }
        if let Some(kind) = live_transport_kind(&address) {
            transport_context::destination(raw)?;
            return Ok(
                json!({"ok":true,"url":address,"kind":kind,"live":true,"decodeVerified":false,"direct":true,"header":{},"ms":0,"attempts":[]}),
            );
        }
        if let Some((scheme, _)) = address.split_once(':')
            && !["http", "https", "spider"]
                .iter()
                .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
        {
            bail!("native_protocol: 此媒体协议尚无 Rust 传输实现");
        }
        let mut adapter_headers = None;
        let mut source_payload = None;
        if address.starts_with("spider://") {
            let (key, flag, id) = spider::parse_url(&address).context("Spider 播放地址格式不对")?;
            let site = self.catalogue.sources.site(&key)?;
            let mut payload = self
                .catalogue
                .spider
                .call(
                    &site,
                    "player",
                    json!({"flag":flag,"id":id,"vipFlags":[]}),
                    60.0,
                    cancel,
                )
                .await?;
            payload["header"] = spider_headers(&payload["header"])?;
            if !payload["flvSegments"].is_null() {
                return self
                    .flv_playback_result(&site, &payload, started.elapsed().as_millis() as u64)
                    .await;
            }
            if ["aliMedia", "nativeMedia", "pushMedia", "jianpianMedia"]
                .iter()
                .any(|field| !payload[*field].is_null())
            {
                return self.native_playback_result(
                    &site,
                    &payload,
                    started.elapsed().as_millis() as u64,
                );
            }
            if !payload["dashManifest"].is_null() {
                if !spider::native_supported(&site) {
                    bail!("仅支持 Rust 原生协议生成 DASH 清单");
                }
                return self.inline_dash_result(&payload, started.elapsed().as_millis() as u64);
            }
            if !payload["hlsManifest"].is_null() {
                if !spider::native_supported(&site) {
                    bail!("仅支持 Rust 原生协议生成 HLS 分片列表");
                }
                return self.inline_hls_result(&payload, started.elapsed().as_millis() as u64);
            }
            address = s(&payload, "url");
            if address.is_empty() {
                bail!("Spider 没有返回播放地址");
            }
            if let Some(unwrapped) = download_address::unwrap(&address)? {
                address = unwrapped;
            }
            if address
                .split_once(':')
                .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("ed2k"))
            {
                if !payload["hlsTransform"].is_null() {
                    bail!("eD2k 不能使用 HLS 转换");
                }
                let result = self
                    .ed2k_result(&address, cancel, started.elapsed().as_millis() as u64)
                    .await?;
                return Ok(with_spider_tracks(result, Some(&payload)));
            }
            if torrent_context::is_input(&address) {
                if !payload["hlsTransform"].is_null() {
                    bail!("Torrent 不能使用 HLS 转换");
                }
                let result = self
                    .torrent_result(
                        &address,
                        &payload["header"],
                        cancel,
                        started.elapsed().as_millis() as u64,
                    )
                    .await?;
                return Ok(with_spider_tracks(result, Some(&payload)));
            }
            if let Some(kind) = live_transport_kind(&address) {
                transport_context::destination(&address)?;
                if number(&payload["parse"], 0.0) != 0.0
                    || !payload["hlsTransform"].is_null()
                    || (!payload["header"].is_null()
                        && !payload["header"]
                            .as_object()
                            .is_some_and(|headers| headers.is_empty()))
                {
                    bail!("直播传输不能使用网页解析或 HTTP 请求头授权");
                }
                let mut result = spider_playback_result(
                    &address,
                    &payload,
                    started.elapsed().as_millis() as u64,
                );
                result["kind"] = json!(kind);
                result["live"] = json!(true);
                result["decodeVerified"] = json!(false);
                return Ok(result);
            }
            let scheme = address
                .split_once(':')
                .map(|(scheme, _)| scheme)
                .context("Spider 媒体地址缺少协议")?;
            if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
                bail!("native_protocol: 此媒体协议尚无 Rust 传输实现");
            }
            let media_url = url::Url::parse(&address).context("Spider 媒体地址无效")?;
            if media_url.host_str().is_none()
                || !media_url.username().is_empty()
                || media_url.password().is_some()
                || dash_manifest::is_internal(&address)
                || address.len() > 16 * 1024
                || address.chars().any(char::is_control)
                || address.contains('\\')
            {
                bail!("Spider 需要无凭据的 HTTP(S) 媒体地址");
            }
            if number(&payload["parse"], 0.0) != 1.0 {
                if !payload["hlsTransform"].is_null() {
                    if !spider::native_supported(&site)
                        || payload["parse"] != 0
                        || payload["type"] != "m3u8"
                        || !payload["urls"].is_null()
                    {
                        bail!("原生 HLS 转换的播放协议无效");
                    }
                    hls_context::authorize(&site, &payload["hlsTransform"])?;
                    let opaque = self.hls_contexts.insert(
                        &address,
                        &payload["hlsTransform"],
                        &payload["header"],
                    )?;
                    let mut result = spider_playback_result(
                        &opaque,
                        &payload,
                        started.elapsed().as_millis() as u64,
                    );
                    result["kind"] = json!("hls");
                    return Ok(result);
                }
                self.register(&address, &payload["header"]);
                return Ok(spider_playback_result(
                    &address,
                    &payload,
                    started.elapsed().as_millis() as u64,
                ));
            }
            if spider::native_supported(&site) {
                adapter_headers = Some(payload["header"].clone());
            }
            source_payload = Some(payload);
        }
        let key = s(options, "siteKey");
        if !key.is_empty() {
            let site = self.catalogue.sources.site(&key)?;
            if crate::websites::supported(&site) {
                let resolved =
                    crate::websites::resolve(&self.catalogue.sources, &site, &address, cancel)
                        .await?;
                let address = s(&resolved, "url");
                if !crate::http::is_http_url(&address) {
                    bail!("网站没有返回可用的媒体地址");
                }
                return Ok(with_spider_tracks(
                    json!({"ok":true,"url":address,"direct":false,"parseName":site["name"],"header":resolved["header"],"ms":started.elapsed().as_millis() as u64,"attempts":[]}),
                    source_payload.as_ref(),
                ));
            }
        }
        if is_direct(&address) {
            return Ok(with_spider_tracks(
                json!({"ok":true,"url":address,"direct":true,"header":adapter_headers,"ms":0,"attempts":[]}),
                source_payload.as_ref(),
            ));
        }
        let mut headers = match adapter_headers {
            Some(headers) if headers.is_object() => headers,
            _ => self.resolve_headers(&address, options)?,
        };
        if !header_map(&headers)?.contains_key(header::REFERER) {
            headers["Referer"] = json!(
                origin(&address)
                    .map(|v| format!("{v}/"))
                    .unwrap_or_default()
            );
        }
        self.register(&address, &headers);
        let probe = self
            .inspect_with_origin(&address, cancel, Some(&address))
            .await?;
        if cancel.is_cancelled() {
            bail!("请求已取消");
        }
        if probe["ok"] == true {
            return Ok(with_spider_tracks(
                json!({"ok":true,"url":address,"direct":true,"header":headers,"ms":started.elapsed().as_millis() as u64,"attempts":[]}),
                source_payload.as_ref(),
            ));
        }
        let first = self
            .walk(
                &address,
                headers.clone(),
                "Rust 本地播放页解析",
                true,
                cancel,
            )
            .await;
        if cancel.is_cancelled() {
            bail!("请求已取消");
        }
        let attempts = vec![first.clone()];
        if first["ok"] == true {
            let headers = page_headers(&headers, &address, &s(&first, "url"));
            return Ok(with_spider_tracks(
                json!({"ok":true,"url":first["url"],"direct":false,"header":headers,"parseName":first["name"],"ms":started.elapsed().as_millis() as u64,"attempts":attempts}),
                source_payload.as_ref(),
            ));
        }
        let reason = attempts
            .iter()
            .find_map(|v| v["error"].as_str())
            .unwrap_or("未知原因");
        Ok(
            json!({"ok":false,"url":"","direct":false,"errorCategory":"native_protocol","ms":started.elapsed().as_millis() as u64,"error":format!("Rust 本地解析尚未支持此源的播放协议（{reason}）；未调用远程解析接口"),"attempts":attempts}),
        )
    }
    pub async fn start_proxy(self: &Arc<Self>) -> Result<MediaProxy> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!(
            "http://{}/{}/media",
            listener.local_addr()?,
            uuid::Uuid::new_v4()
        );
        let path = url::Url::parse(&base)?.path().to_owned();
        let cancel = CancellationToken::new();
        let state = Arc::new(ProxyState {
            media: self.clone(),
            base: base.clone(),
            cancel: cancel.clone(),
        });
        let app = Router::new()
            .route(&path, get(proxy_request).head(proxy_request))
            .with_state(state);
        let stop = cancel.clone();
        let task = tokio::spawn(async move {
            let listener = crate::session_listener::SessionListener::new(listener, stop.clone());
            if let Err(error) = axum::serve(listener, app)
                .with_graceful_shutdown(stop.cancelled_owned())
                .await
            {
                eprintln!("[media] 代理退出失败：{error}");
            }
        });
        Ok(MediaProxy { base, cancel, task })
    }
    async fn upstream(&self, address: &str, range: Option<&str>) -> Result<reqwest::Response> {
        self.upstream_timeout(address, range, Duration::from_secs(120))
            .await
    }
    async fn upstream_timeout(
        &self,
        address: &str,
        range: Option<&str>,
        timeout: Duration,
    ) -> Result<reqwest::Response> {
        self.upstream_scoped(address, range, timeout, None).await
    }
    async fn upstream_scoped(
        &self,
        address: &str,
        range: Option<&str>,
        timeout: Duration,
        public_headers: Option<&Value>,
    ) -> Result<reqwest::Response> {
        self.upstream_with_page_origin(address, range, timeout, public_headers, None)
            .await
    }
    async fn upstream_with_page_origin(
        &self,
        address: &str,
        range: Option<&str>,
        timeout: Duration,
        public_headers: Option<&Value>,
        page_origin: Option<&str>,
    ) -> Result<reqwest::Response> {
        let mut address = url::Url::parse(address).context("媒体地址无效")?;
        for _ in 0..10 {
            if let Some(source) = page_origin {
                validate_page_destination(source, address.as_str())?;
            }
            if dash_manifest::is_internal(address.as_str()) {
                bail!("内部媒体上下文必须通过 Rust 本地代理读取");
            }
            if !matches!(address.scheme(), "http" | "https") {
                bail!("媒体代理仅支持 HTTP/HTTPS");
            }
            if public_headers.is_some() {
                hls_context::destination(address.as_str())?;
            }
            let mut headers = match public_headers {
                Some(headers) => header_map(headers)?,
                None => header_map(&self.headers(address.as_str())?)?,
            };
            if let Some(range) = range {
                headers.insert(header::RANGE, range.parse()?);
            }
            let response =
                stream_request(self.client.get(address.clone()).headers(headers), timeout).await?;
            if response.status().is_redirection() {
                let target = response
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .context("媒体跳转缺少目标地址")?;
                address = address.join(target)?;
                continue;
            }
            return Ok(response);
        }
        bail!("媒体重定向次数过多")
    }
}

async fn stream_request(
    request: reqwest::RequestBuilder,
    header_timeout: Duration,
) -> Result<reqwest::Response> {
    // A total request deadline also cuts off healthy long-running media bodies.
    // The client bounds idle reads; only response preparation has a total deadline.
    tokio::time::timeout(header_timeout, request.send())
        .await
        .context("媒体响应头超时")?
        .map_err(reqwest::Error::without_url)
        .context("媒体上游请求失败")
}

pub struct MediaProxy {
    pub base: String,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}
impl MediaProxy {
    pub fn url(&self, address: &str) -> String {
        proxy_url(&self.base, address)
    }
}
impl Drop for MediaProxy {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.task.abort();
    }
}
struct ProxyState {
    media: Arc<Media>,
    base: String,
    cancel: CancellationToken,
}
async fn proxy_request(
    State(state): State<Arc<ProxyState>>,
    Query(query): Query<HashMap<String, String>>,
    method: axum::http::Method,
    headers: HeaderMap,
) -> Response {
    let operation = async {
        let address = query.get("url").context("缺少媒体地址")?;
        if torrent_context::token(address)?.is_some() || query.contains_key("download") {
            if query.contains_key("native") || query.contains_key("hls") {
                bail!("Torrent 上下文不能混入其他媒体授权");
            }
            return torrent_context::proxy(
                &state,
                address,
                query.get("download").map(String::as_str),
                &method,
                &headers,
            )
            .await;
        }
        if transport_context::token(address)?.is_some() {
            if query.contains_key("native") || query.contains_key("hls") {
                bail!("直播传输上下文不能混入其他媒体授权");
            }
            return transport_context::proxy(&state, address, &method, &headers)
                .await?
                .context("直播传输上下文地址无效");
        }
        if flv_segments::parse_address(address)?.is_some() {
            if query.contains_key("native") || query.contains_key("hls") {
                bail!("FLV 上下文不能混入其他媒体授权");
            }
            return flv_segments::proxy(&state, address, &method, &headers)
                .await?
                .context("FLV 上下文地址无效");
        }
        let native_root = native_context::NativeMediaContexts::root_token(address)?;
        if native_root.is_some() || query.contains_key("native") {
            if query.contains_key("hls") || (native_root.is_some() && query.contains_key("native"))
            {
                bail!("原生媒体上下文地址歧义");
            }
            let token = native_root
                .as_deref()
                .or_else(|| query.get("native").map(String::as_str))
                .context("原生媒体上下文缺失")?;
            return native_context::proxy(
                &state,
                address,
                token,
                native_root.is_some(),
                &method,
                &headers,
            )
            .await;
        }
        let root_id = hls_context::HlsContexts::root_id(address)?;
        if root_id.is_some() && query.contains_key("hls") {
            bail!("HLS 上下文地址歧义");
        }
        let context_id = root_id.clone().or_else(|| query.get("hls").cloned());
        let context = if let Some(id) = context_id.as_deref() {
            let Some(context) = state.media.hls_contexts.get(id)? else {
                return Ok(Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .header(header::CACHE_CONTROL, "no-store")
                    .body(Body::empty())?);
            };
            Some(context)
        } else {
            None
        };
        if dash_manifest::is_internal(address) && root_id.is_none() {
            if context.is_some() {
                bail!("HLS 上下文不能引用内部清单");
            }
            let Some(manifest) = state.media.manifests.get(address)? else {
                return Ok(Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .header(header::CACHE_CONTROL, "no-store")
                    .body(Body::empty())?);
            };
            let hls = dash_manifest::is_hls(address);
            let body = if hls {
                rewrite_playlist(&manifest, address, &state.base)
            } else {
                manifest.to_string()
            };
            return Ok(Response::builder()
                .header(
                    header::CONTENT_TYPE,
                    if hls {
                        "application/vnd.apple.mpegurl"
                    } else {
                        "application/dash+xml"
                    },
                )
                .header(header::CONTENT_LENGTH, body.len())
                .header(header::CACHE_CONTROL, "no-store")
                .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                .header(
                    header::ACCESS_CONTROL_EXPOSE_HEADERS,
                    "Content-Length,X-Crayon-Media-Url",
                )
                .header("X-Crayon-Media-Url", spider::encode(address))
                .body(if method == axum::http::Method::HEAD {
                    Body::empty()
                } else {
                    Body::from(body)
                })?);
        }
        let target = if root_id.is_some() {
            context.as_ref().context("HLS 上下文缺失")?.source.as_str()
        } else {
            address.as_str()
        };
        let prepare_timeout = Duration::from_secs(if context.is_some() { 20 } else { 120 });
        tokio::time::timeout(prepare_timeout, async {
            let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
            let response = match context.as_ref() {
                Some(context) => {
                    state
                        .media
                        .upstream_scoped(
                            target,
                            range,
                            Duration::from_secs(20),
                            Some(&context.headers),
                        )
                        .await?
                }
                None => state.media.upstream(target, range).await?,
            };
            let status = response.status();
            let final_url = response.url().to_string();
            let content_type = response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_owned();
            let detected = identify(&final_url, &content_type, &[]);
            let mut playlist = detected["kind"] == "hls";
            let length = response.content_length();
            let strip_ts_prefix = context.as_ref().is_some_and(|context| {
                matches!(context.transform, hls_context::Transform::Dm84TsPrefix)
            }) && method == axum::http::Method::GET
                && status == StatusCode::OK
                && range.is_none()
                && !response.headers().contains_key(header::CONTENT_RANGE);
            let mut out = Response::builder()
                .status(status)
                .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                .header(
                    header::ACCESS_CONTROL_EXPOSE_HEADERS,
                    "Content-Length,Content-Range,Accept-Ranges,X-Crayon-Media-Url",
                )
                .header("X-Crayon-Media-Url", spider::encode(&final_url))
                .header(header::CACHE_CONTROL, "no-store");
            for key in [header::ACCEPT_RANGES, header::CONTENT_RANGE] {
                if strip_ts_prefix && key == header::ACCEPT_RANGES {
                    continue;
                }
                if let Some(value) = response.headers().get(&key) {
                    out = out.header(key, value);
                }
            }
            if method == axum::http::Method::HEAD {
                if !playlist && let Some(length) = length {
                    out = out.header(header::CONTENT_LENGTH, length);
                }
                return Ok(out
                    .header(header::CONTENT_TYPE, content_type)
                    .body(Body::empty())?);
            }
            let mut chunks = response.bytes_stream();
            let mut prefix = Vec::new();
            if detected["kind"] == "unknown" && status.is_success() {
                let mut sample = Vec::with_capacity(SAMPLE_LIMIT);
                while let Some(chunk) = chunks.next().await {
                    let chunk = chunk?;
                    let count = chunk.len().min(SAMPLE_LIMIT - sample.len());
                    sample.extend_from_slice(&chunk[..count]);
                    prefix.push(chunk);
                    let found = identify(&final_url, &content_type, &sample);
                    if found["kind"] == "hls" && found["confidence"] == "signature" {
                        playlist = true;
                        break;
                    }
                    let candidate = sample.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&sample);
                    let candidate = candidate.trim_ascii_start();
                    if sample.len() == SAMPLE_LIMIT
                        || (!b"#EXTM3U".starts_with(candidate)
                            && ![0xef, 0xbb, 0xbf].starts_with(&sample))
                    {
                        break;
                    }
                }
            }
            let mut chunks =
                stream::iter(prefix.into_iter().map(Ok::<_, reqwest::Error>)).chain(chunks);
            if playlist && status.is_success() {
                let mut bytes = Vec::new();
                while let Some(chunk) = chunks.next().await {
                    let chunk = chunk?;
                    let limit = if context.is_some() { 2 } else { 5 } * 1024 * 1024;
                    if bytes.len() + chunk.len() > limit {
                        bail!("播放列表超过 {}MiB 上限", limit / 1024 / 1024);
                    }
                    bytes.extend_from_slice(&chunk);
                }
                let body = if let (Some(context), Some(id)) =
                    (context.as_ref(), context_id.as_deref())
                {
                    let text = std::str::from_utf8(&bytes).context("原生 HLS 清单不是 UTF-8")?;
                    let transformed = context.transform.playlist(text, &final_url)?;
                    rewrite_playlist_using(&transformed, &final_url, |target| {
                        format!("{}&hls={id}", proxy_url(&state.base, target))
                    })
                } else {
                    rewrite_playlist(&String::from_utf8_lossy(&bytes), &final_url, &state.base)
                };
                return Ok(out
                    .header(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")
                    .body(Body::from(body))?);
            }
            if strip_ts_prefix {
                return Ok(out
                    .header(header::CONTENT_TYPE, content_type)
                    .body(ts_prefix::body(chunks))?);
            }
            if let Some(length) = length {
                out = out.header(header::CONTENT_LENGTH, length);
            }
            Ok::<_, anyhow::Error>(
                out.header(header::CONTENT_TYPE, content_type)
                    .body(Body::from_stream(chunks))?,
            )
        })
        .await
        .context("媒体响应准备超时")?
    };
    let result = tokio::select! { biased;
        _ = state.cancel.cancelled() => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        result = operation => result,
    };
    match result {
        Ok(response) => response,
        Err(error) => (StatusCode::BAD_GATEWAY, format!("媒体请求失败：{error:#}")).into_response(),
    }
}
pub fn proxy_url(base: &str, address: &str) -> String {
    format!("{base}?url={}", spider::encode(address))
}
pub fn rewrite_playlist(input: &str, address: &str, base: &str) -> String {
    rewrite_playlist_using(input, address, |target| proxy_url(base, target))
}
fn rewrite_playlist_using(input: &str, address: &str, proxy: impl Fn(&str) -> String) -> String {
    static URI: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"URI="([^"]+)""#).expect("constant regex"));
    input
        .lines()
        .map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                line.to_owned()
            } else if trimmed.starts_with('#') {
                URI.replace_all(line, |capture: &regex::Captures<'_>| {
                    let target = crate::html_rules::absolutize(&capture[1], address);
                    if crate::http::is_http_url(&target) {
                        format!("URI=\"{}\"", proxy(&target))
                    } else {
                        capture[0].to_owned()
                    }
                })
                .to_string()
            } else {
                let target = crate::html_rules::absolutize(trimmed, address);
                if crate::http::is_http_url(&target) {
                    proxy(&target)
                } else {
                    line.to_owned()
                }
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
fn origin(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    if matches!(url.scheme(), "http" | "https") {
        Some(url.origin().ascii_serialization())
    } else {
        None
    }
}
pub fn platform_headers(address: &str) -> Value {
    static RULES: LazyLock<Vec<(Regex, &str, &str)>> = LazyLock::new(|| {
        [(r"(?i)huya\.com","https://www.huya.com/","https://www.huya.com"),(r"(?i)(douyin|douyincdn|bytefcdn|volccdn|pstatp|ixigua|bytedance|byteimg|snssdk)\.com","https://live.douyin.com/","https://live.douyin.com")].into_iter().map(|(pattern,referer,origin)|(Regex::new(pattern).expect("constant regex"),referer,origin)).collect()
    });
    if let Some((_, referer, origin)) = RULES
        .iter()
        .find(|(pattern, _, _)| pattern.is_match(address))
    {
        let mut out = json!({"Referer":referer});
        if url::Url::parse(address).is_ok_and(|url| url.scheme() == "https") {
            out["Origin"] = json!(origin);
        }
        out
    } else {
        json!({})
    }
}

fn spider_playback_result(address: &str, payload: &Value, elapsed_ms: u64) -> Value {
    with_spider_tracks(
        json!({"ok":true,"url":address,"direct":false,"parseName":"Spider",
            "header":payload["header"],
            "urls":if number(&payload["parse"],0.0) == 1.0 { &Value::Null } else { &payload["urls"] },
            "ms":elapsed_ms,"attempts":[]}),
        Some(payload),
    )
}

fn spider_headers(value: &Value) -> Result<Value> {
    let headers = match value {
        Value::Null => return Ok(json!({})),
        Value::String(raw) => {
            anyhow::ensure!(raw.len() <= 64 * 1024, "Spider 请求头超过预算");
            serde_json::from_str(raw).context("Spider 请求头 JSON 无效")?
        }
        value => value.clone(),
    };
    let object = headers.as_object().context("Spider 请求头必须为对象")?;
    anyhow::ensure!(
        object.len() <= 64
            && object.iter().all(|(key, value)| {
                key.len() <= 256 && value.as_str().is_some_and(|value| value.len() <= 8192)
            })
            && headers.to_string().len() <= 64 * 1024,
        "Spider 请求头格式无效或超过预算"
    );
    header_map(&headers).context("Spider 请求头无效")?;
    Ok(headers)
}

fn with_spider_tracks(mut result: Value, payload: Option<&Value>) -> Value {
    let Some(payload) = payload else {
        return result;
    };
    let (subtitle, subtitle_error) = match crate::subtitle::SubtitleTrack::from_spider(payload) {
        Ok(subtitle) => (
            subtitle,
            payload
                .get("subtitleError")
                .and_then(Value::as_str)
                .filter(|error| !error.is_empty())
                .map(str::to_owned),
        ),
        Err(error) => (None, Some(format!("{error:#}"))),
    };
    result["subtitle"] = json!(subtitle);
    result["subtitleError"] = json!(subtitle_error);
    result["danmaku"] = payload["danmaku"].clone();
    result["sourceDanmaku"] = payload["sourceDanmaku"].clone();
    result["subtitles"] = payload["subtitles"].clone();
    result
}

fn playback_variants(result: &Value) -> Result<Vec<Value>> {
    let Some(value) = result.get("urls").filter(|value| !value.is_null()) else {
        return Ok(Vec::new());
    };
    let variants = value.as_array().context("原生清晰度列表必须为数组")?;
    if variants.is_empty() || variants.len() > 64 {
        bail!("原生清晰度列表必须包含 1 至 64 项");
    }
    let mut out = Vec::with_capacity(variants.len());
    for variant in variants {
        let name = variant["name"].as_str().context("原生清晰度缺少名称")?;
        let address = variant["url"].as_str().context("原生清晰度缺少地址")?;
        let file_selection = result["selectionKind"] == "file"
            && matches!(result["kind"].as_str(), Some("torrent" | "ed2k"));
        let name_limit = if file_selection { 4096 } else { 256 };
        if name.trim().is_empty() || name.len() > name_limit || name.chars().any(char::is_control) {
            bail!("原生清晰度名称为空、过长或含控制字符");
        }
        let url = url::Url::parse(address).context("原生清晰度地址无效")?;
        if file_selection && torrent_context::token(address)?.is_none() {
            bail!("下载文件选择只能引用当前本地上下文");
        }
        let transport = is_live_transport(address);
        if transport {
            validate_live_transport(address)?;
        } else if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || address.len() > 16 * 1024
            || address.chars().any(char::is_control)
            || address.contains('\\')
        {
            bail!("原生清晰度需要无凭据的 HTTP(S) 媒体地址");
        }
        let headers = variant
            .get("header")
            .filter(|value| !value.is_null())
            .cloned()
            .unwrap_or_else(|| json!({}));
        if !headers.is_object() {
            bail!("原生清晰度请求头必须为对象");
        }
        if transport
            && headers
                .as_object()
                .is_some_and(|headers| !headers.is_empty())
        {
            bail!("直播传输清晰度不能使用 HTTP 请求头授权");
        }
        header_map(&headers).context("原生清晰度请求头无效")?;
        out.push(json!({"name":name,"url":address,"header":headers}));
    }
    let choosing_file = result["selectionRequired"] == true
        && result["selectionKind"] == "file"
        && matches!(result["kind"].as_str(), Some("torrent" | "ed2k"))
        && result["url"] == "";
    if !choosing_file && !out.iter().any(|variant| variant["url"] == result["url"]) {
        bail!("默认播放地址不在原生清晰度列表中");
    }
    Ok(out)
}

#[cfg(test)]
mod stream_timeout_tests {
    use super::*;

    fn media() -> (tempfile::TempDir, Media) {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::storage::Store::open(folder.path()).unwrap());
        let sources = Arc::new(crate::sources::Sources::new(store).unwrap());
        (
            folder,
            Media::new(Arc::new(Catalogue::new(sources))).unwrap(),
        )
    }

    async fn server(app: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/video.mp4", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (address, task)
    }

    #[tokio::test]
    async fn healthy_media_body_can_outlive_the_response_header_deadline() {
        let (_folder, media) = media();
        let app = Router::new().fallback(get(|| async {
            let chunks = stream::unfold(0, |index| async move {
                if index == 8 {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                Some((Ok::<_, std::io::Error>(vec![index; 1024]), index + 1))
            });
            Response::builder()
                .header(header::CONTENT_TYPE, "video/mp4")
                .body(Body::from_stream(chunks))
                .unwrap()
        }));
        let (address, server) = server(app).await;
        let result = async {
            media
                .upstream_timeout(&address, None, Duration::from_millis(300))
                .await?
                .bytes()
                .await
                .map_err(anyhow::Error::from)
        }
        .await;
        server.abort();
        let _ = server.await;
        assert_eq!(result.unwrap().len(), 8 * 1024);
    }

    #[tokio::test]
    async fn stalled_media_body_still_has_a_read_deadline() {
        let (_folder, mut media) = media();
        media.client = reqwest::Client::builder()
            .read_timeout(Duration::from_millis(100))
            .build()
            .unwrap();
        let app = Router::new().fallback(get(|| async {
            let chunks = stream::once(async { Ok::<_, std::io::Error>(vec![0; 1024]) })
                .chain(stream::pending());
            Body::from_stream(chunks)
        }));
        let (address, server) = server(app).await;
        let response = media
            .upstream_timeout(&address, None, Duration::from_secs(2))
            .await
            .unwrap();
        let result = tokio::time::timeout(Duration::from_secs(3), response.bytes()).await;
        server.abort();
        let _ = server.await;
        assert!(result.unwrap().unwrap_err().is_timeout());
    }

    #[tokio::test]
    async fn media_response_headers_and_diagnostics_remain_time_bounded() {
        let (_folder, media) = media();
        let app = Router::new().fallback(get(|| async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            "late"
        }));
        let (address, server) = server(app).await;
        let response = tokio::time::timeout(
            Duration::from_secs(1),
            media.upstream_timeout(&address, None, Duration::from_millis(50)),
        )
        .await;
        let report = media
            .inspect_timeout(
                &address,
                Duration::from_millis(50),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        server.abort();
        let _ = server.await;
        assert!(response.unwrap().is_err());
        assert_eq!(report["errorCategory"], "timeout");
    }
}

#[cfg(test)]
mod subtitle_tests {
    use super::*;

    #[test]
    fn download_file_names_use_file_limits_and_require_internal_addresses() {
        let address =
            "https://crayon-inline.invalid/download/550e8400-e29b-41d4-a716-446655440000/0.mkv";
        let mut result = json!({
            "selectionKind":"file","kind":"ed2k","url":address,
            "urls":[{"name":format!("{}.mkv","影".repeat(100)),"url":address}]
        });
        assert_eq!(playback_variants(&result).unwrap().len(), 1);
        result["kind"] = json!("torrent");
        assert!(playback_variants(&result).is_ok());
        result["selectionKind"] = json!("quality");
        assert!(playback_variants(&result).is_err());
        result["selectionKind"] = json!("file");
        result["urls"][0]["url"] = json!("https://media.invalid/file.mkv");
        assert!(playback_variants(&result).is_err());
    }

    #[test]
    fn spider_header_objects_and_json_strings_are_checked_at_the_media_boundary() {
        let headers = json!({"User-Agent":"native-source","Referer":"https://source.invalid/"});
        assert_eq!(spider_headers(&headers).unwrap(), headers);
        assert_eq!(
            spider_headers(&json!(headers.to_string())).unwrap(),
            headers
        );
        assert_eq!(spider_headers(&Value::Null).unwrap(), json!({}));
        for value in [
            json!("not json"),
            json!("[]"),
            json!([]),
            json!({"User-Agent":false}),
            json!({"User-Agent":"native\r\nCookie: injected"}),
            json!({"bad header":"value"}),
            json!({"User-Agent":"x".repeat(8193)}),
            json!(" ".repeat(65537)),
        ] {
            assert!(spider_headers(&value).is_err(), "{value:?}");
        }
        let too_many = Value::Object(
            (0..65)
                .map(|i| (format!("X-{i}"), json!("value")))
                .collect(),
        );
        assert!(spider_headers(&too_many).is_err());
    }

    #[test]
    fn spider_danmaku_metadata_survives_media_resolution_without_media_credentials() {
        for metadata in [
            json!({"danmaku":"https://comment.bilibili.com/123.xml"}),
            json!({"sourceDanmaku":{"kind":"match","title":"测试影片","index":"第1集","vodUrl":""}}),
        ] {
            let mut payload = metadata.clone();
            payload["header"] = json!({"Cookie":"media-only=secret"});
            let result = spider_playback_result("https://media.invalid/episode.m3u8", &payload, 8);
            for (key, value) in metadata.as_object().unwrap() {
                assert_eq!(&result[key], value);
                assert!(!result[key].to_string().contains("media-only"));
            }
        }
    }

    #[test]
    fn parsed_spider_pages_preserve_tracks_without_advertising_page_quality_urls() {
        let payload = json!({"parse":1,"header":{"Cookie":"media-only=secret"},
            "subt":"data:text/vtt;base64,V0VCVlRUCgo=","subf":"vtt",
            "sourceDanmaku":{"kind":"match","title":"测试影片","index":"第1集","vodUrl":""},
            "urls":[{"name":"播放页","url":"https://page.invalid/watch"}]});
        let result = spider_playback_result("https://media.invalid/resolved.m3u8", &payload, 8);
        assert_eq!(result["sourceDanmaku"], payload["sourceDanmaku"]);
        assert!(result["subtitle"].is_object());
        assert!(
            result["urls"].is_null(),
            "unresolved quality pages are not media variants"
        );
        assert!(!result["sourceDanmaku"].to_string().contains("media-only"));
        let resolved = json!({"ok":true,"url":"https://media.invalid/resolved.m3u8","header":{},"parseName":"Rust 本地播放页解析","attempts":[{"ok":true}]});
        let tracked = with_spider_tracks(resolved.clone(), Some(&payload));
        for key in ["url", "header", "parseName", "attempts"] {
            assert_eq!(tracked[key], resolved[key]);
        }
        assert_eq!(tracked["sourceDanmaku"], payload["sourceDanmaku"]);
        assert!(tracked["subtitle"].is_object());
        assert!(tracked.get("urls").is_none());
    }

    #[test]
    fn spider_quality_variants_remain_in_source_order() {
        let urls = json!([
            {"name":"高清","url":"https://a.invalid/1080.m3u8","header":{"Referer":"https://source.invalid/"}},
            {"name":"流畅","url":"https://b.invalid/480.m3u8","header":{}}
        ]);
        let payload = json!({"urls":urls});
        let result = spider_playback_result("https://a.invalid/1080.m3u8", &payload, 0);
        assert_eq!(result["urls"], urls);
        assert_eq!(
            playback_variants(&result).unwrap(),
            urls.as_array().unwrap().clone()
        );
    }

    #[test]
    fn unsafe_quality_lists_are_rejected_before_registering_headers() {
        let valid = json!({"name":"高清","url":"https://media.invalid/video.m3u8","header":{}});
        for urls in [
            json!([]),
            json!(vec![valid.clone(); 65]),
            json!({"not":"an array"}),
            json!([{"name":"","url":"https://media.invalid/video.m3u8"}]),
            json!([{"name":"高清","url":"javascript:alert(1)"}]),
            json!([{"name":"高清","url":"https://secret:password@media.invalid/video.m3u8"}]),
            json!([{"name":"高清","url":"https://media.invalid/video.m3u8","header":"invalid"}]),
            json!([{"name":"高清","url":"https://media.invalid/video.m3u8","header":{"Referer":"bad\r\nheader"}}]),
        ] {
            assert!(playback_variants(&json!({"url":valid["url"],"urls":urls})).is_err());
        }
        assert!(
            playback_variants(&json!({"url":"https://other.invalid/video.m3u8","urls":[valid]}))
                .is_err()
        );
    }

    #[test]
    fn invalid_spider_subtitle_preserves_playable_video_and_reports_separate_error() {
        let payload = json!({"subt":"https://example.invalid/subtitle.srt","subf":"srt",
            "header":{"Referer":"https://example.invalid/"}});
        let result = spider_playback_result("https://example.invalid/video.m3u8", &payload, 12);
        assert_eq!(result["ok"], true);
        assert_eq!(result["url"], "https://example.invalid/video.m3u8");
        assert_eq!(result["header"], payload["header"]);
        assert_eq!(result["ms"], 12);
        assert!(result["subtitle"].is_null());
        assert!(!s(&result, "subtitleError").is_empty());
    }

    #[test]
    fn valid_spider_subtitle_is_preserved_without_an_error() {
        let payload = json!({"subt":"data:text/vtt;base64,V0VCVlRUCgo=","subf":"/vtt/utf-8"});
        let result = spider_playback_result("https://example.invalid/video.m3u8", &payload, 0);
        assert_eq!(result["ok"], true);
        assert!(
            crate::subtitle::SubtitleTrack::from_result(&result)
                .unwrap()
                .is_some()
        );
        assert!(result["subtitleError"].is_null());
    }

    #[test]
    fn upstream_subtitle_failure_is_visible_without_changing_video() {
        let payload = json!({"subt":null,"subtitleError":"字幕 HTTP 404"});
        let result = spider_playback_result("https://example.invalid/video.m3u8", &payload, 0);
        assert_eq!(result["ok"], true);
        assert_eq!(result["subtitleError"], "字幕 HTTP 404");
        assert!(result["subtitle"].is_null());
    }
}

#[cfg(test)]
mod inline_dash_tests {
    use super::*;

    fn manifest(video: &str, audio: &str) -> String {
        format!(
            r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT10S" minBufferTime="PT1S" profiles="urn:mpeg:dash:profile:isoff-on-demand:2011"><Period start="PT0S" duration="PT10S"><AdaptationSet contentType="video"><Representation id="v1" bandwidth="10000" codecs="avc1.640028" mimeType="video/mp4" width="320" height="180" frameRate="25" startWithSAP="1"><BaseURL>{video}</BaseURL><SegmentBase indexRange="10-19"><Initialization range="0-9"/></SegmentBase></Representation></AdaptationSet><AdaptationSet contentType="audio"><Representation id="a1" bandwidth="1000" codecs="mp4a.40.2" mimeType="audio/mp4" audioSamplingRate="48000" startWithSAP="1"><BaseURL>{audio}</BaseURL><SegmentBase indexRange="10-19"><Initialization range="0-9"/></SegmentBase></Representation></AdaptationSet></Period></MPD>"#
        )
    }

    fn media() -> (tempfile::TempDir, Arc<Media>) {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::storage::Store::open(folder.path()).unwrap());
        let sources = Arc::new(crate::sources::Sources::new(store).unwrap());
        let media = Arc::new(Media::new(Arc::new(Catalogue::new(sources))).unwrap());
        (folder, media)
    }

    #[tokio::test]
    async fn native_dash_manifest_is_served_by_rust_without_an_upstream_manifest_request() {
        let (_folder, media) = media();
        let xml = manifest(
            "https://video.invalid/video.m4s",
            "https://audio.invalid/audio.m4s",
        );
        let result = media.inline_dash_result(&json!({"parse":0,"type":"mpd","dashManifest":xml,"danmaku":"https://comment.bilibili.com/123.xml","header":{"Referer":"https://www.bilibili.com/","User-Agent":"native-fixture"}}), 15).unwrap();
        assert_eq!(result["kind"], "dash");
        assert_eq!(result["ms"], 15);
        assert_eq!(result["danmaku"], "https://comment.bilibili.com/123.xml");
        let address = s(&result, "url");
        assert!(address.starts_with("https://crayon-inline.invalid/dash/"));
        let proxy = media.start_proxy().await.unwrap();
        let client = reqwest::Client::new();
        let response = client.get(proxy.url(&address)).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/dash+xml"
        );
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(response.text().await.unwrap(), xml);
        let response = client.head(proxy.url(&address)).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_LENGTH],
            xml.len().to_string()
        );
        assert!(response.bytes().await.unwrap().is_empty());
        assert_eq!(
            media.headers("https://video.invalid/video.m4s").unwrap()["Referer"],
            "https://www.bilibili.com/"
        );
        let missing = format!(
            "https://crayon-inline.invalid/dash/{}.mpd",
            uuid::Uuid::new_v4()
        );
        assert_eq!(
            client
                .get(proxy.url(&missing))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn native_dash_manifest_rejects_secret_headers_and_dangerous_xml_before_granting_media() {
        let (_folder, media) = media();
        let valid = manifest(
            "https://video.invalid/video.m4s",
            "https://audio.invalid/audio.m4s",
        );
        for xml in [
            valid.replace("type=\"static\"", "type=\"dynamic\""),
            valid.replace("https://video.invalid/video.m4s", "file:///C:/private"),
            valid.replace("https://video.invalid/video.m4s", "https://user:secret@video.invalid/video.m4s"),
            valid.replace("https://video.invalid/video.m4s", "https://video.invalid/video.m4s#fragment"),
            valid.replace("<Period ", "<Period xmlns:xlink=\"http://www.w3.org/1999/xlink\" xlink:href=\"https://external.invalid/period.xml\" "),
            valid.replace("<Period ", "<ContentProtection/><Period "),
            format!("<!DOCTYPE MPD [<!ENTITY x 'unexpected'>]>{valid}"),
            valid.replace("<BaseURL>", "<?external url='https://external.invalid/'?><BaseURL>"),
            "x".repeat(1024 * 1024 + 1),
        ] {
            assert!(media.inline_dash_result(&json!({"parse":0,"type":"mpd","dashManifest":xml}), 0).is_err());
        }
        for headers in [
            json!({"Cookie":"secret"}),
            json!({"Authorization":"Bearer secret"}),
            json!({"Referer":"https://user:secret@source.invalid/"}),
            json!({"User-Agent":"bad\r\nvalue"}),
        ] {
            assert!(
                media
                    .inline_dash_result(
                        &json!({"parse":0,"type":"mpd","dashManifest":valid,"header":headers}),
                        0
                    )
                    .is_err()
            );
        }
        assert!(
            !media
                .headers("https://video.invalid/video.m4s")
                .unwrap()
                .as_object()
                .unwrap()
                .contains_key("Cookie")
        );
    }
}

#[cfg(test)]
mod inline_hls_tests {
    use super::*;

    fn media() -> (tempfile::TempDir, Arc<Media>) {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::storage::Store::open(folder.path()).unwrap());
        let sources = Arc::new(crate::sources::Sources::new(store).unwrap());
        (
            folder,
            Arc::new(Media::new(Arc::new(Catalogue::new(sources))).unwrap()),
        )
    }
    fn manifest(target: &str) -> String {
        format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:600\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXTINF:600,\n{target}\n#EXT-X-ENDLIST\n"
        )
    }

    #[tokio::test]
    async fn native_hls_is_rewritten_in_memory_and_preserves_range_queries_and_public_headers() {
        let (_folder, media) = media();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = seen.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = format!(
            "http://{}/segment.mp4?sig=a%2Fb%2Bc&blank=",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route(
                    "/segment.mp4",
                    get(move |uri: axum::http::Uri, headers: HeaderMap| {
                        let recorded = recorded.clone();
                        async move {
                            recorded.lock().unwrap().push((uri.to_string(), headers));
                            Response::builder()
                                .status(StatusCode::PARTIAL_CONTENT)
                                .header(header::CONTENT_TYPE, "video/mp4")
                                .header(header::CONTENT_RANGE, "bytes 4-7/16")
                                .header(header::ACCEPT_RANGES, "bytes")
                                .body(Body::from("data"))
                                .unwrap()
                        }
                    }),
                ),
            )
            .await
            .unwrap();
        });
        let playlist = manifest(&target);
        let result = media.inline_hls_result(&json!({"parse":0,"type":"m3u8","hlsManifest":playlist,"header":{"User-Agent":"hls-fixture","Accept":"*/*"},"sourceDanmaku":{"provider":"fixture"}}), 17).unwrap();
        assert_eq!(result["kind"], "hls");
        assert_eq!(result["ms"], 17);
        assert_eq!(result["sourceDanmaku"]["provider"], "fixture");
        let address = s(&result, "url");
        assert!(address.starts_with("https://crayon-inline.invalid/hls/"));
        let proxy = media.start_proxy().await.unwrap();
        let client = reqwest::Client::new();
        let response = client.get(proxy.url(&address)).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/vnd.apple.mpegurl"
        );
        let length = response.headers()[header::CONTENT_LENGTH].clone();
        let rewritten = response.text().await.unwrap();
        assert_eq!(
            rewritten,
            rewrite_playlist(&playlist, &address, &proxy.base)
        );
        assert_eq!(length, rewritten.len().to_string());
        assert!(
            seen.lock().unwrap().is_empty(),
            "serving an inline list must not fetch a segment"
        );
        let response = client.head(proxy.url(&address)).send().await.unwrap();
        assert_eq!(response.headers()[header::CONTENT_LENGTH], length);
        assert!(response.bytes().await.unwrap().is_empty());
        let segment = rewritten
            .lines()
            .find(|line| !line.starts_with('#') && !line.is_empty())
            .unwrap();
        let response = client
            .get(segment)
            .header(header::RANGE, "bytes=4-7")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes 4-7/16");
        assert_eq!(response.bytes().await.unwrap(), "data");
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].0, "/segment.mp4?sig=a%2Fb%2Bc&blank=");
        assert_eq!(requests[0].1[header::USER_AGENT], "hls-fixture");
        assert_eq!(requests[0].1[header::ACCEPT], "*/*");
        assert_eq!(requests[0].1[header::RANGE], "bytes=4-7");
        assert!(!requests[0].1.contains_key(header::COOKIE));
        assert!(!requests[0].1.contains_key(header::AUTHORIZATION));
        server.abort();
    }

    #[tokio::test]
    async fn missing_and_malformed_internal_hls_addresses_never_reach_the_network() {
        let (_folder, media) = media();
        let proxy = media.start_proxy().await.unwrap();
        let client = reqwest::Client::new();
        let missing = format!(
            "https://crayon-inline.invalid/hls/{}.m3u8",
            uuid::Uuid::new_v4()
        );
        assert_eq!(
            client
                .get(proxy.url(&missing))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        for invalid in [
            "http://crayon-inline.invalid/hls/a.m3u8",
            "https://crayon-inline.invalid/hls/a.m3u8?secret=x",
            "https://crayon-inline.invalid/hls/../../private",
        ] {
            assert_eq!(
                client
                    .get(proxy.url(invalid))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::BAD_GATEWAY
            );
        }
    }

    #[test]
    fn invalid_payloads_do_not_grant_headers_or_hide_conflicting_playback_contracts() {
        let (_folder, media) = media();
        let target = "https://hls.invalid/segment.mp4";
        let base = json!({"parse":0,"type":"m3u8","hlsManifest":manifest(target),"header":{"User-Agent":"must-not-be-granted"}});
        for (key, value) in [
            ("hlsManifest", json!(manifest("file:///C:/private"))),
            ("hlsManifest", json!(1)),
            ("header", json!({"Authorization":"secret"})),
            ("dashManifest", json!("<MPD/>")),
            ("urls", json!([])),
            ("parse", json!(1)),
            ("type", json!("mp4")),
            ("url", json!(target)),
        ] {
            let mut payload = base.clone();
            payload[key] = value;
            assert!(media.inline_hls_result(&payload, 0).is_err());
            assert!(media.grants.lock().unwrap().is_empty());
        }
        assert!(media.inline_dash_result(&json!({"parse":0,"type":"mpd","dashManifest":"<MPD/>","hlsManifest":manifest(target)}), 0).is_err());
    }
}

#[cfg(test)]
mod hls_context_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn media() -> (tempfile::TempDir, Arc<Media>) {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::storage::Store::open(folder.path()).unwrap());
        let sources = Arc::new(crate::sources::Sources::new(store).unwrap());
        (
            folder,
            Arc::new(Media::new(Arc::new(Catalogue::new(sources))).unwrap()),
        )
    }

    #[tokio::test]
    async fn transformed_hls_refreshes_live_children_and_proxies_keys_maps_and_ranges() {
        let (_folder, media) = media();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = seen.clone();
        let sequence = Arc::new(AtomicUsize::new(0));
        let next_sequence = sequence.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().fallback(get(move |uri: axum::http::Uri, headers: HeaderMap| {
            let seen = recorded.clone();
            let sequence = next_sequence.clone();
            async move {
                seen.lock().unwrap().push((uri.to_string(), headers));
                match uri.path() {
                    "/channel/master.m3u8" => Response::builder().header(header::CONTENT_TYPE, "application/vnd.apple.mpegurl").body(Body::from("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=10000\nlive/index.m3u8\n")).unwrap(),
                    "/channel/live/index.m3u8" => {
                        let current = sequence.fetch_add(1, Ordering::SeqCst) + 1;
                        Response::builder().header(header::CONTENT_TYPE, "application/vnd.apple.mpegurl").body(Body::from(format!("#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:{current}\n#EXT-X-KEY:METHOD=AES-128,URI=\"../keys/key.bin\"\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:6,\npart{current}.ts\n"))).unwrap()
                    }
                    "/channel/live/part2.ts" => Response::builder().status(StatusCode::PARTIAL_CONTENT).header(header::CONTENT_TYPE, "video/mp2t").header(header::CONTENT_RANGE, "bytes 4-7/16").body(Body::from("part")).unwrap(),
                    "/channel/keys/key.bin" => Response::builder().header(header::CONTENT_TYPE, "application/octet-stream").body(Body::from([0_u8;16].to_vec())).unwrap(),
                    "/channel/live/init.mp4" => Response::builder().header(header::CONTENT_TYPE, "video/mp4").body(Body::from("init")).unwrap(),
                    _ => Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap(),
                }
            }
        }));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        media.register(
            &origin,
            &json!({"Cookie":"private","Authorization":"Bearer private"}),
        );
        let address = media
            .hls_contexts
            .insert(
                &format!("{origin}/channel/master.m3u8?sign=a%2Fb+z&secret=omit&pid=7"),
                &json!({"kind":"hxq-v1","cdnBase":origin}),
                &json!({"User-Agent":"hxq-media-fixture","Accept":"*/*"}),
            )
            .unwrap();
        let proxy = media.start_proxy().await.unwrap();
        let client = reqwest::Client::new();
        let master = client.get(proxy.url(&address)).send().await.unwrap();
        assert_eq!(master.status(), StatusCode::OK);
        let master = master.text().await.unwrap();
        let child = master
            .lines()
            .find(|line| line.starts_with("http"))
            .unwrap();
        assert!(child.starts_with(&proxy.base));
        assert!(child.contains("&hls="));
        let first = client
            .get(child)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(first.contains("#EXT-X-MEDIA-SEQUENCE:1"));
        let second = client
            .get(child)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(second.contains("#EXT-X-MEDIA-SEQUENCE:2"));
        assert!(!second.contains("ENDLIST"));
        let segment = second
            .lines()
            .find(|line| line.starts_with("http"))
            .unwrap();
        let response = client
            .get(segment)
            .header(header::RANGE, "bytes=4-7")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes 4-7/16");
        assert_eq!(response.text().await.unwrap(), "part");
        for (tag, expected) in [("#EXT-X-KEY", 16), ("#EXT-X-MAP", 4)] {
            let line = second.lines().find(|line| line.starts_with(tag)).unwrap();
            let target = line
                .split("URI=\"")
                .nth(1)
                .unwrap()
                .split('\"')
                .next()
                .unwrap();
            assert!(target.starts_with(&proxy.base));
            let response = client.get(target).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.bytes().await.unwrap().len(), expected);
        }
        let head = client.head(child).send().await.unwrap();
        assert_eq!(head.status(), StatusCode::OK);
        assert!(head.bytes().await.unwrap().is_empty());
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 7);
        for (uri, headers) in seen.iter() {
            assert_eq!(headers[header::USER_AGENT], "hxq-media-fixture");
            assert_eq!(headers[header::ACCEPT], "*/*");
            assert!(!headers.contains_key(header::COOKIE));
            assert!(!headers.contains_key(header::AUTHORIZATION));
            if !uri.starts_with("/channel/master.m3u8") {
                assert!(uri.contains("?pid=7&sign=a%2Fb+z"), "{uri}");
                assert!(!uri.contains("secret"));
            }
        }
        server.abort();
    }

    #[tokio::test]
    async fn dm84_hls_context_streams_ts_prefixes_without_changing_unscoped_or_ranged_bytes() {
        let (_folder, media) = media();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let calls = seen.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let mut segment = vec![0x11; 23 + 3 * 188];
        for index in (23..segment.len()).step_by(188) {
            segment[index] = 0x47;
        }
        let upstream = segment.clone();
        let app = Router::new().fallback(get(move |uri: axum::http::Uri, headers: HeaderMap| {
            let segment = upstream.clone();
            let calls = calls.clone();
            async move {
                calls.lock().unwrap().push(headers.clone());
                match uri.path() {
                    "/master.m3u8" => Body::from("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=10000\nchild.m3u8\n").into_response(),
                    "/child.m3u8" => Body::from("#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:6,\npart.ts?sig=a%2Fb+raw\n").into_response(),
                    "/key.bin" => vec![0_u8; 16].into_response(),
                    "/init.mp4" => vec![0_u8; 32].into_response(),
                    "/error.ts" => (StatusCode::FORBIDDEN, segment).into_response(),
                    "/part.ts" => {
                        let mut out = Response::builder().header(header::CONTENT_TYPE, "image/png").header(header::CONTENT_LENGTH, segment.len()).header(header::ACCEPT_RANGES, "bytes");
                        if headers.contains_key(header::RANGE) {
                            out = out.status(StatusCode::PARTIAL_CONTENT).header(header::CONTENT_RANGE, format!("bytes 0-{}/{}", segment.len()-1, segment.len()));
                        }
                        let chunks = segment.chunks(127).map(|chunk| Ok::<_,std::io::Error>(axum::body::Bytes::copy_from_slice(chunk))).collect::<Vec<_>>();
                        out.body(Body::from_stream(stream::iter(chunks))).unwrap()
                    }
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            }
        }));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        media.register(
            &origin,
            &json!({"Cookie":"private","Authorization":"private"}),
        );
        let address = media
            .hls_contexts
            .insert(
                &format!("{origin}/master.m3u8"),
                &json!({"kind":"dm84-ts-prefix-v1"}),
                &json!({"User-Agent":"dm84-media-fixture"}),
            )
            .unwrap();
        let proxy = media.start_proxy().await.unwrap();
        let client = reqwest::Client::new();
        let master = client
            .get(proxy.url(&address))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let child = master
            .lines()
            .find(|line| line.starts_with("http"))
            .unwrap();
        let playlist = client
            .get(child)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let part = playlist
            .lines()
            .find(|line| line.starts_with("http"))
            .unwrap();
        assert!(part.contains("&hls="));
        let response = client.get(part).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key(header::CONTENT_LENGTH));
        assert!(!response.headers().contains_key(header::ACCEPT_RANGES));
        assert_eq!(response.bytes().await.unwrap().as_ref(), &segment[23..]);
        for (tag, expected) in [("#EXT-X-KEY", 16), ("#EXT-X-MAP", 32)] {
            let line = playlist.lines().find(|line| line.starts_with(tag)).unwrap();
            let target = line
                .split("URI=\"")
                .nth(1)
                .unwrap()
                .split('\"')
                .next()
                .unwrap();
            assert_eq!(
                client
                    .get(target)
                    .send()
                    .await
                    .unwrap()
                    .bytes()
                    .await
                    .unwrap()
                    .len(),
                expected
            );
        }
        let response = client.head(part).send().await.unwrap();
        assert_eq!(
            response.headers()[header::CONTENT_LENGTH],
            segment.len().to_string()
        );
        assert!(response.bytes().await.unwrap().is_empty());
        let response = client
            .get(part)
            .header(header::RANGE, format!("bytes=0-{}", segment.len() - 1))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.bytes().await.unwrap().as_ref(), segment);
        let scoped_error = part.replace("part.ts", "error.ts");
        let response = client.get(scoped_error).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(response.bytes().await.unwrap().as_ref(), segment);
        for headers in seen.lock().unwrap().iter() {
            assert_eq!(headers[header::USER_AGENT], "dm84-media-fixture");
            assert!(!headers.contains_key(header::COOKIE));
            assert!(!headers.contains_key(header::AUTHORIZATION));
        }
        assert_eq!(
            client
                .get(proxy.url(&format!("{origin}/part.ts")))
                .send()
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap()
                .as_ref(),
            segment
        );
        server.abort();
    }

    #[tokio::test]
    async fn missing_or_expired_hls_context_never_falls_back_to_upstream() {
        let (_folder, media) = media();
        let proxy = media.start_proxy().await.unwrap();
        let client = reqwest::Client::new();
        let id = uuid::Uuid::new_v4().to_string();
        let root = format!("https://crayon-inline.invalid/hls-live/{id}.m3u8");
        assert_eq!(
            client.get(proxy.url(&root)).send().await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        let child = format!("{}&hls={id}", proxy.url("http://127.0.0.1:1/never"));
        assert_eq!(
            client.get(child).send().await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        let invalid = format!("{}&hls=invalid", proxy.url("http://127.0.0.1:1/never"));
        assert_eq!(
            client.get(invalid).send().await.unwrap().status(),
            StatusCode::BAD_GATEWAY
        );
    }
}
