use super::*;
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request as HttpRequest, State},
    http::{HeaderMap, Method, Response, StatusCode},
    response::IntoResponse,
    routing::any,
};
use std::sync::Mutex;
const ED2K: &str = "ed2k://|file|Movie.mkv|123|0123456789abcdef0123456789abcdef|/";
const MAGNET: &str = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Movie.mkv";
type Call = (String, Method, HeaderMap, Vec<u8>);
#[derive(Default)]
struct StateData {
    calls: Mutex<Vec<Call>>,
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
async fn handle(State(s): State<Arc<StateData>>, req: HttpRequest) -> Response<Body> {
    let (parts, body) = req.into_parts();
    let path = parts.uri.path().to_owned();
    let mode = path.split('/').nth(1).unwrap_or_default();
    let body = to_bytes(body, 4096).await.unwrap().to_vec();
    s.calls
        .lock()
        .unwrap()
        .push((parts.uri.to_string(), parts.method, parts.headers, body));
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
        _ => {}
    }
    if path.ends_with("detail.html") {
        return format!(r#"<div class='stui-content__thumb'><a><img class='lazyload' data-original='cover.jpg'></a></div><div class='stui-content__detail'><h3>酷吧影片</h3></div><ul class='downlist'><script>GvodUrls1 ="旧${ED2K}###新${MAGNET}";</script><a href='javascript:alert(1)'>not an episode</a></ul><ul class='downlist'><script>GvodUrls1 ="HTTP$https://media.invalid/a.mp4";</script></ul>"#).into_response();
    }
    let title = if path.ends_with("index.php") {
        "h3"
    } else {
        "h4"
    };
    let class = if title == "h3" {
        "stui-vodlist__media"
    } else {
        "stui-vodlist"
    };
    let href = if mode == "cross" {
        "https://foreign.invalid/a"
    } else {
        "detail.html"
    };
    let card = format!(
        "<li><a href='{href}'><{title}>酷吧列表</{title}><img class='lazyload' data-original='cover.jpg'></a><span class='pic-text'>完结</span></li>"
    );
    format!(
        "<ul class='{class}'>{}</ul>",
        if mode == "many" {
            card.repeat(MAX_ITEMS + 1)
        } else {
            card
        }
    )
    .into_response()
}
#[tokio::test]
async fn exact_catalogue_category_and_utf8_post_search() {
    let f = Fixture::new().await;
    let c = CancellationToken::new();
    let a = KubaCL::new(&f.site("ok")).unwrap();
    let mut r = f.request("ok", &c);
    let h = a
        .call("home", &json!({"filter":true}), &mut r)
        .await
        .unwrap();
    assert_eq!(
        h["class"][0],
        json!({"type_id":"topichtml/11","type_name":"4K"})
    );
    assert_eq!(h["class"][4]["type_id"], "typehtml/16");
    assert_eq!(h["filters"], json!({}));
    assert_eq!(f.count(), 0);
    let cat = a
        .call("category", &json!({"tid":"typehtml/31","pg":"2"}), &mut r)
        .await
        .unwrap();
    assert_eq!(cat["list"][0]["vod_name"], "酷吧列表");
    assert_eq!(cat["list"][0]["vod_remarks"], "完结");
    assert_eq!(cat["pagecount"], i32::MAX);
    let key = "电影 & /?";
    let search = a.call("search", &json!({"key":key}), &mut r).await.unwrap();
    assert_eq!(search["list"][0]["vod_id"], "detail.html");
    let calls = f.state.calls.lock().unwrap();
    assert_eq!(calls[0].0, "/ok/vodtypehtml/31-2.html");
    assert_eq!(calls[1].0, "/ok/index.php?m=vod-search");
    assert_eq!(calls[1].1, Method::POST);
    assert_eq!(
        calls[1].2["content-type"],
        "application/x-www-form-urlencoded"
    );
    let body = url::form_urlencoded::parse(&calls[1].3)
        .into_owned()
        .collect::<Vec<_>>();
    assert_eq!(
        body,
        vec![
            ("wd".to_owned(), key.to_owned()),
            ("submit".to_owned(), String::new())
        ]
    );
    for (_, _, h, _) in calls.iter() {
        assert_eq!(h["user-agent"], UA);
        assert_eq!(h["referer"], format!("{}/ok/", f.base));
    }
}
#[tokio::test]
async fn downlist_script_groups_reverse_episodes_without_evaluating_javascript() {
    let f = Fixture::new().await;
    let c = CancellationToken::new();
    let a = KubaCL::new(&f.site("ok")).unwrap();
    let mut r = f.request("ok", &c);
    let d = a
        .call("detail", &json!({"ids":["detail.html"]}), &mut r)
        .await
        .unwrap();
    assert_eq!(d["list"][0]["vod_name"], "酷吧影片");
    assert_eq!(d["list"][0]["vod_play_from"], "酷吧列表1$$$酷吧列表2");
    assert_eq!(
        d["list"][0]["vod_play_url"],
        format!("新${MAGNET}#旧${ED2K}$$$HTTP$https://media.invalid/a.mp4")
    );
    assert_eq!(d["list"][0]["type_name"], "");
    for (id, parse) in [(ED2K, 0), (MAGNET, 1), ("tvbox://collection/id", 0)] {
        let p = a.call("player", &json!({"id":id}), &mut r).await.unwrap();
        assert_eq!(p["url"], id);
        assert_eq!(p["parse"], parse);
        if parse == 1 {
            assert_eq!(
                serde_json::from_str::<Value>(p["header"].as_str().unwrap()).unwrap(),
                json!({"User-Agent":PLAYER_UA})
            );
        }
    }
    assert_eq!(f.count(), 1);
}
#[tokio::test]
async fn validates_inputs_budgets_same_origin_and_cancellation() {
    let f = Fixture::new().await;
    let c = CancellationToken::new();
    let a = KubaCL::new(&f.site("ok")).unwrap();
    let mut r = f.request("ok", &c);
    for (method, p) in [
        ("category", json!({"tid":"vodhtml/1"})),
        ("category", json!({"tid":"../outside"})),
        ("category", json!({"tid":"typehtml/1","pg":0})),
        ("detail", json!({"ids":["https://foreign.invalid/x"]})),
        ("player", json!({"id":"file:///x"})),
        ("search", json!({"key":"x","pg":2})),
    ] {
        assert!(a.call(method, &p, &mut r).await.is_err(), "{p}");
    }
    assert_eq!(f.count(), 0);
    r.remaining = 0;
    assert!(a.call("search", &json!({"key":"x"}), &mut r).await.is_err());
    assert_eq!(f.count(), 0);
    for mode in ["huge", "redirect", "cross", "many"] {
        let a = KubaCL::new(&f.site(mode)).unwrap();
        let mut r = f.request(mode, &c);
        assert!(
            a.call("category", &json!({"tid":"typehtml/1"}), &mut r)
                .await
                .is_err(),
            "{mode}"
        );
    }
    let slow = KubaCL::new(&f.site("slow")).unwrap();
    let mut r = f.request("slow", &c);
    r.timeout = 0.01;
    assert!(
        slow.call("category", &json!({"tid":"typehtml/1"}), &mut r)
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
    assert!(KubaCL::new(&json!({})).is_err());
}
