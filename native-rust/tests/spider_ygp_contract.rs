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
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct Call {
    path: String,
    query: HashMap<String, String>,
    raw_query: String,
    headers: HeaderMap,
}
struct Reply {
    status: u16,
    body: String,
    location: Option<String>,
    delay: u64,
}
struct Fixture {
    base: String,
    calls: Arc<Mutex<Vec<Call>>>,
    replies: Arc<Mutex<HashMap<String, VecDeque<Reply>>>>,
    spider: Spider,
    task: tokio::task::JoinHandle<()>,
    _folder: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
fn subjects() -> Value {
    json!([
        {"id":"101","title":"新片一","pic":{"large":"https://images.invalid/large.jpg","normal":"https://images.invalid/normal.jpg"},"year":"2026","release_date":"2027-01-20","trailer":{"video_url":"https://media.invalid/t1.mp4"}},
        {"id":"102","title":"新片二","pic":{"large":"","normal":"https://images.invalid/second.jpg@Referer=https://already.invalid/"},"year":2026,"release_date":"2026-12-31"},
        {"id":"103","title":"新片三","cover_url":"https://images.invalid/cover.jpg","trailer":{"video_url":"https://media.invalid/t3.mp4"}},
        {"id":"104","title":""},
        {"title":"缺少ID"},
        null
    ])
}
fn details() -> Value {
    json!({"title":"  测试预告片  ","pic":{"normal":"https://images.invalid/must-not-use-normal.jpg"},"cover_url":"https://images.invalid/detail-cover.jpg","year":2026,"release_date":"2026-12-31","countries":["中国大陆","",null,"日本"],"genres":["剧情","科幻"],"actors":(1..=12).map(|i|json!({"name":format!("演员{i}")})).collect::<Vec<_>>(),"directors":[{"name":"导演甲"},null,{"name":"导演乙"}],"intro":"  第一行\n第二行  ","trailers":[
        {"title":"先#导$预告|甲","video_url":"https://media.invalid/trailer.mp4?sig=a%2Fb+keep&cash=$5#part"},
        {"title":"无地址","video_url":""},
        {"video_url":"https://media.invalid/third.mp4?sig=opaque=="}
    ]})
}
impl Fixture {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/api/", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(HashMap::<String, VecDeque<Reply>>::new()));
        let app = Router::new().fallback(get({
            let calls = calls.clone();
            let replies = replies.clone();
            move |uri: Uri, headers: HeaderMap| {
                let calls = calls.clone();
                let replies = replies.clone();
                async move {
                    let raw_query = uri.query().unwrap_or("").to_owned();
                    let query = url::form_urlencoded::parse(raw_query.as_bytes())
                        .into_owned()
                        .collect();
                    calls.lock().unwrap().push(Call {
                        path: uri.path().to_owned(),
                        query,
                        raw_query,
                        headers,
                    });
                    let reply = replies
                        .lock()
                        .unwrap()
                        .get_mut(uri.path())
                        .and_then(VecDeque::pop_front);
                    if let Some(reply) = reply {
                        if reply.delay > 0 {
                            tokio::time::sleep(Duration::from_millis(reply.delay)).await;
                        }
                        let mut response =
                            (StatusCode::from_u16(reply.status).unwrap(), reply.body)
                                .into_response();
                        if let Some(location) = reply.location {
                            response
                                .headers_mut()
                                .insert("location", location.parse().unwrap());
                        }
                        return response;
                    }
                    let value = match uri.path() {
                        "/api/movie/coming_soon" | "/api/redirected" => {
                            json!({"subjects":subjects(),"total":47})
                        }
                        "/api/search" => json!({"subjects":{"items":subjects()}}),
                        "/api/movie/101" => details(),
                        _ => return (StatusCode::NOT_FOUND, "unknown fixture").into_response(),
                    };
                    value.to_string().into_response()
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
            replies,
            spider,
            task,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"ygp-fixture","spiderClass":"com.github.catvod.spider.YGP","jar":"never-execute-plugin.jar","ext":"ignored-installed-ext","native":{"baseUrl":self.base},"header":{"Cookie":"private-subscription-cookie","Authorization":"Bearer private-subscription","Referer":"https://private-source.invalid/","X-Private":"private-value"}})
    }
    async fn call(&self, site: &Value, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(site, method, params, 5.0, &CancellationToken::new())
            .await
    }
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
    fn special(&self, path: &str, reply: Reply) {
        self.replies
            .lock()
            .unwrap()
            .entry(path.into())
            .or_default()
            .push_back(reply);
    }
    fn reply(&self, path: &str, body: String) {
        self.special(
            path,
            Reply {
                status: 200,
                body,
                location: None,
                delay: 0,
            },
        );
    }
}
fn episodes(detail: &Value) -> Vec<(String, String)> {
    detail["list"][0]["vod_play_url"]
        .as_str()
        .unwrap()
        .split('#')
        .filter(|v| !v.is_empty())
        .map(|v| {
            let (name, id) = v.split_once('$').unwrap();
            (name.into(), id.into())
        })
        .collect()
}
fn decoded(id: &str) -> String {
    String::from_utf8(
        URL_SAFE_NO_PAD
            .decode(id.strip_prefix("ygp:").unwrap())
            .unwrap(),
    )
    .unwrap()
}

#[test]
fn ygp_registers_only_the_exact_installed_class() {
    let site = json!({"spiderClass":"com.github.catvod.spider.YGP"});
    assert!(native_supported(&site));
    let manifest = native_manifest(&site).unwrap();
    assert_eq!(manifest["id"], "ygp");
    assert_eq!(manifest["liveVerified"], false);
    for class in [
        "YGP",
        "com.github.catvod.spider.Ygp",
        "com.github.catvod.spider.YGPExtra",
    ] {
        assert!(!native_supported(&json!({"spiderClass":class})));
    }
}

#[tokio::test]
async fn ygp_lifecycle_does_not_invent_inherited_capabilities() {
    let f = Fixture::new().await;
    let site = f.site();
    assert_eq!(
        f.call(&site, "init", json!({})).await.unwrap()["initialized"],
        true
    );
    for method in ["homeVideo", "action", "live"] {
        assert!(f.call(&site, method, json!({})).await.is_err());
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
async fn ygp_home_keeps_the_installed_cards_headers_and_public_credentials_boundary() {
    let f = Fixture::new().await;
    let site = f.site();
    for filter in [true, false] {
        let result = f
            .call(&site, "home", json!({"filter":filter}))
            .await
            .unwrap();
        assert_eq!(
            result["class"],
            json!([{"type_id":"coming","type_name":"新片预告"}])
        );
        assert!(result.get("filters").is_none());
        assert_eq!(result["list"].as_array().unwrap().len(), 3);
        assert_eq!(result["list"][0]["vod_id"], "101");
        assert_eq!(
            result["list"][0]["vod_remarks"],
            "2026 · 2027-01-20 · 预告片"
        );
        assert_eq!(result["list"][1]["vod_remarks"], "2026-12-31");
        assert_eq!(result["list"][2]["vod_remarks"], "预告片");
        assert_eq!(
            result["list"][0]["vod_pic"],
            "https://images.invalid/large.jpg@Referer=https://m.douban.com/"
        );
        assert_eq!(
            result["list"][1]["vod_pic"],
            "https://images.invalid/second.jpg@Referer=https://already.invalid/"
        );
        assert_eq!(
            result["list"][2]["vod_pic"],
            "https://images.invalid/cover.jpg@Referer=https://m.douban.com/"
        );
        assert!(!result.to_string().contains("private"));
    }
    for call in f.calls() {
        assert_eq!(call.path, "/api/movie/coming_soon");
        assert_eq!(
            call.query,
            HashMap::from([("start".into(), "0".into()), ("count".into(), "20".into())])
        );
        assert_eq!(call.headers["referer"], "https://m.douban.com/");
        assert_eq!(call.headers["accept"], "application/json, text/plain, */*");
        assert_eq!(call.headers["accept-language"], "zh-CN,zh;q=0.9");
        assert!(
            call.headers["user-agent"]
                .to_str()
                .unwrap()
                .contains("Chrome/128.0.0.0 Mobile Safari/537.36")
        );
        for name in ["cookie", "authorization", "x-private"] {
            assert!(!call.headers.contains_key(name));
        }
    }
}

#[tokio::test]
async fn ygp_category_keeps_page_math_and_the_installed_page_one_fallback() {
    let f = Fixture::new().await;
    let site = f.site();
    for (page, expected, start) in [
        (json!("3"), 3, "40"),
        (json!(0), 1, "0"),
        (json!(-2), 1, "0"),
        (json!("invalid"), 1, "0"),
        (json!(" 2 "), 1, "0"),
    ] {
        let result = f
            .call(
                &site,
                "category",
                json!({"tid":"ignored-originally","pg":page,"extend":{"year":"ignored"}}),
            )
            .await
            .unwrap();
        assert_eq!(result["page"], expected);
        assert_eq!(result["pagecount"], 3);
        assert_eq!(result["total"], 47);
        assert_eq!(result["limit"], 20);
        let call = f.calls().pop().unwrap();
        assert_eq!(call.query["start"], start);
        assert_eq!(call.query.len(), 2);
    }
    f.reply(
        "/api/movie/coming_soon",
        json!({"subjects":subjects()}).to_string(),
    );
    let result = f
        .call(&site, "category", json!({"tid":"coming"}))
        .await
        .unwrap();
    assert_eq!(result["total"], 3);
    assert_eq!(result["pagecount"], 1);
    f.reply(
        "/api/movie/coming_soon",
        json!({"subjects":[],"total":"0"}).to_string(),
    );
    let result = f.call(&site, "category", json!({"pg":4})).await.unwrap();
    assert_eq!(result["page"], 4);
    assert_eq!(result["pagecount"], 1);
    assert_eq!(result["total"], 0);
}

#[tokio::test]
async fn ygp_search_uses_nested_subject_items_and_encodes_the_original_keyword_once() {
    let f = Fixture::new().await;
    let site = f.site();
    let query = " A+B&中文=/% ";
    let result = f.call(&site, "search", json!({"wd":query})).await.unwrap();
    assert_eq!(result["list"].as_array().unwrap().len(), 3);
    let call = f.calls().pop().unwrap();
    assert_eq!(call.path, "/api/search");
    assert_eq!(call.query["q"], query);
    assert_eq!(call.query["type"], "movie");
    assert_eq!(call.query["start"], "0");
    assert_eq!(call.query["count"], "20");
    assert!(call.raw_query.contains("%2B"));
    assert!(call.raw_query.contains("%26"));
    let prior = f.calls().len();
    assert!(
        f.call(&site, "search", json!({"wd":"测试","pg":2}))
            .await
            .unwrap_err()
            .to_string()
            .contains("第 1 页")
    );
    assert_eq!(f.calls().len(), prior);
    f.call(&site, "search", json!({"key":"后备关键字"}))
        .await
        .unwrap();
    assert_eq!(f.calls().pop().unwrap().query["q"], "后备关键字");
}

#[tokio::test]
async fn ygp_detail_preserves_all_metadata_trailers_and_opaque_signed_url_octets() {
    let f = Fixture::new().await;
    let site = f.site();
    let result = f
        .call(&site, "detail", json!({"ids":["101"]}))
        .await
        .unwrap();
    let item = &result["list"][0];
    assert_eq!(item["vod_name"], "  测试预告片  ");
    assert_eq!(
        item["vod_pic"],
        "https://images.invalid/detail-cover.jpg@Referer=https://m.douban.com/"
    );
    assert_eq!(item["vod_year"], "2026");
    assert_eq!(item["vod_remarks"], "2026-12-31");
    assert_eq!(item["vod_area"], "中国大陆 / 日本");
    assert_eq!(item["type_name"], "剧情 / 科幻");
    assert_eq!(item["vod_director"], "导演甲 / 导演乙");
    assert_eq!(item["vod_actor"].as_str().unwrap().split(" / ").count(), 12);
    assert!(item["vod_actor"].as_str().unwrap().ends_with("演员12"));
    assert_eq!(item["vod_content"], "  第一行\n第二行  ");
    assert_eq!(item["vod_play_from"], "豆瓣预告");
    let items = episodes(&result);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].0, "先 导 预告 甲");
    assert_eq!(items[1].0, "预告片 3");
    assert_eq!(
        decoded(&items[0].1),
        "https://media.invalid/trailer.mp4?sig=a%2Fb+keep&cash=$5#part"
    );
    assert_eq!(
        decoded(&items[1].1),
        "https://media.invalid/third.mp4?sig=opaque=="
    );
    assert_eq!(f.calls()[0].path, "/api/movie/101");
    let mut detail = details();
    detail["trailers"]=json!((0..65).map(|i|json!({"title":format!("预告{i}"),"video_url":format!("https://media.invalid/{i}.mp4")})).collect::<Vec<_>>());
    detail["release_date"] = json!("");
    f.reply("/api/movie/101", detail.to_string());
    let result = f
        .call(&site, "detail", json!({"ids":["101"]}))
        .await
        .unwrap();
    assert_eq!(episodes(&result).len(), 65);
    assert_eq!(result["list"][0]["vod_remarks"], "2026");
}

#[tokio::test]
async fn ygp_player_accepts_opaque_and_legacy_http_trailers_without_any_fetch_or_credentials() {
    let f = Fixture::new().await;
    let site = f.site();
    let raw = "https://media.invalid/signed.mp4?sig=a%2Fb+keep==&cash=$5#part";
    for id in [
        raw.to_owned(),
        format!("ygp:{}", URL_SAFE_NO_PAD.encode(raw.as_bytes())),
    ] {
        let player = f
            .call(&site, "player", json!({"id":id,"flag":"豆瓣预告"}))
            .await
            .unwrap();
        assert_eq!(player, json!({"parse":0,"url":raw,"header":""}));
        assert!(!player.to_string().contains("private"));
    }
    assert!(f.calls().is_empty());
}

#[tokio::test]
async fn ygp_absent_trailers_preserve_metadata_without_fabricating_the_www_placeholder() {
    let f = Fixture::new().await;
    let site = f.site();
    let mut detail = details();
    detail["trailers"] = json!([]);
    f.reply("/api/movie/101", detail.to_string());
    let result = f
        .call(&site, "detail", json!({"ids":["101"]}))
        .await
        .unwrap();
    assert_eq!(result["list"][0]["vod_name"], "  测试预告片  ");
    assert_eq!(result["list"][0]["vod_play_url"], "");
    assert_eq!(result["list"][0]["vod_play_from"], "");
    assert!(!result.to_string().contains("$www"));
    let before = f.calls().len();
    for id in [
        "www",
        "javascript:private",
        "file:///private",
        "https://user:private@media.invalid/a.mp4",
        "ygp:!private",
    ] {
        let error = format!(
            "{:#}",
            f.call(&site, "player", json!({"id":id})).await.unwrap_err()
        );
        assert!(!error.contains("private"));
    }
    assert_eq!(f.calls().len(), before);
}

#[tokio::test]
async fn ygp_optional_arrays_and_malformed_http_json_do_not_leak_payloads() {
    let f = Fixture::new().await;
    let site = f.site();
    for body in [json!({}), json!({"subjects":{}}), json!({"subjects":null})] {
        f.reply("/api/movie/coming_soon", body.to_string());
        assert_eq!(
            f.call(&site, "home", json!({})).await.unwrap()["list"],
            json!([])
        );
    }
    f.reply("/api/search", json!({"subjects":subjects()}).to_string());
    assert_eq!(
        f.call(&site, "search", json!({"wd":"测试"})).await.unwrap()["list"],
        json!([])
    );
    for body in [
        "private-not-json".to_owned(),
        json!(["private-payload"]).to_string(),
    ] {
        f.reply("/api/movie/coming_soon", body);
        let error = format!("{:#}", f.call(&site, "home", json!({})).await.unwrap_err());
        assert!(!error.contains("private"));
    }
    f.special(
        "/api/movie/coming_soon",
        Reply {
            status: 403,
            body: "private-http-body".into(),
            location: None,
            delay: 0,
        },
    );
    let error = format!("{:#}", f.call(&site, "home", json!({})).await.unwrap_err());
    assert!(error.contains("403"));
    assert!(!error.contains("private"));
}

#[tokio::test]
async fn ygp_ids_queries_and_pages_fail_before_network_when_outside_the_input_budget() {
    let f = Fixture::new().await;
    let site = f.site();
    for (method, params) in [
        ("detail", json!({})),
        ("detail", json!({"ids":["1","2"]})),
        ("detail", json!({"ids":["../private"]})),
        ("category", json!({"pg":100001})),
        ("search", json!({"wd":""})),
        ("search", json!({"wd":"x".repeat(513)})),
        ("player", json!({"id":"x".repeat(128*1024+1)})),
    ] {
        let error = format!("{:#}", f.call(&site, method, params).await.unwrap_err());
        assert!(!error.contains("../private"));
    }
    assert!(f.calls().is_empty());
}

#[tokio::test]
async fn ygp_enforces_item_episode_field_and_four_megabyte_response_budgets() {
    let f = Fixture::new().await;
    let site = f.site();
    f.reply(
        "/api/movie/coming_soon",
        json!({"subjects":vec![json!({"id":"1","title":"one"});2049]}).to_string(),
    );
    assert!(
        f.call(&site, "home", json!({}))
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
    let mut detail = details();
    detail["trailers"] = json!(vec![
        json!({"video_url":"https://media.invalid/a.mp4"});
        2049
    ]);
    f.reply("/api/movie/101", detail.to_string());
    assert!(
        f.call(&site, "detail", json!({"ids":["101"]}))
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
    let mut detail = details();
    detail["intro"] = json!("x".repeat(64 * 1024 + 1));
    f.reply("/api/movie/101", detail.to_string());
    assert!(
        f.call(&site, "detail", json!({"ids":["101"]}))
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
    f.reply("/api/movie/coming_soon", "x".repeat(4 * 1024 * 1024 + 1));
    assert!(format!("{:#}", f.call(&site, "home", json!({})).await.unwrap_err()).contains("4MB"));
}

#[tokio::test]
async fn ygp_follows_same_origin_redirects_and_rejects_cross_origin_before_the_target_is_called() {
    let f = Fixture::new().await;
    let other = Fixture::new().await;
    let site = f.site();
    f.special(
        "/api/movie/coming_soon",
        Reply {
            status: 302,
            body: String::new(),
            location: Some("/api/redirected".into()),
            delay: 0,
        },
    );
    assert!(f.call(&site, "home", json!({})).await.is_ok());
    assert_eq!(f.calls().len(), 2);
    f.special(
        "/api/movie/coming_soon",
        Reply {
            status: 307,
            body: String::new(),
            location: Some(format!("{}private-target", other.base)),
            delay: 0,
        },
    );
    let error = format!("{:#}", f.call(&site, "home", json!({})).await.unwrap_err());
    assert!(error.contains("跨域"));
    assert!(!error.contains("private-target"));
    assert!(other.calls().is_empty());
}

#[tokio::test]
async fn ygp_cancellation_timeout_and_destroy_abort_the_current_metadata_request() {
    let f = Fixture::new().await;
    let site = f.site();
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        f.spider
            .call(&site, "home", json!({}), 5.0, &cancel)
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    assert!(f.calls().is_empty());
    f.special(
        "/api/movie/coming_soon",
        Reply {
            status: 200,
            body: "{}".into(),
            location: None,
            delay: 3000,
        },
    );
    let cancel = CancellationToken::new();
    let pending = f.spider.call(&site, "home", json!({}), 5.0, &cancel);
    let stop = async {
        let end = Instant::now() + Duration::from_secs(2);
        while f.calls().is_empty() {
            assert!(Instant::now() < end);
            tokio::task::yield_now().await;
        }
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(pending, stop);
    assert!(result.unwrap_err().to_string().contains("取消"));
    f.special(
        "/api/movie/coming_soon",
        Reply {
            status: 200,
            body: "{}".into(),
            location: None,
            delay: 3000,
        },
    );
    let start = Instant::now();
    let error = format!(
        "{:#}",
        f.spider
            .call(&site, "home", json!({}), 1.0, &CancellationToken::new())
            .await
            .unwrap_err()
    );
    assert!(error.contains("超时") || error.contains("timed out"));
    assert!(start.elapsed() < Duration::from_secs(2));
    f.special(
        "/api/movie/coming_soon",
        Reply {
            status: 200,
            body: "{}".into(),
            location: None,
            delay: 3000,
        },
    );
    let before = f.calls().len();
    let pending = f.call(&site, "home", json!({}));
    let destroy = async {
        let end = Instant::now() + Duration::from_secs(2);
        while f.calls().len() == before {
            assert!(Instant::now() < end);
            tokio::task::yield_now().await;
        }
        f.call(&site, "destroy", json!({})).await.unwrap()
    };
    let (result, destroyed) = tokio::join!(pending, destroy);
    assert!(result.unwrap_err().to_string().contains("销毁"));
    assert_eq!(destroyed["destroyed"], true);
}
