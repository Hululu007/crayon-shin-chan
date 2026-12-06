use axum::{
    Router,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use crayon_core::{
    http::Net,
    spider::{Spider, native_manifest},
    storage::Store,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

const KEY: &str = "0ac44ae016490db2204ce0a042db2916";
const UA: &str = "Mozilla/5.0 (Windows NT 6.1; WOW64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/53.0.2785.143 Safari/537.36 MicroMessenger/7.0.9.501 NetType/WIFI MiniProgramEnv/Windows WindowsWechat";
const IMAGE_HEADERS: &str = "@Referer=https://api.douban.com/@User-Agent=Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/117.0.0.0 Safari/537.36";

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
                    calls.lock().unwrap().push(Call { method, uri: uri.to_string(), headers });
                    let path = uri.path();
                    if path.contains("slow") { tokio::time::sleep(Duration::from_secs(3)).await; }
                    if path.contains("redirect") {
                        return (StatusCode::FOUND, [("location", format!("{}/private", base.replace("127.0.0.1", "localhost")))]).into_response();
                    }
                    if path.contains("bad_json") { return "private-upstream-text".into_response(); }
                    if path.contains("http_error") { return (StatusCode::FORBIDDEN, "private-upstream-text").into_response(); }
                    if path.contains("missing") { return axum::Json(json!({"unexpected":[]})).into_response(); }
                    if path.contains("wrong_array") { return axum::Json(json!({"subject_collection_items":{}})).into_response(); }
                    if path.contains("huge_response") { return "x".repeat(8 * 1024 * 1024 + 1).into_response(); }
                    let mut cards = vec![
                        json!({"id":42,"title":"  原名|#&😀  ","pic":{"normal":"https://cover.invalid/a.jpg?sig=a%2Fb+raw"},"rating":{"value":8.7}}),
                        json!({"id":"43","title":"无评分","pic":null,"rating":null}),
                        json!({"id":44,"title":"空字段","pic":{},"rating":{}}),
                    ];
                    if path.contains("too_many") { cards = vec![json!({"id":1});20_001]; }
                    if path.contains("bad_card") { cards = vec![json!(null)]; }
                    let field = if path.contains("/subject_collection/") { "subject_collection_items" } else { "items" };
                    axum::Json(json!({field:cards,"total":3,"count":3,"start":999})).into_response()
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
    fn site(&self) -> Value {
        json!({
            "key":"douban-fixture",
            "spiderClass":"com.github.catvod.spider.Douban",
            "jar":"must-not-download.jar",
            "ext":"ignored-by-installed-init",
            "native":{"baseUrl":format!("{}/api/v2/",self.base)},
            "header":{"Authorization":"fixture-private","Cookie":"fixture-private","X-Private":"fixture-private","Host":"attacker.invalid","Referer":"https://attacker.invalid/private","User-Agent":"attacker-agent"}
        })
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
            .await
    }
    async fn category(&self, tid: &str, pg: usize, extend: Value) -> Value {
        self.call("category", json!({"tid":tid,"pg":pg,"extend":extend}))
            .await
            .unwrap()
    }
    fn last_call(&self) -> Call {
        self.calls.lock().unwrap().last().unwrap().clone()
    }
}

#[tokio::test]
async fn douban_manifest_only_advertises_installed_overrides() {
    let f = Fixture::new().await;
    let manifest = native_manifest(&f.site()).expect("exact Douban class must be registered");
    assert_eq!(manifest["id"], "douban");
    assert_eq!(manifest["protocol"], "douban-frodo-wechat-v1");
    assert_eq!(manifest["fixture"], "spider-douban-contract-v1");
    assert_eq!(manifest["liveVerified"], false);
    assert_eq!(
        manifest["capabilities"],
        json!(["init", "home", "category", "destroy"])
    );
    assert_eq!(
        f.call("init", json!({})).await.unwrap()["initialized"],
        true
    );
    for method in ["homeVideo", "search", "detail", "player"] {
        assert!(
            f.call(method, json!({"key":"x","ids":["42"],"id":"42"}))
                .await
                .is_err()
        );
    }
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn douban_home_preserves_classes_all_filters_and_msearch_cards() {
    let f = Fixture::new().await;
    let home = f.call("home", json!({"filter":false})).await.unwrap();
    assert_eq!(
        home["class"],
        json!([
            {"type_id":"hot_gaia","type_name":" 热门电影"},
            {"type_id":"tv_hot","type_name":"热播剧集"},
            {"type_id":"show_hot","type_name":"热播综艺"},
            {"type_id":"movie","type_name":"电影筛选"},
            {"type_id":"tv","type_name":"电视筛选"},
            {"type_id":"rank_list_movie","type_name":"电影榜单"},
            {"type_id":"rank_list_tv","type_name":"电视剧榜单"}
        ])
    );
    assert_eq!(
        home["list"][0],
        json!({"vod_id":"msearch:42","vod_name":"  原名|#&😀  ","vod_pic":format!("https://cover.invalid/a.jpg?sig=a%2Fb+raw{IMAGE_HEADERS}"),"vod_remarks":"评分：8.7"})
    );
    assert_eq!(home["list"][1]["vod_pic"], "");
    assert_eq!(home["list"][1]["vod_remarks"], "");
    assert_eq!(home["list"][2]["vod_pic"], IMAGE_HEADERS);
    assert_eq!(home["list"][2]["vod_remarks"], "评分：");
    assert_eq!(home["filters"].as_object().unwrap().len(), 7);
    // Independent static decoding of rfM.d, followed by the installed DTO's
    // fixed year insertions, preserves all 177 filter choices.
    assert_eq!(
        format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&home["filters"]).unwrap())
        ),
        "258e30c83523bbfe11d6e1b2cf780131dce048c7941f11cb48012ff9b45ecf95"
    );
    assert_eq!(home["filters"]["movie"].as_array().unwrap().len(), 4);
    assert_eq!(home["filters"]["tv"].as_array().unwrap().len(), 7);
    for tid in ["movie", "tv"] {
        let years = home["filters"][tid]
            .as_array()
            .unwrap()
            .iter()
            .find(|group| group["key"] == "年代")
            .unwrap();
        let values = years["value"].as_array().unwrap();
        assert_eq!(
            values[1..4],
            [
                json!({"n":"2027","v":"2027"}),
                json!({"n":"2026","v":"2026"}),
                json!({"n":"2025","v":"2025"})
            ]
        );
        assert_eq!(values.len(), 17);
    }
    let call = f.last_call();
    assert_eq!(
        call.path(),
        "/api/v2/subject_collection/subject_real_time_hotest/items"
    );
    assert_eq!(call.query(), HashMap::from([("apikey".into(), KEY.into())]));
}

#[tokio::test]
async fn douban_category_recommend_and_hot_gaia_keep_paging_and_encoded_filters() {
    let f = Fixture::new().await;
    let page = f
        .category("movie", 3, json!({"sort":"S","类型":"悬疑 & #😀"}))
        .await;
    assert_eq!(page["page"], 3);
    assert_eq!(page["pagecount"], i32::MAX);
    assert_eq!(page["limit"], 20);
    assert_eq!(page["total"], i32::MAX);
    assert_eq!(page["list"][0]["vod_id"], "msearch:42");
    let call = f.last_call();
    assert_eq!(call.path(), "/api/v2/movie/recommend");
    assert_eq!(
        call.query(),
        HashMap::from([
            ("apikey".into(), KEY.into()),
            ("sort".into(), "S".into()),
            ("tags".into(), "悬疑 & #😀".into()),
            ("start".into(), "40".into()),
            ("count".into(), "20".into())
        ])
    );
    f.category("tv", 2, json!({})).await;
    let call = f.last_call();
    assert_eq!(call.path(), "/api/v2/tv/recommend");
    assert_eq!(call.query()["sort"], "T");
    assert_eq!(call.query()["tags"], "");
    assert_eq!(call.query()["start"], "20");
    f.category("hot_gaia", 4, json!({"sort":"rank","area":"华语 & 日韩"}))
        .await;
    let call = f.last_call();
    assert_eq!(call.path(), "/api/v2/movie/hot_gaia");
    assert_eq!(call.query()["sort"], "rank");
    assert_eq!(call.query()["area"], "华语 & 日韩");
    assert_eq!(call.query()["start"], "60");
    f.category("hot_gaia", 1, json!({})).await;
    assert_eq!(f.last_call().query()["area"], "全部");
    assert_eq!(f.last_call().query()["sort"], "recommend");
    f.category("legacy_unknown_category", 1, json!({})).await;
    assert_eq!(f.last_call().path(), "/api/v2/movie/recommend");
}

#[tokio::test]
async fn douban_collection_categories_preserve_defaults_and_every_selector() {
    let f = Fixture::new().await;
    for (tid, key, default, selected) in [
        ("tv_hot", "type", "tv_hot", "tv_animation"),
        ("show_hot", "type", "show_hot", "show_foreign"),
        (
            "rank_list_movie",
            "榜单",
            "movie_real_time_hotest",
            "movie_top250",
        ),
        (
            "rank_list_tv",
            "榜单",
            "tv_real_time_hotest",
            "tv_global_best_weekly",
        ),
    ] {
        f.category(tid, 1, json!({})).await;
        assert_eq!(
            f.last_call().path(),
            format!("/api/v2/subject_collection/{default}/items")
        );
        f.category(tid, 2, json!({key:selected})).await;
        let call = f.last_call();
        assert_eq!(
            call.path(),
            format!("/api/v2/subject_collection/{selected}/items")
        );
        assert_eq!(
            call.query(),
            HashMap::from([
                ("apikey".into(), KEY.into()),
                ("start".into(), "20".into()),
                ("count".into(), "20".into())
            ])
        );
    }
}

#[tokio::test]
async fn douban_tag_join_retains_empty_values_and_does_not_create_query_parameters() {
    let f = Fixture::new().await;
    f.category("movie", 1, json!({"sort":"T","类型":""})).await;
    assert_eq!(f.last_call().query()["tags"], ",");
    f.category(
        "movie",
        1,
        json!({"sort":"S&count=999","a":"","b":"","c":""}),
    )
    .await;
    let call = f.last_call();
    assert_eq!(call.query()["tags"], ",,");
    assert_eq!(call.query()["sort"], "S&count=999");
    assert_eq!(call.query()["count"], "20");
    assert_eq!(call.query().len(), 5);
}

#[tokio::test]
async fn douban_fixed_headers_are_isolated_from_source_credentials() {
    let f = Fixture::new().await;
    f.call("home", json!({})).await.unwrap();
    f.category("tv_hot", 1, json!({})).await;
    for call in f.calls.lock().unwrap().iter() {
        assert_eq!(call.method, Method::GET);
        assert_eq!(call.headers["host"], "frodo.douban.com");
        assert_eq!(call.headers["user-agent"], UA);
        assert_eq!(
            call.headers["referer"],
            "https://servicewechat.com/wx2f9b06c1de1ccfca/84/page-frame.html"
        );
        assert_eq!(call.headers["connection"], "Keep-Alive");
        for key in ["authorization", "cookie", "x-private"] {
            assert!(!call.headers.contains_key(key));
        }
    }
}

#[tokio::test]
async fn douban_rejects_invalid_inputs_before_network() {
    let f = Fixture::new().await;
    for params in [
        json!({}),
        json!({"tid":""}),
        json!({"tid":"tv_hot","pg":0}),
        json!({"tid":"tv_hot","pg":100_001}),
        json!({"tid":"tv_hot","extend":[]}),
        json!({"tid":"tv_hot","extend":{"type":"../private"}}),
        json!({"tid":"tv_hot","extend":{"type":"https://outside.invalid/private"}}),
        json!({"tid":"rank_list_tv","extend":{"榜单":"x?apikey=secret"}}),
        json!({"tid":"movie","extend":{"sort":[]} }),
        json!({"tid":"movie","extend":{"类型":"x".repeat(8193)}}),
    ] {
        assert!(f.call("category", params).await.is_err());
    }
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn douban_bad_responses_and_item_budget_fail_without_body_disclosure() {
    let f = Fixture::new().await;
    for selected in [
        "bad_json",
        "http_error",
        "missing",
        "wrong_array",
        "too_many",
        "bad_card",
        "huge_response",
    ] {
        let error = f
            .call(
                "category",
                json!({"tid":"tv_hot","extend":{"type":selected}}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private-upstream-text"));
        assert!(!error.contains("fixture-private"));
    }
}

#[tokio::test]
async fn douban_cancellation_timeout_and_cross_origin_redirects_are_enforced() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        f.spider
            .call(&f.site(), "home", json!({}), 1.0, &cancel)
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    let error = f
        .spider
        .call(
            &f.site(),
            "category",
            json!({"tid":"tv_hot","extend":{"type":"slow"}}),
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
        .call(
            "category",
            json!({"tid":"tv_hot","extend":{"type":"redirect"}}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("跨域"));
    assert!(
        !f.calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call.path() == "/private")
    );
}
