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
    raw_query: String,
    query: Value,
    body: Value,
    headers: HeaderMap,
    method: Method,
}
#[derive(Default)]
struct State {
    calls: Vec<Call>,
    bad: String,
}
struct Fixture {
    base: String,
    state: Arc<Mutex<State>>,
    spider: Spider,
    store: Arc<Store>,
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
        let f = Self::untrusted().await;
        f.store.allow_loopback_account_origin(&f.base).unwrap();
        f
    }
    async fn untrusted() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let app = Router::new().fallback(any({let state=state.clone(); let base=base.clone(); move |method: Method, uri: Uri, headers: HeaderMap, bytes: Bytes| {let state=state.clone(); let base=base.clone(); async move {
            let query: serde_json::Map<String, Value> = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).map(|(k,v)|(k.into_owned(),json!(v))).collect();
            let body=serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
            let (bad,generation)={let mut state=state.lock().unwrap(); state.calls.push(Call{path:uri.path().into(),raw_query:uri.query().unwrap_or("").into(),query:json!(query),body:body.clone(),headers:headers.clone(),method}); (state.bad.clone(),state.calls.iter().filter(|call|call.path=="/api/v2/share/download/info").count())};
            if uri.path().starts_with("/cdn/") {
                if bad=="always403"||(bad=="once403"&&uri.path().contains("/gen1/")) {return (StatusCode::FORBIDDEN,"private-cdn-body").into_response();}
                if headers.get("range").is_none_or(|value|value!="bytes=2-5") {return (StatusCode::RANGE_NOT_SATISFIABLE,"expected bounded range").into_response();}
                return (StatusCode::PARTIAL_CONTENT,[("content-type","video/x-matroska"),("content-range","bytes 2-5/10"),("accept-ranges","bytes")],"DATA").into_response();
            }
            if bad=="redirect" { return (StatusCode::FOUND,[("location","http://127.0.0.1:1/private")],"").into_response(); }
            if bad=="http" {return (StatusCode::UNAUTHORIZED,"private-access-token").into_response();}
            if bad=="business" {return axum::Json(json!({"code":401,"message":"private-access-token"})).into_response();}
            let data=match uri.path() {
                "/api/get/server/time"=>match bad.as_str() {
                    "time-milliseconds"=>json!({"timestamp":1_700_000_000_000_u64}),
                    "time-string"=>json!({"timestamp":"1700000000"}),
                    "time-negative"=>json!({"timestamp":-1}),
                    "time-zero"=>json!({"timestamp":0}),
                    "time-short"=>json!({"timestamp":999_999_999_u64}),
                    "time-overflow"=>json!({"timestamp":u64::MAX}),
                    "time-fraction"=>json!({"timestamp":1_700_000_000.5_f64}),
                    "time-missing"=>json!({}),
                    _=>json!({"timestamp":1_700_000_000_u64}),
                },
                "/api/share/get"=>{
                    if bad=="list" {return axum::Json(json!({"code":0,"data":{"InfoList":{}}})).into_response();}
                    let parent=query.get("ParentFileId").and_then(Value::as_str).unwrap_or("0");
                    let page=query.get("Page").and_then(Value::as_str).unwrap_or("1");
                    if bad=="late-page"&&parent=="0"&&page=="2" {return axum::Json(json!({"code":0,"data":{"InfoList":{}}})).into_response();}
                    let file=|id:u64,name:&str,kind:u64|json!({"FileId":id,"FileName":name,"Type":kind,"Size":1024,"Etag":format!("etag-{id}"),"S3KeyFlag":"flag+/%=","Trashed":0,"Status":0});
                    if bad=="cycle" {json!({"InfoList":[file(10,"循环",1)],"Next":-1})}
                    else if bad=="duplicate" {json!({"InfoList":[file(11,"01.mkv",0)],"Next":"again"})}
                    else if bad=="removed"&&parent=="0" {json!({"InfoList":[file(10,"子目录",1)],"Next":-1})}
                    else if parent=="0"&&page=="1" {json!({"InfoList":[file(10,"子目录",1),file(11,"01#$ .mkv",0)],"Next":"cursor+/%="})}
                    else if parent=="0" {json!({"InfoList":[file(13,"说明.txt",0)],"Next":-1})}
                    else {json!({"InfoList":[file(12,"02.mp4",0)],"Next":-1})}
                },
                "/api/v2/share/download/info"=>{
                    let prefix=match bad.as_str() {
                        "unsafe"=>"file:///C:/private".into(),
                        "credential"=>"https://cdn-user:cdn-password@cdn.invalid".into(),
                        _=>base.clone(),
                    };
                    let path=match bad.as_str() {
                        "once403"|"always403"=>format!("/cdn/gen{generation}/video.mkv?sig=a%2Fb+keep&token=opaque=="),
                        "fragment"=>"/cdn/video.mkv?sig=opaque#fragment".into(),
                        "backslash"=>r"/cdn\video.mkv?sig=opaque".into(),
                        "control"=>"/cdn/video.mkv?sig=opaque\n".into(),
                        _=>"/cdn/video.mkv?sig=a%2Fb+keep&token=opaque==".into(),
                    };
                    json!({"dispatchList":[{"prefix":prefix}],"downloadPath":path})
                },
                _=>return (StatusCode::NOT_FOUND,"missing fixture endpoint").into_response(),
            };
            axum::Json(json!({"code":0,"data":data})).into_response()
        }}}));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        Accounts::new(store.clone())
            .set_primary(Provider::Pan123, "account-private-token")
            .unwrap();
        Self {
            base,
            state,
            spider: Spider::new(store.clone(), Net::new().unwrap()),
            store,
            task,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"pan123-fixture","spiderClass":"com.github.catvod.spider.WangPan","native":{"pan123BaseUrl":format!("{}/api/",self.base),"pan123WebBaseUrl":format!("{}/",self.base)},"header":{"Cookie":"site-private","Authorization":"site-private","X-Private":"site-private"}})
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
            .await
    }
    async fn detail(&self) -> Value {
        self.call("detail",json!({"ids":["https://www.123865.com/s/demo-share.html?pwd=p%2B%2F"],"cloudProvider":"pan123"})).await.unwrap()
    }
    async fn player(&self) -> Value {
        let detail = self.detail().await;
        let episode = detail["list"][0]["vod_play_url"]
            .as_str()
            .unwrap()
            .split('#')
            .next()
            .unwrap();
        let id = episode.split_once('$').unwrap().1;
        self.call(
            "player",
            json!({"flag":"123原画","id":id,"cloudProvider":"pan123"}),
        )
        .await
        .unwrap()
    }
    fn media(&self) -> (Arc<Media>, String, Arc<Catalogue>) {
        let mut site = self.site();
        site["api"] = json!("csp_WangPan");
        self.store.write("sources", &json!([{"id":"pan123-local","enabled":true,"url":format!("{}/config",self.base),"raw":{"sites":[site]}}])).unwrap();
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
            json!({"ids":["https://www.123865.com/s/demo-share.html"],"cloudProvider":"pan123"}),
        )
        .await;
    assert!(
        f.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .all(|call| { call.headers.get("authorization").is_none() }),
        "saved 123 account reached a subscription endpoint"
    );
    assert!(result.is_err());
}

#[tokio::test]
async fn official_share_pages_are_recursive_and_do_not_forward_site_credentials() {
    let f = Fixture::new().await;
    let detail = f.detail().await;
    assert_eq!(detail["list"][0]["vod_play_from"], "123原画");
    let episodes = detail["list"][0]["vod_play_url"].as_str().unwrap();
    assert_eq!(episodes.split('#').count(), 2);
    assert!(episodes.contains("子目录/02.mp4"));
    assert!(!detail.to_string().contains("p+/"));
    let state = f.state.lock().unwrap();
    let calls = state
        .calls
        .iter()
        .filter(|c| c.path.ends_with("share/get"))
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 3);
    assert!(calls.iter().any(|c| c.query["next"] == "cursor+/%="));
    for call in &state.calls {
        assert!(!call.headers.contains_key("cookie"));
        assert!(!call.headers.contains_key("x-private"));
        assert_eq!(
            call.headers["authorization"],
            "Bearer account-private-token"
        );
        assert_eq!(call.headers["platform"], "web");
        assert_eq!(call.headers["app-version"], "175");
    }
    assert!(calls.iter().all(|c| c.query["SharePwd"] == "p+/"
        && c.query["shareKey"] == "demo-share"
        && c.method == Method::GET));
    assert!(calls.iter().all(|c| {
        c.query.as_object().unwrap().iter().any(|(k, v)| {
            k.bytes().all(|b| b.is_ascii_digit())
                && v.as_str().is_some_and(|s| s.starts_with("1700000000-"))
        })
    }));
}
#[tokio::test]
async fn native_media_uses_only_listed_metadata_and_preserves_dispatch_bytes() {
    let f = Fixture::new().await;
    let player = f.player().await;
    assert_eq!(player["nativeMedia"]["provider"], "pan123");
    assert_eq!(player["parse"], 0);
    let result = f
        .call("media", json!({"target":player["nativeMedia"]}))
        .await
        .unwrap();
    assert_eq!(
        result["url"],
        format!("{}/cdn/video.mkv?sig=a%2Fb+keep&token=opaque==", f.base)
    );
    assert!(!result.to_string().contains("account-private"));
    let state = f.state.lock().unwrap();
    let call = state
        .calls
        .iter()
        .find(|c| c.path.ends_with("download/info"))
        .unwrap();
    assert_eq!(call.method, Method::POST);
    assert_eq!(
        call.body,
        json!({"ShareKey":"demo-share","FileID":11,"S3keyFlag":"flag+/%=","Size":1024,"Etag":"etag-11"})
    );
}
#[tokio::test]
async fn anonymous_scopes_keep_listed_files_and_refresh_each_download() {
    let f = Fixture::new().await;
    Accounts::new(f.store.clone())
        .clear(Provider::Pan123)
        .unwrap();
    let player = f.player().await;
    for force_refresh in [false, true] {
        f.call(
            "media",
            json!({"target":player["nativeMedia"],"forceRefresh":force_refresh}),
        )
        .await
        .unwrap();
    }
    let state = f.state.lock().unwrap();
    assert!(
        state
            .calls
            .iter()
            .all(|c| !c.headers.contains_key("authorization"))
    );
    assert_eq!(
        state
            .calls
            .iter()
            .filter(|c| c.path.ends_with("download/info"))
            .count(),
        2
    );
    assert_eq!(
        state
            .calls
            .iter()
            .filter(|c| c.path.ends_with("get/server/time"))
            .count(),
        1
    );
}
#[tokio::test]
async fn invalid_server_times_do_not_authorize_files_or_poison_later_valid_requests() {
    for bad in [
        "time-milliseconds",
        "time-string",
        "time-negative",
        "time-zero",
        "time-short",
        "time-overflow",
        "time-fraction",
        "time-missing",
    ] {
        let f = Fixture::new().await;
        f.state.lock().unwrap().bad = bad.into();
        let error = f
            .call(
                "detail",
                json!({"ids":["https://www.123865.com/s/demo-share.html"],"cloudProvider":"pan123"}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("时间"), "{bad}: {error}");
        {
            let state = f.state.lock().unwrap();
            assert_eq!(state.calls.len(), 1, "{bad}");
            assert_eq!(state.calls[0].path, "/api/get/server/time", "{bad}");
        }
        f.state.lock().unwrap().bad.clear();
        let player = f.player().await;
        f.call("media", json!({"target":player["nativeMedia"]}))
            .await
            .unwrap();
        let state = f.state.lock().unwrap();
        assert_eq!(
            state
                .calls
                .iter()
                .filter(|call| call.path == "/api/get/server/time")
                .count(),
            2,
            "{bad}"
        );
        assert_eq!(
            state
                .calls
                .iter()
                .filter(|call| call.path.ends_with("download/info"))
                .count(),
            1,
            "{bad}"
        );
    }
}
#[tokio::test]
async fn relisting_revokes_removed_files_and_switching_accounts_revokes_old_targets() {
    let f = Fixture::new().await;
    let player = f.player().await;
    f.state.lock().unwrap().bad = "removed".into();
    f.detail().await;
    assert!(
        f.call("media", json!({"target":player["nativeMedia"]}))
            .await
            .is_err()
    );
    f.state.lock().unwrap().bad.clear();
    let player = f.player().await;
    Accounts::new(f.store.clone())
        .set_primary(Provider::Pan123, "different-account-token")
        .unwrap();
    assert!(
        f.call("media", json!({"target":player["nativeMedia"]}))
            .await
            .is_err()
    );
    assert!(
        !f.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|c| c.path.ends_with("download/info"))
    );
}
#[tokio::test]
async fn fabricated_media_and_cleared_accounts_cannot_reuse_authorization() {
    let f = Fixture::new().await;
    let player = f.player().await;
    let mut target = player["nativeMedia"].clone();
    target["fileId"] = json!("999");
    assert!(f.call("media", json!({"target":target})).await.is_err());
    Accounts::new(f.store.clone())
        .clear(Provider::Pan123)
        .unwrap();
    assert!(
        f.call("media", json!({"target":player["nativeMedia"]}))
            .await
            .is_err()
    );
    assert!(
        !f.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|c| c.path.ends_with("download/info"))
    );
}
#[tokio::test]
async fn failed_relisting_revokes_old_targets_until_complete_success_in_the_same_scope() {
    for bad in ["http", "business", "late-page"] {
        let f = Fixture::new().await;
        let detail = f.detail().await;
        let episode = detail["list"][0]["vod_play_url"]
            .as_str()
            .unwrap()
            .split('#')
            .next()
            .unwrap();
        let old_id = episode.split_once('$').unwrap().1;
        let params = json!({"flag":"123原画","id":old_id,"cloudProvider":"pan123"});
        let player = f.call("player", params.clone()).await.unwrap();
        let scope =
            f.store.read("cloud-accounts", json!({})).unwrap()["pan123"]["accountScope"].clone();
        assert!(scope.as_str().is_some_and(|value| !value.is_empty()));
        f.state.lock().unwrap().bad = bad.into();
        let error = f
            .call(
                "detail",
                json!({"ids":["https://www.123865.com/s/demo-share.html?pwd=p%2B%2F"],"cloudProvider":"pan123"}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private-access-token"), "{bad}");
        f.state.lock().unwrap().bad.clear();
        let before = f.state.lock().unwrap().calls.len();
        assert!(f.call("player", params.clone()).await.is_err(), "{bad}");
        assert!(
            f.call("media", json!({"target":player["nativeMedia"]}))
                .await
                .is_err(),
            "{bad}"
        );
        assert_eq!(f.state.lock().unwrap().calls.len(), before, "{bad}");
        assert_eq!(
            f.store.read("cloud-accounts", json!({})).unwrap()["pan123"]["accountScope"],
            scope,
            "{bad}"
        );
        let fresh = f.detail().await;
        assert_eq!(
            fresh["list"][0]["vod_play_url"], detail["list"][0]["vod_play_url"],
            "{bad}"
        );
        // The same scope may reuse a target only after its file is fully relisted.
        f.call("player", params).await.unwrap();
        f.call("media", json!({"target":player["nativeMedia"]}))
            .await
            .unwrap();
        assert_eq!(
            f.store.read("cloud-accounts", json!({})).unwrap()["pan123"]["accountScope"],
            scope,
            "{bad}"
        );
        assert_eq!(
            f.state
                .lock()
                .unwrap()
                .calls
                .iter()
                .filter(|call| call.path.ends_with("download/info"))
                .count(),
            1,
            "{bad}"
        );
    }
}
#[tokio::test]
async fn malformed_or_repeating_share_pages_fail_closed() {
    for bad in ["list", "cycle", "duplicate", "business", "http", "redirect"] {
        let f = Fixture::new().await;
        f.state.lock().unwrap().bad = bad.into();
        let error = f
            .call(
                "detail",
                json!({"ids":["https://www.123pan.com/s/demo-share.html"]}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private-access-token"));
        assert!(f.state.lock().unwrap().calls.len() < 10);
    }
}
#[tokio::test]
async fn unsafe_dispatch_and_unrelated_resources_are_rejected() {
    let f = Fixture::new().await;
    let player = f.player().await;
    for bad in ["unsafe", "credential", "fragment", "backslash", "control"] {
        f.state.lock().unwrap().bad = bad.into();
        let error = f
            .call("media", json!({"target":player["nativeMedia"]}))
            .await
            .unwrap_err()
            .to_string();
        for private in ["cdn-password", "account-private", "site-private"] {
            assert!(!error.contains(private), "{bad}");
        }
    }
    let count = f.state.lock().unwrap().calls.len();
    assert!(
        f.call(
            "media",
            json!({"target":player["nativeMedia"],"resource":"https://private.invalid/"})
        )
        .await
        .is_err()
    );
    assert_eq!(f.state.lock().unwrap().calls.len(), count);
}

#[tokio::test]
async fn application_media_proxy_preserves_range_and_opaque_urls_and_refreshes_403_once() {
    // These local fixtures verify application contracts, not public-service playback.
    for (mode, requests) in [("", 1), ("once403", 2), ("always403", 2)] {
        let f = Fixture::new().await;
        let (media, key, catalogue) = f.media();
        let detail = catalogue
            .detail(&key, "https://www.123865.com/s/demo-share.html?pwd=p%2B%2F")
            .await
            .unwrap();
        let raw = detail["lines"][0]["episodes"][0]["url"].as_str().unwrap();
        let resolved = media
            .resolve(raw, &json!({"siteKey":key}), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(resolved["ok"], true);
        let address = resolved["url"].as_str().unwrap();
        assert!(address.starts_with("https://crayon-inline.invalid/native/"));
        for private in [
            "shareId",
            "fileId",
            "nativeMedia",
            "accountScope",
            "demo-share",
            "account-private",
            "site-private",
            "sig=",
        ] {
            assert!(!resolved.to_string().contains(private), "{mode}: {private}");
        }
        assert!(
            !f.state
                .lock()
                .unwrap()
                .calls
                .iter()
                .any(|call| call.path.ends_with("download/info"))
        );
        f.state.lock().unwrap().bad = mode.into();
        let proxy = media.start_proxy().await.unwrap();
        let response = reqwest::Client::new()
            .get(proxy.url(address))
            .header("Range", "bytes=2-5")
            .header("Cookie", "proxy-client-private")
            .header("Authorization", "proxy-client-private")
            .header("X-Private", "proxy-client-private")
            .send()
            .await
            .unwrap();
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert!(!response.headers().contains_key("x-crayon-media-url"));
        if mode == "always403" {
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert_eq!(response.text().await.unwrap(), "private-cdn-body");
        } else {
            assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
            assert_eq!(response.headers()["content-range"], "bytes 2-5/10");
            assert_eq!(response.headers()["accept-ranges"], "bytes");
            assert_eq!(response.headers()["content-length"], "4");
            assert_eq!(response.headers()["content-type"], "video/x-matroska");
            assert_eq!(response.bytes().await.unwrap(), "DATA");
        }
        let state = f.state.lock().unwrap();
        let downloads = state
            .calls
            .iter()
            .filter(|call| call.path == "/api/v2/share/download/info")
            .collect::<Vec<_>>();
        let cdn = state
            .calls
            .iter()
            .filter(|call| call.path.starts_with("/cdn/"))
            .collect::<Vec<_>>();
        assert_eq!(downloads.len(), requests, "{mode}");
        assert_eq!(cdn.len(), requests, "{mode}");
        assert!(downloads.iter().all(|call|call.method==Method::POST
            && call.body==json!({"ShareKey":"demo-share","FileID":11,"S3keyFlag":"flag+/%=","Size":1024,"Etag":"etag-11"})
            && call.headers["authorization"]=="Bearer account-private-token"
            && !call.headers.contains_key("range")
            && !call.headers.contains_key("cookie")
            && !call.headers.contains_key("x-private")));
        for (index, call) in cdn.iter().enumerate() {
            assert_eq!(call.method, Method::GET);
            assert_eq!(call.headers["range"], "bytes=2-5");
            assert_eq!(call.raw_query, "sig=a%2Fb+keep&token=opaque==");
            assert_eq!(call.headers["referer"], format!("{}/", f.base));
            for private in ["cookie", "authorization", "x-private"] {
                assert!(!call.headers.contains_key(private), "{mode}: {private}");
            }
            let expected = if mode.is_empty() {
                "/cdn/video.mkv".into()
            } else {
                format!("/cdn/gen{}/video.mkv", index + 1)
            };
            assert_eq!(call.path, expected);
        }
    }
}

#[tokio::test]
async fn application_media_sessions_stay_revoked_after_account_clear_or_switch_and_relisting() {
    for replacement in [None, Some("replacement-account-token")] {
        let f = Fixture::new().await;
        let (media, key, catalogue) = f.media();
        let share = "https://www.123865.com/s/demo-share.html?pwd=p%2B%2F";
        let detail = catalogue.detail(&key, share).await.unwrap();
        let raw = detail["lines"][0]["episodes"][0]["url"].as_str().unwrap();
        let cancel = CancellationToken::new();
        let resolved = media
            .resolve(raw, &json!({"siteKey":key}), &cancel)
            .await
            .unwrap();
        let old_address = resolved["url"].as_str().unwrap();
        let proxy = media.start_proxy().await.unwrap();
        let client = reqwest::Client::new();
        let initial = client
            .get(proxy.url(old_address))
            .header("Range", "bytes=2-5")
            .send()
            .await
            .unwrap();
        assert_eq!(initial.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(initial.bytes().await.unwrap(), "DATA");
        let accounts = Accounts::new(f.store.clone());
        if let Some(token) = replacement {
            accounts.set_primary(Provider::Pan123, token).unwrap();
        } else {
            accounts.clear(Provider::Pan123).unwrap();
        }
        let before = f.state.lock().unwrap().calls.len();
        let revoked = client
            .get(proxy.url(old_address))
            .header("Range", "bytes=2-5")
            .send()
            .await
            .unwrap();
        assert_eq!(revoked.status(), StatusCode::BAD_GATEWAY);
        let error = revoked.text().await.unwrap();
        assert!(error.contains("账号已清除或切换"));
        for private in [
            "account-private",
            "replacement-account",
            "site-private",
            "sig=",
        ] {
            assert!(!error.contains(private));
        }
        assert!(
            media
                .resolve(raw, &json!({"siteKey":key}), &cancel)
                .await
                .is_err()
        );
        assert_eq!(f.state.lock().unwrap().calls.len(), before);
        let detail = catalogue.detail(&key, share).await.unwrap();
        let new_raw = detail["lines"][0]["episodes"][0]["url"].as_str().unwrap();
        let fresh = media
            .resolve(new_raw, &json!({"siteKey":key}), &cancel)
            .await
            .unwrap();
        let new_address = fresh["url"].as_str().unwrap();
        assert_ne!(new_address, old_address);
        let response = client
            .get(proxy.url(new_address))
            .header("Range", "bytes=2-5")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.bytes().await.unwrap(), "DATA");
        let before = f.state.lock().unwrap().calls.len();
        let still_revoked = client
            .get(proxy.url(old_address))
            .header("Range", "bytes=2-5")
            .send()
            .await
            .unwrap();
        assert_eq!(still_revoked.status(), StatusCode::BAD_GATEWAY);
        assert!(
            still_revoked
                .text()
                .await
                .unwrap()
                .contains("账号已清除或切换")
        );
        let state = f.state.lock().unwrap();
        assert_eq!(state.calls.len(), before);
        let downloads = state
            .calls
            .iter()
            .filter(|call| call.path == "/api/v2/share/download/info")
            .collect::<Vec<_>>();
        assert_eq!(downloads.len(), 2);
        if replacement.is_some() {
            assert_eq!(
                downloads[1].headers["authorization"],
                "Bearer replacement-account-token"
            );
        } else {
            assert!(!downloads[1].headers.contains_key("authorization"));
        }
    }
}
