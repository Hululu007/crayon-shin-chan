use axum::{
    Router,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use crayon_core::{
    http::Net,
    spider::{Spider, native_manifest},
    storage::Store,
};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

const SIGN_KEY: &str = "cb808529bae6b6be45ecfab29a4889bc";
const MEDIA: &str = "https://media.invalid/master.m3u8?sig=a%2Fb+raw&x=1";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/117.0.0.0 Safari/537.36";

#[derive(Clone)]
struct Call {
    method: Method,
    uri: String,
    headers: HeaderMap,
}
impl Call {
    fn query(&self) -> HashMap<String, String> {
        url::Url::parse(&format!("http://fixture.invalid{}", self.uri))
            .unwrap()
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect()
    }
    fn path(&self) -> &str {
        self.uri.split('?').next().unwrap()
    }
    fn assert_signature(&self, fields: &str) {
        assert_eq!(self.method, Method::GET);
        assert_eq!(self.headers["deviceid"], "Deviceid");
        let timestamp = self.headers["t"].to_str().unwrap();
        let millis: u128 = timestamp.parse().unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();
        assert!(now.abs_diff(millis) < 60_000);
        let canonical = format!("{fields}key={SIGN_KEY}&t={timestamp}");
        let md5 = format!("{:x}", md5::compute(canonical.as_bytes()));
        let expected = format!("{:x}", Sha1::digest(md5.as_bytes()));
        assert_eq!(self.headers["sign"], expected);
        assert_eq!(self.headers["sign"].len(), 40);
        for key in ["authorization", "cookie", "x-private", "origin", "referer"] {
            assert!(!self.headers.contains_key(key));
        }
        assert!(!self.uri.contains(SIGN_KEY));
        assert!(!self.query().contains_key("t"));
        assert!(!self.query().contains_key("key"));
    }
}

struct Fixture {
    base: String,
    calls: Arc<Mutex<Vec<Call>>>,
    spider: Spider,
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
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new().fallback(any({
            let calls = calls.clone();
            let base = base.clone();
            move |method: Method, uri: Uri, headers: HeaderMap| {
                let calls = calls.clone();
                let base = base.clone();
                async move {
                    calls.lock().unwrap().push(Call {method,uri:uri.to_string(),headers});
                    let path = uri.path();
                    if path.contains("/slow/") { tokio::time::sleep(Duration::from_secs(3)).await; }
                    if path.contains("/redirect/") {
                        return (StatusCode::FOUND, [("location",format!("{}/private",base.replace("127.0.0.1","localhost")))]).into_response();
                    }
                    if path.contains("/bad_json/") { return "private-upstream-body".into_response(); }
                    if path.contains("/http_error/") { return (StatusCode::FORBIDDEN,"private-upstream-body").into_response(); }
                    if path.contains("/huge_response/") { return "x".repeat(8*1024*1024+1).into_response(); }
                    if path.contains("/missing/") { return axum::Json(json!({"unexpected":[]})).into_response(); }
                    let card=json!({"vodId":"video &?+","vodName":"  原名 + & 😀  ","vodPic":"https://cover.invalid/a?sig=a%2Fb+raw","vodVersion":"HD","vodRemarks":"全12集","vodClass":"剧情"});
                    let mut cards=vec![card.clone()];
                    if path.contains("/too_many/") { cards=vec![card.clone();20_001]; }
                    if path.contains("/bad_card/") { cards=vec![Value::Null]; }
                    if path.contains("/missing_field/") { cards=vec![json!({"vodId":1})]; }
                    if path.contains("/large_field/") { cards[0]["vodName"]=json!("x".repeat(8193)); }
                    if path.ends_with("/home/hotSearch") {
                        let data=if path.contains("/wrong_array/") {json!({})} else {json!(cards)};
                        return axum::Json(json!({"data":data})).into_response();
                    }
                    if path.ends_with("/video/list") { return axum::Json(json!({"data":{"list":cards,"total":99999}})).into_response(); }
                    if path.ends_with("/video/searchByWord") {
                        let mut skipped=card.clone(); skipped["vodId"]=json!("ethics"); skipped["vodClass"]=json!("伦理");
                        let mut retained=card.clone(); retained["vodId"]=json!(42); retained["vodClass"]=json!("伦理 ");
                        return axum::Json(json!({"data":{"result":{"list":[skipped,card,retained]}}})).into_response();
                    }
                    if path.ends_with("/video/detail") {
                        let mut detail=json!({"vodName":"  作品@#$ +😀  ","vodRemarks":"全12集","vodPic":"https://cover.invalid/detail.jpg","vodArea":"中国大陆","vodYear":2026,"vodClass":"剧情","vodActor":"演员甲,演员乙","vodDirector":"导演","vodBlurb":"<p>梗概优先</p>","vodContent":"备用简介","episodeList":[{"name":"第12集","nid":"ep&12"},{"name":"第2集","nid":2}]});
                        if path.contains("/content_only/") { detail.as_object_mut().unwrap().remove("vodBlurb"); }
                        if path.contains("/no_content/") { detail.as_object_mut().unwrap().remove("vodBlurb"); detail.as_object_mut().unwrap().remove("vodContent"); }
                        if path.contains("/empty_episodes/") { detail["episodeList"]=json!([]); }
                        if path.contains("/many_episodes/") { detail["episodeList"]=json!(vec![json!({"name":"集","nid":1});20_001]); }
                        if path.contains("/bad_episode/") { detail["episodeList"]=json!([{"name":"缺nid"}]); }
                        return axum::Json(json!({"data":detail})).into_response();
                    }
                    if path.ends_with("/episode/url") {
                        let list=if path.contains("/empty_player/") {json!([])} else if path.contains("/unsafe_player/") {json!([{"url":"file:///private-upstream-body"}])} else {json!([{"url":MEDIA},{"url":"https://unused.invalid/second.mp4"}])};
                        return axum::Json(json!({"data":{"list":list}})).into_response();
                    }
                    StatusCode::NOT_FOUND.into_response()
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
            spider,
            task,
            _folder: folder,
        }
    }
    fn site(&self, mode: &str) -> Value {
        json!({"key":format!("jpys-{mode}"),"spiderClass":"com.github.catvod.spider.Jpys","jar":"must-not-download.jar","ext":"https://ext.invalid/","native":{"baseUrl":format!("{}/{mode}/",self.base)},"header":{"Authorization":"fixture-private","Cookie":"fixture-private","X-Private":"fixture-private","Origin":"https://attacker.invalid","Referer":"https://attacker.invalid","sign":"wrong","T":"wrong","Deviceid":"wrong"}})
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

#[tokio::test]
async fn jpys_manifest_and_lifecycle_match_exact_installed_class() {
    let f = Fixture::new().await;
    let manifest = native_manifest(&f.site("good")).expect("exact Jpys class must be registered");
    assert_eq!(manifest["id"], "jpys");
    assert_eq!(manifest["protocol"], "jpys-mw-movie-md5-sha1-v1");
    assert_eq!(manifest["fixture"], "spider-jpys-contract-v1");
    assert_eq!(manifest["liveVerified"], false);
    assert_eq!(
        manifest["capabilities"],
        json!([
            "init", "home", "category", "search", "detail", "player", "destroy"
        ])
    );
    assert_eq!(
        f.call("good", "init", json!({})).await.unwrap()["initialized"],
        true
    );
    assert!(f.call("good", "homeVideo", json!({})).await.is_err());
    f.call("good", "destroy", json!({})).await.unwrap();
    assert!(f.calls.lock().unwrap().is_empty());
    let mut alias = f.site("good");
    alias["spiderClass"] = json!("com.github.catvod.spider.JpysFake");
    assert!(native_manifest(&alias).is_none());
}

#[tokio::test]
async fn jpys_home_preserves_classes_filters_and_cards() {
    let f = Fixture::new().await;
    let home = f
        .call("good", "home", json!({"filter":false}))
        .await
        .unwrap();
    assert_eq!(
        home["class"],
        json!([{"type_id":"1","type_name":"电影"},{"type_id":"2","type_name":"电视剧"},{"type_id":"4","type_name":"动漫"},{"type_id":"3","type_name":"综艺"}])
    );
    assert_eq!(
        home["list"][0],
        json!({"vod_id":"video &?+","vod_name":"  原名 + & 😀  ","vod_pic":"https://cover.invalid/a?sig=a%2Fb+raw","vod_remarks":"HD"})
    );
    assert_eq!(home["parse"], 0);
    assert_eq!(home["jx"], 0);
    let filters = home["filters"].as_object().unwrap();
    assert_eq!(filters.len(), 4);
    // Independently decoded rfM.d JSON plus c/f.d's missing-year insertion.
    assert_eq!(
        format!(
            "{:x}",
            sha2::Sha256::digest(serde_json::to_vec(&home["filters"]).unwrap())
        ),
        "ab3abbd3506a97e1a62a76dd55b18dc9af87cf282eed8ed0558182ff09f0f2dd"
    );
    let mut option_count = 0;
    for (tid, last) in [("1", "2010"), ("2", "2014"), ("3", "更早"), ("4", "2014")] {
        let groups = filters[tid].as_array().unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0]["name"], "地区");
        assert_eq!(groups[0]["key"], "area");
        assert_eq!(groups[1]["name"], "年份");
        assert_eq!(groups[1]["key"], "year");
        let years = groups[1]["value"].as_array().unwrap();
        assert_eq!(
            &years[..4],
            &[
                json!({"n":"全部","v":""}),
                json!({"n":"2027","v":"2027"}),
                json!({"n":"2026","v":"2026"}),
                json!({"n":"2025","v":"2025"})
            ]
        );
        assert_eq!(years.last().unwrap()["v"], last);
        option_count += groups
            .iter()
            .map(|g| g["value"].as_array().unwrap().len())
            .sum::<usize>();
    }
    assert_eq!(option_count, 94);
    assert_eq!(
        filters["4"][0]["value"],
        json!([{"n":"全部","v":""},{"n":"中国大陆","v":"中国大陆"},{"n":"美国","v":"美国"},{"n":"日本","v":"日本"},{"n":"其他","v":"其他"}])
    );
    let call = f.last();
    assert!(
        call.path()
            .ends_with("/api/mw-movie/anonymous/home/hotSearch")
    );
    assert!(call.query().is_empty());
    call.assert_signature("");
}

#[tokio::test]
async fn jpys_category_signs_raw_fields_and_encodes_query_without_using_by() {
    let f = Fixture::new().await;
    let result=f.call("good","category",json!({"tid":"2&x=1","pg":"003","extend":{"area":"中 国&x=2+","year":"2026?x=3","by":"ignored"}})).await.unwrap();
    assert_eq!(result.as_object().unwrap().len(), 3);
    assert_eq!(result["list"][0]["vod_remarks"], "HD");
    let call = f.last();
    assert!(call.path().ends_with("/video/list"));
    assert_eq!(
        call.query(),
        HashMap::from([
            ("type1".into(), "2&x=1".into()),
            ("pageNum".into(), "003".into()),
            ("area".into(), "中 国&x=2+".into()),
            ("year".into(), "2026?x=3".into())
        ])
    );
    call.assert_signature("area=中 国&x=2+&pageNum=003&type1=2&x=1&year=2026?x=3&");
    for extend in [json!({}), json!({"area":"全部","year":"全部","by":"全部"})] {
        f.call("good", "category", json!({"tid":"1","extend":extend}))
            .await
            .unwrap();
        let call = f.last();
        assert_eq!(call.query()["area"], "");
        assert_eq!(call.query()["year"], "");
        call.assert_signature("area=&pageNum=1&type1=1&year=&");
    }
}

#[tokio::test]
async fn jpys_search_uses_raw_signature_fixed_page_and_exact_ethics_exclusion() {
    let f = Fixture::new().await;
    let result = f
        .call(
            "good",
            "search",
            json!({"key":"  中文 +&?😀  ","pg":1,"quick":true}),
        )
        .await
        .unwrap();
    let rows = result["list"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["vod_remarks"], "全12集");
    assert_eq!(rows[1]["vod_id"], "42");
    let call = f.last();
    assert!(call.path().ends_with("/video/searchByWord"));
    assert_eq!(
        call.query(),
        HashMap::from([
            ("keyword".into(), "  中文 +&?😀  ".into()),
            ("pageNum".into(), "1".into()),
            ("pageSize".into(), "8".into())
        ])
    );
    call.assert_signature("keyword=  中文 +&?😀  &pageNum=1&pageSize=8&");
}

#[tokio::test]
async fn jpys_detail_metadata_order_and_safe_tokens_round_trip_to_player() {
    let f = Fixture::new().await;
    let detail = f
        .call("good", "detail", json!({"ids":["id&x=3+"]}))
        .await
        .unwrap();
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_id"], "id&x=3+");
    assert_eq!(vod["vod_name"], "  作品@#$ +😀  ");
    assert_eq!(vod["vod_area"], "中国大陆");
    assert_eq!(vod["vod_year"], "2026");
    assert_eq!(vod["type_name"], "剧情");
    assert_eq!(vod["vod_actor"], "演员甲,演员乙");
    assert_eq!(vod["vod_director"], "导演");
    assert_eq!(vod["vod_content"], "<p>梗概优先</p>");
    assert_eq!(vod["vod_play_from"], "在线播放");
    let call = f.last();
    assert_eq!(call.query()["id"], "id&x=3+");
    call.assert_signature("id=id&x=3+&");
    let episodes = vod["vod_play_url"]
        .as_str()
        .unwrap()
        .split('#')
        .collect::<Vec<_>>();
    assert_eq!(episodes.len(), 2);
    assert!(episodes[0].starts_with("第12集$"));
    assert!(episodes[1].starts_with("第2集$"));
    let token = episodes[0].split_once('$').unwrap().1;
    let decoded: Value = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(token.strip_prefix("jpys:").unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        decoded,
        json!(["id&x=3+", "ep&12", "  作品@#$ +😀  ", "第12集"])
    );
    let player = f.call("good", "player", json!({"id":token})).await.unwrap();
    assert_eq!(player["url"], MEDIA);
    assert_eq!(player["parse"], "0");
    assert_eq!(player["playUrl"], "");
    assert_eq!(
        player["sourceDanmaku"],
        json!({"kind":"match","title":"  作品@#$ +😀  ","index":"第12集","vodUrl":""})
    );
    assert!(player.get("danmaku").is_none());
    let headers: Value = serde_json::from_str(player["header"].as_str().unwrap()).unwrap();
    assert_eq!(
        headers,
        json!({"User-Agent":UA,"Origin":"https://www.ghw9zwp5.com","Referer":"https://www.ghw9zwp5.com"})
    );
    let call = f.last();
    assert_eq!(
        call.query(),
        HashMap::from([
            ("id".into(), "id&x=3+".into()),
            ("nid".into(), "ep&12".into())
        ])
    );
    call.assert_signature("id=id&x=3+&nid=ep&12&");
}

#[tokio::test]
async fn jpys_detail_description_fallback_and_empty_episode_list_match_dto() {
    let f = Fixture::new().await;
    for (mode, content) in [
        ("content_only", "备用简介"),
        ("no_content", ""),
        ("empty_episodes", "<p>梗概优先</p>"),
    ] {
        let detail = f.call(mode, "detail", json!({"ids":["42"]})).await.unwrap();
        let vod = &detail["list"][0];
        assert_eq!(vod["vod_content"], content);
        if mode == "empty_episodes" {
            assert!(vod.get("vod_play_url").is_none());
            assert!(vod.get("vod_play_from").is_none());
        }
    }
}

#[tokio::test]
async fn jpys_legacy_player_token_defaults_index_and_ignores_later_url_rows() {
    let f = Fixture::new().await;
    for (token, index) in [
        ("42@2@作品", "1"),
        ("42@2@作品@", "1"),
        ("42@2@作品@第2集@unused", "第2集"),
    ] {
        let player = f.call("good", "player", json!({"id":token})).await.unwrap();
        assert_eq!(player["url"], MEDIA);
        assert_eq!(player["sourceDanmaku"]["index"], index);
        f.last().assert_signature("id=42&nid=2&");
    }
}

#[tokio::test]
async fn jpys_ext_is_plain_root_and_invalid_bases_are_rejected() {
    let f = Fixture::new().await;
    let mut site = f.site("good");
    site.as_object_mut().unwrap().remove("native");
    site["ext"] = json!(format!("{}/from-ext", f.base));
    f.spider
        .call(&site, "home", json!({}), 5.0, &CancellationToken::new())
        .await
        .unwrap();
    assert!(f.last().path().starts_with("/from-ext/api/"));
    for raw in [
        "file:///private",
        "https://name:secret@fixture.invalid/",
        "https://fixture.invalid/#secret",
        "https://fixture.invalid/?secret=x",
    ] {
        site["key"] = json!(raw);
        site["ext"] = json!(raw);
        assert!(
            f.spider
                .call(&site, "home", json!({}), 1.0, &CancellationToken::new())
                .await
                .is_err()
        );
    }
    assert_eq!(f.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn jpys_invalid_inputs_fail_before_network() {
    let f = Fixture::new().await;
    for (method, params) in [
        ("category", json!({})),
        ("category", json!({"tid":"1","pg":0})),
        ("category", json!({"tid":"1","pg":100001})),
        ("category", json!({"tid":"1","extend":[]})),
        ("category", json!({"tid":"1","extend":{"area":[]}})),
        ("search", json!({"key":""})),
        ("search", json!({"key":"作品","pg":2})),
        ("search", json!({"key":"x".repeat(2049)})),
        ("detail", json!({"ids":[]})),
        ("detail", json!({"ids":["1","2"]})),
        ("player", json!({"id":"42@2"})),
        ("player", json!({"id":"jpys:!!!"})),
        ("player", json!({"id":"x".repeat(65537)})),
    ] {
        assert!(f.call("good", method, params).await.is_err());
    }
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn jpys_bad_responses_and_budgets_fail_without_private_body_disclosure() {
    let f = Fixture::new().await;
    for mode in [
        "bad_json",
        "http_error",
        "missing",
        "wrong_array",
        "too_many",
        "bad_card",
        "missing_field",
        "large_field",
        "huge_response",
    ] {
        let error = f
            .call(mode, "home", json!({}))
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private-upstream-body"));
        assert!(!error.contains("fixture-private"));
    }
    for mode in ["many_episodes", "bad_episode"] {
        assert!(f.call(mode, "detail", json!({"ids":["42"]})).await.is_err());
    }
    for mode in ["empty_player", "unsafe_player"] {
        assert!(
            f.call(mode, "player", json!({"id":"42@2@作品"}))
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn jpys_cancel_timeout_and_cross_origin_redirects_are_enforced() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        f.spider
            .call(&f.site("good"), "home", json!({}), 1.0, &cancel)
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    let error = f
        .spider
        .call(
            &f.site("slow"),
            "home",
            json!({}),
            1.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("超时")
            || error.chain().any(|e| e
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_timeout))
    );
    let error = f
        .call("redirect", "home", json!({}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("跨域"));
    assert!(
        !f.calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.path() == "/private")
    );
}
