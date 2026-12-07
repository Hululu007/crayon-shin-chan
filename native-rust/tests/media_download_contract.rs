use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{StatusCode, header},
    response::Response,
    routing::any,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use crayon_core::{
    catalogue::Catalogue, media::Media, model::s, sources::Sources, spider, storage::Store,
};
use serde_json::json;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const MEDIA: &[u8] = b"\0\0\0\x18ftypmp42download-contract-media-bytes";
const QUERY: &str = "sig=a%2Fb+raw&empty=&encoded=%252f&Case=%2F";
const XUNLEI_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/94.0.4606.54 Safari/537.36";

#[derive(Debug)]
struct ObservedRequest {
    target: String,
    range: Option<String>,
    user_agent: Option<String>,
}

#[derive(Default)]
struct FixtureState {
    requests: Mutex<Vec<ObservedRequest>>,
    parser_calls: AtomicUsize,
    slow_started: Notify,
    slow_release: Notify,
}

struct Fixture {
    base: String,
    state: Arc<FixtureState>,
    task: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn new() -> Self {
        let state = Arc::new(FixtureState::default());
        let router = Router::new().fallback(any(serve)).with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self { base, state, task }
    }

    fn media(&self) -> TestMedia {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        store
            .write(
                "sources",
                &json!([{"id":"download-contract","enabled":true,"url":format!("{}/config",self.base),
                    "raw":{"sites":[{"key":"xunlei","api":"csp_Xunlei8","ext":format!("{}/normal/",self.base)}]}}]),
            )
            .unwrap();
        store
            .write(
                "parses",
                &json!([{"name":"must not offload","url":format!("{}/remote-parser?url=",self.base)}]),
            )
            .unwrap();
        let sources = Arc::new(Sources::new(store).unwrap());
        let key = s(&sources.sites().unwrap()[0], "key");
        let media = Arc::new(Media::new(Arc::new(Catalogue::new(sources))).unwrap());
        TestMedia {
            media,
            key,
            _folder: folder,
        }
    }

    fn assert_no_offload(&self) {
        assert_eq!(self.state.parser_calls.load(Ordering::SeqCst), 0);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.state.slow_release.notify_one();
        self.task.abort();
    }
}

struct TestMedia {
    media: Arc<Media>,
    key: String,
    _folder: tempfile::TempDir,
}

async fn serve(State(state): State<Arc<FixtureState>>, request: Request) -> Response {
    let target = request.uri().to_string();
    let path = request.uri().path().to_owned();
    let range = request
        .headers()
        .get(header::RANGE)
        .map(|value| value.to_str().unwrap().to_owned());
    let user_agent = request
        .headers()
        .get(header::USER_AGENT)
        .map(|value| value.to_str().unwrap().to_owned());
    state.requests.lock().unwrap().push(ObservedRequest {
        target,
        range: range.clone(),
        user_agent,
    });
    if path == "/remote-parser" {
        state.parser_calls.fetch_add(1, Ordering::SeqCst);
        return Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .body(Body::from("remote parsing must never be requested"))
            .unwrap();
    }
    if path == "/slow" {
        state.slow_started.notify_one();
        state.slow_release.notified().await;
    } else if !matches!(path.as_str(), "/movie.mp4" | "/ua.mp4") {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::empty())
            .unwrap();
    }
    let (status, bytes) = match range.as_deref() {
        None => (StatusCode::OK, MEDIA),
        Some("bytes=4-11") => (StatusCode::PARTIAL_CONTENT, &MEDIA[4..12]),
        Some(_) => {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .body(Body::empty())
                .unwrap();
        }
    };
    let mut response = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "video/mp4")
        .header(header::CONTENT_LENGTH, bytes.len())
        .header(header::ACCEPT_RANGES, "bytes");
    if status == StatusCode::PARTIAL_CONTENT {
        response = response.header(header::CONTENT_RANGE, format!("bytes 4-11/{}", MEDIA.len()));
    }
    response.body(Body::from(bytes)).unwrap()
}

fn thunder(address: &str) -> String {
    format!("thunder://{}", STANDARD.encode(format!("AA{address}ZZ")))
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap()
}

#[tokio::test]
async fn thunder_raw_and_spider_handoffs_preserve_bytes_range_and_head_locally() {
    let fixture = Fixture::new().await;
    let harness = fixture.media();
    let address = format!("{}/movie.mp4?{QUERY}", fixture.base);
    let wrapped = thunder(&address);
    let from_spider = spider::make_url(&harness.key, "迅雷电影天堂", &wrapped);
    let proxy = harness.media.start_proxy().await.unwrap();
    let client = client();
    for raw in [&wrapped, &from_spider] {
        let before = fixture.state.requests.lock().unwrap().len();
        let result = harness
            .media
            .resolve(raw, &json!({}), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(result["url"], address);
        assert_ne!(result["decodeVerified"], true);
        assert_eq!(fixture.state.requests.lock().unwrap().len(), before);
        let local = proxy.url(&s(&result, "url"));

        let response = client.get(&local).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::ACCEPT_RANGES], "bytes");
        assert_eq!(response.bytes().await.unwrap().as_ref(), MEDIA);

        let response = client
            .get(&local)
            .header(header::RANGE, "bytes=4-11")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            response.headers()[header::CONTENT_RANGE],
            format!("bytes 4-11/{}", MEDIA.len())
        );
        assert_eq!(response.bytes().await.unwrap().as_ref(), &MEDIA[4..12]);

        let response = client.head(&local).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_LENGTH],
            MEDIA.len().to_string()
        );
        assert_eq!(response.headers()[header::CONTENT_TYPE], "video/mp4");
        assert!(response.bytes().await.unwrap().is_empty());
    }
    let requests = fixture.state.requests.lock().unwrap();
    assert_eq!(requests.len(), 6, "{requests:?}");
    for chunk in requests.as_chunks::<3>().0 {
        assert!(
            chunk
                .iter()
                .all(|request| request.target == format!("/movie.mp4?{QUERY}"))
        );
        assert_eq!(chunk[0].range, None);
        assert_eq!(chunk[1].range.as_deref(), Some("bytes=4-11"));
        assert_eq!(chunk[2].range, None);
    }
    fixture.assert_no_offload();
}

#[tokio::test]
async fn spider_json_string_headers_reach_the_real_media_request() {
    let fixture = Fixture::new().await;
    let harness = fixture.media();
    let address = format!("{}/ua.mp4?{QUERY}", fixture.base);
    let raw = spider::make_url(&harness.key, "迅雷电影天堂", &address);
    let result = harness
        .media
        .resolve(&raw, &json!({}), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result["url"], address);
    assert_eq!(result["header"]["User-Agent"], XUNLEI_UA);
    assert!(fixture.state.requests.lock().unwrap().is_empty());
    let proxy = harness.media.start_proxy().await.unwrap();
    let response = client()
        .get(proxy.url(&s(&result, "url")))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.bytes().await.unwrap().as_ref(), MEDIA);
    let requests = fixture.state.requests.lock().unwrap();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0].target, format!("/ua.mp4?{QUERY}"));
    assert_eq!(requests[0].user_agent.as_deref(), Some(XUNLEI_UA));
    fixture.assert_no_offload();
}

#[tokio::test]
async fn cancellation_interrupts_an_inflight_unwrapped_http_probe_without_offload() {
    let fixture = Fixture::new().await;
    let harness = fixture.media();
    let address = format!("{}/slow?{QUERY}", fixture.base);
    let wrapped = thunder(&address);
    let cancel = CancellationToken::new();
    let request_cancel = cancel.clone();
    let media = harness.media.clone();
    let pending =
        tokio::spawn(async move { media.resolve(&wrapped, &json!({}), &request_cancel).await });
    tokio::time::timeout(
        Duration::from_secs(2),
        fixture.state.slow_started.notified(),
    )
    .await
    .expect("the local HTTP probe must be inflight before cancellation");
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(2), pending)
        .await
        .expect("cancellation must interrupt the pending probe")
        .unwrap();
    fixture.state.slow_release.notify_one();
    let error = result.unwrap_err();
    assert!(format!("{error:#}").contains("取消"), "{error:#}");
    let requests = fixture.state.requests.lock().unwrap();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0].target, format!("/slow?{QUERY}"));
    fixture.assert_no_offload();
}

#[tokio::test]
async fn invalid_or_other_download_protocols_fail_before_any_http_request() {
    let fixture = Fixture::new().await;
    let harness = fixture.media();
    let nested = thunder(&format!("{}/movie.mp4", fixture.base));
    let mut invalid = vec![
        "thunder://not-base64".to_owned(),
        format!(
            "thunder://{}",
            STANDARD.encode("https://media.invalid/movie.mp4")
        ),
        format!("thunder://{}", STANDARD.encode(b"AA\xffZZ")),
        format!("thunder://{}", "A".repeat(16 * 1024)),
        "magnet:?xt=urn:btih:0123456789abcdef".to_owned(),
        "ed2k://|file|movie.mkv|1|0123456789abcdef0123456789abcdef|/".to_owned(),
        "tvbox://opaque/resource".to_owned(),
    ];
    for inner in [
        nested.as_str(),
        "magnet:?xt=urn:btih:0123456789abcdef",
        "ed2k://|file|movie.mkv|1|0123456789abcdef0123456789abcdef|/",
        "tvbox://opaque/resource",
        "file:///C:/private/movie.mp4",
        "javascript:alert(1)",
        "https://user:secret@media.invalid/movie.mp4",
        "https://media.invalid/movie.mp4\n",
        "https://media.invalid/movie\\name.mp4",
    ] {
        invalid.push(thunder(inner));
    }
    for raw in invalid {
        let result = harness
            .media
            .resolve(&raw, &json!({}), &CancellationToken::new())
            .await;
        assert!(
            result.is_err(),
            "unsupported address became playable: {raw:?}"
        );
        let error = result.unwrap_err();
        assert!(
            format!("{error:#}").contains("native_protocol"),
            "{error:#}"
        );
    }
    assert!(fixture.state.requests.lock().unwrap().is_empty());
    fixture.assert_no_offload();
}
