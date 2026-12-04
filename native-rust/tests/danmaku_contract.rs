use axum::{
    Router,
    http::{StatusCode, Uri},
    response::IntoResponse,
    routing::get,
};
use crayon_core::{danmaku::DanmakuService, sources::Sources, storage::Store};
use futures_util::{StreamExt, stream};
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

struct Fixture {
    service: DanmakuService,
    store: Arc<Store>,
    address: String,
    calls: Arc<Mutex<Vec<Uri>>>,
    started: Arc<tokio::sync::Notify>,
    task: tokio::task::JoinHandle<()>,
    _folder: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Fixture {
    async fn new(suffix: &str) -> Self {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::new(tokio::sync::Notify::new());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().fallback(get({
            let calls = calls.clone();
            let started = started.clone();
            move |uri: Uri| {
                let calls = calls.clone();
                let started = started.clone();
                async move {
                    calls.lock().unwrap().push(uri.clone());
                    let query: Vec<_> =
                        url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                            .into_owned()
                            .collect();
                    let keyword = query
                        .iter()
                        .find(|(key, _)| key == "keyword")
                        .map(|(_, value)| value.as_str())
                        .unwrap_or_default();
                    if keyword == "slow" {
                        started.notify_one();
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                    if keyword == "slow-body" {
                        let prefix = stream::iter([Ok::<_, std::convert::Infallible>(vec![b'['])]);
                        let delayed = stream::once(async move {
                            started.notify_one();
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            Ok::<_, std::convert::Infallible>(vec![b']'])
                        });
                        return axum::body::Body::from_stream(prefix.chain(delayed)).into_response();
                    }
                    if keyword == "oversized" {
                        let chunks = stream::iter((0..21).map(|_| {
                            Ok::<_, std::convert::Infallible>(vec![b' '; 1024 * 1024])
                        }));
                        let delayed = stream::once(async {
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            Ok::<_, std::convert::Infallible>(Vec::<u8>::new())
                        });
                        return axum::body::Body::from_stream(chunks.chain(delayed)).into_response();
                    }
                    if keyword == "http-error" {
                        return StatusCode::BAD_GATEWAY.into_response();
                    }
                    if keyword == "invalid-json" {
                        return "not json".into_response();
                    }
                    if keyword == "failure" || uri.path().ends_with("/failure") {
                        return axum::Json(json!({"success":false,"errorMessage":"fixture denied"})).into_response();
                    }
                    let value = if keyword == "string-id" {
                        json!({"animes":[{"animeId":"quote\"slash\\?/#","animeTitle":"字符串 ID"},{"animeId":null,"animeTitle":"无效"}]})
                    } else if uri.path() == "/prefix/api/v2/search/anime" {
                        json!({"success":true,"animes":[{"animeId":123,"animeTitle":"测试作品","episodeCount":1}]})
                    } else if uri.path().starts_with("/prefix/api/v2/bangumi/") {
                        let id = if uri.path().ends_with("/string-id") {
                            json!("quote\"slash\\?/#")
                        } else {
                            json!(456)
                        };
                        json!({"bangumi":{"episodes":[{"episodeId":id,"episodeTitle":"第 1 集"},{"episodeId":{},"episodeTitle":"无效"}]}})
                    } else if uri.path().starts_with("/prefix/api/v2/comment/") {
                        json!({"comments":[{"p":"1.5,5,16711680,[bili]","m":"顶部弹幕"}]})
                    } else {
                        return StatusCode::NOT_FOUND.into_response();
                    };
                    axum::Json(value).into_response()
                }
            }
        }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        store
            .save_settings(&json!({"danmaku":{"baseUrl":format!("{address}{suffix}")}}))
            .unwrap();
        let service = DanmakuService::new(Arc::new(Sources::new(store.clone()).unwrap()));
        Self {
            service,
            store,
            address,
            calls,
            started,
            task,
            _folder: folder,
        }
    }
}

#[tokio::test]
async fn search_episodes_and_comments_preserve_prefix_and_api_suffix() {
    for suffix in ["/prefix/", "/prefix/api/v2/"] {
        let fixture = Fixture::new(suffix).await;
        let cancel = CancellationToken::new();
        let found = fixture
            .service
            .search("  测试 & 第二季  ", &cancel)
            .await
            .unwrap();
        assert_eq!(found[0]["id"], "123");
        assert_eq!(found[0]["title"], "测试作品");
        let episodes = fixture
            .service
            .episodes(found[0]["id"].as_str().unwrap(), &cancel)
            .await
            .unwrap();
        assert_eq!(episodes[0]["id"], "456");
        let comments = fixture
            .service
            .comments(episodes[0]["id"].as_str().unwrap(), &cancel)
            .await
            .unwrap();
        assert_eq!(
            comments,
            vec![json!({"time":1.5,"mode":1,"color":"#FF0000","text":"顶部弹幕"})]
        );
        let calls = fixture.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        let query: Vec<_> = url::form_urlencoded::parse(calls[0].query().unwrap().as_bytes())
            .into_owned()
            .collect();
        assert_eq!(query, [("keyword".to_owned(), "测试 & 第二季".to_owned())]);
        assert_eq!(calls[1].path(), "/prefix/api/v2/bangumi/123");
        assert_eq!(calls[2].query(), Some("format=json"));
    }
}

#[tokio::test]
async fn identifiers_are_single_segments_and_cannot_replace_query_or_path() {
    let fixture = Fixture::new("/prefix/api/v2?old=1#fragment").await;
    let cancel = CancellationToken::new();
    let found = fixture.service.search("string-id", &cancel).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["id"], "quote\"slash\\?/#");
    let episodes = fixture
        .service
        .episodes("string-id", &cancel)
        .await
        .unwrap();
    assert_eq!(episodes.len(), 1);
    assert_eq!(episodes[0]["id"], found[0]["id"]);
    fixture.calls.lock().unwrap().clear();
    for id in ["../escape?x=1#part", "%2F?/#"] {
        fixture.service.episodes(id, &cancel).await.unwrap();
        fixture.service.comments(id, &cancel).await.unwrap();
    }
    for id in ["", ".", ".."] {
        assert!(fixture.service.episodes(id, &cancel).await.is_err());
    }
    let calls = fixture.calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    for (index, uri) in calls.iter().enumerate() {
        assert_eq!(uri.path().split('/').count(), 6);
        assert!(uri.path().starts_with(if index % 2 == 0 {
            "/prefix/api/v2/bangumi/"
        } else {
            "/prefix/api/v2/comment/"
        }));
        assert!(
            uri.path().contains("%3F") && uri.path().contains("%23") && uri.path().contains("%2F")
        );
        assert_eq!(
            uri.query(),
            if index % 2 == 0 {
                None
            } else {
                Some("format=json")
            }
        );
    }
}

#[tokio::test]
async fn service_errors_and_malformed_responses_are_explicit() {
    let fixture = Fixture::new("/prefix").await;
    let cancel = CancellationToken::new();
    for keyword in ["failure", "http-error", "invalid-json"] {
        let error = fixture
            .service
            .search(keyword, &cancel)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(match keyword {
                "failure" => "fixture denied",
                "http-error" => "HTTP 502",
                _ => "有效 JSON",
            }),
            "{error}"
        );
    }
    assert!(
        fixture
            .service
            .episodes("failure", &cancel)
            .await
            .unwrap_err()
            .to_string()
            .contains("fixture denied")
    );
    assert!(
        fixture
            .service
            .comments("failure", &cancel)
            .await
            .unwrap_err()
            .to_string()
            .contains("fixture denied")
    );
    fixture
        .store
        .save_settings(&json!({"danmaku":{"baseUrl":""}}))
        .unwrap();
    assert!(
        fixture
            .service
            .search("test", &cancel)
            .await
            .unwrap_err()
            .to_string()
            .contains("填写")
    );
    fixture
        .store
        .save_settings(&json!({"danmaku":{"baseUrl":format!("file://{}/prefix", fixture.address)}}))
        .unwrap();
    assert!(
        fixture
            .service
            .search("test", &cancel)
            .await
            .unwrap_err()
            .to_string()
            .contains("HTTP")
    );
}

#[tokio::test]
async fn cancellation_stops_pending_requests_and_prevents_cancelled_requests() {
    let fixture = Fixture::new("/prefix").await;
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(
        fixture
            .service
            .search("test", &cancelled)
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    assert!(fixture.calls.lock().unwrap().is_empty());
    for keyword in ["slow", "slow-body"] {
        let cancel = CancellationToken::new();
        let request = fixture.service.search(keyword, &cancel);
        let stop = async {
            fixture.started.notified().await;
            cancel.cancel();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(request, stop)
        })
        .await
        .unwrap();
        assert!(result.unwrap_err().to_string().contains("取消"));
    }
}

#[tokio::test]
async fn oversized_stream_is_rejected_before_waiting_for_the_response_end() {
    let fixture = Fixture::new("/prefix").await;
    let cancel = CancellationToken::new();
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        fixture.service.search("oversized", &cancel),
    )
    .await
    .unwrap();
    assert!(result.unwrap_err().to_string().contains("20 MB"));
}
