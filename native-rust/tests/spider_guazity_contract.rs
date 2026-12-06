use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use base64::{Engine, engine::general_purpose::STANDARD};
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
const CLASS: &str = "com.github.catvod.spider.GuaziTY";
const KEY: &[u8; 16] = b"KANGEQIU@8868!~.";
const IV: &[u8; 16] = b"0200010900030207";
const MEDIA: &str = "https://media.invalid/live.m3u8?sig=a%2Fb+raw&x=1%26two";
fn encrypt(value: &Value) -> String {
    STANDARD.encode(
        cbc::Encryptor::<aes::Aes128>::new(KEY.into(), IV.into())
            .encrypt_padded_vec_mut::<Pkcs7>(value.to_string().as_bytes()),
    )
}
fn decrypt(raw: &str) -> Value {
    let bytes = STANDARD.decode(raw).unwrap();
    let plain = cbc::Decryptor::<aes::Aes128>::new(KEY.into(), IV.into())
        .decrypt_padded_vec_mut::<Pkcs7>(&bytes)
        .unwrap();
    serde_json::from_slice(&plain).unwrap()
}
fn game(id: u64, when: u64, status: u64, home: u64, away: u64) -> Value {
    json!({"mid":id,"match_time":when,"m_status":status,"home":{"name":"主队","logo":"https://images.invalid/home.png","score":home},"visiting":{"name":"客队","score":away},"event_name":"赛事","match_status_info":"进行中"})
}
#[derive(Clone)]
struct Call {
    method: Method,
    path: String,
    query: String,
    headers: HeaderMap,
    payload: Value,
}
type Calls = Arc<Mutex<Vec<Call>>>;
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
        let router=Router::new().fallback(any({let calls=calls.clone();let base=base.clone();move|method:Method,uri:Uri,headers:HeaderMap,body:Bytes|{let calls=calls.clone();let base=base.clone();async move {
 let pairs=url::form_urlencoded::parse(&body).collect::<Vec<_>>();assert_eq!(pairs.len(),1);assert_eq!(pairs[0].0,"parameter");let payload=decrypt(&pairs[0].1);calls.lock().unwrap().push(Call{method,path:uri.path().to_owned(),query:uri.query().unwrap_or("").to_owned(),headers,payload:payload.clone()});
 let now=SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
 let data=if uri.path()=="/gz/live/sports" {json!([game(101,now+3600,0,0,0),game(102,now-3600,1,2,1),game(103,now-86401,0,0,0),game(104,now+3600,2,3,1)])}else if uri.path()=="/gz/live/detail" {let id=payload["mid"].as_str().unwrap();match id {
 "500"=>return axum::Json(json!({"data":"invalid-base64-private-upstream-text"})).into_response(),
 "501"=>return axum::Json(json!({"data":{"plain":"private-upstream-text"}})).into_response(),
 "502"=>return axum::Json(json!({"data":encrypt(&json!([]))})).into_response(),
 "503"=>{let mut value=game(503,now,1,1,2);value["live_line"]=json!([{"name":"bad","m3u8":"javascript:private-upstream-text"}]);value},
 "504"=>{tokio::time::sleep(Duration::from_millis(1500)).await;game(504,now,1,0,0)},
 "505"=>return (StatusCode::FOUND,[("Location",format!("{}/private",base.replace("127.0.0.1","localhost")))]).into_response(),
 "506"=>{let mut value=game(506,now,1,0,0);value["live_line"]=json!([]);value},
 "507"=>{let mut value=game(507,now,1,0,0);value["live_line"]=json!(vec![json!({"name":"线","m3u8":MEDIA});20_001]);value},
 _=>{let mut value=game(101,now,1,2,1);value["live_line"]=json!([{"name":"高清#主$线","m3u8":MEDIA},{"name":"备用","m3u8":"https://media.invalid/second.flv"},{"name":"备用","m3u8":"https://media.invalid/third.m3u8"}]);value}
 }}else{return(StatusCode::NOT_FOUND,"private-upstream-text").into_response()};axum::Json(json!({"data":encrypt(&data)})).into_response()
 }}}));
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
        json!({"key":"guazity-fixture","spiderClass":CLASS,"native":{"baseUrl":self.base},"ext":{"ignored":"never-executed"},"header":{"Authorization":"fixture-private","Cookie":"configured-private","X-Private":"fixture-private"}})
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
            .await
    }
}
fn episodes(detail: &Value) -> Vec<(String, String)> {
    detail["list"][0]["vod_play_url"]
        .as_str()
        .unwrap()
        .split('#')
        .map(|e| {
            let (n, id) = e.split_once('$').unwrap();
            (n.to_owned(), id.to_owned())
        })
        .collect()
}
#[test]
fn guazity_exact_class_manifest_and_unverified_state() {
    let site = json!({"spiderClass":CLASS});
    assert!(native_supported(&site));
    for class in [
        "GuaziTY",
        "csp_GuaziTY",
        "com.github.catvod.spider.GuaziTYOther",
    ] {
        assert!(!native_supported(&json!({"spiderClass":class})));
    }
    let manifest = native_manifest(&site).unwrap();
    assert_eq!(manifest["id"], "guazity");
    assert_eq!(manifest["liveVerified"], false);
    assert_eq!(manifest["protocol"], "guazity-aes-cbc-form-v1");
}
#[tokio::test]
async fn guazity_static_home_and_non_overrides_send_no_request() {
    let f = Fixture::new().await;
    let home = f.call("home", json!({})).await.unwrap();
    assert_eq!(
        home["class"],
        json!([{"type_id":"hot","type_name":"热门"},{"type_id":"nba","type_name":"NBA"},{"type_id":"football","type_name":"足球"},{"type_id":"basketball","type_name":"篮球"}])
    );
    assert_eq!(home["filters"], json!({}));
    for (method, params) in [("homeVideo", json!({})), ("search", json!({"key":"x"}))] {
        assert!(
            f.call(method, params)
                .await
                .unwrap_err()
                .to_string()
                .contains("不支持")
        );
    }
    assert_eq!(
        f.call("category", json!({"tid":"hot","pg":2}))
            .await
            .unwrap()["list"],
        json!([])
    );
    assert!(f.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn guazity_category_preserves_four_encrypted_payloads_post_query_and_headers() {
    let f = Fixture::new().await;
    let remark_pattern =
        regex::Regex::new(r"^赛事 \d{2}-\d{2} \d{2}:\d{2} 进行中 比分 2-1$").unwrap();
    for (tid, hot, tag, kind) in [
        ("hot", "1", "0", "0"),
        ("nba", "0", "37", "0"),
        ("football", "0", "0", "1"),
        ("basketball", "0", "0", "2"),
        ("other", "1", "0", "0"),
    ] {
        let result = f.call("category", json!({"tid":tid,"pg":1})).await.unwrap();
        assert_eq!(result["list"].as_array().unwrap().len(), 2);
        assert_eq!(result["list"][0]["vod_id"], "101");
        assert_eq!(result["list"][0]["vod_name"], "主队 vs 客队");
        assert_eq!(
            result["list"][0]["vod_pic"],
            "https://images.invalid/home.png"
        );
        let remark = result["list"][1]["vod_remarks"].as_str().unwrap();
        assert!(remark_pattern.is_match(remark));
        let calls = f.calls.lock().unwrap();
        let call = calls.last().unwrap();
        assert_eq!(call.method, Method::POST);
        assert_eq!(call.path, "/gz/live/sports");
        assert_eq!(call.query, "parameter=key");
        assert_eq!(
            call.payload,
            json!({"frame":"0","hot":hot,"tag":tag,"type":kind})
        );
        assert_eq!(call.headers["user-agent"], "okhttp/3.12.0");
        assert_eq!(
            call.headers["content-type"],
            "application/x-www-form-urlencoded"
        );
        assert_eq!(call.headers["client-version"], "3.0.1.1");
        assert_eq!(call.headers["user-platform"], "null");
        assert_eq!(call.headers["token"], "");
        assert_eq!(call.headers["client-channel"], "");
    }
}
#[tokio::test]
async fn guazity_detail_preserves_live_lines_order_scores_and_signed_media() {
    let f = Fixture::new().await;
    let detail = f.call("detail", json!({"ids":["101"]})).await.unwrap();
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_id"], "101");
    assert_eq!(vod["vod_name"], "主队 vs 客队");
    assert_eq!(vod["vod_play_from"], "瓜子体育");
    assert_eq!(vod["vod_remarks"], "进行中 比分 2-1");
    let eps = episodes(&detail);
    assert_eq!(eps.len(), 3);
    assert_eq!(
        eps.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(),
        ["高清＃主＄线", "备用", "备用"]
    );
    let player = f.call("player", json!({"id":eps[0].1})).await.unwrap();
    assert_eq!(player["url"], MEDIA);
    assert_eq!(player["parse"], 0);
    assert_eq!(player["header"]["User-Agent"], "Lavf/57.83.100");
    let output = player.to_string();
    assert!(!output.contains("fixture-private"));
    assert!(!output.contains("configured-private"));
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].payload, json!({"mid":"101"}));
    assert_eq!(calls[0].path, "/gz/live/detail");
    assert_eq!(calls[0].query, "parameter=key");
}
#[tokio::test]
async fn guazity_direct_player_preserves_url_and_never_requests_media() {
    let f = Fixture::new().await;
    assert_eq!(
        f.call("player", json!({"id":MEDIA})).await.unwrap()["url"],
        MEDIA
    );
    assert!(f.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn guazity_invalid_parameters_fail_before_network() {
    let f = Fixture::new().await;
    for (method, params) in [
        ("category", json!({"tid":"hot","pg":0})),
        ("detail", json!({"ids":[]})),
        ("detail", json!({"ids":["101","102"]})),
        ("detail", json!({"ids":["10\"injection"]})),
        ("player", json!({"id":"javascript:private-upstream-text"})),
        ("player", json!({"id":"https://user:pass@media.invalid/x"})),
        ("player", json!({"id":"https://media.invalid/x#fragment"})),
        ("player", json!({"id":"guazity:not-base64"})),
    ] {
        assert!(f.call(method, params).await.is_err());
    }
    assert!(f.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn guazity_malformed_encryption_shapes_empty_lines_and_budgets_fail() {
    let f = Fixture::new().await;
    for id in ["500", "501", "502", "503", "506", "507"] {
        let error = f
            .call("detail", json!({"ids":[id]}))
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private-upstream-text"));
        assert!(!error.contains("fixture-private"));
    }
}
#[tokio::test]
async fn guazity_cancellation_timeouts_and_cross_origin_redirects() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        f.spider
            .call(&f.site(), "category", json!({"tid":"hot"}), 1.0, &cancel)
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    let error = f
        .spider
        .call(
            &f.site(),
            "detail",
            json!({"ids":["504"]}),
            1.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("超时")
            || error.chain().any(|e| e
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_timeout))
    );
    assert!(
        f.call("detail", json!({"ids":["505"]}))
            .await
            .unwrap_err()
            .to_string()
            .contains("跨域")
    );
    assert!(!f.calls.lock().unwrap().iter().any(|c| c.path == "/private"));
}
