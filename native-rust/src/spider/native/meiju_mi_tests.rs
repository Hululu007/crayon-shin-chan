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
const ED2K: &str = "ed2k://|file|Old%20Episode.mkv|123|0123456789abcdef0123456789abcdef|/";
const MAGNET: &str =
    "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=New%20Episode.mkv";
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
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let state = Arc::new(StateData::default());
        let app = Router::new()
            .fallback(any(handle))
            .with_state(state.clone());
        let server = tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        Self {
            base,
            state,
            server,
        }
    }
    fn site(&self, mode: &str) -> Value {
        json!({"native":{"baseUrl":format!("{}/{mode}/",self.base)}})
    }
    fn request<'a>(&self, mode: &str, c: &'a CancellationToken) -> Request<'a> {
        Request::new(&self.site(mode), 1.0, c).unwrap()
    }
    fn count(&self) -> usize {
        self.state.calls.lock().unwrap().len()
    }
}
async fn handle(
    State(s): State<Arc<StateData>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    assert_eq!(method, Method::GET);
    s.calls.lock().unwrap().push((uri.to_string(), headers));
    let mode = uri.path().split('/').nth(1).unwrap_or_default();
    match mode {
        "slow" => tokio::time::sleep(Duration::from_millis(300)).await,
        "huge" => return "x".repeat(MAX_RESPONSE + 1).into_response(),
        "badutf8" => return Response::new(Body::from(vec![0xff])),
        "redirect" => {
            return (
                StatusCode::FOUND,
                [("location", "https://foreign.invalid/private")],
            )
                .into_response();
        }
        _ => {}
    }
    if uri.path().ends_with("detail.html") {
        return format!("<h1 class='entry-title'> 剧名 迅雷下载 </h1><div class='single-content'><img src='https://cover.invalid/poster.jpg'><a href='{}'>原磁力标签</a></div><aside><a href='{ED2K}'>全页电驴标签</a><a href='magnet:?xt=outside'>外部磁力不选</a></aside>",MAGNET.replace('&',"&amp;")).into_response();
    }
    if uri.path().contains("/category/") || uri.query().is_some() {
        let href = if mode == "cross" {
            "https://foreign.invalid/detail.html"
        } else {
            "detail.html"
        };
        let card = format!(
            "<article><a title=' 剧名 迅雷下载 ' href='{href}'><img src='https://cover.invalid/card.jpg'></a><span class='gxts'>连载 9</span></article>"
        );
        let cards = if mode == "many" {
            card.repeat(MAX_ITEMS + 1)
        } else {
            card
        };
        return format!(
            "<div id='post_list_box'>{cards}</div><ul class='search-page'>{cards}</ul>"
        )
        .into_response();
    }
    "<ul class='nav-menu'><li><a href='category/drama/'>美剧</a></li><li><a href='latest/'>最近更新</a></li><li><a href='recommended/'>推荐</a></li><li><a href='home/'>首页</a></li><li><a href='korean/'>韩剧</a></li><li><a href='soon/'>即将播出</a></li><li><a href='category/animation/'>动画</a></li></ul>".into_response()
}
#[tokio::test]
async fn navigation_filters_and_exact_category_search_paths() {
    let f = Fixture::new().await;
    let c = CancellationToken::new();
    let a = MeijuMi::new(&f.site("ok")).unwrap();
    let mut r = f.request("ok", &c);
    let h = a
        .call("home", &json!({"filter":true}), &mut r)
        .await
        .unwrap();
    assert_eq!(
        h["class"],
        json!([{"type_id":"category/drama/","type_name":"美剧"},{"type_id":"category/animation/","type_name":"动画"}])
    );
    assert_eq!(h["filters"], json!({}));
    let cat = a
        .call(
            "category",
            &json!({"tid":"category/drama/","pg":"3"}),
            &mut r,
        )
        .await
        .unwrap();
    assert_eq!(cat["page"], "3");
    assert_eq!(cat["pagecount"], i32::MAX);
    assert_eq!(cat["list"][0]["vod_name"], "剧名");
    assert_eq!(cat["list"][0]["vod_remarks"], "连载 9");
    let result = a
        .call("search", &json!({"key":"测试 & /?"}), &mut r)
        .await
        .unwrap();
    assert_eq!(result["list"][0]["vod_name"], "剧名");
    let calls = f.state.calls.lock().unwrap();
    assert_eq!(calls[1].0, "/ok/category/drama/page/3/");
    let u = Url::parse(&format!("{}{}", f.base, calls[2].0)).unwrap();
    assert_eq!(
        u.query_pairs().next().unwrap(),
        ("s".into(), "测试 & /?".into())
    );
    for (_, h) in calls.iter() {
        assert_eq!(h["user-agent"], UA);
        assert_eq!(h["referer"], format!("{}/ok/", f.base));
    }
}
#[tokio::test]
async fn detail_preserves_original_selector_scope_order_and_decoded_filename_labels() {
    let f = Fixture::new().await;
    let c = CancellationToken::new();
    let a = MeijuMi::new(&f.site("ok")).unwrap();
    let mut r = f.request("ok", &c);
    let d = a
        .call("detail", &json!({"ids":["detail.html"]}), &mut r)
        .await
        .unwrap();
    assert_eq!(d["list"][0]["vod_name"], "剧名");
    assert_eq!(d["list"][0]["vod_play_from"], "美剧迷");
    assert_eq!(
        d["list"][0]["vod_play_url"],
        format!("New Episode.mkv${MAGNET}#Old Episode.mkv${ED2K}")
    );
    for (id, parse) in [(ED2K, 0), (MAGNET, 1), ("tvbox://collection/id", 0)] {
        let p = a.call("player", &json!({"id":id}), &mut r).await.unwrap();
        assert_eq!(p["url"], id);
        assert_eq!(p["parse"], parse);
        if parse == 1 {
            assert_eq!(
                serde_json::from_str::<Value>(p["header"].as_str().unwrap()).unwrap(),
                json!({"User-Agent":UA})
            );
        }
    }
    assert_eq!(f.count(), 1);
}
#[tokio::test]
async fn unsafe_inputs_budgets_timeouts_and_cancellation_fail_explicitly() {
    let f = Fixture::new().await;
    let c = CancellationToken::new();
    let a = MeijuMi::new(&f.site("ok")).unwrap();
    let mut r = f.request("ok", &c);
    for (m, p) in [
        ("category", json!({"tid":"../outside/"})),
        ("category", json!({"tid":"category/drama/","pg":0})),
        ("search", json!({"key":"x","pg":2})),
        ("detail", json!({"ids":["https://foreign.invalid/private"]})),
        ("player", json!({"id":"javascript:alert(1)"})),
        ("player", json!({"id":"magnet:?xt=x&dn=%GG"})),
    ] {
        assert!(a.call(m, &p, &mut r).await.is_err(), "{p}");
    }
    assert_eq!(f.count(), 0);
    r.remaining = 0;
    assert!(a.call("home", &json!({}), &mut r).await.is_err());
    assert_eq!(f.count(), 0);
    for mode in ["huge", "badutf8", "redirect", "cross", "many"] {
        let a = MeijuMi::new(&f.site(mode)).unwrap();
        let mut r = f.request(mode, &c);
        assert!(
            a.call("category", &json!({"tid":"category/drama/"}), &mut r)
                .await
                .is_err(),
            "{mode}"
        );
    }
    let slow = MeijuMi::new(&f.site("slow")).unwrap();
    let mut r = f.request("slow", &c);
    r.timeout = 0.01;
    assert!(slow.call("home", &json!({}), &mut r).await.is_err());
    c.cancel();
    assert!(
        a.call("player", &json!({"id":MAGNET}), &mut r)
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    assert!(MeijuMi::new(&json!({})).is_err());
    assert!(decode_form("%FF").is_err());
}
