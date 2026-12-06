use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Response, Uri},
    routing::get,
};
use crayon_core::{
    catalogue::Catalogue,
    http::Net,
    media::Media,
    sources::Sources,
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

struct Fixture {
    spider: Spider,
    folder: tempfile::TempDir,
}

#[derive(Clone)]
struct Reply {
    status: u16,
    content_type: String,
    body: Vec<u8>,
    location: Option<String>,
    delay: Duration,
}
impl Reply {
    fn text(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            content_type: content_type.into(),
            body: body.into(),
            location: None,
            delay: Duration::ZERO,
        }
    }
}
struct RemoteFixture {
    files: Fixture,
    base: String,
    calls: Arc<Mutex<Vec<(String, HeaderMap)>>>,
    replies: Arc<Mutex<HashMap<String, Reply>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for RemoteFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl RemoteFixture {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(HashMap::<String, Reply>::new()));
        let app = Router::new().fallback(get({
            let calls = calls.clone();
            let replies = replies.clone();
            move |uri: Uri, headers: HeaderMap| {
                let calls = calls.clone();
                let replies = replies.clone();
                async move {
                    calls.lock().unwrap().push((uri.path().to_owned(), headers));
                    let reply = replies
                        .lock()
                        .unwrap()
                        .get(uri.path())
                        .cloned()
                        .unwrap_or_else(|| Reply::text(404, "text/plain", "fixture-missing"));
                    tokio::time::sleep(reply.delay).await;
                    let mut response = Response::builder()
                        .status(reply.status)
                        .header("Content-Type", reply.content_type);
                    if let Some(location) = reply.location {
                        response = response.header("Location", location);
                    }
                    response.body(Body::from(reply.body)).unwrap()
                }
            }
        }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            files: Fixture::new(),
            base,
            calls,
            replies,
            task,
        }
    }
    fn site(&self) -> Value {
        let mut site = self.files.site();
        site["native"] = json!({"baseUrl":self.base});
        site["header"] = json!({
            "Cookie":"session=fixture-private",
            "Authorization":"Bearer fixture-private",
            "X-Private":"fixture-private",
            "User-Agent":"fixture-private-agent",
            "Referer":"https://fixture-private.invalid/",
            "Accept":"fixture-private-accept"
        });
        site
    }
    fn reply(&self, path: &str, reply: Reply) {
        self.replies.lock().unwrap().insert(path.into(), reply);
    }
    async fn call_with(
        &self,
        method: &str,
        params: Value,
        timeout: f64,
        cancel: &CancellationToken,
    ) -> anyhow::Result<Value> {
        self.files
            .spider
            .call(&self.site(), method, params, timeout, cancel)
            .await
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.call_with(method, params, 5.0, &CancellationToken::new())
            .await
    }
    async fn play(&self, name: &str) -> Value {
        self.call(
            "player",
            json!({"id":format!("{}/{name}",self.base),"flag":"直连"}),
        )
        .await
        .unwrap()
    }
    async fn media(&self, target: &Value) -> anyhow::Result<Value> {
        self.call(
            "media",
            json!({"target":target,"resource":null,"forceRefresh":false}),
        )
        .await
    }
}
impl Fixture {
    fn playback(&self, mut site: Value) -> (Arc<Media>, String) {
        let store = Arc::new(Store::open(self.folder.path()).unwrap());
        site["api"] = json!("csp_Push");
        store
            .write(
                "sources",
                &json!([{
                    "id":"push-local", "enabled":true, "url":"https://source.invalid/fixture",
                    "raw":{"sites":[site]}
                }]),
            )
            .unwrap();
        let sources = Arc::new(Sources::new(store).unwrap());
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

fn srt_with_utf16_length(units: usize) -> String {
    let prefix = "1\n00:00:01,000 --> 00:00:02,000\n";
    let remaining = units - prefix.encode_utf16().count();
    format!(
        "{prefix}{}{}",
        "😀".repeat(remaining / 2),
        if remaining % 2 == 1 { "x" } else { "" }
    )
}
impl Fixture {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let spider = Spider::new(
            Arc::new(Store::open(folder.path()).unwrap()),
            Net::new().unwrap(),
        );
        Self { spider, folder }
    }
    fn site(&self) -> Value {
        json!({"key":"push-fixture","spiderClass":"com.github.catvod.spider.Push"})
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
            .await
    }
    async fn file(&self, name: &str, bytes: &[u8]) -> String {
        let dir = self.folder.path().join("push-files");
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let path = dir.join(name);
        tokio::fs::write(&path, bytes).await.unwrap();
        url::Url::from_file_path(path).unwrap().to_string()
    }
    async fn media(&self, target: &Value) -> anyhow::Result<Value> {
        self.call(
            "media",
            json!({"target":target,"resource":null,"forceRefresh":false}),
        )
        .await
    }
}

#[tokio::test]
async fn push_manifest_and_generic_detail_preserve_installed_three_line_contract() {
    let f = Fixture::new();
    assert!(native_supported(&f.site()));
    for class in ["Push", "csp_Push", "com.github.catvod.spider.PushOther"] {
        assert!(!native_supported(&json!({"spiderClass":class})));
    }
    let manifest = native_manifest(&f.site()).unwrap();
    assert_eq!(manifest["id"], "push");
    assert_eq!(manifest["liveVerified"], false);
    assert_eq!(
        manifest["capabilities"],
        json!(["init", "detail", "player", "destroy"])
    );
    let raw = "https://media.invalid/episode.mp4#part";
    let detail = f
        .call("detail", json!({"ids":[format!("  {raw}  ")]}))
        .await
        .unwrap();
    let item = &detail["list"][0];
    assert_eq!(item["vod_id"], raw);
    assert_eq!(item["vod_name"], raw);
    assert_eq!(item["vod_tag"], "FongMi");
    assert_eq!(item["vod_play_from"], "直连$$$嗅探$$$解析");
    assert_eq!(
        item["vod_play_url"],
        ["播放$https://media.invalid/episode.mp4***part"; 3].join("$$$")
    );
    for method in ["home", "homeVideo", "category", "search"] {
        assert!(f.call(method, json!({})).await.is_err());
    }
}

#[tokio::test]
async fn push_direct_sniff_and_parse_restore_fragment_without_fetching_media() {
    let f = Fixture::new();
    let id = "https://media.invalid/episode.mp4***fragment";
    for (flag, parse, jx) in [("直连", 0, 0), ("嗅探", 1, 0), ("解析", 1, 1)] {
        let result = f
            .call("player", json!({"id":id,"flag":flag}))
            .await
            .unwrap();
        assert_eq!(result["parse"], parse);
        assert_eq!(result["jx"], jx);
        assert_eq!(result["url"], "https://media.invalid/episode.mp4#fragment");
        assert!(result["urls"].is_null());
        if parse == 0 {
            assert_eq!(result["subtitles"], json!([]));
            assert!(result["header"]["Cookie"].is_null());
        }
    }
    for id in [
        "http://127.0.0.1:1/no-fetch.mp4?signature=fixture",
        "http://127.0.0.1:1/no-fetch.MP4",
        "https://127.0.0.1:1/no-fetch.mp4",
        "http://127.0.0.1:1/no-fetch.m3u8",
    ] {
        let result = f
            .call("player", json!({"id":id,"flag":"直连"}))
            .await
            .unwrap();
        assert_eq!(result["url"], id);
        assert_eq!(result["subtitles"], json!([]));
    }
}

#[tokio::test]
async fn push_local_detail_and_all_sibling_subtitles_use_opaque_session_targets() {
    let f = Fixture::new();
    let id = f.file("媒体 #一.mp4", b"fixture-media").await;
    let srt = "1\n00:00:01,000 --> 00:00:02,000\n你好，世界\n";
    f.file("another.srt", srt.as_bytes()).await;
    f.file(
        "brief.ass",
        b"[Events]\nFormat: Start, End, Text\nDialogue: 0:00:01.00,0:00:02.00,hello\n",
    )
    .await;
    f.file(
        "brief.ssa",
        b"[Events]\nFormat: Start, End, Text\nDialogue: 0:00:01.00,0:00:02.00,hello\n",
    )
    .await;
    f.file(
        "captions.vtt",
        b"WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nhello\n",
    )
    .await;
    f.file("ignored.SRT", b"ignored").await;
    f.file("ignored.txt", b"ignored").await;
    tokio::fs::create_dir(f.folder.path().join("push-files/not-a-file.srt"))
        .await
        .unwrap();
    let detail = f.call("detail", json!({"ids":[id]})).await.unwrap();
    assert_eq!(detail["list"][0]["vod_name"], "媒体 #一.mp4");
    let result = f
        .call("player", json!({"id":id,"flag":"直连"}))
        .await
        .unwrap();
    assert_eq!(result["url"], "");
    assert_eq!(result["parse"], 0);
    assert_eq!(result["pushMedia"]["kind"], "file");
    assert!(uuid::Uuid::parse_str(result["pushMedia"]["id"].as_str().unwrap()).is_ok());
    let tracks = result["subtitles"].as_array().unwrap();
    assert_eq!(tracks.len(), 4);
    assert_eq!(
        tracks
            .iter()
            .map(|v| v["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["another", "brief", "brief", "captions"]
    );
    assert!(!result.to_string().contains("file://"));
    assert!(!result.to_string().contains("push-files"));
    let file = f.media(&result["pushMedia"]).await.unwrap();
    let path = url::Url::parse(&id).unwrap().to_file_path().unwrap();
    assert_eq!(
        file["localFile"],
        tokio::fs::canonicalize(path)
            .await
            .unwrap()
            .to_str()
            .unwrap()
    );
    assert_eq!(file["contentType"], "video/mp4");
    for track in tracks {
        assert_eq!(track["url"], "");
        assert_eq!(track["pushMedia"]["kind"], "subtitle");
        let media = f.media(&track["pushMedia"]).await.unwrap();
        let converted = crayon_core::subtitle::SubtitleTrack::from_text(
            media["body"].as_str().unwrap(),
            track["type"].as_str().unwrap(),
            track["name"].as_str().unwrap(),
        )
        .unwrap();
        converted.validate().unwrap();
    }
    let repeated = f
        .call("player", json!({"id":id,"flag":"直连"}))
        .await
        .unwrap();
    assert_eq!(repeated, result);
}

#[tokio::test]
async fn push_media_targets_reject_tampering_cross_instance_and_destroyed_sessions() {
    let f = Fixture::new();
    let id = f.file("clip.mp4", b"fixture-media").await;
    let result = f
        .call("player", json!({"id":id,"flag":"直连"}))
        .await
        .unwrap();
    let target = result["pushMedia"].clone();
    for invalid in [
        json!({"kind":"subtitle","id":target["id"]}),
        json!({"kind":"file","id":uuid::Uuid::new_v4().to_string()}),
        json!({"kind":"file","id":"../fixture-private"}),
        json!({"kind":"file","id":target["id"],"path":"fixture-private"}),
    ] {
        let error = f.media(&invalid).await.unwrap_err().to_string();
        assert!(!error.contains("fixture-private"));
    }
    for params in [
        json!({"target":target,"resource":"https://private.invalid/file"}),
        json!({"target":target,"forceRefresh":true}),
        json!({"target":target,"forceRefresh":"false"}),
    ] {
        assert!(f.call("media", params).await.is_err());
    }
    let mut other = f.site();
    other["key"] = json!("other-instance");
    assert!(
        f.spider
            .call(
                &other,
                "media",
                json!({"target":target}),
                5.0,
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert_eq!(
        f.call("destroy", json!({})).await.unwrap()["destroyed"],
        true
    );
    assert!(f.media(&target).await.is_err());
}

#[tokio::test]
async fn push_local_subtitle_decode_budget_and_file_revalidation_are_bounded() {
    let f = Fixture::new();
    let id = f.file("clip.mkv", b"fixture-media").await;
    let text = "1\n00:00:01,000 --> 00:00:02,000\n简体字幕\n";
    let (gb, _, invalid) = encoding_rs::GB18030.encode(text);
    assert!(!invalid);
    f.file("chinese.srt", &gb).await;
    let result = f
        .call("player", json!({"id":id,"flag":"直连"}))
        .await
        .unwrap();
    let track = &result["subtitles"][0]["pushMedia"];
    assert_eq!(f.media(track).await.unwrap()["body"], text);
    let path = f.folder.path().join("push-files/chinese.srt");
    tokio::fs::write(&path, vec![b'a'; 4 * 1024 * 1024 + 1])
        .await
        .unwrap();
    assert!(
        f.media(track)
            .await
            .unwrap_err()
            .to_string()
            .contains("4MiB")
    );
    tokio::fs::remove_file(&path).await.unwrap();
    tokio::fs::create_dir(&path).await.unwrap();
    assert!(f.media(track).await.is_err());
    let media_path = url::Url::parse(&id).unwrap().to_file_path().unwrap();
    tokio::fs::remove_file(&media_path).await.unwrap();
    assert!(f.media(&result["pushMedia"]).await.is_err());
}

#[tokio::test]
async fn push_rejects_unsafe_urls_paths_malformed_inputs_and_local_subtitle_count() {
    let f = Fixture::new();
    for id in [
        "javascript:fixture-private",
        "https://fixture-private:secret@media.invalid/file.mp4",
        "file://server/share/fixture-private.mp4",
        "file:///C:/fixture-private.mp4?token=fixture-private",
        "file:///C:/fixture-private.mp4#fixture-private",
        "file:///C:/fixture-private\\device.mp4",
        "data:video/mp4,fixture-private",
        "https://media.invalid/a\nfixture-private",
    ] {
        let error = f
            .call("player", json!({"id":id,"flag":"直连"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("fixture-private"));
    }
    #[cfg(windows)]
    for path in [
        "file:///C:/temp/NUL",
        "file:///C:/temp/CON.txt",
        "file:///C:/temp/file:stream",
        "file:///C:/temp/COM1.mp4",
    ] {
        assert!(
            f.call("player", json!({"id":path,"flag":"直连"}))
                .await
                .is_err()
        );
    }
    for params in [
        json!({}),
        json!({"ids":[]}),
        json!({"ids":["x","y"]}),
        json!({"ids":["\nprivate"]}),
        json!({"ids":["x".repeat(8193)]}),
    ] {
        assert!(f.call("detail", params).await.is_err());
    }
    let dir = url::Url::from_directory_path(f.folder.path())
        .unwrap()
        .to_string();
    assert!(
        f.call("player", json!({"id":dir,"flag":"直连"}))
            .await
            .is_err()
    );
    let id = f.file("clip.mp4", b"fixture-media").await;
    for n in 0..65 {
        f.file(&format!("caption{n}.srt"), b"fixture").await;
    }
    assert!(
        f.call("player", json!({"id":id,"flag":"直连"}))
            .await
            .unwrap_err()
            .to_string()
            .contains("64")
    );
}

#[tokio::test]
async fn push_http_subtitles_keep_probe_order_public_headers_and_opaque_callbacks() {
    let f = RemoteFixture::new().await;
    let srt = srt_with_utf16_length(120);
    let ass = format!(
        "[Events]\nFormat: Start, End, Text\nDialogue: 0:00:01.00,0:00:02.00,{}\n",
        "字".repeat(100)
    );
    f.reply(
        "/episode.srt",
        Reply::text(200, "application/x-subrip; charset=utf-8", srt.clone()),
    );
    f.reply(
        "/episode.ass",
        Reply::text(200, "text/x-ssa; charset=utf-8", ass.clone()),
    );
    let result = f.play("episode.mp4").await;
    assert_eq!(result["url"], "");
    assert_eq!(result["type"], "mp4");
    assert_eq!(result["pushMedia"]["kind"], "remote");
    assert!(!result.to_string().contains(&f.base));
    assert!(!result.to_string().contains("fixture-private"));
    let tracks = result["subtitles"].as_array().unwrap();
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0]["name"], "episode.srt");
    assert_eq!(tracks[1]["name"], "episode.ass");
    assert_eq!(
        f.calls
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.0.as_str())
            .collect::<Vec<_>>(),
        ["/episode.srt", "/episode.ass"]
    );
    let media = f.media(&result["pushMedia"]).await.unwrap();
    assert_eq!(media["url"], format!("{}/episode.mp4", f.base));
    assert_eq!(f.calls.lock().unwrap().len(), 2);
    for (track, expected) in tracks.iter().zip([srt, ass]) {
        assert_eq!(track["url"], "");
        assert_eq!(track["pushMedia"]["kind"], "subtitle");
        let response = f.media(&track["pushMedia"]).await.unwrap();
        assert_eq!(response["body"], expected);
        crayon_core::subtitle::SubtitleTrack::from_text(
            &expected,
            track["type"].as_str().unwrap(),
            track["name"].as_str().unwrap(),
        )
        .unwrap()
        .validate()
        .unwrap();
    }
    for (path, headers) in f.calls.lock().unwrap().iter() {
        assert!(path.ends_with(".srt") || path.ends_with(".ass"));
        for name in ["cookie", "authorization", "x-private", "referer"] {
            assert!(!headers.contains_key(name));
        }
        assert_eq!(headers["accept"], "*/*");
        assert!(
            headers["user-agent"]
                .to_str()
                .unwrap()
                .contains("Chrome/117")
        );
        assert!(!format!("{headers:?}").contains("fixture-private"));
    }
}

#[tokio::test]
async fn push_remote_probe_uses_java_utf16_threshold_and_exact_legacy_extensions() {
    let f = RemoteFixture::new().await;
    let too_short = srt_with_utf16_length(99);
    let exact = srt_with_utf16_length(100);
    assert_eq!(too_short.encode_utf16().count(), 99);
    assert_eq!(exact.encode_utf16().count(), 100);
    assert!(exact.chars().count() < 100);
    f.reply("/threshold.srt", Reply::text(200, "text/plain", too_short));
    f.reply(
        "/threshold.ass",
        Reply::text(200, "text/plain", exact.clone()),
    );
    let result = f.play("threshold.mkv").await;
    assert_eq!(result["subtitles"].as_array().unwrap().len(), 1);
    assert_eq!(result["subtitles"][0]["name"], "threshold.ass");
    assert_eq!(
        f.media(&result["subtitles"][0]["pushMedia"]).await.unwrap()["body"],
        exact
    );
    let calls = f.calls.lock().unwrap().len();
    for name in [
        "threshold.MKV",
        "threshold.mp4?fixture=1",
        "threshold.mkv***fragment",
        "threshold.m3u8",
    ] {
        let result = f.play(name).await;
        assert!(result["subtitles"].as_array().unwrap().is_empty());
        assert!(result["pushMedia"].is_null());
    }
    assert_eq!(f.calls.lock().unwrap().len(), calls);
}

#[tokio::test]
async fn push_optional_subtitle_failures_are_bounded_and_do_not_expose_responses() {
    let f = RemoteFixture::new().await;
    f.reply(
        "/missing.ass",
        Reply::text(403, "text/plain", "fixture-private-response"),
    );
    let result = f.play("missing.mp4").await;
    assert_eq!(result["url"], format!("{}/missing.mp4", f.base));
    assert_eq!(result["subtitles"], json!([]));
    assert!(result["subtitleError"].is_string());
    assert!(!result.to_string().contains("fixture-private"));
    f.reply(
        "/invalid.srt",
        Reply::text(200, "text/plain", vec![b'x'; 4 * 1024 * 1024 + 1]),
    );
    f.reply(
        "/invalid.ass",
        Reply::text(
            200,
            "text/plain; charset=fixture-private-charset",
            srt_with_utf16_length(100),
        ),
    );
    let result = f.play("invalid.mp4").await;
    assert_eq!(result["subtitles"], json!([]));
    assert!(result["subtitleError"].is_string());
    assert!(!result.to_string().contains("fixture-private"));
    f.reply(
        "/changed.srt",
        Reply::text(200, "text/plain", srt_with_utf16_length(100)),
    );
    let result = f.play("changed.mp4").await;
    let track = &result["subtitles"][0]["pushMedia"];
    f.reply(
        "/changed.srt",
        Reply::text(403, "text/plain", "fixture-private-response"),
    );
    let error = f.media(track).await.unwrap_err().to_string();
    assert!(error.contains("403"));
    assert!(!error.contains("fixture-private"));
    f.reply(
        "/changed.srt",
        Reply::text(200, "text/plain", vec![b'x'; 4 * 1024 * 1024 + 1]),
    );
    let error = f.media(track).await.unwrap_err().to_string();
    assert!(!error.contains(&f.base));
    assert!(!error.contains("fixture-private"));
}

#[tokio::test]
async fn push_remote_subtitle_redirect_timeout_and_cancellation_keep_safe_boundaries() {
    let f = RemoteFixture::new().await;
    let other = RemoteFixture::new().await;
    let mut redirect = Reply::text(302, "text/plain", "fixture-private-response");
    redirect.location = Some(format!("{}/fixture-private.srt", other.base));
    f.reply("/redirect.srt", redirect);
    let result = f.play("redirect.mp4").await;
    assert_eq!(result["subtitles"], json!([]));
    assert!(result["subtitleError"].is_string());
    assert!(other.calls.lock().unwrap().is_empty());
    assert!(!result.to_string().contains("fixture-private"));
    let mut redirect = Reply::text(302, "text/plain", Vec::new());
    redirect.location = Some("/captions.srt".into());
    f.reply("/same.srt", redirect);
    f.reply(
        "/captions.srt",
        Reply::text(200, "text/plain", srt_with_utf16_length(100)),
    );
    let result = f.play("same.mp4").await;
    assert_eq!(result["subtitles"].as_array().unwrap().len(), 1);
    let mut slow = Reply::text(200, "text/plain", srt_with_utf16_length(100));
    slow.delay = Duration::from_secs(2);
    f.reply("/slow.srt", slow);
    let params = json!({"id":format!("{}/slow.mp4",f.base),"flag":"直连"});
    let start = tokio::time::Instant::now();
    let error = f
        .call_with("player", params.clone(), 0.05, &CancellationToken::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("超时"));
    assert!(!error.contains(&f.base));
    assert!(start.elapsed() < Duration::from_secs(2));
    let cancel = CancellationToken::new();
    let request = f.call_with("player", params, 5.0, &cancel);
    let cancellation = async {
        tokio::time::sleep(Duration::from_millis(30)).await;
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(request, cancellation);
    let error = result.unwrap_err().to_string();
    assert!(error.contains("取消"));
    assert!(!error.contains(&f.base));
}

#[tokio::test]
async fn push_local_files_reach_media_resolve_proxy_get_head_range_and_subtitle_conversion() {
    let f = Fixture::new();
    let bytes = b"0123456789abcdef";
    let id = f.file("private-media-name.mp4", bytes).await;
    f.file(
        "captions.srt",
        "1\n00:00:01,000 --> 00:00:02,000\n本地字幕\n".as_bytes(),
    )
    .await;
    let (media, key) = f.playback(f.site());
    let result = media
        .resolve(
            &crayon_core::spider::make_url(&key, "直连", &id),
            &json!({"siteKey":key}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result["ok"], true);
    let address = result["url"].as_str().unwrap();
    assert!(address.starts_with("https://crayon-inline.invalid/native/"));
    for private in [
        "file://",
        "private-media-name",
        "push-files",
        "localFile",
        "pushMedia",
    ] {
        assert!(!result.to_string().contains(private));
    }
    let subtitle = media
        .load_subtitle(&result["subtitles"][0], &CancellationToken::new())
        .await
        .unwrap();
    subtitle.validate().unwrap();
    assert_eq!(subtitle.label, "captions");
    assert!(subtitle.url.starts_with("data:text/vtt;base64,"));
    let proxy = media.start_proxy().await.unwrap();
    let url = proxy.url(address);
    assert!(!url.contains("private-media-name"));
    let client = reqwest::Client::new();
    let response = client.get(&url).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "video/mp4");
    assert_eq!(response.headers()["content-length"], "16");
    assert_eq!(response.headers()["accept-ranges"], "bytes");
    assert_eq!(response.bytes().await.unwrap().as_ref(), bytes);
    let response = client
        .head(&url)
        .header("Range", "bytes=2-5")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-length"], "16");
    assert!(response.bytes().await.unwrap().is_empty());
    for (range, content_range, expected) in [
        ("bytes=2-5", "bytes 2-5/16", "2345"),
        ("bytes=-3", "bytes 13-15/16", "def"),
        ("bytes=13-", "bytes 13-15/16", "def"),
    ] {
        let response = client
            .get(&url)
            .header("Range", range)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 206);
        assert_eq!(response.headers()["content-range"], content_range);
        assert!(!format!("{:?}", response.headers()).contains("private-media-name"));
        assert_eq!(response.text().await.unwrap(), expected);
    }
    for range in ["bytes=99-", "bytes=0-1,3-4", "bytes=-0"] {
        let response = client
            .get(&url)
            .header("Range", range)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 416);
        assert_eq!(response.headers()["content-range"], "bytes */16");
        assert!(response.bytes().await.unwrap().is_empty());
    }
    let path = url::Url::parse(&id).unwrap().to_file_path().unwrap();
    tokio::fs::remove_file(path).await.unwrap();
    let response = client.get(&url).send().await.unwrap();
    assert!(!response.status().is_success());
    let body = response.text().await.unwrap();
    assert!(!body.contains("private-media-name"));
    assert!(!body.contains("push-files"));
}

#[tokio::test]
async fn push_remote_media_and_subtitles_reach_shared_context_without_media_probes() {
    let f = RemoteFixture::new().await;
    f.reply(
        "/episode.srt",
        Reply::text(200, "application/x-subrip", srt_with_utf16_length(120)),
    );
    f.reply(
        "/episode.mp4",
        Reply::text(200, "video/mp4", b"fixture-only-media-bytes".to_vec()),
    );
    let (media, key) = f.files.playback(f.site());
    let raw = crayon_core::spider::make_url(&key, "直连", &format!("{}/episode.mp4", f.base));
    let result = media
        .resolve(&raw, &json!({"siteKey":key}), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(
        f.calls
            .lock()
            .unwrap()
            .iter()
            .map(|call| call.0.as_str())
            .collect::<Vec<_>>(),
        ["/episode.srt", "/episode.ass"]
    );
    let address = result["url"].as_str().unwrap();
    assert!(address.starts_with("https://crayon-inline.invalid/native/"));
    assert!(!result.to_string().contains(&f.base));
    assert!(!result.to_string().contains("fixture-private"));
    media
        .load_subtitle(&result["subtitles"][0], &CancellationToken::new())
        .await
        .unwrap()
        .validate()
        .unwrap();
    let proxy = media.start_proxy().await.unwrap();
    let response = reqwest::get(proxy.url(address)).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await.unwrap(), "fixture-only-media-bytes");
    let calls = f.calls.lock().unwrap();
    assert_eq!(
        calls.iter().filter(|call| call.0 == "/episode.mp4").count(),
        1
    );
    for (_, headers) in calls.iter() {
        for key in ["cookie", "authorization", "x-private", "referer"] {
            assert!(!headers.contains_key(key));
        }
        assert!(!format!("{headers:?}").contains("fixture-private"));
    }
}

#[tokio::test]
async fn push_sibling_scan_rejects_more_than_4096_directory_entries() {
    let f = Fixture::new();
    let id = f.file("clip.mp4", b"fixture").await;
    for n in 0..4096 {
        f.file(&format!("entry{n}.txt"), b"").await;
    }
    let error = f
        .call("player", json!({"id":id,"flag":"直连"}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("4096"));
}
