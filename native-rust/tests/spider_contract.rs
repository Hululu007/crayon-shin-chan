use axum::{Json, Router, extract::Request, routing::get};
use crayon_core::{
    http::Net,
    spider::{Spider, cache_key, classify_failure, make_url, parse_url},
    storage::Store,
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Notify, Semaphore};
use tokio_util::sync::CancellationToken;

fn spider(root: &Path) -> Spider {
    Spider::new(Arc::new(Store::open(root).unwrap()), Net::new().unwrap())
}

fn site() -> Value {
    json!({
        "key":"native-host", "sourceId":"contract", "name":"原生宿主契约",
        "spiderClass":"com.github.catvod.spider.SP360",
        "jar":"https://jar.invalid/never-download.jar"
    })
}

async fn call(spider: &Spider, site: &Value, method: &str) -> anyhow::Result<Value> {
    spider
        .call(site, method, json!({}), 5.0, &CancellationToken::new())
        .await
}

#[test]
fn spider_addresses_and_cache_names_preserve_original_ids() {
    let address = make_url("站点:1", "线路/二", "https://a.invalid/play?a=1&b=中文+%");
    assert_eq!(
        parse_url(&address),
        Some((
            "站点:1".into(),
            "线路/二".into(),
            "https://a.invalid/play?a=1&b=中文+%".into()
        ))
    );
    assert!(parse_url("https://a.invalid/play").is_none());
    assert!(parse_url("spider://missing/parts").is_none());
    let site = json!({"sourceId":"a","jar":" https://a.invalid/spider.jar "});
    assert_eq!(
        cache_key(&site),
        format!("{:x}", md5::compute("a|https://a.invalid/spider.jar"))
    );
}

#[test]
fn native_host_reports_in_process_runtime_without_external_tools() {
    let folder = tempfile::tempdir().unwrap();
    let host = spider(folder.path());
    let status = host.runtime_status();
    assert_eq!(status["runtime"], "rust-native");
    assert_eq!(status["ready"], true);
    assert_eq!(status["available"], true);
    assert_eq!(status["externalProcess"], false);
    for legacy in ["java", "javaPath", "javaSource", "hostRoot", "dexTools"] {
        assert!(
            status.get(legacy).is_none(),
            "legacy runtime field: {legacy}"
        );
    }
    assert!(!folder.path().join("spider-work").exists());
    assert!(!folder.path().join("spider-cache").exists());
}

#[test]
fn failure_classes_preserve_legacy_diagnostics_and_identify_native_migration() {
    for (message, class) in [
        ("native_protocol: 该 Spider 类尚未迁移", "native_protocol"),
        (
            "Spider JAR 缺少目标类 com.github.catvod.spider.AppRJ",
            "missing_class",
        ),
        ("not a Spider subclass", "wrong_type"),
        ("UnsatisfiedLinkError", "native"),
        ("NoSuchMethodError", "android_api"),
        ("certificate TLS failure", "tls"),
        ("请求超时", "timeout"),
        ("需要继续走解析", "parse_required"),
        ("网络请求失败", "http"),
        ("没有返回数据", "empty_search"),
    ] {
        assert_eq!(classify_failure(message), class, "{message}");
    }
}

#[tokio::test]
async fn native_host_supports_concurrent_ping_stop_and_recreation() {
    let folder = tempfile::tempdir().unwrap();
    let host = spider(folder.path());
    let (left, right) = tokio::join!(host.ping(), host.ping());
    assert_eq!(left.unwrap()["runtime"], "rust-native");
    assert_eq!(right.unwrap()["runtime"], "rust-native");
    assert_eq!(
        call(&host, &site(), "init").await.unwrap()["initialized"],
        true
    );
    host.stop().await.unwrap();
    host.stop().await.unwrap();
    assert_eq!(
        call(&host, &site(), "destroy").await.unwrap()["destroyed"],
        false
    );
    assert_eq!(
        call(&host, &site(), "init").await.unwrap()["initialized"],
        true
    );
    assert_eq!(
        call(&host, &site(), "destroy").await.unwrap()["destroyed"],
        true
    );
    assert_eq!(host.ping().await.unwrap()["ready"], true);
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
}

struct Server {
    url: String,
    hits: Arc<AtomicUsize>,
    started: Arc<Notify>,
    release: Arc<Semaphore>,
    task: tokio::task::JoinHandle<()>,
}
impl Server {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Notify::new());
        let release = Arc::new(Semaphore::new(0));
        let app = Router::new().fallback(get({
            let hits = hits.clone();
            let started = started.clone();
            let release = release.clone();
            move |request: Request| {
                let hits = hits.clone();
                let started = started.clone();
                let release = release.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    started.notify_one();
                    if request.uri().path().starts_with("/slow/") { std::future::pending::<()>().await; }
                    if request.uri().path().starts_with("/held/") { release.acquire().await.unwrap().forget(); }
                    Json(json!({"errno":0,"data":[{"cat":"4","ent_id":"fixture","title":"原生结果"}]}))
                }
            }
        }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url,
            hits,
            started,
            release,
            task,
        }
    }
    async fn wait_for_request(&self) {
        tokio::time::timeout(Duration::from_secs(3), self.started.notified())
            .await
            .expect("native HTTP request must reach the fixture");
    }
    async fn wait_for_requests(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let started = self.started.notified();
                if self.hits.load(Ordering::SeqCst) >= count {
                    break;
                }
                started.await;
            }
        })
        .await
        .expect("native HTTP requests must run concurrently");
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn unknown_and_near_match_classes_never_request_or_modify_legacy_archives() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let host = spider(folder.path());
    let mut unknown = site();
    unknown["jar"] = json!(format!("{}/archive.jar", server.url));
    let cache = folder.path().join("spider-cache");
    std::fs::create_dir(&cache).unwrap();
    let archive = cache.join(format!("{}.jar", cache_key(&unknown)));
    std::fs::write(&archive, b"legacy archive must remain opaque").unwrap();
    for class in [
        "testcase.CacheSpider",
        "com.github.catvod.spider.SP360Extra",
        "com.github.catvod.spider.sp360",
        "",
    ] {
        unknown["spiderClass"] = json!(class);
        let error = call(&host, &unknown, "home").await.unwrap_err();
        assert_eq!(
            classify_failure(&error.to_string()),
            "native_protocol",
            "{error:#}"
        );
    }
    assert_eq!(server.hits.load(Ordering::SeqCst), 0);
    assert_eq!(
        std::fs::read(&archive).unwrap(),
        b"legacy archive must remain opaque"
    );
    assert_eq!(std::fs::read_dir(cache).unwrap().count(), 1);
    assert!(!folder.path().join("spider-work").exists());
}

#[tokio::test]
async fn cancellation_stop_and_drop_release_real_requests_and_allow_a_new_instance() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let host = Arc::new(spider(folder.path()));
    let mut slow = site();
    slow["native"] = json!({"baseUrl":format!("{}/slow/", server.url)});
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(
        host.call(&slow, "homeVideo", json!({}), 5.0, &cancelled)
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    assert_eq!(server.hits.load(Ordering::SeqCst), 0);
    for operation in ["cancel", "stop", "drop"] {
        let cancel = CancellationToken::new();
        let request = tokio::spawn({
            let host = host.clone();
            let slow = slow.clone();
            let cancel = cancel.clone();
            async move {
                host.call(&slow, "homeVideo", json!({}), 30.0, &cancel)
                    .await
            }
        });
        server.wait_for_request().await;
        match operation {
            "stop" => host.stop().await.unwrap(),
            "drop" => request.abort(),
            _ => cancel.cancel(),
        }
        let result = tokio::time::timeout(Duration::from_secs(2), request)
            .await
            .unwrap();
        if operation == "drop" {
            assert!(result.unwrap_err().is_cancelled());
        } else {
            let error = result.unwrap().unwrap_err();
            assert!(
                error.to_string().contains(if operation == "stop" {
                    "销毁"
                } else {
                    "取消"
                }),
                "{error:#}"
            );
        }
    }
    host.stop().await.unwrap();
    assert_eq!(
        call(&host, &slow, "destroy").await.unwrap()["destroyed"],
        false
    );
    let mut ready = site();
    ready["native"] = json!({"baseUrl":server.url});
    assert_eq!(
        call(&host, &ready, "homeVideo").await.unwrap()["list"][0]["vod_id"],
        "4_fixture"
    );
    host.stop().await.unwrap();
    assert_eq!(server.hits.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn concurrent_native_requests_have_independent_cancellation() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let host = spider(folder.path());
    let mut held = site();
    held["native"] = json!({"baseUrl":format!("{}/held/", server.url)});
    let left_cancel = CancellationToken::new();
    let right_cancel = CancellationToken::new();
    let left = host.call(&held, "homeVideo", json!({}), 5.0, &left_cancel);
    let right = host.call(&held, "homeVideo", json!({}), 5.0, &right_cancel);
    let control = async {
        server.wait_for_requests(2).await;
        left_cancel.cancel();
        server.release.add_permits(2);
    };
    let (left, right, ()) = tokio::join!(left, right, control);
    assert!(left.unwrap_err().to_string().contains("取消"));
    assert_eq!(right.unwrap()["list"][0]["vod_id"], "4_fixture");
    assert_eq!(server.hits.load(Ordering::SeqCst), 2);
    host.stop().await.unwrap();
}

#[tokio::test]
async fn destroying_one_native_session_does_not_cancel_another_site() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let host = spider(folder.path());
    let mut first = site();
    first["native"] = json!({"baseUrl":format!("{}/held/", server.url)});
    let mut second = first.clone();
    second["key"] = json!("second-native-site");
    let left_cancel = CancellationToken::new();
    let right_cancel = CancellationToken::new();
    let left = host.call(&first, "homeVideo", json!({}), 5.0, &left_cancel);
    let right = host.call(&second, "homeVideo", json!({}), 5.0, &right_cancel);
    let control = async {
        server.wait_for_requests(2).await;
        assert_eq!(
            call(&host, &first, "destroy").await.unwrap()["destroyed"],
            true
        );
        server.release.add_permits(2);
    };
    let (left, right, ()) = tokio::join!(left, right, control);
    assert!(left.unwrap_err().to_string().contains("销毁"));
    assert_eq!(right.unwrap()["list"][0]["vod_id"], "4_fixture");
    assert_eq!(
        call(&host, &first, "init").await.unwrap()["initialized"],
        true
    );
    assert_eq!(
        call(&host, &first, "destroy").await.unwrap()["destroyed"],
        true
    );
    assert_eq!(
        call(&host, &second, "destroy").await.unwrap()["destroyed"],
        true
    );
}

#[tokio::test]
async fn native_request_timeout_is_bounded_and_does_not_destroy_the_session() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let host = spider(folder.path());
    let mut slow = site();
    slow["native"] = json!({"baseUrl":format!("{}/slow/", server.url)});
    let error = tokio::time::timeout(
        Duration::from_secs(3),
        host.call(
            &slow,
            "homeVideo",
            json!({}),
            0.01,
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("a native timeout must bound the entire HTTP operation")
    .unwrap_err();
    assert_eq!(classify_failure(&format!("{error:#}")), "timeout");
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        call(&host, &slow, "home").await.unwrap()["class"][0]["type_id"],
        "1"
    );
    assert_eq!(
        call(&host, &slow, "destroy").await.unwrap()["destroyed"],
        true
    );
}

#[tokio::test]
async fn legacy_cache_operations_do_not_interrupt_a_native_request() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let host = spider(folder.path());
    let mut held = site();
    held["native"] = json!({"baseUrl":format!("{}/held/", server.url)});
    let cache = folder.path().join("spider-cache");
    std::fs::create_dir(&cache).unwrap();
    let archive = cache.join(format!("{}.jar", cache_key(&held)));
    std::fs::write(&archive, b"opaque legacy archive").unwrap();
    let cancel = CancellationToken::new();
    let request = host.call(&held, "homeVideo", json!({}), 5.0, &cancel);
    let control = async {
        server.wait_for_requests(1).await;
        assert_eq!(host.cache_info(&[held.clone()]).await.unwrap()["files"], 1);
        host.clear_cache(&[held.clone()], Some("missing-key"))
            .await
            .unwrap();
        assert!(archive.is_file());
        assert_eq!(
            host.clear_cache(&[held.clone()], None).await.unwrap()["files"],
            0
        );
        assert!(!archive.exists());
        server.release.add_permits(1);
    };
    let (result, ()) = tokio::join!(request, control);
    assert_eq!(result.unwrap()["list"][0]["vod_id"], "4_fixture");
    assert_eq!(
        call(&host, &held, "destroy").await.unwrap()["destroyed"],
        true
    );
}

#[tokio::test]
async fn legacy_cache_is_read_only_and_clear_uses_complete_hash_filenames() {
    let folder = tempfile::tempdir().unwrap();
    let host = spider(folder.path());
    let first = site();
    let mut second = first.clone();
    second["key"] = json!("other");
    second["sourceId"] = json!("other");
    let cache = folder.path().join("spider-cache");
    std::fs::create_dir(&cache).unwrap();
    let key = cache_key(&first);
    let class = "a".repeat(32);
    let digest = "b".repeat(64);
    let collision = "c".repeat(64);
    let transaction = uuid::Uuid::new_v4();
    let names = [
        format!("{key}.jar"),
        format!("{key}.raw.zip"),
        format!("{key}.ext.txt"),
        format!("{key}.{transaction}.partial.jar"),
        format!("{key}.{transaction}.ext.input"),
        format!("{key}.{class}.{digest}.jar"),
        format!("{key}.{class}.{digest}.{collision}.jar"),
    ];
    for name in &names {
        std::fs::write(cache.join(name), b"opaque").unwrap();
    }
    let other = format!("{}.jar", cache_key(&second));
    let near = format!("{key}extra.jar");
    for name in [&other, &near, "notes.txt"] {
        std::fs::write(cache.join(name), b"keep").unwrap();
    }
    let sites = [first, second];
    let before = host.cache_info(&sites).await.unwrap();
    assert_eq!(before["legacyArchiveOnly"], true);
    assert_eq!(before["files"], 8);
    assert_eq!(before["sites"][0]["bytes"], 42);
    assert_eq!(
        before["sites"][0]["sha256"],
        format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(b"opaque"))
    );
    assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 10);
    for key in ["missing-key", "../outside", "C:\\outside"] {
        host.clear_cache(&sites, Some(key)).await.unwrap();
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 10);
    }
    let after = host.clear_cache(&sites, Some("native-host")).await.unwrap();
    assert_eq!(after["files"], 1);
    assert!(cache.join(&other).is_file());
    assert!(cache.join(&near).is_file());
    assert!(cache.join("notes.txt").is_file());
    host.clear_cache(&sites, None).await.unwrap();
    assert!(!cache.join(&other).exists());
    assert_eq!(std::fs::read(cache.join(&near)).unwrap(), b"keep");
    assert_eq!(std::fs::read(cache.join("notes.txt")).unwrap(), b"keep");
}

#[tokio::test]
async fn legacy_cache_never_replaces_a_file_at_the_cache_directory_path() {
    let folder = tempfile::tempdir().unwrap();
    let host = spider(folder.path());
    let cache = folder.path().join("spider-cache");
    std::fs::write(&cache, b"user-owned file").unwrap();
    assert!(host.cache_info(&[site()]).await.is_err());
    assert!(host.clear_cache(&[site()], None).await.is_err());
    assert_eq!(std::fs::read(&cache).unwrap(), b"user-owned file");
}

fn directory_link(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let result = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .creation_flags(0x08000000)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "junction fixture: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

#[tokio::test]
async fn legacy_cache_refuses_linked_roots_and_never_traverses_linked_entries() {
    let folder = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let host = spider(folder.path());
    let cache = folder.path().join("spider-cache");
    let filename = format!("{}.jar", cache_key(&site()));
    std::fs::write(outside.path().join(&filename), b"outside data").unwrap();
    directory_link(outside.path(), &cache);
    assert!(host.cache_info(&[site()]).await.is_err());
    assert!(host.clear_cache(&[site()], None).await.is_err());
    assert_eq!(
        std::fs::read(outside.path().join(&filename)).unwrap(),
        b"outside data"
    );
    #[cfg(windows)]
    std::fs::remove_dir(&cache).unwrap();
    #[cfg(unix)]
    std::fs::remove_file(&cache).unwrap();
    std::fs::create_dir(&cache).unwrap();
    let linked = cache.join(&filename);
    directory_link(outside.path(), &linked);
    assert_eq!(host.cache_info(&[site()]).await.unwrap()["files"], 0);
    host.clear_cache(&[site()], None).await.unwrap();
    assert!(linked.exists());
    assert_eq!(
        std::fs::read(outside.path().join(&filename)).unwrap(),
        b"outside data"
    );
}
