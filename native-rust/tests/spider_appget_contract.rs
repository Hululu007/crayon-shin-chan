use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, Uri},
    response::IntoResponse,
    routing::any,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use crayon_core::{
    http::Net,
    spider::{Spider, native_manifest},
    storage::Store,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

// Dummy protocol material; never copied from an installed subscription.
const KEY: &[u8; 16] = b"1234567890abcdef";
const IV: &[u8; 16] = b"abcdef1234567890";
const STATIC_MEDIA: &str = "https://media.invalid/static.m3u8?sig=a%2Fb+keep";

fn player_id(payload: Value) -> String {
    format!("appget:{}", URL_SAFE_NO_PAD.encode(payload.to_string()))
}

fn legacy_player_id(parser: &str, raw: &str) -> String {
    let encrypted = STANDARD.encode(
        cbc::Encryptor::<aes::Aes128>::new(KEY.into(), IV.into())
            .encrypt_padded_vec_mut::<Pkcs7>(raw.as_bytes()),
    );
    format!("parse_api={parser}&url={encrypted}&token=private-play-token|旧标题|7")
}

fn envelope(value: Value) -> Value {
    json!({"data":STANDARD.encode(cbc::Encryptor::<aes::Aes128>::new(KEY.into(), IV.into()).encrypt_padded_vec_mut::<Pkcs7>(value.to_string().as_bytes()))})
}
fn decrypt(encoded: &str) -> String {
    let bytes = STANDARD.decode(encoded).unwrap();
    String::from_utf8(
        cbc::Decryptor::<aes::Aes128>::new(KEY.into(), IV.into())
            .decrypt_padded_vec_mut::<Pkcs7>(&bytes)
            .unwrap(),
    )
    .unwrap()
}
type Calls = Arc<Mutex<Vec<(Method, String, String, HeaderMap)>>>;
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
        let app=Router::new().fallback(any({let calls=calls.clone();let base=base.clone();move |method:Method,uri:Uri,headers:HeaderMap,body:Bytes|{
            let calls=calls.clone();let base=base.clone();async move {
                let body=String::from_utf8(body.to_vec()).unwrap();
                calls.lock().unwrap().push((method.clone(),uri.to_string(),body.clone(),headers.clone()));
                if uri.path()=="/pool.txt" { return format!("not a url\n{base}/pipe\n{base}/must-not-probe\n").into_response(); }
                if uri.path()=="/pipe/api.php/getappapi.index/initV119" {
                    assert_eq!(method,Method::POST);
                    assert_eq!(body,"{}");
                    assert!(headers["content-type"].to_str().unwrap().starts_with("application/json"));
                    assert_eq!(headers["app-user-device-id"],"");
                    assert_eq!(headers["app-version-code"],"");
                    assert!(!headers.contains_key("app-user-token"));
                    let signature=STANDARD.decode(headers["app-api-verify-sign"].to_str().unwrap()).unwrap();
                    let signature=cbc::Decryptor::<aes::Aes128>::new(KEY.into(),KEY.into()).decrypt_padded_vec_mut::<Pkcs7>(&signature).unwrap();
                    assert_eq!(std::str::from_utf8(&signature).unwrap(),headers["app-api-verify-time"].to_str().unwrap());
                    let data=json!({"type_list":[{"type_id":7,"type_name":"地址池分类"}],"recommend_list":[]});
                    return axum::Json(json!({"data":STANDARD.encode(cbc::Encryptor::<aes::Aes128>::new(KEY.into(),KEY.into()).encrypt_padded_vec_mut::<Pkcs7>(data.to_string().as_bytes()))})).into_response();
                }
                if uri.path()=="/discovery" { return format!("not a url\n{base}/unavailable\n{base}/app\n").into_response(); }
                if uri.path()=="/unavailable" { return (axum::http::StatusCode::SERVICE_UNAVAILABLE,"down").into_response(); }
                if uri.path()=="/app/" && method==Method::HEAD { return "".into_response(); }
                if uri.path()=="/app/parser" { assert!(!headers.contains_key("app-user-token"));return axum::Json(json!({"url":"https://media.invalid/parser.m3u8?sig=a%2Fb+keep"})).into_response(); }
                if uri.path()=="/app/static-parser" { return axum::Json(json!({"url":STATIC_MEDIA})).into_response(); }
                if uri.path()=="/app/nested-parser" { return axum::Json(json!({"data":{"url":STATIC_MEDIA}})).into_response(); }
                if uri.path()=="/app/empty-parser" { return axum::Json(json!({"data":{}})).into_response(); }
                if uri.path()=="/app/invalid-parser" { return "{not-json".into_response(); }
                if uri.path()=="/app/unsafe-parser" { return axum::Json(json!({"url":"javascript:alert(1)"})).into_response(); }
                if uri.path()=="/app/redirect-parser" {
                    let query=url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()).into_owned().collect::<HashMap<_,_>>();
                    return (axum::http::StatusCode::FOUND,[("Location",query["to"].clone())]).into_response();
                }
                let endpoint=uri.path().strip_prefix("/app/api.php/getappapi.index/").unwrap_or("");
                if endpoint.is_empty() { return (axum::http::StatusCode::NOT_FOUND,"unknown").into_response(); }
                assert_eq!(method,Method::POST);
                assert_eq!(headers["app-user-device-id"],"fixture-device");
                assert_eq!(headers["app-version-code"],"119");
                assert_eq!(headers["app-user-token"],"fixture-token");
                assert_eq!(headers["app-ui-mode"],"light");
                assert!(headers["app-api-verify-time"].to_str().unwrap().parse::<u64>().unwrap()>0);
                assert_eq!(decrypt(headers["app-api-verify-sign"].to_str().unwrap()),headers["app-api-verify-time"].to_str().unwrap());
                let content_type=if endpoint=="vodParse"{"application/x-www-form-urlencoded"}else{"application/json"};
                assert!(headers["content-type"].to_str().unwrap().starts_with(content_type));
                let data=match endpoint {
                    "initV119"=>{assert_eq!(body,"{}");json!({"type_list":[{"type_id":1,"type_name":"电影","filter_type_list":[{"name":"class","list":["全部","动作"]},{"name":"sort","list":["最新","最热"]}]},{"type_id":2,"type_name":"剧集"}],"recommend_list":[{"vod_id":42,"vod_name":"原生影片","vod_pic":"cover.jpg","vod_remarks":"2集"}]})},
                    "typeFilterVodList"=>{let v:Value=serde_json::from_str(&body).unwrap();assert_eq!(v["page"],"2");assert_eq!(v["type_id"],"1");assert_eq!(v["sort"],"最热");assert_eq!(v["class"],"动作");assert_eq!(uri.query(),Some("page=2"));json!({"recommend_list":[{"vod_id":"43","vod_name":"第二页"}]})},
                    "searchList"=>{let v:Value=serde_json::from_str(&body).unwrap();assert_eq!(v,json!({"type_id":0,"keywords":"原生+词","page":1}));json!({"search_list":[]})},
                    "vodDetail"=>{
                        let v:Value=serde_json::from_str(&body).unwrap();
                        if v["vod_id"]=="malformed" { return axum::Json(json!({"data":"bad cipher"})).into_response(); }
                        if v["vod_id"]=="missing" { return axum::Json(envelope(json!({"vod":{"vod_name":"missing"}}))).into_response(); }
                        if v["vod_id"]=="non-http-parser" { return axum::Json(envelope(json!({"vod":{"vod_name":"非HTTP解析提示"},"vod_play_list":[{"player_info":{"show":"线路甲","parse":"parser-code"},"urls":[{"name":"第1集","url":"opaque+raw&url=保留","parse_api_url":"not-an-http-parser","token":"token+slash/"}]}]}))).into_response(); }
                        json!({"vod":{"vod_id":"42","vod_name":"原生影片","vod_actor":"演员甲","vod_year":2026,"vod_content":"介绍"},"vod_play_list":[{"player_info":{"show":"线路甲","parse":"parser-code"},"urls":[{"name":"第1集","url":"opaque+raw&url=保留","token":"token+slash/","nid":1},{"name":"第2集","url":"https://media.invalid/direct.mp4?sig=a%2Fb+keep","parse_api_url":"","nid":2},{"name":"第3集","url":"opaque","parse_api_url":format!("{base}/app/parser?url=opaque"),"nid":3}]}]})
                    },
                    "vodParse"=>{
                        let fields=url::form_urlencoded::parse(body.as_bytes()).into_owned().collect::<HashMap<_,_>>();
                        if fields["parse_api"].starts_with("http") { return (axum::http::StatusCode::BAD_REQUEST,"static parser requires GET").into_response(); }
                        assert_eq!(fields["parse_api"],"parser-code");assert_eq!(fields["token"],"token+slash/");assert_eq!(decrypt(&fields["url"]),"opaque+raw&url=保留");
                        assert_eq!(decrypt(headers["app-api-verify-sign"].to_str().unwrap()),headers["app-api-verify-time"].to_str().unwrap());
                        json!({"json":json!({"url":"https://media.invalid/resolved.m3u8?sig=a%2Fb+keep"}).to_string()})
                    },
                    _=>return (axum::http::StatusCode::NOT_FOUND,"unknown endpoint").into_response(),
                };
                axum::Json(envelope(data)).into_response()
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
            spider,
            task,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"appget-fixture","spiderClass":"com.github.catvod.spider.AppGet","jar":"missing-java-must-not-load.jar","ext":{"url":format!("{}/app",self.base),"dataKey":"1234567890abcdef","dataIv":"abcdef1234567890","deviceId":"fixture-device","version":"119","ua":"fixture-agent","token":"fixture-token"}})
    }
    async fn call(&self, site: &Value, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(site, method, params, 5.0, &CancellationToken::new())
            .await
    }
    async fn episode(&self, index: usize) -> String {
        let detail = self
            .call(&self.site(), "detail", json!({"ids":["42"]}))
            .await
            .unwrap();
        detail["list"][0]["vod_play_url"]
            .as_str()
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

#[tokio::test]
async fn appget_reads_encrypted_home_filters_category_search_and_detail_in_rust() {
    let f = Fixture::new().await;
    let site = f.site();
    let home = f.call(&site, "home", json!({})).await.unwrap();
    assert_eq!(home["class"][0]["type_id"], "1");
    assert_eq!(home["list"][0]["vod_name"], "原生影片");
    assert_eq!(home["filters"]["1"][1]["key"], "by");
    assert_eq!(home["filters"]["1"][1]["name"], "排序");
    assert_eq!(
        f.call(&site, "homeVideo", json!({})).await.unwrap()["list"][0]["vod_id"],
        "42"
    );
    let category = f
        .call(
            &site,
            "category",
            json!({"tid":"1","pg":2,"extend":{"by":"最热","class":"动作"}}),
        )
        .await
        .unwrap();
    assert_eq!(category["list"][0]["vod_id"], "43");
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
    assert_eq!(detail["list"][0]["vod_play_from"], "线路甲");
    assert_eq!(
        detail["list"][0]["vod_play_url"]
            .as_str()
            .unwrap()
            .split('#')
            .count(),
        3
    );
    let manifest = native_manifest(&site).unwrap();
    assert_eq!(manifest["runtime"], "rust-native");
    assert!(!manifest.to_string().contains("fixture-token"));
    assert!(!manifest.to_string().contains("1234567890abcdef"));
}

#[tokio::test]
async fn appget_resolves_source_owned_vodparse_and_direct_media_without_java() {
    let f = Fixture::new().await;
    let site = f.site();
    let id = f.episode(0).await;
    let resolved = f.call(&site, "player", json!({"id":id})).await.unwrap();
    assert_eq!(resolved["parse"], 0);
    assert_eq!(
        resolved["url"],
        "https://media.invalid/resolved.m3u8?sig=a%2Fb+keep"
    );
    assert!(!resolved.to_string().contains("fixture-token"));
    let direct = f
        .call(&site, "player", json!({"id":f.episode(1).await}))
        .await
        .unwrap();
    assert_eq!(
        direct["url"],
        "https://media.invalid/direct.mp4?sig=a%2Fb+keep"
    );
    assert_eq!(direct["header"]["User-Agent"], "fixture-agent");
    let parsed = f
        .call(&site, "player", json!({"id":f.episode(2).await}))
        .await
        .unwrap();
    assert_eq!(
        parsed["url"],
        "https://media.invalid/parser.m3u8?sig=a%2Fb+keep"
    );
}

#[tokio::test]
async fn appget_discovers_one_configured_endpoint_and_keeps_headers_private() {
    let f = Fixture::new().await;
    let mut site = f.site();
    site["ext"]["url"] = json!("");
    site["ext"]["site"] = json!(format!("{}/discovery", f.base));
    site["header"] = json!({"Authorization":"Bearer fixture-private","Cookie":"private=fixture"});
    assert_eq!(
        f.call(&site, "home", json!({})).await.unwrap()["class"][0]["type_name"],
        "电影"
    );
    let calls = f.calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|(_, uri, _, _)| uri == "/discovery")
            .count(),
        1
    );
    for (_, uri, _, headers) in calls
        .iter()
        .filter(|(_, uri, _, _)| !uri.contains("api.php"))
    {
        assert!(
            !headers.contains_key("authorization"),
            "private auth sent to {uri}"
        );
        assert!(!headers.contains_key("cookie"));
        assert!(!headers.contains_key("app-user-token"));
    }
}

#[tokio::test]
async fn appget_rejects_protocol_errors_search_paging_and_remote_parser_fallback() {
    let f = Fixture::new().await;
    let site = f.site();
    for (method, params, expected) in [
        ("detail", json!({"ids":["malformed"]}), "AES"),
        ("detail", json!({"ids":["missing"]}), "播放线路"),
        ("search", json!({"key":"x","pg":2}), "分页"),
        (
            "player",
            json!({"id":"https://third-party.invalid/parse?url=secret|title|1"}),
            "解析",
        ),
    ] {
        let error = f.call(&site, method, params).await.unwrap_err();
        assert!(format!("{error:#}").contains(expected), "{error:#}");
        assert!(!format!("{error:#}").contains("secret"));
        assert!(!format!("{error:#}").contains("Java"));
    }
    let mut invalid = site.clone();
    invalid["ext"]["dataKey"] = json!("bad-private-key");
    let error = f.call(&invalid, "home", json!({})).await.unwrap_err();
    assert!(format!("{error:#}").contains("密钥长度"));
    assert!(!format!("{error:#}").contains("bad-private-key"));
}

#[tokio::test]
async fn appget_reports_unimplemented_variants_and_invalid_ids_without_fallback() {
    let f = Fixture::new().await;
    for (field, value, expected) in [
        ("api", json!("2"), "分支"),
        ("api", json!("3"), "分支"),
        ("init", json!("V120"), "initV119"),
        ("search", json!("custom"), "搜索协议"),
        ("get_type", json!("2"), "配置分支"),
        ("dataIv", json!("short"), "IV 长度"),
        ("dataKey", json!("short"), "密钥长度"),
        ("url", json!("https://user:secret@fixture.invalid/"), "凭据"),
        ("url", json!("file:///private"), "HTTP"),
        (
            "url",
            json!("https://fixture.invalid/?token=secret"),
            "查询参数",
        ),
    ] {
        let mut site = f.site();
        site["ext"][field] = value;
        let error = f.call(&site, "home", json!({})).await.unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains(expected), "field={field}: {message}");
        assert!(!message.contains("secret"));
        assert!(!message.contains("Java"));
    }
    for id in ["appget:!bad", "appget:e30", "not-a-valid-player-id"] {
        assert!(f.call(&f.site(), "player", json!({"id":id})).await.is_err());
    }
    assert!(
        f.calls.lock().unwrap().is_empty(),
        "invalid protocol must fail before contacting a source"
    );
}

#[tokio::test]
async fn appget_bounds_object_ext_and_supports_serialized_java_configuration() {
    let f = Fixture::new().await;
    let mut site = f.site();
    site["ext"] = json!(site["ext"].to_string());
    assert_eq!(
        f.call(&site, "home", json!({})).await.unwrap()["list"][0]["vod_id"],
        "42"
    );
    let mut oversized = f.site();
    oversized["ext"]["unused"] = json!("x".repeat(64 * 1024));
    let error = f.call(&oversized, "home", json!({})).await.unwrap_err();
    assert!(format!("{error:#}").contains("大小上限"));
}

#[tokio::test]
async fn appget_accepts_pipe_ext_and_resolves_text_pools_once_without_head_guessing() {
    let f = Fixture::new().await;
    for ext in [
        json!(format!("{}/pipe|1234567890abcdef", f.base)),
        json!(format!("{}/pool.txt|1234567890abcdef", f.base)),
        json!({"url":format!("{}/pool.txt",f.base),"dataKey":"1234567890abcdef"}),
    ] {
        let site = json!({"key":format!("pipe-{}",ext.is_object()),"spiderClass":"com.github.catvod.spider.AppGet","jar":"missing-java-must-not-load.jar","ext":ext});
        for _ in 0..2 {
            let home = f.call(&site, "home", json!({})).await.unwrap();
            assert_eq!(home["class"][0]["type_id"], "7");
            assert_eq!(home["list"], json!([]));
        }
        let manifest = native_manifest(&site).unwrap();
        assert_eq!(manifest["configuredOrigins"], json!([f.base]));
        assert!(!manifest.to_string().contains("1234567890abcdef"));
    }
    let calls = f.calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|(_, uri, _, _)| uri == "/pool.txt")
            .count(),
        2
    );
    assert!(
        calls
            .iter()
            .all(|(method, _, _, _)| *method != Method::HEAD)
    );
    assert!(
        calls
            .iter()
            .all(|(_, uri, _, _)| !uri.contains("must-not-probe"))
    );
}

#[tokio::test]
async fn appget_rejects_ambiguous_pipe_ext_before_network_without_leaking_keys() {
    let f = Fixture::new().await;
    for ext in [
        format!("{}/pipe|private-short", f.base),
        format!("{}/pipe|1234567890abcdef|private-extra", f.base),
        format!("{}/pipe|", f.base),
        "https://user:private-password@fixture.invalid|1234567890abcdef".to_owned(),
        "file:///private-path|1234567890abcdef".to_owned(),
    ] {
        let site = json!({"key":"bad-pipe","spiderClass":"com.github.catvod.spider.AppGet","jar":"missing-java-must-not-load.jar","ext":ext});
        let error = f.call(&site, "home", json!({})).await.unwrap_err();
        let message = format!("{error:#}");
        assert!(!message.contains("private-"), "{message}");
        assert!(!message.contains("1234567890abcdef"));
        assert!(!message.contains("Java"));
    }
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn appget_discovery_does_not_reauthorize_private_headers_to_discovered_origins() {
    let target = Fixture::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let discovery = format!(
        "http://{}/pool.txt?revision=1",
        listener.local_addr().unwrap()
    );
    let discovery_headers = Arc::new(Mutex::new(None));
    let app = Router::new().route(
        "/pool.txt",
        axum::routing::get({
            let recorded = discovery_headers.clone();
            let destination = format!("{}/pipe", target.base);
            move |headers: HeaderMap| {
                *recorded.lock().unwrap() = Some(headers);
                let destination = destination.clone();
                async move { destination }
            }
        }),
    );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let site = json!({"key":"discovery-credentials","spiderClass":"com.github.catvod.spider.AppGet",
        "ext":{"url":discovery,"dataKey":"1234567890abcdef"},
        "header":{"Cookie":"private=fixture","Authorization":"Bearer fixture","X-Source-Secret":"fixture-secret"}});
    let result = target.call(&site, "home", json!({})).await;
    task.abort();
    assert_eq!(result.unwrap()["class"][0]["type_id"], "7");
    let calls = target.calls.lock().unwrap();
    let headers = &calls.first().expect("discovered API request").3;
    for name in ["cookie", "authorization", "x-source-secret"] {
        assert!(
            !headers.contains_key(name),
            "discovery must not reauthorize {name}"
        );
    }
    let recorded = discovery_headers.lock().unwrap();
    let headers = recorded.as_ref().expect("configured discovery request");
    for name in ["cookie", "authorization", "x-source-secret"] {
        assert!(!headers.contains_key(name), "discovery must remain public");
    }
}

#[tokio::test]
async fn appget_explicit_api_origin_keeps_its_configured_headers() {
    let f = Fixture::new().await;
    let mut site = f.site();
    site["header"] = json!({"Cookie":"private=fixture","Authorization":"Bearer fixture"});
    assert_eq!(
        f.call(&site, "home", json!({})).await.unwrap()["class"][0]["type_id"],
        "1"
    );
    let calls = f.calls.lock().unwrap();
    let headers = &calls.first().unwrap().3;
    assert_eq!(headers["cookie"], "private=fixture");
    assert_eq!(headers["authorization"], "Bearer fixture");
}

#[tokio::test]
async fn appget_non_http_episode_parse_hint_uses_source_vodparse() {
    let f = Fixture::new().await;
    let detail = f
        .call(&f.site(), "detail", json!({"ids":["non-http-parser"]}))
        .await
        .unwrap();
    let id = detail["list"][0]["vod_play_url"]
        .as_str()
        .unwrap()
        .split_once('$')
        .unwrap()
        .1;
    let player = f.call(&f.site(), "player", json!({"id":id})).await.unwrap();
    assert_eq!(
        player["url"],
        "https://media.invalid/resolved.m3u8?sig=a%2Fb+keep"
    );
}

#[tokio::test]
async fn appget_static_parse_api_resolves_both_json_levels_and_native_or_legacy_tokens() {
    let f = Fixture::new().await;
    let raw = "opaque+raw&url=keep%2Fpart";
    for endpoint in ["static-parser", "nested-parser"] {
        let parser = format!("{}/app/{endpoint}?key=fixture", f.base);
        for id in [
            player_id(json!({"url":raw,"parse_api":parser,"token":"private-play-token"})),
            legacy_player_id(&parser, raw),
        ] {
            let before = f.calls.lock().unwrap().len();
            let result = f.call(&f.site(), "player", json!({"id":id})).await.unwrap();
            assert_eq!(result["parse"], 0);
            assert_eq!(result["url"], STATIC_MEDIA);
            assert_eq!(result["header"]["User-Agent"], "fixture-agent");
            assert!(!result.to_string().contains("private-play-token"));
            let calls = f.calls.lock().unwrap();
            assert_eq!(
                calls.len(),
                before + 1,
                "static parser must not call vodParse"
            );
            let (method, uri, body, _) = &calls[before];
            assert_eq!(*method, Method::GET);
            assert_eq!(uri, &format!("/app/{endpoint}?key=fixture&url={raw}"));
            assert!(body.is_empty());
            assert!(!uri.contains("private-play-token"));
        }
    }
}

#[tokio::test]
async fn appget_parser_requests_isolate_private_headers_and_preserve_source_api_credentials() {
    let f = Fixture::new().await;
    let mut site = f.site();
    site["header"] = json!({"Cookie":"private=fixture","Authorization":"Bearer fixture","X-Source-Secret":"fixture-secret"});
    for payload in [
        json!({"url":"opaque","parser":format!("{}/app/parser?url=opaque",f.base)}),
        json!({"url":"opaque","parse_api":format!("{}/app/nested-parser?key=fixture",f.base),"token":"private-play-token"}),
    ] {
        let before = f.calls.lock().unwrap().len();
        f.call(&site, "player", json!({"id":player_id(payload)}))
            .await
            .unwrap();
        let calls = f.calls.lock().unwrap();
        assert_eq!(calls.len(), before + 1);
        let (method, _, _, headers) = &calls[before];
        assert_eq!(*method, Method::GET);
        assert_eq!(headers["user-agent"], "fixture-agent");
        for name in [
            "cookie",
            "authorization",
            "x-source-secret",
            "app-user-token",
            "app-user-device-id",
            "app-version-code",
            "app-api-verify-sign",
        ] {
            assert!(!headers.contains_key(name), "parser inherited {name}");
        }
    }
    f.call(&site, "home", json!({})).await.unwrap();
    let calls = f.calls.lock().unwrap();
    let headers = &calls.last().unwrap().3;
    assert_eq!(headers["cookie"], "private=fixture");
    assert_eq!(headers["authorization"], "Bearer fixture");
    assert_eq!(headers["x-source-secret"], "fixture-secret");
    assert_eq!(headers["app-user-token"], "fixture-token");
}

#[tokio::test]
async fn appget_static_parsers_reject_foreign_origins_and_cross_origin_redirects() {
    let f = Fixture::new().await;
    let foreign = Fixture::new().await;
    let parser = format!("{}/app/nested-parser?key=private-parser-key", foreign.base);
    for id in [
        player_id(json!({"url":"opaque","parser":parser})),
        player_id(json!({"url":"opaque","parse_api":parser,"token":"private-play-token"})),
        legacy_player_id(&parser, "opaque"),
    ] {
        let before = f.calls.lock().unwrap().len();
        let error = f
            .call(&f.site(), "player", json!({"id":id}))
            .await
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("外部解析"), "{message}");
        assert!(!message.contains("private-parser-key"));
        assert!(!message.contains("private-play-token"));
        assert_eq!(f.calls.lock().unwrap().len(), before);
        assert!(foreign.calls.lock().unwrap().is_empty());
    }
    let mut redirect = url::Url::parse(&format!("{}/app/redirect-parser", f.base)).unwrap();
    redirect.query_pairs_mut().append_pair("to", &parser);
    let before = f.calls.lock().unwrap().len();
    let error = f
        .call(
            &f.site(),
            "player",
            json!({"id":player_id(json!({"url":"opaque","parser":redirect.as_str()}))}),
        )
        .await
        .unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("跨域"), "{message}");
    assert!(!message.contains("private-parser-key"));
    assert_eq!(f.calls.lock().unwrap().len(), before + 1);
    assert!(foreign.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn appget_static_parser_protocol_errors_never_fall_back_to_vodparse() {
    let f = Fixture::new().await;
    for endpoint in ["empty-parser", "invalid-parser", "unsafe-parser"] {
        let before = f.calls.lock().unwrap().len();
        let payload = json!({"url":"opaque","parse_api":format!("{}/app/{endpoint}?key=fixture",f.base),"token":"private-play-token"});
        let error = f
            .call(&f.site(), "player", json!({"id":player_id(payload)}))
            .await
            .unwrap_err();
        assert!(!format!("{error:#}").contains("private-play-token"));
        let calls = f.calls.lock().unwrap();
        assert_eq!(calls.len(), before + 1);
        assert_eq!(calls[before].0, Method::GET);
        assert!(
            calls[before]
                .1
                .starts_with(&format!("/app/{endpoint}?key=fixture&url="))
        );
    }
}
