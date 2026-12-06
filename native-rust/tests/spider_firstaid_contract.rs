use axum::{
    Router,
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

const CLASS: &str = "com.github.catvod.spider.FirstAid";
const MEDIA: &str = "https://media.invalid/lesson.m3u8?sig=a%2Fb+raw&x=1%26two&raw=$opaque";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/117.0.0.0 Safari/537.36";
#[derive(Clone)]
struct Call {
    method: Method,
    path: String,
    query: String,
    headers: HeaderMap,
}
type Calls = Arc<Mutex<Vec<Call>>>;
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
fn categories() -> String {
    (0..8).map(|index| format!(r#"<img class="block100" src="//images.invalid/section{index}.png"><ul class="jj-title-li"><li class="list-br3"><a href="/video/{index}.html">分组 {index}</a></li><li class="list-br3"><a href="/video/extra{index}.html">  备用 <b>{index}</b> </a></li></ul>"#)).collect()
}
fn detail(source: &str) -> String {
    format!(
        r#"<h1 class="video-title h1-title">急救#讲解$一</h1><div class="video-cover list-flex-in"><img src="/images/cover.png"></div><span class="doc-name">医生 A</span><div class="img-text-con">急救 <b>操作</b> 说明</div>{source}"#
    )
}
impl Fixture {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls: Calls = Arc::new(Mutex::new(Vec::new()));
        let router = Router::new().fallback(any({ let calls = calls.clone(); let base = base.clone(); move |method: Method, uri: Uri, headers: HeaderMap| { let calls = calls.clone(); let base = base.clone(); async move {
            calls.lock().unwrap().push(Call { method, path: uri.path().to_owned(), query: uri.query().unwrap_or("").to_owned(), headers });
            let html = match uri.path() {
                "/jijiu" | "/family" => categories(),
                "/missing" => "<html><p>private-upstream-text</p></html>".to_owned(),
                "/cse/search" => {
                    let query = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).find(|(key,_)| key == "q").unwrap().1.into_owned();
                    match query.as_str() {
                        "bad-card" => r#"<div class="search-video-li list-br2"><a href="https://foreign.invalid/private-token">foreign</a><h5 class="line-clamp1">bad</h5></div>"#.to_owned(),
                        "large-field" => format!(r#"<div class="search-video-li list-br2"><a href="/video/good.html">x</a><h5 class="line-clamp1">{}</h5></div>"#, "x".repeat(8193)),
                        "many" => r#"<div class="search-video-li list-br2"><a href="/video/good.html"></a><h5 class="line-clamp1">x</h5></div>"#.repeat(20_001),
                        "challenge" => "<title>Just a moment...</title><form id=challenge-form>private-upstream-text</form>".to_owned(),
                        "empty" => "<div class=search-results>无结果</div>".to_owned(),
                        _ => format!(r#"<div class="search-video-li list-br2"><a href="/video/good.html">ignored</a><h5 class="line-clamp1">搜索 <b>结果</b></h5><dt class="logo-bg"><img src="//images.invalid/search.png"></dt></div><div class="search-video-li list-br2"><a href="{base}/video/fallback.html"></a><h5 class="line-clamp1">第二条</h5><dt class="logo-bg"><img src="/images/relative.png"></dt></div>"#)
                    }
                }
                "/video/good.html" => detail(&format!(r#"<video id="video" src="https://media.invalid/ignored.mp4"><source src="{}"></video>"#, MEDIA.replace('&', "&amp;"))),
                "/video/fallback.html" => detail(r#"<video id="video" src="/media/fallback.mp4?sig=a%2Fb+raw&amp;x=1%26two"><source src=""></video>"#),
                "/video/absent.html" => detail(""),
                "/video/bad.html" => detail(r#"<video id="video" src="javascript:private-upstream-text"></video>"#),
                "/video/untitled.html" => r#"<video id="video" src="https://media.invalid/a.mp4"></video>"#.to_owned(),
                "/video/slow.html" => { tokio::time::sleep(Duration::from_millis(1500)).await; detail(r#"<video id="video" src="https://media.invalid/a.mp4"></video>"#) },
                "/video/redirect.html" => return (StatusCode::FOUND, [("Location", format!("{}/private-token", base.replace("127.0.0.1", "localhost")))]).into_response(),
                _ => return (StatusCode::NOT_FOUND, "private-upstream-text").into_response(),
            };
            ([("Content-Type", "text/html; charset=utf-8")], html).into_response()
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
        json!({"key":"firstaid-fixture","spiderClass":CLASS,"native":{"baseUrl":self.base},"ext":{"ignored":"never-executed"},"header":{"Authorization":"fixture-private","Cookie":"configured-private","X-Private":"fixture-private"}})
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
            .await
    }
}
fn episode(detail: &Value) -> (&str, &str) {
    let text = detail["list"][0]["vod_play_url"].as_str().unwrap();
    assert!(!text.contains('#'));
    text.split_once('$').unwrap()
}
#[test]
fn firstaid_exact_class_manifest_and_unverified_state() {
    let site = json!({"spiderClass":CLASS});
    assert!(native_supported(&site));
    for class in [
        "FirstAid",
        "csp_FirstAid",
        "com.github.catvod.spider.FirstAidOther",
    ] {
        assert!(!native_supported(&json!({"spiderClass":class})));
    }
    let manifest = native_manifest(&site).unwrap();
    assert_eq!(manifest["id"], "firstaid");
    assert_eq!(manifest["protocol"], "firstaid-html-v1");
    assert_eq!(manifest["liveVerified"], false);
}
#[tokio::test]
async fn firstaid_static_home_ignores_ext_and_has_no_home_video_override() {
    let f = Fixture::new().await;
    let home = f.call("home", json!({})).await.unwrap();
    let expected = [
        "急救技能",
        "家庭生活",
        "急危重症",
        "常见损伤",
        "动物致伤",
        "海洋急救",
        "中毒急救",
        "意外事故",
    ]
    .iter()
    .enumerate()
    .map(|(i, name)| json!({"type_id":format!("jijiu|{i}"),"type_name":name}))
    .collect::<Vec<_>>();
    assert_eq!(home["class"], json!(expected));
    assert_eq!(home["list"], json!([]));
    assert!(
        f.call("homeVideo", json!({}))
            .await
            .unwrap_err()
            .to_string()
            .contains("不支持")
    );
    assert!(f.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn firstaid_category_preserves_section_index_override_and_static_page_contract() {
    let f = Fixture::new().await;
    for params in [
        json!({"tid":"jijiu|1","pg":1}),
        json!({"tid":"jijiu|1","pg":2,"extend":{"cateId":"family"}}),
    ] {
        let value = f.call("category", params).await.unwrap();
        assert_eq!(
            (
                value["page"].as_u64(),
                value["pagecount"].as_u64(),
                value["limit"].as_u64(),
                value["total"].as_u64()
            ),
            (Some(1), Some(1), Some(0), Some(2))
        );
        assert_eq!(
            value["list"][0]["vod_id"],
            format!("{}/video/1.html", f.base)
        );
        assert_eq!(value["list"][0]["vod_name"], "分组 1");
        assert_eq!(value["list"][1]["vod_name"], "备用 1");
        assert_eq!(
            value["list"][0]["vod_pic"],
            "https://images.invalid/section1.png"
        );
    }
    let calls = f.calls.lock().unwrap();
    assert_eq!(
        calls.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(),
        ["/jijiu", "/family"]
    );
    for call in calls.iter() {
        assert_eq!(call.method, Method::GET);
        assert!(call.query.is_empty());
        assert_eq!(call.headers["user-agent"], UA);
        assert_eq!(call.headers["cookie"], "configured-private");
    }
}
#[tokio::test]
async fn firstaid_search_uses_form_keyword_and_preserves_search_selectors() {
    let f = Fixture::new().await;
    let value = f
        .call("search", json!({"key":"急救 + &/","pg":9}))
        .await
        .unwrap();
    assert_eq!(value["list"].as_array().unwrap().len(), 2);
    assert_eq!(value["list"][0]["vod_name"], "搜索 结果");
    assert_eq!(
        value["list"][0]["vod_pic"],
        "https://images.invalid/search.png"
    );
    assert_eq!(
        value["list"][1]["vod_pic"],
        format!("{}/images/relative.png", f.base)
    );
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls[0].path, "/cse/search");
    assert_eq!(calls[0].query, "q=%E6%80%A5%E6%95%91+%2B+%26%2F");
}
#[tokio::test]
async fn firstaid_detail_maps_fields_and_player_preserves_signed_media_without_private_headers() {
    let f = Fixture::new().await;
    let id = format!("{}/video/good.html", f.base);
    let detail = f.call("detail", json!({"ids":[id]})).await.unwrap();
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_id"], id);
    assert_eq!(vod["vod_name"], "急救#讲解$一");
    assert_eq!(vod["vod_pic"], format!("{}/images/cover.png", f.base));
    assert_eq!(vod["vod_actor"], "医生 A");
    assert_eq!(vod["vod_area"], "中国");
    assert_eq!(vod["vod_content"], "急救 操作 说明");
    assert_eq!(vod["vod_play_from"], "Qile");
    let (label, token) = episode(&detail);
    assert_eq!(label, "急救＃讲解＄一");
    assert!(token.starts_with("firstaid:"));
    let player = f
        .call("player", json!({"id":token,"flag":"Qile"}))
        .await
        .unwrap();
    assert_eq!(player["parse"], 0);
    assert_eq!(player["url"], MEDIA);
    assert_eq!(player["header"], json!({"User-Agent":UA}));
    assert_eq!(f.calls.lock().unwrap().len(), 1);
}
#[tokio::test]
async fn firstaid_video_element_fallback_and_original_http_player_remain_supported() {
    let f = Fixture::new().await;
    let detail = f
        .call(
            "detail",
            json!({"ids":[format!("{}/video/fallback.html", f.base)]}),
        )
        .await
        .unwrap();
    let (_, token) = episode(&detail);
    let player = f.call("player", json!({"id":token})).await.unwrap();
    assert_eq!(
        player["url"],
        format!("{}/media/fallback.mp4?sig=a%2Fb+raw&x=1%26two", f.base)
    );
    assert_eq!(
        f.call("player", json!({"id":MEDIA})).await.unwrap()["url"],
        MEDIA
    );
    assert_eq!(f.calls.lock().unwrap().len(), 1);
}
#[tokio::test]
async fn firstaid_rejects_invalid_parameters_and_outside_detail_before_requesting() {
    let f = Fixture::new().await;
    for params in [
        json!({"tid":"jijiu"}),
        json!({"tid":"../private|0"}),
        json!({"tid":"jijiu|8"}),
        json!({"tid":"jijiu|-1"}),
        json!({"tid":"jijiu|0|1"}),
        json!({"tid":"jijiu|0","extend":[]}),
        json!({"tid":"jijiu|0","extend":{"cateId":"%2e%2e"}}),
        json!({"tid":"jijiu|0","extend":{"cateId":1}}),
    ] {
        assert!(f.call("category", params).await.is_err());
    }
    for id in [
        "https://foreign.invalid/private-token".to_owned(),
        format!("{}/%2e%2e/private-token", f.base),
        format!("{}/video/x.html#private-token", f.base),
    ] {
        let err = f
            .call("detail", json!({"ids":[id]}))
            .await
            .unwrap_err()
            .to_string();
        assert!(!err.contains("private-token"));
    }
    for id in [
        "javascript:private-token",
        "firstaid:not-base64!",
        "firstaid:",
    ] {
        let err = f
            .call("player", json!({"id":id}))
            .await
            .unwrap_err()
            .to_string();
        assert!(!err.contains("private-token"));
    }
    let mut scoped = f.site();
    scoped["key"] = json!("firstaid-scoped");
    scoped["native"]["baseUrl"] = json!(format!("{}/scoped/", f.base));
    assert!(
        f.spider
            .call(
                &scoped,
                "detail",
                json!({"ids":[format!("{}/outside.html",f.base)]}),
                5.0,
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert!(f.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn firstaid_malformed_html_and_budgets_fail_without_exposing_upstream_text() {
    let f = Fixture::new().await;
    for id in ["absent", "bad", "untitled"] {
        let err = f
            .call(
                "detail",
                json!({"ids":[format!("{}/video/{id}.html",f.base)]}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(!err.contains("private-upstream-text"));
    }
    for key in ["bad-card", "large-field", "many", "challenge"] {
        let err = f
            .call("search", json!({"key":key}))
            .await
            .unwrap_err()
            .to_string();
        assert!(!err.contains("private-upstream-text"));
        assert!(!err.contains("private-token"));
    }
    assert!(
        f.call("category", json!({"tid":"missing|0"}))
            .await
            .is_err()
    );
    assert_eq!(
        f.call("search", json!({"key":"empty"})).await.unwrap()["list"],
        json!([])
    );
}
#[tokio::test]
async fn firstaid_honors_total_timeout_cancellation_and_cross_origin_redirect_boundary() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        f.spider
            .call(
                &f.site(),
                "detail",
                json!({"ids":[format!("{}/video/good.html",f.base)]}),
                5.0,
                &cancel
            )
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    assert!(f.calls.lock().unwrap().is_empty());
    let result = f
        .spider
        .call(
            &f.site(),
            "detail",
            json!({"ids":[format!("{}/video/slow.html",f.base)]}),
            1.0,
            &CancellationToken::new(),
        )
        .await;
    assert!(result.is_err());
    let err = f
        .call(
            "detail",
            json!({"ids":[format!("{}/video/redirect.html",f.base)]}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(!err.contains("private-token"));
    assert_eq!(f.calls.lock().unwrap().len(), 2);
}
