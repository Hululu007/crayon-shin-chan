use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use crayon_core::{
    accounts::{Accounts, Provider},
    http::Net,
    spider::Spider,
    storage::Store,
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct Call {
    path: String,
    query: Value,
    headers: HeaderMap,
    body: Value,
    method: Method,
}
struct Fixture {
    base: String,
    calls: Arc<Mutex<Vec<Call>>>,
    spider: Spider,
    task: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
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
        let app=Router::new().fallback(any({let calls=calls.clone();move |method:Method,uri:Uri,headers:HeaderMap,bytes:Bytes| {let calls=calls.clone();async move {
            let query=url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).map(|(key,value)|(key.into_owned(),json!(value))).collect::<serde_json::Map<_,_>>();
            calls.lock().unwrap().push(Call{path:uri.path().into(),query:json!(query),headers,body:serde_json::from_slice(&bytes).unwrap_or(Value::Null),method});
            let body=match uri.path() {
                "/api/disks"=>{
                    match query.get("keyword").and_then(Value::as_str).unwrap_or("") {
                        "slow"=>tokio::time::sleep(Duration::from_secs(2)).await,
                        "redirect"=>return(StatusCode::FOUND,[("location","http://127.0.0.1:1/private")],"").into_response(),
                        "malformed"=>return axum::Json(json!({"list":{}})).into_response(),
                        "bad-row"=>return axum::Json(json!({"list":[{"vod_id":[]}]})).into_response(),
                        "bad-image"=>return axum::Json(json!({"list":[{"vod_id":"https://pan.quark.cn/s/share","vod_name":"标题","vod_pic":"file:///private"}]})).into_response(),
                        "many"=>return axum::Json(json!({"list":vec![json!({"vod_id":"https://pan.quark.cn/s/share","vod_name":"标题"});20_001]})).into_response(),
                        "empty"=>return axum::Json(json!({"list":[]})).into_response(),
                        _=>{}
                    }
                    json!({"list":[{"vod_id":"https://pan.quark.cn/s/share?pwd=a%2Bb","vod_name":"影片 #$","vod_pic":"/poster.jpg","vod_remarks":"夸克"},{"vod_id":"https://drive.uc.cn/s/uc-share","vod_name":"UC影片","vod_pic":"https://images.invalid/uc.jpg","vod_remarks":"UC"}]})
                },
                "/quark/share/sharepage/token"=>json!({"status":200,"code":0,"data":{"stoken":"private-share-token"}}),
                "/quark/share/sharepage/detail"=>json!({"status":200,"code":0,"metadata":{"_total":1},"data":{"list":[{"fid":"video","file_name":"剧集01.mp4","share_fid_token":"private-file-token"}],"share":{"title":"网盘片名"}}}),
                _=>return(StatusCode::NOT_FOUND,"fixture missing").into_response()
            };
            axum::Json(body).into_response()
        }}}));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path()).unwrap());
        store.allow_loopback_account_origin(&base).unwrap();
        Accounts::new(store.clone())
            .set_primary(Provider::Quark, "__pus=fixture-account-private")
            .unwrap();
        Self {
            base,
            calls,
            spider: Spider::new(store, Net::new().unwrap()),
            task,
            _dir: dir,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"misou-fixture","spiderClass":"com.github.catvod.spider.MiSou","native":{"baseUrl":self.base,"quarkBaseUrl":format!("{}/quark/",self.base)},"ext":"ignored-installed-ext","header":{"Cookie":"private-subscription","Authorization":"private-subscription","X-Private":"private-subscription"}})
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
            .await
    }
}

#[tokio::test]
async fn home_category_and_search_use_the_installed_query_and_list_mapping() {
    let f = Fixture::new().await;
    let home = f.call("home", json!({})).await.unwrap();
    assert_eq!(home["class"], json!([{"type_id":"1","type_name":"所有"}]));
    assert_eq!(home["list"][0]["vod_name"], "影片 #$");
    assert_eq!(home["list"][0]["vod_pic"], format!("{}/poster.jpg", f.base));
    f.call(
        "category",
        json!({"tid":"ignored","pg":"3","extend":{"ignored":"value"}}),
    )
    .await
    .unwrap();
    f.call("search", json!({"key":"中文 +&/#?","pg":1}))
        .await
        .unwrap();
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].query, json!({"page":"1"}));
    assert_eq!(calls[1].query, json!({"page":"3"}));
    assert_eq!(calls[2].query, json!({"page":"1","keyword":"中文 +&/#?"}));
    assert!(calls.iter().all(|call| call.path == "/api/disks"
        && call.method == Method::GET
        && call.headers.get("cookie").is_none()
        && call.headers.get("authorization").is_none()
        && call.headers.get("x-private").is_none()));
}
#[tokio::test]
async fn detail_and_player_delegate_into_the_shared_account_scoped_cloud_kernel() {
    let f = Fixture::new().await;
    let detail = f
        .call(
            "detail",
            json!({"ids":["https://pan.quark.cn/s/share?pwd=a%2Bb"]}),
        )
        .await
        .unwrap();
    let id = detail["list"][0]["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .next()
        .unwrap()
        .split_once('$')
        .unwrap()
        .1
        .split('#')
        .next()
        .unwrap();
    let player = f
        .call("player", json!({"flag":"夸克原画","id":id}))
        .await
        .unwrap();
    assert_eq!(player["nativeMedia"]["provider"], "quark");
    assert_eq!(player["nativeMedia"]["fileId"], "video");
    assert!(!detail.to_string().contains("private"));
    assert!(!player.to_string().contains("private"));
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].body, json!({"pwd_id":"share","passcode":"a+b"}));
    assert!(calls.iter().all(
        |call| call.headers["cookie"] == "__pus=fixture-account-private"
            && call.headers.get("authorization").is_none()
    ));
}
#[tokio::test]
async fn invalid_responses_inputs_and_cancelled_requests_fail_with_bounded_local_io() {
    let f = Fixture::new().await;
    for params in [
        json!({"key":"x","pg":2}),
        json!({"key":[]}),
        json!({"key":"x\n"}),
    ] {
        assert!(f.call("search", params).await.is_err());
    }
    assert!(f.call("category", json!({"pg":0})).await.is_err());
    assert!(f.calls.lock().unwrap().is_empty());
    assert_eq!(
        f.call("search", json!({"key":"empty"})).await.unwrap()["list"],
        json!([])
    );
    for key in ["malformed", "bad-row", "bad-image", "many", "redirect"] {
        let error = f
            .call("search", json!({"key":key}))
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private-subscription"));
    }
    let cancel = CancellationToken::new();
    let later = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        later.cancel()
    });
    assert!(
        tokio::time::timeout(
            Duration::from_secs(1),
            f.spider
                .call(&f.site(), "search", json!({"key":"slow"}), 5.0, &cancel)
        )
        .await
        .unwrap()
        .is_err()
    );
}
