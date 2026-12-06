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
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct Call {
    method: Method,
    uri: String,
    headers: HeaderMap,
    body: String,
}
struct Fixture {
    base: String,
    calls: Arc<Mutex<Vec<Call>>>,
    responses: Arc<Mutex<HashMap<String, String>>>,
    spider: Spider,
    task: tokio::task::JoinHandle<()>,
    _folder: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
fn listing() -> &'static str {
    r#"<html><body>
<div class="list-group-item"><div class="row d-none"><span>20:00</span><b>主队 A</b><b>客队 B</b></div><div class="col-xs-1"><img src="/cover/one.jpg"></div><a class="btn btn-primary" href="/play/101">高清直播</a></div>
<div class="list-group-item"><div class="col-xs-1"></div><span>第二场直播</span><a class="btn btn-primary" href="/play/102">观看</a></div>
<div class="list-group-item"><div class="row d-none">未开赛</div></div>
</body></html>"#
}
fn links() -> Value {
    json!({"links":[
        {"name":"中文#线路$|一","url":"https://media.invalid/a.m3u8?sig=a%2Fb+keep&cash=$5#part"},
        {"name":"备用播放页","url":"https://player.invalid/live?url=opaque%2Fpath+keep"},
        {"name":"","url":"https://media.invalid/exact***text#end"}
    ]})
}
fn wrapped(value: &Value) -> String {
    json!({"data":format!("START:{}!!",STANDARD.encode(value.to_string()))}).to_string()
}
impl Fixture {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let responses = Arc::new(Mutex::new(HashMap::<String, String>::new()));
        let app = Router::new().fallback(any({
            let calls = calls.clone();
            let responses = responses.clone();
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let calls = calls.clone();
                let responses = responses.clone();
                async move {
                    calls.lock().unwrap().push(Call {
                        method,
                        uri: uri.to_string(),
                        headers,
                        body: String::from_utf8(body.to_vec()).unwrap(),
                    });
                    if uri.path().starts_with("/slow/") {
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        return listing().into_response();
                    }
                    if uri.path().starts_with("/large/") {
                        return "x".repeat(8 * 1024 * 1024 + 1).into_response();
                    }
                    if uri.path().starts_with("/redirect/") {
                        return (
                            StatusCode::FOUND,
                            [("Location", "https://never-probe.invalid/private")],
                        )
                            .into_response();
                    }
                    if let Some(response) = responses.lock().unwrap().get(uri.path()).cloned() {
                        return response.into_response();
                    }
                    if uri.path() == "/root/" || uri.path().starts_with("/root/match/") {
                        return listing().into_response();
                    }
                    if matches!(uri.path(), "/source/101" | "/source/102") {
                        return wrapped(&links()).into_response();
                    }
                    (StatusCode::NOT_FOUND, "unknown fixture").into_response()
                }
            }
        }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let spider = Spider::new(
            Arc::new(Store::open(folder.path()).unwrap()),
            Net::new().unwrap(),
        );
        Self {
            base,
            calls,
            responses,
            spider,
            task,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"kanqiu-fixture","spiderClass":"com.github.catvod.spider.Kanqiu","jar":"must-not-run-java.jar","ext":format!("{}/root/",self.base),"header":{"Cookie":"private-source-cookie","Authorization":"Bearer private-source"},"native":{"baseUrl":format!("{}/root/",self.base)}})
    }
    async fn call(&self, site: &Value, method: &str, params: Value) -> anyhow::Result<Value> {
        assert!(native_supported(site));
        self.spider
            .call(site, method, params, 5.0, &CancellationToken::new())
            .await
    }
    fn response(&self, path: &str, body: String) {
        self.responses.lock().unwrap().insert(path.into(), body);
    }
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
    async fn detail(&self) -> Value {
        self.call(
            &self.site(),
            "detail",
            json!({"ids":[format!("{}/source/101",self.base)]}),
        )
        .await
        .unwrap()
    }
}
fn episodes(detail: &Value) -> Vec<(String, String)> {
    detail["list"][0]["vod_play_url"]
        .as_str()
        .unwrap()
        .split('#')
        .map(|episode| {
            let (n, id) = episode.split_once('$').unwrap();
            (n.to_owned(), id.to_owned())
        })
        .collect()
}

#[tokio::test]
async fn kanqiu_home_preserves_every_installed_filter_and_adds_category_aliases() {
    let f = Fixture::new().await;
    let site = f.site();
    assert_eq!(
        f.call(&site, "init", json!({})).await.unwrap()["initialized"],
        true
    );
    let home = f.call(&site, "home", json!({"filter":true})).await.unwrap();
    assert_eq!(
        home["class"],
        json!([{"type_id":"","type_name":"全部直播"},{"type_id":"4","type_name":"篮球直播"},{"type_id":"23","type_name":"足球直播"},{"type_id":"21","type_name":"其他直播"}])
    );
    for (legacy, alias, count) in [("1", "4", 4), ("8", "23", 15), ("29", "21", 6)] {
        assert_eq!(home["filters"][legacy], home["filters"][alias]);
        assert_eq!(home["filters"][legacy][0]["key"], "cateId");
        assert_eq!(
            home["filters"][legacy][0]["value"]
                .as_array()
                .unwrap()
                .len(),
            count
        );
    }
    assert_eq!(
        home["filters"]["8"][0]["value"][13],
        json!({"n":"欧协联","v":"28"})
    );
    assert_eq!(
        home["filters"]["29"][0]["value"][5],
        json!({"n":"CCTV5","v":"18"})
    );
    assert_eq!(
        home,
        f.call(&site, "home", json!({"filter":false}))
            .await
            .unwrap()
    );
    for method in ["homeVideo", "search", "action", "live"] {
        assert!(
            f.call(&site, method, json!({}))
                .await
                .unwrap_err()
                .to_string()
                .contains("不支持")
        );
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
async fn kanqiu_reads_all_html_matches_and_routes_cateid_filters() {
    let f = Fixture::new().await;
    let site = f.site();
    let category = f
        .call(&site, "category", json!({"tid":"","pg":1}))
        .await
        .unwrap();
    assert_eq!(category["list"].as_array().unwrap().len(), 3);
    assert_eq!(category["page"], 1);
    assert_eq!(category["pagecount"], 1);
    assert_eq!(category["total"], 3);
    assert_eq!(category["list"][0]["vod_name"], "20:00 主队 A 客队 B");
    assert_eq!(
        category["list"][0]["vod_id"],
        format!("{}/source/101", f.base)
    );
    assert_eq!(
        category["list"][0]["vod_pic"],
        format!("{}/cover/one.jpg", f.base)
    );
    assert_eq!(category["list"][0]["vod_remarks"], "高清直播");
    assert!(
        category["list"][1]["vod_name"]
            .as_str()
            .unwrap()
            .contains("第二场直播")
    );
    assert_eq!(
        category["list"][1]["vod_pic"],
        "https://pic.imgdb.cn/item/657673d6c458853aeff94ab9.jpg"
    );
    assert_eq!(category["list"][2]["vod_id"], format!("{}/root/", f.base));
    f.call(
        &site,
        "category",
        json!({"tid":"4","extend":{"cateId":"2"}}),
    )
    .await
    .unwrap();
    f.call(&site, "category", json!({"tid":"23"}))
        .await
        .unwrap();
    f.call(&site, "category", json!({"tid":"4","extend":{"cateId":""}}))
        .await
        .unwrap();
    let calls = f.calls();
    assert_eq!(
        calls.iter().map(|c| c.uri.as_str()).collect::<Vec<_>>(),
        [
            "/root/",
            "/root/match/2/live",
            "/root/match/23/live",
            "/root/"
        ]
    );
    assert!(
        calls
            .iter()
            .all(|c| c.method == Method::GET && c.body.is_empty())
    );
    f.response("/root/", "<html><body>No matches</body></html>".into());
    assert_eq!(
        f.call(&site, "category", json!({"tid":""})).await.unwrap()["list"],
        json!([])
    );
}

#[tokio::test]
async fn kanqiu_decodes_every_wrapped_link_without_losing_signed_url_delimiters() {
    let f = Fixture::new().await;
    let detail = f.detail().await;
    assert_eq!(detail["list"][0]["vod_play_from"], "小米无敌");
    let episodes = episodes(&detail);
    assert_eq!(episodes.len(), 3);
    assert_eq!(episodes[0].0, "中文 线路  一");
    assert_eq!(episodes[2].0, "线路3");
    for ((_, id), link) in episodes.iter().zip(links()["links"].as_array().unwrap()) {
        let bytes = URL_SAFE_NO_PAD
            .decode(id.strip_prefix("kanqiu:").unwrap())
            .unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            link["url"].as_str().unwrap()
        );
        let played = f.call(&f.site(), "player", json!({"id":id})).await.unwrap();
        assert_eq!(played["url"], link["url"]);
        assert_eq!(played["parse"], 1);
        assert_eq!(played["playUrl"], "");
        assert_eq!(played["header"].as_object().unwrap().len(), 1);
    }
    assert_eq!(f.calls().len(), 1);
}

#[tokio::test]
async fn kanqiu_keeps_legacy_fragment_escaping_and_ext_overrides_without_remote_parsing() {
    let f = Fixture::new().await;
    let mut site = f.site();
    site.as_object_mut().unwrap().remove("native");
    let category = f.call(&site, "category", json!({"tid":""})).await.unwrap();
    assert_eq!(category["list"].as_array().unwrap().len(), 3);
    let before = f.calls().len();
    let played = f
        .call(
            &site,
            "player",
            json!({"id":"https://player.invalid/live?sig=a%2Fb+keep***part"}),
        )
        .await
        .unwrap();
    assert_eq!(
        played["url"],
        "https://player.invalid/live?sig=a%2Fb+keep#part"
    );
    assert_eq!(played["parse"], 1);
    assert!(!played.to_string().contains("private"));
    assert_eq!(f.calls().len(), before);
    let err = f
        .call(&site, "detail", json!({"ids":[format!("{}/root/",f.base)]}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("尚未开始"));
    assert_eq!(f.calls().len(), before);
    assert_eq!(f.calls()[0].headers["cookie"], "private-source-cookie");
    assert_eq!(
        f.calls()[0].headers["authorization"],
        "Bearer private-source"
    );
    assert!(
        f.calls()[0].headers["user-agent"]
            .to_str()
            .unwrap()
            .contains("Chrome/117.0.0.0")
    );
}

#[tokio::test]
async fn kanqiu_accepts_android_base64_whitespace_and_absent_padding() {
    let f = Fixture::new().await;
    let encoded = STANDARD.encode(links().to_string());
    let encoded = encoded.trim_end_matches('=');
    let spaced = encoded
        .as_bytes()
        .chunks(13)
        .map(|b| String::from_utf8(b.to_vec()).unwrap())
        .collect::<Vec<_>>()
        .join(" ");
    f.response(
        "/source/101",
        json!({"data":format!("PREFIX{spaced}!!")}).to_string(),
    );
    assert_eq!(episodes(&f.detail().await).len(), 3);
}

#[tokio::test]
async fn kanqiu_rejects_invalid_inputs_foreign_api_targets_and_secret_leakage() {
    let f = Fixture::new().await;
    let site = f.site();
    for (method, params) in [
        ("category", json!({})),
        ("category", json!({"tid":"../private"})),
        ("category", json!({"tid":"4","pg":2})),
        ("category", json!({"tid":"4","pg":0})),
        ("category", json!({"tid":"4","extend":[]})),
        (
            "category",
            json!({"tid":"4","extend":{"cateId":"../private"}}),
        ),
        ("detail", json!({"ids":[]})),
        ("detail", json!({"ids":["https://foreign.invalid/private"]})),
        (
            "detail",
            json!({"ids":[format!("{}/source/101#private",f.base)]}),
        ),
        ("player", json!({"id":"file:///private"})),
        (
            "player",
            json!({"id":"https://user:private@media.invalid/"}),
        ),
        ("player", json!({"id":"kanqiu:!private"})),
        ("player", json!({"id":"kanqiu:_w"})),
        ("player", json!({"id":"x".repeat(128*1024+1)})),
        ("player", json!({"id":null})),
    ] {
        let err = f.call(&site, method, params).await.unwrap_err();
        assert!(!format!("{err:#}").contains("private"));
    }
    assert!(f.calls().is_empty());
    for ext in [
        json!({}),
        json!("file:///private"),
        json!("https://user:private@source.invalid/"),
        json!("https://source.invalid/?private"),
    ] {
        let mut site = site.clone();
        site.as_object_mut().unwrap().remove("native");
        site["ext"] = ext;
        let err = f.call(&site, "init", json!({})).await.unwrap_err();
        assert!(!format!("{err:#}").contains("private"));
    }
    f.response("/root/",r#"<div class="list-group-item"><a class="btn btn-primary" href="https://foreign.invalid/play/private">直播</a></div>"#.into());
    assert!(
        f.call(&site, "category", json!({"tid":""}))
            .await
            .unwrap_err()
            .to_string()
            .contains("越过源")
    );
    assert_eq!(f.calls().len(), 1);
}

#[tokio::test]
async fn kanqiu_reports_malformed_wrappers_offline_links_and_verification_pages() {
    let f = Fixture::new().await;
    let site = f.site();
    for response in [
        json!({}).to_string(),
        json!({"data":7}).to_string(),
        json!({"data":"short"}).to_string(),
        json!({"data":"PREFI💥not-base64!!"}).to_string(),
        json!({"data":"START:!private!!"}).to_string(),
        json!({"data":format!("START:{}!!",STANDARD.encode("not JSON"))}).to_string(),
        wrapped(&json!({})),
        wrapped(&json!({"links":[]})),
        wrapped(&json!({"links":[{"name":"one"}]})),
        wrapped(&json!({"links":[{"url":"javascript:private"}]})),
        wrapped(&json!({"links":[{"url":"https://media.invalid/","name":"x".repeat(1025)}]})),
    ] {
        f.response("/source/101", response);
        let err = f
            .call(
                &site,
                "detail",
                json!({"ids":[format!("{}/source/101",f.base)]}),
            )
            .await
            .unwrap_err();
        assert!(!format!("{err:#}").contains("private"));
    }
    f.response(
        "/root/",
        "<html><title>Just a moment...</title><form id='challenge-form'></form></html>".into(),
    );
    assert!(
        f.call(&site, "category", json!({"tid":""}))
            .await
            .unwrap_err()
            .to_string()
            .contains("验证页面")
    );
}

#[tokio::test]
async fn kanqiu_enforces_response_decode_list_and_line_budgets() {
    let f = Fixture::new().await;
    let site = f.site();
    for (prefix, expected) in [("large", "8MB"), ("redirect", "跨域")] {
        let mut site = site.clone();
        site["native"]["baseUrl"] = json!(format!("{}/{prefix}/", f.base));
        let err = f
            .call(&site, "category", json!({"tid":""}))
            .await
            .unwrap_err();
        let diagnostic = format!("{err:#}");
        assert!(diagnostic.contains(expected), "{diagnostic}");
        assert!(!diagnostic.contains("private"));
    }
    let item = r#"<div class="list-group-item"><div class="row d-none">比赛</div><a class="btn btn-primary" href="/play/101">直播</a></div>"#;
    f.response("/root/", item.repeat(2049));
    assert!(
        f.call(&site, "category", json!({"tid":""}))
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
    f.response(
        "/source/101",
        wrapped(
            &json!({"links":vec![json!({"name":"one","url":"https://media.invalid/live"});2049]}),
        ),
    );
    assert!(
        f.call(
            &site,
            "detail",
            json!({"ids":[format!("{}/source/101",f.base)]})
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("预算")
    );
    f.response(
        "/source/101",
        json!({"data":format!("START:{}!!",STANDARD.encode(vec![b'x';4*1024*1024+1]))}).to_string(),
    );
    assert!(
        f.call(
            &site,
            "detail",
            json!({"ids":[format!("{}/source/101",f.base)]})
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("大小上限")
    );
}

#[tokio::test]
async fn kanqiu_cancellation_timeout_and_destroy_abort_pending_requests() {
    let f = Fixture::new().await;
    let mut site = f.site();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = f
        .spider
        .call(&site, "home", json!({}), 5.0, &cancel)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("取消"));
    assert!(f.calls().is_empty());
    site["native"]["baseUrl"] = json!(format!("{}/slow/", f.base));
    let cancel = CancellationToken::new();
    let pending = f
        .spider
        .call(&site, "category", json!({"tid":""}), 5.0, &cancel);
    let stop = async {
        let deadline = Instant::now() + Duration::from_secs(1);
        while f.calls().is_empty() {
            assert!(Instant::now() < deadline);
            tokio::task::yield_now().await;
        }
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(pending, stop);
    assert!(result.unwrap_err().to_string().contains("取消"));
    let started = Instant::now();
    let err = f
        .spider
        .call(
            &site,
            "category",
            json!({"tid":""}),
            1.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    let diagnostic = format!("{err:#}");
    assert!(
        diagnostic.contains("超时") || diagnostic.contains("operation timed out"),
        "{diagnostic}"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    let prior = f.calls().len();
    let pending = f.call(&site, "category", json!({"tid":""}));
    let destroy = async {
        let deadline = Instant::now() + Duration::from_secs(1);
        while f.calls().len() == prior {
            assert!(Instant::now() < deadline);
            tokio::task::yield_now().await;
        }
        f.call(&site, "destroy", json!({})).await.unwrap()
    };
    let (result, destroyed) = tokio::join!(pending, destroy);
    assert!(result.unwrap_err().to_string().contains("销毁"));
    assert_eq!(destroyed["destroyed"], true);
}

#[test]
fn kanqiu_registers_only_the_exact_installed_class() {
    let site = json!({"spiderClass":"com.github.catvod.spider.Kanqiu"});
    assert!(native_supported(&site));
    let manifest = native_manifest(&site).unwrap();
    assert_eq!(manifest["id"], "kanqiu");
    assert_eq!(manifest["fixture"], "spider-kanqiu-contract-v1");
    assert_eq!(manifest["protocol"], "kanqiu-html-wrapped-base64-v1");
    assert_eq!(manifest["liveVerified"], false);
    assert_eq!(
        manifest["capabilities"],
        json!(["init", "home", "category", "detail", "player", "destroy"])
    );
    for class in [
        "com.github.catvod.spider.KanQiu",
        "com.github.catvod.spider.KanqiuLive",
        "com.github.catvod.spider.KanQiu88",
    ] {
        assert!(!native_supported(&json!({"spiderClass":class})));
    }
}
