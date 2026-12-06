use super::*;
use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Method, Response, Uri},
    routing::any,
};
use std::{collections::BTreeMap, sync::Mutex as StdMutex};

#[derive(Clone, Debug)]
struct Seen {
    route: String,
    query: BTreeMap<String, String>,
}
#[derive(Default)]
struct FixtureState {
    fault: StdMutex<String>,
    seen: StdMutex<Vec<Seen>>,
    failures: StdMutex<Vec<String>>,
}
struct Fixture {
    state: Arc<FixtureState>,
    site: Value,
    adapter: Yj1211,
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
        let base = format!("http://{}/api/live/", listener.local_addr().unwrap());
        let site = json!({"spiderClass":"com.github.catvod.spider.Yj1211",
            "ext":"https://ignored.example/not-a-parser",
            "header":{"Cookie":"private-cookie","Authorization":"private-auth","X-Private":"private-header"},
            "native":{"baseUrl":base}});
        let state = Arc::new(FixtureState::default());
        let router = Router::new()
            .fallback(any(handle))
            .with_state(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            adapter: Yj1211::new(&site).unwrap(),
            state,
            site,
            server,
        }
    }
    fn request<'a>(&self, cancel: &'a CancellationToken) -> Request<'a> {
        Request::new(&self.site, 2.0, cancel).unwrap()
    }
    fn fault(&self, value: &str) {
        *self.state.fault.lock().unwrap() = value.into();
    }
    fn seen(&self) -> Vec<Seen> {
        self.state.seen.lock().unwrap().clone()
    }
    fn clean(&self) {
        let failures = self.state.failures.lock().unwrap();
        assert!(failures.is_empty(), "{failures:?}");
    }
}
fn room(platform: &str, id: &str) -> Value {
    json!({"platForm":platform,"platform":platform,"roomId":id,
        "ownerName":format!("主播 {platform}"),"nickName":format!("搜索 {platform}"),
        "roomPic":"https://image.example/room.jpg","headPic":"https://image.example/head.jpg",
        "categoryName":"游戏","cateName":"搜索分区"})
}
fn rows() -> Vec<Value> {
    ["douyu", "bilibili", "huya", "cc", "douyin"]
        .into_iter()
        .enumerate()
        .map(|(i, p)| room(p, &(100 + i).to_string()))
        .collect()
}
fn response(body: String) -> Response<Body> {
    Response::builder()
        .status(200)
        .header("content-type", "application/json")
        .header("set-cookie", "response-cookie=must-not-be-reused; Path=/")
        .body(Body::from(body))
        .unwrap()
}
async fn handle(
    State(state): State<Arc<FixtureState>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let route = uri
        .path()
        .strip_prefix("/api/live/")
        .unwrap_or(uri.path())
        .to_owned();
    let query = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .into_owned()
        .collect::<BTreeMap<_, _>>();
    state.seen.lock().unwrap().push(Seen {
        route: route.clone(),
        query: query.clone(),
    });
    {
        let mut failures = state.failures.lock().unwrap();
        if method != Method::GET {
            failures.push(format!("unexpected method: {method}"));
        }
        if headers.get("user-agent").and_then(|h| h.to_str().ok()) != Some(UA) {
            failures.push("wrong source user agent".into());
        }
        for name in ["cookie", "authorization", "x-private"] {
            if headers.contains_key(name) {
                failures.push(format!("private header leaked: {name}"));
            }
        }
    }
    let fault = state.fault.lock().unwrap().clone();
    match fault.as_str() {
        "delay" => tokio::time::sleep(Duration::from_millis(300)).await,
        "redirect" => {
            return Response::builder()
                .status(302)
                .header("location", "http://localhost:9/must-not-follow")
                .body(Body::empty())
                .unwrap();
        }
        "invalid-json" => return response("{broken".into()),
        "oversize" => return response(" ".repeat(MAX_RESPONSE_BYTES + 1)),
        "empty" => return response(String::new()),
        _ => {}
    }
    let mut payload = match route.as_str() {
        "getRecommend" | "getRecommendByPlatform" | "getRecommendByAreaAll" | "search" => {
            if fault == "schema" {
                json!({"data":{}})
            } else if fault == "too-many" {
                json!({"data":vec![room("douyu","100");MAX_ITEMS+1]})
            } else if fault == "many" {
                json!({"data":(0..25).map(|i|room("douyu",&i.to_string())).collect::<Vec<_>>()})
            } else if fault == "empty-list" {
                json!({"data":[]})
            } else if fault == "bad-platform" {
                json!({"data":[room("not-a-platform","1")]})
            } else {
                json!({"data":rows()})
            }
        }
        "getAllAreas" => {
            if fault == "too-many-filters" {
                json!({"data":vec![json!([{"typeName":"分区","areaName":"房间"}]);MAX_FILTERS+1]})
            } else {
                json!({"data":[
                    [{"typeName":"游戏","areaName":"单机 & 竞技"},{"typeName":"游戏","areaName":"手游"}],
                    [{"typeName":"音乐","areaName":"歌唱"}]
                ]})
            }
        }
        "getRoomInfo" => {
            json!({"data":{"roomName":"真实房间标题","roomPic":"https://image.example/detail.jpg",
            "ownerName":"房主","roomId":format!("canonical_{}",query.get("roomId").unwrap()),
            "categoryName":"分区说明","online":12345,"platForm":query.get("platform").unwrap(),
            "isLive":if fault == "recorded" { "" } else { "1" }}})
        }
        "getRealUrl" => {
            if fault == "no-stream" {
                json!({"data":{}})
            } else if fault == "later-quality" {
                json!({"data":{"2K":"https://media.example/2k.m3u8","HQ":"https://media.example/audio.m3u8"}})
            } else if fault == "bad-quality" {
                json!({"data":{"OD":{"url":"https://media.example/a.m3u8"}}})
            } else if fault == "unsafe-quality" {
                json!({"data":{"OD":"https://user:pass@media.example/a.m3u8"}})
            } else if fault == "missing-quality" {
                json!({"data":{"HD":"https://media.example/HD.flv","LD":"https://media.example/LD.flv","FD":""}})
            } else {
                json!({"data":{"FD":"https://media.example/FD.flv","SD":"https://media.example/SD.flv",
                "HD":"https://media.example/HD.flv","LD":"https://media.example/LD.flv",
                "OD":"https://media.example/OD.flv?sig=a%2Fb+c&x=1","2K":"https://media.example/2k.flv",
                "4K":"https://media.example/4k.flv","FHD":"https://media.example/fhd.flv",
                "XLD":"https://media.example/xld.flv","SQ":"https://media.example/sq.flv","HQ":"https://media.example/hq.flv"}})
            }
        }
        _ => {
            state
                .failures
                .lock()
                .unwrap()
                .push(format!("unknown source endpoint: {route}"));
            return Response::builder().status(404).body(Body::empty()).unwrap();
        }
    };
    if let Some(rows) = payload.get_mut("data").and_then(Value::as_array_mut) {
        for row in rows {
            if let Some(row) = row.as_object_mut() {
                row.remove(if route == "search" {
                    "platForm"
                } else {
                    "platform"
                });
            }
        }
    }
    response(payload.to_string())
}

#[tokio::test]
async fn home_keeps_all_five_platforms_and_exact_area_filter_contract() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut request = f.request(&cancel);
    let headers = request.headers.clone();
    let origin = request.header_origin.clone();
    let home = f
        .adapter
        .call("home", &json!({"filter":true}), &mut request)
        .await
        .unwrap();
    assert_eq!(home["class"].as_array().unwrap().len(), 6);
    for (name, tid, _) in CATEGORIES {
        assert!(
            home["class"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["type_name"] == name && v["type_id"] == tid)
        );
        assert_eq!(home["filters"][tid][0]["key"], "typeName0");
        assert_eq!(
            home["filters"][tid][0]["value"][0],
            json!({"n":"全部","v":"游戏=all"})
        );
        assert_eq!(
            home["filters"][tid][0]["value"][1],
            json!({"n":"单机 & 竞技","v":"游戏=单机 & 竞技"})
        );
    }
    assert_eq!(home["list"][0]["vod_id"], "douyu&100");
    assert_eq!(home["list"][0]["vod_name"], "主播 douyu");
    assert_eq!(home["list"][0]["vod_remarks"], "游戏");
    assert_eq!(
        f.seen()[0].query,
        BTreeMap::from([("page".into(), "1".into()), ("size".into(), "20".into())])
    );
    assert_eq!(request.headers, headers);
    assert_eq!(request.header_origin, origin);
    let no_filters = f
        .adapter
        .call("home", &json!({"filter":false}), &mut request)
        .await
        .unwrap();
    assert!(no_filters.get("filters").is_none());
    assert_eq!(
        f.seen().iter().filter(|s| s.route == "getAllAreas").count(),
        2
    );
    f.clean();
}
#[tokio::test]
async fn category_replays_platform_global_area_and_multi_selection_wire_shapes() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut request = f.request(&cancel);
    for (_, tid, platform) in CATEGORIES {
        let out = f
            .adapter
            .call("category", &json!({"tid":tid,"pg":"2"}), &mut request)
            .await
            .unwrap();
        let seen = f.seen().pop().unwrap();
        assert_eq!(
            seen.route,
            if platform == "all" {
                "getRecommend"
            } else {
                "getRecommendByPlatform"
            }
        );
        assert_eq!(seen.query.get("page").unwrap(), "2");
        assert_eq!(seen.query.get("size").unwrap(), "20");
        assert_eq!(
            seen.query.get("platform").map(String::as_str),
            if platform == "all" {
                None
            } else {
                Some(platform)
            }
        );
        assert_eq!(
            (
                out["page"].clone(),
                out["pagecount"].clone(),
                out["limit"].clone(),
                out["total"].clone()
            ),
            (json!(2), json!(i32::MAX), json!(90), json!(i32::MAX))
        );
    }
    let tid = "ByPlatform?platform=huya&";
    let out = f
        .adapter
        .call(
            "category",
            &json!({"tid":tid,"pg":3,"extend":{"typeName0":"游戏=单机 & 竞技"}}),
            &mut request,
        )
        .await
        .unwrap();
    let seen = f.seen().pop().unwrap();
    assert_eq!(seen.route, "getRecommendByAreaAll");
    assert_eq!(
        seen.query,
        BTreeMap::from([
            ("areaType".into(), "游戏".into()),
            ("area".into(), "单机 & 竞技".into()),
            ("page".into(), "3".into())
        ])
    );
    assert_eq!(out["list"].as_array().unwrap().len(), 1);
    assert_eq!(out["list"][0]["vod_id"], "huya&102");
    assert_eq!(
        (out["pagecount"].clone(), out["limit"].clone()),
        (json!(50), json!(1))
    );
    f.adapter
        .call(
            "category",
            &json!({"tid":tid,"extend":{"typeName0":"游戏=手游","typeName1":"音乐=歌唱"}}),
            &mut request,
        )
        .await
        .unwrap();
    assert_eq!(f.seen().pop().unwrap().route, "getRecommendByPlatform");
    f.fault("empty-list");
    let empty = f
        .adapter
        .call("category", &json!({"tid":"?"}), &mut request)
        .await
        .unwrap();
    assert_eq!(
        empty["list"][0],
        json!({"vod_id":111,"vod_name":"此页无符合","vod_pic":"","vod_remarks":"nothing"})
    );
    assert!(
        f.adapter
            .call("detail", &json!({"ids":["111"]}), &mut request)
            .await
            .is_err()
    );
    f.clean();
}
#[tokio::test]
async fn search_uses_platform_field_encodes_keywords_and_caps_installed_lists() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut request = f.request(&cancel);
    let found = f
        .adapter
        .call("search", &json!({"key":"中文 & + 房主"}), &mut request)
        .await
        .unwrap();
    assert_eq!(
        found["list"][0],
        json!({"vod_id":"douyu&100","vod_name":"搜索 douyu","vod_pic":"https://image.example/head.jpg","vod_remarks":"搜索分区"})
    );
    assert_eq!(
        f.seen()[0].query,
        BTreeMap::from([
            ("platform".into(), "all".into()),
            ("keyWords".into(), "中文 & + 房主".into()),
            ("isLive".into(), "0".into())
        ])
    );
    f.fault("many");
    let found = f
        .adapter
        .call("search", &json!({"key":"片"}), &mut request)
        .await
        .unwrap();
    assert_eq!(found["list"].as_array().unwrap().len(), 20);
    let home = f
        .adapter
        .call("home", &json!({"filter":false}), &mut request)
        .await
        .unwrap();
    assert_eq!(home["list"].as_array().unwrap().len(), 10);
    f.clean();
}
#[tokio::test]
async fn detail_and_player_keep_original_room_roundtrip_quality_order_and_parse_one() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut request = f.request(&cancel);
    for platform in ["douyu", "bilibili", "huya", "cc", "douyin"] {
        let id = format!("{platform}&opaque-room_~");
        let detail = f
            .adapter
            .call("detail", &json!({"ids":[id]}), &mut request)
            .await
            .unwrap();
        let vod = &detail["list"][0];
        assert_eq!(vod["vod_id"], id);
        assert_eq!(vod["vod_name"], "真实房间标题");
        assert_eq!(vod["vod_area"], platform);
        assert_eq!(vod["type_name"], "正在直播中");
        assert_eq!(vod["vod_director"], "房主 RoomID:canonical_opaque-room_~");
        assert_eq!(vod["vod_actor"], "观看人数:12345");
        assert_eq!(vod["vod_content"], "分区说明");
        assert_eq!(vod["vod_play_from"], "YJ1211");
        let episodes = vod["vod_play_url"]
            .as_str()
            .unwrap()
            .split('#')
            .collect::<Vec<_>>();
        assert_eq!(episodes.len(), 5);
        assert_eq!(
            episodes
                .iter()
                .map(|s| s.split_once('$').unwrap().0)
                .collect::<Vec<_>>(),
            ["原画", "超清", "高清", "清晣", "流畅"]
        );
        assert!(episodes[0].ends_with("/OD.flv?sig=a%2Fb+c&x=1"));
        for seen in f.seen().iter().rev().take(2) {
            assert_eq!(seen.query.get("platform").unwrap(), platform);
            assert_eq!(seen.query.get("roomId").unwrap(), "opaque-room_~");
            assert_eq!(seen.query.len(), 2);
        }
        let count = f.seen().len();
        let played = f
            .adapter
            .call(
                "player",
                &json!({"id":episodes[0].split_once('$').unwrap().1}),
                &mut request,
            )
            .await
            .unwrap();
        assert_eq!(
            played,
            json!({"parse":1,"playUrl":"","url":"https://media.example/OD.flv?sig=a%2Fb+c&x=1","header":{"User-Agent":UA}})
        );
        assert_eq!(f.seen().len(), count);
    }
    f.fault("missing-quality");
    let detail = f
        .adapter
        .call("detail", &json!({"ids":["cc&100"]}), &mut request)
        .await
        .unwrap();
    assert_eq!(
        detail["list"][0]["vod_play_url"],
        "超清$https://media.example/HD.flv#清晣$https://media.example/LD.flv"
    );
    for fault in ["no-stream", "later-quality"] {
        f.fault(fault);
        let detail = f
            .adapter
            .call("detail", &json!({"ids":["douyin&100"]}), &mut request)
            .await
            .unwrap();
        assert_eq!(detail["list"][0]["vod_play_url"], "NoStream$nolink");
        assert!(
            f.adapter
                .call("player", &json!({"id":"nolink"}), &mut request)
                .await
                .is_err()
        );
    }
    f.fault("recorded");
    let detail = f
        .adapter
        .call("detail", &json!({"ids":["huya&100"]}), &mut request)
        .await
        .unwrap();
    assert_eq!(detail["list"][0]["type_name"], "录播");
    f.clean();
}
#[tokio::test]
async fn invalid_inputs_unknown_methods_and_url_injection_do_not_make_http_requests() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut request = f.request(&cancel);
    for (method, params) in [
        ("homeVideo", json!({})),
        ("unknown", json!({})),
        ("category", json!({"tid":"https://evil.example/"})),
        ("category", json!({"tid":"?","pg":0})),
        ("category", json!({"tid":"?","extend":[]})),
        ("category", json!({"tid":"?","extend":{"typeName13":"x=y"}})),
        (
            "category",
            json!({"tid":"?","extend":{"typeName0":"missing delimiter"}}),
        ),
        ("search", json!({"key":""})),
        ("search", json!({"wd":"片"})),
        ("search", json!({"key":"bad\nkey"})),
        ("search", json!({"key":"片","pg":2})),
        ("search", json!({"key":"x".repeat(MAX_KEY_BYTES+1)})),
        ("detail", json!({"ids":[]})),
        ("detail", json!({"ids":["douyu&1&platform=cc"]})),
        ("detail", json!({"ids":["bili&1"]})),
        ("detail", json!({"ids":["douyu&"]})),
        (
            "detail",
            json!({"ids":[format!("douyu&{}","x".repeat(MAX_ROOM_BYTES+1))]}),
        ),
        ("home", json!({"filter":"true"})),
    ] {
        assert!(
            f.adapter.call(method, &params, &mut request).await.is_err(),
            "{method} {params}"
        );
    }
    for raw in [
        "nolink",
        "file:///private",
        "magnet:?xt=test",
        "ed2k://file/a",
        "rtmp://live.example/stream",
        "https://user:pass@media.example/a.flv",
        "https://media.example/a.flv#fragment",
        "https://media.example/a\\b.flv",
        "https://media.example/a.flv\n",
    ] {
        assert!(
            f.adapter
                .call("player", &json!({"id":raw}), &mut request)
                .await
                .is_err(),
            "{raw}"
        );
    }
    assert!(f.seen().is_empty());
    f.clean();
}
#[tokio::test]
async fn response_schema_list_bytes_fields_and_quality_errors_remain_explicit() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    let mut request = f.request(&cancel);
    let headers = request.headers.clone();
    let origin = request.header_origin.clone();
    for fault in [
        "schema",
        "invalid-json",
        "oversize",
        "too-many",
        "bad-platform",
    ] {
        f.fault(fault);
        assert!(
            f.adapter
                .call("search", &json!({"key":"片"}), &mut request)
                .await
                .is_err(),
            "{fault}"
        );
        assert_eq!(request.headers, headers);
        assert_eq!(request.header_origin, origin);
    }
    for fault in ["bad-quality", "unsafe-quality"] {
        f.fault(fault);
        assert!(
            f.adapter
                .call("detail", &json!({"ids":["douyu&100"]}), &mut request)
                .await
                .is_err(),
            "{fault}"
        );
    }
    f.fault("too-many-filters");
    assert!(
        f.adapter
            .call("home", &json!({}), &mut request)
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
    assert!(field(&json!({"name":"x".repeat(MAX_FIELD_BYTES+1)}), "name").is_err());
    f.clean();
}
#[tokio::test]
async fn cancellation_request_budget_timeout_and_redirect_restore_credentials() {
    let f = Fixture::new().await;
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(
        f.adapter
            .call("home", &json!({}), &mut f.request(&cancelled))
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    assert!(f.seen().is_empty());
    let cancel = CancellationToken::new();
    let mut request = f.request(&cancel);
    let headers = request.headers.clone();
    let origin = request.header_origin.clone();
    request.remaining = 0;
    assert!(
        f.adapter
            .call("home", &json!({}), &mut request)
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
    assert!(f.seen().is_empty());
    request.remaining = 1;
    let before = f.seen().len();
    assert!(
        f.adapter
            .call("home", &json!({}), &mut request)
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
    assert_eq!(f.seen().len(), before + 1);
    assert_eq!(request.headers, headers);
    assert_eq!(request.header_origin, origin);
    request.remaining = 128;
    f.fault("redirect");
    assert!(
        f.adapter
            .call("home", &json!({}), &mut request)
            .await
            .unwrap_err()
            .to_string()
            .contains("跨域重定向")
    );
    f.fault("delay");
    request.timeout = 0.02;
    assert!(
        f.adapter
            .call("home", &json!({}), &mut request)
            .await
            .is_err()
    );
    assert_eq!(request.headers, headers);
    assert_eq!(request.header_origin, origin);
    request.timeout = 2.0;
    let cancel_task = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            cancel.cancel();
        }
    });
    assert!(
        f.adapter
            .call("home", &json!({}), &mut request)
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    cancel_task.await.unwrap();
    assert_eq!(request.headers, headers);
    assert_eq!(request.header_origin, origin);
    f.clean();
}
#[tokio::test]
async fn empty_response_retries_are_bounded_and_detail_has_no_retry() {
    let f = Fixture::new().await;
    f.fault("empty");
    let cancel = CancellationToken::new();
    let mut request = f.request(&cancel);
    let original = request.headers.clone();
    assert!(
        f.adapter
            .call("search", &json!({"key":"片"}), &mut request)
            .await
            .unwrap_err()
            .to_string()
            .contains("空响应")
    );
    assert_eq!(f.seen().len(), 3);
    assert!(f.seen().iter().all(|s| s.route == "search"));
    assert!(
        f.adapter
            .call("detail", &json!({"ids":["douyu&100"]}), &mut request)
            .await
            .is_err()
    );
    assert_eq!(f.seen().len(), 4);
    assert_eq!(request.headers, original);
    f.clean();
}
#[test]
fn default_root_ignores_ext_and_invalid_config_urls_are_rejected() {
    let source = Yj1211::new(&json!({"ext":"https://evil.example/parse?url="})).unwrap();
    assert_eq!(source.root.as_str(), DEFAULT_ROOT);
    for raw in [
        "https://user:pass@example/api/",
        "https://example/api/?x=1",
        "https://example/api/#frag",
        " https://example/api/",
        "https://example/a\\b",
    ] {
        assert!(
            Yj1211::new(&json!({"native":{"baseUrl":raw}})).is_err(),
            "{raw}"
        );
    }
}
