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
const ED2K: &str = "ed2k://|file|Episode.mkv|123|0123456789abcdef0123456789abcdef|/";
const MAGNET: &str = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Episode.mkv";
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
fn gb2312(raw: &str) -> Response<Body> {
    let (bytes, _, errors) = encoding_rs::GBK.encode(raw);
    assert!(!errors);
    (
        [("content-type", "text/html; charset=utf-8")],
        bytes.into_owned(),
    )
        .into_response()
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
        "badencoding" => return Response::new(Body::from(vec![0x81])),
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
        let names = if mode == "mismatch" {
            "<div class='from-tabs'><span class='downcili-ico'>磁力</span></div>"
        } else {
            "<div class='from-tabs'><span class='downcili-ico'>磁力</span></div><span class='down-ico'>磁力</span>"
        };
        return gb2312(&format!(
            r#"<div class='o_big_img_bg_b'><img src='https://cover.invalid/poster.jpg'></div><div class='info-title'><h1>美剧天堂 剧名</h1></div>{names}<div class="down_list"><ul><li><a href='{ED2K}'>第1集</a></li><li><a href='{MAGNET}'>第2集</a></li></ul></div><div class="down_list"><ul><li><a href='https://media.invalid/episode.mp4'>第3集</a></li></ul></div>"#
        ));
    }
    let href = if mode == "cross" {
        "https://foreign.invalid/private"
    } else {
        "detail.html"
    };
    let card = format!(
        "<div class='cn_box2'><a href='{href}' title='美剧天堂 分类'><img src='https://cover.invalid/category.jpg'></a><ul class='list_20'><li>首项不作备注</li><li>更新 12 集</li></ul></div>"
    );
    gb2312(&format!(
        "<div class='list3_cn_box'>{}</div>",
        if mode == "many" {
            card.repeat(MAX_ITEMS + 1)
        } else {
            card
        }
    ))
}
#[tokio::test]
async fn exact_catalogue_and_gb2312_category_and_search() {
    let f = Fixture::new().await;
    let c = CancellationToken::new();
    let a = MeijuTT::new(&f.site("ok")).unwrap();
    let mut r = f.request("ok", &c);
    let h = a
        .call("home", &json!({"filter":true}), &mut r)
        .await
        .unwrap();
    assert_eq!(h["class"][0], json!({"type_id":"","type_name":"全部"}));
    assert_eq!(h["class"][6], json!({"type_id":"6","type_name":"动漫卡通"}));
    assert_eq!(h["filters"], json!({}));
    assert_eq!(f.count(), 0);
    let cat = a
        .call("category", &json!({"tid":"","pg":"2"}), &mut r)
        .await
        .unwrap();
    assert_eq!(cat["page"], "2");
    assert_eq!(cat["pagecount"], i32::MAX);
    assert_eq!(cat["list"][0]["vod_name"], "美剧天堂 分类");
    assert_eq!(cat["list"][0]["vod_remarks"], "更新 12 集");
    let search = a
        .call("search", &json!({"key":"测试 & a+"}), &mut r)
        .await
        .unwrap();
    assert_eq!(search["list"][0]["vod_id"], "detail.html");
    let calls = f.state.calls.lock().unwrap();
    assert_eq!(calls[0].0, "/ok/2_______.html");
    assert_eq!(
        calls[1].0,
        "/ok/sousuo/index.asp?page=1&searchword=%B2%E2%CA%D4+%26+a%2B&searchtype=-1"
    );
    for (_, h) in calls.iter() {
        assert_eq!(h["user-agent"], UA);
        assert_eq!(h["referer"], format!("{}/ok/", f.base));
    }
}
#[tokio::test]
async fn detail_preserves_order_and_disambiguates_duplicate_source_labels() {
    let f = Fixture::new().await;
    let c = CancellationToken::new();
    let a = MeijuTT::new(&f.site("ok")).unwrap();
    let mut r = f.request("ok", &c);
    let d = a
        .call("detail", &json!({"ids":["detail.html"]}), &mut r)
        .await
        .unwrap();
    assert_eq!(d["list"][0]["vod_name"], "美剧天堂 剧名");
    assert_eq!(d["list"][0]["vod_play_from"], "磁力$$$磁力2");
    assert_eq!(
        d["list"][0]["vod_play_url"],
        format!("第1集${ED2K}#第2集${MAGNET}$$$第3集$https://media.invalid/episode.mp4")
    );
    assert_eq!(
        d["list"][0]["vod_pic"],
        format!(
            "https://cover.invalid/poster.jpg@Headers={}",
            json!({"User-Agent":UA})
        )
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
async fn rejects_invalid_input_encoding_cross_origin_budget_and_cancelled_requests() {
    let f = Fixture::new().await;
    let c = CancellationToken::new();
    let a = MeijuTT::new(&f.site("ok")).unwrap();
    let mut r = f.request("ok", &c);
    for (m, p) in [
        ("category", json!({"tid":"../outside"})),
        ("category", json!({"tid":"1","pg":0})),
        ("search", json!({"key":"emoji😀"})),
        ("search", json!({"key":"x","pg":2})),
        ("detail", json!({"ids":["https://foreign.invalid/private"]})),
        ("player", json!({"id":"javascript:alert(1)"})),
    ] {
        assert!(a.call(m, &p, &mut r).await.is_err(), "{p}");
    }
    assert_eq!(f.count(), 0);
    r.remaining = 0;
    assert!(
        a.call("category", &json!({"tid":"1"}), &mut r)
            .await
            .is_err()
    );
    assert_eq!(f.count(), 0);
    for mode in ["huge", "badencoding", "redirect", "cross", "many"] {
        let a = MeijuTT::new(&f.site(mode)).unwrap();
        let mut r = f.request(mode, &c);
        assert!(
            a.call("category", &json!({"tid":"1"}), &mut r)
                .await
                .is_err(),
            "{mode}"
        );
    }
    let bad = MeijuTT::new(&f.site("mismatch")).unwrap();
    let mut r = f.request("mismatch", &c);
    assert!(
        bad.call("detail", &json!({"ids":["detail.html"]}), &mut r)
            .await
            .is_err()
    );
    let slow = MeijuTT::new(&f.site("slow")).unwrap();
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
    assert!(MeijuTT::new(&json!({})).is_err());
}
