use axum::{
    Router,
    body::Body,
    extract::Path,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use crayon_core::{
    catalogue::Catalogue,
    dedupe,
    media::{Media, extract_url, is_direct, parse_address, rewrite_playlist},
    model::{array, s},
    sources::Sources,
    storage::Store,
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn jianpian_invalid_or_unsupported_handoffs_are_not_reported_as_playable_media() {
    let folder = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(folder.path()).unwrap());
    store.write("sources", &json!([{"id":"s","enabled":true,"url":"https://source.invalid/config","raw":{"sites":[{"key":"jp","api":"csp_Jianpian","ext":"https://source.invalid/"}]}}])).unwrap();
    let sources = Arc::new(Sources::new(store).unwrap());
    let key = s(&sources.sites().unwrap()[0], "key");
    let media = Media::new(Arc::new(Catalogue::new(sources))).unwrap();
    for (target, expected_error) in [
        (
            "magnet:?xt=urn:btih:0123456789",
            "expected a hex string of length 40 or 32",
        ),
        ("tvbox://opaque/resource", "Rust 传输"),
        ("file:///C:/private.mp4", "协议不安全"),
    ] {
        let raw = crayon_core::spider::make_url(&key, "line", target);
        let result = media
            .resolve(&raw, &json!({"siteKey":key}), &CancellationToken::new())
            .await;
        assert!(
            result.is_err(),
            "invalid or unsupported native input must not become successful playback: {result:?}"
        );
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains(expected_error), "{error}");
    }
}

struct Server {
    address: String,
    task: tokio::task::JoinHandle<()>,
}
impl Server {
    async fn new(router: Router) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self { address, task }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn isolated_media(store: Arc<Store>) -> Arc<Media> {
    Arc::new(
        Media::new(Arc::new(Catalogue::new(Arc::new(
            Sources::new(store).unwrap(),
        ))))
        .unwrap(),
    )
}

#[tokio::test]
async fn native_stream_resolution_validates_transport_without_claiming_decode_or_connecting() {
    let folder = tempfile::tempdir().unwrap();
    let media = isolated_media(Arc::new(Store::open(folder.path()).unwrap()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    for (address, kind) in [
        (
            format!(
                "rtmp://{}/live/private?token=a%2Fb+keep",
                listener.local_addr().unwrap()
            ),
            "flv",
        ),
        (
            format!(
                "rtsp://user:private@{}/live",
                listener.local_addr().unwrap()
            ),
            "flv",
        ),
        ("udp://@239.1.2.3:5004".to_owned(), "ts"),
        ("rtp://@:5004".to_owned(), "ts"),
    ] {
        let result = media
            .resolve(&address, &json!({}), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(result["url"], address);
        assert_eq!(result["kind"], kind);
        assert_eq!(result["live"], true);
        assert_eq!(result["decodeVerified"], false);
    }
    for invalid in [
        "rtmp://example.invalid/live",
        "rtmp://user:secret@example.invalid/live/key",
        "rtmp://example.invalid/live/key#fragment",
        "rtmp://example.invalid/live/key\n",
        "rtmps://example.invalid/live/key.flv",
        "rtsps://example.invalid/live.flv",
        "rtsp://@example.invalid/live",
        "rtsp://example.invalid/live\\key",
        "rtp://example.invalid/live",
        "udp://example.invalid/live",
        "udp://@239.1.2.3:5004?interface=eth0",
        "rtp://127.0.0.1@239.1.2.3:5004",
        "file:///C:/private/movie.mp4",
        "ftp://example.invalid/movie.mp4",
    ] {
        assert!(
            media
                .resolve(invalid, &json!({}), &CancellationToken::new())
                .await
                .is_err(),
            "{invalid}"
        );
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn dropping_media_proxy_closes_a_connection_with_an_unfinished_http_header() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let folder = tempfile::tempdir().unwrap();
    let media = isolated_media(Arc::new(Store::open(folder.path()).unwrap()));
    let proxy = media.start_proxy().await.unwrap();
    let url = url::Url::parse(&proxy.base).unwrap();
    let socket = format!("127.0.0.1:{}", url.port().unwrap());
    let mut connection = tokio::net::TcpStream::connect(&socket).await.unwrap();
    connection
        .write_all(b"GET / HTTP/1.1\r\nHost: ")
        .await
        .unwrap();
    let mut byte = [0];
    assert!(
        tokio::time::timeout(Duration::from_millis(50), connection.read(&mut byte))
            .await
            .is_err()
    );
    drop(proxy);
    let closed = tokio::time::timeout(Duration::from_secs(2), connection.read(&mut byte))
        .await
        .expect("media proxy must close accepted connections when it is dropped");
    assert!(matches!(closed, Ok(0) | Err(_)), "{closed:?}");
    let released = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(listener) = tokio::net::TcpListener::bind(&socket).await {
                break listener;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("media proxy listener must be released");
    drop(released);
}

#[tokio::test]
async fn dropping_media_proxy_cancels_a_pending_upstream_response_and_closes_its_socket() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let folder = tempfile::tempdir().unwrap();
    let media = isolated_media(Arc::new(Store::open(folder.path()).unwrap()));
    let proxy = media.start_proxy().await.unwrap();
    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = format!("http://{}/pending.mp4", upstream.local_addr().unwrap());
    let (started, observed) = tokio::sync::oneshot::channel();
    let upstream = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            assert_eq!(stream.read(&mut byte).await.unwrap(), 1);
            request.push(byte[0]);
            assert!(request.len() <= 8192);
        }
        started.send(()).unwrap();
        let closed = stream.read(&mut [0]).await;
        assert!(matches!(closed, Ok(0) | Err(_)), "{closed:?}");
        let _ = stream.shutdown().await;
    });
    let address = proxy.url(&target);
    let client = tokio::spawn(async move { reqwest::get(address).await });
    tokio::time::timeout(Duration::from_secs(2), observed)
        .await
        .expect("media proxy must reach the upstream")
        .unwrap();
    drop(proxy);
    let result = tokio::time::timeout(Duration::from_secs(2), client)
        .await
        .expect("media client must finish when the proxy is dropped")
        .unwrap();
    assert!(result.is_err());
    tokio::time::timeout(Duration::from_secs(2), upstream)
        .await
        .expect("pending upstream connection must be closed")
        .unwrap();
}

#[tokio::test]
async fn local_resolution_never_offloads_an_unresolved_page_to_a_remote_parser() {
    let calls = Arc::new(AtomicUsize::new(0));
    let parser_calls = calls.clone();
    let server = Server::new(
        Router::new()
            .route(
                "/page",
                get(|| async { "<html><body>需要尚未迁移的源协议</body></html>" }),
            )
            .route(
                "/parse",
                get(move || {
                    let calls = parser_calls.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({"url":"https://media.invalid/offloaded.m3u8"}))
                    }
                }),
            ),
    )
    .await;
    let folder = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(folder.path()).unwrap());
    store.write("sources", &json!([{"id":"s","enabled":true,"url":server.address,"raw":{"sites":[],"parses":[{"name":"legacy-parser","url":format!("{}/parse?url=",server.address)}]}}])).unwrap();
    let media = Media::new(Arc::new(Catalogue::new(Arc::new(
        Sources::new(store).unwrap(),
    ))))
    .unwrap();
    let result = media
        .resolve(
            &format!("{}/page", server.address),
            &json!({}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "unimplemented source logic must remain local"
    );
    assert_eq!(result["ok"], false);
    assert_eq!(result["errorCategory"], "native_protocol");
    assert_eq!(
        media.parses().unwrap().len(),
        1,
        "legacy records must not be deleted to shrink the denominator"
    );
}

#[tokio::test]
async fn saohuo_foreign_iframe_is_rejected_before_the_media_probe_can_contact_it() {
    for suffix in [
        "/embed?id=private-fixture",
        "/parse?url=https://private.invalid/video.mp4",
        "/parse?url=https://private.invalid/video.m3u8",
    ] {
        let foreign_calls = Arc::new(AtomicUsize::new(0));
        let observed = foreign_calls.clone();
        let foreign = Server::new(Router::new().fallback(get(move || {
            let observed = observed.clone();
            async move {
                observed.fetch_add(1, Ordering::SeqCst);
                "<video src='https://media.invalid/offloaded.m3u8'></video>"
            }
        })))
        .await;
        let iframe = format!("<iframe src='{}{suffix}'></iframe>", foreign.address);
        let source_calls = Arc::new(AtomicUsize::new(0));
        let observed = source_calls.clone();
        let source = Server::new(Router::new().route(
            "/play",
            get(move || {
                let iframe = iframe.clone();
                let observed = observed.clone();
                async move {
                    observed.fetch_add(1, Ordering::SeqCst);
                    iframe
                }
            }),
        ))
        .await;
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        store
            .write(
                "sources",
                &json!([{
                    "id":"saohuo-boundary","enabled":true,"url":source.address,
                    "raw":{"sites":[{"key":"saohuo","api":"csp_SaoHuo",
                        "native":{"baseUrl":format!("{}/",source.address)}}]}
                }]),
            )
            .unwrap();
        let sources = Arc::new(Sources::new(store).unwrap());
        let key = s(&sources.sites().unwrap()[0], "key");
        let media = Media::new(Arc::new(Catalogue::new(sources))).unwrap();
        let address = crayon_core::spider::make_url(&key, "line", "/play");
        let error = media
            .resolve(&address, &json!({"siteKey":key}), &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("native_protocol"),
            "{error:#}"
        );
        assert_eq!(source_calls.load(Ordering::SeqCst), 1);
        assert_eq!(foreign_calls.load(Ordering::SeqCst), 0, "{suffix}");
    }
}

#[tokio::test]
async fn native_media_does_not_reapply_source_credentials_after_the_adapter_scopes_headers() {
    let folder = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(folder.path()).unwrap());
    store.write("sources", &json!([{"id":"s","enabled":true,"url":"https://source.invalid/config","raw":{"sites":[{"key":"native","api":"csp_SP360","header":{"Authorization":"Bearer private","Cookie":"session=private"}}]}}])).unwrap();
    let sources = Arc::new(Sources::new(store).unwrap());
    let key = s(&sources.sites().unwrap()[0], "key");
    let media = Media::new(Arc::new(Catalogue::new(sources))).unwrap();
    let address = "https://media.invalid/native.m3u8";
    let raw = crayon_core::spider::make_url(&key, "line", address);
    let result = media
        .resolve(&raw, &json!({"siteKey":key}), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result["ok"], true);
    let headers = crayon_core::http::header_map(&media.headers(address).unwrap()).unwrap();
    assert!(!headers.contains_key("authorization"));
    assert!(!headers.contains_key("cookie"));
    assert!(headers.contains_key("user-agent"));
}

#[tokio::test]
async fn local_page_redirects_do_not_regrant_source_credentials_to_another_origin() {
    let leaked = Arc::new(AtomicUsize::new(0));
    let recorded = leaked.clone();
    let destination = Server::new(Router::new().route(
        "/resolved.m3u8",
        get(move |headers: axum::http::HeaderMap| {
            let recorded = recorded.clone();
            async move {
                if headers.contains_key("authorization") || headers.contains_key("cookie") {
                    recorded.fetch_add(1, Ordering::SeqCst);
                }
                (
                    [(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")],
                    "#EXTM3U\n#EXTINF:5,\nsegment.ts",
                )
            }
        }),
    ))
    .await;
    let redirected = format!(
        "<meta http-equiv='refresh' content='0;url={}/resolved.m3u8'>",
        destination.address
    );
    let source = Server::new(Router::new().route(
        "/page",
        get(move || {
            let html = redirected.clone();
            async move { html }
        }),
    ))
    .await;
    let folder = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(folder.path()).unwrap());
    store.write("sources", &json!([{"id":"s","enabled":true,"url":source.address,"raw":{"sites":[{"key":"cms","type":"cms","api":format!("{}/api",source.address),"header":{"Authorization":"Bearer private","Cookie":"session=private"}}]}}])).unwrap();
    let sources = Arc::new(Sources::new(store).unwrap());
    let key = s(&sources.sites().unwrap()[0], "key");
    let media = Media::new(Arc::new(Catalogue::new(sources))).unwrap();
    let result = media
        .resolve(
            &format!("{}/page", source.address),
            &json!({"siteKey":key}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result["ok"], true);
    let media = Arc::new(media);
    let proxy = media.start_proxy().await.unwrap();
    let response = reqwest::get(proxy.url(&s(&result, "url"))).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.text().await.unwrap().starts_with("#EXTM3U\n"));
    assert_eq!(
        leaked.load(Ordering::SeqCst),
        0,
        "HTML navigation must not recreate an original-origin grant"
    );
    let final_headers =
        crayon_core::http::header_map(&media.headers(&s(&result, "url")).unwrap()).unwrap();
    assert!(!final_headers.contains_key("authorization"));
    assert!(!final_headers.contains_key("cookie"));
}

#[test]
fn parser_ignores_images_scripts_and_accepts_nested_streams() {
    assert_eq!(
        crayon_core::media::redirect(
            "location.href='HTTPS://a.invalid/play'",
            "https://a.invalid/"
        ),
        Some("HTTPS://a.invalid/play".into())
    );
    let rewritten = rewrite_playlist(
        "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"HTTPS://a.invalid/key\"\nHTTP://a.invalid/1.ts",
        "https://a.invalid/live.m3u8",
        "http://127.0.0.1/proxy",
    );
    assert!(rewritten.contains("url=HTTPS%3A%2F%2Fa.invalid%2Fkey"));
    assert!(rewritten.contains("url=HTTP%3A%2F%2Fa.invalid%2F1.ts"));
    assert!(extract_url("<script src='https://a.invalid/wasm_exec.js'></script><img src='https://a.invalid/avatar.png'>",false).is_none());
    assert_eq!(
        extract_url(
            r#"{"data":{"url":"https://a.invalid/live/123?token=a"}}"#,
            false
        )
        .unwrap(),
        "https://a.invalid/live/123?token=a"
    );
    assert!(extract_url(r#"{"url":"https://a.invalid/page/123"}"#, true).is_none());
    assert_eq!(
        extract_url("const vid='https://a.invalid/1.m3u8?x=1&amp;y=2';", true).unwrap(),
        "https://a.invalid/1.m3u8?x=1&y=2"
    );
    assert_eq!(
        parse_address("https://jx.invalid/?url={url}", "https://a.invalid/中文").unwrap(),
        "https://jx.invalid/?url=https%3A%2F%2Fa.invalid%2F%E4%B8%AD%E6%96%87"
    );
    assert!(!is_direct("https://a.invalid/page"));
    assert!(is_direct("https://a.invalid/a.m3u8?token=1"));
    for suffix in ["mp4", "m3u8"] {
        let target =
            format!("https://parser.invalid/parse?url=https://media.invalid/video.{suffix}");
        assert!(!is_direct(&target), "{target}");
        assert!(extract_url(&format!("location.href='{target}'"), true).is_none());
    }
}

#[test]
fn playlist_rewrites_variants_keys_maps_and_segments() {
    let playlist = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"../key.bin\"\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXT-X-STREAM-INF:BANDWIDTH=100\nsub/low.m3u8\n#EXTINF:5,\n1.ts";
    let rewritten = rewrite_playlist(
        playlist,
        "https://a.invalid/live/main.m3u8",
        "http://127.0.0.1:1/token/media",
    );
    assert!(rewritten.contains("url=https%3A%2F%2Fa.invalid%2Fkey.bin"));
    assert!(rewritten.contains("url=https%3A%2F%2Fa.invalid%2Flive%2F1.ts"));
    assert!(rewritten.contains("url=https%3A%2F%2Fa.invalid%2Flive%2Fsub%2Flow.m3u8"));
}

#[tokio::test]
async fn proxy_streams_ranges_and_never_leaks_spider_headers_to_another_origin() {
    let destination = Server::new(Router::new().route(
        "/stream.mp4",
        get(|headers: axum::http::HeaderMap| async move {
            assert!(headers.get("authorization").is_none());
            assert!(headers.get("cookie").is_none());
            assert_eq!(headers["range"], "bytes=2-4");
            (
                axum::http::StatusCode::PARTIAL_CONTENT,
                [
                    ("content-type", "video/mp4"),
                    ("content-range", "bytes 2-4/10"),
                ],
                "234",
            )
        }),
    ))
    .await;
    let destination_url = format!("{}/stream.mp4", destination.address);
    let source = Server::new(
        Router::new()
            .route(
                "/redirect",
                get(move |headers: axum::http::HeaderMap| {
                    let destination_url = destination_url.clone();
                    async move {
                        assert_eq!(headers["authorization"], "Bearer fixture");
                        assert_eq!(headers["cookie"], "session=fixture");
                        axum::response::Redirect::temporary(&destination_url)
                    }
                }),
            )
            .route(
                "/index.m3u8",
                get(|| async {
                    (
                        [("content-type", "application/vnd.apple.mpegurl")],
                        "#EXTM3U\n#EXTINF:5,\na.ts",
                    )
                }),
            ),
    )
    .await;
    let folder = tempfile::tempdir().unwrap();
    let catalogue = Arc::new(Catalogue::new(Arc::new(
        Sources::new(Arc::new(Store::open(folder.path()).unwrap())).unwrap(),
    )));
    let media = Arc::new(Media::new(catalogue).unwrap());
    media.register(
        &source.address,
        &json!({"Authorization":"Bearer fixture","Cookie":"session=fixture","X-Invalid":"denied"}),
    );
    let proxy = media.start_proxy().await.unwrap();
    let client = reqwest::Client::new();
    let response = client
        .get(proxy.url(&format!("{}/redirect", source.address)))
        .header("Range", "bytes=2-4")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 206);
    assert_eq!(response.headers()["content-range"], "bytes 2-4/10");
    assert_eq!(response.text().await.unwrap(), "234");
    let playlist = client
        .get(proxy.url(&format!("{}/index.m3u8", source.address)))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(playlist.contains(&proxy.base));
    let address = proxy.base.clone();
    drop(proxy);
    tokio::task::yield_now().await;
    assert!(client.get(address).send().await.is_err());
}

#[test]
fn dedupe_keeps_versions_seasons_and_unknown_type_identity() {
    let vod = |name: &str, year: &str, kind: &str, site: &str| json!({"vod_id":site,"vod_name":name,"vod_year":year,"type_name":kind,"siteKey":site,"vod_pic":"","vod_remarks":""});
    let result = dedupe::merge_results(
        &[
            json!({"list":[vod("庆余年第二季[全36集]","2024","国产剧","a"),vod("庆余年 第二季","","","b"),vod("庆余年第一季","2019","国产剧","c"),vod("庆余年第二季[电影解说]","2024","","d"),vod("射雕英雄传","1983","电视剧","e"),vod("射雕英雄传","2017","电视剧","f") ]}),
        ],
        "庆余年",
        true,
        None,
    );
    assert_eq!(result["hidden"], 1);
    assert_eq!(array(&result["merged"]).len(), 4);
    assert_eq!(dedupe::season("第二十季"), "20");
    assert_eq!(dedupe::season("Season 02"), "2");
    assert!(
        array(&result["merged"])
            .iter()
            .any(|v| array(&v["allSiteKeys"]).len() == 2)
    );
}

#[test]
fn merge_large_distinct_catalogues_uses_bounded_candidate_groups() {
    for year in ["", "2024"] {
        let list:Vec<_>=(0..1200).map(|i|json!({"vod_id":i.to_string(),"siteKey":"fixture","vod_name":format!("独立电影编号{i}"),"vod_year":year,"type_name":"电影"})).collect();
        let merged = dedupe::merge_results(&[json!({"list":list})], "", true, None);
        assert_eq!(array(&merged["merged"]).len(), 1200);
    }
    assert!(!s(&json!({"name":"中文"}), "name").is_empty());
}

struct LocalFixture {
    server: Server,
    media: Arc<Media>,
    parser_calls: Arc<AtomicUsize>,
    key: String,
    _folder: tempfile::TempDir,
}

impl LocalFixture {
    async fn new(router: Router) -> Self {
        let parser_calls = Arc::new(AtomicUsize::new(0));
        let handler = {
            let parser_calls = parser_calls.clone();
            move || {
                let parser_calls = parser_calls.clone();
                async move {
                    parser_calls.fetch_add(1, Ordering::SeqCst);
                    axum::Json(json!({"url":"https://media.invalid/offloaded.m3u8"}))
                }
            }
        };
        let server = Server::new(
            router
                .route("/configured-parser", get(handler.clone()))
                .route("/custom-parser", get(handler)),
        )
        .await;
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        store
            .write("sources", &json!([{
                "id":"local-walk","enabled":true,"url":server.address,
                "raw":{
                    "sites":[{"key":"cms","type":"cms","api":format!("{}/api",server.address),
                        "header":{"Authorization":"Bearer local-walk","Cookie":"session=local-walk"}}],
                    "parses":[{"name":"configured legacy parser","url":format!("{}/configured-parser?url=",server.address)}]
                }
            }]))
            .unwrap();
        store
            .write("parses", &json!([{"name":"custom legacy parser","url":format!("{}/custom-parser?url=",server.address)}]))
            .unwrap();
        let sources = Arc::new(Sources::new(store).unwrap());
        let key = s(&sources.sites().unwrap()[0], "key");
        let media = Arc::new(Media::new(Arc::new(Catalogue::new(sources))).unwrap());
        Self {
            server,
            media,
            parser_calls,
            key,
            _folder: folder,
        }
    }

    fn assert_no_offload(&self) {
        assert_eq!(self.parser_calls.load(Ordering::SeqCst), 0);
        assert_eq!(self.media.parses().unwrap().len(), 2);
    }

    fn assert_local_failure(&self, result: &Value) {
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(result["errorCategory"], "native_protocol", "{result}");
        let attempts = result["attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 1, "{result}");
        assert_eq!(attempts[0]["name"], "Rust 本地播放页解析");
        assert_eq!(attempts[0]["ok"], false);
        self.assert_no_offload();
    }
}

fn probe_page() -> Response {
    (
        [(header::CONTENT_TYPE, "text/html")],
        "<html>local probe</html>",
    )
        .into_response()
}

#[tokio::test]
async fn local_page_redirects_never_contact_unknown_foreign_parsers_during_probe_or_walk() {
    for during_probe in [false, true] {
        for navigation in ["http", "meta", "location"] {
            let foreign_calls = Arc::new(AtomicUsize::new(0));
            let observed = foreign_calls.clone();
            let foreign = Server::new(Router::new().fallback(get(move || {
                let observed = observed.clone();
                async move {
                    observed.fetch_add(1, Ordering::SeqCst);
                    (
                        [(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")],
                        "#EXTM3U\n#EXTINF:5,\nhttps://media.invalid/offloaded.ts",
                    )
                }
            })))
            .await;
            let target = format!(
                "{}/parse?url=https://private.invalid/video.m3u8",
                foreign.address
            );
            let source_calls = Arc::new(AtomicUsize::new(0));
            let observed = source_calls.clone();
            let fixture = LocalFixture::new(Router::new().route(
                "/page",
                get(move |headers: HeaderMap| {
                    let target = target.clone();
                    let observed = observed.clone();
                    async move {
                        observed.fetch_add(1, Ordering::SeqCst);
                        if !during_probe && headers.contains_key(header::RANGE) {
                            return probe_page();
                        }
                        match navigation {
                            "http" => axum::response::Redirect::temporary(&target).into_response(),
                            "meta" => format!(
                                "<html><meta http-equiv='refresh' content='0;url={target}'></html>"
                            )
                            .into_response(),
                            _ => format!("<html><script>location.href='{target}'</script></html>")
                                .into_response(),
                        }
                    }
                }),
            ))
            .await;
            let result = fixture
                .media
                .resolve(
                    &format!("{}/page", fixture.server.address),
                    &json!({"siteKey":fixture.key}),
                    &CancellationToken::new(),
                )
                .await
                .unwrap();
            fixture.assert_local_failure(&result);
            assert_eq!(source_calls.load(Ordering::SeqCst), 2);
            assert_eq!(
                foreign_calls.load(Ordering::SeqCst),
                0,
                "{navigation}, probe={during_probe}"
            );
        }
    }
}

#[test]
fn local_walk_redirect_resolves_relative_http_targets_and_rejects_other_schemes() {
    let base = "https://source.invalid/nested/page";
    for (input, expected) in [
        (
            "<meta http-equiv='refresh' content='0;url=../final'>",
            "https://source.invalid/final",
        ),
        (
            "location.replace('//destination.invalid/final')",
            "https://destination.invalid/final",
        ),
        (
            "location.href='?episode=2'",
            "https://source.invalid/nested/page?episode=2",
        ),
    ] {
        assert_eq!(
            crayon_core::media::redirect(input, base).as_deref(),
            Some(expected)
        );
    }
    for target in [
        "javascript:alert(1)",
        "file:///private/media.mp4",
        "data:text/html,payload",
        "rtsp://source.invalid/live",
    ] {
        assert!(
            crayon_core::media::redirect(&format!("location.href='{target}'"), base).is_none(),
            "{target}"
        );
    }
    assert!(crayon_core::media::redirect("location.href='../final'", "not a URL").is_none());
    assert!(
        crayon_core::media::redirect("location.href='https://source.invalid/nested/page'", base)
            .is_none()
    );
}

#[tokio::test]
async fn local_walk_pre_cancelled_resolution_sends_no_request_or_parser_call() {
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let fixture = LocalFixture::new(Router::new().route(
        "/page",
        get(move || {
            let seen = seen.clone();
            async move {
                seen.fetch_add(1, Ordering::SeqCst);
                "<html>cancelled</html>"
            }
        }),
    ))
    .await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    let error = fixture
        .media
        .resolve(
            &format!("{}/page", fixture.server.address),
            &json!({"siteKey":fixture.key}),
            &cancel,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("取消"), "{error:#}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    fixture.assert_no_offload();
}

#[tokio::test]
async fn local_walk_cancels_inflight_headers_and_incomplete_body_without_offload() {
    for body_started in [false, true] {
        let started = Arc::new(tokio::sync::Notify::new());
        let observed = started.clone();
        let fixture = LocalFixture::new(Router::new().route(
            "/page",
            get(move |headers: HeaderMap| {
                let observed = observed.clone();
                async move {
                    if headers.contains_key(header::RANGE) {
                        return probe_page();
                    }
                    if body_started {
                        let first = stream::once(async move {
                            observed.notify_one();
                            Ok::<_, std::convert::Infallible>("<html>")
                        });
                        return Response::builder()
                            .header(header::CONTENT_TYPE, "text/html")
                            .body(Body::from_stream(first.chain(stream::pending())))
                            .unwrap();
                    }
                    observed.notify_one();
                    std::future::pending::<Response>().await
                }
            }),
        ))
        .await;
        let cancel = CancellationToken::new();
        let address = format!("{}/page", fixture.server.address);
        let options = json!({"siteKey":fixture.key});
        let operation = fixture.media.resolve(&address, &options, &cancel);
        tokio::pin!(operation);
        tokio::select! {
            result = &mut operation => panic!("walk returned before cancellation: {result:?}"),
            observed = tokio::time::timeout(Duration::from_secs(2), started.notified()) => {
                observed.expect("the Rust walker must reach the delayed response");
            }
        }
        cancel.cancel();
        let error = tokio::time::timeout(Duration::from_secs(2), operation)
            .await
            .expect("cancellation must interrupt the active local request")
            .unwrap_err();
        assert!(error.to_string().contains("取消"), "{error:#}");
        fixture.assert_no_offload();
    }
}

#[tokio::test]
async fn local_walk_bounds_http_and_html_redirect_cycles_to_six_page_requests() {
    for html in [false, true] {
        let visits = Arc::new(Mutex::new(Vec::new()));
        let recorded = visits.clone();
        let fixture = LocalFixture::new(Router::new().route(
            "/loop/{step}",
            get(move |Path(step): Path<usize>, headers: HeaderMap| {
                let recorded = recorded.clone();
                async move {
                    if headers.contains_key(header::RANGE) {
                        return probe_page();
                    }
                    recorded.lock().unwrap().push(step);
                    let next = format!("/loop/{}", (step + 1) % 2);
                    if html {
                        format!("<meta http-equiv='refresh' content='0;url={next}'>")
                            .into_response()
                    } else {
                        axum::response::Redirect::temporary(&next).into_response()
                    }
                }
            }),
        ))
        .await;
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            fixture.media.resolve(
                &format!("{}/loop/0", fixture.server.address),
                &json!({"siteKey":fixture.key}),
                &CancellationToken::new(),
            ),
        )
        .await
        .expect("redirect cycles must be bounded")
        .unwrap();
        fixture.assert_local_failure(&result);
        let visits = visits.lock().unwrap();
        assert!((2..=6).contains(&visits.len()), "html={html}: {visits:?}");
        assert!(
            visits
                .iter()
                .enumerate()
                .all(|(index, step)| *step == index % 2)
        );
    }
}

#[tokio::test]
async fn local_walk_accepts_the_sixth_page_but_never_fetches_a_seventh_page() {
    for html in [false, true] {
        for final_page in [5, 6] {
            let visits = Arc::new(Mutex::new(Vec::new()));
            let recorded = visits.clone();
            let fixture = LocalFixture::new(Router::new().route(
                "/step/{step}",
                get(move |Path(step): Path<usize>, headers: HeaderMap| {
                    let recorded = recorded.clone();
                    async move {
                        if headers.contains_key(header::RANGE) {
                            return probe_page();
                        }
                        recorded.lock().unwrap().push(step);
                        if step == final_page {
                            return "<video src='https://media.invalid/within-limit.m3u8'></video>"
                                .into_response();
                        }
                        let next = format!("/step/{}", step + 1);
                        if html {
                            format!("<meta http-equiv='refresh' content='0;url={next}'>")
                                .into_response()
                        } else {
                            axum::response::Redirect::temporary(&next).into_response()
                        }
                    }
                }),
            ))
            .await;
            let result = fixture
                .media
                .resolve(
                    &format!("{}/step/0", fixture.server.address),
                    &json!({"siteKey":fixture.key}),
                    &CancellationToken::new(),
                )
                .await
                .unwrap();
            assert_eq!(
                *visits.lock().unwrap(),
                [0, 1, 2, 3, 4, 5],
                "html={html} final={final_page}"
            );
            if final_page == 5 {
                assert_eq!(result["ok"], true, "{result}");
                assert_eq!(result["url"], "https://media.invalid/within-limit.m3u8");
                fixture.assert_no_offload();
            } else {
                fixture.assert_local_failure(&result);
            }
        }
    }
}

const LOCAL_PAGE_LIMIT: usize = 8 * 1024 * 1024;

#[tokio::test]
async fn local_walk_http_errors_and_missing_redirect_targets_never_call_legacy_parsers() {
    for (status, reason) in [
        (StatusCode::SERVICE_UNAVAILABLE, "HTTP 503"),
        (StatusCode::FOUND, "跳转缺少目标"),
    ] {
        let fixture = LocalFixture::new(Router::new().route(
            "/page",
            get(move |headers: HeaderMap| async move {
                if headers.contains_key(header::RANGE) {
                    return probe_page();
                }
                (status, "unavailable").into_response()
            }),
        ))
        .await;
        let result = fixture
            .media
            .resolve(
                &format!("{}/page", fixture.server.address),
                &json!({"siteKey":fixture.key}),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        fixture.assert_local_failure(&result);
        assert!(
            s(&result["attempts"][0], "error").contains(reason),
            "{result}"
        );
    }
}

#[tokio::test]
async fn local_walk_rejects_an_advertised_body_above_eight_mib_without_waiting_for_bytes() {
    let fixture = LocalFixture::new(Router::new().route(
        "/page",
        get(|headers: HeaderMap| async move {
            if headers.contains_key(header::RANGE) {
                return probe_page();
            }
            Response::builder()
                .header(header::CONTENT_TYPE, "text/html")
                .header(header::CONTENT_LENGTH, LOCAL_PAGE_LIMIT + 1)
                .body(Body::from_stream(stream::pending::<
                    Result<&'static str, std::convert::Infallible>,
                >()))
                .unwrap()
        }),
    ))
    .await;
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        fixture.media.resolve(
            &format!("{}/page", fixture.server.address),
            &json!({"siteKey":fixture.key}),
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("oversized Content-Length must fail before waiting for a body")
    .unwrap();
    fixture.assert_local_failure(&result);
    assert!(
        s(&result["attempts"][0], "error").contains("8388608 字节上限"),
        "{result}"
    );
}

#[tokio::test]
async fn local_walk_rejects_the_first_excess_streamed_byte_without_waiting_for_eof() {
    let fixture = LocalFixture::new(Router::new().route(
        "/page",
        get(|headers: HeaderMap| async move {
            if headers.contains_key(header::RANGE) {
                return probe_page();
            }
            let chunks = stream::iter((0..9).map(|index| {
                Ok::<_, std::convert::Infallible>(vec![
                    b' ';
                    if index < 8 { 1024 * 1024 } else { 1 }
                ])
            }));
            Response::builder()
                .header(header::CONTENT_TYPE, "text/html")
                .body(Body::from_stream(chunks.chain(stream::pending())))
                .unwrap()
        }),
    ))
    .await;
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        fixture.media.resolve(
            &format!("{}/page", fixture.server.address),
            &json!({"siteKey":fixture.key}),
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("the first excess byte must fail without EOF")
    .unwrap();
    fixture.assert_local_failure(&result);
    assert!(
        s(&result["attempts"][0], "error").contains("8388608 字节上限"),
        "{result}"
    );
}

#[tokio::test]
async fn local_walk_accepts_exactly_eight_mib_and_reads_the_media_link_at_the_end() {
    let fixture = LocalFixture::new(Router::new().route(
        "/page",
        get(|headers: HeaderMap| async move {
            if headers.contains_key(header::RANGE) {
                return probe_page();
            }
            let suffix = "<video src='https://media.invalid/exact-limit.m3u8'></video></html>";
            let prefix = "<html>";
            let page = format!(
                "{prefix}{}{suffix}",
                " ".repeat(LOCAL_PAGE_LIMIT - prefix.len() - suffix.len())
            );
            assert_eq!(page.len(), LOCAL_PAGE_LIMIT);
            ([(header::CONTENT_TYPE, "text/html")], page).into_response()
        }),
    ))
    .await;
    let result = fixture
        .media
        .resolve(
            &format!("{}/page", fixture.server.address),
            &json!({"siteKey":fixture.key}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["url"], "https://media.invalid/exact-limit.m3u8");
    fixture.assert_no_offload();
}

#[tokio::test]
async fn local_walk_http_then_html_navigation_never_leaks_source_credentials_across_origins() {
    let destination_visits = Arc::new(AtomicUsize::new(0));
    let leaked = Arc::new(AtomicUsize::new(0));
    let destination = Server::new(Router::new().route(
        "/{page}",
        get({
            let destination_visits = destination_visits.clone();
            let leaked = leaked.clone();
            move |Path(page): Path<String>, headers: HeaderMap| {
                let destination_visits = destination_visits.clone();
                let leaked = leaked.clone();
                async move {
                    destination_visits.fetch_add(1, Ordering::SeqCst);
                    if headers.contains_key(header::AUTHORIZATION)
                        || headers.contains_key(header::COOKIE)
                    {
                        leaked.fetch_add(1, Ordering::SeqCst);
                    }
                    if page == "scoped.m3u8" {
                        (
                            [(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")],
                            "#EXTM3U\n#EXTINF:5,\none.ts\n#EXTINF:5,\ntwo.ts",
                        )
                    } else {
                        ([(header::CONTENT_TYPE, "video/mp2t")], "segment")
                    }
                }
            }
        }),
    ))
    .await;
    let target = format!("{}/scoped.m3u8", destination.address);
    let final_media = target.clone();
    let authorized = Arc::new(AtomicUsize::new(0));
    let observed = authorized.clone();
    let fixture = LocalFixture::new(
        Router::new()
            .route(
                "/page",
                get(move |headers: HeaderMap| {
                    let observed = observed.clone();
                    async move {
                        if headers
                            .get(header::AUTHORIZATION)
                            .is_some_and(|value| value == "Bearer local-walk")
                            && headers
                                .get(header::COOKIE)
                                .is_some_and(|value| value == "session=local-walk")
                        {
                            observed.fetch_add(1, Ordering::SeqCst);
                        }
                        axum::response::Redirect::temporary("/middle")
                    }
                }),
            )
            .route(
                "/middle",
                get(|| async { "<meta http-equiv='refresh' content='0;url=/final'>" }),
            )
            .route(
                "/final",
                get(move || {
                    let final_media = final_media.clone();
                    async move { format!("<video src='{final_media}'></video>") }
                }),
            ),
    )
    .await;
    let result = fixture
        .media
        .resolve(
            &format!("{}/page", fixture.server.address),
            &json!({"siteKey":fixture.key}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["url"], target);
    let proxy = fixture.media.start_proxy().await.unwrap();
    let playlist = reqwest::get(proxy.url(&target))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for segment in playlist.lines().filter(|line| !line.starts_with('#')) {
        let response = reqwest::get(segment).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.text().await.unwrap(), "segment");
    }
    assert_eq!(
        authorized.load(Ordering::SeqCst),
        2,
        "both probe and walker must exercise the source grant"
    );
    assert_eq!(
        destination_visits.load(Ordering::SeqCst),
        3,
        "the HLS playlist and both media segments must reach the CDN origin"
    );
    assert_eq!(leaked.load(Ordering::SeqCst), 0);
    let final_headers =
        crayon_core::http::header_map(&fixture.media.headers(&s(&result, "url")).unwrap()).unwrap();
    assert!(!final_headers.contains_key(header::AUTHORIZATION));
    assert!(!final_headers.contains_key(header::COOKIE));
    fixture.assert_no_offload();
}
