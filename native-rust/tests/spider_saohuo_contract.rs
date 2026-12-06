use axum::{
    Router,
    http::{HeaderMap, StatusCode, Uri},
    response::IntoResponse,
    routing::get,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use crayon_core::{
    http::Net,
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
    base: String,
    calls: Arc<Mutex<Vec<(String, HeaderMap)>>>,
    replies: Arc<Mutex<HashMap<String, (StatusCode, String)>>>,
    spider: Spider,
    task: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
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
        let replies = Arc::new(Mutex::new(HashMap::<String, (StatusCode, String)>::new()));
        let app=Router::new().fallback(get({let calls=calls.clone();let replies=replies.clone();let base=base.clone();move |uri:Uri, headers:HeaderMap| {
            let calls=calls.clone();let replies=replies.clone();let base=base.clone();async move {
                calls.lock().unwrap().push((uri.to_string(),headers));
                if uri.path().contains("slow") {tokio::time::sleep(Duration::from_secs(3)).await;}
                if let Some((status,body))=replies.lock().unwrap().get(uri.path()).cloned(){
                    if status.is_redirection(){return (status,[("Location",body)]).into_response();}
                    return (status,body).into_response();
                }
                if uri.path()=="/discovery" {return format!("<div class=content-top><a href='{base}/source/'>入口</a></div>").into_response();}
                if uri.path().starts_with("/source/detail/") {return "<h1 class=v_title>影片 &amp; 标题</h1><p class=p_txt>完整简介</p><div class=v_info_box><p>演员甲 / 导演:导演甲 / 主演:地区甲</p></div><div class=play_from><ul class=from_list><li>线路甲</li><li>线路乙</li></ul></div><ul id=play_link><li><a href='/play/1.html?token=a%2Fb+keep'>第1集</a><a href='/play/2.html'>第2集</a></li><li><a href='/play/3.html'>特别篇</a></li></ul>".into_response();}
                if uri.path().starts_with("/source/play/") {return format!("<iframe src='{base}/source/media.m3u8?sig=a%2Fb+keep'></iframe>").into_response();}
                if uri.path()=="/source/" || uri.path().starts_with("/source/list/") || uri.path()=="/source/s----------.html" {
                    return ([("Set-Cookie","session=fixture; Path=/; HttpOnly")],"<div class=v_list><div class=v_img><a href='/detail/42.html' title='影片甲'><img data-original='/cover.jpg'></a><span class=v_note>更新2集</span></div><div class=v_img><a href='/detail/43.html' title='影片乙'><img data-original='https://image.invalid/poster.jpg'></a></div></div>").into_response();
                }
                (StatusCode::NOT_FOUND,"unknown fixture").into_response()
            }
        }}));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let spider = Spider::new(
            Arc::new(Store::open(dir.path()).unwrap()),
            Net::new().unwrap(),
        );
        Self {
            base,
            calls,
            replies,
            spider,
            task,
            _dir: dir,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"saohuo-fixture","spiderClass":"com.github.catvod.spider.SaoHuo","jar":"never-load.jar","native":{"baseUrl":format!("{}/source/",self.base)}})
    }
    async fn call(&self, site: &Value, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(site, method, params, 5.0, &CancellationToken::new())
            .await
    }
    fn reply(&self, path: &str, status: StatusCode, body: &str) {
        self.replies
            .lock()
            .unwrap()
            .insert(path.to_owned(), (status, body.to_owned()));
    }
}

#[test]
fn saohuo_registers_exact_class_and_explicit_capabilities() {
    let site = json!({"spiderClass":"com.github.catvod.spider.SaoHuo"});
    assert!(native_supported(&site));
    let manifest = native_manifest(&site).unwrap();
    assert_eq!(manifest["id"], "saohuo");
    assert_eq!(manifest["protocol"], "saohuo-html-cookie-iframe-v1");
    assert_eq!(manifest["liveVerified"], false);
    assert_eq!(
        manifest["capabilities"],
        json!([
            "init", "home", "category", "search", "detail", "player", "destroy"
        ])
    );
    for class in [
        "SaoHuo",
        "com.github.catvod.spider.Saohuo",
        "com.github.catvod.spider.SaoHuo2",
    ] {
        assert!(!native_supported(&json!({"spiderClass":class})));
    }
}

#[tokio::test]
async fn saohuo_home_category_search_preserve_cards_cookie_and_encoding() {
    let f = Fixture::new().await;
    let site = f.site();
    let home = f
        .call(&site, "home", json!({"filter":false}))
        .await
        .unwrap();
    assert_eq!(home["class"].as_array().unwrap().len(), 4);
    assert_eq!(
        home["class"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["type_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["1", "2", "20", "4"]
    );
    assert_eq!(
        home["filters"]["1"][0]["value"].as_array().unwrap().len(),
        15
    );
    assert_eq!(
        home["filters"]["2"][0]["value"].as_array().unwrap().len(),
        9
    );
    assert_eq!(
        home["filters"]["3"][0]["value"].as_array().unwrap().len(),
        15
    );
    assert_eq!(home["filters"]["4"], home["filters"]["3"]);
    assert_eq!(home["list"].as_array().unwrap().len(), 2);
    assert_eq!(
        home["list"][0]["vod_id"],
        format!("{}/source/detail/42.html", f.base)
    );
    assert_eq!(
        home["list"][0]["vod_pic"],
        format!("{}/source/cover.jpg", f.base)
    );
    assert_eq!(home["list"][0]["vod_remarks"], "更新2集");
    let category = f
        .call(
            &site,
            "category",
            json!({"tid":"6","pg":2,"extend":{"cateId":"9"}}),
        )
        .await
        .unwrap();
    assert_eq!(category["list"].as_array().unwrap().len(), 2);
    f.call(&site, "search", json!({"key":"庆余年 & +","pg":1}))
        .await
        .unwrap();
    let calls = f.calls.lock().unwrap();
    assert!(calls.iter().any(|(uri, _)| uri == "/source/list/6-2.html"));
    let (uri, headers) = calls
        .iter()
        .find(|(uri, _)| uri.starts_with("/source/s----------.html"))
        .unwrap();
    let url = url::Url::parse(&format!("http://fixture.invalid{uri}")).unwrap();
    assert_eq!(
        url.query_pairs().collect::<Vec<_>>(),
        vec![("wd".into(), "庆余年 & +".into())]
    );
    assert_eq!(headers["cookie"], "session=fixture");
}

#[tokio::test]
async fn saohuo_discovery_is_cached_and_does_not_reauthorize_private_headers() {
    let f = Fixture::new().await;
    let mut site = f.site();
    site["native"] = json!({"discoveryBaseUrl":format!("{}/discovery",f.base)});
    site["ext"] = json!("https://untrusted.invalid/");
    site["header"] = json!({"Cookie":"private=must-not-leak","Authorization":"Bearer must-not-leak","X-Source-Secret":"must-not-leak"});
    for _ in 0..2 {
        f.call(&site, "home", json!({})).await.unwrap();
    }
    let calls = f.calls.lock().unwrap();
    assert_eq!(
        calls.iter().filter(|(uri, _)| uri == "/discovery").count(),
        1
    );
    for (_, headers) in calls.iter() {
        assert!(!headers.contains_key("authorization"));
        assert!(!headers.contains_key("x-source-secret"));
        assert!(
            !headers
                .get("cookie")
                .is_some_and(|v| v.to_str().unwrap().contains("private="))
        );
    }
}

#[tokio::test]
async fn saohuo_detail_preserves_every_line_and_player_returns_iframe_as_unresolved() {
    let f = Fixture::new().await;
    let site = f.site();
    f.call(&site, "home", json!({})).await.unwrap();
    let detail = f
        .call(
            &site,
            "detail",
            json!({"ids":[format!("{}/source/detail/42.html",f.base)]}),
        )
        .await
        .unwrap();
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_name"], "影片 & 标题");
    assert!(vod["vod_content"].as_str().unwrap().ends_with("完整简介"));
    assert_eq!(vod["vod_play_from"], "线路甲$$$线路乙");
    let lines = vod["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .collect::<Vec<_>>();
    assert_eq!(
        lines
            .iter()
            .map(|line| line.split('#').count())
            .collect::<Vec<_>>(),
        vec![2, 1]
    );
    let id = lines[0]
        .split('#')
        .next()
        .unwrap()
        .split_once('$')
        .unwrap()
        .1;
    let played = f.call(&site, "player", json!({"id":id})).await.unwrap();
    assert_eq!(played["parse"], 1);
    assert_eq!(
        played["url"],
        format!("{}/source/media.m3u8?sig=a%2Fb+keep", f.base)
    );
    assert_eq!(played["header"]["Cookie"], "session=fixture");
    assert!(
        !f.calls
            .lock()
            .unwrap()
            .iter()
            .any(|(uri, _)| uri.contains("media.m3u8"))
    );
    f.reply(
        "/source/play/1.html",
        StatusCode::OK,
        "<iframe src='https://cdn.invalid/media.m3u8?id=1'></iframe>",
    );
    let played = f.call(&site, "player", json!({"id":id})).await.unwrap();
    assert_eq!(played["url"], "https://cdn.invalid/media.m3u8?id=1");
    assert!(played["header"].get("Cookie").is_none());
}

#[tokio::test]
async fn saohuo_iframe_pages_stay_on_the_source_and_foreign_parser_targets_are_never_contacted() {
    let f = Fixture::new().await;
    let foreign = Fixture::new().await;
    let site = f.site();
    f.call(&site, "home", json!({})).await.unwrap();
    for target in [
        format!(
            "{}/parse?url=https://private.invalid/video.mp4",
            foreign.base
        ),
        format!(
            "{}/parse?url=https://private.invalid/video.m3u8",
            foreign.base
        ),
        format!("{}/embed?id=private-fixture", foreign.base),
    ] {
        f.reply(
            "/source/play/1.html",
            StatusCode::OK,
            &format!("<iframe src='{target}'></iframe>"),
        );
        let error = f
            .call(&site, "player", json!({"id":"/play/1.html"}))
            .await
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("native_protocol"), "{message}");
        assert!(!message.contains("private-fixture"));
        assert!(foreign.calls.lock().unwrap().is_empty());
    }
    let target = format!("{}/source/embed?id=1", f.base);
    f.reply(
        "/source/play/1.html",
        StatusCode::OK,
        &format!("<iframe src='{target}'></iframe>"),
    );
    let played = f
        .call(&site, "player", json!({"id":"/play/1.html"}))
        .await
        .unwrap();
    assert_eq!(played["parse"], 1);
    assert_eq!(played["url"], target);
    assert_eq!(played["header"]["Cookie"], "session=fixture");
    assert!(foreign.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn saohuo_rejects_unsafe_inputs_before_network_and_does_not_guess_paging() {
    let f = Fixture::new().await;
    let site = f.site();
    for (method, params) in [
        ("category", json!({"tid":"../admin","pg":1})),
        ("category", json!({"tid":"1","pg":0})),
        ("search", json!({"key":"title","pg":2})),
        (
            "detail",
            json!({"ids":["https://foreign.invalid/detail/1"]}),
        ),
        ("detail", json!({"ids":[]})),
        (
            "player",
            json!({"id":format!("saohuo:{}",URL_SAFE_NO_PAD.encode("../outside"))}),
        ),
        ("player", json!({"id":"//foreign.invalid/play/1"})),
        ("player", json!({"id":"saohuo:!"})),
        ("homeVideo", json!({})),
    ] {
        assert!(f.call(&site, method, params).await.is_err(), "{method}");
    }
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn saohuo_bad_html_and_http_errors_do_not_become_fake_playback() {
    let f = Fixture::new().await;
    let site = f.site();
    for html in [
        "<h1 class=v_title>标题</h1>",
        "<div id=play_link><li><a href='/play/1'>1</a></li></div>",
    ] {
        f.reply("/source/detail/42.html", StatusCode::OK, html);
        assert!(
            f.call(&site, "detail", json!({"ids":["/detail/42.html"]}))
                .await
                .is_err()
        );
    }
    for html in [
        "<h1>private-error</h1>",
        "<iframe src='javascript:alert(1)'></iframe>",
        "<iframe src='https://user:private-error@cdn.invalid'></iframe>",
    ] {
        f.reply("/source/play/1.html", StatusCode::OK, html);
        let err = f
            .call(&site, "player", json!({"id":"/play/1.html"}))
            .await
            .unwrap_err();
        assert!(!format!("{err:#}").contains("private-error"));
    }
    f.reply("/source/", StatusCode::FORBIDDEN, "private-upstream-body");
    let err = f.call(&site, "home", json!({})).await.unwrap_err();
    assert!(format!("{err:#}").contains("403"));
    assert!(!format!("{err:#}").contains("private-upstream-body"));
}

#[tokio::test]
async fn saohuo_timeout_cancel_and_destroy_abort_the_native_request() {
    let f = Fixture::new().await;
    let site = f.site();
    let params = json!({"ids":["/detail/slow"]});
    let started = std::time::Instant::now();
    let err = f
        .spider
        .call(
            &site,
            "detail",
            params.clone(),
            1.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    let message = format!("{err:#}");
    assert!(
        message.contains("超时") || message.contains("operation timed out"),
        "{message}"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    let cancel = CancellationToken::new();
    let request = f.spider.call(&site, "detail", params.clone(), 5.0, &cancel);
    let stop = async {
        tokio::time::sleep(Duration::from_millis(30)).await;
        cancel.cancel();
    };
    let (result, _) = tokio::join!(request, stop);
    assert!(result.is_err());
    let cancel = CancellationToken::new();
    let request = f.spider.call(&site, "detail", params, 5.0, &cancel);
    let stop = async {
        tokio::time::sleep(Duration::from_millis(30)).await;
        f.call(&site, "destroy", json!({})).await.unwrap()
    };
    let (result, destroyed) = tokio::join!(request, stop);
    assert!(result.is_err());
    assert_eq!(destroyed["destroyed"], true);
}

#[tokio::test]
async fn saohuo_discovery_uses_ext_only_when_the_page_has_no_entry() {
    let f = Fixture::new().await;
    f.reply("/discovery", StatusCode::OK, "<p>no entry</p>");
    let mut site = f.site();
    site["native"] = json!({"discoveryBaseUrl":format!("{}/discovery",f.base)});
    site["ext"] = json!(format!("{}/source", f.base));
    for _ in 0..2 {
        let home = f.call(&site, "home", json!({})).await.unwrap();
        assert_eq!(home["list"].as_array().unwrap().len(), 2);
    }
    assert_eq!(
        f.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(uri, _)| uri.as_str())
            .collect::<Vec<_>>(),
        vec!["/discovery", "/source/", "/source/"]
    );

    let empty = Fixture::new().await;
    empty.reply("/discovery", StatusCode::OK, "<p>no entry</p>");
    let mut site = empty.site();
    site["native"] = json!({"discoveryBaseUrl":format!("{}/discovery",empty.base)});
    let err = empty.call(&site, "home", json!({})).await.unwrap_err();
    assert!(format!("{err:#}").contains("未配置 ext"));
    assert_eq!(empty.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn saohuo_cross_origin_redirect_is_rejected_before_target_contact() {
    let f = Fixture::new().await;
    let foreign = Fixture::new().await;
    f.reply(
        "/source/detail/redirect",
        StatusCode::FOUND,
        &format!("{}/source/detail/private", foreign.base),
    );
    let mut site = f.site();
    site["header"] = json!({"Authorization":"Bearer private-fixture","Cookie":"private=fixture"});
    let err = f
        .call(&site, "detail", json!({"ids":["/detail/redirect"]}))
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("跨域重定向"));
    assert_eq!(f.calls.lock().unwrap().len(), 1);
    assert!(foreign.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn saohuo_response_card_field_and_line_budgets_are_enforced() {
    let f = Fixture::new().await;
    let site = f.site();
    f.reply("/source/", StatusCode::OK, &"x".repeat(8 * 1024 * 1024 + 1));
    let err = f.call(&site, "home", json!({})).await.unwrap_err();
    assert!(format!("{err:#}").contains("上限"));

    let card = "<div class=v_img><a href='/detail/1' title='影片'></a></div>";
    f.reply(
        "/source/",
        StatusCode::OK,
        &format!("<div class=v_list>{}</div>", card.repeat(7)),
    );
    assert_eq!(
        f.call(&site, "home", json!({})).await.unwrap()["list"]
            .as_array()
            .unwrap()
            .len(),
        6
    );

    f.reply(
        "/source/list/1-1.html",
        StatusCode::OK,
        &format!("<div class=v_list>{}</div>", card.repeat(20_001)),
    );
    let err = f
        .call(&site, "category", json!({"tid":"1"}))
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("数量预算"));

    f.reply(
        "/source/",
        StatusCode::OK,
        &format!(
            "<div class=v_list><div class=v_img><a href='/detail/1' title='{}'></a></div></div>",
            "a".repeat(8193)
        ),
    );
    let err = f.call(&site, "home", json!({})).await.unwrap_err();
    assert!(format!("{err:#}").contains("大小预算"));

    f.reply("/source/detail/42.html", StatusCode::OK, &format!("<h1 class=v_title>影片</h1><div class=play_from><ul class=from_list>{}</ul></div><ul id=play_link>{}</ul>","<li>线路</li>".repeat(129),"<li><a href='/play/1'>1</a></li>".repeat(129)));
    let err = f
        .call(&site, "detail", json!({"ids":["/detail/42.html"]}))
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("线路无效或超过预算"));
}

#[tokio::test]
async fn saohuo_invalid_references_and_root_credentials_never_leak_or_contact_network() {
    let f = Fixture::new().await;
    let site = f.site();
    for id in [
        "/detail/%2e%2e/private-fixture",
        "/detail/%2Fprivate-fixture",
        "/detail/1#private-fixture",
        "https://user:private-fixture@127.0.0.1/detail/1",
        "/detail/1\\private-fixture",
    ] {
        let err = f
            .call(&site, "detail", json!({"ids":[id]}))
            .await
            .unwrap_err();
        assert!(!format!("{err:#}").contains("private-fixture"));
    }
    for raw in [
        "https://user:private-fixture@example.invalid/",
        "https://example.invalid/#private-fixture",
        "https://example.invalid/?key=private-fixture",
    ] {
        let mut site = site.clone();
        site["native"]["baseUrl"] = json!(raw);
        let err = f.call(&site, "home", json!({})).await.unwrap_err();
        assert!(!format!("{err:#}").contains("private-fixture"));
    }
    assert!(f.calls.lock().unwrap().is_empty());
}
