use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use crayon_core::{
    http::Net,
    spider::{Spider, native_manifest, native_supported},
    storage::Store,
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

const APP_ID: &str = "e6ddefe09e0349739874563459f56c54";
const APP_KEY: &str = "3359de478f8d45638125e446a10ec541";
const DIRECT: &str = "https://media.invalid/original.m3u8?sig=a%2Fb+raw&x=1%26two";
const TITLE: &str = "原标题|含#与$";

#[derive(Clone)]
struct Call {
    path: String,
    fields: Value,
    headers: HeaderMap,
}
type Calls = Arc<Mutex<Vec<Call>>>;

fn signed_fields(path: &str, body: &[u8]) -> Value {
    let fields: Value = serde_json::from_slice(body).unwrap();
    let mut keys = vec![
        "appId",
        "cus1tom",
        "deviceInfo",
        "reqDomain",
        "requestId",
        "udid",
        "version",
    ];
    match path {
        "/api/v2/api/channel/topicListView" => keys.insert(1, "channelId"),
        "/api/v1/api/search/search" => {
            keys.insert(3, "keyword");
            keys.insert(4, "nextCount");
            assert_eq!(fields["nextCount"], "15");
        }
        "/api/v2/api/vodInfo/index" => keys.push("vodId"),
        "/api/v2/api/vodInfo/epDetail" => keys.push("vodEpId"),
        "/api/v2/api/vodInfo/playUrl" => {
            keys.insert(3, "epId");
            keys.push("vodResolution");
        }
        "/api/v2/api/home/header" => {}
        _ => panic!("unexpected endpoint"),
    }
    assert_eq!(fields["appId"], APP_ID);
    assert_eq!(fields["cus1tom"], "aabbcc");
    assert_eq!(fields["deviceInfo"], "Android");
    assert_eq!(fields["reqDomain"], "yqk1.app");
    assert_eq!(fields["version"], "1.2.7.104");
    let request_id = fields["requestId"].as_str().unwrap();
    assert_eq!(request_id.len(), 32);
    assert!(request_id.bytes().all(|b| b.is_ascii_alphanumeric()));
    let uuid = fields["udid"].as_str().unwrap();
    assert_eq!(uuid.len(), 16);
    assert!(
        uuid.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    let millis = u64::from_str_radix(uuid, 16).unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    assert!(now.abs_diff(millis) < 10_000);
    assert_eq!(fields.as_object().unwrap().len(), keys.len() + 1);
    assert!(fields.get("appKey").is_none());
    let mut canonical = keys
        .iter()
        .map(|name| format!("{name}={}", fields[name].as_str().unwrap()))
        .collect::<Vec<_>>()
        .join("&");
    canonical.push_str(&format!("&appKey={APP_KEY}"));
    assert_eq!(fields["sign"], format!("{:x}", md5::compute(canonical)));
    let mut serialized = keys
        .iter()
        .map(|name| {
            format!(
                "{}:{}",
                serde_json::to_string(name).unwrap(),
                serde_json::to_string(&fields[name]).unwrap()
            )
        })
        .collect::<Vec<_>>();
    serialized.push(format!(
        "\"sign\":{}",
        serde_json::to_string(&fields["sign"]).unwrap()
    ));
    assert_eq!(
        String::from_utf8(body.to_vec()).unwrap(),
        format!("{{{}}}", serialized.join(","))
    );
    fields
}

struct Fixture {
    base: String,
    calls: Calls,
    spider: Spider,
    task: tokio::task::JoinHandle<()>,
    _folder: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Fixture {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls: Calls = Arc::new(Mutex::new(Vec::new()));
        let router = Router::new().fallback(any({
            let calls=calls.clone(); let base=base.clone();
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let calls=calls.clone(); let base=base.clone();
                async move {
                    assert_eq!(method,Method::POST);
                    assert_eq!(headers["content-type"],"application/json; charset=utf-8");
                    assert_eq!(headers["user-agent"],"Dart/3.1 (dart:io)");
                    assert_eq!(headers["origin"],"https://yqk1.app");
                    assert_eq!(headers["referer"],"https://yqk1.app/");
                    let fields=signed_fields(uri.path(),&body);
                    calls.lock().unwrap().push(Call {path:uri.path().to_owned(),fields:fields.clone(),headers});
                    let response=match uri.path() {
                        "/api/v2/api/home/header" => json!({"data":{"channeList":[
                            {"channelId":1,"channelName":"电影"},{"channelId":2,"channelName":"短剧"},
                            {"channelId":3,"channelName":"体育"},{"channelId":4,"channelName":"体育电影"}
                        ]}}),
                        "/api/v2/api/channel/topicListView" => {
                            match fields["channelId"].as_str().unwrap() {
                                "bad-json" => return "not JSON".into_response(),
                                "missing" => return axum::Json(json!({"code":401,"message":"fixture-private-body"})).into_response(),
                                "wrong-array" => return axum::Json(json!({"data":{"topicList":{}}})).into_response(),
                                "too-many" => return axum::Json(json!({"data":{"topicList":[{"vodList":vec![json!({"vodId":1,"vodName":"x"});20_001]}]}})).into_response(),
                                _ => {}
                            }
                            json!({"data":{"topicList":[
                                {"vodList":[{"vodId":41,"vodName":"电影一","coverImg":"cover.jpg","remark":null}]},
                                {"vodList":[{"vodId":"42","vodName":"电影二","coverImg":"second.jpg","remark":"更新"}]}
                            ]}})
                        }
                        "/api/v1/api/search/search" => json!({"data":{"items":[
                            {"vodId":51,"vodName":"匹配","coverImg":"search.jpg","flags":"动作","remark":null},
                            {"vodId":52,"vodName":"隐藏","coverImg":"short.jpg","flags":"爱情短剧"},
                            {"vodId":53,"vodName":"无标记","coverImg":"ordinary.jpg"}
                        ]}}),
                        "/api/v2/api/vodInfo/index" => {
                            let id=fields["vodId"].as_str().unwrap();
                            if id=="missing" {return axum::Json(json!({"data":null})).into_response();}
                            let mut episodes=vec![json!({"epId":"ep|#$_1","epName":"第1$#集"}),json!({"epId":"second","epName":"第二集"})];
                            if id=="too-many" {episodes=vec![json!({"epId":"x","epName":"集"});20_001];}
                            let mut players=json!([
                                {"playerName":"主线$#","totalEpCount":2,"epList":episodes},
                                {"playerName":"备用","totalEpCount":"1","epList":[{"epId":"backup","epName":"正片"}]}
                            ]);
                            if id=="empty-lines" {players=json!([]);}
                            let actors=if id=="bad-actors" {json!({})} else {json!([{"vodWorkerName":"甲"},{"vodWorkerName":"乙"}])};
                            json!({"data":{"areaName":"中国","year":2026,"vodName":TITLE,"updateRemark":null,"coverImg":"detail.jpg","intro":"简介","actorList":actors,"playerList":players}})
                        }
                        "/api/v2/api/vodInfo/epDetail" => {
                            let id=fields["vodEpId"].as_str().unwrap();
                            if id=="slow" {tokio::time::sleep(Duration::from_secs(2)).await;}
                            if id=="redirect" {return (StatusCode::FOUND,[("location","https://outside.invalid/private")],"").into_response();}
                            match id {
                                "none" => json!({"data":[{"canPlay":false,"vodResolution":"360","showName":"不可用"}]}),
                                "too-many" => json!({"data":vec![json!({"canPlay":true,"vodResolution":"1080","showName":"原画"});65]}),
                                "bad-can-play" => json!({"data":[{"canPlay":42,"vodResolution":"1080","showName":"原画"}]}),
                                "bad-quality" => json!({"data":[{"canPlay":true,"showName":"原画"}]}),
                                "string-bool" => json!({"data":[{"canPlay":"TrUe","vodResolution":"1080","showName":"原画"}]}),
                                _ => json!({"data":[
                                    {"canPlay":false,"vodResolution":"360","showName":"不可用"},
                                    {"canPlay":true,"vodResolution":"1080","showName":"原画"},
                                    {"canPlay":true,"vodResolution":"720","showName":"原画"},
                                    {"canPlay":true,"vodResolution":"480","showName":"流畅"}
                                ]})
                            }
                        }
                        "/api/v2/api/vodInfo/playUrl" => {
                            let id=fields["epId"].as_str().unwrap();
                            if id=="missing-url" || (id=="partial" && fields["vodResolution"]=="720") {return axum::Json(json!({"data":{}})).into_response();}
                            let url=match id {
                                "bad-url" => "javascript:alert(1)".to_owned(),
                                "credential-url" => "https://user:pass@media.invalid/movie.mp4".to_owned(),
                                "fragment-url" => "https://media.invalid/movie.mp4#fragment".to_owned(),
                                _ => match fields["vodResolution"].as_str().unwrap() {
                                    "1080" => DIRECT.to_owned(),
                                    "720" => format!("{base}/media/720.mp4?sig=a%2Fb+raw"),
                                    "480" => "https://another.invalid/480.m3u8".to_owned(),
                                    _ => unreachable!()
                                }
                            };
                            json!({"data":{"playUrl":url,"header":{"Cookie":"fixture-upstream-private","Authorization":"fixture-upstream-private"}}})
                        }
                        _ => return (StatusCode::NOT_FOUND,"unexpected endpoint").into_response()
                    };
                    axum::Json(response).into_response()
                }
            }
        }));
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let spider = Spider::new(
            Arc::new(Store::open(folder.path()).unwrap()),
            Net::new().unwrap(),
        );
        Self {
            base,
            calls,
            spider,
            task,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"appyqk-fixture","spiderClass":"com.github.catvod.spider.AppYQK","jar":"must-not-download.jar","ext":"ignored by the installed DEX","native":{"baseUrl":format!("{}/api",self.base)},"header":{"Cookie":"fixture-api-cookie","Authorization":"fixture-api-auth","X-Private":"fixture-private"}})
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
            .await
    }
    async fn player(&self, id: &str) -> anyhow::Result<Value> {
        self.call(
            "player",
            json!({"id":format!("{id}|legacy-title|旧集名|2")}),
        )
        .await
    }
    fn recorded(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

#[test]
fn appyqk_registers_only_the_exact_class_without_claiming_live_verification() {
    let site = json!({"key":"appyqk-fixture","spiderClass":"com.github.catvod.spider.AppYQK","jar":"missing.jar"});
    assert!(native_supported(&site));
    let manifest = native_manifest(&site).unwrap();
    assert_eq!(manifest["id"], "appyqk");
    assert_eq!(manifest["protocol"], "appyqk-json-ordered-md5-v1");
    assert_eq!(manifest["liveVerified"], false);
    for class in [
        "AppYQK",
        "com.github.catvod.spider.AppYQK2",
        "com.github.catvod.spider.YQK",
    ] {
        assert!(!native_supported(&json!({"spiderClass":class})));
    }
}

#[tokio::test]
async fn appyqk_signed_home_category_and_search_follow_the_installed_json_contract() {
    let f = Fixture::new().await;
    let home = f.call("home", json!({"filter":true})).await.unwrap();
    assert_eq!(
        home["class"],
        json!([{"type_id":"1","type_name":"电影"},{"type_id":"4","type_name":"体育电影"}])
    );
    let category = f
        .call("category", json!({"tid":"1","pg":1,"extend":{}}))
        .await
        .unwrap();
    assert_eq!(category["list"].as_array().unwrap().len(), 2);
    assert_eq!(
        category["list"][0],
        json!({"vod_id":"41","vod_name":"电影一","vod_pic":"cover.jpg","vod_remarks":""})
    );
    assert_eq!(category["page"], 1);
    assert_eq!(category["pagecount"], 1);
    let key = "中文&x=1+%2F😀";
    let search = f.call("search", json!({"key":key})).await.unwrap();
    assert_eq!(search["list"].as_array().unwrap().len(), 2);
    assert_eq!(search["list"][0]["vod_id"], "51");
    assert_eq!(f.recorded().last().unwrap().fields["keyword"], key);
    for call in f.recorded() {
        assert_eq!(call.headers["cookie"], "fixture-api-cookie");
        assert_eq!(call.headers["authorization"], "fixture-api-auth");
    }
}

#[tokio::test]
async fn appyqk_home_video_is_empty_without_inventing_an_endpoint() {
    let f = Fixture::new().await;
    assert_eq!(
        f.call("homeVideo", json!({})).await.unwrap(),
        json!({"list":[]})
    );
    assert!(f.recorded().is_empty());
}

#[tokio::test]
async fn appyqk_detail_preserves_all_lines_episodes_and_original_token_fields() {
    let f = Fixture::new().await;
    let detail = f.call("detail", json!({"ids":["42"]})).await.unwrap();
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_name"], TITLE);
    assert_eq!(vod["vod_actor"], "甲 乙");
    assert_eq!(vod["vod_area"], "中国");
    assert_eq!(vod["vod_year"], "2026");
    assert_eq!(vod["vod_remarks"], "");
    assert_eq!(vod["vod_play_from"], "主线＄＃共(2)集$$$备用共(1)集");
    let lines = vod["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .collect::<Vec<_>>();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].split('#').count(), 2);
    let (name, token) = lines[0].split('#').next().unwrap().split_once('$').unwrap();
    assert_eq!(name, "第1＄＃集");
    let decoded: Value = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(token.strip_prefix("appyqk:").unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        decoded,
        json!({"epId":"ep|#$_1","title":TITLE,"epName":"第1$#集","index":"1"})
    );
    let player = f.call("player", json!({"id":token})).await.unwrap();
    assert_eq!(
        player["sourceDanmaku"],
        json!({"kind":"match","title":TITLE,"index":"1","vodUrl":""})
    );
    assert_eq!(f.recorded()[1].fields["vodEpId"], "ep|#$_1");
}

#[tokio::test]
async fn appyqk_player_keeps_all_qualities_order_duplicates_and_safe_per_url_headers() {
    let f = Fixture::new().await;
    let player = f.player("multi").await.unwrap();
    assert_eq!(player["parse"], 0);
    assert_eq!(player["url"], DIRECT);
    let urls = player["urls"].as_array().unwrap();
    assert_eq!(urls.len(), 3);
    assert_eq!(
        urls.iter()
            .map(|v| v["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["原画", "原画", "流畅"]
    );
    assert_eq!(urls[0]["url"], DIRECT);
    assert_eq!(
        urls[1]["url"],
        format!("{}/media/720.mp4?sig=a%2Fb+raw", f.base)
    );
    for item in urls {
        assert_eq!(
            item["header"],
            json!({"User-Agent":"Dart/3.1 (dart:io)","Origin":"https://yqk1.app","Referer":"https://yqk1.app/"})
        );
    }
    assert_eq!(player["header"], urls[0]["header"]);
    assert!(!player.to_string().contains("fixture-api"));
    assert!(!player.to_string().contains("fixture-upstream"));
    let calls = f.recorded();
    assert_eq!(calls.len(), 4);
    assert!(calls[0].path.ends_with("/epDetail"));
    assert_eq!(
        calls[1..]
            .iter()
            .map(|c| c.fields["vodResolution"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["1080", "720", "480"]
    );
    assert_eq!(player["sourceDanmaku"]["index"], "2");
}

#[tokio::test]
async fn appyqk_legacy_three_field_token_keeps_episode_name_as_danmaku_index() {
    let f = Fixture::new().await;
    let result = f
        .call("player", json!({"id":"string-bool|legacy-title|旧集名"}))
        .await
        .unwrap();
    assert_eq!(result["urls"].as_array().unwrap().len(), 1);
    assert_eq!(result["sourceDanmaku"]["title"], "legacy-title");
    assert_eq!(result["sourceDanmaku"]["index"], "旧集名");
}

#[tokio::test]
async fn appyqk_rejects_unimplemented_paging_and_bad_params_before_network() {
    let f = Fixture::new().await;
    for (method, params) in [
        ("category", json!({"tid":"1","pg":2})),
        ("category", json!({"tid":"1","pg":0})),
        ("category", json!({"tid":"1","extend":[]})),
        ("search", json!({"key":"x","pg":2})),
        ("search", json!({"key":""})),
        ("detail", json!({"ids":[]})),
        ("player", json!({"id":"not-a-token"})),
        ("player", json!({"id":"appyqk:invalid%base64"})),
        (
            "player",
            json!({"id":format!("appyqk:{}",URL_SAFE_NO_PAD.encode("{}"))}),
        ),
    ] {
        assert!(f.call(method, params).await.is_err());
    }
    assert!(f.recorded().is_empty());
}

#[tokio::test]
async fn appyqk_missing_or_invalid_player_data_never_returns_partial_equivalence() {
    let f = Fixture::new().await;
    for id in [
        "none",
        "bad-can-play",
        "bad-quality",
        "missing-url",
        "bad-url",
        "credential-url",
        "fragment-url",
        "partial",
    ] {
        assert!(f.player(id).await.is_err(), "{id} must fail explicitly");
    }
    assert_eq!(
        f.recorded()
            .iter()
            .filter(|c| c.fields["epId"] == "partial")
            .count(),
        2
    );
}

#[tokio::test]
async fn appyqk_bounds_collections_before_resolving_unbounded_qualities() {
    let f = Fixture::new().await;
    assert!(f.call("category", json!({"tid":"too-many"})).await.is_err());
    assert!(f.call("detail", json!({"ids":["too-many"]})).await.is_err());
    assert!(f.player("too-many").await.is_err());
    assert_eq!(f.recorded().len(), 3);
}

#[tokio::test]
async fn appyqk_malformed_upstream_shapes_fail_without_leaking_bodies() {
    let f = Fixture::new().await;
    for tid in ["bad-json", "missing", "wrong-array"] {
        let error = f.call("category", json!({"tid":tid})).await.unwrap_err();
        assert!(!format!("{error:#}").contains("fixture-private-body"));
    }
    for id in ["missing", "empty-lines", "bad-actors"] {
        assert!(f.call("detail", json!({"ids":[id]})).await.is_err());
    }
}

#[tokio::test]
async fn appyqk_cancellation_timeout_and_cross_origin_redirects_are_enforced() {
    let f = Fixture::new().await;
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(
        f.spider
            .call(&f.site(), "home", json!({}), 5.0, &cancelled)
            .await
            .is_err()
    );
    assert!(f.recorded().is_empty());
    let error = f
        .spider
        .call(
            &f.site(),
            "player",
            json!({"id":"slow|title|name|1"}),
            1.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        error.chain().any(|cause| {
            cause
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_timeout)
                || cause.is::<tokio::time::error::Elapsed>()
        }),
        "{error:#}"
    );
    let error = f.player("redirect").await.unwrap_err();
    assert!(format!("{error:#}").contains("跨域"));
}
