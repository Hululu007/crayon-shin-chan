use super::*;
use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Method, Response, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use std::sync::Mutex;

const MAGNET: &str = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Movie.mkv";
const ED2K: &str = "ed2k://|file|Movie.mkv|123|0123456789abcdef0123456789abcdef|/";
#[derive(Default)]
struct StateData {
    calls: Mutex<Vec<(String, HeaderMap)>>,
}
struct Fixture {
    base: String,
    state: Arc<StateData>,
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
        let state = Arc::new(StateData::default());
        let app = Router::new()
            .fallback(any(handle))
            .with_state(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            base,
            state,
            server,
        }
    }
    fn site(&self, mode: &str) -> Value {
        json!({"native":{"baseUrl":format!("{}/{mode}/",self.base),"searchBaseUrl":format!("{}/{mode}/bing/",self.base)}})
    }
    fn request<'a>(&self, mode: &str, cancel: &'a CancellationToken) -> Request<'a> {
        Request::new(&self.site(mode), 1.0, cancel).unwrap()
    }
    fn count(&self) -> usize {
        self.state.calls.lock().unwrap().len()
    }
}
async fn handle(
    State(state): State<Arc<StateData>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    assert_eq!(method, Method::GET);
    state.calls.lock().unwrap().push((uri.to_string(), headers));
    let mode = uri.path().split('/').nth(1).unwrap_or_default();
    match mode {
        "slow" => tokio::time::sleep(Duration::from_millis(300)).await,
        "huge" => return "x".repeat(MAX_RESPONSE + 1).into_response(),
        "redirect" => {
            return (
                StatusCode::FOUND,
                [("location", "https://foreign.invalid/private")],
            )
                .into_response();
        }
        "badutf8" => return Response::new(Body::from(vec![0xff])),
        _ => {}
    }
    if uri.path().contains("/bing/") {
        return "<ol id='b_results'><li><a href='movies/a/'>found</a></li><li><a href='https://foreign.invalid/movies/x/'>foreign</a></li></ol>".into_response();
    }
    if uri.path().contains("/movies/a/") {
        let row = "<li><a title='Old' href='resource/old/'>old</a></li><li><a title='New' href='resource/new/'>new</a></li>";
        return format!("<div class='content'><div class='cover'><img src='cover.jpg' alt='Movie'></div></div><ul class='seeds'>{}</ul><ul class='seeds'><li><a title='Second group' href='resource/http/'>http</a></li></ul>",if mode=="many" { row.repeat(MAX_ITEMS) } else { row.to_owned() }).into_response();
    }
    if uri.path().contains("/resource/") {
        let target = if uri.path().contains("old") {
            ED2K
        } else if uri.path().contains("http") {
            "https://foreign.invalid/page"
        } else {
            MAGNET
        };
        return format!(
            "<div class='content'><p class='link-start'><a href='{}'>go</a></p></div>",
            target.replace('&', "&amp;")
        )
        .into_response();
    }
    let href = if mode == "cross" {
        "https://foreign.invalid/movies/a/"
    } else {
        "movies/a/"
    };
    format!("<div class='content'><div class='cover'><a title='Movie' href='{href}'><img src='cover.jpg'></a><ul><li>评分: <a>9.1</a></li></ul></div></div>").into_response()
}
#[tokio::test]
async fn exact_catalogue_folders_resources_and_detail_branches() {
    let f = Fixture::new().await;
    let c = CancellationToken::new();
    let a = SeedHub::new(&f.site("ok")).unwrap();
    let mut r = f.request("ok", &c);
    let home = a
        .call("home", &json!({"filter":true}), &mut r)
        .await
        .unwrap();
    assert_eq!(
        home["class"],
        json!([{"type_id":"1","type_name":"电影","type_flag":"2"},{"type_id":"3","type_name":"电视剧","type_flag":"2"},{"type_id":"2","type_name":"动漫","type_flag":"2"}])
    );
    assert_eq!(home["filters"], json!({}));
    assert_eq!(f.count(), 0);
    let category = a
        .call("category", &json!({"tid":"3","pg":"2"}), &mut r)
        .await
        .unwrap();
    assert_eq!(category["page"], "2");
    assert_eq!(category["pagecount"], i32::MAX);
    assert_eq!(category["list"][0]["vod_tag"], "folder");
    assert_eq!(category["list"][0]["vod_remarks"], "9.1");
    let resources = a
        .call("category", &json!({"tid":"movies/a/"}), &mut r)
        .await
        .unwrap();
    assert_eq!(resources["list"].as_array().unwrap().len(), 3);
    assert_eq!(resources["list"][0]["vod_name"], "New");
    assert_eq!(resources["list"][1]["vod_name"], "Old");
    assert_eq!(resources["list"][2]["vod_name"], "Second group");
    assert_eq!(resources["list"][0]["vod_pic"], "");
    for (i, target) in [(0, MAGNET), (1, ED2K)] {
        let detail = a
            .call(
                "detail",
                &json!({"ids":[resources["list"][i]["vod_id"]]}),
                &mut r,
            )
            .await
            .unwrap();
        assert_eq!(
            detail["list"][0]["vod_play_url"],
            format!("立即播放${target}")
        );
        assert_eq!(detail["list"][0]["vod_play_from"], "magnet");
    }
    let detail = a
        .call(
            "detail",
            &json!({"ids":[resources["list"][2]["vod_id"]]}),
            &mut r,
        )
        .await
        .unwrap();
    assert_eq!(
        detail["list"][0]["vod_play_url"],
        format!("立即播放${}/ok/resource/http/", f.base)
    );
    assert_eq!(detail["list"][0]["vod_play_from"], "SeedHub");
    let calls = f.state.calls.lock().unwrap();
    assert_eq!(calls[0].0, "/ok/categories/3/movies/?page=2");
    for (_, h) in calls.iter() {
        assert_eq!(h["user-agent"], UA);
        assert_eq!(h["referer"], format!("{}/ok/", f.base));
    }
}
#[tokio::test]
async fn bing_is_exact_search_protocol_and_only_expands_same_source_results() {
    let f = Fixture::new().await;
    let c = CancellationToken::new();
    let a = SeedHub::new(&f.site("ok")).unwrap();
    let mut r = f.request("ok", &c);
    let result = a
        .call("search", &json!({"key":"电影 & test"}), &mut r)
        .await
        .unwrap();
    assert_eq!(result["list"][0]["vod_name"], "Movie New");
    assert_eq!(result["list"][0]["vod_remarks"], "SeedHub");
    assert_eq!(f.count(), 2);
    let calls = f.state.calls.lock().unwrap();
    let url = Url::parse(&format!("{}{}", f.base, calls[0].0)).unwrap();
    assert_eq!(
        url.query_pairs().find(|(k, _)| k == "q").unwrap().1,
        "site:www.seedhub.cc/movies/ 电影 & test"
    );
    assert_eq!(calls[0].1["referer"], format!("{}/ok/bing/", f.base));
}
#[tokio::test]
async fn player_preserves_protocol_identity_and_exact_mobile_header_flags() {
    let f = Fixture::new().await;
    let c = CancellationToken::new();
    let a = SeedHub::new(&f.site("ok")).unwrap();
    let mut r = f.request("ok", &c);
    for (id, parse) in [
        (MAGNET, 1),
        (ED2K, 0),
        ("tvbox://collection/id", 0),
        ("https://media.invalid/file.mp4", 1),
    ] {
        let p = a.call("player", &json!({"id":id}), &mut r).await.unwrap();
        assert_eq!(p["url"], id);
        assert_eq!(p["parse"], parse);
        assert_eq!(p["playUrl"], "");
        if parse == 1 {
            assert_eq!(
                serde_json::from_str::<Value>(p["header"].as_str().unwrap()).unwrap(),
                json!({"User-Agent":PLAYER_UA})
            );
        } else {
            assert!(p.get("header").is_none());
        }
    }
    assert_eq!(f.count(), 0);
}
#[tokio::test]
async fn budgets_unsafe_inputs_cancellation_and_timeout_are_explicit() {
    let f = Fixture::new().await;
    let c = CancellationToken::new();
    let a = SeedHub::new(&f.site("ok")).unwrap();
    let mut r = f.request("ok", &c);
    for (method, p) in [
        ("category", json!({"tid":"movies/a/","pg":2})),
        ("category", json!({"tid":"../outside"})),
        (
            "detail",
            json!({"ids":["x$$$https://cover.invalid/a$$$https://foreign.invalid/a"]}),
        ),
        ("detail", json!({"ids":["bad"]})),
        ("search", json!({"key":"x","pg":2})),
        ("player", json!({"id":"javascript:alert(1)"})),
    ] {
        assert!(a.call(method, &p, &mut r).await.is_err(), "{p}");
    }
    assert_eq!(f.count(), 0);
    r.remaining = 0;
    assert!(
        a.call("category", &json!({"tid":"1"}), &mut r)
            .await
            .is_err()
    );
    assert_eq!(f.count(), 0);
    for mode in ["huge", "badutf8", "redirect", "cross", "many"] {
        let a = SeedHub::new(&f.site(mode)).unwrap();
        let mut r = f.request(mode, &c);
        let tid = if mode == "many" { "movies/a/" } else { "1" };
        assert!(
            a.call("category", &json!({"tid":tid}), &mut r)
                .await
                .is_err(),
            "{mode}"
        );
    }
    let slow = SeedHub::new(&f.site("slow")).unwrap();
    let mut r = f.request("slow", &c);
    r.timeout = 0.01;
    assert!(
        slow.call("category", &json!({"tid":"1"}), &mut r)
            .await
            .is_err()
    );
    c.cancel();
    assert!(
        a.call("home", &json!({}), &mut r)
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    assert!(SeedHub::new(&json!({})).is_err());
    assert!(SeedHub::new(&json!({"ext":"file:///x"})).is_err());
}
