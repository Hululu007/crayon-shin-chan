use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use crayon_core::{
    http::Net,
    spider::{Spider, native_manifest, native_supported},
    storage::Store,
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

const CLASS: &str = "com.github.catvod.spider.Dm84";
const DIRECT: &str = "https://media.invalid/original.m3u8?sig=a%2Fb+raw&x=1%26two";
#[derive(Clone)]
struct Call {
    method: Method,
    path: String,
    query: String,
    headers: HeaderMap,
    body: Vec<u8>,
}
type Calls = Arc<Mutex<Vec<Call>>>;
fn cards(id: &str) -> String {
    format!(
        "<div class='item'><a class='cover' data-bg='/poster.jpg'></a><a class='title' href='/v/{id}.html'>动画 &amp; 续篇</a><span class='desc'>更新2集</span></div>"
    )
}
fn filters() -> String {
    "<ul class='list_filter'><li><div><a>动作</a><a>科幻 &amp; 冒险</a></div></li><li><div><a></a><a>2026</a><a>更早</a></div></li><li><div><a>按时间</a><a>按人气</a><a>按评分</a></div></li></ul>".to_owned()
}
fn detail() -> String {
    "<h1 class='v_title'>原片名#含$符号</h1><p class='v_desc'><span class='desc'>全2集</span></p><meta property='og:image' content='/detail.jpg'><meta name='og:video:area' content='中国'><meta name='og:video:class' content='动画'><meta name='og:video:actor' content='演员甲'><meta property='og:description' content='剧情简介'><meta name='og:video:release_date' content='2026'><meta name='og:video:director' content='导演甲'><ul class='tab_control'><li>线路一</li><li>线路二</li></ul><ul class='play_list'><li><a href='/p/last.html'>第2集#含$</a><a href='/p/first.html'>第1集</a></li></ul><ul class='play_list'><li><a href='/p/other.html'>外部源</a></li></ul>".to_owned()
}
fn script(value: &str) -> String {
    format!(
        r#"<script>var url = "{value}"; var t = "1700000000"; var key = "fixture%2Bkey"; var act = "play"; var play = "1";</script>"#
    )
}
fn rewrite_script(case: &str) -> String {
    let payload = json!({"url":format!("opaque-{case}"),"t":1700000000,"key":"fixture-hhjx-key"});
    format!("<script>window.__HHJX_BOOTSTRAP__={payload};</script>")
}
struct Fixture {
    base: String,
    calls: Calls,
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
        let calls: Calls = Arc::new(Mutex::new(Vec::new()));
        let router=Router::new().fallback(any({let calls=calls.clone();let base=base.clone();move |method:Method,uri:Uri,headers:HeaderMap,body:Bytes|{let calls=calls.clone();let base=base.clone();async move {
   calls.lock().unwrap().push(Call{method:method.clone(),path:uri.path().to_owned(),query:uri.query().unwrap_or("").to_owned(),headers:headers.clone(),body:body.to_vec()});
   let body=match uri.path() {
    "/"=>format!("<ul class='nav_row'><li><a href='/list-1.html'>动画类型</a></li><li><a href='/news'>忽略</a></li><li><a href='/list-2.html'>剧场版本</a></li></ul>{}",cards("root-not-recommended")),
    "/list-1.html"=>format!("{}{}",filters(),cards("category-one")),
    "/list-2.html"=>format!("{}{}",filters(),cards("category-two")),
    "/s----------.html"=>cards("search"),
    "/v/show.html"=>detail(),
    "/v/bad.html"=>"<h1 class='v_title'>坏结构</h1><ul class='tab_control'><li>线路</li></ul>".to_owned(),
    "/v/unsafe.html"=>detail().replace("/p/first.html","https://private.invalid/x"),
    "/v/many.html"=>format!("<h1 class='v_title'>太多</h1>{}{}","<ul class='tab_control'><li>线路</li></ul>".repeat(129),"<ul class='play_list'><li><a href='/p/first.html'>一</a></li></ul>".repeat(129)),
    "/p/first.html"|"/p/last.html"|"/p/other.html"=>"<iframe src='/embed'></iframe>".to_owned(),
    "/p/no-script.html"=>"<iframe src='/no-script'></iframe>".to_owned(),
    "/p/hhjx.html"=>"<iframe src='/hhjx'></iframe>".to_owned(),
    "/p/hhjx-error.html"=>"<iframe src='/hhjx-error'></iframe>".to_owned(),
    "/p/hhjx-boundary.html"=>"<iframe src='/hhjx-boundary'></iframe>".to_owned(),
    "/p/hhjx-external.html"=>format!("<iframe src='{}/hhjx'></iframe>",base.replace("127.0.0.1","localhost")),
    "/p/hhjx-native-hls.html"=>"<iframe src='/hhjx-native/hls'></iframe>".to_owned(),
    "/p/hhjx-native-mp4.html"=>"<iframe src='/hhjx-native/mp4'></iframe>".to_owned(),
    "/p/hhjx-known-direct.html"|"/p/hhjx-known-opaque.html"|"/p/hhjx-known-private.html"=>{let mut target=url::Url::parse("https://hhjx.hhplayer.com/").unwrap();let input=match uri.path(){"/p/hhjx-known-direct.html"=>DIRECT,"/p/hhjx-known-private.html"=>"https://127.0.0.1/private.m3u8?token=fixture-private",_=>"opaque-fixture-private"};target.query_pairs_mut().append_pair("url",input);format!("<iframe src='{target}'></iframe>")},
    path if path.starts_with("/p/hhjx-rewrite-")&&path.ends_with(".html")=>{let case=path.trim_start_matches("/p/hhjx-rewrite-").trim_end_matches(".html");let origin=if case=="external"{base.replace("127.0.0.1","localhost")}else{String::new()};format!("<iframe src='{origin}/hhjx-rewrite/{case}'></iframe>")},
    "/p/final-incomplete.html"=>"<iframe src='/final-incomplete'></iframe>".to_owned(),
    "/p/no-iframe.html"=>"<script>private-upstream-text</script>".to_owned(),
    "/p/empty.html"=>"<iframe src='/empty'></iframe>".to_owned(),
    "/p/bad-url.html"=>"<iframe src='/bad-url'></iframe>".to_owned(),
    "/p/form-injection.html"=>"<iframe src='/form-injection'></iframe>".to_owned(),
    "/p/invalid-iframe.html"=>"<iframe src='javascript:private-upstream-text'></iframe>".to_owned(),
    "/p/external.html"=>format!("<iframe src='{}/external-embed'></iframe>",base.replace("127.0.0.1","localhost")),
    "/p/redirect.html"=>return (StatusCode::FOUND,[("Location",format!("{}/private",base.replace("127.0.0.1","localhost")))]).into_response(),
    "/p/slow.html"=>{tokio::time::sleep(Duration::from_millis(1500)).await;"<iframe src='/embed'></iframe>".to_owned()},
    "/embed"=>format!("{}{}{}",script("ignored%2Ftoken"),"<script>const key=\"decoy\"; const url=\"decoy\";</script>",script("final%2Ftoken+raw")),
    "/external-embed"=>script("external-token"),
    "/hhjx-native/hls"|"/hhjx-native/mp4"=>{let media=if uri.path().ends_with("/hls"){DIRECT}else{"https://media.invalid/original.mp4?sig=a%2Fb+raw"};format!("<script>window.__HHJX_BOOTSTRAP__={};</script>",json!({"url":media,"key":"fixture-private","ts_key":"fixture-private"}))},
    "/hhjx"=>r#"<script>window.__HHJX_BOOTSTRAP__={"url":"opaque%2Ftoken+raw","t":1700000000,"key":"fixture-hhjx-key","ts_key":"unused-private","failure_html":"private-upstream-text"};</script><script>async function Y(){const l=await ae("/api/parse",n)}</script>"#.to_owned(),
    "/hhjx-error"=>r#"<script>window.__HHJX_BOOTSTRAP__={"url":"opaque","t":1700000000,"key":"fixture-hhjx-key","error":"private-upstream-text"};</script>"#.to_owned(),
    "/hhjx-boundary"=>r#"<script>window.__HHJX_BOOTSTRAP__={"url":"boundary","t":1700000000,"key":"fixture-hhjx-key","act":99};</script>"#.to_owned(),
    path if path.starts_with("/hhjx-rewrite/")=>rewrite_script(path.trim_start_matches("/hhjx-rewrite/")),
    "/api/parse"|"/getts"=>return (StatusCode::INTERNAL_SERVER_ERROR,"remote parser must not be requested").into_response(),
    "/empty"=>script("empty-token"),
    "/bad-url"=>script("invalid-token"),
    "/form-injection"=>script("opaque&url=https://private.invalid/target"),
    "/no-script"=>"<script>eval('private-upstream-text');</script>".to_owned(),
    "/final-incomplete"=>format!("{}<script>const key='decoy'; const url='decoy';</script>",script("valid-but-not-last")),
    "/api.php"=>{assert_eq!(method,Method::POST);let raw=String::from_utf8(body.to_vec()).unwrap();let media=if raw.contains("empty-token"){""}else if raw.contains("invalid-token"){"javascript:private-upstream-text"}else{DIRECT};return axum::Json(json!({"url":media})).into_response()},
    path if path.starts_with("/show-")=>{if path.starts_with("/show-many"){cards("x").repeat(20_001)}else if path.starts_with("/show-broken"){"<div class='item'><a class='cover' data-bg='/x'></a></div>".to_owned()}else if path.starts_with("/show-challenge"){"<title>Just a moment...</title><form id='challenge-form'>private-upstream-text</form>".to_owned()}else{cards("category")}},
    _=>return (StatusCode::NOT_FOUND,"not found").into_response()
   }; ([("Content-Type","text/html; charset=utf-8"),("Set-Cookie","session=fixture; Path=/; HttpOnly"),("X-Private","response-private")],body).into_response()
  }}}));
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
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
        json!({"key":"dm84-fixture","spiderClass":CLASS,"ext":self.base,"jar":"must-not-load.jar","header":{"Authorization":"fixture-private","X-Private":"fixture-private"}})
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
            .await
    }
    async fn episode(&self, path: &str) -> anyhow::Result<Value> {
        self.call("player", json!({"id":path})).await
    }
}
fn episodes(detail: &Value) -> Vec<Vec<(String, String)>> {
    detail["list"][0]["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .map(|line| {
            line.split('#')
                .map(|entry| {
                    let (n, id) = entry.split_once('$').unwrap();
                    (n.to_owned(), id.to_owned())
                })
                .collect()
        })
        .collect()
}
fn no_private(value: &Value) {
    let output = value.to_string();
    assert!(!output.contains("fixture-private"));
    assert!(!output.contains("response-private"));
    assert!(!output.contains("private-upstream-text"));
    assert!(!output.contains("session=fixture"));
}

#[test]
fn dm84_exact_registration_and_manifest_remain_unverified() {
    let site = json!({"spiderClass":CLASS,"ext":"https://dm84.invalid"});
    assert!(native_supported(&site));
    for class in ["Dm84", "csp_Dm84", "com.github.catvod.spider.Dm84Other"] {
        assert!(!native_supported(&json!({"spiderClass":class})));
    }
    let manifest = native_manifest(&site).unwrap();
    assert_eq!(manifest["id"], "dm84");
    assert_eq!(manifest["liveVerified"], false);
    assert_eq!(manifest["protocol"], "dm84-html-iframe-form-hhjx-v1");
}
#[tokio::test]
async fn dm84_home_uses_exact_navigation_filter_indices_and_last_category_recommendations() {
    let f = Fixture::new().await;
    let home = f.call("home", json!({"filter":true})).await.unwrap();
    assert_eq!(
        home["class"],
        json!([{"type_id":"1","type_name":"动画"},{"type_id":"2","type_name":"剧场"}])
    );
    assert_eq!(home["list"][0]["vod_id"], "category-two.html");
    assert_eq!(
        home["filters"]["1"],
        json!([
         {"key":"type","name":"類型","value":[{"n":"动作","v":"动作"},{"n":"科幻 & 冒险","v":"科幻 & 冒险"}]},
         {"key":"year","name":"時間","value":[{"n":"2026","v":"2026"},{"n":"更早","v":"更早"}]},
         {"key":"by","name":"排序","value":[{"n":"时间","v":"time"},{"n":"人气","v":"hits"},{"n":"评分","v":"score"}]}
        ])
    );
    let calls = f.calls.lock().unwrap();
    assert_eq!(
        calls.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(),
        ["/", "/list-1.html", "/list-2.html"]
    );
    assert_eq!(calls[0].headers["referer"], format!("{}/", f.base));
    assert_eq!(calls[1].headers["cookie"], "session=fixture");
    assert_eq!(calls[2].headers["authorization"], "fixture-private");
}
#[tokio::test]
async fn dm84_category_builds_ordered_path_and_search_encodes_keyword_once() {
    let f = Fixture::new().await;
    let category = f
        .call(
            "category",
            json!({"tid":"2","pg":3,"extend":{"by":"hits","type":"科幻 & 冒险+","year":"2026"}}),
        )
        .await
        .unwrap();
    assert_eq!(category["list"][0]["vod_name"], "动画 & 续篇");
    assert_eq!(category["list"][0]["vod_remarks"], "更新2集");
    assert_eq!(
        category["list"][0]["vod_pic"],
        format!("{}/poster.jpg", f.base)
    );
    let search = f.call("search", json!({"key":"动画 &+?"})).await.unwrap();
    assert_eq!(search["list"][0]["vod_id"], "search.html");
    let calls = f.calls.lock().unwrap();
    assert_eq!(
        calls[0].path,
        "/show-2--hits-%E7%A7%91%E5%B9%BB+%26+%E5%86%92%E9%99%A9%2B--2026-3.html"
    );
    assert_eq!(
        url::form_urlencoded::parse(calls[1].query.as_bytes())
            .next()
            .unwrap()
            .1,
        "动画 &+?"
    );
    assert_eq!(calls[1].path, "/s----------.html");
}
#[tokio::test]
async fn dm84_home_video_has_no_installed_override_and_sends_no_request() {
    let f = Fixture::new().await;
    assert_eq!(
        f.call("homeVideo", json!({})).await.unwrap(),
        json!({"list":[]})
    );
    assert!(f.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn dm84_detail_preserves_every_line_and_reverses_source_episode_order() {
    let f = Fixture::new().await;
    let detail = f
        .call("detail", json!({"ids":["show.html"]}))
        .await
        .unwrap();
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_name"], "原片名#含$符号");
    for (field, expected) in [
        ("vod_area", "中国"),
        ("type_name", "动画"),
        ("vod_actor", "演员甲"),
        ("vod_content", "剧情简介"),
        ("vod_year", "2026"),
        ("vod_director", "导演甲"),
        ("vod_remarks", "全2集"),
    ] {
        assert_eq!(vod[field], expected);
    }
    assert_eq!(vod["vod_play_from"], "线路一$$$线路二");
    let episodes = episodes(&detail);
    assert_eq!(episodes.len(), 2);
    assert_eq!(episodes[0][0].0, "第1集");
    assert_eq!(episodes[0][1].0, "第2集＃含＄");
    let player = f
        .call("player", json!({"id":episodes[0][0].1}))
        .await
        .unwrap();
    assert_eq!(player["url"], DIRECT);
    no_private(&player);
}
#[tokio::test]
async fn dm84_player_uses_last_matching_script_and_exact_form_headers_without_private_media_headers()
 {
    let f = Fixture::new().await;
    f.call("home", json!({})).await.unwrap();
    let player = f.episode("/p/first.html").await.unwrap();
    assert_eq!(player["parse"], 0);
    assert_eq!(player["url"], DIRECT);
    no_private(&player);
    let calls = f.calls.lock().unwrap();
    let api = calls.iter().find(|c| c.path == "/api.php").unwrap();
    assert_eq!(api.method, Method::POST);
    assert_eq!(
        api.body,
        b"url=final%2Ftoken+raw&t=1700000000&key=fixture%2Bkey&act=play&play=1"
    );
    assert_eq!(
        api.headers["content-type"],
        "application/x-www-form-urlencoded; charset=UTF-8"
    );
    assert_eq!(api.headers["origin"], f.base);
    assert_eq!(api.headers["referer"], format!("{}/embed", f.base));
    assert_eq!(api.headers["cookie"], "session=fixture");
    assert!(!api.headers.contains_key("authorization"));
    assert!(!api.headers.contains_key("x-private"));
    assert_eq!(api.headers["x-requested-with"], "XMLHttpRequest");
}
#[tokio::test]
async fn dm84_foreign_iframes_are_rejected_before_get_or_form_post() {
    let f = Fixture::new().await;
    f.call("home", json!({})).await.unwrap();
    for path in [
        "/p/external.html",
        "/p/hhjx-external.html",
        "/p/hhjx-rewrite-external.html",
    ] {
        let before = f.calls.lock().unwrap().len();
        let error = f.episode(path).await.unwrap_err();
        assert!(error.to_string().contains("外域 iframe"));
        assert!(!format!("{error:#}").contains("fixture-private"));
        let calls = f.calls.lock().unwrap();
        let calls = &calls[before..];
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].method, Method::GET);
        assert_eq!(calls[0].path, path);
    }
}

#[tokio::test]
async fn dm84_same_origin_content_form_rejects_unescaped_field_injection() {
    let f = Fixture::new().await;
    let error = f.episode("/p/form-injection.html").await.unwrap_err();
    assert!(error.to_string().contains("未转义分隔符"));
    assert!(!format!("{error:#}").contains("private.invalid"));
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|call| call.method == Method::GET));
}

#[tokio::test]
async fn dm84_hhjx_opaque_bootstrap_is_an_explicit_local_gap_without_parser_post() {
    let f = Fixture::new().await;
    for path in [
        "/p/hhjx.html",
        "/p/hhjx-boundary.html",
        "/p/hhjx-rewrite-youku.html",
    ] {
        let before = f.calls.lock().unwrap().len();
        let error = f.episode(path).await.unwrap_err();
        assert!(error.to_string().contains("尚未迁移"));
        assert!(!format!("{error:#}").contains("fixture-private"));
        let calls = f.calls.lock().unwrap();
        let calls = &calls[before..];
        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|call| call.method == Method::GET));
    }
    assert!(
        !f.calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| matches!(call.path.as_str(), "/api/parse" | "/getts"))
    );
}

#[tokio::test]
async fn dm84_hhjx_known_direct_media_uses_rust_transform_without_remote_rewrite() {
    let f = Fixture::new().await;
    f.call("home", json!({})).await.unwrap();
    for (case, media) in [
        ("hls", DIRECT),
        ("mp4", "https://media.invalid/original.mp4?sig=a%2Fb+raw"),
    ] {
        let before = f.calls.lock().unwrap().len();
        let player = f
            .episode(&format!("/p/hhjx-native-{case}.html"))
            .await
            .unwrap();
        no_private(&player);
        assert_eq!(player["url"], media);
        assert_eq!(player["parse"], 0);
        assert!(!player.to_string().contains("/getts"));
        assert_eq!(
            player["header"],
            json!({"User-Agent":player["header"]["User-Agent"],"Referer":format!("{}/",f.base)})
        );
        if case == "hls" {
            assert_eq!(player["type"], "m3u8");
            assert_eq!(player["hlsTransform"], json!({"kind":"dm84-ts-prefix-v1"}));
        } else {
            assert!(player["hlsTransform"].is_null());
        }
        let calls = f.calls.lock().unwrap();
        let calls = &calls[before..];
        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|call| call.method == Method::GET));
        for name in ["cookie", "authorization", "x-private"] {
            assert!(!calls[1].headers.contains_key(name));
        }
    }
}

#[tokio::test]
async fn dm84_known_hhjx_iframe_is_inspected_locally_without_fetching_its_query() {
    let f = Fixture::new().await;
    let player = f.episode("/p/hhjx-known-direct.html").await.unwrap();
    assert_eq!(player["url"], DIRECT);
    assert_eq!(player["hlsTransform"], json!({"kind":"dm84-ts-prefix-v1"}));
    assert_eq!(player["header"]["Referer"], "https://hhjx.hhplayer.com/");
    no_private(&player);
    for path in ["/p/hhjx-known-opaque.html", "/p/hhjx-known-private.html"] {
        let before = f.calls.lock().unwrap().len();
        let error = f.episode(path).await.unwrap_err();
        assert!(error.to_string().contains("尚未迁移"));
        assert!(!format!("{error:#}").contains("fixture-private"));
        let calls = f.calls.lock().unwrap();
        assert_eq!(calls.len(), before + 1);
        assert_eq!(calls[before].path, path);
    }
    assert_eq!(f.calls.lock().unwrap().len(), 3);
}
#[tokio::test]
async fn dm84_unsupported_web_fallback_and_unsafe_results_fail_without_private_body() {
    let f = Fixture::new().await;
    for id in [
        "/p/no-script.html",
        "/p/hhjx-error.html",
        "/p/final-incomplete.html",
        "/p/no-iframe.html",
        "/p/empty.html",
        "/p/bad-url.html",
        "/p/invalid-iframe.html",
    ] {
        let error = f.episode(id).await.unwrap_err().to_string();
        assert!(!error.contains("private-upstream-text"));
        assert!(!error.contains("fixture-private"));
    }
    assert!(!f.calls.lock().unwrap().iter().any(|c| c.path == "/private"));
}
#[tokio::test]
async fn dm84_invalid_input_is_rejected_before_network() {
    let f = Fixture::new().await;
    for (method, params) in [
        ("detail", json!({"ids":["../x"]})),
        ("detail", json!({"ids":["show.html","other"]})),
        ("player", json!({"id":"https://private.invalid/x"})),
        ("player", json!({"id":"//private.invalid/x"})),
        ("player", json!({"id":"/p/../x"})),
        ("player", json!({"id":"dm84:not-base64"})),
        ("category", json!({"tid":"x/y"})),
        ("category", json!({"tid":"1","pg":0})),
        ("category", json!({"tid":"1","extend":{"area":"x"}})),
        ("category", json!({"tid":"1","extend":{"by":"unsafe"}})),
        ("search", json!({"key":"动画","pg":2})),
        ("search", json!({"key":""})),
    ] {
        assert!(f.call(method, params).await.is_err());
    }
    assert!(f.calls.lock().unwrap().is_empty());
    let mut missing = f.site();
    missing["ext"] = json!("");
    assert!(
        f.spider
            .call(&missing, "init", json!({}), 5.0, &CancellationToken::new())
            .await
            .is_err()
    );
}
#[tokio::test]
async fn dm84_budget_and_malformed_cards_details_and_challenges_fail() {
    let f = Fixture::new().await;
    for (method, params) in [
        ("category", json!({"tid":"many"})),
        ("category", json!({"tid":"broken"})),
        ("category", json!({"tid":"challenge"})),
        ("detail", json!({"ids":["bad.html"]})),
        ("detail", json!({"ids":["unsafe.html"]})),
        ("detail", json!({"ids":["many.html"]})),
    ] {
        let error = f.call(method, params).await.unwrap_err().to_string();
        assert!(!error.contains("private-upstream-text"));
    }
}
#[tokio::test]
async fn dm84_cancellation_timeout_and_cross_origin_redirects_are_enforced() {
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
            "player",
            json!({"id":"/p/slow.html"}),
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
    assert!(
        f.episode("/p/redirect.html")
            .await
            .unwrap_err()
            .to_string()
            .contains("跨域")
    );
    assert!(!f.calls.lock().unwrap().iter().any(|c| c.path == "/private"));
}
