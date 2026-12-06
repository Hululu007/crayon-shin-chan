use axum::{
    Router,
    body::Body,
    http::{HeaderMap, StatusCode, Uri},
    response::IntoResponse,
    routing::get,
};
use crayon_core::{model::s, sources::Sources, storage::Store, websites::tuxiaobei};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

// Independent semantic fixtures for the public site and this fixed protocol source:
// https://github.com/2hacc/TVBox/blob/5a11d843b6f8990b7f9b1a0d538d3382a1f8e97e/drpy/%E5%85%94%E5%B0%8F%E8%B4%9D.js
// Git blob SHA-1: 905d9635a528678e87d504c34fcf7fe1fbda7122.
// The official API on 2026-12-05 used anonymous (JSON); wrapping, status=0,
// data.items and no total; search redirected /search/index?key=... to /search/... .
// These fixtures do not execute that rule or establish live Rust playback success.
const PAGE_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Clone)]
struct Call {
    uri: String,
    headers: HeaderMap,
}

struct Fixture {
    address: String,
    sources: Sources,
    site: Value,
    calls: Arc<Mutex<Vec<Call>>>,
    task: tokio::task::JoinHandle<()>,
    _folder: tempfile::TempDir,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn card(id: &str, name: &str) -> String {
    format!(
        r#"<div class="items"><a href="{id}"><mip-img src="/cover.jpg"></mip-img><p class="text">{name}</p><span class="time">02:03</span><span class="all">03:04</span></a></div>"#
    )
}

fn redirect(target: &str) -> axum::response::Response {
    (StatusCode::FOUND, [("Location", target)]).into_response()
}

impl Fixture {
    async fn new() -> Self {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().fallback(get({
            let calls = calls.clone();
            move |uri: Uri, headers: HeaderMap| {
                let calls = calls.clone();
                async move {
                    calls.lock().unwrap().push(Call {
                        uri: uri.to_string(),
                        headers: headers.clone(),
                    });
                    let base = format!("http://{}", headers["host"].to_str().unwrap());
                    let cdn = base.replacen("127.0.0.1", "localhost", 1);
                    let path = uri.path();
                    if path == "/list/mip-data" {
                        let query: HashMap<_, _> = url::form_urlencoded::parse(
                            uri.query().unwrap_or("").as_bytes(),
                        )
                        .into_owned()
                        .collect();
                        assert_eq!(query.len(), 3);
                        assert_eq!(query["callback"], "");
                        let page = query["page"].as_str();
                        return match query["typeId"].as_str() {
                            "2" => {
                                let items = if page == "1" {
                                    json!([
                                        {"video_id":1,"name":"雪 & 兔","image":"/cover.jpg","duration_string":"02:03"},
                                        {"video_id":1,"name":"重复","image":"/cover.jpg"},
                                        {"video_id":"../escape","name":"拒绝路径"}
                                    ])
                                } else {
                                    json!([])
                                };
                                (
                                    [("Content-Type", "application/javascript; charset=utf-8")],
                                    format!("({});", json!({"status":0,"data":{"items":items}})),
                                )
                                    .into_response()
                            }
                            "3" => "callback({\"status\":0,\"data\":{\"items\":[]}});"
                                .into_response(),
                            "4" => axum::Json(json!({"status":1,"data":{"items":[]}}))
                                .into_response(),
                            "25" if page == "1" => vec![b'x'; PAGE_LIMIT + 1].into_response(),
                            "25" if page == "2" => {
                                let chunks = stream::iter([
                                    Ok::<_, std::convert::Infallible>(vec![b'x'; PAGE_LIMIT]),
                                    Ok(vec![b'x'; 1]),
                                ]);
                                Body::from_stream(chunks).into_response()
                            }
                            "25" if page == "3" => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                            "25" if page == "4" => {
                                let first = stream::iter([Ok::<_, std::convert::Infallible>(
                                    "({\"status\":0,\"data\":{\"items\":[",
                                )]);
                                let rest = stream::once(async {
                                    tokio::time::sleep(Duration::from_secs(10)).await;
                                    Ok::<_, std::convert::Infallible>("]}});")
                                });
                                Body::from_stream(first.chain(rest)).into_response()
                            }
                            _ => axum::Json(json!({"status":0,"data":{}})).into_response(),
                        };
                    }
                    if path == "/search/index" {
                        let query: HashMap<_, _> = url::form_urlencoded::parse(
                            uri.query().unwrap_or("").as_bytes(),
                        )
                        .into_owned()
                        .collect();
                        assert_eq!(query.len(), 1);
                        return match query["key"].as_str() {
                            "空" => "<div class=list-con></div>".into_response(),
                            "维护" => "<html><title>维护中</title></html>".into_response(),
                            "脚本" => r#"<script src="/trap.js"></script><script>fetch('/parser')</script>"#.into_response(),
                            "雪 & 兔" => redirect("/search/results"),
                            other => panic!("unexpected keyword: {other}"),
                        };
                    }
                    if path == "/play/7" {
                        return redirect(&format!("{cdn}/escape"));
                    }
                    if path.starts_with("/media/") {
                        assert_eq!(headers["range"], "bytes=0-4095");
                        return match path {
                            "/media/redirect.mp4" => redirect(&format!("{cdn}/media/good.mp4")),
                            "/media/html.mp4" => (
                                [("Content-Type", "video/mp4")],
                                "<html><title>not media</title></html>",
                            )
                                .into_response(),
                            "/media/error.mp4" => StatusCode::FORBIDDEN.into_response(),
                            "/media/slow.mp4" => {
                                let first = stream::iter([Ok::<_, std::convert::Infallible>(
                                    vec![0, 0, 0, 32, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm'],
                                )]);
                                let rest = stream::once(async {
                                    tokio::time::sleep(Duration::from_secs(10)).await;
                                    Ok::<_, std::convert::Infallible>(vec![0; 4096])
                                });
                                (
                                    [("Content-Type", "video/mp4")],
                                    Body::from_stream(first.chain(rest)),
                                )
                                    .into_response()
                            }
                            _ => {
                                let mut bytes = vec![
                                    0, 0, 0, 32, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm',
                                ];
                                bytes.resize(4096, 0);
                                (
                                    StatusCode::PARTIAL_CONTENT,
                                    [("Content-Type", "video/mp4")],
                                    bytes,
                                )
                                    .into_response()
                            }
                        };
                    }
                    let body = match path {
                        "/" => format!(
                            r#"<html><div class="pic-list list-box">{}</div><script src="/trap.js"></script></html>"#,
                            card("/play/1", "雪 &amp; 兔")
                        ),
                        "/search/results" => format!(
                            r#"<div class="list-con">{}{}{}{}</div><script>fetch('/parser')</script>"#,
                            card("/play/1", "雪 &amp; 兔"),
                            card("/play/1", "重复"),
                            card("https://foreign.invalid/play/9", "外链"),
                            card("/play/1?parser=remote", "附加参数")
                        ),
                        path if path.starts_with("/play/") => {
                            let id = path.trim_start_matches("/play/");
                            let media = match id {
                                "2" => "javascript:fetch('/parser')".to_owned(),
                                "4" => format!("{cdn}/media/html.mp4"),
                                "5" => format!("http://credential@{}/media/good.mp4", headers["host"].to_str().unwrap()),
                                "6" => format!("{base}/media/redirect.mp4"),
                                "8" => format!("{cdn}/media/error.mp4"),
                                "9" => format!("{cdn}/media/slow.mp4"),
                                "10" => "file:///C:/unexpected.mp4".to_owned(),
                                _ => format!("{cdn}/media/good.mp4?token=A%2FB%2B&amp;x=1"),
                            };
                            if id == "3" {
                                "<html><h1>没有播放属性</h1><script>document.write('video')</script></html>".to_owned()
                            } else {
                                format!(r#"<html><h1>雪 &amp; 兔</h1><meta name="description" content="测试简介"><mip-search-video id="videoWrap" video-src="{media}" poster="/poster.jpg"></mip-search-video><script src="/trap.js"></script></html>"#)
                            }
                        }
                        _ => return StatusCode::NOT_FOUND.into_response(),
                    };
                    ([("Content-Type", "text/html; charset=utf-8")], body).into_response()
                }
            }
        }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        store
            .write(
                "sources",
                &json!([{"id":"subscription","raw":{"headers":[{"host":"*","header":{"Cookie":"subscription-secret","Authorization":"subscription-secret","X-Private":"subscription-secret"}}]}}]),
            )
            .unwrap();
        let sources = Sources::new(store).unwrap();
        let site = json!({
            "key":"tuxiaobei", "name":"兔小贝", "api":format!("{address}/"),
            "type":4,"timeout":2,
            "header":{"Cookie":"site-secret","Authorization":"site-secret", "Proxy-Authorization":"site-secret","X-Private":"site-secret","User-Agent":"private-agent","Referer":"https://private.invalid/"}
        });
        Self {
            address,
            sources,
            site,
            calls,
            task,
            _folder: folder,
        }
    }

    async fn request(&self, query: Value) -> anyhow::Result<Value> {
        tuxiaobei::request(&self.sources, &self.site, &query, &CancellationToken::new()).await
    }

    async fn resolve(&self, id: &str) -> anyhow::Result<Value> {
        tuxiaobei::resolve(
            &self.sources,
            &self.site,
            &format!("{}/play/{id}", self.address),
            &CancellationToken::new(),
        )
        .await
    }
}

#[tokio::test]
async fn categories_homepage_and_anonymous_json_are_native() {
    let f = Fixture::new().await;
    let classes = f.request(json!({"ac":"list"})).await.unwrap();
    let pairs: Vec<_> = classes["class"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| (s(v, "type_id"), s(v, "type_name")))
        .collect();
    assert_eq!(
        pairs,
        [("2", "儿歌"), ("3", "故事"), ("4", "国学"), ("25", "启蒙")]
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
    );
    assert!(f.calls.lock().unwrap().is_empty());
    let home = f.request(json!({"ac":"detail"})).await.unwrap();
    assert_eq!(home["list"][0]["vod_remarks"], "03:04");
    let first = f.request(json!({"t":"2","pg":1})).await.unwrap();
    assert_eq!(first["list"].as_array().unwrap().len(), 1);
    assert_eq!(first["list"][0]["vod_id"], format!("{}/play/1", f.address));
    assert_eq!(first["list"][0]["vod_name"], "雪 & 兔");
    assert_eq!(
        first["list"][0]["vod_pic"],
        format!("{}/cover.jpg", f.address)
    );
    assert_eq!(first["list"][0]["vod_remarks"], "02:03");
    assert_eq!(first["pagecount"], 2);
    let end = f.request(json!({"t":2,"pg":"2"})).await.unwrap();
    assert!(end["list"].as_array().unwrap().is_empty());
    assert_eq!(end["page"], 2);
    assert_eq!(end["pagecount"], 2);
}

#[tokio::test]
async fn search_encodes_keywords_follows_same_origin_redirect_and_preserves_empty_results() {
    let f = Fixture::new().await;
    let result = f.request(json!({"wd":"雪 & 兔"})).await.unwrap();
    assert_eq!(result["list"].as_array().unwrap().len(), 1);
    assert_eq!(result["list"][0]["vod_name"], "雪 & 兔");
    assert_eq!(result["list"][0]["vod_remarks"], "02:03");
    assert!(
        f.request(json!({"wd":"空"})).await.unwrap()["list"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        f.request(json!({"wd":"雪 & 兔","pg":2})).await.unwrap()["list"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(f.request(json!({"wd":"维护"})).await.is_err());
    assert!(f.request(json!({"wd":"脚本"})).await.is_err());
    let calls = f.calls.lock().unwrap();
    assert!(calls.iter().any(|c| c.uri == "/search/results"));
    assert!(
        !calls
            .iter()
            .any(|c| c.uri.contains("trap.js") || c.uri.contains("parser"))
    );
}

#[tokio::test]
async fn detail_and_playback_use_one_play_page_and_signature_verified_media() {
    let f = Fixture::new().await;
    let result = f.request(json!({"ids":"1"})).await.unwrap();
    let detail = &result["list"][0];
    assert_eq!(detail["vod_name"], "雪 & 兔");
    assert_eq!(detail["vod_content"], "测试简介");
    assert_eq!(detail["vod_pic"], format!("{}/poster.jpg", f.address));
    let lines =
        crayon_core::cms::parse_lines(&s(detail, "vod_play_from"), &s(detail, "vod_play_url"), "");
    assert_eq!(lines.len(), 1);
    assert_eq!(
        lines[0]["episodes"][0]["url"],
        format!("{}/play/1", f.address)
    );
    let result = f.resolve("1").await.unwrap();
    assert_eq!(result["probe"]["kind"], "mp4");
    assert_eq!(result["probe"]["confidence"], "signature");
    assert!(s(&result, "url").ends_with("/media/good.mp4?token=A%2FB%2B&x=1"));
    let header = result["header"].as_object().unwrap();
    assert_eq!(header.len(), 2);
    assert!(header.contains_key("User-Agent"));
    assert_eq!(header["Referer"], format!("{}/", f.address));
    let redirected = f.resolve("6").await.unwrap();
    assert!(s(&redirected, "url").contains("localhost"));
    for call in f.calls.lock().unwrap().iter() {
        for key in [
            "cookie",
            "authorization",
            "proxy-authorization",
            "x-private",
        ] {
            assert!(!call.headers.contains_key(key), "leaked header: {key}");
        }
        assert!(
            call.headers["user-agent"]
                .to_str()
                .unwrap()
                .contains("iPhone")
        );
        assert_eq!(call.headers["referer"], format!("{}/", f.address));
        assert!(!call.uri.contains("trap.js") && !call.uri.contains("parser"));
    }
}

#[tokio::test]
async fn malformed_payloads_missing_attributes_and_non_media_are_explicit_errors() {
    let f = Fixture::new().await;
    for query in [json!({"t":"3"}), json!({"t":"4"}), json!({"t":"25","pg":5})] {
        assert!(f.request(query).await.is_err());
    }
    for id in ["2", "3", "4", "5", "8", "10"] {
        assert!(f.resolve(id).await.is_err(), "unexpected playable ID {id}");
    }
    assert!(f.request(json!({"ids":"3"})).await.is_err());
    assert!(
        !f.calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.uri.contains("parser"))
    );
}

#[tokio::test]
async fn route_validation_rejects_arbitrary_origins_credentials_query_and_invalid_input() {
    let f = Fixture::new().await;
    for query in [
        json!({"ids":"https://foreign.invalid/play/1"}),
        json!({"ids":format!("http://user@{}/play/1", f.address.trim_start_matches("http://"))}),
        json!({"ids":"/play/1?parser=1"}),
        json!({"ids":"/play/1#fragment"}),
        json!({"ids":"../../escape"}),
        json!({"t":"../../escape"}),
        json!({"t":"99"}),
        json!({"pg":0}),
        json!({"pg":-1}),
        json!({"pg":1.5}),
        json!({"pg":100001}),
        json!({"wd":"x".repeat(257)}),
        json!({"wd":{"url":"https://foreign.invalid/"}}),
    ] {
        assert!(f.request(query.clone()).await.is_err(), "accepted {query}");
    }
    for address in [
        "https://foreign.invalid/play/1",
        "javascript:alert(1)",
        "/play/1?x=1",
        "/play/1#x",
    ] {
        assert!(
            tuxiaobei::resolve(&f.sources, &f.site, address, &CancellationToken::new())
                .await
                .is_err()
        );
    }
    assert!(f.calls.lock().unwrap().is_empty());
    assert!(f.resolve("7").await.is_err());
    assert!(!f.calls.lock().unwrap().iter().any(|c| c.uri == "/escape"));
}

#[tokio::test]
async fn body_limits_http_status_timeout_and_cancellation_are_bounded() {
    let mut f = Fixture::new().await;
    for page in [1, 2] {
        let error = f.request(json!({"t":"25","pg":page})).await.unwrap_err();
        assert!(format!("{error:#}").contains("字节上限"));
    }
    assert!(
        format!(
            "{:#}",
            f.request(json!({"t":"25","pg":3})).await.unwrap_err()
        )
        .contains("503")
    );
    let cancel = CancellationToken::new();
    cancel.cancel();
    let before = f.calls.lock().unwrap().len();
    assert!(
        tuxiaobei::request(&f.sources, &f.site, &json!({"t":"2"}), &cancel)
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    assert!(
        tuxiaobei::resolve(&f.sources, &f.site, "/play/1", &cancel)
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    assert_eq!(f.calls.lock().unwrap().len(), before);
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let query = json!({"t":"25","pg":4});
    let operation = tuxiaobei::request(&f.sources, &f.site, &query, &cancel);
    let cancel_later = async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        trigger.cancel();
    };
    let (result, ()) = tokio::join!(operation, cancel_later);
    assert!(result.unwrap_err().to_string().contains("取消"));
    f.site["timeout"] = json!(1);
    let start = Instant::now();
    assert!(f.resolve("9").await.is_err());
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[tokio::test]
#[ignore = "Explicit public-network diagnostic; run only when requested"]
async fn live_tuxiaobei_public_flow() -> anyhow::Result<()> {
    use anyhow::{anyhow, ensure};
    use crayon_core::{cms, media_probe::SAMPLE_LIMIT, websites};
    use url::Url;

    fn stage_error(stage: &str, error: anyhow::Error) -> anyhow::Error {
        let timeout = error.chain().any(|cause| {
            cause
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_timeout)
                || cause
                    .downcast_ref::<tokio::time::error::Elapsed>()
                    .is_some()
        });
        // Upstream errors may carry signed media queries; retain the failing
        // stage and error class without printing the original error chain.
        anyhow!(
            "兔小贝公网诊断{stage}阶段失败：{}",
            if timeout {
                "请求超时"
            } else {
                "网络或协议错误"
            }
        )
    }

    let operation = async {
        let folder = tempfile::tempdir().map_err(|_| anyhow!("兔小贝公网诊断初始化阶段失败"))?;
        let store = Arc::new(
            Store::open(folder.path()).map_err(|_| anyhow!("兔小贝公网诊断隔离存储初始化失败"))?,
        );
        let sources =
            Sources::new(store).map_err(|_| anyhow!("兔小贝公网诊断 HTTP 客户端初始化失败"))?;
        let site = json!({
            "key":"tuxiaobei-public-live", "name":"兔小贝公网诊断", "type":4,
            "api":"https://www.tuxiaobei.com/", "timeout":20
        });
        let root =
            Url::parse("https://www.tuxiaobei.com/").expect("constant Tuxiaobei public origin");
        let cancel = CancellationToken::new();
        ensure!(
            SAMPLE_LIMIT == 4096,
            "兔小贝公网诊断媒体样本预算必须为 4 KiB"
        );

        let classes = websites::request(&sources, &site, &json!({"ac":"list"}), &cancel)
            .await
            .map_err(|error| stage_error("分类", error))?;
        let classes = classes["class"]
            .as_array()
            .ok_or_else(|| anyhow!("兔小贝公网诊断分类阶段缺少 class 数组"))?;
        ensure!(classes.len() == 4, "兔小贝公网诊断分类阶段未取得四个分类");
        for expected in ["2", "3", "4", "25"] {
            ensure!(
                classes.iter().any(|class| s(class, "type_id") == expected),
                "兔小贝公网诊断分类阶段分类编号不完整"
            );
        }
        println!("live_tuxiaobei stage=classes categories={}", classes.len());

        let page = websites::request(
            &sources,
            &site,
            &json!({"ac":"detail","t":"2","pg":1}),
            &cancel,
        )
        .await
        .map_err(|error| stage_error("列表", error))?;
        let list = page["list"]
            .as_array()
            .filter(|items| !items.is_empty())
            .ok_or_else(|| anyhow!("兔小贝公网诊断列表阶段第一页没有作品"))?;
        println!("live_tuxiaobei stage=list items={}", list.len());
        let id = s(&list[0], "vod_id");
        let decimal = |value: &str| {
            !value.is_empty()
                && value.len() <= 20
                && value.bytes().all(|value| value.is_ascii_digit())
                && value.bytes().any(|value| value != b'0')
        };
        let address = if decimal(&id) {
            root.join(&format!("play/{id}"))
        } else {
            root.join(&id)
        }
        .map_err(|_| anyhow!("兔小贝公网诊断列表阶段作品地址格式无效"))?;
        ensure!(
            address.origin() == root.origin()
                && address.username().is_empty()
                && address.password().is_none()
                && address.query().is_none()
                && address.fragment().is_none()
                && address.path().strip_prefix("/play/").is_some_and(decimal),
            "兔小贝公网诊断列表阶段未取得严格同源播放页"
        );

        let payload = websites::request(
            &sources,
            &site,
            &json!({"ac":"detail","ids":address.as_str()}),
            &cancel,
        )
        .await
        .map_err(|error| stage_error("详情", error))?;
        let detail = payload["list"]
            .as_array()
            .and_then(|items| items.first())
            .ok_or_else(|| anyhow!("兔小贝公网诊断详情阶段没有作品详情"))?;
        ensure!(
            s(detail, "vod_id") == address.as_str() && !s(detail, "vod_name").trim().is_empty(),
            "兔小贝公网诊断详情阶段作品身份或名称无效"
        );
        let lines = cms::parse_lines(&s(detail, "vod_play_from"), &s(detail, "vod_play_url"), "");
        ensure!(lines.len() == 1, "兔小贝公网诊断详情阶段未取得单视频线路");
        let episode = lines[0]["episodes"]
            .as_array()
            .filter(|episodes| episodes.len() == 1)
            .and_then(|episodes| episodes.first())
            .ok_or_else(|| anyhow!("兔小贝公网诊断详情阶段未取得唯一播放项"))?;
        ensure!(
            s(episode, "url") == address.as_str(),
            "兔小贝公网诊断详情阶段播放项与选定作品不一致"
        );

        let media = websites::resolve(&sources, &site, address.as_str(), &cancel)
            .await
            .map_err(|error| stage_error("媒体签名", error))?;
        let media_url = Url::parse(&s(&media, "url"))
            .map_err(|_| anyhow!("兔小贝公网诊断媒体阶段没有 HTTP 媒体地址"))?;
        ensure!(
            matches!(media_url.scheme(), "http" | "https")
                && media_url.username().is_empty()
                && media_url.password().is_none(),
            "兔小贝公网诊断媒体阶段地址协议或凭据无效"
        );
        let kind = s(&media["probe"], "kind");
        ensure!(
            media["probe"]["confidence"] == "signature"
                && matches!(
                    kind.as_str(),
                    "mp4" | "hls" | "dash" | "ts" | "flv" | "webm" | "mkv" | "audio"
                )
                && media["probe"]["decodeVerified"] == false,
            "兔小贝公网诊断媒体阶段未取得有效签名证据"
        );
        println!("live_tuxiaobei stage=media kind={kind} sampleBudget=4096 decodeVerified=false");
        Ok::<_, anyhow::Error>(())
    };
    tokio::time::timeout(Duration::from_secs(60), operation)
        .await
        .map_err(|_| anyhow!("兔小贝公网诊断整体超过 60 秒；公网闭环失败"))?
}
