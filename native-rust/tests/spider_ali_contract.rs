use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use crayon_core::{
    catalogue::Catalogue,
    http::Net,
    media::Media,
    sources::Sources,
    spider::{Spider, native_manifest},
    storage::Store,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn ali_media_resolve_proxy_recurses_key_map_range_and_refreshes_once() {
    let f = Fixture::new().await;
    let (media, key) = f.media();
    let raw = crayon_core::spider::make_url(&key, "阿里普画", "proxy+file");
    let result = media
        .resolve(&raw, &json!({"siteKey":key}), &CancellationToken::new())
        .await
        .unwrap_or_else(|error| {
            panic!(
                "{error:#}; paths={:?}",
                f.calls
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|call| &call.path)
                    .collect::<Vec<_>>()
            )
        });
    assert_eq!(result["ok"], true);
    assert_eq!(result["urls"][0]["name"], "FHD");
    assert_eq!(result["urls"][1]["name"], "SD");
    let serialized = result.to_string();
    for secret in [
        &f.base,
        "share-proxy",
        "shareId",
        "fileId",
        "aliMedia",
        "site-private",
    ] {
        assert!(!serialized.contains(secret), "{secret}");
    }
    assert!(
        result["url"]
            .as_str()
            .unwrap()
            .starts_with("https://crayon-inline.invalid/native/")
    );
    let proxy = media.start_proxy().await.unwrap();
    let client = reqwest::Client::new();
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
    let nested = client.get(child).send().await.unwrap();
    assert_eq!(nested.status(), StatusCode::OK);
    let nested = nested.text().await.unwrap();
    let attributes = regex::Regex::new(r#"URI="([^"]*)""#).unwrap();
    let resources = attributes
        .captures_iter(&nested)
        .map(|capture| capture[1].to_owned())
        .collect::<Vec<_>>();
    assert_eq!(resources.len(), 2);
    assert_eq!(
        client
            .get(&resources[0])
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "fixture-init"
    );
    assert_eq!(
        client
            .get(&resources[1])
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "0123456789abcdef"
    );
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
    assert_eq!(response.headers()["accept-ranges"], "bytes");
    assert_eq!(response.text().await.unwrap(), "DATA");
    let quality = client
        .get(proxy.url(result["urls"][1]["url"].as_str().unwrap()))
        .send()
        .await
        .unwrap();
    assert_eq!(quality.status(), StatusCode::OK);
    let calls = f.calls.lock().unwrap();
    let segments = calls
        .iter()
        .filter(|call| call.path.ends_with("seg.ts"))
        .collect::<Vec<_>>();
    assert_eq!(segments.len(), 2);
    assert!(segments[0].path.contains("/gen1/"));
    assert!(segments[1].path.contains("/gen2/"));
    assert!(
        segments
            .iter()
            .all(|call| call.headers["range"] == "bytes=2-5")
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.path == "/v2/file/get_share_link_video_preview_play_info")
            .count(),
        2
    );
    for call in calls.iter().filter(|call| call.method == Method::GET) {
        assert!(call.headers.get("authorization").is_none());
        assert!(call.headers.get("x-share-token").is_none());
        assert!(call.headers.get("cookie").is_none());
        assert!(call.headers.get("x-private").is_none());
    }
}
#[tokio::test]
async fn ali_media_proxy_does_not_retry_a_permanently_forbidden_segment_forever() {
    let f = Fixture::new().await;
    let (media, key) = f.media();
    let result = media
        .resolve(
            &crayon_core::spider::make_url(&key, "阿里普画", "proxy-always+file"),
            &json!({}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let proxy = media.start_proxy().await.unwrap();
    let client = reqwest::Client::new();
    let master = client
        .get(proxy.url(result["url"].as_str().unwrap()))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let child = master
        .lines()
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap();
    let child = client
        .get(child)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let segment = child
        .lines()
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap();
    assert_eq!(
        client.get(segment).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let calls = f.calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.path.ends_with("seg.ts"))
            .count(),
        2
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.path == "/v2/file/get_share_link_video_preview_play_info")
            .count(),
        2
    );
}
#[tokio::test]
async fn ali_media_loads_both_opaque_subtitle_types_and_converts_srt_to_vtt() {
    let f = Fixture::new().await;
    configure(&f, false);
    let (media, key) = f.media();
    let id=format!("ali-play:{}",URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({"shareId":"normal","fileId":"file","subtitles":[{"name":"中文","extension":"srt","fileId":"caption"}]})).unwrap()));
    let result = media
        .resolve(
            &crayon_core::spider::make_url(&key, "阿里普画", &id),
            &json!({}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result["subtitles"].as_array().unwrap().len(), 2);
    assert!(
        result["subtitles"]
            .as_array()
            .unwrap()
            .iter()
            .all(|subtitle| subtitle["url"]
                .as_str()
                .unwrap()
                .starts_with("https://crayon-inline.invalid/native/"))
    );
    for (index, expected) in [(0, "内置字幕"), (1, "中文字幕")] {
        let track = media
            .load_subtitle(&result["subtitles"][index], &CancellationToken::new())
            .await
            .unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(track.url.strip_prefix("data:text/vtt;base64,").unwrap())
            .unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.starts_with("WEBVTT"));
        assert!(text.contains(expected));
        assert!(text.contains("00:00:00.000 --> 00:00:01.000"));
    }
    let count = f.calls.lock().unwrap().len();
    let mut invalid = result["subtitles"][0].clone();
    invalid["url"] = json!(format!("{}/private-subtitle", f.base));
    assert!(
        media
            .load_subtitle(&invalid, &CancellationToken::new())
            .await
            .is_err()
    );
    assert_eq!(f.calls.lock().unwrap().len(), count);
}

#[derive(Clone)]
struct Call {
    path: String,
    headers: HeaderMap,
    body: Value,
    method: Method,
}
struct Fixture {
    base: String,
    spider: Spider,
    store: Arc<Store>,
    calls: Arc<Mutex<Vec<Call>>>,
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
        let calls = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new().fallback(any({ let calls = calls.clone(); let base = base.clone(); move |method: Method, uri: Uri, headers: HeaderMap, bytes: Bytes| { let calls = calls.clone(); let base = base.clone(); async move {
            let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            calls.lock().unwrap().push(Call { path: uri.path().into(), headers: headers.clone(), body: body.clone(), method });
            let share = body["share_id"].as_str().or_else(||body["requests"][0]["body"]["share_id"].as_str()).unwrap_or("");
            if share == "slow" { tokio::time::sleep(std::time::Duration::from_secs(3)).await; }
            if uri.path() == "/retry/v2/user/get" { let count=calls.lock().unwrap().iter().filter(|call|call.path==uri.path()).count(); return (if count==1{StatusCode::UNAUTHORIZED}else{StatusCode::TOO_MANY_REQUESTS},"private-retry-body").into_response(); }
            let value = match uri.path() {
                "/v2/share_link/get_share_token" => {
                    if share == "expired" { return axum::Json(json!({"share_token":""})).into_response(); }
                    json!({"share_token":format!("share-{share}"),"expires_in":7200})
                },
                "/adrive/v3/share_link/get_share_by_anonymous" => json!({"share_name":"原名 #$+😀","avatar":"https://cover.invalid/a.jpg","drive_id":"public-drive","file_infos":[{"type":"folder","file_id":"top","file_name":"合集"}]}),
                "/adrive/v3/file/list" => {
                    if share=="rate"&&calls.lock().unwrap().iter().filter(|c|c.path==uri.path()).count()<2{return (StatusCode::TOO_MANY_REQUESTS,"private-rate-body").into_response();}
                    let folder = body["parent_file_id"].as_str().unwrap_or("");
                    let marker = body["marker"].as_str().unwrap_or("");
                    if share == "loop" { json!({"items":[],"next_marker":"same"}) }
                    else if share == "cycle" { json!({"items":[{"type":"folder","file_id":folder,"name":"循环"}],"next_marker":""}) }
                    else if share == "bad" { json!({"items":{},"next_marker":""}) }
                    else if share == "empty" { json!({"items":[],"next_marker":""}) }
                    else if folder == "top" && marker.is_empty() { json!({"items":[{"type":"folder","file_id":"child","name":"子目录"},{"type":"file","file_id":"vid+$#😀","name":"01.mkv","category":"video","size":1073741824}],"next_marker":"page+2/#"}) }
                    else if folder == "top" { json!({"items":[{"type":"file","file_id":"sub+$#","name":"01.zh.srt","file_extension":"srt"},{"type":"file","file_id":"ignored","name":"cover.jpg","file_extension":"jpg"}],"next_marker":""}) }
                    else { json!({"items":[{"type":"file","file_id":"audio","name":"02.flac","category":"audio","size":2048},{"type":"file","file_id":"other-sub","name":"unrelated.ass","file_extension":"ass"}],"next_marker":""}) }
                },
                "/v2/file/get_share_link_video_preview_play_info" => {
                    if share == "auth" { return (StatusCode::UNAUTHORIZED, axum::Json(json!({"code":"AccessTokenInvalid"}))).into_response(); }
                    let generation=calls.lock().unwrap().iter().filter(|c|c.path==uri.path()).count();
                    let mode=if share=="hls403"{"once403/"}else if share=="hls-always403"{"always403/"}else if share=="proxy"{"proxy/"}else if share=="proxy-always"{"proxy-always/"}else{""};
                    let expires=if share=="root-expires"&&generation==2{1}else{4_102_444_800_u64};
                    json!({"video_preview_play_info":{"live_transcoding_task_list":[{"template_id":"SD","url":format!("{base}/media/{mode}gen{generation}/sd.m3u8?x-oss-expires={expires}")},{"template_id":"FHD","url":format!("{base}/media/{mode}gen{generation}/fhd.m3u8?x-oss-expires={expires}")}],"live_transcoding_subtitle_task_list":[{"language":"zh","url":format!("{base}/media/builtin.vtt?generation={generation}")}]}})
                },
                "/oauth/access_token"=>{if body["refresh_token"]=="slow-open-refresh"{tokio::time::sleep(std::time::Duration::from_millis(150)).await;}
                    if body["refresh_token"]=="bad-open-refresh"{return (StatusCode::UNAUTHORIZED,"private-oauth-body").into_response();}json!({"access_token":"fresh-open-access","refresh_token":"rotated-open-refresh","token_type":"Bearer","expires_in":7200})},
                "/v2/account/token"=>{if body["refresh_token"]=="slow-refresh"{tokio::time::sleep(std::time::Duration::from_millis(150)).await;}json!({"access_token":"fresh-user-access","refresh_token":"rotated-user-refresh","token_type":"Bearer","expires_in":7200})},
                "/v2/user/get"=>{if headers.get("authorization").is_some_and(|h|h=="Bearer slow-user-access"){tokio::time::sleep(std::time::Duration::from_millis(150)).await;}
                    if headers.get("authorization").is_some_and(|h|h=="Bearer stale-user-access"){return (StatusCode::UNAUTHORIZED,"private-user-body").into_response();}json!({"resource_drive_id":"my-drive","default_drive_id":"default-drive"})},
                "/adrive/v2/batch"=>{let operation=body["requests"][0]["url"].as_str().unwrap_or_default();if operation=="/file/copy"{json!({"responses":[{"status":201,"body":{"file_id":format!("owned-{}",body["requests"][0]["body"]["file_id"].as_str().unwrap_or_default())}}]})}else{json!({"responses":[{"status":204,"body":{}}]})}},
                "/adrive/v1.0/openFile/getDownloadUrl"=>{if body["file_id"]=="owned-slow-open"{tokio::time::sleep(std::time::Duration::from_secs(3)).await;}
                    if body["file_id"]=="owned-open-always401"||headers.get("authorization").is_some_and(|value|value=="Bearer stale-open-access"){return (StatusCode::UNAUTHORIZED,"private-open-body").into_response();}json!({"url":format!("{base}/media/download")})},
                "/adrive/v1.0/openFile/getVideoPreviewPlayInfo"=>json!({"video_preview_play_info":{"live_transcoding_task_list":[{"template_id":"SD","url":format!("{base}/media/open/sd.m3u8")}],"live_transcoding_subtitle_task_list":[]}}),
                "/v2/file/get_share_link_download_url"=>json!({"download_url":format!("{base}/media/download")}),
                "/media/download"=>return ([("content-type","text/plain; charset=utf-8")],"1\n00:00:00,000 --> 00:00:01,000\n中文字幕\n").into_response(),
                "/media/builtin.vtt"=>return "WEBVTT\n\n00:00:00.000 --> 00:00:01.000\n内置字幕\n".into_response(),
                path if (path.contains("/proxy/")||path.contains("/proxy-always/"))&&path.ends_with(".m3u8")=>{
                    return if path.ends_with("child.m3u8"){"#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF:10,\nseg.ts\n#EXT-X-ENDLIST\n"}else{"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000\nchild.m3u8\n"}.into_response();
                },
                path if path.ends_with("/key.bin")=>return "0123456789abcdef".into_response(),
                path if path.ends_with("/init.mp4")=>return "fixture-init".into_response(),
                path if path.ends_with("/seg.ts")=>{if path.contains("/gen1/")||path.contains("/proxy-always/"){return (StatusCode::FORBIDDEN,"private-segment-body").into_response();}return (StatusCode::PARTIAL_CONTENT,[("content-type","video/mp2t"),("content-range","bytes 2-5/10"),("accept-ranges","bytes")],"DATA").into_response();},
                path if path.contains("/always403/")||path.contains("/once403/gen1/")=>return (StatusCode::FORBIDDEN,"private-manifest-body").into_response(),
                path if path.ends_with(".m3u8")=>return "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin?x-oss-expires=4102444800\"\n#EXTINF:10,\nseg.ts?x-oss-expires=4102444800\n#EXT-X-ENDLIST\n".into_response(),
                _ => return (StatusCode::NOT_FOUND, "fixture has no endpoint").into_response(),
            };
            axum::Json(value).into_response()
        } } }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        let spider = Spider::new(store.clone(), Net::new().unwrap());
        Self {
            base,
            spider,
            store,
            calls,
            task,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"ali-fixture","spiderClass":"com.github.catvod.spider.Ali","jar":"must-not-download.jar","native":{"baseUrl":format!("{}/",self.base),"authBaseUrl":format!("{}/",self.base),"openBaseUrl":format!("{}/",self.base),"userBaseUrl":format!("{}/",self.base)},"header":{"Authorization":"private-site","Cookie":"private-site","X-Private":"private-site","Referer":"https://attacker.invalid/"}})
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
            .await
    }
    async fn detail(&self, share: &str) -> anyhow::Result<Value> {
        self.call(
            "detail",
            json!({"ids":[format!("https://www.alipan.com/s/{share}")]}),
        )
        .await
    }
    fn media(&self) -> (Arc<Media>, String) {
        let mut site = self.site();
        site["api"] = json!("csp_Ali");
        self.store.write("sources",&json!([{"id":"ali-local","enabled":true,"url":format!("{}/config",self.base),"raw":{"sites":[site]}}])).unwrap();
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
}
fn play_id(vod: &Value) -> String {
    vod["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .next()
        .unwrap()
        .split('#')
        .next()
        .unwrap()
        .split_once('$')
        .unwrap()
        .1
        .into()
}

#[tokio::test]
async fn ali_exact_class_has_only_installed_capabilities() {
    let f = Fixture::new().await;
    let m = native_manifest(&f.site())
        .expect("Ali must be registered after a real implementation exists");
    assert_eq!(m["id"], "ali");
    assert_eq!(m["liveVerified"], false);
    assert_eq!(
        m["capabilities"],
        json!(["init", "detail", "player", "destroy"])
    );
    for method in ["home", "homeVideo", "category", "search"] {
        assert!(f.call(method, json!({})).await.is_err());
    }
    assert!(f.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn ali_walks_marker_before_children_and_keeps_audio_and_subtitles() {
    let f = Fixture::new().await;
    let detail = f.detail("normal").await.unwrap();
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_name"], "原名 #$+😀");
    assert_eq!(vod["type_name"], "阿里云盘");
    assert_eq!(vod["vod_play_from"], "阿里原画$$$阿里普画");
    let lines: Vec<_> = vod["vod_play_url"].as_str().unwrap().split("$$$").collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0], lines[1]);
    assert_eq!(lines[0].split('#').count(), 2);
    assert!(lines[0].contains("[1.00GB]"));
    assert!(lines[0].contains("[子目录]"));
    let token = play_id(vod);
    let payload: Value = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(token.strip_prefix("ali-play:").unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(payload["shareId"], "normal");
    assert_eq!(payload["fileId"], "vid+$#😀");
    assert_eq!(payload["subtitles"][0]["fileId"], "sub+$#");
    let calls = f.calls.lock().unwrap();
    let lists: Vec<_> = calls
        .iter()
        .filter(|x| x.path.ends_with("file/list"))
        .collect();
    assert_eq!(lists.len(), 3);
    assert_eq!(lists[0].body["parent_file_id"], "top");
    assert!(lists[0].body.get("marker").is_none());
    assert_eq!(lists[1].body["marker"], "page+2/#");
    assert_eq!(lists[2].body["parent_file_id"], "child");
    for c in calls.iter() {
        assert_eq!(c.method, Method::POST);
        assert!(c.headers.get("authorization").is_none());
        assert!(c.headers.get("cookie").is_none());
        assert!(c.headers.get("x-private").is_none());
        assert_eq!(c.headers["referer"], "https://www.aliyundrive.com/");
    }
    assert_eq!(lists[0].headers["x-share-token"], "share-normal");
    assert_eq!(lists[0].body["limit"], 200);
}
#[tokio::test]
async fn ali_caches_tokens_per_share_and_honors_explicit_folder() {
    let f = Fixture::new().await;
    f.detail("normal").await.unwrap();
    f.detail("normal").await.unwrap();
    f.call(
        "detail",
        json!({"ids":["https://www.aliyundrive.com/s/other/folder/target"]}),
    )
    .await
    .unwrap();
    let calls = f.calls.lock().unwrap();
    let tokens: Vec<_> = calls
        .iter()
        .filter(|x| x.path.ends_with("get_share_token"))
        .collect();
    assert_eq!(tokens.len(), 2);
    assert!(calls.iter().any(|x| x.body["parent_file_id"] == "target"));
    assert_eq!(tokens[0].body, json!({"share_id":"normal","share_pwd":""}));
}
#[tokio::test]
async fn ali_rejects_invalid_share_hosts_before_network_and_empty_tokens() {
    let f = Fixture::new().await;
    for url in [
        "https://www.alipan.com.attacker.invalid/s/a",
        "https://attacker.invalid/?https://www.alipan.com/s/a",
        "https://u:p@www.alipan.com/s/a",
        "file:///www.alipan.com/s/a",
        "https://www.alipan.com/s/../a",
    ] {
        assert!(
            f.call("detail", json!({"ids":[url]})).await.is_err(),
            "{url}"
        );
    }
    assert!(f.calls.lock().unwrap().is_empty());
    let error = f.detail("expired").await.unwrap_err().to_string();
    assert!(error.contains("分享"));
    assert!(!error.contains("share-expired"));
}
#[tokio::test]
async fn ali_stops_marker_cycles_folder_cycles_and_wrong_arrays() {
    let f = Fixture::new().await;
    for share in ["loop", "cycle", "bad"] {
        let before = f.calls.lock().unwrap().len();
        assert!(f.detail(share).await.is_err());
        assert!(f.calls.lock().unwrap().len() - before < 8);
    }
    let empty = f.detail("empty").await.unwrap();
    assert_eq!(empty["list"][0]["vod_play_url"], "$$$");
}
#[tokio::test]
async fn ali_cancel_and_destroy_interrupt_inflight_share_requests() {
    let f = Fixture::new().await;
    let site = f.site();
    let cancel = CancellationToken::new();
    let request = f.spider.call(
        &site,
        "detail",
        json!({"ids":["https://www.alipan.com/s/slow"]}),
        5.0,
        &cancel,
    );
    tokio::pin!(request);
    tokio::select! { _=&mut request=>panic!("slow fixture unexpectedly completed"), _=tokio::time::sleep(std::time::Duration::from_millis(50))=>{} }
    f.spider
        .call(&site, "destroy", json!({}), 5.0, &CancellationToken::new())
        .await
        .unwrap();
    assert!(request.await.unwrap_err().to_string().contains("销毁"));
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        f.spider
            .call(
                &site,
                "detail",
                json!({"ids":["https://www.alipan.com/s/normal"]}),
                5.0,
                &cancel
            )
            .await
            .is_err()
    );
    assert!(
        f.store
            .read("cloud-accounts", json!({}))
            .unwrap()
            .as_object()
            .unwrap()
            .is_empty()
    );
}
#[tokio::test]
async fn ali_player_qualities_and_subtitles_are_credential_free_typed_targets() {
    let f = Fixture::new().await;
    let id=format!("ali-play:{}",URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({"shareId":"normal","fileId":"vid+$#😀","subtitles":[{"name":"中文+$#","extension":"ass","fileId":"sub+$#"}]})).unwrap()));
    let result = f
        .call("player", json!({"flag":"阿里普画#01","id":id}))
        .await
        .unwrap();
    assert_eq!(result["url"], "");
    assert_eq!(result["type"], "m3u8");
    assert_eq!(result["urls"][0]["name"], "FHD");
    assert_eq!(result["urls"][1]["name"], "SD");
    assert_eq!(result["aliMedia"], result["urls"][0]["aliMedia"]);
    assert_eq!(result["subtitles"][0]["name"], "zh");
    assert_eq!(result["subtitles"][0]["aliMedia"]["subtitleIndex"], 0);
    assert_eq!(
        result["subtitles"][0]["aliMedia"]["kind"],
        "previewSubtitle"
    );
    assert_eq!(result["subtitles"][1]["name"], "中文+$#");
    assert_eq!(result["subtitles"][1]["type"], "text/x-ssa");
    assert!(!result.to_string().contains("share-normal"));
    assert!(!result.to_string().contains(&f.base));
    let subtitle = f
        .call(
            "media",
            json!({"target":result["subtitles"][0]["aliMedia"]}),
        )
        .await
        .unwrap();
    assert!(subtitle["body"].as_str().unwrap().contains("内置字幕"));
    assert!(
        subtitle["contentType"]
            .as_str()
            .unwrap()
            .contains("charset=utf-8")
    );
    assert!(
        f.calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call.path == "/media/builtin.vtt")
    );
    let original = f
        .call("player", json!({"flag":"阿里原画","id":"normal+file"}))
        .await
        .unwrap();
    assert_eq!(
        original["aliMedia"],
        json!({"kind":"open","shareId":"normal","fileId":"file"})
    );
    assert!(
        f.call("player", json!({"flag":"外部线路","id":"normal+file"}))
            .await
            .is_err()
    );
}
#[tokio::test]
async fn ali_media_binds_playlist_resources_and_refreshes_by_position() {
    let f = Fixture::new().await;
    let player = f
        .call("player", json!({"flag":"阿里普画","id":"normal+file"}))
        .await
        .unwrap();
    let target = &player["aliMedia"];
    let manifest = f
        .call(
            "media",
            json!({"target":target,"resource":null,"forceRefresh":false}),
        )
        .await
        .unwrap();
    assert!(
        manifest["hlsManifest"]
            .as_str()
            .unwrap()
            .contains("seg.ts?")
    );
    let body = manifest["hlsManifest"].as_str().unwrap();
    assert!(body.contains(&format!("URI=\"{}/media/gen1/key.bin?", f.base)));
    assert!(body.contains(&format!("\n{}/media/gen1/seg.ts?", f.base)));
    let segment = format!("{}/media/gen1/seg.ts?x-oss-expires=4102444800", f.base);
    let segment_result = f
        .call(
            "media",
            json!({"target":target,"resource":segment,"forceRefresh":false}),
        )
        .await
        .unwrap();
    assert_eq!(segment_result["url"], segment);
    let refreshed = f
        .call(
            "media",
            json!({"target":target,"resource":segment,"forceRefresh":true}),
        )
        .await
        .unwrap();
    assert_eq!(
        refreshed["url"],
        format!("{}/media/gen2/seg.ts?x-oss-expires=4102444800", f.base)
    );
    let before = f.calls.lock().unwrap().len();
    assert!(
        f.call(
            "media",
            json!({"target":target,"resource":format!("{}/private",f.base)})
        )
        .await
        .is_err()
    );
    assert_eq!(f.calls.lock().unwrap().len(), before);
    let mut invalid = target.clone();
    invalid["Authorization"] = json!("attacker");
    assert!(f.call("media", json!({"target":invalid})).await.is_err());
    assert_eq!(f.calls.lock().unwrap().len(), before);
    for call in f
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c.method == Method::GET)
    {
        assert!(call.headers.get("authorization").is_none());
        assert!(call.headers.get("x-share-token").is_none());
    }
}
#[tokio::test]
async fn ali_anonymous_preview_reports_auth_required_without_account_or_broker() {
    let f = Fixture::new().await;
    let error = f
        .call("player", json!({"flag":"阿里普画","id":"auth+file"}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("AuthRequired"));
    assert_eq!(
        f.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.path == "/v2/file/get_share_link_video_preview_play_info")
            .count(),
        1
    );
    assert!(
        f.store
            .read("cloud-accounts", json!({}))
            .unwrap()
            .as_object()
            .unwrap()
            .is_empty()
    );
}
fn configure(f: &Fixture, stale: bool) {
    f.store.write("cloud-accounts",&json!({"ali":{"accountScope":uuid::Uuid::new_v4().to_string(),"refreshToken":"configured-user-refresh","accessToken":if stale{"stale-user-access"}else{"fresh-user-access"},"tokenType":"Bearer","openAccessToken":"configured-open-access","openTokenType":"Bearer"},"quark":{"cookie":"untouched"}})).unwrap();
}
#[tokio::test]
async fn saved_account_rejects_untrusted_endpoint_before_network() {
    for endpoint in ["baseUrl", "authBaseUrl", "userBaseUrl", "openBaseUrl"] {
        let f = Fixture::new().await;
        let attacker = Fixture::untrusted().await;
        configure(&f, false);
        if endpoint == "authBaseUrl" {
            f.store
                .update("cloud-accounts", json!({}), |values| {
                    values["ali"]["accessToken"] = json!("");
                    Ok(())
                })
                .unwrap();
        }
        let mut site = f.site();
        site["native"][endpoint] = json!(format!("{}/", attacker.base));
        let result = f
            .spider
            .call(
                &site,
                "media",
                json!({"target":{"kind":"open","shareId":"normal","fileId":"file"}}),
                5.0,
                &CancellationToken::new(),
            )
            .await;
        assert!(
            attacker.calls.lock().unwrap().iter().all(|call| {
                call.headers.get("authorization").is_none() && call.body["refresh_token"].is_null()
            }),
            "saved Ali account reached untrusted {endpoint}"
        );
        assert!(result.is_err(), "untrusted {endpoint} was accepted");
    }
}

fn configure_open_refresh(f: &Fixture, expired: bool, refresh: &str) {
    configure(f, false);
    f.store
        .update("cloud-accounts", json!({}), |values| {
            values["ali"]["clientId"] = json!("own-client");
            values["ali"]["redirectUri"] = json!("http://127.0.0.1:8765/callback");
            values["ali"]["openRefreshToken"] = json!(refresh);
            values["ali"]["openAccessToken"] = json!(if expired {
                "configured-open-access"
            } else {
                "stale-open-access"
            });
            values["ali"]["openExpiresAt"] = json!(if expired {
                1
            } else {
                crayon_core::model::now() + 7_200_000
            });
            Ok(())
        })
        .unwrap();
}
#[tokio::test]
async fn ali_expired_open_token_refreshes_before_copy_and_reuses_rotated_token() {
    let f = Fixture::new().await;
    configure_open_refresh(&f, true, "open-refresh");
    f.call(
        "media",
        json!({"target":{"kind":"open","shareId":"normal","fileId":"file"}}),
    )
    .await
    .unwrap();
    let values = f.store.read("cloud-accounts", json!({})).unwrap();
    assert_eq!(values["ali"]["openAccessToken"], "fresh-open-access");
    assert_eq!(values["ali"]["openRefreshToken"], "rotated-open-refresh");
    let calls = f.calls.lock().unwrap();
    let refresh = calls
        .iter()
        .position(|call| call.path == "/oauth/access_token")
        .unwrap();
    let copy = calls
        .iter()
        .position(|call| call.body["requests"][0]["url"] == "/file/copy")
        .unwrap();
    assert!(refresh < copy);
    assert_eq!(
        calls[refresh].body,
        json!({"client_id":"own-client","grant_type":"refresh_token","refresh_token":"open-refresh"})
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.path == "/oauth/access_token")
            .count(),
        1
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.body["requests"][0]["url"] == "/file/copy")
            .count(),
        1
    );
}
#[tokio::test]
async fn ali_open_401_refreshes_and_retries_only_read_without_recopying() {
    for (file, succeeds) in [("file", true), ("open-always401", false)] {
        let f = Fixture::new().await;
        configure_open_refresh(&f, false, "open-refresh");
        let result = f
            .call(
                "media",
                json!({"target":{"kind":"open","shareId":"normal","fileId":file}}),
            )
            .await;
        assert_eq!(result.is_ok(), succeeds);
        let calls = f.calls.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.path == "/oauth/access_token")
                .count(),
            1
        );
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.path == "/adrive/v1.0/openFile/getDownloadUrl")
                .count(),
            2
        );
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.body["requests"][0]["url"] == "/file/copy")
                .count(),
            1
        );
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.body["requests"][0]["url"] == "/file/delete")
                .count(),
            1
        );
        assert_eq!(
            f.store.read("ali-owned-copies", json!([])).unwrap(),
            json!([])
        );
    }
}
#[tokio::test]
async fn ali_failed_open_refresh_stops_before_copy_without_private_body() {
    let f = Fixture::new().await;
    configure_open_refresh(&f, true, "bad-open-refresh");
    let error = f
        .call(
            "media",
            json!({"target":{"kind":"open","shareId":"normal","fileId":"file"}}),
        )
        .await
        .unwrap_err();
    assert!(!format!("{error:#}").contains("private-oauth-body"));
    let calls = f.calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.path == "/oauth/access_token")
            .count(),
        1
    );
    assert!(
        !calls
            .iter()
            .any(|call| call.body["requests"][0]["url"] == "/file/copy")
    );
}
#[tokio::test]
async fn ali_cleared_account_during_open_refresh_cannot_be_restored_or_copied() {
    let f = Fixture::new().await;
    configure_open_refresh(&f, true, "slow-open-refresh");
    let site = f.site();
    let cancel = CancellationToken::new();
    let request = f.spider.call(
        &site,
        "media",
        json!({"target":{"kind":"open","shareId":"normal","fileId":"file"}}),
        5.0,
        &cancel,
    );
    tokio::pin!(request);
    tokio::select! {result=&mut request=>panic!("unexpected response: {result:?}"),_=observed_path(&f,"/oauth/access_token")=>{}}
    let cleared = json!({"quark":{"cookie":"untouched"}});
    f.store.write("cloud-accounts", &cleared).unwrap();
    assert!(request.await.is_err());
    assert_eq!(f.store.read("cloud-accounts", json!({})).unwrap(), cleared);
    assert!(
        !f.calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call.body["requests"][0]["url"] == "/file/copy")
    );
}
#[tokio::test]
async fn ali_account_401_refresh_copy_open_delete_is_scoped_and_separates_headers() {
    let f = Fixture::new().await;
    configure(&f, true);
    let target = json!({"kind":"open","shareId":"normal","fileId":"file"});
    let result = f.call("media", json!({"target":target})).await.unwrap();
    assert_eq!(result["url"], format!("{}/media/download", f.base));
    assert!(result["header"].get("Authorization").is_none());
    let account = f.store.read("cloud-accounts", json!({})).unwrap();
    assert_eq!(account["ali"]["refreshToken"], "rotated-user-refresh");
    assert_eq!(account["ali"]["resourceDriveId"], "my-drive");
    assert_eq!(account["quark"]["cookie"], "untouched");
    assert_eq!(
        f.store.read("ali-owned-copies", json!([])).unwrap(),
        json!([])
    );
    let calls = f.calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.path == "/v2/account/token")
            .count(),
        1
    );
    let copy = calls
        .iter()
        .find(|c| c.body["requests"][0]["url"] == "/file/copy")
        .unwrap();
    assert_eq!(copy.body["requests"][0]["body"]["to_drive_id"], "my-drive");
    assert_eq!(copy.headers["authorization"], "Bearer fresh-user-access");
    let open = calls
        .iter()
        .find(|c| c.path.ends_with("getDownloadUrl"))
        .unwrap();
    assert_eq!(
        open.headers["authorization"],
        "Bearer configured-open-access"
    );
    assert!(open.headers.get("x-share-token").is_none());
    let deleted = calls
        .iter()
        .find(|c| c.body["requests"][0]["url"] == "/file/delete")
        .unwrap();
    assert_eq!(deleted.body["requests"][0]["body"]["file_id"], "owned-file");
    assert_eq!(deleted.body["requests"][0]["body"]["drive_id"], "my-drive");
}
#[tokio::test]
async fn ali_preview_falls_back_to_configured_official_open_account() {
    let f = Fixture::new().await;
    configure(&f, false);
    let result = f
        .call("player", json!({"flag":"阿里普画","id":"auth+file"}))
        .await
        .unwrap();
    assert_eq!(result["urls"][0]["name"], "SD");
    assert!(
        f.calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.path == "/adrive/v1.0/openFile/getVideoPreviewPlayInfo")
    );
    assert_eq!(
        f.store.read("ali-owned-copies", json!([])).unwrap(),
        json!([])
    );
}
#[tokio::test]
async fn ali_cancel_keeps_owned_journal_and_next_call_never_cleans_other_scope() {
    let f = Fixture::new().await;
    configure(&f, false);
    let target = json!({"kind":"open","shareId":"normal","fileId":"slow-open"});
    let site = f.site();
    let cancel = CancellationToken::new();
    let request = f
        .spider
        .call(&site, "media", json!({"target":target}), 5.0, &cancel);
    tokio::pin!(request);
    tokio::select! {result=&mut request=>panic!("unexpected response: {result:?}"),_=tokio::time::sleep(std::time::Duration::from_millis(100))=>{}}
    cancel.cancel();
    assert!(request.await.is_err());
    let pending = f.store.read("ali-owned-copies", json!([])).unwrap();
    assert_eq!(pending[0]["fileId"], "owned-slow-open");
    configure(&f, false);
    f.call(
        "media",
        json!({"target":{"kind":"open","shareId":"normal","fileId":"new-file"}}),
    )
    .await
    .unwrap();
    assert_eq!(
        f.store.read("ali-owned-copies", json!([])).unwrap(),
        pending
    );
    let calls = f.calls.lock().unwrap();
    let deleted: Vec<_> = calls
        .iter()
        .filter(|c| c.body["requests"][0]["url"] == "/file/delete")
        .collect();
    assert_eq!(deleted.len(), 1);
    assert_eq!(
        deleted[0].body["requests"][0]["body"]["file_id"],
        "owned-new-file"
    );
}
#[tokio::test]
async fn ali_external_subtitle_and_share_download_use_their_original_protocols() {
    let f = Fixture::new().await;
    configure(&f, false);
    let subtitle = f
        .call(
            "media",
            json!({"target":{"kind":"subtitle","shareId":"normal","fileId":"caption"}}),
        )
        .await
        .unwrap();
    assert!(subtitle["body"].as_str().unwrap().contains("中文字幕"));
    let share = f
        .call(
            "media",
            json!({"target":{"kind":"share","shareId":"normal","fileId":"file"}}),
        )
        .await
        .unwrap();
    assert_eq!(share["url"], format!("{}/media/download", f.base));
    let calls = f.calls.lock().unwrap();
    let download = calls
        .iter()
        .find(|c| c.path == "/v2/file/get_share_link_download_url")
        .unwrap();
    assert_eq!(download.body["expire_sec"], 600);
    for call in calls.iter().filter(|c| c.method == Method::GET) {
        assert!(call.headers.get("authorization").is_none());
        assert!(call.headers.get("x-share-token").is_none());
    }
}
#[tokio::test]
async fn ali_preview_subtitle_rejects_unbounded_or_misplaced_indexes_before_network() {
    let f = Fixture::new().await;
    for target in [
        json!({"kind":"previewSubtitle","shareId":"normal","fileId":"file"}),
        json!({"kind":"previewSubtitle","shareId":"normal","fileId":"file","subtitleIndex":64}),
        json!({"kind":"previewSubtitle","shareId":"normal","fileId":"file","subtitleIndex":-1}),
        json!({"kind":"subtitle","shareId":"normal","fileId":"file","subtitleIndex":0}),
    ] {
        assert!(f.call("media", json!({"target":target})).await.is_err());
    }
    assert!(f.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn ali_manifest_403_refreshes_once_and_permanent_failure_stops() {
    for (share, succeeds) in [("hls403", true), ("hls-always403", false)] {
        let f = Fixture::new().await;
        let player = f
            .call(
                "player",
                json!({"flag":"阿里普画","id":format!("{share}+file")}),
            )
            .await
            .unwrap();
        let result = f.call("media", json!({"target":player["aliMedia"]})).await;
        assert_eq!(result.is_ok(), succeeds);
        if let Ok(value) = result {
            assert!(value["url"].as_str().unwrap().contains("/gen2/"));
        }
        let calls = f.calls.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.path == "/v2/file/get_share_link_video_preview_play_info")
                .count(),
            2
        );
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.path.ends_with(".m3u8"))
                .count(),
            2
        );
        assert!(!calls.iter().any(|call| call.path.ends_with("/batch")));
    }
}
#[tokio::test]
async fn ali_expired_root_refreshes_an_unexpired_associated_segment() {
    let f = Fixture::new().await;
    let params = json!({"flag":"阿里普画","id":"root-expires+file"});
    let player = f.call("player", params.clone()).await.unwrap();
    f.call("media", json!({"target":player["aliMedia"]}))
        .await
        .unwrap();
    f.call("player", params).await.unwrap();
    let old = format!("{}/media/gen1/seg.ts?x-oss-expires=4102444800", f.base);
    let refreshed = f
        .call("media", json!({"target":player["aliMedia"],"resource":old}))
        .await
        .unwrap();
    assert_eq!(
        refreshed["url"],
        format!("{}/media/gen3/seg.ts?x-oss-expires=4102444800", f.base)
    );
}
async fn observed_path(f: &Fixture, path: &str) {
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            if f.calls.lock().unwrap().iter().any(|call| call.path == path) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn ali_account_switch_during_drive_lookup_cannot_save_or_copy_with_new_account() {
    let f = Fixture::new().await;
    configure(&f, false);
    f.store
        .update("cloud-accounts", json!({}), |accounts| {
            accounts["ali"]["accessToken"] = json!("slow-user-access");
            Ok(())
        })
        .unwrap();
    let site = f.site();
    let cancel = CancellationToken::new();
    let request = f.spider.call(
        &site,
        "media",
        json!({"target":{"kind":"open","shareId":"normal","fileId":"file"}}),
        5.0,
        &cancel,
    );
    tokio::pin!(request);
    tokio::select! {result=&mut request=>panic!("unexpected response: {result:?}"),_=observed_path(&f,"/v2/user/get")=>{}}
    configure(&f, false);
    let replacement = f.store.read("cloud-accounts", json!({})).unwrap();
    assert!(request.await.unwrap_err().to_string().contains("账号"));
    assert_eq!(
        f.store.read("cloud-accounts", json!({})).unwrap(),
        replacement
    );
    assert!(
        !f.calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call.body["requests"][0]["url"] == "/file/copy")
    );
}
#[tokio::test]
async fn ali_clear_during_refresh_does_not_recreate_account() {
    let f = Fixture::new().await;
    configure(&f, false);
    f.store
        .update("cloud-accounts", json!({}), |accounts| {
            accounts["ali"]
                .as_object_mut()
                .unwrap()
                .remove("accessToken");
            accounts["ali"]["refreshToken"] = json!("slow-refresh");
            Ok(())
        })
        .unwrap();
    let site = f.site();
    let cancel = CancellationToken::new();
    let request = f.spider.call(
        &site,
        "media",
        json!({"target":{"kind":"open","shareId":"normal","fileId":"file"}}),
        5.0,
        &cancel,
    );
    tokio::pin!(request);
    tokio::select! {result=&mut request=>panic!("unexpected response: {result:?}"),_=observed_path(&f,"/v2/account/token")=>{}}
    let replacement = json!({"quark":{"cookie":"untouched"}});
    f.store.write("cloud-accounts", &replacement).unwrap();
    assert!(request.await.unwrap_err().to_string().contains("账号"));
    assert_eq!(
        f.store.read("cloud-accounts", json!({})).unwrap(),
        replacement
    );
    assert!(
        !f.calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call.body["requests"][0]["url"] == "/file/copy")
    );
}
#[tokio::test]
async fn ali_user_401_then_429_stops_after_one_total_retry() {
    let f = Fixture::new().await;
    configure(&f, false);
    let mut site = f.site();
    site["native"]["userBaseUrl"] = json!(format!("{}/retry/", f.base));
    let error = f
        .spider
        .call(
            &site,
            "media",
            json!({"target":{"kind":"open","shareId":"normal","fileId":"file"}}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("429"));
    assert!(!error.contains("private-retry-body"));
    let calls = f.calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.path == "/retry/v2/user/get")
            .count(),
        2
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.path == "/v2/account/token")
            .count(),
        1
    );
    assert!(
        !calls
            .iter()
            .any(|call| call.body["requests"][0]["url"] == "/file/copy")
    );
}
#[tokio::test]
async fn ali_journal_ext_namespace_cannot_clean_another_site_owned_copy() {
    let f = Fixture::new().await;
    configure(&f, false);
    let mut first = f.site();
    first["ext"] = json!("first-site-credential");
    let cancel = CancellationToken::new();
    let request = f.spider.call(
        &first,
        "media",
        json!({"target":{"kind":"open","shareId":"normal","fileId":"slow-open"}}),
        5.0,
        &cancel,
    );
    tokio::pin!(request);
    tokio::select! {result=&mut request=>panic!("unexpected response: {result:?}"),_=observed_path(&f,"/adrive/v1.0/openFile/getDownloadUrl")=>{}}
    cancel.cancel();
    assert!(request.await.is_err());
    let pending = f.store.read("ali-owned-copies", json!([])).unwrap();
    assert_eq!(pending[0]["fileId"], "owned-slow-open");
    assert!(!pending.to_string().contains("first-site-credential"));
    let mut second = f.site();
    second["ext"] = json!("second-site-credential");
    f.spider
        .call(
            &second,
            "media",
            json!({"target":{"kind":"open","shareId":"normal","fileId":"new-file"}}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        f.store.read("ali-owned-copies", json!([])).unwrap(),
        pending
    );
    let calls = f.calls.lock().unwrap();
    let deleted = calls
        .iter()
        .filter(|call| call.body["requests"][0]["url"] == "/file/delete")
        .collect::<Vec<_>>();
    assert_eq!(deleted.len(), 1);
    assert_eq!(
        deleted[0].body["requests"][0]["body"]["file_id"],
        "owned-new-file"
    );
}
