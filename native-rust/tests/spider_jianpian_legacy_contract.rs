use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use crayon_core::{
    http::Net,
    spider::{Spider, native_manifest, native_supported},
    storage::Store,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const CLASS: &str = "com.github.catvod.spider.JianPian";
const MEDIA: &str = "https://media.invalid/a$part.mp4?sig=a%2Fb+raw&x=1#fragment";
const FTP: &str = "ftp://peer.invalid/hash/影片.mkv?key=a%2Fb+raw";
const PICTURE: &str = "https://image.invalid/poster.jpg";

#[derive(Clone)]
struct Call {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Vec<u8>,
}
impl Call {
    fn query(&self) -> HashMap<String, String> {
        url::form_urlencoded::parse(self.uri.query().unwrap_or_default().as_bytes())
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect()
    }
    fn assert_api_headers(&self) {
        assert_eq!(self.method, Method::GET);
        assert!(self.body.is_empty());
        assert_eq!(self.headers["user-agent"], "jianpian-android/365");
        // Public protocol material from the package, never subscription headers.
        let auth = self.headers["jpauth"].to_str().unwrap();
        assert_eq!(auth.len(), 44);
        assert_eq!(
            format!("{:x}", Sha256::digest(auth.as_bytes())),
            "cc2d1538cc71bc5932ae01c683236c0020dfcf0ea8ecc4cfe7952db8cdf1a963"
        );
        for name in ["authorization", "cookie", "x-private", "origin", "referer"] {
            assert!(!self.headers.contains_key(name), "{name}");
        }
    }
}

struct Fixture {
    base: String,
    calls: Arc<Mutex<Vec<Call>>>,
    started: Arc<Notify>,
    redirect: Arc<Mutex<String>>,
    task: tokio::task::JoinHandle<()>,
    spider: Arc<Spider>,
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
        let calls = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::new(Notify::new());
        let redirect = Arc::new(Mutex::new("https://other.invalid/".to_owned()));
        let app = Router::new().fallback(any({
            let calls = calls.clone();
            let started = started.clone();
            let redirect = redirect.clone();
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let calls = calls.clone();
                let started = started.clone();
                let redirect = redirect.clone();
                async move {
                    let call = Call { method, uri, headers, body: body.to_vec() };
                    let path = call.uri.path().to_owned();
                    calls.lock().unwrap().push(call);
                    if path.starts_with("/slow") {
                        started.notify_one();
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                    if path.starts_with("/status/") {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    if path.starts_with("/redirect/") {
                        let target = redirect.lock().unwrap().clone();
                        return (StatusCode::FOUND, [("location", target)]).into_response();
                    }
                    if path.starts_with("/bad_json/") { return "not-json".into_response(); }
                    if path.ends_with("/select") {
                        return ([("content-type", "application/octet-stream")], p2s_response()).into_response();
                    }
                    let card = json!({"id":17,"title":"片名$$$原样","path":PICTURE,"thumbnail":PICTURE,"episodes_count":"","playlist":{"title":"更新至3集"},"mask":"9.2分"});
                    if path.ends_with("/api/crumb/list") {
                        let rows = if path.starts_with("/bad_card/") { json!([null]) }
                            else if path.starts_with("/many/") { json!(vec![card;20_001]) }
                            else { json!([card]) };
                        return axum::Json(json!({"data":rows})).into_response();
                    }
                    if path.ends_with("/api/tag/hand") {
                        return axum::Json(json!({"data":[{"video":[card]},{"video":[{"id":999}]}]})).into_response();
                    }
                    if path.ends_with("/api/video/search") {
                        return axum::Json(json!({"data":[card]})).into_response();
                    }
                    if path.ends_with("/api/node/detail") {
                        let online = if path.starts_with("/single/") { json!([{"title":"仅一集","url":MEDIA}]) }
                            else { json!([{"title":"第#1$集","url":MEDIA},{"title":"第2集","url":"https://v.qq.com/x/cover/official.html"},{"title":"空地址","url":""}]) };
                        return axum::Json(json!({"data":{"year":{"title":"2026"},"area":{"title":"中国大陆"},"actors":[{"name":"演员甲"},{"name":"演员乙"}],"description":"<p>真实字段</p>","m3u8_downlist":[{"title":"第1集","url":FTP},{"title":"空","url":""}],"new_m3u8_list":online}})).into_response();
                    }
                    StatusCode::NOT_FOUND.into_response()
                }
            }
        }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        let spider = Arc::new(Spider::new(store, Net::new().unwrap()));
        Self {
            base,
            calls,
            started,
            redirect,
            task,
            spider,
            _folder: folder,
        }
    }
    fn site(&self, mode: &str) -> Value {
        json!({"key":format!("legacy-{mode}"),"spiderClass":CLASS,"jar":"must-not-download.jar","native":{"baseUrl":format!("{}/{mode}/",self.base),"p2sBaseUrl":format!("{}/p2s/",self.base)},"header":{"Authorization":"fixture-private","Cookie":"fixture-private","X-Private":"fixture-private","User-Agent":"wrong","JPAUTH":"wrong","Referer":"https://other.invalid"}})
    }
    async fn call(&self, mode: &str, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(
                &self.site(mode),
                method,
                params,
                5.0,
                &CancellationToken::new(),
            )
            .await
    }
    fn last(&self) -> Call {
        self.calls.lock().unwrap().last().unwrap().clone()
    }
}

fn play_id(line: &str) -> &str {
    line.split_once('$').unwrap().1
}
fn crc(bytes: &[u8]) -> u32 {
    let order = [8, 3, 2, 0, 1, 6, 4, 5, 9, 7];
    let samples = (0..(bytes.len() / 10).min(10)).map(|i| bytes[10 * i + order[i]]);
    let mut crc = u32::MAX;
    for byte in samples.chain(bytes.iter().copied()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0_u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}
fn p2s_response() -> Vec<u8> {
    fn text(raw: &str) -> Vec<u8> {
        let mut out = (raw.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(raw.as_bytes());
        out
    }
    fn map(entries: &[(u8, u8, Vec<u8>)]) -> Vec<u8> {
        let mut out = (entries.len() as u32).to_be_bytes().to_vec();
        for (name, kind, bytes) in entries {
            out.extend_from_slice(&[*name, b':', *kind]);
            out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        }
        for (_, _, bytes) in entries {
            out.extend_from_slice(bytes);
        }
        out
    }
    let mirror = map(&[(b'I', 2, text("https://media.invalid/p2p.mkv"))]);
    let mut mirrors = 1_u32.to_be_bytes().to_vec();
    mirrors.extend_from_slice(&(mirror.len() as u32).to_be_bytes());
    mirrors.extend(mirror);
    let mut body = 1_u32.to_be_bytes().to_vec();
    body.extend(map(&[
        (b'C', 8, mirrors),
        (b'Z', 2, 4096_u64.to_le_bytes().to_vec()),
    ]));
    let checksum = crc(&body);
    let mut out = vec![0; 44];
    out[..4].copy_from_slice(&0x4834_2316_u32.to_le_bytes());
    out[8..12].copy_from_slice(&(body.len() as u32).to_be_bytes());
    out[12..16].copy_from_slice(&checksum.to_be_bytes());
    out.extend(
        body.iter()
            .enumerate()
            .map(|(index, byte)| byte ^ (((checksum % 331) + 1) as u8).wrapping_add(index as u8)),
    );
    out
}

fn p2s_query(bytes: &[u8]) -> String {
    assert!(bytes.len() >= 59);
    assert_eq!(&bytes[..8], &[0x16, 0x23, 0x34, 0x48, 0, 0, 0, 0]);
    let checksum = u32::from_be_bytes(bytes[12..16].try_into().unwrap());
    let plain = bytes[44..]
        .iter()
        .enumerate()
        .map(|(index, byte)| byte ^ (((checksum % 331) + 1) as u8).wrapping_add(index as u8))
        .collect::<Vec<_>>();
    assert_eq!(crc(&plain), checksum);
    let length = u32::from_le_bytes(plain[2..6].try_into().unwrap()) as usize;
    assert_eq!(plain.len(), length + 15);
    assert!(plain[6 + length..].iter().all(|byte| *byte == 0));
    String::from_utf8(plain[6..6 + length].to_vec()).unwrap()
}

#[tokio::test]
async fn exact_legacy_class_has_its_own_manifest_and_static_home() {
    let f = Fixture::new().await;
    assert!(native_supported(&f.site("ok")));
    let legacy = native_manifest(&f.site("ok")).unwrap();
    let current =
        native_manifest(&json!({"spiderClass":"com.github.catvod.spider.Jianpian"})).unwrap();
    assert_eq!(legacy["id"], "jianpian-legacy");
    assert_eq!(legacy["protocol"], "jianpian-legacy-v365-crumb-xg-v1");
    assert_ne!(legacy["id"], current["id"]);
    assert!(
        legacy["domains"]
            .as_array()
            .unwrap()
            .contains(&json!("api2.rinhome.com"))
    );
    for class in [
        "com.github.catvod.spider.jianpian",
        "com.github.catvod.spider.JIANPIAN",
    ] {
        assert!(!native_supported(&json!({"spiderClass":class})));
    }
    let home = f.call("ok", "home", json!({"filter":true})).await.unwrap();
    assert_eq!(
        home["class"],
        json!([
        {"type_id":"0","type_name":"全部"},{"type_id":"1","type_name":"电影"},
        {"type_id":"2","type_name":"电视剧"},{"type_id":"3","type_name":"动漫"},{"type_id":"4","type_name":"综艺"}])
    );
    assert_eq!(home["filters"], json!({}));
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn legacy_catalogue_search_and_detail_follow_the_installed_wire_protocol() {
    let f = Fixture::new().await;
    let category=f.call("ok","category",json!({"tid":"2","pg":"003","filter":true,"extend":{"cateId":"4","area":"美国","sort":"time"}})).await.unwrap();
    let call = f.last();
    call.assert_api_headers();
    assert_eq!(call.uri.path(), "/ok/api/crumb/list");
    assert_eq!(
        call.query(),
        HashMap::from([
            ("area".into(), "0".into()),
            ("code".into(), "unknown66e77c26fa3b1b31".into()),
            ("category_id".into(), "4".into()),
            ("year".into(), "0".into()),
            ("limit".into(), "24".into()),
            ("channel".into(), "wandoujia".into()),
            ("page".into(), "003".into()),
            ("sort".into(), "hot".into()),
            ("type".into(), "0".into())
        ])
    );
    assert_eq!(category["page"], "003");
    assert_eq!(category["pagecount"], i32::MAX);
    assert_eq!(category["total"], i32::MAX);
    assert_eq!(category["limit"], 1);
    assert_eq!(category["list"][0]["vod_remarks"], "更新至3集");
    let picture = category["list"][0]["vod_pic"].as_str().unwrap();
    let (address, headers) = picture.split_once("@Headers=").unwrap();
    assert_eq!(address, PICTURE);
    assert_eq!(
        serde_json::from_str::<Value>(headers).unwrap(),
        json!({"User-Agent":"jianpian-version365","Referer":"www.jianpianapp.com"})
    );
    assert!(!picture.contains("JPAUTH"));
    let detail = f
        .call(
            "ok",
            "detail",
            json!({"ids":[category["list"][0]["vod_id"]]}),
        )
        .await
        .unwrap();
    assert_eq!(
        f.last().query(),
        HashMap::from([
            ("channel".into(), "wandoujia".into()),
            ("id".into(), "17".into())
        ])
    );
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_name"], "片名$$$原样");
    assert_eq!(vod["vod_year"], "2026");
    assert_eq!(vod["vod_area"], "中国大陆");
    assert_eq!(vod["vod_actor"], "[演员甲, 演员乙]");
    assert_eq!(vod["vod_play_from"], "边下边播超清版$$$在线点播普清版");
    let groups = vod["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .collect::<Vec<_>>();
    let online = groups[1].split('#').collect::<Vec<_>>();
    assert_eq!(online.len(), 2);
    let player = f
        .call("ok", "player", json!({"id":play_id(online[0])}))
        .await
        .unwrap();
    assert_eq!(player["url"], MEDIA);
    assert_eq!(player["parse"], 0);
    assert!(player["header"].is_null());
    let error = f
        .call("ok", "player", json!({"id":play_id(online[1])}))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("官方站解析尚未迁移"));
    let home = f.call("ok", "homeVideo", json!({})).await.unwrap();
    assert_eq!(home["list"].as_array().unwrap().len(), 1);
    assert_eq!(
        f.last().query(),
        HashMap::from([
            ("code".into(), "unknown66e77c26fa3b1b31".into()),
            ("channel".into(), "wandoujia".into())
        ])
    );
    let search = f
        .call("ok", "search", json!({"key":"空 格&+中文","pg":1}))
        .await
        .unwrap();
    assert_eq!(search["list"][0]["vod_remarks"], "9.2分");
    assert_eq!(
        f.last().query(),
        HashMap::from([
            ("page".into(), "1".into()),
            ("key".into(), "空 格&+中文".into())
        ])
    );
    assert!(
        f.call("ok", "search", json!({"key":"词","pg":2}))
            .await
            .is_err()
    );
    for call in f.calls.lock().unwrap().iter() {
        call.assert_api_headers();
    }
}

#[tokio::test]
async fn legacy_single_online_episode_keeps_the_dex_length_gate() {
    let f = Fixture::new().await;
    let id = format!(
        "jianpian-legacy:{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&["17", "片", PICTURE]).unwrap())
    );
    let detail = f
        .call("single", "detail", json!({"ids":[id]}))
        .await
        .unwrap();
    assert_eq!(detail["list"][0]["vod_play_from"], "边下边播超清版");
}

#[tokio::test]
async fn legacy_official_sites_are_explicitly_unmigrated_without_remote_fallback() {
    let f = Fixture::new().await;
    for host in [
        "iqiyi.com",
        "v.qq.com",
        "youku.com",
        "le.com",
        "tudou.com",
        "mgtv.com",
        "sohu.com",
        "acfun.cn",
        "bilibili.com",
        "baofeng.com",
        "pptv.com",
        "www.miguvideo.com",
        "www.ixigua.com",
        "vip.1905.com",
        "www.fun.tv",
        "m.fun.tv",
    ] {
        let error = f
            .call(
                "ok",
                "player",
                json!({"id":format!("https://{host}/v_fixture.html")}),
            )
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("官方站解析尚未迁移"),
            "{host}: {error:#}"
        );
    }
    let address = "https://v.qq.com.attacker.invalid/direct.mp4?next=iqiyi.com/v_x";
    assert_eq!(
        f.call("ok", "player", json!({"id":address})).await.unwrap()["url"],
        address
    );
    for raw in [
        "file:///C:/fixture.mp4",
        "javascript:alert(1)",
        "data:video/mp4;base64,AA",
        "https://name:password@media.invalid/a.mp4",
        "jianpian-play:YWJj",
        "tvbox-xg:https://media.invalid/a.mp4",
    ] {
        assert!(f.call("ok", "player", json!({"id":raw})).await.is_err());
    }
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn legacy_transport_uses_real_per_instance_registration_and_no_api_credentials() {
    let f = Fixture::new().await;
    let forged = json!({"kind":"xg","id":uuid::Uuid::new_v4().to_string()});
    assert!(
        f.call("ok", "media", json!({"target":forged}))
            .await
            .is_err()
    );
    let payload = f
        .call("ok", "player", json!({"id":format!("tvbox-xg:{FTP}")}))
        .await
        .unwrap();
    assert_eq!(payload["parse"], 0);
    assert_eq!(payload["url"], "");
    let target = payload["jianpianMedia"].clone();
    assert_eq!(target["kind"], "xg");
    assert!(uuid::Uuid::parse_str(target["id"].as_str().unwrap()).is_ok());
    let call = f.last();
    assert_eq!(call.method, Method::POST);
    assert_eq!(p2s_query(&call.body), FTP);
    for name in ["jpauth", "authorization", "cookie", "x-private", "referer"] {
        assert!(!call.headers.contains_key(name));
    }
    let media = f
        .call("ok", "media", json!({"target":target}))
        .await
        .unwrap();
    assert_eq!(media["url"], "https://media.invalid/p2p.mkv");
    assert_eq!(media["size"], 4096);
    assert_eq!(media["header"], json!({"Accept-Encoding":"identity"}));
    assert!(
        f.call("other", "media", json!({"target":target}))
            .await
            .is_err()
    );
    let mut other_class = f.site("ok");
    other_class["spiderClass"] = json!("com.github.catvod.spider.Jianpian");
    let other_payload = f
        .spider
        .call(
            &other_class,
            "player",
            json!({"id":format!("tvbox-xg:{FTP}")}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_ne!(other_payload["jianpianMedia"], target);
    assert!(
        f.call(
            "ok",
            "media",
            json!({"target":other_payload["jianpianMedia"]})
        )
        .await
        .is_err()
    );
    assert!(
        f.spider
            .call(
                &other_class,
                "media",
                json!({"target":target}),
                5.0,
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    f.call("ok", "destroy", json!({})).await.unwrap();
    assert!(
        f.call("ok", "media", json!({"target":target}))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn legacy_api_cross_origin_redirect_stops_before_any_credentials_leave() {
    let f = Fixture::new().await;
    let other = Fixture::new().await;
    *f.redirect.lock().unwrap() = format!("{}/capture", other.base);
    let error = f
        .call("redirect", "category", json!({"tid":"2"}))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("跨域重定向"));
    f.last().assert_api_headers();
    assert!(other.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn legacy_errors_validation_and_cancellation_fail_closed() {
    let f = Fixture::new().await;
    for mode in ["status", "bad_json", "bad_card", "many", "redirect"] {
        assert!(
            f.call(mode, "category", json!({"tid":"2"})).await.is_err(),
            "{mode}"
        );
    }
    for ext in [
        json!({}),
        json!(12),
        json!("file:///C:/source"),
        json!("https://name:password@api.invalid"),
        json!("https://api.invalid/?x=1"),
    ] {
        let mut site = f.site("ok");
        site["native"].as_object_mut().unwrap().remove("baseUrl");
        site["ext"] = ext;
        assert!(
            f.spider
                .call(&site, "init", json!({}), 5.0, &CancellationToken::new())
                .await
                .is_err()
        );
    }
    let before = f.calls.lock().unwrap().len();
    for params in [
        json!({"tid":"2","pg":0}),
        json!({"tid":"2","extend":[]}),
        json!({"tid":"2","filter":true,"extend":{"cateId":"4&channel=other"}}),
    ] {
        assert!(f.call("ok", "category", params).await.is_err());
    }
    assert_eq!(f.calls.lock().unwrap().len(), before);
    let cancel = CancellationToken::new();
    let pending = tokio::spawn({
        let spider = f.spider.clone();
        let site = f.site("slow");
        let cancel = cancel.clone();
        async move {
            spider
                .call(&site, "category", json!({"tid":"2"}), 30.0, &cancel)
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(2), f.started.notified())
        .await
        .unwrap();
    cancel.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), pending)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(format!("{error:#}").contains("取消"));
    let pending = tokio::spawn({
        let spider = f.spider.clone();
        let site = f.site("slow-destroy");
        async move {
            spider
                .call(
                    &site,
                    "category",
                    json!({"tid":"2"}),
                    30.0,
                    &CancellationToken::new(),
                )
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(2), f.started.notified())
        .await
        .unwrap();
    f.call("slow-destroy", "destroy", json!({})).await.unwrap();
    let error = tokio::time::timeout(Duration::from_secs(2), pending)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(format!("{error:#}").contains("销毁"));
}
