use axum::{
    Router,
    extract::Query,
    http::{HeaderMap, Uri},
    response::IntoResponse,
    routing::get,
};
use crayon_core::{http::Net, spider::Spider, storage::Store};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

type RecordedCall = (String, HashMap<String, String>, HeaderMap);

#[tokio::test]
async fn native_exact_download_and_live_sources_dispatch_without_a_jar_or_external_host() {
    use crayon_core::spider::{native_manifest, native_supported};
    let f = Fixture::new().await;
    for (class, id, protocol, media, parse) in [
        (
            "Yj1211",
            "yj1211",
            "yj1211-justlive-json-v1",
            "https://media.invalid/live.flv",
            1,
        ),
        (
            "Xunlei8",
            "xunlei8",
            "xunlei8-exact-xyq-html-download-v1",
            "ed2k://|file|Movie.mkv|123|0123456789abcdef0123456789abcdef|/",
            0,
        ),
        (
            "SeedHub",
            "seedhub",
            "seedhub-exact-xyq-html-download-v1",
            "ed2k://|file|Movie.mkv|123|0123456789abcdef0123456789abcdef|/",
            0,
        ),
        (
            "KubaCL",
            "kubacl",
            "kubacl-exact-xyq-html-download-v1",
            "ed2k://|file|Movie.mkv|123|0123456789abcdef0123456789abcdef|/",
            0,
        ),
        (
            "Mp4Mov",
            "mp4mov",
            "mp4mov-html-aes-search-v1",
            "ed2k://|file|Movie.mkv|123|0123456789abcdef0123456789abcdef|/",
            0,
        ),
        (
            "New6v",
            "new6v",
            "new6v-empirecms-html-v1",
            "ed2k://|file|Movie.mkv|123|0123456789abcdef0123456789abcdef|/",
            0,
        ),
        (
            "MeijuTT",
            "meijutt",
            "meijutt-exact-xyq-gb2312-download-v1",
            "ed2k://|file|Movie.mkv|123|0123456789abcdef0123456789abcdef|/",
            0,
        ),
        (
            "MeijuMi",
            "meijumi",
            "meijumi-exact-xyq-html-download-v1",
            "ed2k://|file|Movie.mkv|123|0123456789abcdef0123456789abcdef|/",
            0,
        ),
    ] {
        let site = json!({"key":id,"spiderClass":format!("com.github.catvod.spider.{class}"),"ext":f.base,"native":{"baseUrl":f.base},"jar":"missing-native-must-not-read.jar"});
        assert!(native_supported(&site));
        let manifest = native_manifest(&site).unwrap();
        assert_eq!(manifest["id"], id);
        assert_eq!(manifest["protocol"], protocol);
        assert_eq!(manifest["liveVerified"], false);
        assert_eq!(manifest["decodeVerified"], false);
        assert_eq!(manifest["fixture"], format!("spider-{id}-contract-v1"));
        for method in ["init", "player", "destroy"] {
            let result = f
                .spider
                .call(
                    &site,
                    method,
                    json!({"id":media}),
                    2.0,
                    &CancellationToken::new(),
                )
                .await
                .unwrap();
            match method {
                "init" => assert_eq!(result["manifest"]["id"], id),
                "player" => {
                    assert_eq!(result["url"], media);
                    assert_eq!(result["parse"], parse);
                }
                _ => assert_eq!(result["destroyed"], true),
            }
        }
        for invalid in [class.to_lowercase(), format!("{class}Fake")] {
            assert!(!native_supported(
                &json!({"spiderClass":format!("com.github.catvod.spider.{invalid}")})
            ));
        }
    }
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn native_download_factories_do_not_invent_a_default_root() {
    let f = Fixture::new().await;
    for class in [
        "Xunlei8", "SeedHub", "KubaCL", "New6v", "MeijuTT", "MeijuMi",
    ] {
        let site = json!({"key":format!("{class}-unconfigured"),"spiderClass":format!("com.github.catvod.spider.{class}")});
        let error = f
            .spider
            .call(&site, "init", json!({}), 2.0, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("需要 ext 根地址"),
            "{error:#}"
        );
    }
    assert!(f.calls.lock().unwrap().is_empty());
}

struct Fixture {
    base: String,
    calls: Arc<Mutex<Vec<RecordedCall>>>,
    task: tokio::task::JoinHandle<()>,
    spider: Spider,
    _folder: tempfile::TempDir,
}

#[tokio::test]
async fn native_http_does_not_forward_source_credentials_to_a_separate_search_origin() {
    let a = Fixture::new().await;
    let b = Fixture::new().await;
    let mut site = a.site();
    site["native"]["searchBaseUrl"] = json!(b.base);
    site["header"] = json!({"Authorization":"Bearer fixture","Cookie":"session=fixture","X-Private":"fixture","User-Agent":"fixture-public-agent","Accept-Language":"zh-CN"});
    a.spider
        .call(
            &site,
            "homeVideo",
            json!({}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    a.spider
        .call(
            &site,
            "search",
            json!({"key":"fixture"}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let left = a.calls.lock().unwrap();
    let right = b.calls.lock().unwrap();
    assert_eq!(left[0].2.get("authorization").unwrap(), "Bearer fixture");
    assert_eq!(left[0].2.get("cookie").unwrap(), "session=fixture");
    for name in ["authorization", "cookie", "x-private"] {
        assert!(
            right[0].2.get(name).is_none(),
            "{name} crossed the configured source origin"
        );
    }
    assert_eq!(
        right[0].2.get("user-agent").unwrap(),
        "fixture-public-agent"
    );
    assert_eq!(right[0].2.get("accept-language").unwrap(), "zh-CN");
}

#[tokio::test]
async fn native_360_keeps_default_and_custom_filters_and_rejects_conflicting_aliases() {
    let f = Fixture::new().await;
    let home = f.call("home", json!({"filter":true})).await;
    for category in ["1", "2", "3", "4"] {
        let filters = home["filters"][category]
            .as_array()
            .expect("every built-in category needs native filters");
        assert!(filters.iter().any(|item| item["key"] == "cat"));
        assert!(filters.iter().any(|item| item["key"] == "rank"));
    }
    let mut site = f.site();
    site["ext"]=json!(json!({"filter":{"2":[{"key":"rank","name":"排序","value":[{"n":"最新","v":"ranklatest"}]}]}}).to_string());
    let custom = f
        .spider
        .call(
            &site,
            "home",
            json!({"filter":true}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(custom["filters"]["2"][0]["name"], "排序");
    for extend in [
        json!({"class":"剧情","cat":"科幻"}),
        json!({"by":"rankhot","rank":"ranklatest"}),
    ] {
        let error = f
            .spider
            .call(
                &f.site(),
                "category",
                json!({"tid":"2","extend":extend}),
                5.0,
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("筛选别名冲突"), "{error:#}");
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Fixture {
    async fn new() -> Self {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().fallback(get({
            let calls = calls.clone();
            move |uri: Uri, Query(q): Query<HashMap<String, String>>, headers: HeaderMap| {
                let calls = calls.clone();
                async move {
                    calls.lock().unwrap().push((uri.path().to_owned(), q.clone(), headers));
                    if uri.path()=="/slow/v1/rank" {
                        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                    }
                    if uri.path()=="/cross/v1/rank" {
                        return axum::response::Redirect::temporary("http://127.0.0.1:1/must-not-connect").into_response();
                    }
                    if uri.path()=="/redirect/v1/rank" {
                        return axum::response::Redirect::temporary("/v1/rank").into_response();
                    }
                    if uri.path()=="/oversize/v1/rank" {
                        return axum::http::Response::builder().body(axum::body::Body::from(vec![b'x';8*1024*1024+1])).unwrap().into_response();
                    }
                    if uri.path()=="/empty/billboard.html" {
                        return ([("Content-Type","text/html")], "<html><title>排行榜</title><body></body></html>").into_response();
                    }
                    if uri.path()=="/challenge/billboard.html" || uri.path()=="/challenge/search" {
                        return ([("Content-Type","text/html")], "<html><title>Just a moment...</title><form id='challenge-form'></form></html>").into_response();
                    }
                    if uri.path()=="/empty/search" {
                        return ([("Content-Type","text/html; charset=utf-8")], "<html><title>搜索结果</title><p>没有匹配的影片</p></html>").into_response();
                    }
                    if uri.path()=="/v1/detail" && q.get("id").is_some_and(|id|id=="long"||id=="repeated") {
                        let value=if let Some(start)=q.get("start") {
                            let start=if q["id"]=="repeated"{1}else{start.parse::<usize>().unwrap()};
                            let end=if q["id"]=="repeated"{200}else{q["end"].parse::<usize>().unwrap()};
                            let rows=(start..=end).map(|n|json!({"playlink_num":n.to_string(),"url":format!("https://media.invalid/{n}?sig=keep")})).collect::<Vec<_>>();
                            json!({"data":{"allepidetail":{"qq":rows}}})
                        }else{
                            json!({"data":{"title":"长剧","playlink_sites":["qq"],"allupinfo":{"qq":201},"allepidetail":{"qq":[]}}})
                        };
                        return axum::Json(value).into_response();
                    }
                    if uri.path()=="/v1/detail" && q.get("id").is_some_and(|id|id=="variety") {
                        return axum::Json(if let Some(year)=q.get("year") {
                            let site=&q["site"];
                            json!({"data":{"defaultepisode":[{"period":format!("{year}0101"),"name":"特辑","url":format!("https://media.invalid/{site}/{year}?sig=keep")}]}})
                        } else {
                            json!({"data":{"ent_id":"variety","title":"年度综艺","playlink_sites":["qq","iqiyi"],"tag":{"2024":{},"2025":{}},"defaultepisode":[]}})
                        }).into_response();
                    }
                    if uri.path() == "/billboard.html" || uri.path().starts_with("/hot/") || uri.path() == "/search" {
                        let id = if q.get("page").is_some_and(|p|p=="2") {"2222"} else {"123456"};
                        return ([("Content-Type","text/html; charset=utf-8")], format!(r#"<div class="item-root"><a class="item cover-link" href="/play/{id}"><img data-src="/poster.jpg" alt="原生影片"></a></div><a rel="next" href="?q=%E6%B5%8B%E8%AF%95&page=2">下一页</a>"#)).into_response();
                    }
                    if uri.path() == "/play/123456" {
                        return ([("Content-Type","text/html; charset=utf-8")], r#"<h1>原生影片</h1><meta property="og:image" content="/poster.jpg"><div class="detail"><h3>分类</h3><h3>2026</h3><h3>中国</h3><h3>演员甲</h3></div><input id="current_id" value="123456"><input id="e_token" value="xAAAAAAAAyyBBBBBBBByyyCCCCCCCCzDDDDDDDD"><input id="mtype" value="movie">"#.to_owned()).into_response();
                    }
                    let value = match uri.path() {
                        "/api/getResN" => {
                            assert_eq!(q["videoId"],"123456");
                            assert_eq!(q["token"],"AAAAAAAABBBBBBBBCCCCCCCCDDDDDDDD");
                            json!({"data":{"list":[{"resData":json!([{"flag":"line-a","url":"第1集$https://media.invalid/a.m3u8?sig=a%2Fb$line-a#第2集$https://media.invalid/b.m3u8$line-a#"}]).to_string()}]}})
                        },
                        "/v1/rank" => json!({"errno":0,"data":[{"id":0,"ent_id":"hot","cat":4,"title":"热门电影","cover":"//images.invalid/hot.jpg"}]}),
                        "/v1/filter/list" => json!({"errno":0,"data":{"current_page":"2","total":36,"movies":[{"id":"series","title":"分类剧","cdncover":"//images.invalid/show.jpg","upinfo":"3"}]}}),
                        "/index" => json!({"data":{"longData":{"total":61,"rows":[{"en_id":"series","cat_id":2,"titleTxt":"庆余年 第二季","cover":"https://images.invalid/search.jpg","cat_name":"电视剧"}]}}}),
                        "/v1/detail" if q.get("site").is_some_and(|s| s == "qq") => json!({"errno":0,"data":{"allepidetail":{"qq":[{"playlink_num":"1","url":"https://v.qq.com/1?sign=a%2Fb&quality=hd"},{"playlink_num":"2","url":"https://v.qq.com/2"},{"playlink_num":"3","url":"https://v.qq.com/3"}]}}}),
                        "/v1/detail" if q.get("site").is_some_and(|s| s == "iqiyi") => json!({"errno":0,"data":{"allepidetail":{"iqiyi":[{"playlink_num":"1","url":"https://www.iqiyi.com/1"}]}}}),
                        "/v1/detail" if q.get("id").is_some_and(|s| s == "movie") => json!({"data":{"ent_id":"movie","title":"电影","playlink_sites":["qq"],"playlinksdetail":{"qq":{"default_url":"https://v.qq.com/movie?keep=query"}}}}),
                        "/v1/detail" => json!({"errno":0,"data":{"ent_id":"series","title":"分类剧","cdncover":"//images.invalid/show.jpg","moviecategory":["剧情"],"actor":["演员甲","演员乙"],"area":["中国"],"director":["导演"],"description":"简介","playlink_sites":["qq","iqiyi"],"allupinfo":{"qq":3,"iqiyi":1},"allepidetail":{"qq":[{"playlink_num":"1","url":"https://v.qq.com/1?sign=a%2Fb&quality=hd"}]}}}),
                        _ => json!({"errno":404,"msg":"unexpected request"}),
                    };
                    axum::Json(value).into_response()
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
            task,
            spider,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"native-360","sourceId":"fixture","spiderClass":"com.github.catvod.spider.SP360","jar":"missing-native-must-not-read.jar","native":{"baseUrl":self.base,"searchBaseUrl":self.base},"header":{"X-Fixture":"native"}})
    }
    async fn call(&self, method: &str, params: Value) -> Value {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn native_360_uses_http_without_loading_a_jar_and_keeps_pagination() {
    let f = Fixture::new().await;
    let home = f.call("home", json!({"filter":true})).await;
    assert_eq!(home["class"][0]["type_id"], "1");
    let hot = f.call("homeVideo", json!({})).await;
    assert_eq!(hot["list"][0]["vod_id"], "4_hot");
    let category = f.call("category", json!({"tid":"2","pg":2,"extend":{"class":"剧情","area":"中国","actor":"演员 甲","by":"rankhot"}})).await;
    assert_eq!(category["page"], 2);
    assert_eq!(category["total"], 36);
    assert_eq!(category["list"][0]["vod_id"], "2_series");
    let search = f
        .call("search", json!({"key":"庆余年 第二季","pg":3}))
        .await;
    assert_eq!(search["page"], 3);
    assert_eq!(search["list"][0]["vod_id"], "2_series");
    let calls = f.calls.lock().unwrap();
    let (_, q, h) = calls
        .iter()
        .find(|(p, _, _)| p == "/v1/filter/list")
        .unwrap();
    assert_eq!(q["pageno"], "2");
    assert_eq!(q["cat"], "剧情");
    assert_eq!(q["act"], "演员 甲");
    assert_eq!(h["x-fixture"], "native");
    let (_, q, _) = calls.iter().find(|(p, _, _)| p == "/index").unwrap();
    assert_eq!(q["kw"], "庆余年 第二季");
    assert_eq!(q["pageno"], "3");
}

#[tokio::test]
async fn native_ikanbot_uses_html_token_and_paginated_search_without_script_execution() {
    let f = Fixture::new().await;
    let site = json!({"key":"ikanbot-fixture","spiderClass":"com.github.catvod.spider.Ikanbot","ext":f.base,"jar":"missing-native-must-not-read.jar"});
    let call = async |method, params| {
        f.spider
            .call(&site, method, params, 5.0, &CancellationToken::new())
            .await
            .unwrap()
    };
    let home = call("home", json!({"filter":true})).await;
    assert_eq!(home["class"][0]["type_name"], "热门电影");
    assert_eq!(home["list"][0]["vod_id"], "123456");
    let search = call("search", json!({"key":"测试","pg":2})).await;
    assert_eq!(search["page"], 2);
    assert_eq!(search["list"][0]["vod_id"], "2222");
    let category = call("category", json!({"tid":"/index-movie-热门","pg":2})).await;
    assert_eq!(category["list"][0]["vod_name"], "原生影片");
    let detail = call("detail", json!({"ids":["123456"]})).await;
    assert_eq!(detail["list"][0]["vod_play_from"], "line-a");
    assert_eq!(
        detail["list"][0]["vod_play_url"],
        "第1集$https://media.invalid/a.m3u8?sig=a%2Fb#第2集$https://media.invalid/b.m3u8"
    );
    let player = call(
        "player",
        json!({"id":"https://media.invalid/a.m3u8?sig=a%2Fb"}),
    )
    .await;
    assert_eq!(player["parse"], 0);
    assert_eq!(player["url"], "https://media.invalid/a.m3u8?sig=a%2Fb");
}

#[tokio::test]
async fn native_360_detail_loads_every_line_and_preserves_signed_episode_urls() {
    let f = Fixture::new().await;
    let detail = f.call("detail", json!({"ids":["2_series"]})).await;
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_actor"], "演员甲/演员乙");
    assert_eq!(vod["vod_play_from"], "qq$$$iqiyi");
    let lines = vod["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .collect::<Vec<_>>();
    assert_eq!(lines[0].split('#').count(), 3);
    assert!(lines[0].contains("https://v.qq.com/1?sign=a%2Fb&quality=hd"));
    assert!(lines[1].contains("https://www.iqiyi.com/1"));
    let player = f
        .call(
            "player",
            json!({"flag":"qq","id":"https://v.qq.com/1?sign=a%2Fb&quality=hd"}),
        )
        .await;
    assert_eq!(player["parse"], 1);
    assert_eq!(player["url"], "https://v.qq.com/1?sign=a%2Fb&quality=hd");
    let movie = f.call("detail", json!({"ids":["1_movie"]})).await;
    assert!(
        movie["list"][0]["vod_play_url"]
            .as_str()
            .unwrap()
            .contains("movie?keep=query")
    );
}

#[tokio::test]
async fn matched_native_failures_do_not_fall_back_to_java() {
    let f = Fixture::new().await;
    let error = f
        .spider
        .call(
            &f.site(),
            "proxy",
            json!({"url":"https://private.invalid"}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("不支持"), "{error:#}");
    let cancel = CancellationToken::new();
    cancel.cancel();
    let error = f
        .spider
        .call(&f.site(), "search", json!({"key":"cancel"}), 5.0, &cancel)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("取消"));
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn native_360_variety_loads_all_years_for_every_line() {
    let f = Fixture::new().await;
    let detail = f.call("detail", json!({"ids":["3_variety"]})).await;
    assert_eq!(detail["list"][0]["vod_play_from"], "qq$$$iqiyi");
    let urls = detail["list"][0]["vod_play_url"].as_str().unwrap();
    assert!(urls.contains("https://media.invalid/qq/2025?sig=keep"));
    assert!(urls.contains("https://media.invalid/iqiyi/2024?sig=keep"));
    assert_eq!(urls.matches("特辑").count(), 4);
}

#[tokio::test]
async fn native_360_long_series_requires_distinct_complete_episode_pages() {
    let f = Fixture::new().await;
    let detail = f.call("detail", json!({"ids":["2_long"]})).await;
    let urls = detail["list"][0]["vod_play_url"].as_str().unwrap();
    assert_eq!(urls.split('#').count(), 201);
    assert!(urls.contains("第201集$https://media.invalid/201?sig=keep"));
    let error = f
        .spider
        .call(
            &f.site(),
            "detail",
            json!({"ids":["2_repeated"]}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("重复"), "{error:#}");
}

#[tokio::test]
async fn native_ikanbot_rejects_empty_home_and_challenges_but_accepts_empty_search() {
    let f = Fixture::new().await;
    for (prefix, method, expected) in [
        ("empty", "home", "首页"),
        ("challenge", "homeVideo", "验证"),
        ("challenge", "search", "验证"),
    ] {
        let site = json!({"key":format!("ikanbot-{prefix}"),"spiderClass":"com.github.catvod.spider.Ikanbot","native":{"baseUrl":format!("{}/{prefix}/",f.base)}});
        let error = f
            .spider
            .call(
                &site,
                method,
                json!({"key":"测试"}),
                5.0,
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains(expected), "{error:#}");
    }
    let site = json!({"key":"ikanbot-empty","spiderClass":"com.github.catvod.spider.Ikanbot","native":{"baseUrl":format!("{}/empty/",f.base)}});
    let result = f
        .spider
        .call(
            &site,
            "search",
            json!({"key":"不存在的影片"}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result["list"], json!([]));
}

#[tokio::test]
async fn native_http_redirect_budget_and_lifecycle_are_explicit() {
    let f = Fixture::new().await;
    for (prefix, expected) in [("cross", "跨域"), ("oversize", "8MB")] {
        let mut site = f.site();
        site["native"]["baseUrl"] = json!(format!("{}/{prefix}/", f.base));
        let error = f
            .spider
            .call(
                &site,
                "homeVideo",
                json!({}),
                5.0,
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains(expected), "{error:#}");
    }
    let mut site = f.site();
    site["native"]["baseUrl"] = json!(format!("{}/redirect/", f.base));
    let result = f
        .spider
        .call(
            &site,
            "homeVideo",
            json!({}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result["list"][0]["vod_id"], "4_hot");
    let initialized = f.call("init", json!({})).await;
    assert_eq!(initialized["manifest"]["runtime"], "rust-native");
    assert_eq!(f.call("destroy", json!({})).await["destroyed"], true);
    assert_eq!(f.call("destroy", json!({})).await["destroyed"], false);
}

#[tokio::test]
async fn native_cancel_aborts_an_inflight_http_request() {
    let f = Fixture::new().await;
    let mut site = f.site();
    site["native"]["baseUrl"] = json!(format!("{}/slow/", f.base));
    let token = CancellationToken::new();
    let cancel = token.clone();
    let cancellation = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        cancel.cancel();
    });
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        f.spider.call(&site, "homeVideo", json!({}), 5.0, &token),
    )
    .await
    .unwrap()
    .unwrap_err();
    cancellation.await.unwrap();
    assert!(result.to_string().contains("取消"));
}

#[tokio::test]
async fn native_destroy_cancels_requests_owned_by_the_destroyed_instance() {
    let f = Fixture::new().await;
    let mut site = f.site();
    site["native"]["baseUrl"] = json!(format!("{}/slow/", f.base));
    let token = CancellationToken::new();
    let request = f.spider.call(&site, "homeVideo", json!({}), 5.0, &token);
    let destroy = async {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        let result = f
            .spider
            .call(&site, "destroy", json!({}), 5.0, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(result["destroyed"], true);
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(request, destroy)
    })
    .await
    .expect("destroy must cancel its inflight request");
    assert!(result.unwrap_err().to_string().contains("销毁"));
}
