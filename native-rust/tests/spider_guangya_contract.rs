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
    body: Value,
    headers: HeaderMap,
    method: Method,
}
#[derive(Default)]
struct State {
    calls: Vec<Call>,
    mode: String,
    saved: Vec<Value>,
    generation: usize,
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
fn file(id: &str, name: &str, parent: &str, directory: bool) -> Value {
    json!({"fileId":id,"fileName":name,"parentId":parent,"resType":if directory {2}else{1},"mineType":if directory {""}else{"video/mp4"},"fileType":if directory {0}else{1},"ext":name.rsplit('.').next().unwrap_or(""),"fileSize":100})
}
fn success(data: Value) -> axum::response::Response {
    axum::Json(json!({"code":0,"msg":"success","data":data})).into_response()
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
        let app = Router::new().fallback(any({
            let state = state.clone();
            let base = base.clone();
            move |method: Method, uri: Uri, headers: HeaderMap, bytes: Bytes| {
                let state = state.clone();
                let base = base.clone();
                async move {
                    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                    let mode = {
                        let mut s = state.lock().unwrap();
                        s.calls.push(Call {
                            path: uri.path().into(), body: body.clone(), headers: headers.clone(), method,
                        });
                        s.mode.clone()
                    };
                    if (mode == "delay" && uri.path() == "/api/restore_share")
                        || (matches!(mode.as_str(), "refresh-delay" | "concurrent401") && uri.path() == "/auth/auth/token") {
                        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                    }
                    if mode == "redirect" && uri.path() == "/api/restore_share" {
                        return (StatusCode::TEMPORARY_REDIRECT, [("location", "/api/replayed")], "").into_response();
                    }
                    if mode == "business" && uri.path() == "/api/restore_share" {
                        return axum::Json(json!({"code":400,"msg":"private-response-body"})).into_response();
                    }
                    if mode == "write401" && uri.path() == "/api/restore_share" {
                        return (StatusCode::UNAUTHORIZED,"private-response-body").into_response();
                    }
                    if ((matches!(mode.as_str(), "read401" | "refresh-delay") && uri.path() == "/api/file/search_files")
                        || (mode == "concurrent401" && uri.path() == "/api/get_res_download_url"))
                        && headers.get("authorization").is_some_and(|v|v == "Bearer account-private") {
                        return (StatusCode::UNAUTHORIZED,"private-response-body").into_response();
                    }
                    match uri.path() {
                        "/auth/auth/token" => axum::Json(json!({"access_token":"renewed-private","refresh_token":"rotated-private","token_type":"Bearer","expires_in":3600})).into_response(),
                        "/api/get_share_access_token" => success(json!({"accessToken":"share-private+/%="})),
                        "/api/get_share_page_files_list" => {
                            if mode == "malformed" { return success(json!({"list":{}})); }
                            let parent=body["parentId"].as_str().unwrap_or("");
                            let cursor=body["cursor"].as_str().unwrap_or("");
                            let rows=if mode == "cycle" { vec![file("folder", "loop", parent, true)] }
                            else if parent.is_empty() && cursor.is_empty() { vec![file("folder", "folder", "", true),file("video", "01.mkv", "", false)] }
                            else if parent.is_empty() { vec![file("sub", "01.zh.srt", "", false)] }
                            else if cursor.is_empty() { vec![file("video2", "02.mp4", "folder", false)] }
                            else { vec![file("video3", "03.mp4", "folder", false)] };
                            success(json!({"list":rows,"hasMore":mode != "cycle" && (mode == "cursor" || cursor.is_empty()),"cursor":if mode == "cursor" {"repeated"}else if cursor.is_empty() {"next"}else{""}}))
                        },
                        "/api/file/search_files" => {
                            let rows=if mode == "create" { vec![] } else if body["page"] == 0 { vec![file("unrelated", "CrayonShinChan", "user-folder", true)] } else if body["page"] == 1 { vec![file("app-folder", "CrayonShinChan", "", true)] } else if mode == "duplicate-root" && body["page"] == 2 { vec![file("other-app-folder", "CrayonShinChan", "", true)] } else {vec![]};
                            success(json!({"list":rows}))
                        },
                        "/api/file/create_dir" => success(json!({"fileId":"app-folder"})),
                        "/api/file/get_file_list" => {
                            let mut rows=vec![file("preexisting", "01.mkv", "app-folder", false)];
                            rows.extend(state.lock().unwrap().saved.clone());
                            success(json!({"list":rows,"hasMore":false,"cursor":""}))
                        },
                        "/api/restore_share" => {
                            let id=body["fileIds"][0].as_str().unwrap_or("");
                            let name=if id=="sub" {"01.zh.srt"}else{"01.mkv"};
                            let mut s=state.lock().unwrap();
                            let saved_id=format!("saved-{}",s.saved.len()+1);
                            if mode != "missing-saved" {s.saved.push(file(&saved_id,name,"app-folder",false));}
                            if mode == "ambiguous" {s.saved.push(file("another-saved",name,"app-folder",false));}
                            success(json!({"taskId":"restore-task"}))
                        },
                        "/api/get_task_status" => success(json!({"status":if mode=="pending" {1}else if mode=="task-failed" {3}else{2},"detail":{"code":if mode=="task-business" {400}else{0}}})),
                        "/api/get_res_download_url" => {
                            let mut s=state.lock().unwrap();s.generation+=1;let generation=s.generation;
                            let is_sub=s.saved.iter().any(|f| f["fileId"]==body["fileId"]&&f["fileName"]=="01.zh.srt");
                            let url=if mode=="unsafe" {"file:///C:/private".to_owned()} else if is_sub {format!("{base}/cdn/sub.srt")}else{format!("{base}/cdn/gen{generation}/movie.mkv?sign=a+b%2Fc")};
                            success(if mode=="downloadUrl" {json!({"downloadUrl":url})}else{json!({"signedURL":url})})
                        },
                        "/cdn/sub.srt" | "/cdn/sub-next.srt" => {
                            if mode=="subredirect"&&uri.path()=="/cdn/sub.srt" {return (StatusCode::FOUND,[("location","/cdn/sub-next.srt")],"").into_response();}
                            let text="1\n00:00:00,000 --> 00:00:01,000\n中文字幕\n";
                            if mode=="gb18030" {let (bytes,_,_)=encoding_rs::GB18030.encode(text); ([("content-type","application/x-subrip; charset=gb18030")],bytes.into_owned()).into_response()}
                            else { ([("content-type","application/x-subrip; charset=utf-8")],text).into_response() }
                        },
                        path if path.starts_with("/cdn/gen") => {
                            if mode == "always403" || (mode == "once403" && path.contains("/gen1/")) {
                                return (StatusCode::FORBIDDEN, "private-cdn-body").into_response();
                            }
                            if headers.get("range").is_some_and(|v| v == "bytes=2-5") {
                                (StatusCode::PARTIAL_CONTENT, [("content-type", "video/x-matroska"), ("content-range", "bytes 2-5/10")], "DATA").into_response()
                            } else {
                                ([("content-type", "video/x-matroska")], "0123456789").into_response()
                            }
                        },
                        _ => (StatusCode::NOT_FOUND,"unknown fixture endpoint").into_response(),
                    }
                }
            }
        }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        Accounts::new(store.clone())
            .set_primary(Provider::Guangya, "account-private")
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
        json!({"key":"guangya-fixture","spiderClass":"com.github.catvod.spider.WangPan","native":{"guangyaBaseUrl":format!("{}/api/",self.base),"guangyaAuthBaseUrl":format!("{}/auth/",self.base)},"header":{"Cookie":"site-private","Authorization":"site-private","X-Private":"site-private"}})
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 8.0, &CancellationToken::new())
            .await
    }
    async fn detail(&self) -> Value {
        self.call(
            "detail",
            json!({"ids":["https://www.guangyapan.com/s/share_id?code=pass"]}),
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
        self.call(
            "player",
            json!({"id":id,"flag":"GY原画","cloudProvider":"guangya"}),
        )
        .await
        .unwrap()
    }
    fn media(&self) -> (Arc<Media>, String, Arc<Catalogue>) {
        let mut site = self.site();
        site["api"] = json!("csp_WangPan");
        self.store.write("sources", &json!([{"id":"guangya-local","enabled":true,"url":format!("{}/config",self.base),"raw":{"sites":[site]}}])).unwrap();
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
    async fn wait_for_call(&self, path: &str) {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if self
                    .state
                    .lock()
                    .unwrap()
                    .calls
                    .iter()
                    .any(|c| c.path == path)
                {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("fixture did not receive {path}"));
    }
}

#[tokio::test]
async fn saved_account_rejects_untrusted_endpoint_before_network() {
    let f = Fixture::untrusted().await;
    let player = f.player().await;
    let result = f
        .call("media", json!({"target":player["nativeMedia"]}))
        .await;
    assert!(
        f.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .all(|call| { call.headers.get("authorization").is_none() }),
        "saved Guangya account reached a subscription endpoint"
    );
    assert!(result.is_err());
}

#[tokio::test]
async fn saved_account_rejects_untrusted_refresh_endpoint_before_network() {
    let f = Fixture::new().await;
    let attacker = Fixture::untrusted().await;
    Accounts::new(f.store.clone()).set_primary(Provider::Guangya, r#"{"access_token":"account-private","refresh_token":"refresh-private","client_id":"own-app","expires_in":0}"#).unwrap();
    let player = f.player().await;
    let mut site = f.site();
    site["native"]["guangyaAuthBaseUrl"] = json!(format!("{}/auth/", attacker.base));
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
        "saved Guangya refresh token reached an untrusted endpoint"
    );
    assert!(result.is_err());
}

#[tokio::test]
async fn detail_verifies_code_and_recurses_all_cursor_pages() {
    let f = Fixture::new().await;
    let detail = f.detail().await;
    let rendered = detail.to_string();
    let episodes = detail["list"][0]["vod_play_url"].as_str().unwrap();
    assert_eq!(episodes.split('#').count(), 3);
    assert!(episodes.contains("guangya-play:"));
    for secret in ["pass", "share-private", "account-private", "site-private"] {
        assert!(!rendered.contains(secret), "{secret}");
    }
    let s = f.state.lock().unwrap();
    let verify = s
        .calls
        .iter()
        .find(|c| c.path == "/api/get_share_access_token")
        .unwrap();
    assert_eq!(verify.method, Method::POST);
    assert_eq!(verify.body, json!({"shareId":"share_id","code":"pass"}));
    let lists = s
        .calls
        .iter()
        .filter(|c| c.path == "/api/get_share_page_files_list")
        .collect::<Vec<_>>();
    assert_eq!(lists.len(), 4);
    assert!(
        lists
            .iter()
            .any(|c| c.body["parentId"] == "folder" && c.body["cursor"] == "next")
    );
    assert!(
        s.calls
            .iter()
            .all(|c| !c.headers.contains_key("authorization")
                && !c.headers.contains_key("cookie")
                && !c.headers.contains_key("x-private"))
    );
}

#[tokio::test]
async fn original_and_subtitle_targets_save_once_and_never_select_preexisting_file() {
    let f = Fixture::new().await;
    let player = f.player().await;
    assert_eq!(player["url"], "");
    assert_eq!(player["nativeMedia"]["provider"], "guangya");
    assert_eq!(player["subtitles"].as_array().unwrap().len(), 1);
    for _ in 0..2 {
        let media = f
            .call("media", json!({"target":player["nativeMedia"]}))
            .await
            .unwrap();
        assert!(media["url"].as_str().unwrap().contains("/cdn/gen1/"));
        assert!(media["header"]["Authorization"].is_null());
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
    let writes = s
        .calls
        .iter()
        .filter(|c| c.path == "/api/restore_share")
        .collect::<Vec<_>>();
    assert_eq!(writes.len(), 2);
    assert!(writes.iter().all(|c| c.body["parentId"] == "app-folder"));
    assert!(
        s.calls
            .iter()
            .filter(|c| c.path == "/api/get_res_download_url")
            .all(|c| c.body["fileId"] != "preexisting"
                && c.body["accessToken"] == "share-private+/%=")
    );
    assert!(s.calls.iter().all(|c| c.method
        == if c.path.starts_with("/cdn/") {
            Method::GET
        } else {
            Method::POST
        }));
    assert!(
        s.calls
            .iter()
            .all(|c| !c.path.contains("delete") && !c.path.contains("get_restore_list"))
    );
    assert!(
        s.calls
            .iter()
            .filter(|c| c.path.starts_with("/api/file/")
                || matches!(
                    c.path.as_str(),
                    "/api/restore_share" | "/api/get_res_download_url" | "/api/get_task_status"
                ))
            .all(|c| c.headers["authorization"] == "Bearer account-private")
    );
    assert!(
        s.calls
            .iter()
            .filter(|c| c.path.starts_with("/cdn/"))
            .all(|c| !c.headers.contains_key("authorization")
                && !c.headers.contains_key("cookie")
                && !c.headers.contains_key("x-private"))
    );
    assert!(!player.to_string().contains("private"));
}

#[tokio::test]
async fn creates_only_its_own_folder_and_refresh_does_not_restore_again() {
    let f = Fixture::new().await;
    f.state.lock().unwrap().mode = "create".into();
    let player = f.player().await;
    f.call("media", json!({"target":player["nativeMedia"]}))
        .await
        .unwrap();
    let media = f
        .call(
            "media",
            json!({"target":player["nativeMedia"],"forceRefresh":true}),
        )
        .await
        .unwrap();
    assert!(media["url"].as_str().unwrap().contains("/cdn/gen2/"));
    let s = f.state.lock().unwrap();
    let create = s
        .calls
        .iter()
        .filter(|c| c.path == "/api/file/create_dir")
        .collect::<Vec<_>>();
    assert_eq!(create.len(), 1);
    assert_eq!(
        create[0].body,
        json!({"parentId":"","dirName":"CrayonShinChan","failIfNameExist":true})
    );
    assert_eq!(
        s.calls
            .iter()
            .filter(|c| c.path == "/api/restore_share")
            .count(),
        1
    );
    assert!(!s.calls.iter().any(|c| c.path.contains("delete")));
}

#[tokio::test]
async fn transfer_errors_and_redirects_are_never_replayed_or_exposed() {
    for mode in ["business", "redirect", "write401"] {
        let f = Fixture::new().await;
        let player = f.player().await;
        f.state.lock().unwrap().mode = mode.into();
        let error = f
            .call("media", json!({"target":player["nativeMedia"]}))
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private"), "{error}");
        let s = f.state.lock().unwrap();
        assert_eq!(
            s.calls
                .iter()
                .filter(|c| c.path == "/api/restore_share")
                .count(),
            1,
            "{mode}"
        );
        assert!(!s.calls.iter().any(|c| c.path == "/api/replayed"
            || c.path == "/auth/auth/token"
            || c.path == "/api/get_res_download_url"));
    }
}

#[tokio::test]
async fn malformed_lists_directory_cycles_unsafe_downloads_and_ambiguous_results_fail() {
    for mode in ["malformed", "cycle", "cursor"] {
        let f = Fixture::new().await;
        f.state.lock().unwrap().mode = mode.into();
        assert!(
            f.call(
                "detail",
                json!({"ids":["https://www.guangyapan.com/s/share_id"]})
            )
            .await
            .is_err(),
            "{mode}"
        );
        assert!(f.state.lock().unwrap().calls.len() < 10);
    }
    for mode in [
        "unsafe",
        "ambiguous",
        "missing-saved",
        "duplicate-root",
        "task-failed",
        "task-business",
    ] {
        let f = Fixture::new().await;
        let player = f.player().await;
        f.state.lock().unwrap().mode = mode.into();
        assert!(
            f.call("media", json!({"target":player["nativeMedia"]}))
                .await
                .is_err(),
            "{mode}"
        );
    }
}

#[tokio::test]
async fn subtitle_redirects_and_gb18030_keep_credentials_off_cdn() {
    for mode in ["gb18030", "subredirect"] {
        let f = Fixture::new().await;
        let player = f.player().await;
        f.state.lock().unwrap().mode = mode.into();
        let value = f
            .call(
                "media",
                json!({"target":player["subtitles"][0]["nativeMedia"]}),
            )
            .await
            .unwrap();
        assert!(value["body"].as_str().unwrap().contains("中文字幕"));
        let s = f.state.lock().unwrap();
        let cdn = s
            .calls
            .iter()
            .filter(|c| c.path.starts_with("/cdn/"))
            .collect::<Vec<_>>();
        assert_eq!(cdn.len(), if mode == "subredirect" { 2 } else { 1 });
        assert!(
            cdn.iter()
                .all(|c| !c.headers.contains_key("authorization")
                    && !c.headers.contains_key("cookie"))
        );
    }
}

#[tokio::test]
async fn oauth_refresh_requires_own_client_and_retries_only_the_read() {
    let f = Fixture::new().await;
    Accounts::new(f.store.clone()).set_primary(Provider::Guangya,r#"{"access_token":"account-private","refresh_token":"refresh-private","token_type":"Bearer","client_id":"own-app"}"#).unwrap();
    let player = f.player().await;
    f.state.lock().unwrap().mode = "read401".into();
    f.call("media", json!({"target":player["nativeMedia"]}))
        .await
        .unwrap();
    let s = f.state.lock().unwrap();
    let refresh = s
        .calls
        .iter()
        .filter(|c| c.path == "/auth/auth/token")
        .collect::<Vec<_>>();
    assert_eq!(refresh.len(), 1);
    assert_eq!(
        refresh[0].body,
        json!({"client_id":"own-app","grant_type":"refresh_token","refresh_token":"refresh-private"})
    );
    assert!(
        !refresh[0].headers.contains_key("authorization")
            && !refresh[0].headers.contains_key("cookie")
    );
    assert_eq!(
        s.calls
            .iter()
            .filter(|c| c.path == "/api/restore_share")
            .count(),
        1
    );
    assert!(
        s.calls
            .iter()
            .filter(|c| c.path == "/api/restore_share")
            .all(|c| c.headers["authorization"] == "Bearer renewed-private")
    );
    drop(s);
    let saved = f.store.read("cloud-accounts", json!({})).unwrap();
    assert_eq!(saved["guangya"]["accessToken"], "renewed-private");
    assert_eq!(saved["guangya"]["refreshToken"], "rotated-private");
    assert_eq!(saved["guangya"]["clientId"], "own-app");
}

#[tokio::test]
async fn missing_own_oauth_client_never_uses_embedded_application() {
    let f = Fixture::new().await;
    Accounts::new(f.store.clone())
        .set_primary(
            Provider::Guangya,
            r#"{"access_token":"account-private","refresh_token":"refresh-private"}"#,
        )
        .unwrap();
    let player = f.player().await;
    f.state.lock().unwrap().mode = "read401".into();
    let error = f
        .call("media", json!({"target":player["nativeMedia"]}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("client_id"), "{error}");
    assert!(
        !f.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|c| c.path == "/auth/auth/token")
    );
}

#[tokio::test]
async fn cleared_account_stops_late_transfer_and_does_not_restore_credentials() {
    let f = Fixture::new().await;
    let player = f.player().await;
    f.state.lock().unwrap().mode = "delay".into();
    let spider = f.spider.clone();
    let site = f.site();
    let params = json!({"target":player["nativeMedia"]});
    let running = tokio::spawn(async move {
        spider
            .call(&site, "media", params, 8.0, &CancellationToken::new())
            .await
    });
    for _ in 0..300 {
        if f.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|c| c.path == "/api/restore_share")
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    Accounts::new(f.store.clone())
        .clear(Provider::Guangya)
        .unwrap();
    assert!(running.await.unwrap().is_err());
    assert!(f.store.read("cloud-accounts", json!({})).unwrap()["guangya"].is_null());
    assert!(
        !f.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|c| c.path == "/api/get_res_download_url")
    );
}

#[tokio::test]
async fn cancellation_during_transfer_prevents_later_task_and_download_requests() {
    let f = Fixture::new().await;
    let player = f.player().await;
    f.state.lock().unwrap().mode = "delay".into();
    let cancel = CancellationToken::new();
    let call_cancel = cancel.clone();
    let spider = f.spider.clone();
    let site = f.site();
    let params = json!({"target":player["nativeMedia"]});
    let running =
        tokio::spawn(async move { spider.call(&site, "media", params, 8.0, &call_cancel).await });
    for _ in 0..300 {
        if f.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|c| c.path == "/api/restore_share")
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    cancel.cancel();
    assert!(running.await.unwrap().is_err());
    assert!(!f.state.lock().unwrap().calls.iter().any(|c| matches!(
        c.path.as_str(),
        "/api/get_task_status" | "/api/get_res_download_url"
    )));
}

#[tokio::test]
async fn account_switch_invalidates_saved_file_and_direct_url_caches() {
    let f = Fixture::new().await;
    let player = f.player().await;
    f.call("media", json!({"target":player["nativeMedia"]}))
        .await
        .unwrap();
    Accounts::new(f.store.clone())
        .set_primary(Provider::Guangya, "second-private")
        .unwrap();
    let media = f
        .call("media", json!({"target":player["nativeMedia"]}))
        .await
        .unwrap();
    assert!(media["url"].as_str().unwrap().contains("/cdn/gen2/"));
    let s = f.state.lock().unwrap();
    let writes = s
        .calls
        .iter()
        .filter(|c| c.path == "/api/restore_share")
        .collect::<Vec<_>>();
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[1].headers["authorization"], "Bearer second-private");
}

#[tokio::test]
async fn anonymous_share_detail_does_not_create_account_record() {
    let f = Fixture::new().await;
    Accounts::new(f.store.clone())
        .clear(Provider::Guangya)
        .unwrap();
    f.detail().await;
    assert!(f.store.read("cloud-accounts", json!({})).unwrap()["guangya"].is_null());
}

#[tokio::test]
async fn official_download_url_fallback_is_supported() {
    let f = Fixture::new().await;
    let player = f.player().await;
    f.state.lock().unwrap().mode = "downloadUrl".into();
    let media = f
        .call("media", json!({"target":player["nativeMedia"]}))
        .await
        .unwrap();
    assert!(media["url"].as_str().unwrap().contains("/cdn/gen1/"));
}

#[tokio::test]
async fn late_oauth_refresh_cannot_restore_cleared_or_replaced_credentials() {
    for replace in [false, true] {
        let f = Fixture::new().await;
        Accounts::new(f.store.clone()).set_primary(Provider::Guangya, r#"{"access_token":"account-private","refresh_token":"refresh-private","client_id":"own-app"}"#).unwrap();
        let player = f.player().await;
        f.state.lock().unwrap().mode = "refresh-delay".into();
        let spider = f.spider.clone();
        let site = f.site();
        let params = json!({"target":player["nativeMedia"]});
        let running = tokio::spawn(async move {
            spider
                .call(&site, "media", params, 8.0, &CancellationToken::new())
                .await
        });
        f.wait_for_call("/auth/auth/token").await;
        let accounts = Accounts::new(f.store.clone());
        if replace {
            accounts
                .set_primary(Provider::Guangya, "second-private")
                .unwrap();
        } else {
            accounts.clear(Provider::Guangya).unwrap();
        }
        assert!(running.await.unwrap().is_err());
        let saved = f.store.read("cloud-accounts", json!({})).unwrap();
        if replace {
            assert_eq!(saved["guangya"]["accessToken"], "second-private");
            assert!(saved["guangya"]["refreshToken"].is_null());
        } else {
            assert!(saved["guangya"].is_null());
        }
        assert!(
            !f.state
                .lock()
                .unwrap()
                .calls
                .iter()
                .any(|c| c.path == "/api/restore_share")
        );
    }
}

#[tokio::test]
async fn concurrent_unauthorized_reads_share_one_refresh_without_replaying_transfer() {
    let f = Fixture::new().await;
    Accounts::new(f.store.clone()).set_primary(Provider::Guangya, r#"{"access_token":"account-private","refresh_token":"refresh-private","client_id":"own-app"}"#).unwrap();
    let player = f.player().await;
    f.state.lock().unwrap().mode = "concurrent401".into();
    let params = json!({"target":player["nativeMedia"]});
    let (first, second) = tokio::join!(f.call("media", params.clone()), f.call("media", params));
    assert!(first.is_ok(), "{first:?}");
    assert!(second.is_ok(), "{second:?}");
    let s = f.state.lock().unwrap();
    assert_eq!(
        s.calls
            .iter()
            .filter(|c| c.path == "/auth/auth/token")
            .count(),
        1
    );
    assert_eq!(
        s.calls
            .iter()
            .filter(|c| c.path == "/api/restore_share")
            .count(),
        1
    );
    assert!(
        s.calls
            .iter()
            .filter(|c| c.path == "/api/get_res_download_url")
            .any(|c| c.headers["authorization"] == "Bearer renewed-private")
    );
}

#[tokio::test]
async fn expired_token_without_own_client_fails_before_authorized_api() {
    let f = Fixture::new().await;
    Accounts::new(f.store.clone()).set_primary(Provider::Guangya, r#"{"access_token":"account-private","refresh_token":"refresh-private","expires_in":0}"#).unwrap();
    let player = f.player().await;
    let before = f.state.lock().unwrap().calls.len();
    let error = f
        .call("media", json!({"target":player["nativeMedia"]}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("client_id"), "{error}");
    assert_eq!(f.state.lock().unwrap().calls.len(), before);
}

#[tokio::test]
async fn cancellation_while_waiting_for_refresh_or_transfer_lock_stops_queued_work() {
    for refresh in [false, true] {
        let f = Fixture::new().await;
        if refresh {
            Accounts::new(f.store.clone()).set_primary(Provider::Guangya, r#"{"access_token":"account-private","refresh_token":"refresh-private","client_id":"own-app"}"#).unwrap();
        }
        let player = f.player().await;
        f.state.lock().unwrap().mode = if refresh { "concurrent401" } else { "delay" }.into();
        let spider = f.spider.clone();
        let site = f.site();
        let params = json!({"target":player["nativeMedia"]});
        let first_params = params.clone();
        let first = tokio::spawn(async move {
            spider
                .call(&site, "media", first_params, 8.0, &CancellationToken::new())
                .await
        });
        f.wait_for_call(if refresh {
            "/auth/auth/token"
        } else {
            "/api/restore_share"
        })
        .await;
        let cancel = CancellationToken::new();
        let call_cancel = cancel.clone();
        let spider = f.spider.clone();
        let site = f.site();
        let queued =
            tokio::spawn(
                async move { spider.call(&site, "media", params, 8.0, &call_cancel).await },
            );
        if refresh {
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                loop {
                    if f.state
                        .lock()
                        .unwrap()
                        .calls
                        .iter()
                        .filter(|c| c.path == "/api/get_res_download_url")
                        .count()
                        >= 2
                    {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                }
            })
            .await
            .unwrap();
        } else {
            tokio::task::yield_now().await;
        }
        cancel.cancel();
        let error = queued.await.unwrap().unwrap_err().to_string();
        assert!(error.contains("取消"), "{error}");
        assert!(first.await.unwrap().is_ok());
        let s = f.state.lock().unwrap();
        assert_eq!(
            s.calls
                .iter()
                .filter(|c| c.path == "/api/restore_share")
                .count(),
            1
        );
        assert_eq!(
            s.calls
                .iter()
                .filter(|c| c.path == "/auth/auth/token")
                .count(),
            usize::from(refresh)
        );
    }
}

#[tokio::test]
async fn media_proxy_keeps_targets_opaque_preserves_range_and_refreshes_403_only_once() {
    for mode in ["once403", "always403"] {
        let f = Fixture::new().await;
        let (media, key, catalogue) = f.media();
        let cancel = CancellationToken::new();
        let detail = catalogue
            .detail(&key, "https://www.guangyapan.com/s/share_id?code=pass")
            .await
            .unwrap();
        let raw = detail["lines"][0]["episodes"][0]["url"].as_str().unwrap();
        let resolved = media
            .resolve(raw, &json!({"siteKey":key}), &cancel)
            .await
            .unwrap();
        let rendered = resolved.to_string();
        for secret in [
            "shareId",
            "fileId",
            "nativeMedia",
            "account-private",
            "share-private",
        ] {
            assert!(!rendered.contains(secret), "{secret}");
        }
        f.state.lock().unwrap().mode = mode.into();
        let proxy = media.start_proxy().await.unwrap();
        let response = reqwest::Client::new()
            .get(proxy.url(resolved["url"].as_str().unwrap()))
            .header("Range", "bytes=2-5")
            .send()
            .await
            .unwrap();
        if mode == "once403" {
            assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
            assert_eq!(response.headers()["content-range"], "bytes 2-5/10");
            assert_eq!(response.bytes().await.unwrap(), "DATA");
        } else {
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
        let s = f.state.lock().unwrap();
        assert_eq!(
            s.calls
                .iter()
                .filter(|c| c.path == "/api/restore_share")
                .count(),
            1
        );
        assert_eq!(
            s.calls
                .iter()
                .filter(|c| c.path == "/api/get_res_download_url")
                .count(),
            2
        );
        let cdn = s
            .calls
            .iter()
            .filter(|c| c.path.starts_with("/cdn/gen"))
            .collect::<Vec<_>>();
        assert_eq!(cdn.len(), 2);
        assert!(cdn.iter().all(|c| c.headers["range"] == "bytes=2-5"
            && !c.headers.contains_key("authorization")
            && !c.headers.contains_key("cookie")
            && !c.headers.contains_key("x-private")));
    }
}

#[tokio::test]
async fn malformed_targets_account_fields_and_untrusted_roots_fail_before_network() {
    let f = Fixture::new().await;
    let player = f.player().await;
    let before = f.state.lock().unwrap().calls.len();
    for (field, value) in [
        ("kind", json!("preview")),
        ("fileId", json!("../private")),
        ("shareId", json!("private/share")),
        ("templateId", json!("private")),
        ("accessToken", json!("private")),
    ] {
        let mut target = player["nativeMedia"].clone();
        target[field] = value;
        assert!(
            f.call("media", json!({"target":target})).await.is_err(),
            "{field}"
        );
    }
    for extra in [
        json!({"resource":"https://private.invalid/"}),
        json!({"forceRefresh":"true"}),
    ] {
        let mut params = json!({"target":player["nativeMedia"]});
        params
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert!(f.call("media", params).await.is_err());
    }
    f.store
        .update("cloud-accounts", json!({}), |accounts| {
            accounts["guangya"]["accessToken"] = json!("private\r\nsecret");
            Ok(())
        })
        .unwrap();
    assert!(
        f.call("media", json!({"target":player["nativeMedia"]}))
            .await
            .is_err()
    );
    assert_eq!(f.state.lock().unwrap().calls.len(), before);
    Accounts::new(f.store.clone())
        .set_primary(Provider::Guangya, "account-private")
        .unwrap();
    for bad in [
        "https://api.guangyapan.com.evil.invalid/nd.bizuserres.s/v1/",
        "http://api.guangyapan.com/nd.bizuserres.s/v1/",
        "https://api.guangyapan.com:444/nd.bizuserres.s/v1/",
        "https://private@api.guangyapan.com/nd.bizuserres.s/v1/",
        "https://api.guangyapan.com/nd.bizuserres.s/v1/?private=1",
    ] {
        let mut site = f.site();
        site["native"]["guangyaBaseUrl"] = json!(bad);
        let error = f
            .spider
            .call(
                &site,
                "detail",
                json!({"ids":["https://www.guangyapan.com/s/share_id"]}),
                8.0,
                &CancellationToken::new(),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("URL") || error.contains("端点"),
            "{bad}: {error}"
        );
    }
    assert_eq!(f.state.lock().unwrap().calls.len(), before);
}

#[tokio::test]
async fn cancelling_a_pending_transfer_stops_polling_without_download_or_write_replay() {
    let f = Fixture::new().await;
    let player = f.player().await;
    f.state.lock().unwrap().mode = "pending".into();
    let cancel = CancellationToken::new();
    let call_cancel = cancel.clone();
    let spider = f.spider.clone();
    let site = f.site();
    let params = json!({"target":player["nativeMedia"]});
    let running =
        tokio::spawn(async move { spider.call(&site, "media", params, 8.0, &call_cancel).await });
    f.wait_for_call("/api/get_task_status").await;
    cancel.cancel();
    assert!(running.await.unwrap().is_err());
    let s = f.state.lock().unwrap();
    assert_eq!(
        s.calls
            .iter()
            .filter(|c| c.path == "/api/restore_share")
            .count(),
        1
    );
    assert!(
        !s.calls
            .iter()
            .any(|c| c.path == "/api/get_res_download_url")
    );
}
