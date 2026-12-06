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
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct Call {
    path: String,
    query: Value,
    body: Value,
    headers: HeaderMap,
    method: Method,
}
#[derive(Default)]
struct State {
    calls: Vec<Call>,
    bad: String,
    delay: bool,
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
            let query:serde_json::Map<String,Value>=url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).map(|(k,v)|(k.into_owned(),json!(v))).collect();
            let body=serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
            let (bad,delay)={let mut state=state.lock().unwrap();state.calls.push(Call{path:uri.path().into(),query:json!(query),body:body.clone(),headers:headers.clone(),method:method.clone()});(state.bad.clone(),state.delay)};
            if delay { tokio::time::sleep(Duration::from_secs(3)).await; }
            if bad=="redirect" { return (StatusCode::FOUND,[("location","http://127.0.0.1:1/private")],"").into_response(); }
            if bad=="auth" {return (StatusCode::UNAUTHORIZED,"private-cookie-body").into_response();}
            if bad=="business" {return axum::Json(json!({"status":400,"code":1234,"message":"private-cookie-body"})).into_response();}
            let path=uri.path().trim_start_matches("/quark").trim_start_matches("/uc");
            if path.starts_with("/cdn/")&&path.ends_with(".m3u8")&&(bad=="playlist-always"||(bad=="playlist-once"&&path.contains("/gen1/"))){return(StatusCode::FORBIDDEN,"private-manifest-body").into_response();}
            let data=match path {
                "/share/sharepage/token"=>json!({"stoken":"share-token+/%=","expire_time":4_102_444_800_u64}),
                "/share/sharepage/detail"=>{
                    if bad=="bad-list" {return axum::Json(json!({"status":200,"code":0,"data":{"list":{}}})).into_response();}
                    let folder=query.get("pdir_fid").and_then(Value::as_str).unwrap_or("0");
                    let page=query.get("_page").and_then(Value::as_str).unwrap_or("1");
                    let rows=if bad=="cycle" {json!([{"fid":folder,"file_name":"循环","dir":true}])}
                    else if folder=="0"&&page=="1" {json!([{"fid":"folder","file_name":"子目录","dir":true},{"fid":"vid+/$#","file_name":"01.mkv","share_fid_token":"file-token+/%=","obj_category":"video","size":1073741824}])}
                    else if folder=="0" {json!([{"fid":"sub+/$#","file_name":"01.zh.srt","share_fid_token":"sub-token","obj_category":"doc"}])}
                    else {json!([{"fid":"audio","file_name":"02.flac","share_fid_token":"audio-token","obj_category":"audio"}])};
                    let total=if folder=="0" {3}else{1};
                    return axum::Json(json!({"status":200,"code":0,"metadata":{"_total":total,"_count":rows.as_array().unwrap().len()},"data":{"list":rows,"share":{"title":"合集 #$"}}})).into_response();
                },
                "/file/sort"=>{
                    if bad=="folder-pages" {
                        let page=query.get("_page").and_then(Value::as_str).unwrap_or("1");
                        let list=if page=="1" {json!([{"fid":"other-folder","file_name":"UserFiles","dir":true}])}else{json!([{"fid":"app-folder","file_name":"CrayonShinChan","dir":true}])};
                        return axum::Json(json!({"status":200,"code":0,"metadata":{"_total":2},"data":{"list":list}})).into_response();
                    }
                    if bad=="folder-incomplete" {
                        return axum::Json(json!({"status":200,"code":0,"metadata":{"_total":1},"data":{"list":[]}})).into_response();
                    }
                    json!({"list":[{"fid":"app-folder","file_name":"CrayonShinChan","dir":true}]})
                },
                "/file"=>json!({"fid":"app-folder"}),
                "/share/sharepage/save"=>json!({"task_id":"task+/%="}),
                "/task"=>{
                    if bad=="task-never" {json!({"status":1})}
                    else {json!({"status":2,"save_as":{"save_as_top_fids":["owned+/%="]}})}
                },
                "/file/download"=>json!([{"download_url":format!("{base}/cdn/sub.srt?sign=a+b%2Fc")}]),
                "/file/v2/play"=>{
                    let generation={let mut s=state.lock().unwrap();s.generation+=1;s.generation};
                    if bad=="unsafe-media" {return axum::Json(json!({"status":200,"code":0,"data":{"video_list":[{"accessable":true,"resolution":"super","video_info":{"url":"file:///C:/private"}}]}})).into_response();}
                    json!({"video_list":[{"accessable":true,"resolution":"super","video_info":{"url":format!("{base}/cdn/gen{generation}/master.m3u8?sign=a+b%2Fc")}},{"accessable":true,"resolution":"normal","video_info":{"url":format!("{base}/cdn/gen{generation}/normal.m3u8")}},{"accessable":false,"resolution":"denied","video_info":{"url":"https://denied.invalid/private"}}]})
                },
                "/cdn/sub.srt"=>return ([("content-type","application/x-subrip; charset=utf-8")],"1\n00:00:00,000 --> 00:00:01,000\n中文字幕\n").into_response(),
                path if path.ends_with("master.m3u8")||path.ends_with("normal.m3u8")=>return "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000\nchild.m3u8?child=1\n".into_response(),
                path if path.ends_with("child.m3u8")=>return "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF:10,\nseg.ts\n#EXT-X-ENDLIST\n".into_response(),
                path if path.ends_with("init.mp4")=>return "fixture-init".into_response(),
                path if path.ends_with("key.bin")=>return "0123456789abcdef".into_response(),
                path if path.ends_with("seg.ts")=>{
                    if path.contains("/gen1/"){return(StatusCode::FORBIDDEN,"private-segment-body").into_response();}
                    return(StatusCode::PARTIAL_CONTENT,[("content-type","video/mp2t"),("content-range","bytes 2-5/10"),("accept-ranges","bytes")],"DATA").into_response();
                },
                _=>return (StatusCode::NOT_FOUND,"fixture endpoint missing").into_response(),
            };
            let mut response=axum::Json(json!({"status":200,"code":0,"data":data})).into_response();
            if path=="/file/v2/play" {response.headers_mut().append("set-cookie", "__puus=rotated; Path=/; HttpOnly".parse().unwrap());}
            response
        }}}));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        let accounts = Accounts::new(store.clone());
        accounts
            .set_primary(Provider::Quark, "__pus=quark-private; __puus=old")
            .unwrap();
        accounts
            .set_primary(Provider::Uc, "__pus=uc-private; __puus=old")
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
        json!({"key":"quark-uc-fixture","spiderClass":"com.github.catvod.spider.WangPan","native":{"quarkBaseUrl":format!("{}/quark/",self.base),"ucBaseUrl":format!("{}/uc/",self.base)},"header":{"Cookie":"site-private","Authorization":"site-private","X-Private":"site-private"}})
    }
    fn media(&self) -> (Arc<Media>, String) {
        let mut site = self.site();
        site["api"] = json!("csp_WangPan");
        self.store.write("sources",&json!([{"id":"cloud-local","enabled":true,"url":format!("{}/config",self.base),"raw":{"sites":[site]}}])).unwrap();
        let sources = Arc::new(Sources::new(self.store.clone()).unwrap());
        let key = sources.sites().unwrap()[0]["key"]
            .as_str()
            .unwrap()
            .to_owned();
        (
            Arc::new(Media::new(Arc::new(Catalogue::new(sources))).unwrap()),
            key,
        )
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 8.0, &CancellationToken::new())
            .await
    }
    async fn detail(&self, provider: &str) -> Value {
        self.call("detail",json!({"ids":[if provider=="quark" {"https://pan.quark.cn/s/share?pwd=a%2Bb"}else{"https://drive.uc.cn/s/share?passcode=a%2Bb"}],"cloudProvider":provider})).await.unwrap()
    }
    async fn player(&self, provider: &str, preview: bool) -> Value {
        let detail = self.detail(provider).await;
        let line = detail["list"][0]["vod_play_url"]
            .as_str()
            .unwrap()
            .split("$$$")
            .next()
            .unwrap();
        let id = line.split('#').next().unwrap().split_once('$').unwrap().1;
        self.call("player",json!({"id":id,"flag":if preview {if provider=="quark"{"夸克预览"}else{"UC预览"}}else if provider=="quark"{"夸克原画"}else{"UC原画"},"cloudProvider":provider})).await.unwrap()
    }
}

#[tokio::test]
async fn saved_account_rejects_untrusted_endpoint_before_network() {
    for provider in ["quark", "uc"] {
        let f = Fixture::untrusted().await;
        let share = if provider == "quark" {
            "https://pan.quark.cn/s/share"
        } else {
            "https://drive.uc.cn/s/share"
        };
        let result = f
            .call("detail", json!({"ids":[share],"cloudProvider":provider}))
            .await;
        assert!(
            f.state.lock().unwrap().calls.iter().all(|call| {
                call.headers
                    .get("cookie")
                    .is_none_or(|value| !value.to_str().unwrap().contains("-private"))
            }),
            "saved {provider} account reached a subscription endpoint"
        );
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn detail_recurses_pages_and_keeps_share_secrets_inside_the_kernel() {
    for provider in ["quark", "uc"] {
        let f = Fixture::new().await;
        let detail = f.detail(provider).await;
        let row = &detail["list"][0];
        assert!(
            row["vod_play_from"]
                .as_str()
                .unwrap()
                .contains(if provider == "quark" {
                    "夸克原画"
                } else {
                    "UC原画"
                })
        );
        assert!(
            row["vod_play_url"]
                .as_str()
                .unwrap()
                .contains("quark-uc-play:")
        );
        assert!(row["vod_play_url"].as_str().unwrap().contains("02.flac"));
        assert!(!detail.to_string().contains("file-token"));
        assert!(!detail.to_string().contains("share-token"));
        let calls = &f.state.lock().unwrap().calls;
        assert_eq!(
            calls
                .iter()
                .filter(|c| c.path.ends_with("/share/sharepage/detail"))
                .count(),
            3
        );
        assert_eq!(calls[0].body, json!({"pwd_id":"share","passcode":"a+b"}));
        assert_eq!(calls[0].method, Method::POST);
        assert!(
            calls
                .iter()
                .all(|c| c.headers.get("authorization").is_none()
                    && c.headers.get("x-private").is_none())
        );
        assert!(
            calls
                .iter()
                .all(|c| c.headers["cookie"]
                    .to_str()
                    .unwrap()
                    .contains(if provider == "quark" {
                        "quark-private"
                    } else {
                        "uc-private"
                    }))
        );
        assert!(
            calls
                .iter()
                .filter(|c| c.path.ends_with("/detail"))
                .all(|c| c.query["stoken"] == "share-token+/%=")
        );
    }
}
#[tokio::test]
async fn account_save_task_download_and_preview_produce_only_opaque_media_targets() {
    for provider in ["quark", "uc"] {
        let f = Fixture::new().await;
        let played = f.player(provider, true).await;
        assert_eq!(played["parse"], 0);
        assert_eq!(played["url"], "");
        assert_eq!(played["nativeMedia"]["provider"], provider);
        assert_eq!(played["nativeMedia"]["kind"], "preview");
        assert_eq!(played["nativeMedia"]["templateId"], "super");
        assert_eq!(played["urls"].as_array().unwrap().len(), 2);
        assert!(!played.to_string().contains(&f.base));
        assert!(!played.to_string().contains("private"));
        let calls = &f.state.lock().unwrap().calls;
        let save = calls
            .iter()
            .find(|c| c.path.ends_with("/share/sharepage/save"))
            .unwrap();
        assert_eq!(save.body["fid_list"], json!(["vid+/$#"]));
        assert_eq!(save.body["fid_token_list"], json!(["file-token+/%="]));
        assert_eq!(save.body["to_pdir_fid"], "app-folder");
        assert!(
            calls
                .iter()
                .any(|c| c.path.ends_with("/task") && c.query["task_id"] == "task+/%=")
        );
        assert!(!calls.iter().any(|c| c.path.contains("delete")));
        let play = calls
            .iter()
            .find(|c| c.path.ends_with("/file/v2/play"))
            .unwrap();
        assert_eq!(play.body["fid"], "owned+/%=");
    }
}
#[tokio::test]
async fn media_refresh_relocates_known_hls_children_and_never_leaks_cookie_to_cdn() {
    let f = Fixture::new().await;
    let played = f.player("quark", true).await;
    let target = played["nativeMedia"].clone();
    let master = f.call("media", json!({"target":target})).await.unwrap();
    let child = master["hlsManifest"]
        .as_str()
        .unwrap()
        .lines()
        .find(|l| !l.starts_with('#') && !l.is_empty())
        .unwrap();
    let nested = f
        .call("media", json!({"target":target,"resource":child}))
        .await
        .unwrap();
    let segment = nested["hlsManifest"]
        .as_str()
        .unwrap()
        .lines()
        .find(|l| !l.starts_with('#') && !l.is_empty())
        .unwrap();
    let refreshed = f
        .call(
            "media",
            json!({"target":target,"resource":segment,"forceRefresh":true}),
        )
        .await
        .unwrap();
    assert!(refreshed["url"].as_str().unwrap().contains("/gen2/seg.ts"));
    assert!(
        f.call(
            "media",
            json!({"target":target,"resource":format!("{}/private",f.base)})
        )
        .await
        .is_err()
    );
    let state = f.state.lock().unwrap();
    for call in state.calls.iter().filter(|c| c.path.starts_with("/cdn/")) {
        assert!(call.headers.get("cookie").is_none());
        assert!(call.headers.get("authorization").is_none());
        assert!(call.headers.get("x-private").is_none());
    }
    assert!(
        state
            .calls
            .iter()
            .filter(|c| c.path.ends_with("/file/v2/play"))
            .next_back()
            .unwrap()
            .headers["cookie"]
            .to_str()
            .unwrap()
            .contains("__puus=rotated")
    );
    assert!(refreshed["header"].get("Cookie").is_none());
}
#[tokio::test]
async fn subtitle_download_has_a_scoped_target_and_decoded_text() {
    let f = Fixture::new().await;
    let played = f.player("uc", false).await;
    assert_eq!(played["nativeMedia"]["kind"], "share");
    let subtitle = &played["subtitles"][0];
    assert_eq!(subtitle["nativeMedia"]["kind"], "subtitle");
    let result = f
        .call("media", json!({"target":subtitle["nativeMedia"]}))
        .await
        .unwrap();
    assert!(result["body"].as_str().unwrap().contains("中文字幕"));
    for call in f
        .state
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|c| c.path.starts_with("/cdn/"))
    {
        assert!(call.headers.get("cookie").is_none());
    }
}
#[tokio::test]
async fn legacy_push_parts_are_translated_but_opaque_provider_mismatches_fail_closed() {
    let f = Fixture::new().await;
    let played=f.call("player",json!({"id":"share+legacy-file+legacy-token","legacyParts":["share","legacy-file","legacy-token"],"cloudProvider":"quark","flag":"夸克原画"})).await.unwrap();
    assert_eq!(played["nativeMedia"]["fileId"], "legacy-file");
    f.call("media", json!({"target":played["nativeMedia"]}))
        .await
        .unwrap();
    assert!(
        f.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|c| c.body["fid_token_list"] == json!(["legacy-token"]))
    );
    let detail = f.detail("uc").await;
    let id = detail["list"][0]["vod_play_url"]
        .as_str()
        .unwrap()
        .split_once('$')
        .unwrap()
        .1
        .split('#')
        .next()
        .unwrap();
    assert!(
        f.call(
            "player",
            json!({"id":id,"cloudProvider":"quark","flag":"夸克原画"})
        )
        .await
        .is_err()
    );
}
#[tokio::test]
async fn malformed_inputs_and_responses_fail_without_unsafe_network_requests() {
    let f = Fixture::new().await;
    for raw in [
        "https://pan.quark.cn.attacker.invalid/s/a",
        "file:///C:/a",
        "https://user:secret@pan.quark.cn/s/a",
        "https://drive.uc.cn/s/",
        "https://pan.quark.cn/s/a/b",
    ] {
        assert!(f.call("detail", json!({"ids":[raw]})).await.is_err());
    }
    assert!(f.state.lock().unwrap().calls.is_empty());
    for bad in ["auth", "business", "bad-list", "cycle", "redirect"] {
        f.state.lock().unwrap().bad = bad.into();
        let error = f
            .call("detail", json!({"ids":["https://pan.quark.cn/s/share"]}))
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private-cookie-body"));
    }
}
#[tokio::test]
async fn no_account_never_saves_and_cancellation_interrupts_pending_http() {
    let f = Fixture::new().await;
    let played = f.player("quark", false).await;
    Accounts::new(f.store.clone())
        .clear(Provider::Quark)
        .unwrap();
    assert!(
        f.call("media", json!({"target":played["nativeMedia"]}))
            .await
            .unwrap_err()
            .to_string()
            .contains("AuthRequired")
    );
    assert!(
        !f.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|c| c.path.ends_with("/save"))
    );
    f.state.lock().unwrap().delay = true;
    let cancel = CancellationToken::new();
    let later = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        later.cancel();
    });
    let at = Instant::now();
    assert!(
        f.spider
            .call(
                &f.site(),
                "detail",
                json!({"ids":["https://drive.uc.cn/s/new-share"]}),
                5.0,
                &cancel
            )
            .await
            .is_err()
    );
    assert!(at.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn preview_forbidden_refreshes_once_and_invalid_urls_are_rejected() {
    for bad in ["playlist-once", "playlist-always"] {
        let f = Fixture::new().await;
        let played = f.player("uc", true).await;
        f.state.lock().unwrap().bad = bad.into();
        let result = f
            .call("media", json!({"target":played["nativeMedia"]}))
            .await;
        if bad == "playlist-once" {
            assert!(result.unwrap()["url"].as_str().unwrap().contains("/gen2/"));
        } else {
            assert!(result.is_err());
        }
        assert_eq!(f.state.lock().unwrap().generation, 2);
    }
    let f = Fixture::new().await;
    f.state.lock().unwrap().bad = "unsafe-media".into();
    assert!(f.player_error("quark").await.is_err());
    assert!(
        !f.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|call| call.path.starts_with("/cdn/"))
    );
}
impl Fixture {
    async fn player_error(&self, provider: &str) -> anyhow::Result<Value> {
        let detail = self.detail(provider).await;
        let id = detail["list"][0]["vod_play_url"]
            .as_str()
            .unwrap()
            .split_once('$')
            .unwrap()
            .1
            .split('#')
            .next()
            .unwrap();
        self.call(
            "player",
            json!({"id":id,"cloudProvider":provider,"flag":"预览"}),
        )
        .await
    }
}
#[tokio::test]
async fn media_proxy_closes_range_hls_refresh_subtitle_and_provider_scope_contracts() {
    let f = Fixture::new().await;
    let (media, key) = f.media();
    let raw = crayon_core::spider::make_url(
        &key,
        "夸克预览",
        "share+legacy-file+legacy-token+++影片+中文@@@srt@@@sub@@@sub-token",
    );
    let result = media
        .resolve(&raw, &json!({"siteKey":key}), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result["ok"], true);
    let serialized = result.to_string();
    for secret in [
        &f.base,
        "shareId",
        "fileId",
        "nativeMedia",
        "legacy-file",
        "private",
    ] {
        assert!(!serialized.contains(secret), "unexpected public field");
    }
    let track = media
        .load_subtitle(&result["subtitles"][0], &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(track.kind, "vtt");
    let encoded = track.url.strip_prefix("data:text/vtt;base64,").unwrap();
    let decoded =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded).unwrap();
    assert!(std::str::from_utf8(&decoded).unwrap().contains("中文字幕"));
    let proxy = media.start_proxy().await.unwrap();
    let client = reqwest::Client::new();
    Accounts::new(f.store.clone())
        .set_primary(Provider::Uc, "unrelated-uc-cookie")
        .unwrap();
    let master = client
        .get(proxy.url(result["url"].as_str().unwrap()))
        .send()
        .await
        .unwrap();
    assert_eq!(master.status(), StatusCode::OK);
    let master = master.text().await.unwrap();
    let child = master
        .lines()
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap();
    let nested = client
        .get(child)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let uris = regex::Regex::new(r#"URI="([^"]*)""#).unwrap();
    for capture in uris.captures_iter(&nested) {
        assert!(
            client
                .get(&capture[1])
                .send()
                .await
                .unwrap()
                .status()
                .is_success()
        );
    }
    let segment = nested
        .lines()
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap();
    let response = client
        .get(segment)
        .header("Range", "bytes=2-5")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()["content-range"], "bytes 2-5/10");
    assert_eq!(response.text().await.unwrap(), "DATA");
    assert_eq!(f.state.lock().unwrap().generation, 2);
    let calls = f.state.lock().unwrap().calls.clone();
    let segments = calls
        .iter()
        .filter(|call| call.path.ends_with("seg.ts"))
        .collect::<Vec<_>>();
    assert_eq!(segments.len(), 2);
    assert!(
        segments
            .iter()
            .all(|call| call.headers["range"] == "bytes=2-5")
    );
    assert!(
        calls
            .iter()
            .filter(|call| call.path.starts_with("/cdn/"))
            .all(|call| call.headers.get("cookie").is_none()
                && call.headers.get("authorization").is_none())
    );
    Accounts::new(f.store.clone())
        .clear(Provider::Quark)
        .unwrap();
    let before = f.state.lock().unwrap().calls.len();
    let response = client
        .get(proxy.url(result["url"].as_str().unwrap()))
        .send()
        .await
        .unwrap();
    assert!(!response.status().is_success());
    assert_eq!(f.state.lock().unwrap().calls.len(), before);
}
#[tokio::test]
async fn account_switch_during_api_cannot_write_rotated_cookie_into_new_account() {
    let f = Fixture::new().await;
    let detail = f.detail("quark").await;
    let id = detail["list"][0]["vod_play_url"]
        .as_str()
        .unwrap()
        .split_once('$')
        .unwrap()
        .1
        .split('#')
        .next()
        .unwrap()
        .to_owned();
    f.state.lock().unwrap().delay = true;
    let spider = f.spider.clone();
    let site = f.site();
    let pending = tokio::spawn(async move {
        spider
            .call(
                &site,
                "player",
                json!({"id":id,"flag":"夸克预览"}),
                5.0,
                &CancellationToken::new(),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    Accounts::new(f.store.clone())
        .set_primary(Provider::Quark, "new-account-cookie")
        .unwrap();
    assert!(pending.await.unwrap().is_err());
    assert!(
        !f.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|call| call.path.ends_with("/save"))
    );
    let accounts = f.store.read("cloud-accounts", Value::Null).unwrap();
    assert_eq!(accounts["quark"]["cookie"], "new-account-cookie");
}

#[tokio::test]
async fn save_folder_honors_total_on_short_pages_and_rejects_incomplete_listing() {
    let f = Fixture::new().await;
    f.state.lock().unwrap().bad = "folder-pages".into();
    f.player("quark", true).await;
    let calls = f.state.lock().unwrap().calls.clone();
    let pages = calls
        .iter()
        .filter(|call| call.path.ends_with("/file/sort"))
        .collect::<Vec<_>>();
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[1].query["_page"], "2");
    assert!(!calls.iter().any(|call| call.path == "/quark/file"));
    assert_eq!(
        calls
            .iter()
            .find(|call| call.path.ends_with("/share/sharepage/save"))
            .unwrap()
            .body["to_pdir_fid"],
        "app-folder"
    );

    let f = Fixture::new().await;
    f.state.lock().unwrap().bad = "folder-incomplete".into();
    assert!(f.player_error("uc").await.is_err());
    assert!(
        !f.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|call| call.path == "/uc/file" || call.path.ends_with("/save"))
    );
}
