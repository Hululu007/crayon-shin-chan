use axum::{
    Router,
    body::Body,
    http::{HeaderMap, StatusCode, Uri},
    response::IntoResponse,
    routing::get,
};
use crayon_core::{
    accounts::{Accounts, Provider},
    catalogue::Catalogue,
    http::Net,
    media::Media,
    sources::Sources,
    spider::{Spider, native_manifest, native_supported},
    storage::Store,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

type Call = (String, HashMap<String, String>, HeaderMap);
struct Fixture {
    base: String,
    calls: Arc<Mutex<Vec<Call>>>,
    responses: Arc<Mutex<HashMap<String, Value>>>,
    task: tokio::task::JoinHandle<()>,
    spider: Spider,
    _folder: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Fixture {
    async fn new() -> Self {
        let f = Self::untrusted().await;
        f.spider
            .store
            .allow_loopback_account_origin(&f.base)
            .unwrap();
        f
    }
    async fn untrusted() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let responses = Arc::new(Mutex::new(HashMap::<String, Value>::new()));
        let app = Router::new().fallback(get({
            let calls = calls.clone(); let responses = responses.clone();
            move |uri: Uri, headers: HeaderMap| { let calls = calls.clone(); let responses = responses.clone(); async move {
                let q = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).into_owned().collect::<HashMap<_,_>>();
                calls.lock().unwrap().push((uri.path().to_owned(), q, headers));
                if let Some(payload) = responses.lock().unwrap().get(uri.path()).cloned() { return axum::Json(payload).into_response(); }
                let payload = match uri.path() {
                    "/x/frontend/finger/spi"|"/slow/x/frontend/finger/spi"|"/redirect/x/frontend/finger/spi" => json!({"code":0,"data":{"b_3":"anonymous-fixture-3","b_4":"anonymous-fixture-4"}}),
                    "/home.json" => json!({"class":[{"type_id":"动画","type_name":"动画片"},{"type_id":"123/{pg}","type_name":"UP主"}],"filters":{"动画":[{"key":"tid","name":"主题","value":[{"n":"全部","v":""}]}]}}),
                    "/cookie.txt" => return "session=remote-fixture".into_response(),
                    "/empty-cookie.txt" => return "".into_response(),
                    "/large-cookie.txt" => return format!("session={}","x".repeat(16*1024)).into_response(),
                    "/redirect/x/web-interface/popular" => return (StatusCode::FOUND,[("Location","https://untrusted.invalid/private")]).into_response(),
                    "/cdn/video.m4s"|"/cdn/audio.m4s" => return axum::http::Response::builder().status(StatusCode::PARTIAL_CONTENT).header("Content-Type",if uri.path().contains("video"){"video/mp4"}else{"audio/mp4"}).header("Accept-Ranges","bytes").header("Content-Range","bytes 0-15/256").header("Content-Length","16").body(Body::from(vec![0u8;16])).unwrap().into_response(),
                    "/cdn/part1.flv" => return (StatusCode::FOUND,[("Location","/cdn/final1.flv?sig=redirect%2Fraw")]).into_response(),
                    "/cdn/final1.flv"|"/cdn/part2.flv" => return axum::http::Response::builder().status(StatusCode::PARTIAL_CONTENT).header("Content-Type","video/x-flv").header("Accept-Ranges","bytes").header("Content-Range","bytes 16-31/4096").header("Content-Length","16").body(Body::from(vec![if uri.path().contains("final1"){0x11u8}else{0x22u8};16])).unwrap().into_response(),
                    "/cdn/untrusted.flv" => return (StatusCode::FOUND,[("Location","http://untrusted.invalid/media.flv")]).into_response(),
                    "/cdn/credentials.flv" => return (StatusCode::FOUND,[("Location","http://user:secret@127.0.0.1/part.flv")]).into_response(),
                    "/x/web-interface/nav" => json!({"code":0,"data":{"isLogin":false,"vipStatus":0,"wbi_img":{"img_url":"https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png","sub_url":"https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"}}}),
                    "/x/web-interface/popular" => json!({"code":0,"data":{"list":[card()],"no_more":false}}),
                    "/x/web-interface/search/type" => json!({"code":0,"data":{"result":[card()],"numPages":3,"numResults":5,"pagesize":2}}),
                    "/x/space/wbi/arc/search" => json!({"code":0,"data":{"list":{"vlist":[card()]},"page":{"count":31,"ps":30,"pn":2}}}),
                    "/x/web-interface/view" => json!({"code":0,"data":{"aid":42,"bvid":"BV1fixture","cid":100,"title":"测试合集","pic":"//i0.hdslb.com/cover.jpg","tname":"动画","desc":"剧情","duration":125,"owner":{"name":"作者甲","mid":7},"rights":{"pay":0},"pages":[{"cid":100,"part":"第一部分","page":1},{"cid":101,"part":"第二部分","page":2}]}}),
                    "/x/player/playurl" => play(),
                    "/x/web-interface/archive/related" => json!({"code":0,"data":[{"aid":43,"cid":102,"title":"相关视频"}]}),
                    "/slow/x/web-interface/popular" => { tokio::time::sleep(std::time::Duration::from_secs(3)).await; json!({"code":0,"data":{"list":[]}}) },
                    _ => return (StatusCode::NOT_FOUND, "missing fixture").into_response(),
                };
                axum::Json(payload).into_response()
            }}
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
            task,
            spider,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"bili-fixture","spiderClass":"com.github.catvod.spider.Bili","jar":"missing-must-not-be-loaded.jar","native":{"baseUrl":self.base},"ext":{"cookie":"","type":"动画#纪录片"}})
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
            .await
    }
}
fn card() -> Value {
    json!({"aid":42,"bvid":"BV1fixture","title":"<em class='keyword'>测试</em>视频","pic":"//i0.hdslb.com/cover.jpg","duration":"02:05"})
}
fn play() -> Value {
    let media = |id, kind, codec| json!({"id":id,"baseUrl":format!("https://upos.bilivideo.com/{kind}.m4s?sig=a%2Fb&token=fixture"),"bandwidth":300000,"mimeType":format!("{kind}/mp4"),"codecs":codec,"width":1280,"height":720,"frameRate":"30","sar":"1:1","startWithSap":1,"SegmentBase":{"indexRange":"100-199","Initialization":"0-99"}});
    json!({"code":0,"data":{"quality":32,"accept_quality":[80,32,16],"accept_description":["1080P","480P","360P"],"dash":{"duration":125,"minBufferTime":1.5,"video":[media(32,"video","avc1.64001f")],"audio":[media(30280,"audio","mp4a.40.2")]}}})
}

#[tokio::test]
async fn saved_account_rejects_untrusted_endpoint_before_network() {
    let f = Fixture::untrusted().await;
    Accounts::new(f.spider.store.clone())
        .set_primary(Provider::Bili, "SESSDATA=private-saved-account")
        .unwrap();
    let result = f.call("homeVideo", json!({})).await;
    assert!(
        f.calls.lock().unwrap().iter().all(|(_, _, headers)| {
            headers
                .get("cookie")
                .is_none_or(|value| !value.to_str().unwrap().contains("private-saved-account"))
        }),
        "saved Bili account reached a subscription endpoint"
    );
    assert!(result.is_err());
}

#[tokio::test]
async fn bili_registers_only_exact_class_and_reads_configured_home_filters() {
    let f = Fixture::new().await;
    let mut site = f.site();
    assert!(native_supported(&site));
    let manifest = native_manifest(&site).unwrap();
    assert_eq!(manifest["id"], "bili");
    assert_eq!(manifest["liveVerified"], false);
    for class in [
        "com.github.catvod.spider.Bilibili",
        "com.github.catvod.spider.BiliBili",
        "com.github.catvod.spider.BiliLive",
    ] {
        let mut other = site.clone();
        other["spiderClass"] = json!(class);
        assert!(!native_supported(&other));
    }
    site["ext"] =
        json!({"cookie":format!("{}/cookie.txt",f.base),"json":format!("{}/home.json",f.base)});
    let home = f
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
    assert_eq!(home["class"][1]["type_id"], "123/{pg}");
    assert_eq!(home["filters"]["动画"][0]["key"], "tid");
    assert!(
        f.calls
            .lock()
            .unwrap()
            .iter()
            .all(|(path, _, _)| path != "/cookie.txt")
    );
    let home = f
        .spider
        .call(
            &site,
            "home",
            json!({"filter":false}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(home.get("filters").is_none());
    let home = f.call("home", json!({})).await.unwrap();
    assert_eq!(home["class"].as_array().unwrap().len(), 2);
    assert_eq!(home["filters"]["动画"][0]["key"], "order");
}

#[tokio::test]
async fn bili_preserves_search_keywords_filters_and_exact_pagination() {
    let f = Fixture::new().await;
    let popular = f.call("homeVideo", json!({})).await.unwrap();
    assert_eq!(popular["list"][0]["vod_id"], "BV1fixture@42");
    assert_eq!(popular["list"][0]["vod_name"], "测试视频");
    assert_eq!(
        popular["list"][0]["vod_pic"],
        "https://i0.hdslb.com/cover.jpg"
    );
    let category=f.call("category",json!({"tid":"动画 +&/#","pg":2,"extend":{"tid":"长片","order":"pubdate","duration":"4"}})).await.unwrap();
    assert_eq!(category["page"], 2);
    assert_eq!(category["pagecount"], 3);
    assert_eq!(category["total"], 5);
    let search = f
        .call("search", json!({"key":"搜索 +&/#","pg":3}))
        .await
        .unwrap();
    assert_eq!(search["page"], 3);
    let calls = f.calls.lock().unwrap();
    let search_calls = calls
        .iter()
        .filter(|(path, _, _)| path.ends_with("/search/type"))
        .collect::<Vec<_>>();
    assert_eq!(search_calls[0].1["keyword"], "动画 +&/# 长片");
    assert_eq!(search_calls[0].1["order"], "pubdate");
    assert_eq!(search_calls[0].1["duration"], "4");
    assert_eq!(search_calls[1].1["keyword"], "搜索 +&/#");
    assert_eq!(search_calls[1].1["page"], "3");
    assert!(calls.iter().all(|(_, _, headers)| {
        headers
            .get("referer")
            .is_some_and(|v| v == "https://www.bilibili.com/")
    }));
}

#[tokio::test]
async fn bili_up_category_fetches_nav_and_signs_wbi_before_request() {
    let f = Fixture::new().await;
    let category = f
        .call("category", json!({"tid":"123/{pg}","pg":2}))
        .await
        .unwrap();
    assert_eq!(category["pagecount"], 2);
    assert_eq!(category["total"], 31);
    let calls = f.calls.lock().unwrap();
    assert!(
        calls
            .iter()
            .position(|(path, _, _)| path == "/x/web-interface/nav")
            .unwrap()
            < calls
                .iter()
                .position(|(path, _, _)| path == "/x/space/wbi/arc/search")
                .unwrap()
    );
    let q = &calls
        .iter()
        .find(|(path, _, _)| path == "/x/space/wbi/arc/search")
        .unwrap()
        .1;
    assert_eq!(q["mid"], "123");
    assert_eq!(q["pn"], "2");
    assert_eq!(q["ps"], "30");
    let wts = q["wts"].parse::<u64>().unwrap();
    assert!(wts > 1_700_000_000);
    // Fixed upstream WBI key vector; expected digest is independent of adapter internals.
    assert_eq!(
        q["w_rid"],
        format!(
            "{:x}",
            md5::compute(format!(
                "mid=123&pn=2&ps=30&wts={wts}ea1db124af3c7062474693fa704f4ff8"
            ))
        )
    );
}

#[tokio::test]
async fn bili_detail_keeps_all_parts_related_line_and_permission_limited_dash_audio_video() {
    let f = Fixture::new().await;
    let detail = f
        .call("detail", json!({"ids":["BV1fixture@42"]}))
        .await
        .unwrap();
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_name"], "测试合集");
    assert_eq!(vod["vod_play_from"], "B站$$$相关");
    let lines = vod["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .collect::<Vec<_>>();
    assert_eq!(lines[0].split('#').count(), 2);
    assert!(lines[0].contains("第二部分$42+101+32:16+480P:360P"));
    assert!(lines[1].contains("相关视频$43+102+32:16+480P:360P"));
    let id = lines[0]
        .split('#')
        .next()
        .unwrap()
        .split_once('$')
        .unwrap()
        .1;
    let result = f.call("player", json!({"id":id})).await.unwrap();
    assert_eq!(result["parse"], 0);
    assert_eq!(result["type"], "mpd");
    assert_eq!(result["url"], "");
    assert_eq!(result["quality"], 32);
    assert_eq!(
        result["danmaku"],
        "https://api.bilibili.com/x/v1/dm/list.so?oid=100"
    );
    let xml = result["dashManifest"].as_str().unwrap();
    let doc = roxmltree::Document::parse(xml).unwrap();
    assert_eq!(doc.root_element().attribute("type"), Some("static"));
    let tracks = doc
        .descendants()
        .filter(|node| node.has_tag_name("Representation"))
        .collect::<Vec<_>>();
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0].attribute("mimeType"), Some("video/mp4"));
    assert_eq!(tracks[1].attribute("mimeType"), Some("audio/mp4"));
    assert_eq!(
        doc.descendants()
            .filter(|node| node.has_tag_name("Initialization"))
            .count(),
        2
    );
    assert!(xml.contains("sig=a%2Fb&amp;token=fixture"));
    assert!(result["header"].get("Cookie").is_none());
    assert!(result["header"].get("Authorization").is_none());
    assert_eq!(
        f.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _, _)| path == "/x/web-interface/archive/related")
            .count(),
        1
    );
}

#[tokio::test]
async fn bili_supports_single_progressive_url_and_complete_ordered_flv_segments() {
    let f = Fixture::new().await;
    let single = json!({"code":0,"data":{"quality":32,"durl":[{"url":"https://upos.bilivideo.com/video.mp4?sig=a%2Fb"}]}});
    f.responses
        .lock()
        .unwrap()
        .insert("/x/player/playurl".into(), single.clone());
    let result = f
        .call("player", json!({"id":"42+100+32+480P"}))
        .await
        .unwrap();
    assert_eq!(
        result["url"],
        "https://upos.bilivideo.com/video.mp4?sig=a%2Fb"
    );
    assert!(result.get("dashManifest").is_none());
    let multiple = json!({"code":0,"data":{"quality":32,"format":"flv720","timelength":30001,"durl":[
        {"order":2,"length":20000,"size":2048,"url":"https://upos.bilivideo.com/part2.flv?sig=two%2Fraw"},
        {"order":1,"length":10000,"size":1024,"url":"https://upos.bilivideo.com/part1.flv?sig=one%2Fraw"}
    ]}});
    f.responses
        .lock()
        .unwrap()
        .insert("/x/player/playurl".into(), multiple);
    let result = f
        .call("player", json!({"id":"42+100+32+480P"}))
        .await
        .unwrap();
    assert_eq!(result["url"], "");
    assert_eq!(result["type"], "flv");
    assert_eq!(result["flvSegments"]["duration"], 30000);
    assert_eq!(
        result["flvSegments"]["segments"].as_array().unwrap().len(),
        2
    );
    assert_eq!(result["flvSegments"]["segments"][0]["order"], 1);
    assert_eq!(
        result["flvSegments"]["segments"][1]["url"],
        "https://upos.bilivideo.com/part2.flv?sig=two%2Fraw"
    );
    assert!(result["header"].get("Cookie").is_none());
    assert!(result["header"].get("Authorization").is_none());
}

#[tokio::test]
async fn bili_flv_multipart_reaches_every_proxied_segment_range_and_revokes_with_its_owner() {
    for revoke in ["player", "adapter", "stop"] {
        let fixture = Fixture::new().await;
        let payload = json!({"code":0,"data":{"quality":32,"format":"flv","timelength":30000,"durl":[
            {"order":2,"length":20000,"size":4096,"url":format!("{}/cdn/part2.flv?sig=two%2Fraw",fixture.base)},
            {"order":1,"length":10000,"size":4096,"url":format!("{}/cdn/part1.flv?sig=one%2Fraw",fixture.base)}
        ]}});
        fixture
            .responses
            .lock()
            .unwrap()
            .insert("/x/player/playurl".into(), payload);
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        store.write("sources", &json!([{"id":"s","enabled":true,"url":format!("{}/config",fixture.base),"raw":{"sites":[{"key":"bili","name":"Bili fixture","type":3,"api":"csp_Bili","ext":{"cookie":"session=api-only"},"header":{"Cookie":"session=source-only","Authorization":"Bearer source-only"},"native":{"baseUrl":fixture.base}}]}}])).unwrap();
        let sources = Arc::new(Sources::new(store).unwrap());
        let site = sources.sites().unwrap().remove(0);
        let media = Arc::new(Media::new(Arc::new(Catalogue::new(sources))).unwrap());
        let result = media
            .resolve(
                &crayon_core::spider::make_url(
                    site["key"].as_str().unwrap(),
                    "B站",
                    "42+100+32+480P",
                ),
                &json!({"siteKey":site["key"]}),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result["kind"], "flv");
        assert!(!result.to_string().contains("sig="));
        assert!(!result.to_string().contains("source-only"));
        assert!(result.get("flvSegments").is_none());
        let address = result["url"].as_str().unwrap();
        let proxy = media.start_proxy().await.unwrap();
        let source = media
            .flv_source(address, &proxy, "player")
            .unwrap()
            .unwrap();
        assert_eq!(source["duration"], 30000);
        assert_eq!(source["segments"][0]["duration"], 10000);
        assert_eq!(source["segments"][1]["duration"], 20000);
        assert!(!source.to_string().contains("sig="));
        assert!(!source.to_string().contains(&fixture.base));
        assert!(media.flv_source(address, &proxy, "other-player").is_err());
        let client = reqwest::Client::new();
        assert_eq!(
            client
                .get(proxy.url(address))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        for (index, byte) in [(0, 0x11u8), (1, 0x22u8)] {
            let local = source["segments"][index]["url"].as_str().unwrap();
            let response = client
                .get(local)
                .header("Range", "bytes=16-31")
                .header("Cookie", "browser=private")
                .header("Authorization", "Bearer browser-only")
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
            assert_eq!(response.headers()["content-range"], "bytes 16-31/4096");
            assert_eq!(response.headers()["accept-ranges"], "bytes");
            assert!(!response.headers().contains_key("x-crayon-media-url"));
            assert_eq!(response.bytes().await.unwrap().as_ref(), &[byte; 16]);
            let head = client
                .head(local)
                .header("Range", "bytes=16-31")
                .send()
                .await
                .unwrap();
            assert_eq!(head.status(), StatusCode::PARTIAL_CONTENT);
            assert_eq!(head.headers()["content-length"], "16");
            assert!(head.bytes().await.unwrap().is_empty());
        }
        {
            let calls = fixture.calls.lock().unwrap();
            let parts = calls
                .iter()
                .filter(|(path, _, _)| path.starts_with("/cdn/"))
                .collect::<Vec<_>>();
            assert_eq!(parts.len(), 6);
            for (_, _, headers) in parts {
                assert_eq!(headers["range"], "bytes=16-31");
                assert_eq!(headers["referer"], "https://www.bilibili.com/");
                assert!(!headers.contains_key("cookie"));
                assert!(!headers.contains_key("authorization"));
            }
        }
        let local = source["segments"][0]["url"].as_str().unwrap();
        let calls_before = fixture.calls.lock().unwrap().len();
        let mut ambiguous = url::Url::parse(local).unwrap();
        ambiguous.query_pairs_mut().append_pair("native", "other");
        assert_eq!(
            client.get(ambiguous).send().await.unwrap().status(),
            StatusCode::BAD_GATEWAY
        );
        for range in ["bytes=0-1,3-4", "bytes=4096-", "bytes=-0", "bytes=5-1"] {
            assert_eq!(
                client
                    .get(local)
                    .header("Range", range)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::BAD_GATEWAY
            );
        }
        assert_eq!(fixture.calls.lock().unwrap().len(), calls_before);
        match revoke {
            "player" => media.release_flv_session("player").unwrap(),
            "adapter" => {
                media
                    .catalogue
                    .spider
                    .call(&site, "destroy", json!({}), 5.0, &CancellationToken::new())
                    .await
                    .unwrap();
            }
            _ => {
                media.catalogue.spider.stop().await.unwrap();
            }
        }
        assert_eq!(
            client.get(local).send().await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        assert!(media.flv_source(address, &proxy, "player").is_err());
        assert_eq!(fixture.calls.lock().unwrap().len(), calls_before);
    }
}

#[tokio::test]
async fn bili_flv_redirects_cannot_escape_the_session_authorization() {
    let fixture = Fixture::new().await;
    for path in ["untrusted", "credentials"] {
        let calls_before = fixture
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _, _)| path.starts_with("/cdn/"))
            .count();
        let payload = json!({"code":0,"data":{"quality":32,"format":"flv","timelength":30000,"durl":[
            {"order":1,"length":10000,"size":4096,"url":format!("{}/cdn/{path}.flv",fixture.base)},
            {"order":2,"length":20000,"size":4096,"url":format!("{}/cdn/part2.flv",fixture.base)}
        ]}});
        fixture
            .responses
            .lock()
            .unwrap()
            .insert("/x/player/playurl".into(), payload);
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        store.write("sources",&json!([{"id":"s","enabled":true,"url":format!("{}/config",fixture.base),"raw":{"sites":[{"key":"bili","name":"Bili fixture","type":3,"api":"csp_Bili","native":{"baseUrl":fixture.base}}]}}])).unwrap();
        let sources = Arc::new(Sources::new(store).unwrap());
        let site = sources.sites().unwrap().remove(0);
        let media = Arc::new(Media::new(Arc::new(Catalogue::new(sources))).unwrap());
        let result = media
            .resolve(
                &crayon_core::spider::make_url(
                    site["key"].as_str().unwrap(),
                    "B站",
                    "42+100+32+480P",
                ),
                &json!({}),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        let proxy = media.start_proxy().await.unwrap();
        let source = media
            .flv_source(result["url"].as_str().unwrap(), &proxy, "s")
            .unwrap()
            .unwrap();
        let response = reqwest::get(source["segments"][0]["url"].as_str().unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert!(!response.text().await.unwrap().contains("secret"));
        let calls = fixture.calls.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .filter(|(path, _, _)| path.starts_with("/cdn/"))
                .count(),
            calls_before + 1
        );
    }
}

#[tokio::test]
async fn bili_fails_on_api_errors_missing_shapes_and_paid_or_drm_data_without_echoing_secrets() {
    let f = Fixture::new().await;
    for (payload, expected) in [
        (
            json!({"code":-101,"message":"PRIVATE_COOKIE_OR_URL"}),
            "登录",
        ),
        (json!({"code":-412}), "风控"),
        (json!({"code":0,"data":{}}), "数组"),
        (json!({"data":{"result":[]}}), "code"),
    ] {
        f.responses
            .lock()
            .unwrap()
            .insert("/x/web-interface/search/type".into(), payload);
        let error = f.call("search", json!({"key":"测试"})).await.unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("PRIVATE_COOKIE_OR_URL"));
    }
    f.responses.lock().unwrap().insert(
        "/x/web-interface/view".into(),
        json!({"code":0,"data":{"rights":{"pay":1}}}),
    );
    assert!(
        format!(
            "{:#}",
            f.call("detail", json!({"ids":["BV1fixture@42"]}))
                .await
                .unwrap_err()
        )
        .contains("付费")
    );
    for (field, value, expected) in [
        ("is_preview", json!(1), "试看"),
        ("is_drm", json!(1), "DRM"),
        ("need_login", json!(true), "登录"),
    ] {
        let mut payload = play();
        payload["data"][field] = value;
        f.responses
            .lock()
            .unwrap()
            .insert("/x/player/playurl".into(), payload);
        assert!(
            format!(
                "{:#}",
                f.call("player", json!({"id":"42+100+32+480P"}))
                    .await
                    .unwrap_err()
            )
            .contains(expected)
        );
    }
}

#[tokio::test]
async fn bili_rejects_incomplete_dash_foreign_media_ranges_and_resource_overflow() {
    let f = Fixture::new().await;
    let mut cases = Vec::new();
    let mut payload = play();
    payload["data"]["dash"]["audio"] = json!([]);
    cases.push((payload, "音频"));
    let mut payload = play();
    payload["data"]["dash"]["video"][0]["baseUrl"] = json!("https://untrusted.invalid/video.m4s");
    cases.push((payload, "CDN"));
    let mut payload = play();
    payload["data"]["dash"]["video"][0]["baseUrl"] =
        json!("https://secret:credential@upos.bilivideo.com/video.m4s");
    cases.push((payload, "凭据"));
    let mut payload = play();
    payload["data"]["dash"]["video"][0]["SegmentBase"]["indexRange"] = json!("200-100");
    cases.push((payload, "范围"));
    let mut payload = play();
    let video = payload["data"]["dash"]["video"][0].clone();
    payload["data"]["dash"]["video"] = json!(vec![video; 65]);
    cases.push((payload, "资源预算"));
    let mut payload = play();
    payload["data"]["dash"]["video"][0]["ContentProtection"] =
        json!({"schemeIdUri":"urn:uuid:drm"});
    cases.push((payload, "DRM"));
    for (payload, expected) in cases {
        f.responses
            .lock()
            .unwrap()
            .insert("/x/player/playurl".into(), payload);
        let error = format!(
            "{:#}",
            f.call("player", json!({"id":"42+100+32+480P"}))
                .await
                .unwrap_err()
        );
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("secret:credential"));
    }
    f.responses.lock().unwrap().insert(
        "/x/web-interface/popular".into(),
        json!({"code":0,"data":{"list":vec![card();513]}}),
    );
    assert!(
        format!("{:#}", f.call("homeVideo", json!({})).await.unwrap_err()).contains("资源预算")
    );
}

#[tokio::test]
async fn bili_scopes_configured_and_remote_cookies_to_the_api_origin_and_caches_secret_resource() {
    let api = Fixture::new().await;
    let config = Fixture::new().await;
    let mut site = api.site();
    site["ext"] = json!({"cookie":format!("{}/cookie.txt",config.base),"json":format!("{}/home.json",config.base)});
    site["header"] = json!({"Cookie":"session=source-private","Authorization":"Bearer source-private","X-Private":"source-private","User-Agent":"bili-fixture-agent"});
    for method in ["home", "homeVideo", "homeVideo"] {
        api.spider
            .call(&site, method, json!({}), 5.0, &CancellationToken::new())
            .await
            .unwrap();
    }
    {
        let calls = config.calls.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .filter(|(path, _, _)| path == "/cookie.txt")
                .count(),
            1
        );
        for (_, _, headers) in calls.iter() {
            for key in ["cookie", "authorization", "x-private", "referer"] {
                assert!(headers.get(key).is_none(), "{key} escaped API origin");
            }
            assert_eq!(headers["user-agent"], "bili-fixture-agent");
        }
    }
    assert_eq!(
        api.calls.lock().unwrap()[0].2["cookie"],
        "session=source-private"
    );
    site["header"].as_object_mut().unwrap().remove("Cookie");
    api.spider
        .call(
            &site,
            "homeVideo",
            json!({}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        api.calls.lock().unwrap().last().unwrap().2["cookie"],
        "session=remote-fixture"
    );
    let result = api
        .spider
        .call(
            &site,
            "player",
            json!({"id":"42+100+32+480P"}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let serialized = result.to_string();
    assert!(!serialized.contains("source-private"));
    assert!(!serialized.contains("remote-fixture"));
}

#[tokio::test]
async fn bili_rejects_invalid_parameters_cookie_budget_and_cross_origin_redirect() {
    let f = Fixture::new().await;
    for (method, params) in [
        ("category", json!({"tid":"x","pg":0})),
        ("category", json!({"tid":"../private/{pg}"})),
        (
            "category",
            json!({"tid":"x","extend":{"order":"bad&inject=true"}}),
        ),
        ("search", json!({"key":""})),
        ("detail", json!({"ids":["https://private.invalid"]})),
        ("player", json!({"id":"42+0+32+480P"})),
    ] {
        assert!(f.call(method, params).await.is_err());
    }
    assert!(f.calls.lock().unwrap().is_empty());
    let mut site = f.site();
    site["ext"]["cookie"] = json!(format!("{}/large-cookie.txt", f.base));
    assert!(
        format!(
            "{:#}",
            f.spider
                .call(
                    &site,
                    "homeVideo",
                    json!({}),
                    5.0,
                    &CancellationToken::new()
                )
                .await
                .unwrap_err()
        )
        .contains("上限")
    );
    let mut site = f.site();
    site["native"]["baseUrl"] = json!(format!("{}/redirect/", f.base));
    assert!(
        format!(
            "{:#}",
            f.spider
                .call(
                    &site,
                    "homeVideo",
                    json!({}),
                    5.0,
                    &CancellationToken::new()
                )
                .await
                .unwrap_err()
        )
        .contains("跨域")
    );
}

#[tokio::test]
async fn bili_honors_inflight_cancellation_deadline_and_destroy() {
    let f = Fixture::new().await;
    let mut site = f.site();
    site["native"]["baseUrl"] = json!(format!("{}/slow/", f.base));
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(
        f.spider
            .call(&site, "homeVideo", json!({}), 5.0, &cancelled)
            .await
            .is_err()
    );
    assert!(f.calls.lock().unwrap().is_empty());
    let cancel = CancellationToken::new();
    let start = std::time::Instant::now();
    let (result, _) = tokio::join!(
        f.spider.call(&site, "homeVideo", json!({}), 5.0, &cancel),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            cancel.cancel();
        }
    );
    assert!(format!("{:#}", result.unwrap_err()).contains("取消"));
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
    let token = CancellationToken::new();
    let error = f
        .spider
        .call(&site, "homeVideo", json!({}), 1.0, &token)
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("超时") || format!("{error:#}").contains("timed out"));
    let token = CancellationToken::new();
    let (result, destroyed) = tokio::join!(
        f.spider.call(&site, "homeVideo", json!({}), 5.0, &token),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            f.spider
                .call(&site, "destroy", json!({}), 5.0, &CancellationToken::new())
                .await
                .unwrap()
        }
    );
    assert_eq!(destroyed["destroyed"], true);
    assert!(format!("{:#}", result.unwrap_err()).contains("销毁"));
    assert!(
        f.spider
            .call(&site, "init", json!({}), 5.0, &CancellationToken::new())
            .await
            .unwrap()["initialized"]
            == true
    );
    f.spider.stop().await.unwrap();
}

#[tokio::test]
async fn bili_dash_reaches_media_resolve_proxy_get_head_and_both_range_tracks_without_api_secrets()
{
    assert_dash_proxy_pipeline(false).await;
}

#[tokio::test]
async fn bili_saved_account_reaches_dash_proxy_without_leaking_cookie_to_cdn() {
    assert_dash_proxy_pipeline(true).await;
}

async fn assert_dash_proxy_pipeline(saved_account: bool) {
    let fixture = Fixture::new().await;
    let mut payload = play();
    payload["data"]["dash"]["video"][0]["baseUrl"] =
        json!(format!("{}/cdn/video.m4s?sig=video%2Ftoken", fixture.base));
    payload["data"]["dash"]["audio"][0]["baseUrl"] =
        json!(format!("{}/cdn/audio.m4s?sig=audio%2Ftoken", fixture.base));
    fixture
        .responses
        .lock()
        .unwrap()
        .insert("/x/player/playurl".into(), payload);
    let folder = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(folder.path()).unwrap());
    let mut configured = json!({"key":"bili","name":"Bili fixture","type":3,"api":"csp_Bili","ext":{"cookie":"session=api-only","type":"fixture"},"header":{"Cookie":"session=source-only","Authorization":"Bearer source-only"},"native":{"baseUrl":fixture.base}});
    if saved_account {
        store.allow_loopback_account_origin(&fixture.base).unwrap();
        Accounts::new(store.clone())
            .set_primary(Provider::Bili, "SESSDATA=saved-only-private")
            .unwrap();
        configured["ext"]["cookie"] = json!("");
        configured["header"] = json!({});
    }
    store.write("sources",&json!([{"id":"s","enabled":true,"url":format!("{}/config",fixture.base),"raw":{"sites":[configured]}}])).unwrap();
    let sources = Arc::new(Sources::new(store).unwrap());
    let site = sources.sites().unwrap().remove(0);
    assert!(native_supported(&site));
    let key = site["key"].as_str().unwrap();
    let media = Arc::new(Media::new(Arc::new(Catalogue::new(sources))).unwrap());
    let result = media
        .resolve(
            &crayon_core::spider::make_url(key, "B站", "42+100+32+480P"),
            &json!({"siteKey":key}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["kind"], "dash");
    let address = result["url"].as_str().unwrap();
    assert!(address.starts_with("https://crayon-inline.invalid/dash/"));
    assert!(
        fixture
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|(path, _, _)| !path.ends_with(".mpd"))
    );
    let proxy = media.start_proxy().await.unwrap();
    let client = reqwest::Client::new();
    let response = client.get(proxy.url(address)).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "application/dash+xml");
    let xml = response.text().await.unwrap();
    let response = client.head(proxy.url(address)).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-length"], xml.len().to_string());
    assert!(response.bytes().await.unwrap().is_empty());
    let doc = roxmltree::Document::parse(&xml).unwrap();
    let destinations = doc
        .descendants()
        .filter(|node| node.has_tag_name("BaseURL"))
        .map(|node| node.text().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(destinations.len(), 2);
    for destination in destinations {
        let response = client
            .get(proxy.url(&destination))
            .header("Range", "bytes=0-15")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.headers()["content-range"], "bytes 0-15/256");
        assert_eq!(response.bytes().await.unwrap().len(), 16);
    }
    let calls = fixture.calls.lock().unwrap();
    assert!(
        calls
            .iter()
            .filter(|(path, _, _)| path.starts_with("/x/"))
            .all(|(_, _, headers)| {
                if saved_account {
                    headers["cookie"] == "SESSDATA=saved-only-private"
                        && !headers.contains_key("authorization")
                } else {
                    headers["cookie"] == "session=source-only"
                        && headers["authorization"] == "Bearer source-only"
                }
            })
    );
    let tracks = calls
        .iter()
        .filter(|(path, _, _)| path.starts_with("/cdn/"))
        .collect::<Vec<_>>();
    assert_eq!(tracks.len(), 2);
    for (_, _, headers) in tracks {
        assert_eq!(headers["range"], "bytes=0-15");
        assert_eq!(headers["referer"], "https://www.bilibili.com/");
        assert!(!headers.contains_key("cookie"));
        assert!(!headers.contains_key("authorization"));
    }
}

#[tokio::test]
async fn bili_bootstraps_and_reuses_anonymous_identity_without_fixed_tracking_ids() {
    let f = Fixture::new().await;
    for _ in 0..2 {
        f.call("homeVideo", json!({})).await.unwrap();
    }
    {
        let calls = f.calls.lock().unwrap();
        let bootstrap = calls
            .iter()
            .filter(|(path, _, _)| path == "/x/frontend/finger/spi")
            .collect::<Vec<_>>();
        assert_eq!(bootstrap.len(), 1);
        assert!(!bootstrap[0].2.contains_key("cookie"));
        let popular = calls
            .iter()
            .filter(|(path, _, _)| path == "/x/web-interface/popular")
            .collect::<Vec<_>>();
        assert_eq!(popular.len(), 2);
        for (_, _, headers) in popular {
            assert_eq!(
                headers["cookie"],
                "buvid3=anonymous-fixture-3; buvid4=anonymous-fixture-4"
            );
        }
    }
    for data in [
        json!({"b_3":"invalid; injected=secret"}),
        json!({"b_3":""}),
        json!({"b_3":"x".repeat(513)}),
        json!({"b_3":"anonymous-fixture-3","b_4":"invalid\r\nidentity"}),
        json!({"b_4":"anonymous-fixture-4"}),
    ] {
        let other = Fixture::new().await;
        other.responses.lock().unwrap().insert(
            "/x/frontend/finger/spi".into(),
            json!({"code":0,"data":data}),
        );
        let error = format!(
            "{:#}",
            other.call("homeVideo", json!({})).await.unwrap_err()
        );
        assert!(error.contains("匿名身份"));
        assert!(!error.contains("injected=secret"));
        assert!(
            other
                .calls
                .lock()
                .unwrap()
                .iter()
                .all(|(path, _, _)| path != "/x/web-interface/popular")
        );
    }
    let empty = Fixture::new().await;
    let mut site = empty.site();
    site["ext"]["cookie"] = json!(format!("{}/empty-cookie.txt", empty.base));
    empty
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
    assert!(
        empty
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(path, _, headers)| path == "/x/web-interface/popular"
                && headers["cookie"] == "buvid3=anonymous-fixture-3; buvid4=anonymous-fixture-4")
    );
    let configured = Fixture::new().await;
    let mut site = configured.site();
    site["header"] = json!({"Cookie":"session=configured"});
    configured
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
    let calls = configured.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].2["cookie"], "session=configured");
}

#[tokio::test]
async fn bili_reads_saved_account_each_call_and_clear_restores_anonymous_identity() {
    let f = Fixture::new().await;
    let accounts = Accounts::new(f.spider.store.clone());
    f.call("homeVideo", json!({})).await.unwrap();
    accounts
        .set_primary(Provider::Bili, "SESSDATA=saved-account-private")
        .unwrap();
    f.call("homeVideo", json!({})).await.unwrap();
    accounts.clear(Provider::Bili).unwrap();
    f.call("homeVideo", json!({})).await.unwrap();
    let calls = f.calls.lock().unwrap();
    let cookies = calls
        .iter()
        .filter(|(path, _, _)| path == "/x/web-interface/popular")
        .map(|(_, _, headers)| headers["cookie"].to_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(cookies.len(), 3);
    assert!(cookies[0].starts_with("buvid3=anonymous-fixture-3"));
    assert_eq!(cookies[1], "SESSDATA=saved-account-private");
    assert_eq!(cookies[2], cookies[0]);
}

#[tokio::test]
async fn bili_saved_account_does_not_override_explicit_source_cookie() {
    let f = Fixture::untrusted().await;
    Accounts::new(f.spider.store.clone())
        .set_primary(Provider::Bili, "session=saved-private")
        .unwrap();
    let mut site = f.site();
    site["ext"]["cookie"] = json!("session=ext-private");
    f.spider
        .call(
            &site,
            "homeVideo",
            json!({}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    site["header"] = json!({"Cookie":"session=site-private"});
    f.spider
        .call(
            &site,
            "homeVideo",
            json!({}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let calls = f.calls.lock().unwrap();
    let cookies = calls
        .iter()
        .filter(|(path, _, _)| path == "/x/web-interface/popular")
        .map(|(_, _, headers)| headers["cookie"].to_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(cookies, ["session=ext-private", "session=site-private"]);
    assert!(
        calls
            .iter()
            .all(|(path, _, _)| path != "/x/frontend/finger/spi")
    );
}
