use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use crayon_core::{
    accounts::{Accounts, Provider},
    catalogue::Catalogue,
    http::Net,
    media::Media,
    sources::Sources,
    spider::Spider,
    storage::Store,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct Call {
    path: String,
    query: Value,
    form: Value,
    headers: HeaderMap,
    method: Method,
}
#[derive(Default)]
struct State {
    calls: Vec<Call>,
    bad: String,
    generation: usize,
    delay: bool,
}
struct Fixture {
    base: String,
    state: Arc<Mutex<State>>,
    spider: Arc<Spider>,
    store: Arc<Store>,
    task: tokio::task::JoinHandle<()>,
    _folder: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
fn pairs(raw: &[u8]) -> Value {
    Value::Object(
        url::form_urlencoded::parse(raw)
            .map(|(k, v)| (k.into_owned(), json!(v)))
            .collect(),
    )
}
impl Fixture {
    async fn new() -> Self {
        let f = Self::untrusted().await;
        f.store.allow_loopback_account_origin(&f.base).unwrap();
        f
    }
    async fn untrusted() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let app=Router::new().fallback(any({let state=state.clone();let base=base.clone();move |method:Method,uri:Uri,headers:HeaderMap,bytes:Bytes|{let state=state.clone();let base=base.clone();async move {
            let query=pairs(uri.query().unwrap_or("").as_bytes());let form=pairs(&bytes);
            let (bad,delay)={let mut s=state.lock().unwrap();s.calls.push(Call{path:uri.path().into(),query:query.clone(),form:form.clone(),headers:headers.clone(),method});(s.bad.clone(),s.delay)};
            if delay&&uri.path()=="/share/transfer" {tokio::time::sleep(std::time::Duration::from_millis(150)).await;}
            if bad=="redirect"&&uri.path()=="/share/transfer" {return(StatusCode::TEMPORARY_REDIRECT,[("location","/share/transfer-redirect")],"").into_response();}
            if bad=="business"&&uri.path()=="/share/transfer" {return axum::Json(json!({"errno":12,"show_msg":"private-cookie-body"})).into_response();}
            if bad=="disconnect"&&uri.path()=="/share/transfer" {return axum::response::Response::new(axum::body::Body::from_stream(futures_util::stream::once(async {Err::<Bytes,std::io::Error>(std::io::Error::other("fixture disconnect"))})));}
            if bad=="auth"&&uri.path()=="/api/gettemplatevariable" {return(StatusCode::UNAUTHORIZED,"private-cookie-body").into_response();}
            match uri.path() {
                "/share/verify"=>axum::Json(json!({"errno":0,"randsk":"share+/%=token"})).into_response(),
                "/share/list"=>{
                    let page=query["page"].as_str().unwrap_or("1");let dir=query["dir"].as_str().unwrap_or("");
                    if bad=="malformed" {return axum::Json(json!({"errno":0,"uk":88,"shareid":99,"list":{}})).into_response();}
                    let mut rows=if bad=="cycle" {json!([{"fs_id":10,"server_filename":"loop","isdir":1,"path":"/folder"}])}
                    else if dir.is_empty()&&page=="1" {json!([{"fs_id":10,"server_filename":"folder","isdir":1,"path":"/folder"},{"fs_id":11,"server_filename":"01.mkv","isdir":0,"path":"/01.mkv","category":1}])}
                    else if dir.is_empty() {json!([{"fs_id":12,"server_filename":"01.zh.srt","isdir":0,"path":"/01.zh.srt"}])}
                    else if page=="1" {json!([{"fs_id":13,"server_filename":"02.mp4","isdir":0,"path":"/folder/02.mp4"}])}
                    else {json!([{"fs_id":14,"server_filename":"03.mp4","isdir":0,"path":"/folder/03.mp4"}])};
                    if bad=="metadata"&&dir.is_empty()&&page=="1" {rows[1]["path"]=json!("/owner/films/01.mkv");}
                    axum::Json(json!({"errno":0,"uk":88,"shareid":99,"has_more":if page=="1" {1}else{0},"list":rows})).into_response()
                },
                "/api/gettemplatevariable"=>axum::Json(json!({"errno":0,"result":{"bdstoken":"account-private-token"}})).into_response(),
                "/api/list"=>{
                    let page=query["page"].as_str().unwrap_or("1");
                    let rows=if bad=="create" {json!([])} else if page=="1" {json!([{"fs_id":1,"server_filename":"UserFiles","isdir":1,"path":"/UserFiles"}])}else{json!([{"fs_id":2,"server_filename":"CrayonShinChan","isdir":1,"path":"/CrayonShinChan"}])};
                    axum::Json(json!({"errno":0,"has_more":if bad!="create"&&page=="1" {1}else{0},"list":rows})).into_response()
                },
                "/api/create"=>axum::Json(json!({"errno":0,"fs_id":2,"path":"/CrayonShinChan"})).into_response(),
                "/share/transfer"=>{
                    let ids:Value=serde_json::from_str(form["fsidlist"].as_str().unwrap_or("")).unwrap_or(Value::Null);
                    let id=ids[0].as_u64().unwrap_or(0);
                    axum::Json(json!({"errno":0,"extra":{"list":[{"to":format!("/CrayonShinChan/{id}.{}",if id==12 {"srt"}else{"mkv"})}]}})).into_response()
                },
                "/pcs/rest/2.0/pcs/file"=>{
                    let generation={let mut s=state.lock().unwrap();s.generation+=1;s.generation};
                    let path=query["path"].as_str().unwrap_or("");
                    let url=if bad=="unsafe" {"file:///C:/private".to_owned()} else if path.ends_with(".srt") {format!("{base}/cdn/sub.srt")}else{format!("{base}/cdn/gen{generation}/movie.mkv?sign=a+b%2Fc")};
                    if bad=="metadata" {return axum::Json(json!({"urls":[{"url":url}]})).into_response();}
                    axum::Json(json!({"error_code":0,"urls":[{"url":url}]})).into_response()
                },
                "/cdn/sub.srt"|"/cdn/sub-next.srt"=>{
                    if bad=="subredirect"&&uri.path()=="/cdn/sub.srt" {return(StatusCode::FOUND,[("location","/cdn/sub-next.srt")],"").into_response();}
                    let text="1\n00:00:00,000 --> 00:00:01,000\n中文字幕\n";
                    if bad=="gb18030" {let (bytes,_,_)=encoding_rs::GB18030.encode(text); ([("content-type","application/x-subrip; charset=gb18030")],bytes.into_owned()).into_response()}
                    else {( [("content-type","application/x-subrip; charset=utf-8")],text).into_response()}
                },
                path if path.starts_with("/cdn/gen")=>{
                    if bad=="forever"||(bad=="once"&&path.contains("gen1")) {return(StatusCode::FORBIDDEN,"private-cdn-body").into_response();}
                    (StatusCode::PARTIAL_CONTENT,[("content-type","video/x-matroska"),("content-range","bytes 2-5/10"),("accept-ranges","bytes")],"DATA").into_response()
                },
                _=>(StatusCode::NOT_FOUND,"unknown fixture endpoint").into_response(),
            }
        }}}));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        Accounts::new(store.clone())
            .set_primary(Provider::Baidu, "BDUSS=account-private; STOKEN=private")
            .unwrap();
        let spider = Arc::new(Spider::new(store.clone(), Net::new().unwrap()));
        Self {
            base,
            state,
            spider,
            store,
            task,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"baidu-fixture","spiderClass":"com.github.catvod.spider.WangPan","native":{"baiduBaseUrl":format!("{}/",self.base),"baiduPcsBaseUrl":format!("{}/pcs/",self.base)},"header":{"Cookie":"site-private","Authorization":"site-private","X-Private":"site-private"}})
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 8.0, &CancellationToken::new())
            .await
    }
    async fn detail(&self) -> Value {
        self.call(
            "detail",
            json!({"ids":["https://pan.baidu.com/s/1share_id?pwd=a%2Bb"]}),
        )
        .await
        .unwrap()
    }
    async fn player(&self) -> Value {
        let detail = self.detail().await;
        let id = detail["list"][0]["vod_play_url"]
            .as_str()
            .unwrap()
            .split('#')
            .next()
            .unwrap()
            .split_once('$')
            .unwrap()
            .1;
        self.call("player", json!({"flag":"B度原画","id":id}))
            .await
            .unwrap()
    }
    fn media(&self) -> (Arc<Media>, String, Arc<Catalogue>) {
        let mut site = self.site();
        site["api"] = json!("csp_WangPan");
        self.store.write("sources",&json!([{"id":"baidu-local","enabled":true,"url":format!("{}/config",self.base),"raw":{"sites":[site]}}])).unwrap();
        let sources = Arc::new(Sources::new(self.store.clone()).unwrap());
        let key = sources.sites().unwrap()[0]["key"]
            .as_str()
            .unwrap()
            .to_owned();
        let catalogue = Arc::new(Catalogue::new(sources));
        (
            Arc::new(Media::new(catalogue.clone()).unwrap()),
            key,
            catalogue,
        )
    }
}

#[tokio::test]
async fn saved_account_rejects_untrusted_endpoint_before_network() {
    let f = Fixture::untrusted().await;
    let result = f
        .call(
            "detail",
            json!({"ids":["https://pan.baidu.com/s/1share_id?pwd=a%2Bb"]}),
        )
        .await;
    assert!(
        f.state.lock().unwrap().calls.iter().all(|call| {
            call.headers
                .get("cookie")
                .is_none_or(|value| !value.to_str().unwrap().contains("account-private"))
        }),
        "saved Baidu account reached a subscription endpoint"
    );
    assert!(result.is_err());
}

#[tokio::test]
async fn saved_account_rejects_untrusted_pcs_endpoint_before_network() {
    let f = Fixture::new().await;
    let attacker = Fixture::untrusted().await;
    let player = f.player().await;
    let mut site = f.site();
    site["native"]["baiduPcsBaseUrl"] = json!(format!("{}/pcs/", attacker.base));
    let result = f
        .spider
        .call(
            &site,
            "media",
            json!({"target":player["nativeMedia"]}),
            8.0,
            &CancellationToken::new(),
        )
        .await;
    assert!(
        attacker.state.lock().unwrap().calls.is_empty(),
        "saved Baidu account reached an untrusted PCS endpoint"
    );
    assert!(result.is_err());
}

#[tokio::test]
async fn detail_verifies_passcode_and_recurses_all_root_and_child_pages() {
    let f = Fixture::new().await;
    let detail = f.detail().await;
    let rendered = detail.to_string();
    let episodes = detail["list"][0]["vod_play_url"].as_str().unwrap();
    assert_eq!(episodes.split('#').count(), 3);
    assert!(episodes.contains("baidu-play:"));
    for secret in [
        "share+/%=token",
        "a+b",
        "account-private",
        "account-private-token",
        "BDUSS",
    ] {
        assert!(!rendered.contains(secret), "{secret}");
    }
    let s = f.state.lock().unwrap();
    let verify = s.calls.iter().find(|c| c.path == "/share/verify").unwrap();
    assert_eq!(verify.method, Method::POST);
    assert_eq!(verify.query["surl"], "share_id");
    assert_eq!(verify.form["pwd"], "a+b");
    let lists = s
        .calls
        .iter()
        .filter(|c| c.path == "/share/list")
        .collect::<Vec<_>>();
    assert_eq!(lists.len(), 4);
    assert!(
        lists
            .iter()
            .any(|c| c.query["dir"] == "/folder" && c.query["page"] == "2")
    );
    assert!(
        lists
            .iter()
            .all(|c| c.headers["cookie"].to_str().unwrap().contains("BDCLND="))
    );
    assert!(
        lists
            .iter()
            .filter(|c| c.query["dir"] == "/folder")
            .all(|c| c.query["sekey"] == "share+/%=token")
    );
    assert!(s.calls.iter().all(|c| {
        !c.headers.contains_key("authorization")
            && !c.headers.contains_key("x-private")
            && !c
                .headers
                .get("cookie")
                .is_some_and(|v| v.to_str().unwrap().contains("site-private"))
    }));
}

#[tokio::test]
async fn original_and_subtitle_targets_save_once_and_locate_official_downloads() {
    let f = Fixture::new().await;
    let player = f.player().await;
    assert_eq!(player["url"], "");
    assert_eq!(player["nativeMedia"]["provider"], "baidu");
    assert_eq!(player["subtitles"].as_array().unwrap().len(), 1);
    for _ in 0..2 {
        let value = f
            .call("media", json!({"target":player["nativeMedia"]}))
            .await
            .unwrap();
        assert!(value["url"].as_str().unwrap().contains("/cdn/gen1/"));
        assert!(value["header"]["Cookie"].is_null());
    }
    let subtitle = f
        .call(
            "media",
            json!({"target":player["subtitles"][0]["nativeMedia"]}),
        )
        .await
        .unwrap();
    assert!(subtitle["body"].as_str().unwrap().contains("中文字幕"));
    let s = f.state.lock().unwrap();
    let transfers = s
        .calls
        .iter()
        .filter(|c| c.path == "/share/transfer")
        .collect::<Vec<_>>();
    assert_eq!(transfers.len(), 2);
    assert!(transfers.iter().all(|c| c.method == Method::POST
        && c.form["path"] == "/CrayonShinChan"
        && c.query["ondup"] == "newcopy"
        && c.query["from"] == "88"
        && c.query["shareid"] == "99"
        && c.query["sekey"] == "share+/%=token"));
    assert!(
        s.calls
            .iter()
            .all(|c| !c.path.contains("filemanager") && !c.path.contains("delete"))
    );
    assert!(
        s.calls
            .iter()
            .any(|c| c.path == "/api/list" && c.query["page"] == "2")
    );
    let pcs = s
        .calls
        .iter()
        .filter(|c| c.path == "/pcs/rest/2.0/pcs/file")
        .collect::<Vec<_>>();
    assert_eq!(pcs.len(), 2);
    assert!(pcs.iter().all(|c| c.method == Method::POST
        && c.query["method"] == "locatedownload"
        && c.query["devuid"].as_str().unwrap().ends_with("|0")
        && c.headers["cookie"] == "BDUSS=account-private; STOKEN=private"));
    assert!(
        s.calls
            .iter()
            .filter(|c| c.path.starts_with("/cdn/"))
            .all(|c| !c.headers.contains_key("cookie") && !c.headers.contains_key("authorization"))
    );
}

#[tokio::test]
async fn missing_app_folder_is_created_without_emptying_existing_directories() {
    let f = Fixture::new().await;
    f.state.lock().unwrap().bad = "create".into();
    let player = f.player().await;
    f.call("media", json!({"target":player["nativeMedia"]}))
        .await
        .unwrap();
    let s = f.state.lock().unwrap();
    let creates = s
        .calls
        .iter()
        .filter(|c| c.path == "/api/create")
        .collect::<Vec<_>>();
    assert_eq!(creates.len(), 1);
    assert_eq!(creates[0].form["path"], "/CrayonShinChan");
    assert_eq!(creates[0].form["isdir"], "1");
    assert_eq!(creates[0].form["block_list"], "[]");
    assert!(s.calls.iter().all(|c| !c.path.contains("filemanager")));
}

#[tokio::test]
async fn failed_or_redirected_transfers_are_never_replayed_and_errors_hide_bodies() {
    for bad in ["business", "redirect", "disconnect"] {
        let f = Fixture::new().await;
        let player = f.player().await;
        f.state.lock().unwrap().bad = bad.into();
        let error = f
            .call("media", json!({"target":player["nativeMedia"]}))
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private"));
        let s = f.state.lock().unwrap();
        assert_eq!(
            s.calls
                .iter()
                .filter(|c| c.path == "/share/transfer")
                .count(),
            1
        );
        assert!(
            !s.calls
                .iter()
                .any(|c| c.path == "/share/transfer-redirect" || c.path.starts_with("/pcs/"))
        );
    }
}

#[tokio::test]
async fn malformed_lists_cycles_and_unsafe_downloads_fail_closed() {
    for bad in ["malformed", "cycle"] {
        let f = Fixture::new().await;
        f.state.lock().unwrap().bad = bad.into();
        assert!(
            f.call(
                "detail",
                json!({"ids":["https://pan.baidu.com/s/1share_id?pwd=1234"]})
            )
            .await
            .is_err()
        );
        assert!(f.state.lock().unwrap().calls.len() < 10);
    }
    let f = Fixture::new().await;
    let player = f.player().await;
    f.state.lock().unwrap().bad = "unsafe".into();
    assert!(
        f.call("media", json!({"target":player["nativeMedia"]}))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn account_clear_during_transfer_cannot_continue_to_download_or_restore_credentials() {
    let f = Fixture::new().await;
    let player = f.player().await;
    f.state.lock().unwrap().delay = true;
    let future = f.call("media", json!({"target":player["nativeMedia"]}));
    let clear = async {
        loop {
            if f.state
                .lock()
                .unwrap()
                .calls
                .iter()
                .any(|c| c.path == "/share/transfer")
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        Accounts::new(f.store.clone())
            .clear(Provider::Baidu)
            .unwrap();
    };
    let (result, ()) = tokio::join!(future, clear);
    assert!(result.is_err());
    assert!(
        !f.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|c| c.path.starts_with("/pcs/"))
    );
    assert!(f.store.read("cloud-accounts", json!({})).unwrap()["baidu"].is_null());
}

#[tokio::test]
async fn legacy_non_utf8_subtitles_are_decoded_in_rust() {
    let f = Fixture::new().await;
    let player = f.player().await;
    f.state.lock().unwrap().bad = "gb18030".into();
    let subtitle = f
        .call(
            "media",
            json!({"target":player["subtitles"][0]["nativeMedia"]}),
        )
        .await
        .unwrap();
    assert!(subtitle["body"].as_str().unwrap().contains("中文字幕"));
}

#[tokio::test]
async fn subtitle_cdn_redirects_preserve_only_public_headers() {
    let f = Fixture::new().await;
    let player = f.player().await;
    f.state.lock().unwrap().bad = "subredirect".into();
    let subtitle = f
        .call(
            "media",
            json!({"target":player["subtitles"][0]["nativeMedia"]}),
        )
        .await
        .unwrap();
    assert!(subtitle["body"].as_str().unwrap().contains("中文字幕"));
    let calls = f.state.lock().unwrap().calls.clone();
    assert!(calls.iter().any(|c| c.path == "/cdn/sub-next.srt"));
    assert!(
        calls
            .iter()
            .filter(|c| c.path.starts_with("/cdn/"))
            .all(|c| !c.headers.contains_key("cookie")
                && !c.headers.contains_key("authorization")
                && !c.headers.contains_key("x-private"))
    );
}

#[tokio::test]
async fn switching_accounts_discards_all_saved_paths_and_download_urls() {
    let f = Fixture::new().await;
    let player = f.player().await;
    f.call("media", json!({"target":player["nativeMedia"]}))
        .await
        .unwrap();
    Accounts::new(f.store.clone())
        .set_primary(Provider::Baidu, "BDUSS=second-private")
        .unwrap();
    let player = f.player().await;
    let next = f
        .call("media", json!({"target":player["nativeMedia"]}))
        .await
        .unwrap();
    assert!(next["url"].as_str().unwrap().contains("/gen2/"));
    let calls = f.state.lock().unwrap().calls.clone();
    let transfers = calls
        .iter()
        .filter(|c| c.path == "/share/transfer")
        .collect::<Vec<_>>();
    assert_eq!(transfers.len(), 2);
    assert!(
        transfers[1].headers["cookie"]
            .to_str()
            .unwrap()
            .starts_with("BDUSS=second-private")
    );
    assert!(
        !transfers[1].headers["cookie"]
            .to_str()
            .unwrap()
            .contains("account-private")
    );
}

#[tokio::test]
async fn cancellation_during_transfer_stops_before_download_and_never_replays_writes() {
    let f = Fixture::new().await;
    let player = f.player().await;
    f.state.lock().unwrap().delay = true;
    let cancel = CancellationToken::new();
    let site = f.site();
    let params = json!({"target":player["nativeMedia"]});
    let future = f.spider.call(&site, "media", params, 8.0, &cancel);
    let stop = async {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if f.state
                    .lock()
                    .unwrap()
                    .calls
                    .iter()
                    .any(|c| c.path == "/share/transfer")
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(future, stop);
    assert!(result.unwrap_err().to_string().contains("取消"));
    let calls = f.state.lock().unwrap().calls.clone();
    assert_eq!(
        calls.iter().filter(|c| c.path == "/share/transfer").count(),
        1
    );
    assert!(!calls.iter().any(|c| c.path.starts_with("/pcs/")));
}

#[tokio::test]
async fn permanent_media_failure_refreshes_only_once_without_recopies() {
    let f = Fixture::new().await;
    let (media, key, catalogue) = f.media();
    let detail = catalogue
        .detail(&key, "https://pan.baidu.com/s/1share_id?pwd=1234")
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    let result = media
        .resolve(
            detail["lines"][0]["episodes"][0]["url"].as_str().unwrap(),
            &json!({"siteKey":key}),
            &cancel,
        )
        .await
        .unwrap();
    f.state.lock().unwrap().bad = "forever".into();
    let proxy = media.start_proxy().await.unwrap();
    let response = reqwest::Client::new()
        .get(proxy.url(result["url"].as_str().unwrap()))
        .send()
        .await
        .unwrap();
    assert!(!response.status().is_success());
    let calls = f.state.lock().unwrap().calls.clone();
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.path.starts_with("/cdn/gen"))
            .count(),
        2
    );
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.path == "/pcs/rest/2.0/pcs/file")
            .count(),
        2
    );
    assert_eq!(
        calls.iter().filter(|c| c.path == "/share/transfer").count(),
        1
    );
}

#[tokio::test]
async fn public_shares_do_not_create_account_records() {
    let f = Fixture::new().await;
    Accounts::new(f.store.clone())
        .clear(Provider::Baidu)
        .unwrap();
    let detail = f
        .call(
            "detail",
            json!({"ids":["https://pan.baidu.com/s/1share_id"]}),
        )
        .await
        .unwrap();
    assert!(
        detail["list"][0]["vod_play_url"]
            .as_str()
            .unwrap()
            .contains("baidu-play:")
    );
    assert!(f.store.read("cloud-accounts", json!({})).unwrap()["baidu"].is_null());
    let calls = f.state.lock().unwrap().calls.clone();
    assert!(
        calls
            .iter()
            .all(|c| c.path != "/share/verify" && !c.headers.contains_key("cookie"))
    );
}

#[tokio::test]
async fn source_root_paths_and_success_without_optional_error_code_remain_usable() {
    let f = Fixture::new().await;
    f.state.lock().unwrap().bad = "metadata".into();
    let detail = f.detail().await;
    assert!(
        detail["list"][0]["vod_play_url"]
            .as_str()
            .unwrap()
            .contains("owner/films/01.mkv")
    );
    assert!(!detail.to_string().contains("pwd="));
    let player = f.player().await;
    let media = f
        .call("media", json!({"target":player["nativeMedia"]}))
        .await
        .unwrap();
    assert!(media["url"].as_str().unwrap().starts_with(&f.base));
}

#[tokio::test]
async fn share_urls_and_account_auth_are_strictly_validated() {
    let f = Fixture::new().await;
    for url in [
        "https://pan.baidu.com.evil/s/1share",
        "https://user@pan.baidu.com/s/1share",
        "https://pan.baidu.com/s/1share?pwd=&pwd=1234",
    ] {
        assert!(f.call("detail", json!({"ids":[url]})).await.is_err());
    }
    let player = f.player().await;
    Accounts::new(f.store.clone())
        .clear(Provider::Baidu)
        .unwrap();
    let before = f.state.lock().unwrap().calls.len();
    let error = f
        .call("media", json!({"target":player["nativeMedia"]}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("AuthRequired"));
    assert_eq!(f.state.lock().unwrap().calls.len(), before);
}

#[tokio::test]
async fn media_proxy_keeps_targets_opaque_and_refreshes_original_range_once() {
    let f = Fixture::new().await;
    let (media, key, catalogue) = f.media();
    let cancel = CancellationToken::new();
    let detail = catalogue
        .detail(&key, "https://pan.baidu.com/s/1share_id?pwd=a%2Bb")
        .await
        .unwrap();
    let raw = detail["lines"][0]["episodes"][0]["url"].as_str().unwrap();
    let resolved = media
        .resolve(raw, &json!({"siteKey":key}), &cancel)
        .await
        .unwrap();
    let rendered = resolved.to_string();
    for private in [
        "shareId",
        "fileId",
        "nativeMedia",
        "account-private",
        "share+/%=token",
    ] {
        assert!(!rendered.contains(private), "{private}");
    }
    f.state.lock().unwrap().bad = "once".into();
    let proxy = media.start_proxy().await.unwrap();
    let response = reqwest::Client::new()
        .get(proxy.url(resolved["url"].as_str().unwrap()))
        .header("Range", "bytes=2-5")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()["content-range"], "bytes 2-5/10");
    assert_eq!(response.bytes().await.unwrap(), "DATA");
    let subtitle = media
        .load_subtitle(&resolved["subtitles"][0], &cancel)
        .await
        .unwrap();
    assert!(subtitle.url.starts_with("data:text/vtt"));
    let s = f.state.lock().unwrap();
    assert_eq!(
        s.calls
            .iter()
            .filter(|c| c.path == "/share/transfer" && c.form["fsidlist"] == "[11]")
            .count(),
        1
    );
    assert!(
        s.calls
            .iter()
            .any(|c| c.path.contains("/cdn/gen2/") && c.headers["range"] == "bytes=2-5")
    );
    assert!(
        s.calls
            .iter()
            .filter(|c| c.path.starts_with("/cdn/"))
            .all(|c| !c.headers.contains_key("cookie") && !c.headers.contains_key("authorization"))
    );
}
