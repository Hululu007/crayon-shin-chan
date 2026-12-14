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
    spider::{Spider, native_manifest},
    storage::Store,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

const SALT: &str = "7gp0bnd2sr85ydii2j32pcypscoc4w6c7g5spl";
const DIRECT: &str = "https://media.invalid/direct.mp4?sig=a%2Fb+keep&x=1%26two";
const RESOLVED: &str = "https://media.invalid/resolved.m3u8?sig=a%2Fb+keep";

#[derive(Clone)]
struct Call {
    method: Method,
    uri: String,
    headers: HeaderMap,
    body: String,
}
type Calls = Arc<Mutex<Vec<Call>>>;

fn multipart(headers: &HeaderMap, body: &str) -> HashMap<String, String> {
    let boundary = headers["content-type"]
        .to_str()
        .unwrap()
        .strip_prefix("multipart/form-data; boundary=")
        .expect("AppRJ requires multipart/form-data");
    assert!(!boundary.is_empty());
    let marker = format!("--{boundary}");
    assert!(body.starts_with(&format!("{marker}\r\n")));
    assert!(body.ends_with(&format!("{marker}--\r\n")));
    let mut fields = HashMap::new();
    for part in body.split(&marker).skip(1) {
        if part == "--\r\n" {
            break;
        }
        let part = part.strip_prefix("\r\n").unwrap();
        let (header, value) = part.split_once("\r\n\r\n").unwrap();
        let name = header
            .strip_prefix("Content-Disposition: form-data; name=\"")
            .unwrap()
            .strip_suffix('\"')
            .unwrap();
        assert!(
            fields
                .insert(
                    name.to_owned(),
                    value.strip_suffix("\r\n").unwrap().to_owned()
                )
                .is_none()
        );
    }
    let stamp = fields["timestamp"].parse::<u64>().unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(now.abs_diff(stamp) <= 10);
    assert_eq!(
        fields["sign"],
        format!("{:x}", md5::compute(format!("{SALT}{stamp}")))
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
        let app = Router::new().fallback(any({
            let calls = calls.clone();
            let base = base.clone();
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let calls = calls.clone();
                let base = base.clone();
                async move {
                    let body = String::from_utf8(body.to_vec()).unwrap();
                    calls.lock().unwrap().push(Call { method: method.clone(), uri: uri.to_string(), headers: headers.clone(), body: body.clone() });
                    if uri.path().starts_with("/app/parser/") {
                        return match uri.path() {
                            "/app/parser/first" => axum::Json(json!({"url":"https://upstream.invalid/intermediate?keep=a%2Fb+raw","UA":"resolved-agent"})).into_response(),
                            "/app/parser/second" => axum::Json(json!({"url":RESOLVED})).into_response(),
                            "/app/parser/audio" => axum::Json(json!({"url":"https://media.invalid/song.mp3?sig=a%2Fb+keep"})).into_response(),
                            "/app/parser/excluded" => axum::Json(json!({"url":"https://media.invalid/video.m3u8?url=http://upstream.invalid/source"})).into_response(),
                            "/app/parser/malformed" => axum::Json(json!({"url":"javascript:alert(1)"})).into_response(),
                            _ => (StatusCode::NOT_FOUND, "unknown parser").into_response(),
                        };
                    }
                    let fields = multipart(&headers, &body);
                    assert_eq!(method, Method::POST);
                    assert_eq!(headers["user-agent"], "okhttp-okgo/jeasonlzy");
                    let response = match uri.path() {
                        "/app/v3/type/top_type" => json!({"data":{"list":[
                            {"type_id":1,"type_name":"电影","extend":["全部","动作","A","😀"],"area":["全部","中国"],"year":["全部","2026"],"lang":["中","国","粤语"]},
                            {"type_id":2,"type_name":"福利","extend":[]}
                        ]}}),
                        "/app/v3/home/type_search" => {
                            match fields["type_id"].as_str() {
                                "bad-json" => return "not JSON".into_response(),
                                "missing" => return axum::Json(json!({"data":{}})).into_response(),
                                "too-many" => return axum::Json(json!({"data":{"list":vec![json!({"vod_id":1,"vod_name":"x"});20_001]}})).into_response(),
                                _ => {}
                            }
                            json!({"data":{"list":[{"vod_id":43,"vod_name":"第二页","vod_pic":"","vod_pic_thumb":"thumb.jpg","vod_remarks":"2集"}]}})
                        }
                        "/app/v3/home/search" => json!({"data":{"list":[{"vod_id":44,"vod_name":"搜索结果","vod_pic":"cover.jpg"}]}}),
                        "/app/v3/home/vod_details" => {
                            let id = fields["vod_id"].as_str();
                            if id == "slow" { tokio::time::sleep(Duration::from_secs(2)).await; }
                            if id == "missing" { return axum::Json(json!({"data":null})).into_response(); }
                            let parsers = match id {
                                "external" => vec!["https://outside.invalid/parse?url=".to_owned()],
                                "bad-parser" => vec![format!("{base}/app/parser/malformed?url=")],
                                "too-many-parsers" => vec![format!("{base}/app/parser/first?url=");33],
                                _ => vec![format!("{base}/app/parser/first?url="),format!("{base}/app/parser/second?url=")],
                            };
                            let raw_url = if id == "42" { "opaque+raw&url=keep%2Fpart|#tag$" } else { "opaque+raw&url=keep%2Fpart" };
                            let mut urls = vec![json!({"name":"第1集","url":raw_url,"nid":1})];
                            if id == "too-many" { urls = vec![json!({"name":"集","url":DIRECT,"nid":1});20_001]; }
                            if id == "bad-episode" { urls[0]["name"] = json!("bad#name"); }
                            json!({"data":{"vod_id":42,"vod_name":"原标题|含#与$","vod_pic":"","vod_pic_thumb":"detail-thumb.jpg","vod_remarks":"更新","vod_content":"简介","vod_year":2026,"vod_actor":"演员","vod_director":"导演","vod_class":"动作","vod_play_list":[
                                {"name":"解析线路","ua":"fixture-player/1","parse_urls":parsers,"urls":urls},
                                {"name":"直连线路","ua":"direct-agent","parse_urls":[],"urls":[{"name":"正片","url":DIRECT,"nid":2}]}
                            ]}})
                        }
                        _ => return (StatusCode::NOT_FOUND, "unknown endpoint").into_response(),
                    };
                    axum::Json(response).into_response()
                }
            }
        }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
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
        json!({"key":"apprj-fixture","spiderClass":"com.github.catvod.spider.AppRJ","jar":"must-not-download.jar","ext":format!("{}/app",self.base)})
    }
    async fn call(&self, site: &Value, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(site, method, params, 5.0, &CancellationToken::new())
            .await
    }
    async fn episode(&self, id: &str, line: usize) -> String {
        let detail = self
            .call(&self.site(), "detail", json!({"ids":[id]}))
            .await
            .unwrap();
        detail["list"][0]["vod_play_url"]
            .as_str()
            .unwrap()
            .split("$$$")
            .nth(line)
            .unwrap()
            .split('#')
            .next()
            .unwrap()
            .split_once('$')
            .unwrap()
            .1
            .to_owned()
    }
    fn recorded(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn apprj_reads_raw_ext_signed_multipart_home_filters_and_empty_recommendations() {
    let f = Fixture::new().await;
    let site = f.site();
    assert_eq!(
        f.call(&site, "homeVideo", json!({})).await.unwrap()["list"],
        json!([])
    );
    assert!(f.recorded().is_empty());
    let home = f.call(&site, "home", json!({})).await.unwrap();
    assert_eq!(
        home["class"],
        json!([{"type_id":"1","type_name":"电影"},{"type_id":"2","type_name":"福利"}])
    );
    assert_eq!(home["list"], json!([]));
    assert_eq!(home["filters"]["1"][0]["key"], "class");
    assert_eq!(
        home["filters"]["1"][0]["value"],
        json!([{"n":"全部","v":"全部"},{"n":"动作","v":"动作"},{"n":"😀","v":"😀"}])
    );
    assert_eq!(home["filters"]["1"].as_array().unwrap().len(), 3);
    let calls = f.recorded();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].uri, "/app/v3/type/top_type");
    assert_eq!(multipart(&calls[0].headers, &calls[0].body).len(), 2);
    let manifest = native_manifest(&site).unwrap();
    assert_eq!(manifest["runtime"], "rust-native");
    assert_eq!(manifest["fixture"], "spider-apprj-contract-v1");
    assert_eq!(manifest["liveVerified"], false);
}

#[tokio::test]
async fn apprj_category_and_search_preserve_form_values_and_verified_paging() {
    let f = Fixture::new().await;
    let site = f.site();
    let category=f.call(&site,"category",json!({"tid":"1","pg":2,"extend":{"class":"动+作&保留","area":"中国","year":"2026","lang":"国语"}})).await.unwrap();
    assert_eq!(category["page"], 2);
    assert_eq!(category["list"][0]["vod_id"], "43");
    assert_eq!(category["list"][0]["vod_pic"], "thumb.jpg");
    assert_eq!(
        f.call(&site, "search", json!({"key":"原生+词&测试\r\n逐行"}))
            .await
            .unwrap()["list"][0]["vod_id"],
        "44"
    );
    let calls = f.recorded();
    assert_eq!(calls[0].uri, "/app/v3/home/type_search");
    let fields = multipart(&calls[0].headers, &calls[0].body);
    assert_eq!(fields.len(), 9);
    assert_eq!(fields["class"], "动+作&保留");
    assert_eq!(fields["page"], "2");
    assert_eq!(fields["limit"], "12");
    let fields = multipart(&calls[1].headers, &calls[1].body);
    assert_eq!(fields["keyword"], "原生+词&测试\r\n逐行");
    assert_eq!(fields["page"], "1");
    let before = calls.len();
    assert!(
        f.call(&site, "search", json!({"key":"x","pg":2}))
            .await
            .unwrap_err()
            .to_string()
            .contains("分页")
    );
    assert_eq!(f.recorded().len(), before);
}

#[tokio::test]
async fn apprj_detail_encodes_delimiters_and_direct_player_retains_query_and_ua() {
    let f = Fixture::new().await;
    let detail = f
        .call(&f.site(), "detail", json!({"ids":["42"]}))
        .await
        .unwrap();
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_pic"], "detail-thumb.jpg");
    assert_eq!(vod["vod_year"], "2026");
    assert_eq!(vod["vod_actor"], "演员");
    assert_eq!(vod["vod_director"], "导演");
    assert_eq!(vod["vod_class"], "动作");
    assert_eq!(vod["vod_play_from"], "解析线路$$$直连线路");
    let id = f.episode("42", 0).await;
    let payload: Value = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(id.strip_prefix("apprj:").unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(payload["url"], "opaque+raw&url=keep%2Fpart|#tag$");
    assert_eq!(payload["title"], "原标题|含#与$");
    let before = f.recorded().len();
    let direct = f
        .call(&f.site(), "player", json!({"id":f.episode("42",1).await}))
        .await
        .unwrap();
    assert_eq!(direct["url"], DIRECT);
    assert_eq!(direct["parse"], 0);
    assert_eq!(direct["header"]["User-Agent"], "direct-agent");
    assert_eq!(f.recorded().len(), before + 1);
    assert!(direct.get("danmaku").is_none());
    assert_eq!(direct["sourceDanmaku"]["kind"], "match");
    assert_eq!(direct["sourceDanmaku"]["index"], "2");
    assert_eq!(direct["sourceDanmaku"]["vodUrl"], "");
    assert!(
        !direct["sourceDanmaku"]["title"]
            .as_str()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn apprj_parser_cascades_current_url_signs_literal_query_and_isolates_credentials() {
    let f = Fixture::new().await;
    let mut site = f.site();
    site["header"] = json!({"Authorization":"Bearer fixture-private","Cookie":"fixture=private","X-Private":"private"});
    let id = f.episode("42", 0).await;
    let mut payload: Value = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(id.strip_prefix("apprj:").unwrap())
            .unwrap(),
    )
    .unwrap();
    payload["url"] = json!("opaque+raw&url=keep%2Fpart");
    let id = format!(
        "apprj:{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap())
    );
    let result = f.call(&site, "player", json!({"id":id})).await.unwrap();
    assert_eq!(result["url"], RESOLVED);
    assert_eq!(result["header"]["User-Agent"], "resolved-agent");
    let calls = f.recorded();
    let parsers = calls
        .iter()
        .filter(|c| c.uri.starts_with("/app/parser/"))
        .collect::<Vec<_>>();
    assert_eq!(parsers.len(), 2);
    assert!(
        parsers[0]
            .uri
            .starts_with("/app/parser/first?url=opaque+raw&url=keep%2Fpart&sign=")
    );
    assert!(parsers[1].uri.starts_with(
        "/app/parser/second?url=https://upstream.invalid/intermediate?keep=a%2Fb+raw&sign="
    ));
    for call in parsers {
        assert_eq!(call.method, Method::GET);
        assert!(!call.headers.contains_key("authorization"));
        assert!(!call.headers.contains_key("cookie"));
        assert!(!call.headers.contains_key("x-private"));
        assert_eq!(call.headers["referer"], "");
        let (prefix, stamp) = call.uri.rsplit_once("&timestamp=").unwrap();
        let (_, sign) = prefix.rsplit_once("&sign=").unwrap();
        assert_eq!(
            sign,
            format!("{:x}", md5::compute(format!("{SALT}{stamp}")))
        );
    }
}

#[tokio::test]
async fn apprj_supports_exact_five_field_legacy_playback_tokens() {
    let f = Fixture::new().await;
    let id = format!("|{DIRECT}|legacy-agent|旧标题|7");
    let result = f.call(&f.site(), "player", json!({"id":id})).await.unwrap();
    assert_eq!(result["url"], DIRECT);
    assert_eq!(result["header"]["User-Agent"], "legacy-agent");
    let id = format!(
        "{}/app/parser/second?url=|opaque+raw&x=1|legacy-parser-agent|旧标题|7",
        f.base
    );
    assert_eq!(
        f.call(&f.site(), "player", json!({"id":id})).await.unwrap()["url"],
        RESOLVED
    );
}

#[tokio::test]
async fn apprj_parser_stops_for_legacy_media_patterns_but_skips_embedded_parser_urls() {
    let f = Fixture::new().await;
    for (first, expected, requests) in [
        ("audio", "https://media.invalid/song.mp3?sig=a%2Fb+keep", 1),
        ("excluded", RESOLVED, 2),
    ] {
        let payload = json!({"parsers":[format!("{}/app/parser/{first}?url=",f.base),format!("{}/app/parser/second?url=",f.base)],"url":"opaque","ua":"fixture-agent"});
        let token = format!(
            "apprj:{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap())
        );
        let before = f.recorded().len();
        assert_eq!(
            f.call(&f.site(), "player", json!({"id":token}))
                .await
                .unwrap()["url"],
            expected
        );
        assert_eq!(f.recorded().len() - before, requests);
    }
}

#[tokio::test]
async fn apprj_checks_only_reached_parsers_after_source_success() {
    let f = Fixture::new().await;
    let foreign = Fixture::new().await;
    let payload = json!({
        "parsers":[
            format!("{}/app/parser/second?url=", f.base),
            format!("{}/app/parser/second?url=", foreign.base)
        ],
        "url":"opaque",
        "ua":"fixture-agent"
    });
    let id = format!(
        "apprj:{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap())
    );
    let result = f.call(&f.site(), "player", json!({"id":id})).await.unwrap();
    assert_eq!(result["url"], RESOLVED);
    assert_eq!(f.recorded().len(), 1);
    assert!(foreign.recorded().is_empty());
}

#[tokio::test]
async fn apprj_checks_only_reached_parsers_after_source_intermediate() {
    let f = Fixture::new().await;
    let foreign = Fixture::new().await;
    let mut site = f.site();
    site["header"] = json!({
        "Authorization":"Bearer fixture-private",
        "Cookie":"fixture=private",
        "X-Private":"private"
    });
    let payload = json!({
        "parsers":[
            format!("{}/app/parser/first?url=", f.base),
            format!("{}/app/parser/second?url=", foreign.base)
        ],
        "url":"opaque",
        "ua":"fixture-agent"
    });
    let id = format!(
        "apprj:{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap())
    );
    let result = f.call(&site, "player", json!({"id":id})).await.unwrap();
    assert_eq!(result["url"], RESOLVED);
    assert_eq!(f.recorded().len(), 1);
    let calls = foreign.recorded();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, Method::GET);
    for name in ["authorization", "cookie", "x-private", "referer"] {
        assert!(
            !calls[0].headers.contains_key(name),
            "external parser received {name}"
        );
    }
}

#[tokio::test]
async fn apprj_accepts_external_parser_and_rejects_invalid_media_urls() {
    let f = Fixture::new().await;
    let foreign = Fixture::new().await;
    let payload = json!({
        "parsers":[format!("{}/app/parser/second?url=", foreign.base)],
        "url":"opaque",
        "ua":"fixture-agent",
        "title":"外部解析",
        "nid":"1"
    });
    let id = format!(
        "apprj:{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap())
    );
    let result = f.call(&f.site(), "player", json!({"id":id})).await.unwrap();
    assert_eq!(result["url"], RESOLVED);
    assert!(
        f.recorded()
            .iter()
            .all(|call| !call.uri.starts_with("/app/parser/"))
    );
    assert_eq!(foreign.recorded().len(), 1);

    let id = f.episode("bad-parser", 0).await;
    assert!(f.call(&f.site(), "player", json!({"id":id})).await.is_err());
}

#[tokio::test]
async fn apprj_rechecks_the_composed_parser_origin_before_network_access() {
    let f = Fixture::new().await;
    let mut site = f.site();
    site["ext"] = json!("http://127.0.0.1");
    let port = url::Url::parse(&f.base).unwrap().port().unwrap();
    let payload = json!({"parsers":["http://127.0.0.1"],"url":format!(":{port}/app/parser/second?url=opaque"),"ua":"fixture-agent"});
    let token = format!(
        "apprj:{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap())
    );
    assert!(f.call(&site, "player", json!({"id":token})).await.is_err());
    assert!(f.recorded().is_empty());
}

#[tokio::test]
async fn apprj_rejects_malformed_payloads_and_bounds_lists_and_playback_inputs() {
    let f = Fixture::new().await;
    for tid in ["bad-json", "missing", "too-many"] {
        assert!(
            f.call(&f.site(), "category", json!({"tid":tid}))
                .await
                .is_err(),
            "accepted {tid}"
        );
    }
    for id in ["missing", "too-many", "bad-episode", "too-many-parsers"] {
        assert!(
            f.call(&f.site(), "detail", json!({"ids":[id]}))
                .await
                .is_err(),
            "accepted {id}"
        );
    }
    let before = f.recorded().len();
    for (method, params) in [
        ("category", json!({"tid":"1","extend":[]})),
        ("category", json!({"tid":"1","pg":0})),
        ("search", json!({"key":""})),
        ("detail", json!({"ids":[1,2]})),
        ("player", json!({"id":"apprj:not-base64"})),
        ("player", json!({"id":"a|b|c|d"})),
        ("player", json!({"id":"|file:///unsafe||title|1"})),
    ] {
        assert!(f.call(&f.site(), method, params).await.is_err());
    }
    assert_eq!(f.recorded().len(), before);
}

#[tokio::test]
async fn apprj_requires_raw_http_ext_and_exact_class_identity() {
    let f = Fixture::new().await;
    let mut site = f.site();
    for ext in [
        json!({"url":f.base}),
        json!("file:///unsafe"),
        json!("https://fixture.invalid/?secret=x"),
        json!(""),
    ] {
        site["ext"] = ext;
        assert!(f.call(&site, "init", json!({})).await.is_err());
    }
    site = f.site();
    site["spiderClass"] = json!("com.github.catvod.spider.AppRj");
    assert!(native_manifest(&site).is_none());
    assert!(f.recorded().is_empty());
}

#[tokio::test]
async fn apprj_cancel_and_timeout_do_not_poison_the_adapter_session() {
    let f = Fixture::new().await;
    let site = f.site();
    let cancel = CancellationToken::new();
    let request = f
        .spider
        .call(&site, "detail", json!({"ids":["slow"]}), 5.0, &cancel);
    let cancellation = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(request, cancellation);
    assert!(result.unwrap_err().to_string().contains("取消"));
    assert_eq!(
        f.call(&site, "home", json!({})).await.unwrap()["class"][0]["type_id"],
        "1"
    );
    assert!(
        f.spider
            .call(
                &site,
                "detail",
                json!({"ids":["slow"]}),
                1.0,
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert_eq!(
        f.call(&site, "search", json!({"key":"恢复"}))
            .await
            .unwrap()["list"][0]["vod_id"],
        "44"
    );
}
