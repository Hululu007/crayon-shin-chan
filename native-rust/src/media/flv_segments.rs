use super::*;
use anyhow::{Context as _, ensure};
use serde::{Deserialize, Serialize};
use url::Url;

const HOST: &str = "crayon-inline.invalid";
const PREFIX: &str = "/flv/";
const MAX_SEGMENTS: usize = 256;
const MAX_DURATION: u64 = 7 * 24 * 60 * 60 * 1000;
const MAX_FILESIZE: u64 = 2 * 1024 * 1024 * 1024 * 1024;
const MAX_BYTES: usize = 1024 * 1024;
const MAX_SESSIONS: usize = 16;
const TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Playlist {
    duration: u64,
    segments: Vec<Segment>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Segment {
    order: usize,
    duration: u64,
    filesize: u64,
    url: String,
}

impl Playlist {
    pub(crate) fn from_bili(
        data: &Value,
        validate_url: impl Fn(&str) -> Result<String>,
    ) -> Result<Self> {
        let rows = data["durl"].as_array().context("Bili 缺少多段 durl")?;
        ensure!(
            (2..=MAX_SEGMENTS).contains(&rows.len()),
            "Bili 多段 durl 数量超限"
        );
        let format = s(data, "format");
        ensure!(
            matches!(
                format.as_str(),
                "flv" | "flv360" | "flv480" | "flv720" | "flv_p60" | "flv720_p60" | "hdflv2"
            ),
            "Bili 多段 durl 仅支持已声明的 FLV 格式"
        );
        let mut segments = Vec::with_capacity(rows.len());
        for row in rows {
            segments.push(Segment {
                order: row["order"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .context("Bili 分段缺少合法 order")?,
                duration: row["length"].as_u64().context("Bili 分段缺少毫秒 length")?,
                filesize: row["size"].as_u64().context("Bili 分段缺少字节 size")?,
                url: validate_url(row["url"].as_str().context("Bili 分段缺少 url")?)?,
            });
        }
        segments.sort_by_key(|segment| segment.order);
        let mut playlist = Self {
            duration: 0,
            segments,
        };
        playlist.duration = playlist.validate_segments()?;
        let declared = data["timelength"]
            .as_f64()
            .context("Bili 多段缺少总毫秒 timelength")?;
        // durl.length and timelength are millisecond fields. Permit only per-part
        // millisecond rounding; a missing part must never look like a complete video.
        ensure!(
            declared.is_finite()
                && declared > 0.0
                && declared <= MAX_DURATION as f64
                && (declared - playlist.duration as f64).abs() <= playlist.segments.len() as f64,
            "Bili 分段总时长与 timelength 不一致"
        );
        Ok(playlist)
    }
    fn validate_segments(&self) -> Result<u64> {
        ensure!(
            (2..=MAX_SEGMENTS).contains(&self.segments.len()),
            "FLV 分段数量超限"
        );
        let mut duration = 0_u64;
        let mut bytes = 0_u64;
        let mut urls = HashSet::new();
        for (index, segment) in self.segments.iter().enumerate() {
            ensure!(
                segment.order == index + 1,
                "FLV 分段 order 必须连续且无重复、遗漏"
            );
            ensure!(
                segment.duration > 0 && segment.duration <= MAX_DURATION,
                "FLV 分段时长无效"
            );
            ensure!(
                segment.filesize > 0 && segment.filesize <= MAX_FILESIZE,
                "FLV 分段大小无效"
            );
            let address = hls_context::destination(&segment.url)?;
            ensure!(
                !matches!(
                    crate::media_probe::kind_from_url(address.as_str()),
                    "mp4" | "hls" | "dash"
                ),
                "FLV 分段地址与格式不匹配"
            );
            ensure!(urls.insert(segment.url.as_str()), "FLV 分段地址重复");
            duration = duration
                .checked_add(segment.duration)
                .context("FLV 总时长溢出")?;
            bytes = bytes
                .checked_add(segment.filesize)
                .context("FLV 总大小溢出")?;
            ensure!(
                duration <= MAX_DURATION && bytes <= MAX_FILESIZE,
                "FLV 总时长或总大小超过预算"
            );
        }
        Ok(duration)
    }
    fn parse(value: &Value) -> Result<Self> {
        ensure!(
            serde_json::to_vec(value)?.len() <= MAX_BYTES,
            "FLV 分段计划超过预算"
        );
        let playlist: Self =
            serde_json::from_value(value.clone()).context("FLV 分段计划结构无效")?;
        ensure!(
            playlist.duration == playlist.validate_segments()?,
            "FLV 计划总时长无效"
        );
        Ok(playlist)
    }
}

struct Context {
    playlist: Playlist,
    headers: Value,
    stopped: CancellationToken,
}
struct Entry {
    context: Arc<Context>,
    last_used: Instant,
    player: Option<String>,
    proxy: Option<CancellationToken>,
}
impl Drop for Entry {
    fn drop(&mut self) {
        self.context.stopped.cancel();
    }
}
#[derive(Default)]
pub(super) struct FlvContexts(Mutex<HashMap<String, Entry>>);

fn address(id: &str, index: Option<usize>) -> String {
    match index {
        Some(index) => format!("https://{HOST}{PREFIX}{id}/{index}.flv"),
        None => format!("https://{HOST}{PREFIX}{id}.flv"),
    }
}
pub(super) fn parse_address(raw: &str) -> Result<Option<(String, Option<usize>)>> {
    let url = Url::parse(raw).context("FLV 上下文地址无效")?;
    if url.host_str() != Some(HOST) || !url.path().starts_with(PREFIX) {
        return Ok(None);
    }
    ensure!(
        url.scheme() == "https"
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "FLV 上下文地址无效"
    );
    let path = url
        .path()
        .strip_prefix(PREFIX)
        .and_then(|path| path.strip_suffix(".flv"))
        .context("FLV 上下文路径无效")?;
    let (id, index) = if let Some((id, raw)) = path.split_once('/') {
        let index = raw.parse::<usize>().context("FLV 分段索引无效")?;
        ensure!(
            index < MAX_SEGMENTS && index.to_string() == raw,
            "FLV 分段索引无效"
        );
        (id, Some(index))
    } else {
        (path, None)
    };
    ensure!(
        uuid::Uuid::parse_str(id).is_ok_and(|value| value.to_string() == id),
        "FLV 会话标识无效"
    );
    Ok(Some((id.to_owned(), index)))
}
fn trusted_cdn(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        [
            "bilivideo.com",
            "bilivideo.cn",
            "bilivideo.net",
            "akamaized.net",
        ]
        .iter()
        .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
    })
}
impl FlvContexts {
    fn insert(
        &self,
        playlist: Playlist,
        headers: Value,
        stopped: CancellationToken,
    ) -> Result<String> {
        ensure!(!stopped.is_cancelled(), "FLV 原生实例已销毁");
        let id = uuid::Uuid::new_v4().to_string();
        let mut entries = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("FLV 会话锁异常"))?;
        entries.retain(|_, entry| {
            entry.last_used.elapsed() < TTL
                && !entry.context.stopped.is_cancelled()
                && entry
                    .proxy
                    .as_ref()
                    .is_none_or(|proxy| !proxy.is_cancelled())
        });
        entries.insert(
            id.clone(),
            Entry {
                context: Arc::new(Context {
                    playlist,
                    headers,
                    stopped,
                }),
                last_used: Instant::now(),
                player: None,
                proxy: None,
            },
        );
        while entries.len() > MAX_SESSIONS {
            let oldest = entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(id, _)| id.clone())
                .context("FLV 会话为空")?;
            entries.remove(&oldest);
        }
        Ok(address(&id, None))
    }
    fn get(&self, id: &str) -> Result<Option<Arc<Context>>> {
        let mut entries = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("FLV 会话锁异常"))?;
        entries.retain(|_, entry| {
            entry.last_used.elapsed() < TTL
                && !entry.context.stopped.is_cancelled()
                && entry
                    .proxy
                    .as_ref()
                    .is_none_or(|proxy| !proxy.is_cancelled())
        });
        Ok(entries.get_mut(id).map(|entry| {
            entry.last_used = Instant::now();
            entry.context.clone()
        }))
    }
}

impl Media {
    pub(super) async fn flv_playback_result(
        &self,
        site: &Value,
        payload: &Value,
        elapsed_ms: u64,
    ) -> Result<Value> {
        ensure!(
            site["spiderClass"] == "com.github.catvod.spider.Bili"
                && payload["type"] == "flv"
                && payload["parse"] == 0
                && payload["url"] == ""
                && [
                    "urls",
                    "dashManifest",
                    "hlsManifest",
                    "hlsTransform",
                    "aliMedia",
                    "nativeMedia",
                    "pushMedia",
                    "jianpianMedia"
                ]
                .iter()
                .all(|field| payload[*field].is_null()),
            "FLV 分段协议与原生 Bili 源不匹配"
        );
        let playlist = Playlist::parse(&payload["flvSegments"])?;
        let headers = dash_manifest::public_headers(&payload["header"])?;
        let base = Url::parse(
            site["native"]["baseUrl"]
                .as_str()
                .unwrap_or("https://api.bilibili.com/"),
        )?;
        ensure!(
            playlist.segments.iter().all(|part| Url::parse(&part.url)
                .is_ok_and(|url| trusted_cdn(&url) || url.origin() == base.origin())),
            "FLV 分段越过 Bili CDN 授权"
        );
        let generation = payload["_nativeSession"]
            .as_str()
            .context("FLV 缺少原生实例标识")?;
        let stopped = self
            .catalogue
            .spider
            .playback_lifetime(site, generation)
            .await?;
        let opaque = self.flv_contexts.insert(playlist, headers, stopped)?;
        let mut result = spider_playback_result(&opaque, payload, elapsed_ms);
        result["header"] = json!({});
        result["kind"] = json!("flv");
        Ok(result)
    }
    pub fn flv_source(
        &self,
        raw: &str,
        proxy: &MediaProxy,
        session: &str,
    ) -> Result<Option<Value>> {
        let Some((id, index)) = parse_address(raw)? else {
            return Ok(None);
        };
        ensure!(index.is_none(), "播放器必须使用完整 FLV 会话");
        ensure!(
            !session.is_empty() && session.len() <= 64,
            "FLV 播放器会话无效"
        );
        let context = self
            .flv_contexts
            .get(&id)?
            .context("FLV 会话已失效，请重新解析播放")?;
        {
            let mut entries = self
                .flv_contexts
                .0
                .lock()
                .map_err(|_| anyhow::anyhow!("FLV 会话锁异常"))?;
            let entry = entries.get_mut(&id).context("FLV 会话已失效")?;
            ensure!(
                entry.player.as_deref().is_none_or(|owner| owner == session),
                "FLV 会话已绑定另一播放器"
            );
            entry.player = Some(session.to_owned());
            entry.proxy = Some(proxy.cancel.clone());
        }
        // mpegts.js v1.8.2 docs/multipart.md: durations are milliseconds;
        // the library owns timestampBase, sequential loading and cross-part seeks.
        let segments = context.playlist.segments.iter().enumerate().map(|(index, part)| json!({"duration":part.duration,"filesize":part.filesize,"url":proxy.url(&address(&id,Some(index)))})).collect::<Vec<_>>();
        Ok(Some(
            json!({"type":"flv","isLive":false,"cors":true,"withCredentials":false,"duration":context.playlist.duration,"segments":segments}),
        ))
    }
    pub fn release_flv(&self, raw: &str) -> Result<()> {
        if let Some((id, _)) = parse_address(raw)? {
            self.flv_contexts
                .0
                .lock()
                .map_err(|_| anyhow::anyhow!("FLV 会话锁异常"))?
                .remove(&id);
        }
        Ok(())
    }
    pub fn release_flv_session(&self, session: &str) -> Result<()> {
        self.flv_contexts
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("FLV 会话锁异常"))?
            .retain(|_, entry| entry.player.as_deref() != Some(session));
        Ok(())
    }
}

fn range(raw: Option<&str>, size: u64) -> Result<Option<String>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    ensure!(raw.len() <= 64, "FLV Range 超长");
    let (start, end) = raw
        .strip_prefix("bytes=")
        .and_then(|v| v.split_once('-'))
        .context("FLV 仅支持单个字节 Range")?;
    ensure!(!start.is_empty() || !end.is_empty(), "FLV Range 为空");
    let parse = |value: &str| -> Result<u64> {
        ensure!(value.bytes().all(|v| v.is_ascii_digit()), "FLV Range 非法");
        value.parse().context("FLV Range 超限")
    };
    if start.is_empty() {
        ensure!(parse(end)? > 0, "FLV 尾部 Range 无效");
    } else {
        let start = parse(start)?;
        ensure!(
            start < size && (end.is_empty() || parse(end)? >= start),
            "FLV Range 越界"
        );
    }
    Ok(Some(raw.to_owned()))
}

pub(super) async fn proxy(
    state: &ProxyState,
    raw: &str,
    method: &axum::http::Method,
    headers: &HeaderMap,
) -> Result<Option<Response>> {
    let Some((id, index)) = parse_address(raw)? else {
        return Ok(None);
    };
    let context = state.media.flv_contexts.get(&id)?;
    let Some((context, index)) = context.zip(index) else {
        return Ok(Some(
            Response::builder()
                .status(StatusCode::NOT_FOUND)
                .header(header::CACHE_CONTROL, "no-store")
                .body(Body::empty())?,
        ));
    };
    let Some(part) = context.playlist.segments.get(index) else {
        return Ok(Some(
            Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Body::empty())?,
        ));
    };
    let range = range(
        headers.get(header::RANGE).map(|v| v.to_str()).transpose()?,
        part.filesize,
    )?;
    let first = hls_context::destination(&part.url)?;
    let request = async {
        let mut url = first.clone();
        for _ in 0..10 {
            hls_context::destination(url.as_str())?;
            ensure!(
                (url.origin() == first.origin() || trusted_cdn(&url))
                    && (first.scheme() != "https" || url.scheme() == "https"),
                "FLV 跳转越过授权 CDN"
            );
            let mut upstream_headers = header_map(&context.headers)?;
            if let Some(range) = &range {
                upstream_headers.insert(header::RANGE, range.parse()?);
            }
            let response = state
                .media
                .client
                .get(url.clone())
                .headers(upstream_headers)
                .timeout(Duration::from_secs(120))
                .send()
                .await
                .map_err(reqwest::Error::without_url)?;
            if response.status().is_redirection() {
                let location = response
                    .headers()
                    .get(header::LOCATION)
                    .context("FLV 跳转缺少目标")?
                    .to_str()?;
                url = url.join(location)?;
            } else {
                return Ok::<_, anyhow::Error>(response);
            }
        }
        bail!("FLV 重定向次数过多")
    };
    let response = tokio::select! { biased;
        _ = context.stopped.cancelled() => bail!("FLV 会话已销毁"),
        _ = state.cancel.cancelled() => bail!("FLV 代理已停止"),
        result = request => result?,
    };
    let mut out = Response::builder()
        .status(response.status())
        .header(header::CONTENT_TYPE, "video/x-flv")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            "Content-Length,Content-Range,Accept-Ranges",
        );
    for key in [
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
    ] {
        if let Some(value) = response.headers().get(&key) {
            out = out.header(key, value);
        }
    }
    if *method == axum::http::Method::HEAD {
        return Ok(Some(out.body(Body::empty())?));
    }
    let cancel = state.cancel.clone();
    let stopped = context.stopped.clone();
    let mut chunks = response
        .bytes_stream()
        .map(|chunk| chunk.map_err(reqwest::Error::without_url));
    let (send, receive) = tokio::sync::mpsc::channel(2);
    // Cancellation must release the upstream even while the WebView stops polling
    // a full response body; receiver drop also terminates this bounded pump.
    tokio::spawn(async move {
        loop {
            let chunk = tokio::select! { biased;
                _ = stopped.cancelled() => break,
                _ = cancel.cancelled() => break,
                _ = send.closed() => break,
                chunk = chunks.next() => match chunk { Some(chunk) => chunk, None => break },
            };
            let failed = chunk.is_err();
            tokio::select! { biased;
                _ = stopped.cancelled() => break,
                _ = cancel.cancelled() => break,
                result = send.send(chunk) => if result.is_err() { break; },
            }
            if failed {
                break;
            }
        }
    });
    let body = stream::unfold(receive, |mut receive| async move {
        receive.recv().await.map(|chunk| (chunk, receive))
    });
    Ok(Some(out.body(Body::from_stream(body))?))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn data() -> Value {
        json!({"format":"flv","timelength":30000,"durl":[
            {"order":1,"length":10000,"size":4096,"url":"https://upos.bilivideo.com/1.flv"},
            {"order":2,"length":20000,"size":4096,"url":"https://upos.bilivideo.com/2.flv"}
        ]})
    }
    fn parse(value: &Value) -> Result<Playlist> {
        Playlist::from_bili(value, |raw| Ok(raw.to_owned()))
    }
    #[test]
    fn flv_playlist_validates_all_orders_durations_sizes_urls_and_complete_total() {
        let valid = data();
        assert_eq!(parse(&valid).unwrap().duration, 30000);
        let mut reversed = valid.clone();
        reversed["durl"].as_array_mut().unwrap().reverse();
        assert_eq!(parse(&reversed).unwrap().segments[0].order, 1);
        for (field, value) in [
            ("order", json!(0)),
            ("order", json!(3)),
            ("order", json!(1)),
            ("order", Value::Null),
            ("length", json!(0)),
            ("length", json!(-1)),
            ("length", json!(1.5)),
            ("length", json!(u64::MAX)),
            ("size", json!(0)),
            ("size", json!(u64::MAX)),
            ("url", json!("https://upos.bilivideo.com/1.flv")),
            ("url", json!("https://user:secret@upos.bilivideo.com/2.flv")),
            (
                "url",
                json!("https://crayon-inline.invalid/flv/private.flv"),
            ),
            ("url", json!("file:///private.flv")),
            ("url", json!("https://upos.bilivideo.com/2.mp4")),
        ] {
            let mut invalid = valid.clone();
            invalid["durl"][1][field] = value;
            assert!(parse(&invalid).is_err(), "{field}: {invalid}");
        }
        for total in [
            json!(0),
            json!(30003),
            json!(30000 + MAX_DURATION),
            Value::Null,
        ] {
            let mut invalid = valid.clone();
            invalid["timelength"] = total;
            assert!(parse(&invalid).is_err());
        }
        let mut rounded = valid.clone();
        rounded["timelength"] = json!(30000.5);
        assert_eq!(parse(&rounded).unwrap().duration, 30000);
        let mut missing = valid.clone();
        missing["durl"].as_array_mut().unwrap().pop();
        assert!(parse(&missing).is_err());
        let mut too_many = valid.clone();
        too_many["durl"] = json!(vec![valid["durl"][0].clone(); MAX_SEGMENTS + 1]);
        assert!(parse(&too_many).is_err());
        let mut over_bytes = valid.clone();
        for part in over_bytes["durl"].as_array_mut().unwrap() {
            part["size"] = json!(MAX_FILESIZE);
        }
        assert!(parse(&over_bytes).is_err());
        let mut over_duration = valid.clone();
        for part in over_duration["durl"].as_array_mut().unwrap() {
            part["length"] = json!(MAX_DURATION);
        }
        assert!(parse(&over_duration).is_err());
        let mut mp4 = valid;
        mp4["format"] = json!("mp4");
        assert!(parse(&mp4).is_err());
    }
    #[test]
    fn flv_context_expiry_eviction_release_and_native_destroy_cancel_live_handles() {
        let cache = FlvContexts::default();
        let native = CancellationToken::new();
        let root = cache
            .insert(parse(&data()).unwrap(), json!({}), native.child_token())
            .unwrap();
        let (id, _) = parse_address(&root).unwrap().unwrap();
        let handle = cache.get(&id).unwrap().unwrap();
        native.cancel();
        assert!(cache.get(&id).unwrap().is_none());
        assert!(handle.stopped.is_cancelled());
        let root = cache
            .insert(parse(&data()).unwrap(), json!({}), CancellationToken::new())
            .unwrap();
        let (id, _) = parse_address(&root).unwrap().unwrap();
        let handle = cache.get(&id).unwrap().unwrap();
        cache.0.lock().unwrap().get_mut(&id).unwrap().last_used = Instant::now() - TTL;
        assert!(cache.get(&id).unwrap().is_none());
        assert!(handle.stopped.is_cancelled());
        let root = cache
            .insert(parse(&data()).unwrap(), json!({}), CancellationToken::new())
            .unwrap();
        let (id, _) = parse_address(&root).unwrap().unwrap();
        let handle = cache.get(&id).unwrap().unwrap();
        cache.0.lock().unwrap().get_mut(&id).unwrap().last_used =
            Instant::now() - Duration::from_secs(1);
        for _ in 0..MAX_SESSIONS {
            cache
                .insert(parse(&data()).unwrap(), json!({}), CancellationToken::new())
                .unwrap();
        }
        assert!(cache.get(&id).unwrap().is_none());
        assert!(handle.stopped.is_cancelled());
        for bad in [
            format!("{root}?url=private"),
            root.replace("https://", "http://"),
            root.replace(".flv", "/01.flv"),
            root.replace(".flv", "/256.flv"),
        ] {
            assert!(parse_address(&bad).is_err());
        }
    }
}
