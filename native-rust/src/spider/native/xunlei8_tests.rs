use super::*;
use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Method, Response, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use std::sync::Mutex as StdMutex;

const ED2K: &str = "ed2k://|file|Old%20Movie.mkv|123|0123456789abcdef0123456789abcdef|/";
const MAGNET: &str =
    "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=New%20Movie.mkv";
const TVBOX: &str = "tvbox://collection/video?id=7";

#[derive(Default)]
struct FixtureState {
    calls: StdMutex<Vec<(String, Method, HeaderMap)>>,
}
struct Fixture {
    base: String,
    state: Arc<FixtureState>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Fixture {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(FixtureState::default());
        let router = Router::new()
            .fallback(any(handle))
            .with_state(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            base,
            state,
            server,
        }
    }
    fn site(&self, mode: &str) -> Value {
        json!({"spiderClass":"com.github.catvod.spider.Xunlei8",
            "ext":format!("{}/{mode}/",self.base)})
    }
    fn adapter(&self, mode: &str) -> Xunlei8 {
        Xunlei8::new(&self.site(mode)).unwrap()
    }
    fn request<'a>(&self, mode: &str, cancel: &'a CancellationToken) -> Request<'a> {
        Request::new(&self.site(mode), 1.0, cancel).unwrap()
    }
    fn count(&self) -> usize {
        self.state.calls.lock().unwrap().len()
    }
}
fn thunder() -> String {
    format!(
        "thunder://{}",
        STANDARD.encode("AAhttps://media.invalid/archive.mkv?sig=a%2Fb+rawZZ")
    )
}
fn detail_html(extra: &str) -> String {
    format!(
        r#"<div class="ba330"><img src="https://cover.invalid/movie.jpg"></div>
        <div class="b586afc9"><h1>测试 电影</h1></div>
        <div class="bf8243b9"><ul>
        <li><a href="{ED2K}">旧页面名</a></li>
        <li><a href="{}">新页面名</a></li>
        <li><a href="{}">迅雷原标签</a></li>
        <li><a href="{TVBOX}">盒子原标签</a></li>
        <li><a href="https://other.invalid/watch.html">原类忽略HTTP下载页</a></li>
        <li><a href="">原类忽略空链接</a></li>{extra}</ul></div>"#,
        MAGNET.replace('&', "&amp;"),
        thunder()
    )
}
async fn handle(
    State(state): State<Arc<FixtureState>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    state
        .calls
        .lock()
        .unwrap()
        .push((uri.to_string(), method, headers));
    let mode = uri.path().split('/').nth(1).unwrap_or_default();
    match mode {
        "slow" => tokio::time::sleep(Duration::from_millis(500)).await,
        "redirect" => {
            return (
                StatusCode::FOUND,
                [("location", "https://foreign.invalid/private")],
            )
                .into_response();
        }
        "forbidden" => return (StatusCode::FORBIDDEN, "private error body").into_response(),
        "challenge" => {
            return "<title>Just a moment...</title><form id='challenge-form'></form>"
                .into_response();
        }
        "huge" => return "x".repeat(MAX_RESPONSE + 1).into_response(),
        "badutf8" => return Response::new(Body::from(vec![0xff])),
        _ => {}
    }
    if uri.path().ends_with("detail.html") {
        return detail_html(if mode == "badprotocol" {
            "<li><a href='javascript:alert(1)'>危险协议</a></li>"
        } else {
            ""
        })
        .into_response();
    }
    if uri.path().contains("/s/") {
        return "<div class='b59a2b64df1'><h2>搜索 结果</h2><a href='detail.html'><img src='https://cover.invalid/search.jpg'></a></div>".into_response();
    }
    let card = if mode == "crossid" {
        "<div class='bc3ba'><a title='跨域' href='https://foreign.invalid/detail.html'><img src='https://cover.invalid/a.jpg'></a></div>"
    } else {
        "<div class='bc3ba'><a title='分类电影' href='detail.html'><img src='https://cover.invalid/category.jpg'></a><span class='b9b4a'>更新 12</span></div>"
    };
    if mode == "many" {
        card.repeat(MAX_ITEMS + 1).into_response()
    } else {
        card.into_response()
    }
}

#[tokio::test]
async fn home_is_exact_static_catalogue_and_original_filters_without_http() {
    let fixture = Fixture::new().await;
    let cancel = CancellationToken::new();
    let adapter = fixture.adapter("normal");
    let mut request = fixture.request("normal", &cancel);
    let home = adapter
        .call("home", &json!({"filter":true}), &mut request)
        .await
        .unwrap();
    assert_eq!(
        home["class"],
        json!([{"type_id":"list","type_name":"电影"},{"type_id":"tv","type_name":"电视剧"}])
    );
    assert_eq!(
        home["filters"],
        serde_json::from_str::<Value>(FILTERS).unwrap()
    );
    assert_eq!(home["filters"]["tv"][0]["value"][1]["v"], "科 幻");
    assert_eq!(home["filters"]["list"][1]["value"][2]["v"], "中国 大陆");
    assert!(home.get("list").is_none());
    let home = adapter
        .call("home", &json!({"filter":false}), &mut request)
        .await
        .unwrap();
    assert!(home.get("filters").is_none());
    assert_eq!(fixture.count(), 0);
}

#[tokio::test]
async fn category_and_search_follow_exact_paths_selectors_headers_and_paging() {
    let fixture = Fixture::new().await;
    let cancel = CancellationToken::new();
    let adapter = fixture.adapter("normal");
    let mut request = fixture.request("normal", &cancel);
    let category = adapter
        .call(
            "category",
            &json!({"tid":"tv","pg":"2","extend":{"1":"科 幻","2":"2023","3":"美国","4":"rating"}}),
            &mut request,
        )
        .await
        .unwrap();
    assert_eq!(category["page"], "2");
    assert_eq!(category["pagecount"], i32::MAX);
    assert_eq!(category["total"], i32::MAX);
    assert_eq!(category["limit"], 1);
    assert_eq!(category["list"][0]["vod_id"], "detail.html");
    assert_eq!(category["list"][0]["vod_name"], "分类电影");
    assert_eq!(category["list"][0]["vod_remarks"], "更新 12");
    assert_eq!(
        category["list"][0]["vod_pic"],
        format!(
            "https://cover.invalid/category.jpg@Headers={}",
            json!({"User-Agent":UA})
        )
    );
    let search = adapter
        .call("search", &json!({"key":"测试 / 电影?#"}), &mut request)
        .await
        .unwrap();
    assert_eq!(search["list"][0]["vod_name"], "搜索 结果");
    assert_eq!(search["list"][0]["vod_remarks"], "");
    let calls = fixture.state.calls.lock().unwrap();
    let first = Url::parse(&format!("{}{}", fixture.base, calls[0].0)).unwrap();
    let decoded = decode_form(first.path()).unwrap();
    assert_eq!(decoded, "/normal/tv-科 幻-2023-美国-rating-2-30.html");
    assert!(calls[1].0.contains("/normal/s/"));
    assert!(calls[1].0.contains("%2F"));
    assert!(calls[1].0.contains("%3F%23.html"));
    for (_, method, headers) in calls.iter() {
        assert_eq!(*method, Method::GET);
        assert_eq!(headers["user-agent"], UA);
        assert_eq!(headers["referer"], format!("{}/normal/", fixture.base));
    }
}

#[tokio::test]
async fn detail_reverses_download_rows_and_preserves_ed2k_magnet_thunder_tvbox() {
    let fixture = Fixture::new().await;
    let cancel = CancellationToken::new();
    let adapter = fixture.adapter("normal");
    let mut request = fixture.request("normal", &cancel);
    let detail = adapter
        .call("detail", &json!({"ids":["detail.html"]}), &mut request)
        .await
        .unwrap();
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_id"], "detail.html");
    assert_eq!(vod["vod_name"], "测试 电影");
    assert_eq!(vod["vod_content"], "");
    assert_eq!(vod["vod_play_from"], "迅雷电影天堂");
    assert_eq!(
        vod["vod_play_url"],
        format!(
            "盒子原标签${TVBOX}#迅雷原标签${}#New Movie.mkv${MAGNET}#Old Movie.mkv${ED2K}",
            thunder()
        )
    );
    assert!(
        !vod["vod_play_url"]
            .as_str()
            .unwrap()
            .contains("other.invalid")
    );
}

#[tokio::test]
async fn player_preserves_dex_parse_branches_without_any_request_or_decoder_claim() {
    let fixture = Fixture::new().await;
    let cancel = CancellationToken::new();
    let adapter = fixture.adapter("normal");
    let mut request = fixture.request("normal", &cancel);
    request.remaining = 0;
    for (id, parse) in [
        (ED2K.to_owned(), 0),
        (TVBOX.to_owned(), 0),
        (thunder(), 0),
        (MAGNET.to_owned(), 1),
        ("https://media.invalid/movie.mp4?sig=a%2Fb+raw".into(), 1),
    ] {
        let result = adapter
            .call("player", &json!({"id":id}), &mut request)
            .await
            .unwrap();
        assert_eq!(result["url"], id);
        assert_eq!(result["parse"], parse);
        assert_eq!(result["playUrl"], "");
        assert!(result.get("decodeVerified").is_none());
        if parse == 0 {
            assert!(result.get("header").is_none());
        } else {
            assert_eq!(
                serde_json::from_str::<Value>(result["header"].as_str().unwrap()).unwrap(),
                json!({"User-Agent":UA})
            );
        }
    }
    assert_eq!(fixture.count(), 0);
}

#[tokio::test]
async fn unavailable_downloads_are_rejected_by_media_without_offload() {
    use crate::{catalogue::Catalogue, media::Media, sources::Sources, storage::Store};
    let fixture = Fixture::new().await;
    let folder = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(folder.path()).unwrap());
    store.write("sources",&json!([{"id":"test","enabled":true,"url":format!("{}/config",fixture.base),"raw":{"sites":[{"key":"xunlei","api":"csp_Xunlei8","ext":format!("{}/normal/",fixture.base)}]}}])).unwrap();
    store.write("parses",&json!([{"name":"must not offload","url":format!("{}/remote-parser?url=",fixture.base)}])).unwrap();
    let sources = Arc::new(Sources::new(store).unwrap());
    let key = s(&sources.sites().unwrap()[0], "key");
    let media = Media::new(Arc::new(Catalogue::new(sources))).unwrap();
    for id in [ED2K.to_owned(), TVBOX.to_owned()] {
        let raw = crate::spider::make_url(&key, "迅雷电影天堂", &id);
        let error = media
            .resolve(&raw, &json!({}), &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("native_protocol"),
            "{error:#}"
        );
    }
    assert_eq!(fixture.count(), 0);
}

#[tokio::test]
async fn unsafe_inputs_and_cross_origin_ids_fail_before_network() {
    let fixture = Fixture::new().await;
    let cancel = CancellationToken::new();
    let adapter = fixture.adapter("normal");
    let mut request = fixture.request("normal", &cancel);
    for params in [
        json!({"ids":["https://foreign.invalid/private"]}),
        json!({"ids":["https://user:pass@source.invalid/x"]}),
        json!({"ids":["../outside"]}),
        json!({"ids":[1]}),
        json!({"ids":["detail.html","second.html"]}),
    ] {
        assert!(
            adapter.call("detail", &params, &mut request).await.is_err(),
            "{params}"
        );
    }
    for id in [
        "file:///C:/private.mp4",
        "javascript:alert(1)",
        "ftp://user:pass@host/a",
        "https://user:pass@host/a.mp4",
        "tvbox://user:pass@host/x",
        "magnet://user:pass@host/x",
        "ed2k://|file|x|1|hash|/",
        "https://host/a\n.mp4",
        "thunder://AAAA",
    ] {
        assert!(
            adapter
                .call("player", &json!({"id":id}), &mut request)
                .await
                .is_err(),
            "{id}"
        );
    }
    for params in [
        json!({"tid":"../escape"}),
        json!({"tid":"list","extend":{"9":"x"}}),
        json!({"tid":"list","extend":{"1":"../x"}}),
        json!({"tid":"list","pg":0}),
        json!({"tid":"list","pg":100001}),
    ] {
        assert!(
            adapter
                .call("category", &params, &mut request)
                .await
                .is_err(),
            "{params}"
        );
    }
    assert!(
        adapter
            .call("search", &json!({"key":"test","pg":2}), &mut request)
            .await
            .is_err()
    );
    assert!(
        adapter
            .call("search", &json!({"key":"x".repeat(257)}), &mut request)
            .await
            .is_err()
    );
    assert_eq!(fixture.count(), 0);
}

#[tokio::test]
async fn budgets_cancellation_timeout_and_upstream_failures_are_explicit() {
    let fixture = Fixture::new().await;
    let cancel = CancellationToken::new();
    for mode in [
        "crossid",
        "many",
        "huge",
        "badutf8",
        "challenge",
        "forbidden",
        "redirect",
    ] {
        let adapter = fixture.adapter(mode);
        let mut request = fixture.request(mode, &cancel);
        assert!(
            adapter
                .call("category", &json!({"tid":"list"}), &mut request)
                .await
                .is_err(),
            "{mode}"
        );
    }
    let adapter = fixture.adapter("badprotocol");
    let mut request = fixture.request("badprotocol", &cancel);
    assert!(
        adapter
            .call("detail", &json!({"ids":["detail.html"]}), &mut request)
            .await
            .is_err()
    );
    let adapter = fixture.adapter("normal");
    let mut request = fixture.request("normal", &cancel);
    request.remaining = 0;
    let before = fixture.count();
    assert!(
        adapter
            .call("category", &json!({"tid":"list"}), &mut request)
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
    assert_eq!(fixture.count(), before);
    cancel.cancel();
    assert!(
        adapter
            .call("home", &json!({}), &mut request)
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    assert!(
        adapter
            .call("player", &json!({"id":MAGNET}), &mut request)
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    let cancel = CancellationToken::new();
    let adapter = fixture.adapter("slow");
    let mut request = fixture.request("slow", &cancel);
    request.timeout = 0.02;
    assert!(
        adapter
            .call("category", &json!({"tid":"list"}), &mut request)
            .await
            .is_err()
    );
    let cancel = CancellationToken::new();
    let mut request = fixture.request("slow", &cancel);
    let abort = cancel.clone();
    let cancellation = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        abort.cancel()
    });
    assert!(
        adapter
            .call("category", &json!({"tid":"list"}), &mut request)
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    cancellation.await.unwrap();
}

#[test]
fn root_and_download_envelopes_are_validated_without_invented_defaults() {
    for site in [
        json!({}),
        json!({"ext":""}),
        json!({"ext":{}}),
        json!({"ext":"file:///C:/source"}),
        json!({"ext":"https://u:p@host/"}),
        json!({"ext":" https://source.invalid"}),
        json!({"native":{"baseUrl":12}}),
    ] {
        assert!(Xunlei8::new(&site).is_err(), "{site}");
    }
    assert_eq!(
        configured_root(&json!({"ext":"https://source.invalid/catalogue"})).unwrap(),
        "https://source.invalid/catalogue/"
    );
    assert_eq!(
        configured_root(
            &json!({"ext":"https://old.invalid/","native":{"baseUrl":"https://new.invalid/"}})
        )
        .unwrap(),
        "https://new.invalid/"
    );
    let unsafe_thunder = format!(
        "thunder://{}",
        STANDARD.encode("AAfile:///C:/private.mp4ZZ")
    );
    assert!(playback_address(&unsafe_thunder, 0).is_err());
    assert!(decode_form("bad%GG").is_err());
    assert!(decode_form("%FF").is_err());
}
