// Independently translated from the public HHJX runner; live playback remains unverified.
use super::{Request, UA, validate_url};
use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use reqwest::{StatusCode, header};
use serde_json::Value;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

const CNA_ENDPOINT: &str = "https://log.mmstat.com/eg.js";
const UPS_ENDPOINT: &str = "https://ups.youku.com/ups/get.json";
const REFERER: &str = "https://hhjx.hhplayer.com/";
const MAX_CNA_BYTES: usize = 64 * 1024;
const MAX_UPS_BYTES: usize = 8 * 1024 * 1024;
const MAX_STREAMS: usize = 2048;
const MAX_FIELD: usize = 8192;

struct Endpoints {
    cna: Url,
    ups: Url,
}

impl Endpoints {
    fn production() -> Result<Self> {
        Ok(Self {
            cna: Url::parse(CNA_ENDPOINT).context("优酷固定 CNA 地址无效")?,
            ups: Url::parse(UPS_ENDPOINT).context("优酷固定 UPS 地址无效")?,
        })
    }
}

pub(super) async fn resolve(vid: &str, request: &mut Request<'_>) -> Result<String> {
    resolve_at(vid, request, &Endpoints::production()?).await
}

async fn resolve_at(vid: &str, request: &mut Request<'_>, endpoints: &Endpoints) -> Result<String> {
    if vid.is_empty() || vid.len() > MAX_FIELD || vid.chars().any(char::is_control) {
        bail!("优酷视频标识无效");
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("优酷请求时间无效")?;
    let callback = format!(
        "__hhjx_youku_{}_{}",
        now.as_millis(),
        uuid::Uuid::new_v4().simple()
    );
    let mut address = endpoints.cna.clone();
    address
        .query_pairs_mut()
        .append_pair("_", &now.as_millis().to_string());
    let bootstrap = anonymous_get(address, request, MAX_CNA_BYTES, 10.0).await?;
    let etag = bootstrap.etag.context("优酷公开 CNA 响应缺少 ETag")?;
    let cna = cna(&etag)?;
    let mut address = endpoints.ups.clone();
    address
        .query_pairs_mut()
        .append_pair("vid", vid)
        .append_pair("ccode", "0564")
        .append_pair("client_ip", "192.168.1.1")
        .append_pair("utid", &cna)
        .append_pair("client_ts", &now.as_secs().to_string())
        .append_pair("callback", &callback);
    let response = anonymous_get(address, request, MAX_UPS_BYTES, 15.0).await?;
    media(&parse_jsonp(&response.bytes, &callback)?)
}

struct AnonymousResponse {
    etag: Option<String>,
    bytes: Vec<u8>,
}

async fn anonymous_get(
    address: Url,
    request: &mut Request<'_>,
    limit: usize,
    timeout_cap: f64,
) -> Result<AnonymousResponse> {
    validate_url(&address)?;
    request.assert_account_scope()?;
    if request.cancel.is_cancelled() {
        bail!("请求已取消");
    }
    if !request.timeout.is_finite() || request.timeout <= 0.0 {
        bail!("优酷请求超时参数无效");
    }
    let timeout = request.timeout.min(timeout_cap);
    request.remaining = request
        .remaining
        .checked_sub(1)
        .context("原生 Spider 超过 HTTP 请求预算")?;
    // The shared client has no cookie jar; configured source headers are never consulted.
    let operation = request
        .client
        .get(address.clone())
        .header(header::USER_AGENT, UA)
        .header(header::REFERER, REFERER)
        .header(header::ACCEPT, "*/*")
        .timeout(Duration::from_secs_f64(timeout))
        .send();
    let response = tokio::select! {
        biased;
        _ = request.cancel.cancelled() => bail!("请求已取消"),
        response = operation => response.map_err(|error|error.without_url()).context("优酷匿名请求失败")?,
    };
    request.assert_account_scope()?;
    if response.status() != StatusCode::OK {
        bail!("优酷匿名接口 HTTP {}", response.status().as_u16());
    }
    if response.url() != &address {
        bail!("优酷匿名接口不允许重定向");
    }
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        bail!("优酷匿名响应超过大小预算");
    }
    let etag = {
        let values = response.headers().get_all(header::ETAG);
        let mut values = values.iter();
        let value = values
            .next()
            .map(|value| value.to_str().map(str::to_owned))
            .transpose()
            .context("优酷匿名响应 ETag 格式无效")?;
        if values.next().is_some() {
            bail!("优酷匿名响应 ETag 重复");
        }
        value
    };
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = tokio::select! {
        biased;
        _ = request.cancel.cancelled() => bail!("请求已取消"),
        chunk = stream.next() => chunk,
    } {
        request.assert_account_scope()?;
        let chunk = chunk
            .map_err(|error| error.without_url())
            .context("读取优酷匿名响应失败")?;
        if chunk.len() > limit.saturating_sub(bytes.len()) {
            bail!("优酷匿名响应超过大小预算");
        }
        bytes.extend_from_slice(&chunk);
    }
    request.assert_account_scope()?;
    Ok(AnonymousResponse { etag, bytes })
}

fn parse_jsonp(bytes: &[u8], callback: &str) -> Result<Value> {
    if bytes.len() > MAX_UPS_BYTES
        || callback.is_empty()
        || callback.len() > 128
        || !callback.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphabetic()
                || matches!(byte, b'_' | b'$')
                || (index > 0 && byte.is_ascii_digit())
        })
    {
        bail!("优酷 JSONP 回调格式无效");
    }
    let body = std::str::from_utf8(bytes)
        .context("优酷 JSONP 不是 UTF-8")?
        .trim();
    let body = body
        .strip_prefix(callback)
        .map(str::trim_start)
        .and_then(|value| value.strip_prefix('('))
        .context("优酷 JSONP 回调不匹配")?
        .trim_end();
    let body = body.strip_suffix(';').unwrap_or(body).trim_end();
    let body = body.strip_suffix(')').context("优酷 JSONP 包装无效")?;
    serde_json::from_str(body).context("优酷 JSONP 内容不是单一合法 JSON")
}

fn cna(etag: &str) -> Result<String> {
    let value = etag
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .context("优酷 CNA ETag 必须是强实体标签")?;
    if !(8..=256).contains(&value.len())
        || !value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=' | b'_' | b'-')
        })
    {
        bail!("优酷公开 CNA 字段无效");
    }
    Ok(value.to_owned())
}

fn number(value: Option<&Value>) -> Result<f64> {
    let number = match value {
        None | Some(Value::Null) => 0.0,
        Some(Value::Number(number)) => number.as_f64().context("优酷数值元数据无效")?,
        Some(Value::String(value)) => {
            let value = value.trim();
            if value.is_empty() {
                return Ok(0.0);
            }
            if value.len() > 128
                || !value.bytes().all(|byte| {
                    byte.is_ascii_digit() || matches!(byte, b'+' | b'-' | b'.' | b'e' | b'E')
                })
            {
                bail!("优酷数值元数据不是十进制");
            }
            value.parse::<f64>().context("优酷数值元数据无效")?
        }
        _ => bail!("优酷数值元数据类型无效"),
    };
    if !number.is_finite() || number < 0.0 {
        bail!("优酷数值元数据必须有限且非负");
    }
    Ok(number)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|value| value != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn trial(value: &Value) -> bool {
    match value {
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
        _ => truthy(value),
    }
}

fn media(response: &Value) -> Result<String> {
    if !response.is_object() || response.get("error").is_some_and(|value| !value.is_null()) {
        bail!("优酷接口拒绝请求");
    }
    if let Some(envelope) = response.get("e")
        && (!envelope.is_object() || envelope.get("code").and_then(Value::as_f64) != Some(0.0))
    {
        bail!("优酷接口信封状态无效");
    }
    let data = response
        .get("data")
        .filter(|value| value.is_object())
        .context("优酷接口缺少媒体元数据")?;
    if data.get("error").is_some_and(|value| !value.is_null()) {
        bail!("优酷媒体接口拒绝请求");
    }
    if data.get("trial").is_some_and(trial) {
        bail!("优酷媒体为试看内容");
    }
    let total_ms = number(data.get("video").and_then(|video| video.get("seconds")))? * 1000.0;
    if !total_ms.is_finite() || total_ms <= 0.0 {
        bail!("优酷缺少可核实的完整视频时长");
    }
    let streams = data
        .get("stream")
        .and_then(Value::as_array)
        .filter(|streams| !streams.is_empty() && streams.len() <= MAX_STREAMS)
        .context("优酷没有预算内的媒体流")?;
    let mut best: Option<(&Value, f64, f64)> = None;
    for stream in streams {
        match stream.get("m3u8_url") {
            None | Some(Value::Null) => continue,
            Some(Value::String(value)) if value.is_empty() => continue,
            Some(Value::String(_)) => {}
            _ => bail!("优酷媒体地址字段类型无效"),
        }
        let area = number(stream.get("width"))? * number(stream.get("height"))?;
        let size = number(stream.get("size"))?;
        if !area.is_finite() {
            bail!("优酷画质面积无效");
        }
        // Equal scores keep the first entry, matching the runner's stable sort.
        if best.is_none_or(|(_, best_area, best_size)| {
            area > best_area || (area == best_area && size > best_size)
        }) {
            best = Some((stream, area, size));
        }
    }
    let (selected, area, _) = best.context("优酷没有可用媒体流")?;
    if area <= 0.0 {
        bail!("优酷缺少可核实的画质尺寸");
    }
    let milliseconds = selected.get("milliseconds_video");
    let parsed_milliseconds = number(milliseconds)?;
    let duration_ms = if milliseconds.is_some_and(truthy) {
        parsed_milliseconds
    } else {
        number(selected.get("duration"))?
    };
    // Unknown duration cannot prove that an apparently free stream is complete.
    if duration_ms <= 0.0 || duration_ms + 3000.0 < total_ms {
        bail!("优酷媒体时长不完整或无法核实");
    }
    let raw = selected["m3u8_url"]
        .as_str()
        .context("优酷媒体地址字段无效")?;
    if raw.is_empty() || raw.len() > MAX_FIELD || raw.chars().any(char::is_control) {
        bail!("优酷媒体地址字段无效");
    }
    let target = Url::parse(raw).context("优酷媒体地址无效")?;
    validate_url(&target)?;
    if raw
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
    {
        return Ok(format!("https://{}", &raw[7..]));
    }
    if !raw
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        bail!("优酷媒体必须使用绝对 HTTP 或 HTTPS 地址");
    }
    Ok(raw.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        http::{HeaderMap, Uri},
        response::IntoResponse,
        routing::get,
    };
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tokio_util::sync::CancellationToken;

    const RAW_MEDIA: &str = "http://media.invalid/master.m3u8?sig=a%2Fb+raw&x=1%26two";
    const MEDIA: &str = "https://media.invalid/master.m3u8?sig=a%2Fb+raw&x=1%26two";
    const PRIVATE: &str = "fixture-private-credentials";
    const CNA: &str = "fixture-anonymous-cna";

    fn full() -> Value {
        json!({"e":{"code":0},"data":{"video":{"seconds":60},"trial":{},"stream":[{"stream_type":"fixture","width":1920,"height":1080,"size":1000,"milliseconds_video":60000,"m3u8_url":RAW_MEDIA}]}})
    }

    #[derive(Clone, Copy)]
    enum Mode {
        Valid,
        MissingEtag,
        WeakEtag,
        CnaError,
        CnaRedirect,
        UpsError,
        WrongCallback,
        ScriptSuffix,
        UpsRedirect,
    }

    #[derive(Clone)]
    struct Call {
        uri: Uri,
        headers: HeaderMap,
    }

    struct Fixture {
        endpoints: Endpoints,
        calls: Arc<Mutex<Vec<Call>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl Fixture {
        async fn new(payload: Value, mode: Mode) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let root = format!("http://{}/", listener.local_addr().unwrap());
            let calls = Arc::new(Mutex::new(Vec::new()));
            let router = Router::new().fallback(get({
                let calls = calls.clone();
                move |uri: Uri, headers: HeaderMap| {
                    let calls = calls.clone();
                    let payload = payload.clone();
                    async move {
                        calls.lock().unwrap().push(Call {
                            uri: uri.clone(),
                            headers,
                        });
                        match uri.path() {
                            "/eg.js" => match mode {
                                Mode::CnaError => (StatusCode::FORBIDDEN, PRIVATE).into_response(),
                                Mode::CnaRedirect => (
                                    StatusCode::FOUND,
                                    [("Location", "http://localhost:1/private")],
                                    PRIVATE,
                                )
                                    .into_response(),
                                Mode::MissingEtag => PRIVATE.into_response(),
                                Mode::WeakEtag => (
                                    [("ETag", format!("W/\"{CNA}\""))],
                                    "throw new Error('must never execute');",
                                )
                                    .into_response(),
                                _ => (
                                    [
                                        ("ETag", format!("\"{CNA}\"")),
                                        ("Set-Cookie", format!("cna={PRIVATE}; HttpOnly")),
                                    ],
                                    "throw new Error('must never execute');",
                                )
                                    .into_response(),
                            },
                            "/ups" => {
                                if matches!(mode, Mode::UpsError) {
                                    return (StatusCode::FORBIDDEN, PRIVATE).into_response();
                                }
                                if matches!(mode, Mode::UpsRedirect) {
                                    return (
                                        StatusCode::FOUND,
                                        [("Location", "http://localhost:1/private")],
                                        PRIVATE,
                                    )
                                        .into_response();
                                }
                                let query = url::form_urlencoded::parse(
                                    uri.query().unwrap_or("").as_bytes(),
                                )
                                .into_owned()
                                .collect::<Vec<_>>();
                                let callback = query
                                    .iter()
                                    .find(|(key, _)| key == "callback")
                                    .map(|(_, value)| value.as_str())
                                    .unwrap_or("missing");
                                let callback = if matches!(mode, Mode::WrongCallback) {
                                    "__wrong_callback"
                                } else {
                                    callback
                                };
                                let suffix = if matches!(mode, Mode::ScriptSuffix) {
                                    ";throw new Error('private-upstream-text');"
                                } else {
                                    ";"
                                };
                                format!("{callback}({payload}){suffix}").into_response()
                            }
                            _ => (StatusCode::NOT_FOUND, PRIVATE).into_response(),
                        }
                    }
                }
            }));
            let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            Self {
                endpoints: Endpoints {
                    cna: Url::parse(&format!("{root}eg.js")).unwrap(),
                    ups: Url::parse(&format!("{root}ups")).unwrap(),
                },
                calls,
                task,
            }
        }

        fn request<'a>(&self, cancel: &'a CancellationToken) -> Request<'a> {
            Request::new(
                &json!({"spiderClass":"com.github.catvod.spider.Dm84","ext":self.endpoints.cna.as_str(),"header":{"Cookie":PRIVATE,"Authorization":PRIVATE,"X-Private":PRIVATE}}),
                2.0,
                cancel,
            ).unwrap()
        }
    }

    fn private_absent(error: &anyhow::Error) {
        let message = format!("{error:#}");
        for private in [PRIVATE, CNA, "private-upstream-text", "sig=", "utid="] {
            assert!(!message.contains(private));
        }
    }

    #[tokio::test]
    async fn production_entry_has_fixed_endpoints_and_rejects_invalid_vid_before_network() {
        let endpoints = Endpoints::production().unwrap();
        assert_eq!(endpoints.cna.as_str(), "https://log.mmstat.com/eg.js");
        assert_eq!(endpoints.ups.as_str(), "https://ups.youku.com/ups/get.json");
        let cancel = CancellationToken::new();
        let mut request = Request::new(
            &json!({"spiderClass":"com.github.catvod.spider.Dm84","ext":"http://127.0.0.1:1/","header":{"Cookie":PRIVATE,"Authorization":PRIVATE,"X-Private":PRIVATE}}),
            2.0,
            &cancel,
        ).unwrap();
        let original_headers = request.headers.clone();
        let remaining = request.remaining;
        for vid in [
            String::new(),
            "fixture\nvid".to_owned(),
            "x".repeat(MAX_FIELD + 1),
        ] {
            private_absent(&resolve(&vid, &mut request).await.unwrap_err());
            assert_eq!(request.remaining, remaining);
            assert_eq!(request.headers, original_headers);
            assert!(request.response_cookies.is_empty());
        }
    }

    #[tokio::test]
    async fn anonymous_protocol_uses_etag_exact_query_and_no_inherited_headers() {
        let f = Fixture::new(full(), Mode::Valid).await;
        let cancel = CancellationToken::new();
        let mut request = f.request(&cancel);
        let original = request.headers.clone();
        let remaining = request.remaining;
        let vid = "fixture-vid==&encoded=%2F+raw";
        let output = resolve_at(vid, &mut request, &f.endpoints).await.unwrap();
        assert_eq!(output, MEDIA);
        assert_eq!(request.remaining, remaining - 2);
        assert_eq!(request.headers, original);
        assert!(request.response_cookies.is_empty());
        let calls = f.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].uri.path(), "/eg.js");
        assert_eq!(calls[1].uri.path(), "/ups");
        let bootstrap_query = url::form_urlencoded::parse(calls[0].uri.query().unwrap().as_bytes())
            .into_owned()
            .collect::<Vec<_>>();
        assert_eq!(bootstrap_query.len(), 1);
        assert_eq!(bootstrap_query[0].0, "_");
        assert!(bootstrap_query[0].1.parse::<u128>().unwrap() > 0);
        for call in calls.iter() {
            for header in ["cookie", "authorization", "x-private"] {
                assert!(!call.headers.contains_key(header));
            }
            assert_eq!(call.headers["referer"], REFERER);
            assert_eq!(call.headers["user-agent"], UA);
        }
        let query = url::form_urlencoded::parse(calls[1].uri.query().unwrap().as_bytes())
            .into_owned()
            .collect::<Vec<_>>();
        assert_eq!(
            query
                .iter()
                .map(|(key, _)| key.as_str())
                .collect::<Vec<_>>(),
            ["vid", "ccode", "client_ip", "utid", "client_ts", "callback"]
        );
        assert_eq!(query[0].1, vid);
        assert_eq!(query[1].1, "0564");
        assert_eq!(query[2].1, "192.168.1.1");
        assert_eq!(query[3].1, CNA);
        assert!(query[4].1.parse::<u64>().unwrap() > 0);
        assert!(query[5].1.starts_with("__hhjx_youku_"));
        assert!(!query[5].1.contains(['(', ')', '.', '[', ']']));
    }

    #[tokio::test]
    async fn anonymous_protocol_refuses_transport_and_callback_failures_without_retry() {
        for mode in [
            Mode::MissingEtag,
            Mode::WeakEtag,
            Mode::CnaError,
            Mode::CnaRedirect,
            Mode::UpsError,
            Mode::WrongCallback,
            Mode::ScriptSuffix,
            Mode::UpsRedirect,
        ] {
            let f = Fixture::new(full(), mode).await;
            let cancel = CancellationToken::new();
            let mut request = f.request(&cancel);
            let original = request.headers.clone();
            let error = resolve_at("fixture", &mut request, &f.endpoints)
                .await
                .unwrap_err();
            private_absent(&error);
            assert_eq!(request.headers, original);
            assert!((1..=2).contains(&f.calls.lock().unwrap().len()));
        }
    }

    #[tokio::test]
    async fn anonymous_protocol_cancellation_budget_and_invalid_timeout_prevent_network() {
        for cancelled in [true, false] {
            let f = Fixture::new(full(), Mode::Valid).await;
            let cancel = CancellationToken::new();
            if cancelled {
                cancel.cancel();
            }
            let mut request = f.request(&cancel);
            if !cancelled {
                request.remaining = 0;
            }
            let error = resolve_at("fixture", &mut request, &f.endpoints)
                .await
                .unwrap_err();
            private_absent(&error);
            assert!(f.calls.lock().unwrap().is_empty());
        }
        for timeout in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let f = Fixture::new(full(), Mode::Valid).await;
            let cancel = CancellationToken::new();
            let mut request = f.request(&cancel);
            let remaining = request.remaining;
            request.timeout = timeout;
            private_absent(
                &resolve_at("fixture", &mut request, &f.endpoints)
                    .await
                    .unwrap_err(),
            );
            assert_eq!(request.remaining, remaining);
            assert!(f.calls.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn jsonp_requires_the_exact_callback_and_only_one_json_value() {
        let callback = "__hhjx_youku_fixture";
        for body in [
            "__hhjx_youku_fixture({\"data\":{}});",
            "  __hhjx_youku_fixture ( {\"data\":{}} )  ",
        ] {
            assert_eq!(
                parse_jsonp(body.as_bytes(), callback).unwrap(),
                json!({"data":{}})
            );
        }
        for body in [
            "{}",
            "wrong({});",
            "__hhjx_youku_fixture.evil({});",
            "__hhjx_youku_fixture({});evil()",
            "__hhjx_youku_fixture({},{});",
            "__hhjx_youku_fixture(({}));",
            "__hhjx_youku_fixture({/* private-upstream-text */});",
        ] {
            private_absent(&parse_jsonp(body.as_bytes(), callback).unwrap_err());
        }
    }

    #[test]
    fn cna_only_accepts_a_bounded_strong_etag_without_executing_its_body() {
        assert_eq!(cna("\"fixture-cna==\"").unwrap(), "fixture-cna==");
        for etag in [
            "",
            "fixture-cna",
            "W/\"fixture-cna\"",
            "\"short\"",
            "\"fixture\nprivate\"",
            "\"fixture;private\"",
        ] {
            private_absent(&cna(etag).unwrap_err());
        }
        assert!(cna(&format!("\"{}\"", "x".repeat(257))).is_err());
    }

    #[test]
    fn media_sorts_geometry_then_size_stably_without_stream_type_guesses() {
        let mut payload = full();
        let stream = payload["data"]["stream"][0].clone();
        let mut low = stream.clone();
        low["stream_type"] = json!("advertised-4k");
        low["width"] = json!(640);
        low["height"] = json!(360);
        low["size"] = json!(999999);
        low["m3u8_url"] = json!("https://media.invalid/low.m3u8");
        let mut second = stream.clone();
        second["size"] = json!(2000);
        second["m3u8_url"] = json!("https://media.invalid/second.m3u8");
        let mut tied = second.clone();
        tied["m3u8_url"] = json!("https://media.invalid/tied.m3u8");
        payload["data"]["stream"] = json!([low, stream, second, tied]);
        assert_eq!(
            media(&payload).unwrap(),
            "https://media.invalid/second.m3u8"
        );
    }

    #[test]
    fn media_supports_finite_nonnegative_decimal_metadata_strings_and_duration_fallback() {
        let mut payload = full();
        payload["data"]["video"]["seconds"] = json!(" 6e1 ");
        let stream = &mut payload["data"]["stream"][0];
        stream["width"] = json!("1920");
        stream["height"] = json!("1080.0");
        stream["size"] = json!("1e3");
        stream["milliseconds_video"] = json!(0);
        stream["duration"] = json!("60000");
        assert_eq!(media(&payload).unwrap(), MEDIA);
        payload["data"]["stream"][0]["milliseconds_video"] = json!("0");
        assert!(
            media(&payload).is_err(),
            "a truthy string zero must not select duration"
        );
    }

    #[test]
    fn media_refuses_both_error_layers_trials_missing_duration_and_truncation() {
        for path in ["top", "data", "envelope"] {
            let mut payload = full();
            match path {
                "top" => payload["error"] = json!({"note":"private-upstream-text"}),
                "data" => {
                    payload["data"]["error"] = json!({"code":-6004,"note":"private-upstream-text"})
                }
                _ => payload["e"]["code"] = json!(1),
            }
            private_absent(&media(&payload).unwrap_err());
        }
        for code in [Value::Null, json!(false), json!("0"), json!({})] {
            let mut payload = full();
            payload["e"]["code"] = code;
            private_absent(&media(&payload).unwrap_err());
        }
        for trial in [
            Value::Null,
            json!(false),
            json!(0),
            json!(""),
            json!([]),
            json!({}),
        ] {
            let mut payload = full();
            payload["data"]["trial"] = trial;
            assert_eq!(media(&payload).unwrap(), MEDIA);
        }
        for trial in [
            json!(true),
            json!(1),
            json!("private-upstream-text"),
            json!([1]),
            json!({"time":1}),
        ] {
            let mut payload = full();
            payload["data"]["trial"] = trial;
            assert!(media(&payload).is_err());
        }
        for duration in [
            Value::Null,
            json!(0),
            json!(-1),
            json!(true),
            json!("NaN"),
            json!("Infinity"),
            json!("0x10"),
            json!("1e999"),
            json!(56999),
        ] {
            let mut payload = full();
            payload["data"]["stream"][0]["milliseconds_video"] = duration;
            assert!(media(&payload).is_err());
        }
        let mut payload = full();
        payload["data"]["stream"][0]["milliseconds_video"] = json!(57000);
        assert_eq!(media(&payload).unwrap(), MEDIA);
        payload["data"]["video"]["seconds"] = Value::Null;
        assert!(media(&payload).is_err());
    }

    #[test]
    fn media_refuses_unsafe_addresses_and_invalid_quality_without_a_second_candidate() {
        for address in [
            "javascript:private-upstream-text",
            "https://user:private-upstream-text@media.invalid/x.m3u8",
            "https://media.invalid/x.m3u8#private-upstream-text",
            "/relative.m3u8",
            "",
            "https://media.invalid/x.m3u8\n",
        ] {
            let mut payload = full();
            payload["data"]["stream"][0]["m3u8_url"] = json!(address);
            private_absent(&media(&payload).unwrap_err());
        }
        for value in [
            json!(-1),
            json!(true),
            json!("NaN"),
            json!("Infinity"),
            json!("1e999"),
            json!("0x100"),
        ] {
            let mut payload = full();
            payload["data"]["stream"][0]["width"] = value;
            assert!(media(&payload).is_err());
        }
    }
}
