use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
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
use rand::rngs::OsRng;
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey, RsaPublicKey, pkcs8::DecodePrivateKey};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const FIXTURE_RESPONSE_DER: &str = "MIICdgIBADANBgkqhkiG9w0BAQEFAASCAmAwggJcAgEAAoGAe6hKrWLi1zQmjTT1ozbE4QdFeJGNxubxld6GrFGximxfMsMB6BpJhpcTouAqywAFppiKetUBBbXwYsYU1wNr648XVmPmCMCy4rY8vdliFnbMUj086DU6Z+/oXBdWU3/b1G0DN3E9wULRSwcKZT3wj/cCI1vsCm3gj2R5SqkA9Y0CAwEAAQKBgAJH+4CxV0/zBVcLiBCHvSANm0l7HetybTh/j2p0Y1sTXro4ALwAaCTUeqdBjWiLSo9lNwDHFyq8zX90+gNxa7c5EqcWV9FmlVXr8VhfBzcZo1nXeNdXFT7tQ2yah/odtdcx+vRMSGJd1t/5k5bDd9wAvYdIDblMAg+wiKKZ5KcdAkEA1cCakEN4NexkF5tHPRrR6XOY/XHfkqXxEhMqmNbB9U34saTJnLWIHC8IXys6Qmzz30TtzCjuOqKRRy+FMM4TdwJBAJQZFPjsGC+RqcG5UvVMiMPhnwe/bXEehShK86yJK/g/UiKrO87h3aEu5gcJqBygTq3BBBoH2md3pr/W+hUMWBsCQQChfhTIrdDinKi6lRxrdBnn0Ohjg2cwuqK5zzU9p/N+S9x7Ck8wUI53DKm8jUJE8WAG7WLj/oCOWEh+ic6NIwTdAkEAj0X8nhx6AXsgCYRql1klbqtVmL8+95KZK7PnLWG/IfjQUy3pPGoSaZ7fdquG8bq8oyf5+dzjE/oTXcByS+6XRQJAP/5ciy1bL3NhUhsaOVy55MHXnPjdcTX0FaLi+ybXZIfIQ2P4rb19mVq1feMbCXhz+L1rG8oat5lYKfpe8k83ZA==";
#[derive(Clone)]
struct Call {
    method: Method,
    path: String,
    headers: HeaderMap,
    form: HashMap<String, String>,
}
#[derive(Clone)]
struct Reply {
    status: u16,
    body: String,
    location: Option<String>,
    delay: u64,
}
struct Fixture {
    base: String,
    calls: Arc<Mutex<Vec<Call>>>,
    replies: Arc<Mutex<HashMap<String, VecDeque<Reply>>>>,
    spider: Spider,
    task: tokio::task::JoinHandle<()>,
    _folder: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
fn encrypted(value: Value) -> String {
    let key = b"response-key-123";
    let iv = b"response-iv--123";
    let cipher = cbc::Encryptor::<aes::Aes128>::new_from_slices(key, iv)
        .unwrap()
        .encrypt_padded_vec_mut::<Pkcs7>(value.to_string().as_bytes());
    let private =
        RsaPrivateKey::from_pkcs8_der(&STANDARD.decode(FIXTURE_RESPONSE_DER).unwrap()).unwrap();
    let wrapped = RsaPublicKey::from(&private)
        .encrypt(
            &mut OsRng,
            Pkcs1v15Encrypt,
            json!({"key":std::str::from_utf8(key).unwrap(),"iv":std::str::from_utf8(iv).unwrap()})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    json!({"code":200,"data":{"response_key":cipher.iter().map(|b|format!("{b:02X}")).collect::<String>(),"keys":STANDARD.encode(wrapped)}}).to_string()
}
fn regular_list() -> Value {
    json!({"list":[
        {"vod_id":"1","vod_name":"测试电影一","vod_pic":"https://images.invalid/1.jpg","c_name":"精选一","c_pic":"https://images.invalid/c.jpg","new_continue":"更新至 8","vod_scroe":"9.1","vod_douban_score":"9.2"},
        {"vod_id":"2","vod_name":"测试电影二","vod_pic":"https://images.invalid/2.jpg","c_name":"精选二","c_pic":"https://images.invalid/c2.jpg","new_continue":"","vod_scroe":"8.6","vod_douban_score":"8.7"},
        {"vod_id":"3","vod_name":"另一部电影","tags":"普通","vod_pic":""},
        {"vod_id":"4","vod_name":"测试成人电影","tags":"伦理片"},
        {"vod_id":"5","vod_name":"测试http://ad.invalid","tags":"普通"},
        {"vod_id":"6","vod_name":"测试电影澳门广告","tags":"普通"}
    ]})
}
fn video_info() -> Value {
    json!({"vodInfo":{"vod_name":"测试详情","vod_pic":"https://images.invalid/detail.jpg","new_continue":"完结","vod_addtime":"2026-11-01","vod_area":"大陆","vod_actor":"演员甲","vod_director":"导演乙","vod_use_content":"原始简介"}})
}
fn play_list() -> Value {
    json!({"list":[
        {"title":"第#一$集","play":{"3840":{"param":"vod_d_id=11&sign=a%2Fb+keep==&opaque=$5#part"},"2160":{"param":"vod_d_id=11&quality=2160"},"1080":{"param":"vod_d_id=11&quality=1080"}}},
        {"title":"第2集","play":{"2160":{"param":""},"720":{"param":"vod_d_id=12&sign=opaque%2Fpath+keep=="},"480":{"param":"vod_d_id=12&quality=480"}}},
        {"play":{"240":{"param":"vod_d_id=13&quality=240"}}}
    ]})
}
impl Fixture {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(HashMap::<String, VecDeque<Reply>>::new()));
        let app=Router::new().fallback(any({let calls=calls.clone();let replies=replies.clone(); move |method:Method,uri:Uri,headers:HeaderMap,body:Bytes| {let calls=calls.clone();let replies=replies.clone();async move {
            calls.lock().unwrap().push(Call{method,path:uri.path().to_owned(),headers,form:url::form_urlencoded::parse(&body).into_owned().collect()});
            let reply=replies.lock().unwrap().get_mut(uri.path()).and_then(VecDeque::pop_front);
            if let Some(reply)=reply {if reply.delay>0{tokio::time::sleep(Duration::from_millis(reply.delay)).await;}let mut response=(StatusCode::from_u16(reply.status).unwrap(),reply.body).into_response();if let Some(location)=reply.location{response.headers_mut().insert("location",location.parse().unwrap());}return response;}
            let value=match uri.path(){
                "/App/Authentication/Device/signIn"|"/App/Authentication/Device/signUp"|"/App/Authentication/Authenticator/refresh"=>json!({"token":"fixture-session-secret","app_user_id":"fixture-user-id"}),
                "/App/UserInfo/getUserInfo"=>json!({"playRef":"https://public-ref.invalid/"}),
                "/App/IndexList/choiceList"|"/App/IndexList/indexList"|"/App/Index/findMoreVod"=>regular_list(),
                "/App/IndexPlay/playInfo"=>video_info(),
                "/App/Resource/Vurl/show"=>play_list(),
                "/App/Resource/VurlDetail/showOne"=>json!({"url":"https://media.invalid/stream.m3u8?sig=a%2Fb+keep&cash=$5#part"}),
                _=>return (StatusCode::NOT_FOUND,"unknown fixture").into_response()
            };encrypted(value).into_response()
        }}}));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let spider = Spider::new(
            Arc::new(Store::open(folder.path()).unwrap()),
            Net::new().unwrap(),
        );
        Self {
            base,
            calls,
            replies,
            spider,
            task,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"gz360-fixture","spiderClass":"com.github.catvod.spider.Gz360","jar":"must-not-run-java.jar","ext":json!({"sites":self.base,"filters":"ignored-installed-field"}).to_string(),"native":{"baseUrl":self.base},"header":{"Cookie":"private-source-cookie","Authorization":"Bearer private-source"}})
    }
    async fn call(&self, site: &Value, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(site, method, params, 5.0, &CancellationToken::new())
            .await
    }
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
    fn reply(&self, path: &str, body: String) {
        self.replies
            .lock()
            .unwrap()
            .entry(path.into())
            .or_default()
            .push_back(Reply {
                status: 200,
                body,
                location: None,
                delay: 0,
            });
    }
    fn special(&self, path: &str, reply: Reply) {
        self.replies
            .lock()
            .unwrap()
            .entry(path.into())
            .or_default()
            .push_back(reply);
    }
}
fn episodes(detail: &Value) -> Vec<(String, String)> {
    detail["list"][0]["vod_play_url"]
        .as_str()
        .unwrap()
        .split('#')
        .map(|v| {
            let (n, id) = v.split_once('$').unwrap();
            (n.into(), id.into())
        })
        .collect()
}

#[tokio::test]
async fn gz360_home_keeps_installed_classes_filters_and_lifecycle() {
    let f = Fixture::new().await;
    let site = f.site();
    assert_eq!(
        f.call(&site, "init", json!({})).await.unwrap()["initialized"],
        true
    );
    let home = f.call(&site, "home", json!({"filter":true})).await.unwrap();
    assert_eq!(
        home["class"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["type_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["1", "2", "3", "4", "64"]
    );
    assert_eq!(
        home["filters"]["1"][0]["value"].as_array().unwrap().len(),
        9
    );
    assert_eq!(
        home["filters"]["4"][1]["value"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value["v"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec![
            "0", "2026", "2025", "2024", "2023", "2022", "2021", "2020", "2019", "2018", "2017",
            "2016"
        ]
    );
    assert_eq!(
        home["filters"]["64"][0]["value"][2],
        json!({"n":"评分","v":"score"})
    );
    assert!(
        f.call(&site, "home", json!({"filter":false}))
            .await
            .unwrap()
            .get("filters")
            .is_none()
    );
    for method in ["action", "live"] {
        assert!(f.call(&site, method, json!({})).await.is_err());
    }
    assert!(f.calls().is_empty());
    assert_eq!(
        f.call(&site, "destroy", json!({})).await.unwrap()["destroyed"],
        true
    );
    assert_eq!(
        f.call(&site, "destroy", json!({})).await.unwrap()["destroyed"],
        false
    );
}
#[tokio::test]
async fn gz360_sites_use_only_the_first_installed_candidate() {
    let first = Fixture::new().await;
    let fallback = Fixture::new().await;
    let mut site = first.site();
    site["ext"] = json!({"sites":format!("{},{}", first.base, fallback.base)});
    site["native"] = json!({});
    assert!(first.call(&site, "homeVideo", json!({})).await.is_ok());
    assert_eq!(first.calls().len(), 3);
    assert!(fallback.calls().is_empty());
}
#[tokio::test]
async fn gz360_homevideo_uses_device_auth_encrypted_form_and_public_image_headers() {
    let f = Fixture::new().await;
    let site = f.site();
    let result = f.call(&site, "homeVideo", json!({})).await.unwrap();
    assert_eq!(result["list"][0]["vod_name"], "精选一");
    assert_eq!(result["list"][1]["vod_remarks"], "评分:8.7");
    let picture = result["list"][0]["vod_pic"].as_str().unwrap();
    assert!(picture.starts_with("https://images.invalid/c.jpg@User-Agent=Dalvik/"));
    assert!(!picture.contains("private"));
    let calls = f.calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].path, "/App/Authentication/Device/signIn");
    assert_eq!(calls[1].path, "/App/UserInfo/getUserInfo");
    for call in &calls {
        assert_eq!(call.method, Method::POST);
        assert_eq!(call.headers["user-agent"], "okhttp/3.12.0");
        assert_eq!(call.headers["lang"], "zh_cn");
        assert_eq!(call.headers["code"], "GZ0313");
        assert_eq!(call.headers["version"], "2606029");
        assert_eq!(call.headers["ver"], "3.0.4.8");
        assert_eq!(call.headers["api-ver"], "3.0.4.8");
        assert_eq!(
            call.headers["content-type"],
            "application/x-www-form-urlencoded; charset=UTF-8"
        );
        assert_eq!(call.headers["cookie"], "private-source-cookie");
        assert_eq!(call.form["token_id"], "");
        assert_eq!(call.form["phone_type"], "1");
        assert_eq!(call.form["app_id"], "1");
        assert_eq!(call.form["ad_version"], "1");
        assert_eq!(call.form["signature"].len(), 32);
        assert!(
            call.form["request_key"]
                .bytes()
                .all(|v| v.is_ascii_hexdigit() && !v.is_ascii_lowercase())
        );
        assert_eq!(STANDARD.decode(&call.form["keys"]).unwrap().len(), 128);
        assert!(!call.form["request_key"].contains("fixture"));
    }
    assert_eq!(calls[0].form["token"], "");
    assert_eq!(calls[1].form["token"], "fixture-session-secret");
    f.call(&site, "homeVideo", json!({})).await.unwrap();
    assert_eq!(f.calls().len(), 4);
}
#[tokio::test]
async fn gz360_category_and_search_preserve_fields_and_installed_filters() {
    let f = Fixture::new().await;
    let site = f.site();
    let category=f.call(&site,"category",json!({"tid":"2","pg":"3","extend":{"sub":"国产剧","area":"大陆","year":"2026","sort":"hits"}})).await.unwrap();
    assert_eq!(category["list"].as_array().unwrap().len(), 5);
    assert_eq!(category["list"][0]["vod_name"], "测试电影一");
    assert_eq!(category["list"][1]["vod_remarks"], "评分:8.6");
    let search = f
        .call(&site, "search", json!({"wd":"测试","pg":1}))
        .await
        .unwrap();
    assert_eq!(search["list"].as_array().unwrap().len(), 2);
    assert_eq!(search["list"][1]["vod_id"], "2");
    let before = f.calls().len();
    assert!(
        f.call(&site, "search", json!({"wd":"测试","pg":2}))
            .await
            .unwrap_err()
            .to_string()
            .contains("第 1 页")
    );
    assert_eq!(f.calls().len(), before);
}
#[tokio::test]
async fn gz360_detail_keeps_every_episode_and_prefers_the_installed_quality_order() {
    let f = Fixture::new().await;
    let site = f.site();
    let detail = f
        .call(&site, "detail", json!({"ids":["video-1"]}))
        .await
        .unwrap();
    let item = &detail["list"][0];
    assert_eq!(item["vod_name"], "测试详情");
    assert_eq!(item["vod_actor"], "演员甲");
    assert_eq!(item["vod_director"], "导演乙");
    assert_eq!(item["vod_year"], "2026-11-01");
    assert_eq!(item["vod_content"], "原始简介");
    assert_eq!(item["vod_play_from"], "瓜子视频");
    let episodes = episodes(&detail);
    assert_eq!(episodes.len(), 3);
    assert!(episodes[0].0.ends_with(" [3840P]"));
    assert_eq!(episodes[1].0, "第2集 [720P]");
    assert_eq!(episodes[2].0, "3 [240P]");
    let raw = URL_SAFE_NO_PAD
        .decode(episodes[0].1.strip_prefix("gz360:").unwrap())
        .unwrap();
    assert_eq!(
        String::from_utf8(raw).unwrap(),
        "vod_d_id=11&sign=a%2Fb+keep==&opaque=$5#part"
    );
    assert_eq!(
        f.calls()
            .iter()
            .map(|c| c.path.as_str())
            .collect::<Vec<_>>(),
        vec![
            "/App/Authentication/Device/signIn",
            "/App/UserInfo/getUserInfo",
            "/App/IndexPlay/playInfo",
            "/App/Resource/Vurl/show"
        ]
    );
}
#[tokio::test]
async fn gz360_player_supports_new_and_legacy_tokens_without_leaking_source_credentials() {
    let f = Fixture::new().await;
    let site = f.site();
    for id in [
        format!(
            "gz360:{}",
            URL_SAFE_NO_PAD.encode(b"vod_d_id=11&sig=opaque%2Fpath+keep==")
        ),
        STANDARD.encode(b"vod_d_id=12&sig=opaque%2Fpath+keep=="),
    ] {
        let result = f
            .call(&site, "player", json!({"id":id,"flag":"瓜子视频"}))
            .await
            .unwrap();
        assert_eq!(result["parse"], 0);
        assert_eq!(result["playUrl"], "");
        assert_eq!(
            result["url"],
            "https://media.invalid/stream.m3u8?sig=a%2Fb+keep&cash=$5#part"
        );
        assert_eq!(result["header"]["User-Agent"], "Lavf/57.83.100");
        assert_eq!(result["header"]["Referer"], "https://public-ref.invalid/");
        assert_eq!(result["header"].as_object().unwrap().len(), 2);
        assert!(!result.to_string().contains("private"));
        assert!(!result.to_string().contains("fixture-session"));
    }
}
#[tokio::test]
async fn gz360_signin_403_signs_up_and_auth_errors_retry_only_once() {
    for error in [
        json!({"code":401}),
        json!({"code":403}),
        json!({"code":500,"msg":"请重新登录"}),
        json!({"code":500,"msg":"bad token"}),
    ] {
        let f = Fixture::new().await;
        let site = f.site();
        f.reply(
            "/App/Authentication/Device/signIn",
            json!({"code":403}).to_string(),
        );
        f.reply("/App/IndexList/choiceList", error.to_string());
        assert!(f.call(&site, "homeVideo", json!({})).await.is_ok());
        let calls = f.calls();
        assert_eq!(
            calls
                .iter()
                .filter(|c| c.path == "/App/Authentication/Device/signIn")
                .count(),
            2
        );
        assert_eq!(
            calls
                .iter()
                .filter(|c| c.path == "/App/Authentication/Device/signUp")
                .count(),
            1
        );
        assert_eq!(
            calls
                .iter()
                .filter(|c| c.path == "/App/IndexList/choiceList")
                .count(),
            2
        );
    }
    let f = Fixture::new().await;
    let site = f.site();
    for _ in 0..2 {
        f.reply(
            "/App/IndexList/choiceList",
            json!({"code":401,"msg":"private-fixture-session-secret"}).to_string(),
        );
    }
    let diagnostic = format!(
        "{:#}",
        f.call(&site, "homeVideo", json!({})).await.unwrap_err()
    );
    assert!(!diagnostic.contains("private"));
    assert_eq!(
        f.calls()
            .iter()
            .filter(|c| c.path == "/App/IndexList/choiceList")
            .count(),
        2
    );
}
#[tokio::test]
async fn gz360_concurrent_calls_share_one_session_and_destroy_reauthenticates() {
    let f = Fixture::new().await;
    let site = f.site();
    let (a, b) = tokio::join!(
        f.call(&site, "homeVideo", json!({})),
        f.call(&site, "homeVideo", json!({}))
    );
    assert!(a.is_ok() && b.is_ok());
    assert_eq!(f.calls().len(), 4);
    f.call(&site, "destroy", json!({})).await.unwrap();
    f.call(&site, "homeVideo", json!({})).await.unwrap();
    assert_eq!(
        f.calls()
            .iter()
            .filter(|c| c.path == "/App/Authentication/Device/signIn")
            .count(),
        2
    );
}
#[tokio::test]
async fn gz360_invalid_inputs_fail_before_network_and_do_not_echo_secrets() {
    let f = Fixture::new().await;
    let site = f.site();
    for (method, params) in [
        ("detail", json!({})),
        ("detail", json!({"ids":["bad/private\n"]})),
        ("category", json!({"tid":"1","pg":0})),
        ("category", json!({"tid":"1","extend":[]})),
        ("search", json!({"wd":""})),
        ("player", json!({"id":"gz360:!private"})),
        ("player", json!({"id":STANDARD.encode("bad/private")})),
        ("player", json!({"id":STANDARD.encode("x=1&x=2")})),
    ] {
        let error = format!("{:#}", f.call(&site, method, params).await.unwrap_err());
        assert!(!error.contains("bad/private"), "{error}");
    }
    for ext in [
        json!("not-private-json"),
        json!([]),
        json!({"sites":"https://user:private@invalid/"}),
        json!({"sites":3}),
    ] {
        let mut invalid = site.clone();
        invalid["ext"] = ext;
        invalid["native"] = json!({});
        let error = format!(
            "{:#}",
            f.call(&invalid, "home", json!({})).await.unwrap_err()
        );
        assert!(!error.contains("private"), "{error}");
    }
    assert!(f.calls().is_empty());
}
#[tokio::test]
async fn gz360_rejects_malformed_encryption_and_unresolved_media() {
    for response in [
        "private-not-json".to_owned(),
        json!({"code":200,"data":{}}).to_string(),
        json!({"code":200,"data":{"response_key":"GG","keys":"!private"}}).to_string(),
        encrypted(json!([1, 2])),
        encrypted(json!({"list":"wrong"})),
    ] {
        let f = Fixture::new().await;
        let site = f.site();
        f.reply("/App/IndexList/choiceList", response);
        let error = format!(
            "{:#}",
            f.call(&site, "homeVideo", json!({})).await.unwrap_err()
        );
        assert!(!error.contains("private"));
    }
    for url in [
        "javascript:private",
        "file:///private",
        "https://user:private@media.invalid/a.m3u8",
        "",
    ] {
        let f = Fixture::new().await;
        let site = f.site();
        f.reply(
            "/App/Resource/VurlDetail/showOne",
            encrypted(json!({"url":url})),
        );
        let error = format!(
            "{:#}",
            f.call(
                &site,
                "player",
                json!({"id":STANDARD.encode(b"vod_d_id=1")})
            )
            .await
            .unwrap_err()
        );
        assert!(!error.contains("private"));
    }
}
#[tokio::test]
async fn gz360_enforces_list_episode_http_and_redirect_budgets() {
    let f = Fixture::new().await;
    let site = f.site();
    f.reply(
        "/App/IndexList/choiceList",
        encrypted(json!({"list":vec![json!({"vod_id":"1"});2049]})),
    );
    assert!(
        f.call(&site, "homeVideo", json!({}))
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
    f.reply(
        "/App/Resource/Vurl/show",
        encrypted(
            json!({"list":vec![json!({"title":"one","play":{"720":{"param":"vod_d_id=1"}}});2049]}),
        ),
    );
    assert!(
        f.call(&site, "detail", json!({"ids":["one"]}))
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
    f.reply("/App/IndexList/choiceList", "x".repeat(8 * 1024 * 1024 + 1));
    assert!(
        format!(
            "{:#}",
            f.call(&site, "homeVideo", json!({})).await.unwrap_err()
        )
        .contains("8MB")
    );
    f.special(
        "/App/IndexList/choiceList",
        Reply {
            status: 307,
            body: String::new(),
            location: Some("https://never-probe.invalid/private".into()),
            delay: 0,
        },
    );
    let error = format!(
        "{:#}",
        f.call(&site, "homeVideo", json!({})).await.unwrap_err()
    );
    assert!(error.contains("跨域"));
    assert!(!error.contains("private"));
}
#[tokio::test]
async fn gz360_cancellation_timeout_and_destroy_abort_device_requests() {
    let f = Fixture::new().await;
    let site = f.site();
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        f.spider
            .call(&site, "homeVideo", json!({}), 5.0, &cancel)
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    assert!(f.calls().is_empty());
    f.special(
        "/App/Authentication/Device/signIn",
        Reply {
            status: 200,
            body: encrypted(json!({"token":"fixture","app_user_id":"1"})),
            location: None,
            delay: 3000,
        },
    );
    let cancel = CancellationToken::new();
    let pending = f.spider.call(&site, "homeVideo", json!({}), 5.0, &cancel);
    let stop = async {
        let end = Instant::now() + Duration::from_secs(2);
        while f.calls().is_empty() {
            assert!(Instant::now() < end);
            tokio::task::yield_now().await;
        }
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(pending, stop);
    assert!(result.unwrap_err().to_string().contains("取消"));
    f.special(
        "/App/Authentication/Device/signIn",
        Reply {
            status: 200,
            body: String::new(),
            location: None,
            delay: 3000,
        },
    );
    let started = Instant::now();
    let error = format!(
        "{:#}",
        f.spider
            .call(
                &site,
                "homeVideo",
                json!({}),
                1.0,
                &CancellationToken::new()
            )
            .await
            .unwrap_err()
    );
    assert!(error.contains("超时") || error.contains("timed out"));
    assert!(started.elapsed() < Duration::from_secs(2));
    f.special(
        "/App/Authentication/Device/signIn",
        Reply {
            status: 200,
            body: String::new(),
            location: None,
            delay: 3000,
        },
    );
    let prior = f.calls().len();
    let pending = f.call(&site, "homeVideo", json!({}));
    let destroy = async {
        let end = Instant::now() + Duration::from_secs(2);
        while f.calls().len() == prior {
            assert!(Instant::now() < end);
            tokio::task::yield_now().await;
        }
        f.call(&site, "destroy", json!({})).await.unwrap()
    };
    let (result, destroyed) = tokio::join!(pending, destroy);
    assert!(result.unwrap_err().to_string().contains("销毁"));
    assert_eq!(destroyed["destroyed"], true);
}

#[test]
fn gz360_registers_only_the_exact_installed_class() {
    let site = json!({"key":"gz360-fixture","spiderClass":"com.github.catvod.spider.Gz360"});
    assert!(native_supported(&site));
    let manifest = native_manifest(&site).unwrap();
    assert_eq!(manifest["id"], "gz360");
    assert_eq!(manifest["liveVerified"], false);
    for class in [
        "Gz360",
        "com.github.catvod.spider.gz360",
        "com.github.catvod.spider.Gz360Extra",
    ] {
        assert!(!native_supported(&json!({"spiderClass":class})));
    }
}
