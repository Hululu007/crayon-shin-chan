use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use crayon_core::{
    http::Net,
    spider::{Spider, native_manifest, native_supported},
    storage::Store,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

// Public dummy material, independent of any installed subscription.
const KEY: &[u8; 16] = b"1234567890abcdef";
const DIRECT: &str = "https://media.invalid/direct.mp4?sig=a%2Fb+keep";
const RESOLVED: &str = "https://media.invalid/resolved.m3u8?sig=a%2Fb+keep";
const API: &str = "/api.php/qijiappapi.index/";
fn encrypt(raw: &str) -> String {
    STANDARD.encode(
        cbc::Encryptor::<aes::Aes128>::new(KEY.into(), KEY.into())
            .encrypt_padded_vec_mut::<Pkcs7>(raw.as_bytes()),
    )
}
fn envelope(data: Value) -> Value {
    json!({"data":encrypt(&data.to_string())})
}
fn decrypt(raw: &str) -> String {
    String::from_utf8(
        cbc::Decryptor::<aes::Aes128>::new(KEY.into(), KEY.into())
            .decrypt_padded_vec_mut::<Pkcs7>(&STANDARD.decode(raw).unwrap())
            .unwrap(),
    )
    .unwrap()
}
#[derive(Clone)]
struct Call {
    method: Method,
    uri: String,
    body: String,
    headers: HeaderMap,
}
struct Fixture {
    base: String,
    calls: Arc<Mutex<Vec<Call>>>,
    responses: Arc<Mutex<HashMap<String, Value>>>,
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
        let calls = Arc::new(Mutex::new(Vec::new()));
        let responses = Arc::new(Mutex::new(HashMap::<String, Value>::new()));
        let app=Router::new().fallback(any({let calls=calls.clone();let responses=responses.clone();let base=base.clone();move |method:Method,uri:Uri,headers:HeaderMap,body:Bytes| {
            let calls=calls.clone();let responses=responses.clone();let base=base.clone();async move {
                calls.lock().unwrap().push(Call{method,uri:uri.to_string(),body:String::from_utf8(body.to_vec()).unwrap(),headers});
                if uri.path()=="/pool.txt" {return format!("{base}\nhttps://must-not-probe.invalid\n").into_response();}
                if uri.path()=="/invalid-pool.txt" {return format!("not-a-url\n{base}\n").into_response();}
                if uri.path()=="/large-pool.txt" {return "x".repeat(64*1024+1).into_response();}
                if uri.path()=="/oversize" {return "x".repeat(8*1024*1024+1).into_response();}
                if uri.path()=="/redirect" {return (StatusCode::FOUND,[("Location","https://untrusted.invalid/parser?url=private")]).into_response();}
                if uri.path().starts_with("/slow/") {tokio::time::sleep(Duration::from_secs(3)).await;}
                if let Some(value)=responses.lock().unwrap().get(uri.path()).cloned() {return axum::Json(value).into_response();}
                if uri.path()=="/parser" {return axum::Json(json!({"url":RESOLVED})).into_response();}
                if uri.path()=="/nested-parser" {return axum::Json(json!({"data":{"url":RESOLVED}})).into_response();}
                if uri.path()=="/html-parser" {return format!("<script>var play={{\"url\":{}}};</script>",json!(RESOLVED)).into_response();}
                let endpoint=uri.path().trim_start_matches("/slow").trim_start_matches("/app").strip_prefix(API).unwrap_or("");
                let data=match endpoint {
                    "initV120"=>json!({"type_list":[{"type_id":1,"type_name":"电影","filter_type_list":[{"name":"sort","list":["最新","最热"]}]}],"recommend_list":[{"vod_id":42,"vod_name":"原生影片","vod_pic":"cover.jpg","vod_remarks":"2集"}]}),
                    "typeFilterVodList"=>json!({"recommend_list":[{"vod_id":43,"vod_name":"第二页"}]}),
                    "searchList"=>json!({"search_list":[]}),
                    "vodDetail"=>json!({"vod":{"vod_name":"原生影片","vod_actor":"演员甲","vod_year":2026,"vod_content":"介绍"},"vod_play_list":[
                        {"player_info":{"show":"线路甲","parse":"parser-code"},"urls":[
                            {"name":"第1集","url":"opaque+raw&url=保留","token":"token+slash/","nid":1},
                            {"name":"第2集","url":DIRECT,"nid":2},
                            {"name":"第3集","url":"opaque","parse_api_url":format!("{base}/parser?url=opaque"),"nid":3}]},
                        {"player_info":{"show":"线路甲","parse":"second"},"urls":[{"name":"特别篇","url":DIRECT,"nid":4}]}]}),
                    "vodParse"=>json!({"json":json!({"url":RESOLVED}).to_string()}),
                    _=>return (StatusCode::NOT_FOUND,"unknown fixture").into_response(),
                }; axum::Json(envelope(data)).into_response()
            }
        }}));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let spider = Spider::new(
            Arc::new(Store::open(folder.path()).unwrap()),
            Net::new().unwrap(),
        );
        Self {
            base,
            calls,
            responses,
            spider,
            task,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"appqi-fixture","spiderClass":"com.github.catvod.spider.AppQi","jar":"must-not-load-java.jar","ext":format!("{}|1234567890abcdef|fixture-agent",self.base)})
    }
    async fn call(&self, site: &Value, method: &str, params: Value) -> anyhow::Result<Value> {
        assert!(
            native_supported(site),
            "AppQi must route to Rust before any plugin execution"
        );
        self.spider
            .call(site, method, params, 5.0, &CancellationToken::new())
            .await
    }
    fn data(&self, endpoint: &str, value: Value) {
        self.responses
            .lock()
            .unwrap()
            .insert(format!("{API}{endpoint}"), envelope(value));
    }
    fn raw(&self, endpoint: &str, value: Value) {
        self.responses
            .lock()
            .unwrap()
            .insert(format!("{API}{endpoint}"), value);
    }
    async fn episode(&self, index: usize) -> String {
        let detail = self
            .call(&self.site(), "detail", json!({"ids":["42"]}))
            .await
            .unwrap();
        detail["list"][0]["vod_play_url"]
            .as_str()
            .unwrap()
            .split("$$$")
            .next()
            .unwrap()
            .split('#')
            .nth(index)
            .unwrap()
            .split_once('$')
            .unwrap()
            .1
            .to_owned()
    }
}

#[test]
fn appqi_registers_only_the_exact_cached_class_and_redacts_its_manifest() {
    let site = json!({"spiderClass":"com.github.catvod.spider.AppQi","ext":"https://fixture.invalid|1234567890abcdef|fixture-agent"});
    assert!(native_supported(&site));
    let manifest = native_manifest(&site).unwrap();
    assert_eq!(manifest["id"], "appqi");
    assert_eq!(manifest["liveVerified"], false);
    assert_eq!(
        manifest["configuredOrigins"],
        json!(["https://fixture.invalid"])
    );
    assert!(!manifest.to_string().contains("1234567890abcdef"));
    for class in [
        "AppQi",
        "com.github.catvod.spider.AppQI",
        "com.github.catvod.spider.AppQi2",
    ] {
        assert!(!native_supported(&json!({"spiderClass":class})));
    }
}

#[tokio::test]
async fn appqi_uses_cached_pipe_aes_protocol_for_home_category_search_and_all_detail_lines() {
    let f = Fixture::new().await;
    let site = f.site();
    let home = f.call(&site, "home", json!({})).await.unwrap();
    assert_eq!(home["class"][0]["type_id"], "1");
    assert_eq!(home["list"][0]["vod_name"], "原生影片");
    assert!(
        home.get("filters").is_none(),
        "cached pipe AppQi has no filter protocol"
    );
    assert_eq!(
        f.call(&site, "homeVideo", json!({})).await.unwrap()["list"][0]["vod_id"],
        "42"
    );
    let category = f
        .call(
            &site,
            "category",
            json!({"tid":"1","pg":2,"extend":{"sort":"最热"}}),
        )
        .await
        .unwrap();
    assert_eq!(category["list"][0]["vod_id"], "43");
    assert!(category.get("pagecount").is_none());
    assert_eq!(
        f.call(&site, "search", json!({"key":"原生+词"}))
            .await
            .unwrap()["list"],
        json!([])
    );
    let detail = f
        .call(&site, "detail", json!({"ids":["42"]}))
        .await
        .unwrap();
    assert_eq!(detail["list"][0]["vod_actor"], "演员甲");
    assert_eq!(detail["list"][0]["vod_year"], "2026");
    assert_eq!(detail["list"][0]["vod_play_from"], "线路甲$$$线路甲+1");
    assert_eq!(
        detail["list"][0]["vod_play_url"]
            .as_str()
            .unwrap()
            .matches("$appqi:")
            .count(),
        4
    );
    let calls = f.calls.lock().unwrap();
    for call in calls.iter() {
        assert_eq!(call.method, Method::POST);
        assert!(
            call.headers["content-type"]
                .to_str()
                .unwrap()
                .starts_with("application/json")
        );
        assert_eq!(call.headers["user-agent"], "fixture-agent");
        for name in [
            "app-user-token",
            "app-api-verify-sign",
            "app-user-device-id",
            "app-version-code",
        ] {
            assert!(!call.headers.contains_key(name));
        }
        if call.uri.ends_with("initV120") {
            assert_eq!(call.body, "{}");
        }
        if call.uri.contains("typeFilterVodList") {
            assert_eq!(call.uri, format!("{API}typeFilterVodList?page=2"));
            assert_eq!(
                serde_json::from_str::<Value>(&call.body).unwrap(),
                json!({"type_id":"1"})
            );
        }
        if call.uri.ends_with("searchList") {
            assert_eq!(
                serde_json::from_str::<Value>(&call.body).unwrap(),
                json!({"type_id":0,"keywords":"原生+词","page":1})
            );
        }
    }
}

#[tokio::test]
async fn appqi_source_danmaku_metadata_survives_every_player_branch() {
    let f = Fixture::new().await;
    let site = f.site();
    for episode in 0..3 {
        let played = f
            .call(&site, "player", json!({"id":f.episode(episode).await}))
            .await
            .unwrap();
        assert_eq!(
            played["sourceDanmaku"],
            json!({"kind":"match","title":"原生影片","index":(episode+1).to_string(),"vodUrl":""})
        );
    }
    let legacy_ids = [
        format!("{DIRECT}|旧片名|7"),
        format!("{}/parser?url=opaque|旧片名|7", f.base),
        format!(
            "parse_api=parser-code&url={}&token=token|旧片名|7",
            encrypt("opaque")
        ),
    ];
    for id in legacy_ids {
        let played = f.call(&site, "player", json!({"id":id})).await.unwrap();
        assert_eq!(
            played["sourceDanmaku"],
            json!({"kind":"match","title":"旧片名","index":"7","vodUrl":""})
        );
    }
    let payload = json!({"url":"opaque","parse_api":format!("{}/nested-parser?key=fixture",f.base),"token":"token","vod_name":"原生影片","nid":"8"});
    let played = f
        .call(
            &site,
            "player",
            json!({"id":format!("appqi:{}",URL_SAFE_NO_PAD.encode(payload.to_string()))}),
        )
        .await
        .unwrap();
    assert_eq!(
        played["sourceDanmaku"],
        json!({"kind":"match","title":"原生影片","index":"8","vodUrl":""})
    );
    assert!(
        f.call(&site, "player", json!({"id":DIRECT}))
            .await
            .unwrap()
            .get("sourceDanmaku")
            .is_none()
    );
}

#[tokio::test]
async fn appqi_direct_media_parse_api_url_is_resolved_locally_before_parser_origin_check() {
    let f = Fixture::new().await;
    f.data(
        "vodDetail",
        json!({"vod":{"vod_name":"本地直连"},"vod_play_list":[{"player_info":{"show":"直连","parse":"unused-parser-code"},"urls":[{"name":"正片","url":"opaque","parse_api_url":DIRECT,"nid":4}]}]}),
    );
    let site = f.site();
    let id = f.episode(0).await;
    let before = f.calls.lock().unwrap().len();
    let played = f.call(&site, "player", json!({"id":id})).await.unwrap();
    assert_eq!(played["parse"], 0);
    assert_eq!(played["url"], DIRECT);
    assert_eq!(played["header"], json!({"User-Agent":"fixture-agent"}));
    assert_eq!(
        played["sourceDanmaku"],
        json!({"kind":"match","title":"本地直连","index":"4","vodUrl":""})
    );
    assert_eq!(
        f.calls.lock().unwrap().len(),
        before,
        "a media parse_api_url must not contact the parser or vodParse"
    );
    for raw in [
        "https://untrusted.invalid/parser.mp4?url=opaque",
        "https://untrusted.invalid/parser.m3u8?key=private-parser-key",
    ] {
        let payload = json!({"url":"opaque","parser":raw});
        let error = f
            .call(
                &site,
                "player",
                json!({"id":format!("appqi:{}",URL_SAFE_NO_PAD.encode(payload.to_string()))}),
            )
            .await
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("外部解析"), "{message}");
        assert!(!message.contains("private-parser-key"));
        assert_eq!(f.calls.lock().unwrap().len(), before);
    }
}

#[tokio::test]
async fn appqi_resolves_direct_source_parser_and_form_vodparse_without_fake_media() {
    let f = Fixture::new().await;
    let mut site = f.site();
    site["header"] = json!({"Cookie":"private=fixture","Authorization":"Bearer fixture","X-Source-Secret":"fixture-secret"});
    let parsed = f
        .call(&site, "player", json!({"id":f.episode(0).await}))
        .await
        .unwrap();
    assert_eq!(parsed["url"], RESOLVED);
    assert_eq!(parsed["parse"], 0);
    let direct = f
        .call(&site, "player", json!({"id":f.episode(1).await}))
        .await
        .unwrap();
    assert_eq!(direct["url"], DIRECT);
    let parser = f
        .call(&site, "player", json!({"id":f.episode(2).await}))
        .await
        .unwrap();
    assert_eq!(parser["url"], RESOLVED);
    assert_eq!(parser["header"], json!({"User-Agent":"fixture-agent"}));
    for value in [parsed, direct, parser] {
        assert!(!value.to_string().contains("private=fixture"));
        assert!(value.get("danmaku").is_none());
    }
    let calls = f.calls.lock().unwrap();
    let call = calls.iter().find(|c| c.uri.ends_with("vodParse")).unwrap();
    assert!(
        call.headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("application/x-www-form-urlencoded")
    );
    let fields = url::form_urlencoded::parse(call.body.as_bytes())
        .into_owned()
        .collect::<HashMap<_, _>>();
    assert_eq!(fields["parse_api"], "parser-code");
    assert_eq!(fields["token"], "token+slash/");
    assert_eq!(decrypt(&fields["url"]), "opaque+raw&url=保留");
    for name in [
        "cookie",
        "authorization",
        "x-source-secret",
        "app-api-verify-sign",
    ] {
        assert!(
            !calls
                .iter()
                .find(|c| c.uri.starts_with("/parser"))
                .unwrap()
                .headers
                .contains_key(name)
        );
    }
}

#[tokio::test]
async fn appqi_discovers_only_the_first_line_once_and_keeps_the_default_ua() {
    let f = Fixture::new().await;
    let mut site = f.site();
    site["ext"] = json!(format!("{}/pool.txt|1234567890abcdef", f.base));
    for _ in 0..2 {
        assert_eq!(
            f.call(&site, "home", json!({})).await.unwrap()["class"][0]["type_id"],
            "1"
        );
    }
    {
        let calls = f.calls.lock().unwrap();
        assert_eq!(calls.iter().filter(|c| c.uri == "/pool.txt").count(), 1);
        assert!(calls.iter().all(|c| c.method != Method::HEAD));
        assert!(
            calls
                .iter()
                .all(|c| c.headers["user-agent"] == "okhttp/3.14.9")
        );
    }
    site["ext"] = json!(format!("{}/invalid-pool.txt|1234567890abcdef", f.base));
    let err = f.call(&site, "home", json!({})).await.unwrap_err();
    assert!(format!("{err:#}").contains("发布"));
}

#[tokio::test]
async fn appqi_discovery_never_reauthorizes_configured_credentials_to_another_origin() {
    let f = Fixture::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let publish = format!(
        "http://{}/pool.txt?revision=1",
        listener.local_addr().unwrap()
    );
    let recorded = Arc::new(Mutex::new(None));
    let app = Router::new().fallback(any({
        let base = f.base.clone();
        let recorded = recorded.clone();
        move |headers: HeaderMap| {
            let base = base.clone();
            *recorded.lock().unwrap() = Some(headers);
            async move { base }
        }
    }));
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut site = f.site();
    site["ext"] = json!(format!("{publish}|1234567890abcdef"));
    site["header"] = json!({"Cookie":"private=fixture","Authorization":"Bearer fixture","X-Source-Secret":"fixture-secret"});
    let result = f.call(&site, "home", json!({})).await;
    task.abort();
    assert_eq!(result.unwrap()["class"][0]["type_id"], "1");
    let calls = f.calls.lock().unwrap();
    let recorded = recorded.lock().unwrap();
    for headers in [&calls[0].headers, recorded.as_ref().unwrap()] {
        for name in ["cookie", "authorization", "x-source-secret"] {
            assert!(!headers.contains_key(name), "must not reauthorize {name}");
        }
    }
}

#[tokio::test]
async fn appqi_explicit_api_origin_and_native_fixture_override_remain_scoped() {
    let f = Fixture::new().await;
    let mut site = f.site();
    site["native"] = json!({"baseUrl":format!("{}/app",f.base)});
    site["header"] = json!({"Cookie":"private=fixture","Authorization":"Bearer fixture"});
    assert_eq!(
        f.call(&site, "home", json!({})).await.unwrap()["list"][0]["vod_id"],
        "42"
    );
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls[0].headers["cookie"], "private=fixture");
    assert_eq!(calls[0].headers["authorization"], "Bearer fixture");
    assert_eq!(calls[0].uri, format!("/app{API}initV120"));
}

#[tokio::test]
async fn appqi_rejects_invalid_configuration_without_network_or_secret_echo() {
    let f = Fixture::new().await;
    for ext in [
        json!("https://fixture.invalid|private-short"),
        json!("https://fixture.invalid|1234567890abcdef|ua|private-extra"),
        json!("https://fixture.invalid|"),
        json!("https://user:private-password@fixture.invalid|1234567890abcdef"),
        json!("file:///private-path|1234567890abcdef"),
        json!({"url":"https://fixture.invalid","dataKey":"1234567890abcdef"}),
        json!("x".repeat(64 * 1024 + 1)),
    ] {
        let mut site = f.site();
        site["ext"] = ext;
        let err = f.call(&site, "home", json!({})).await.unwrap_err();
        let msg = format!("{err:#}");
        for secret in ["private-", "1234567890abcdef", "Java"] {
            assert!(!msg.contains(secret), "{msg}");
        }
    }
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn appqi_reports_envelope_aes_json_and_missing_field_errors() {
    let f = Fixture::new().await;
    let site = f.site();
    for (value, expected) in [
        (json!({"code":403,"msg":"private-error"}), "接口"),
        (json!({}), "data"),
        (json!({"data":"bad cipher"}), "AES"),
        (json!({"data":STANDARD.encode([0u8;16])}), "AES"),
        (json!({"data":encrypt("not JSON")}), "JSON"),
    ] {
        f.raw("initV120", value);
        let err = f.call(&site, "home", json!({})).await.unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains(expected), "{msg}");
        assert!(!msg.contains("private-error"));
    }
    for value in [
        json!({}),
        json!({"type_list":[],"recommend_list":[]}),
        json!({"type_list":[{"type_id":1}],"recommend_list":[]}),
        json!({"type_list":[{"type_id":1,"type_name":"电影"}],"recommend_list":[{"vod_id":1}]}),
    ] {
        f.data("initV120", value);
        assert!(f.call(&site, "home", json!({})).await.is_err());
    }
    for value in [
        json!({}),
        json!({"vod":{"vod_name":"title"}}),
        json!({"vod":{"vod_name":"title"},"vod_play_list":[]}),
    ] {
        f.data("vodDetail", value);
        assert!(
            f.call(&site, "detail", json!({"ids":["42"]}))
                .await
                .is_err()
        );
    }
    f.data("vodParse", json!({"json":"{}"}));
    let id = format!(
        "parse_api=code&url={}&token=token|title|1",
        encrypt("opaque")
    );
    assert!(f.call(&site, "player", json!({"id":id})).await.is_err());
}

#[tokio::test]
async fn appqi_bounds_lists_lines_episodes_encoded_ids_and_publication_responses() {
    let f = Fixture::new().await;
    let site = f.site();
    f.data(
        "initV120",
        json!({"recommend_list":vec![json!({"vod_id":1,"vod_name":"title"});20001],"type_list":[]}),
    );
    assert!(
        format!(
            "{:#}",
            f.call(&site, "homeVideo", json!({})).await.unwrap_err()
        )
        .contains("预算")
    );
    f.data(
        "initV120",
        json!({"recommend_list":[],"type_list":vec![json!({"type_id":1,"type_name":"电影"});513]}),
    );
    assert!(f.call(&site, "home", json!({})).await.is_err());
    let group =
        json!({"player_info":{"show":"line","parse":"code"},"urls":[{"name":"1","url":DIRECT}]});
    f.data(
        "vodDetail",
        json!({"vod":{"vod_name":"title"},"vod_play_list":vec![group.clone();129]}),
    );
    assert!(
        f.call(&site, "detail", json!({"ids":["42"]}))
            .await
            .is_err()
    );
    let mut big_group = group.clone();
    big_group["urls"] = json!(vec![json!({"name":"1","url":DIRECT}); 20001]);
    f.data(
        "vodDetail",
        json!({"vod":{"vod_name":"title"},"vod_play_list":[big_group]}),
    );
    assert!(
        f.call(&site, "detail", json!({"ids":["42"]}))
            .await
            .is_err()
    );
    let mut big_group = group;
    big_group["urls"][0]["url"] = json!("x".repeat(64 * 1024));
    f.data(
        "vodDetail",
        json!({"vod":{"vod_name":"title"},"vod_play_list":[big_group]}),
    );
    assert!(
        f.call(&site, "detail", json!({"ids":["42"]}))
            .await
            .is_err()
    );
    let mut site = site;
    site["ext"] = json!(format!("{}/large-pool.txt|1234567890abcdef", f.base));
    assert!(f.call(&site, "home", json!({})).await.is_err());
    let error = f
        .call(
            &f.site(),
            "player",
            json!({"id":format!("{}/oversize?url=x|title|1",f.base)}),
        )
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("8MB"));
}

#[tokio::test]
async fn appqi_accepts_legacy_ids_and_source_json_variants_but_rejects_foreign_parsers() {
    let f = Fixture::new().await;
    let site = f.site();
    for id in [
        format!("{DIRECT}|title|2"),
        format!(
            "parse_api=parser-code&url={}&token=token|title|1",
            encrypt("opaque")
        ),
        format!("{}/parser?url=opaque|title|1", f.base),
        format!("{}/html-parser?url=opaque|title|1", f.base),
    ] {
        let played = f.call(&site, "player", json!({"id":id})).await.unwrap();
        assert_eq!(played["parse"], 0);
    }
    let payload = json!({"url":"opaque","parse_api":format!("{}/nested-parser?key=fixture",f.base),"token":"token"});
    assert_eq!(
        f.call(
            &site,
            "player",
            json!({"id":format!("appqi:{}",URL_SAFE_NO_PAD.encode(payload.to_string()))})
        )
        .await
        .unwrap()["url"],
        RESOLVED
    );
    for id in [
        "appqi:!bad".to_owned(),
        "appqi:e30".to_owned(),
        "not-a-player-id".to_owned(),
        "x".repeat(64 * 1024 + 1),
        "https://third-party.invalid/parser?url=private|title|1".to_owned(),
    ] {
        let err = f.call(&site, "player", json!({"id":id})).await.unwrap_err();
        let msg = format!("{err:#}");
        assert!(!msg.contains("private"));
        assert!(!msg.contains("Java"));
    }
    let mut payload =
        json!({"url":"opaque","parser":"https://third-party.invalid/parser?url=private"});
    assert!(
        f.call(
            &site,
            "player",
            json!({"id":format!("appqi:{}",URL_SAFE_NO_PAD.encode(payload.to_string()))})
        )
        .await
        .is_err()
    );
    payload["parser"] = json!(format!("{}/redirect?url=x", f.base));
    assert!(
        format!(
            "{:#}",
            f.call(
                &site,
                "player",
                json!({"id":format!("appqi:{}",URL_SAFE_NO_PAD.encode(payload.to_string()))})
            )
            .await
            .unwrap_err()
        )
        .contains("跨域")
    );
    for (method, params) in [
        ("search", json!({"key":"x","pg":2})),
        ("search", json!({"key":""})),
        ("category", json!({"tid":""})),
        ("category", json!({"tid":"1","pg":0})),
        ("detail", json!({"ids":[]})),
    ] {
        assert!(f.call(&site, method, params).await.is_err());
    }
}

#[tokio::test]
async fn appqi_lifecycle_cancellation_timeout_and_destroy_abort_pending_rust_requests() {
    let f = Fixture::new().await;
    let mut site = f.site();
    assert_eq!(
        f.call(&site, "init", json!({})).await.unwrap()["initialized"],
        true
    );
    assert!(f.calls.lock().unwrap().is_empty());
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = f
        .spider
        .call(&site, "home", json!({}), 5.0, &cancel)
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("取消"));
    assert!(f.calls.lock().unwrap().is_empty());
    site["native"] = json!({"baseUrl":format!("{}/slow",f.base)});
    let cancel = CancellationToken::new();
    let pending = f.spider.call(&site, "home", json!({}), 5.0, &cancel);
    let cancel_request = async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        loop {
            if !f.calls.lock().unwrap().is_empty() {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline);
            tokio::task::yield_now().await;
        }
        cancel.cancel();
    };
    let (cancelled, ()) = tokio::join!(pending, cancel_request);
    assert!(format!("{:#}", cancelled.unwrap_err()).contains("取消"));
    let started = tokio::time::Instant::now();
    let err = f
        .spider
        .call(&site, "home", json!({}), 1.0, &CancellationToken::new())
        .await
        .unwrap_err();
    let diagnostic = format!("{err:#}");
    assert!(
        diagnostic.contains("超时") || diagnostic.contains("operation timed out"),
        "{diagnostic}"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    let prior_calls = f.calls.lock().unwrap().len();
    let call = f.call(&site, "home", json!({}));
    let destroy = async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        loop {
            if f.calls.lock().unwrap().len() > prior_calls {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline);
            tokio::task::yield_now().await;
        }
        f.call(&site, "destroy", json!({})).await.unwrap()
    };
    let (result, destroyed) = tokio::join!(call, destroy);
    assert!(format!("{:#}", result.unwrap_err()).contains("销毁"));
    assert_eq!(destroyed["destroyed"], true);
    assert_eq!(
        f.call(&site, "destroy", json!({})).await.unwrap()["destroyed"],
        false
    );
}
