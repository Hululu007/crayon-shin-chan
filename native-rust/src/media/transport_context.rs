use super::*;
use anyhow::{Context as _, ensure};

const HOST: &str = "crayon-inline.invalid";
const PREFIX: &str = "/transport/";
const LIMIT: usize = 16;
const TTL: Duration = Duration::from_secs(30 * 60);

pub(super) fn destination(raw: &str) -> Result<()> {
    let scheme = raw.split_once(':').map_or("", |(scheme, _)| scheme);
    if scheme.eq_ignore_ascii_case("rtmp") {
        super::rtmp::validate(raw)
    } else if scheme.eq_ignore_ascii_case("rtsp") {
        super::rtsp::validate(raw)
    } else if scheme.eq_ignore_ascii_case("udp") || scheme.eq_ignore_ascii_case("rtp") {
        super::udp_ts::validate(raw)
    } else {
        bail!("直播传输协议尚无 Rust 实现")
    }
}

pub(super) fn token(raw: &str) -> Result<Option<(String, &'static str)>> {
    let Ok(url) = url::Url::parse(raw) else {
        return Ok(None);
    };
    if url.host_str() != Some(HOST) || !url.path().starts_with(PREFIX) {
        return Ok(None);
    }
    let (id, extension) = url.path()[PREFIX.len()..]
        .rsplit_once('.')
        .context("直播传输本地会话路径无效")?;
    let kind = match extension {
        "flv" => "flv",
        "ts" => "ts",
        _ => bail!("直播传输本地会话类型无效"),
    };
    ensure!(
        url.scheme() == "https"
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && raw == format!("https://{HOST}{PREFIX}{id}.{kind}")
            && uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id),
        "直播传输本地会话地址无效"
    );
    Ok(Some((id.to_owned(), kind)))
}

struct Context {
    address: String,
    kind: &'static str,
    session: String,
    created: Instant,
    stopped: CancellationToken,
    proxy: CancellationToken,
    owner: CancellationToken,
    cancel_task: tokio::task::JoinHandle<()>,
}

impl Drop for Context {
    fn drop(&mut self) {
        self.stopped.cancel();
        self.cancel_task.abort();
    }
}

#[derive(Default)]
pub(super) struct TransportContexts(Mutex<HashMap<String, Arc<Context>>>);

impl TransportContexts {
    fn prune(entries: &mut HashMap<String, Arc<Context>>) {
        entries.retain(|_, context| {
            let keep = context.created.elapsed() < TTL
                && !context.stopped.is_cancelled()
                && !context.owner.is_cancelled()
                && !context.proxy.is_cancelled();
            if !keep {
                context.stopped.cancel();
            }
            keep
        });
    }

    fn get(&self, id: &str) -> Result<Option<Arc<Context>>> {
        let mut entries = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("直播传输会话锁异常"))?;
        Self::prune(&mut entries);
        Ok(entries.get(id).cloned())
    }
}

impl Media {
    pub fn transport_source(
        &self,
        address: &str,
        proxy: &MediaProxy,
        session: &str,
        owner: &CancellationToken,
    ) -> Result<String> {
        destination(address)?;
        let kind = live_transport_kind(address).context("直播传输类型无效")?;
        ensure!(
            !session.is_empty()
                && session.len() <= 64
                && session.bytes().all(|value| value.is_ascii_graphic()),
            "直播传输播放器会话无效"
        );
        ensure!(
            !owner.is_cancelled() && !proxy.cancel.is_cancelled(),
            "直播传输播放器已关闭"
        );
        let mut entries = self
            .transport_contexts
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("直播传输会话锁异常"))?;
        TransportContexts::prune(&mut entries);
        for context in entries.values().filter(|entry| entry.session == session) {
            context.stopped.cancel();
        }
        TransportContexts::prune(&mut entries);
        while entries.len() >= LIMIT {
            let oldest = entries
                .iter()
                .min_by_key(|(_, context)| context.created)
                .map(|(id, _)| id.clone())
                .context("直播传输会话为空")?;
            if let Some(context) = entries.remove(&oldest) {
                context.stopped.cancel();
            }
        }
        let id = uuid::Uuid::new_v4().to_string();
        let stopped = proxy.cancel.child_token();
        let stop = stopped.clone();
        let owner_cancel = owner.clone();
        let cancel_task = tokio::spawn(async move {
            tokio::select! { biased;
                _ = owner_cancel.cancelled() => stop.cancel(),
                _ = stop.cancelled() => {}
            }
        });
        entries.insert(
            id.clone(),
            Arc::new(Context {
                address: address.to_owned(),
                kind,
                session: session.to_owned(),
                created: Instant::now(),
                stopped,
                proxy: proxy.cancel.clone(),
                owner: owner.clone(),
                cancel_task,
            }),
        );
        Ok(proxy.url(&format!("https://{HOST}{PREFIX}{id}.{kind}")))
    }

    pub fn release_transport_session(&self, session: &str) -> Result<()> {
        let mut entries = self
            .transport_contexts
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("直播传输会话锁异常"))?;
        for context in entries.values().filter(|entry| entry.session == session) {
            context.stopped.cancel();
        }
        TransportContexts::prune(&mut entries);
        Ok(())
    }
}

pub(super) async fn proxy(
    state: &ProxyState,
    raw: &str,
    method: &axum::http::Method,
    headers: &HeaderMap,
) -> Result<Option<Response>> {
    let Some((id, kind)) = token(raw)? else {
        return Ok(None);
    };
    let mut response = Response::builder()
        .header(
            header::CONTENT_TYPE,
            if kind == "ts" {
                "video/mp2t"
            } else {
                "video/x-flv"
            },
        )
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::ACCEPT_RANGES, "none")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
    let Some(context) = state.media.transport_contexts.get(&id)? else {
        return Ok(Some(
            response.status(StatusCode::NOT_FOUND).body(Body::empty())?,
        ));
    };
    if context.kind != kind {
        return Ok(Some(
            response.status(StatusCode::NOT_FOUND).body(Body::empty())?,
        ));
    }
    if headers
        .get(header::RANGE)
        .is_some_and(|range| range != "bytes=0-")
    {
        response = response.status(StatusCode::RANGE_NOT_SATISFIABLE);
        return Ok(Some(response.body(Body::empty())?));
    }
    if *method == axum::http::Method::HEAD {
        return Ok(Some(response.body(Body::empty())?));
    }
    ensure!(
        *method == axum::http::Method::GET,
        "直播传输本地代理方法无效"
    );
    let body = tokio::select! { biased;
        _ = context.stopped.cancelled() => bail!("直播传输播放会话已关闭"),
        _ = context.proxy.cancelled() => bail!("直播传输本地代理已关闭"),
        result = open(&context.address, context.stopped.clone()) => result?,
    };
    Ok(Some(response.body(body)?))
}

async fn open(address: &str, cancel: CancellationToken) -> Result<Body> {
    let scheme = address.split_once(':').map_or("", |(scheme, _)| scheme);
    if scheme.eq_ignore_ascii_case("rtmp") {
        super::rtmp::open(address, cancel).await
    } else if scheme.eq_ignore_ascii_case("rtsp") {
        super::rtsp::open(address, cancel).await
    } else {
        super::udp_ts::open(address, cancel).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn media(folder: &std::path::Path) -> Arc<Media> {
        let store = Arc::new(crate::storage::Store::open(folder).unwrap());
        let sources = Arc::new(crate::sources::Sources::new(store).unwrap());
        Arc::new(Media::new(Arc::new(Catalogue::new(sources))).unwrap())
    }

    fn opaque(address: &str) -> String {
        url::Url::parse(address)
            .unwrap()
            .query_pairs()
            .find(|(name, _)| name == "url")
            .unwrap()
            .1
            .into_owned()
    }

    #[test]
    fn rtmp_destination_and_opaque_token_reject_credentials_and_ambiguous_paths() {
        destination("rtmp://localhost:1935/live/key?token=private").unwrap();
        for invalid in [
            "https://example.com/live/key",
            "rtmp://user:secret@example.com/live/key",
            "rtmp://example.com/live",
            "rtmp://example.com/live/key#secret",
            "rtmp://example.com/live/ key",
            "rtmp://example.com/live\\key",
        ] {
            assert!(destination(invalid).is_err(), "{invalid}");
        }
        let id = uuid::Uuid::new_v4().to_string();
        let address = format!("https://{HOST}{PREFIX}{id}.flv");
        assert_eq!(token(&address).unwrap(), Some((id, "flv")));
        for suffix in ["?token=private", "#fragment", "/extra"] {
            assert!(token(&format!("{address}{suffix}")).is_err());
        }
        assert!(token("https://example.com/media.flv").unwrap().is_none());
    }

    #[tokio::test]
    async fn rtmp_proxy_hides_stream_keys_and_heads_ranges_and_expired_sessions_never_connect() {
        let folder = tempfile::tempdir().unwrap();
        let media = media(folder.path());
        let proxy = media.start_proxy().await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = format!(
            "rtmp://{}/live/private-stream?token=private-token",
            listener.local_addr().unwrap()
        );
        let owner = CancellationToken::new();
        let source = media
            .transport_source(&target, &proxy, "first", &owner)
            .unwrap();
        assert!(!source.contains("private") && !source.contains("rtmp%3A"));
        let (first_id, _) = token(&opaque(&source)).unwrap().unwrap();
        let first = media.transport_contexts.get(&first_id).unwrap().unwrap();
        let client = reqwest::Client::new();
        let head = client.head(&source).send().await.unwrap();
        assert_eq!(head.status(), StatusCode::OK);
        assert_eq!(head.headers()[header::CONTENT_TYPE], "video/x-flv");
        assert_eq!(head.headers()[header::CACHE_CONTROL], "no-store");
        assert!(head.bytes().await.unwrap().is_empty());
        assert_eq!(
            client
                .get(&source)
                .header(header::RANGE, "bytes=10-")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::RANGE_NOT_SATISFIABLE
        );
        for suffix in ["&native=extra", "&hls=extra"] {
            assert!(
                !client
                    .get(format!("{source}{suffix}"))
                    .send()
                    .await
                    .unwrap()
                    .status()
                    .is_success()
            );
        }
        let replacement = media
            .transport_source(&target, &proxy, "first", &owner)
            .unwrap();
        assert_ne!(replacement, source);
        assert!(first.stopped.is_cancelled());
        assert_eq!(
            client.get(&source).send().await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        owner.cancel();
        assert_eq!(
            client.get(&replacement).send().await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        assert!(
            media
                .transport_source(&target, &proxy, "first", &owner)
                .is_err()
        );
        let owner = CancellationToken::new();
        let source = media
            .transport_source(&target, &proxy, "next", &owner)
            .unwrap();
        media.release_transport_session("next").unwrap();
        assert_eq!(
            client.head(&source).send().await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn ts_proxy_preserves_container_type_and_releases_udp_or_rtp_after_owner_cancellation() {
        for scheme in ["udp", "rtp"] {
            let folder = tempfile::tempdir().unwrap();
            let media = media(folder.path());
            let proxy = media.start_proxy().await.unwrap();
            let reservation = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let endpoint = reservation.local_addr().unwrap();
            let address = format!("{scheme}://@{endpoint}");
            let owner = CancellationToken::new();
            let source = media
                .transport_source(&address, &proxy, scheme, &owner)
                .unwrap();
            let client = reqwest::Client::new();
            let head = client.head(&source).send().await.unwrap();
            assert_eq!(
                head.status(),
                StatusCode::OK,
                "HEAD must not bind the occupied UDP port"
            );
            assert_eq!(head.headers()[header::CONTENT_TYPE], "video/mp2t");
            assert_eq!(
                client
                    .head(source.replace(".ts", ".flv"))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::NOT_FOUND,
                "an opaque token cannot change its registered container"
            );
            drop(reservation);
            let sender = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let stopped = owner.clone();
            let sending = tokio::spawn(async move {
                for sequence in 0_u16..128 {
                    let mut packet = vec![0xff; 188];
                    packet[..4].copy_from_slice(&[0x47, 0, 0x20, 0x10 | (sequence as u8 & 15)]);
                    if scheme == "rtp" {
                        let [high, low] = sequence.to_be_bytes();
                        let mut rtp = vec![0x80, 33, high, low, 0, 0, 0, 0, 0, 0, 0, 1];
                        rtp.extend(packet);
                        packet = rtp;
                    }
                    tokio::select! { biased;
                        _ = stopped.cancelled() => return,
                        result = sender.send_to(&packet, endpoint) => { assert_eq!(result.unwrap(), packet.len()); }
                    }
                    tokio::select! { biased;
                        _ = stopped.cancelled() => return,
                        _ = tokio::time::sleep(Duration::from_millis(10)) => {}
                    }
                }
            });
            let mut response =
                tokio::time::timeout(Duration::from_secs(3), client.get(&source).send())
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_TYPE], "video/mp2t");
            let first = tokio::time::timeout(Duration::from_secs(2), response.chunk())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(!first.is_empty() && first.len().is_multiple_of(188));
            assert_eq!(&first[..3], &[0x47, 0, 0x20]);
            owner.cancel();
            sending.await.unwrap();
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let Ok(socket) = std::net::UdpSocket::bind(endpoint) {
                        drop(socket);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("owner cancellation must release the passive receiver");
            drop(response);
            assert_eq!(
                client.head(&source).send().await.unwrap().status(),
                StatusCode::NOT_FOUND
            );
        }
    }

    #[tokio::test]
    async fn cancelling_rtmp_surface_interrupts_a_pending_handshake_and_closes_its_socket() {
        let folder = tempfile::tempdir().unwrap();
        let media = media(folder.path());
        let proxy = media.start_proxy().await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = format!(
            "rtmp://{}/live/private-stream",
            listener.local_addr().unwrap()
        );
        let owner = CancellationToken::new();
        let source = media
            .transport_source(&target, &proxy, "pending", &owner)
            .unwrap();
        let request = tokio::spawn(async move { reqwest::get(source).await });
        let (mut upstream, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut c0c1 = vec![0; 1537];
        tokio::time::timeout(Duration::from_secs(2), upstream.read_exact(&mut c0c1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(c0c1[0], 3);
        assert!(
            !request.is_finished(),
            "handshake alone cannot become a playable FLV response"
        );
        owner.cancel();
        let result = tokio::time::timeout(Duration::from_secs(2), request)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(!result.status().is_success());
        let closed = tokio::time::timeout(Duration::from_secs(2), upstream.read(&mut [0]))
            .await
            .unwrap();
        assert!(matches!(closed, Ok(0) | Err(_)), "{closed:?}");
        let _ = upstream.shutdown().await;
    }
}
