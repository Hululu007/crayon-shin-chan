use aes::cipher::{BlockDecrypt, KeyInit};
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
    spider::{Spider, native_manifest},
    storage::Store,
};
use flate2::{Compression, write::GzEncoder};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::Write,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

const MEDIA: &str = "https://media.invalid/video.mp4?sig=a%2Fb+raw&blank=";
const UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/91.0.4472.114 Safari/537.36";
const MANIFEST: &str = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-VERSION:3\n#EXTINF:6,\nfirst.ts?sig=a%2Fb+raw\n#EXTINF:5,\nsecond.ts\n#EXT-X-ENDLIST\n";

#[derive(Clone)]
struct Call {
    method: Method,
    uri: String,
    headers: HeaderMap,
    body: Vec<u8>,
}
impl Call {
    fn query(&self) -> HashMap<String, String> {
        url::Url::parse(&format!("http://fixture.invalid{}", self.uri))
            .unwrap()
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }
    fn form(&self) -> HashMap<String, String> {
        url::form_urlencoded::parse(&self.body)
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }
    fn signature(&self, post: bool) {
        let values = if post { self.form() } else { self.query() };
        let pid = if post { "7" } else { &values["pid"] };
        let timestamp = &values["t"];
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();
        assert!(now.abs_diff(timestamp.parse().unwrap()) < 60_000);
        let message = format!("{pid}-{timestamp}");
        let md5 = format!("{:x}", md5::compute(message.as_bytes()));
        let cipher = aes::Aes128::new_from_slice(&md5.as_bytes()[..16]).unwrap();
        let hex = &values["sg"];
        assert!(
            hex.bytes()
                .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
        );
        let mut encrypted = hex
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(encrypted.len() % 16, 0);
        for block in encrypted.as_chunks_mut::<16>().0 {
            cipher.decrypt_block(block.into());
        }
        let padding = *encrypted.last().unwrap() as usize;
        assert!((1..=16).contains(&padding));
        assert!(
            encrypted[encrypted.len() - padding..]
                .iter()
                .all(|b| *b as usize == padding)
        );
        encrypted.truncate(encrypted.len() - padding);
        assert_eq!(encrypted, message.as_bytes());
    }
}
fn packed(raw: &[u8]) -> Vec<u8> {
    let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
    gzip.write_all(raw).unwrap();
    let mut bytes = vec![0x5a; 3354];
    bytes.extend(gzip.finish().unwrap());
    bytes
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
            let calls = calls.clone(); let base = base.clone();
            move |method:Method,uri:Uri,headers:HeaderMap,body:Bytes| {
                let calls = calls.clone(); let base = base.clone();
                async move {
                    calls.lock().unwrap().push(Call {method,uri:uri.to_string(),headers,body:body.to_vec()});
                    let path = uri.path();
                    let mode = path.split('/').nth(1).unwrap_or_default();
                    if mode=="slow" { tokio::time::sleep(Duration::from_secs(3)).await; }
                    if mode=="redirect" {return (StatusCode::FOUND,[("location",format!("{}/private",base.replace("127.0.0.1","localhost")))]).into_response();}
                    if mode=="http_error" {return (StatusCode::FORBIDDEN,"private-upstream-body").into_response();}
                    if mode=="huge_response" {return "x".repeat(8*1024*1024+1).into_response();}
                    if mode=="challenge" {return "<title>Just a moment...</title><form id='challenge-form'></form>".into_response();}
                    if path.ends_with("/zzzzz") {return ([("set-cookie","session=seed; HttpOnly; Path=/")],"ok").into_response();}
                    if mode=="search" {
                        let q:HashMap<_,_> = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()).into_owned().collect();
                        let query = q.get("q").cloned().unwrap_or_default();
                        if query.starts_with("empty ") {return "<ol id='b_results'><li class='b_no'>没有与此相关的结果</li></ol>".into_response();}
                        if query.starts_with("broken ") {return "<html>unexpected page</html>".into_response();}
                        return format!("<ol id='b_results'><li class='b_algo'><h2><a href='{base}/good/view/1'>测试电影详情</a></h2></li><li class='b_algo'><h2><a href='https://evil.invalid/view/1'>测试电影跨域</a></h2></li><li class='b_algo'><h2><a href='{base}/good/play/7'>测试电影播放</a></h2></li><li class='b_algo'><h2><a href='{base}/good/view/2'>不相干</a></h2></li></ol>").into_response();
                    }
                    if path.ends_with("/lines") {
                        if mode=="bad_json" {return "private-upstream-body".into_response();}
                        let data = if mode=="tos" || mode=="unsafe_god" {json!({"tos":"1"})}
                            else if mode.starts_with("fallback") {json!({})}
                            else if mode.starts_with("hls") || mode=="cross_media" {json!({"m3u8":format!("{base}/{mode}/packed")})}
                            else if mode=="legacy" {json!({"m3u8_2":"https://www.bde4.cc/video.mp4?sig=a%2Fb"})}
                            else if mode=="url3" {json!({"url3":format!("{MEDIA},https://unused.invalid/second.mp4")})}
                            else if mode=="unsafe_media" {json!({"m3u8":"file:///private-upstream-body"})}
                            else if mode=="many_candidates" {json!({"url3":vec!["https://x.invalid/a.mp4";129].join(",")})}
                            else if mode=="wrong_data" {json!([])}
                            else {json!({"m3u8":MEDIA})};
                        return axum::Json(json!({"data":data})).into_response();
                    }
                    if path.contains("/god/") {
                        let url = match mode {
                            "unsafe_god" => "magnet:?xt=fixture",
                            "fallback_rkey" => "https://media.invalid/token?rkey=opaque%2Fvalue",
                            "fallback_plain" => "http://media.invalid/token",
                            _ => MEDIA,
                        };
                        return axum::Json(json!({"url":url})).into_response();
                    }
                    if path.ends_with("/packed") {
                        let target = if mode=="cross_media" {format!("{}/cross_media/blob",base.replace("127.0.0.1","localhost"))} else {format!("{base}/{mode}/blob")};
                        return (StatusCode::FOUND,[("location",target)]).into_response();
                    }
                    if path.ends_with("/blob") {
                        let bytes = match mode {
                            "hls_short" => vec![0;3353],
                            "hls_badzip" => vec![0;3364],
                            "hls_bomb" => packed(&vec![b'x';1024*1024+1]),
                            "hls_key" => packed(MANIFEST.replace("#EXT-X-VERSION:3","#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"").as_bytes()),
                            "hls_unsafe" => packed(MANIFEST.replace("second.ts","file:///C:/private.ts").as_bytes()),
                            "hls_incomplete" => packed(MANIFEST.replace("#EXT-X-ENDLIST","").as_bytes()),
                            "hls_control" => packed(MANIFEST.replace("second.ts","sec\tond.ts").as_bytes()),
                            _ => packed(MANIFEST.as_bytes()),
                        };
                        return ([("content-type","application/octet-stream")],bytes).into_response();
                    }
                    if path.contains("/play/") {
                        if mode=="bad_pid" {return "<script>var pid = fetch('private'); var time=0;</script>".into_response();}
                        if mode=="missing_pid" {return "<html><script>var token=1;</script></html>".into_response();}
                        return "<script>var ignored=1;</script><script>var pid = 7; var time = 0;</script>".into_response();
                    }
                    if path.contains("/view/") {
                        let name = if mode=="large_field" {"x".repeat(8193)} else {"测试电影详情".to_owned()};
                        let href = if mode=="semicolons" {format!("/{mode}/play/7;matrix=literal?token=a;b&value=JSESSIONID")} else {format!("/{mode}/play/7;JSESSIONID=private")};
                        let episode = format!("<a class='btn btn-square' href='{href}'>第1集$#</a>");
                        let episodes = if mode=="many_episodes" {episode.repeat(20_001)} else if mode=="empty_episodes" {String::new()} else if mode=="unsafe_episode" {"<a class='btn btn-square' href='https://evil.invalid/play'>第一集</a>".into()} else {episode};
                        return format!("<div class='col-md-auto'><img src='/poster.jpg'></div><h1 class='d-none d-md-block'>{name}</h1><div class='card collapse'><div class='card-body'>简介 <b>内容</b></div></div><span class='badge bg-purple-lt'>更新时间：2023-05-02</span><div class='col mb-2'><p><strong>类型：</strong><a>剧情</a><a>动作</a></p><p><strong>地区：</strong>[中国大陆]</p><p><strong>豆瓣：</strong>8.1</p><p><strong>导演：</strong><a>导演甲</a></p><p><strong>主演：</strong><a>演员甲</a><a>演员乙</a></p></div>{episodes}").into_response();
                    }
                    if path.contains("/s/") {
                        if mode=="empty" {return "<html>没有找到您想要的结果哦</html>".into_response();}
                        if mode=="broken" {return "<html>unexpected</html>".into_response();}
                        let card = format!("<div class='col-lg-8'><h3 class='mb-0'>测试电影</h3><img class='w-100' src='/poster.jpg'><p class='mb-0'>HD</p><a class='d-block' href='/{mode}/view/1;JSESSIONID=private'></a></div>");
                        return format!("<html><body>{}</body></html>",card.repeat(if mode=="full_page" {24} else {1})).into_response();
                    }
                    if path.ends_with('/') {
                        if mode=="broken" {return "<html>unexpected</html>".into_response();}
                        let name = if mode=="large_field" {"x".repeat(8193)} else {"测试电影".into()};
                        let href = if mode=="unsafe_card" {"https://evil.invalid/private".into()} else {format!("/{mode}/view/1")};
                        let card = format!("<div class='col-4 rows-md-7'><h3 class='card-title'>{name}</h3><img class='w-100' data-src='/poster.jpg'><p class='text-muted'>HD</p><a class='d-block cover' href='{href}'></a></div>");
                        return format!("<div class='row row-cards'>{}</div>",card.repeat(if mode=="many_cards" {20_001} else {1})).into_response();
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
        json!({"key":format!("bdys-{mode}"),"spiderClass":"com.github.catvod.spider.Bdys","jar":"must-not-download.jar","ext":format!("{}/{mode}/",self.base),"native":{"searchBaseUrl":format!("{}/search/",self.base)},"header":{"Authorization":"source-private","X-Private":"source-private"}})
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
    async fn player(&self, mode: &str) -> anyhow::Result<Value> {
        self.call(mode, "player", json!({"id":format!("/{mode}/play/7")}))
            .await
    }
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn bdys_exact_class_manifest_lifecycle_and_explicit_root() {
    let f = Fixture::new().await;
    let site = f.site("good");
    let manifest = native_manifest(&site).expect("exact Bdys must be registered");
    assert_eq!(manifest["id"], "bdys");
    assert_eq!(manifest["protocol"], "bdys-md5-aes-ecb-gzip-v1");
    assert_eq!(manifest["fixture"], "spider-bdys-contract-v1");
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
    assert!(f.calls().is_empty());
    let mut alias = site.clone();
    alias["spiderClass"] = json!("com.github.catvod.spider.BDYS");
    assert!(native_manifest(&alias).is_none());
    for root in [
        json!(null),
        json!({}),
        json!("file:///private"),
        json!("https://user:secret@invalid/"),
        json!("https://invalid/#fragment"),
        json!("https://invalid/?query=1"),
    ] {
        let mut site = site.clone();
        site["ext"] = root;
        assert!(
            f.spider
                .call(&site, "init", json!({}), 5.0, &CancellationToken::new())
                .await
                .is_err()
        );
    }
    let mut override_site = site.clone();
    override_site["ext"] = json!(null);
    override_site["native"]["baseUrl"] = json!(format!("{}/good/", f.base));
    f.spider
        .call(
            &override_site,
            "init",
            json!({}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
}
#[tokio::test]
async fn bdys_home_bootstraps_cookie_and_preserves_bundled_filters() {
    let f = Fixture::new().await;
    let home = f
        .call("good", "home", json!({"filter":false}))
        .await
        .unwrap();
    assert_eq!(
        home["class"],
        json!([{"type_id":"a","type_name":"全部"},{"type_id":"0","type_name":"电影"},{"type_id":"1","type_name":"电视剧"}])
    );
    assert_eq!(home["list"][0]["vod_id"], "/good/view/1");
    assert_eq!(home["list"][0]["vod_name"], "测试电影");
    assert_eq!(home["list"][0]["vod_pic"], format!("{}/poster.jpg", f.base));
    assert_eq!(
        home["filters"]["a"][2]["value"][1],
        json!({"n":"2023","v":"2023"})
    );
    assert_eq!(home["filters"]["0"], home["filters"]["1"]);
    let calls = f.calls();
    assert!(calls[0].uri.ends_with("/zzzzz"));
    assert!(!calls[0].headers.contains_key("cookie"));
    assert_eq!(calls[1].headers["cookie"], "session=seed");
    assert_eq!(calls[1].headers["user-agent"], UA);
    assert_eq!(calls[1].headers["authorization"], "source-private");
    f.call("good", "home", json!({})).await.unwrap();
    assert!(!f.calls()[2].headers.contains_key("cookie"));
}
#[tokio::test]
async fn bdys_category_encodes_declared_filters_and_distinguishes_empty() {
    let f = Fixture::new().await;
    let response=f.call("full_page","category",json!({"tid":"0","pg":2,"extend":{"s":"dongzuo","area":"中国大陆","year":"2023","order":"1"}})).await.unwrap();
    assert_eq!(response["list"].as_array().unwrap().len(), 24);
    assert_eq!(response["page"], 2);
    assert_eq!(response["pagecount"], 3);
    assert_eq!(response["list"][0]["vod_id"], "/full_page/view/1");
    let call = f.calls().last().unwrap().clone();
    assert!(call.uri.starts_with("/full_page/s/dongzuo/2?&"));
    assert_eq!(
        call.query(),
        HashMap::from([
            ("type".into(), "0".into()),
            ("area".into(), "中国大陆".into()),
            ("year".into(), "2023".into()),
            ("order".into(), "1".into())
        ])
    );
    let empty = f
        .call("empty", "category", json!({"tid":"a"}))
        .await
        .unwrap();
    assert_eq!(empty["list"], json!([]));
    assert_eq!(empty["pagecount"], 1);
    assert!(
        f.call("broken", "category", json!({"tid":"a"}))
            .await
            .is_err()
    );
    for params in [
        json!({"tid":"2"}),
        json!({"tid":"a","pg":0}),
        json!({"tid":"a","pg":1.5}),
        json!({"tid":"a","pg":"1e2"}),
        json!({"tid":"a","extend":[]}),
        json!({"tid":"a","extend":{"s":"../escape"}}),
        json!({"tid":"a","extend":{"order":2}}),
    ] {
        let before = f.calls().len();
        assert!(f.call("good", "category", params).await.is_err());
        assert_eq!(f.calls().len(), before);
    }
}
#[tokio::test]
async fn bdys_detail_uses_opaque_tokens_without_session_or_delimiter_injection() {
    let f = Fixture::new().await;
    let detail = f
        .call("good", "detail", json!({"ids":["/good/view/1"]}))
        .await
        .unwrap();
    let video = &detail["list"][0];
    assert_eq!(video["vod_name"], "测试电影详情");
    assert_eq!(video["vod_content"], "简介 内容");
    assert_eq!(video["vod_year"], "2023");
    assert_eq!(video["vod_area"], "中国大陆");
    assert_eq!(video["type_name"], "剧情,动作");
    assert_eq!(video["vod_director"], "导演甲");
    assert_eq!(video["vod_actor"], "演员甲,演员乙");
    assert_eq!(video["vod_play_from"], "播放列表");
    let (name, token) = video["vod_play_url"]
        .as_str()
        .unwrap()
        .split_once('$')
        .unwrap();
    assert_eq!(name, "第1集＄＃");
    let raw = String::from_utf8(
        URL_SAFE_NO_PAD
            .decode(token.strip_prefix("bdys:").unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(raw, format!("{}/good/play/7", f.base));
    let player = f.call("good", "player", json!({"id":token})).await.unwrap();
    assert_eq!(player["url"], MEDIA);
    for mode in [
        "empty_episodes",
        "unsafe_episode",
        "many_episodes",
        "large_field",
    ] {
        assert!(
            f.call(mode, "detail", json!({"ids":[format!("/{mode}/view/1")]}))
                .await
                .is_err()
        );
    }
    for params in [
        json!({"ids":[]}),
        json!({"ids":[1]}),
        json!({"ids":["https://evil.invalid/a"]}),
        json!({"ids":["file:///private"]}),
    ] {
        assert!(f.call("good", "detail", params).await.is_err());
    }
}
#[tokio::test]
async fn bdys_preserves_literal_semicolons_and_validates_session_addresses() {
    let f = Fixture::new().await;
    let id = "/semicolons/view/1;matrix=literal?token=a;b&value=JSESSIONID";
    let detail = f
        .call("semicolons", "detail", json!({"ids":[id]}))
        .await
        .unwrap();
    assert_eq!(detail["list"][0]["vod_id"], id);
    assert_eq!(f.calls().last().unwrap().uri, id);
    let (_, token) = detail["list"][0]["vod_play_url"]
        .as_str()
        .unwrap()
        .split_once('$')
        .unwrap();
    let episode = "/semicolons/play/7;matrix=literal?token=a;b&value=JSESSIONID";
    let decoded = String::from_utf8(
        URL_SAFE_NO_PAD
            .decode(token.strip_prefix("bdys:").unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(decoded, format!("{}{episode}", f.base));
    f.call("semicolons", "player", json!({"id":token}))
        .await
        .unwrap();
    assert!(f.calls().iter().any(|call| call.uri == episode));
    for (input, expected) in [
        (
            "/semicolons/view/1;matrix=literal;JSESSIONID=private?token=a;b",
            "/semicolons/view/1;matrix=literal?token=a;b",
        ),
        (
            "/semicolons/view/1?token=a;JSESSIONID=literal",
            "/semicolons/view/1?token=a;JSESSIONID=literal",
        ),
        (
            "/semicolons/view/1;JSESSIONID=",
            "/semicolons/view/1;JSESSIONID=",
        ),
        (
            "/semicolons/view/1;JSESSIONID=literal;matrix=keep?token=a;b",
            "/semicolons/view/1;JSESSIONID=literal;matrix=keep?token=a;b",
        ),
        (
            "/semicolons/view/1;JSESSIONID=literal/next?token=a;b",
            "/semicolons/view/1;JSESSIONID=literal/next?token=a;b",
        ),
    ] {
        let detail = f
            .call("semicolons", "detail", json!({"ids":[input]}))
            .await
            .unwrap();
        assert_eq!(detail["list"][0]["vod_id"], expected);
        assert_eq!(f.calls().last().unwrap().uri, expected);
    }
    for id in [
        "/semicolons/view/1;JSESSIONID=private#fragment",
        "/semicolons/view/1;JSESSIONID=private\t",
        "https://evil.invalid/view/1;JSESSIONID=private",
    ] {
        let before = f.calls().len();
        assert!(
            f.call("semicolons", "detail", json!({"ids":[id]}))
                .await
                .is_err()
        );
        assert_eq!(f.calls().len(), before);
        assert!(
            f.call(
                "semicolons",
                "player",
                json!({"id":format!("bdys:{}", URL_SAFE_NO_PAD.encode(id))}),
            )
            .await
            .is_err()
        );
        assert_eq!(f.calls().len(), before);
    }
}

#[tokio::test]
async fn bdys_search_uses_bing_protocol_with_no_source_credentials() {
    let f = Fixture::new().await;
    f.call("good", "home", json!({})).await.unwrap();
    let results = f
        .call("good", "search", json!({"key":"测试电影"}))
        .await
        .unwrap();
    assert_eq!(results["list"].as_array().unwrap().len(), 1);
    assert_eq!(results["list"][0]["vod_id"], "/good/view/1");
    let call = f.calls().last().unwrap().clone();
    assert_eq!(call.query()["q"], "测试电影 site:127.0.0.1");
    assert_eq!(call.query()["form"], "QBRE");
    assert_eq!(call.headers["referer"], "https://cn.bing.com/");
    for header in ["cookie", "authorization", "x-private", "origin"] {
        assert!(!call.headers.contains_key(header));
    }
    assert_eq!(
        f.call("good", "search", json!({"key":"empty"}))
            .await
            .unwrap()["list"],
        json!([])
    );
    assert!(
        f.call("good", "search", json!({"key":"broken"}))
            .await
            .is_err()
    );
    assert!(
        f.call("good", "search", json!({"key":"测试","pg":2}))
            .await
            .is_err()
    );
}
#[tokio::test]
async fn bdys_player_signs_aes_ecb_and_all_observed_direct_branches() {
    let f = Fixture::new().await;
    for mode in ["good", "tos", "url3"] {
        let result = f.player(mode).await.unwrap();
        assert_eq!(result["parse"], 0);
        assert_eq!(result["url"], MEDIA);
        assert_eq!(result["header"], json!({}));
    }
    let legacy = f.player("legacy").await.unwrap();
    assert_eq!(
        url::Url::parse(legacy["url"].as_str().unwrap())
            .unwrap()
            .host_str(),
        Some("127.0.0.1")
    );
    let rkey = f.player("fallback_rkey").await.unwrap();
    let raw = rkey["url"].as_str().unwrap();
    assert!(raw.starts_with("https://media.invalid/token"));
    assert!(raw.ends_with(".mp4?ver=6010&rkey=opaque%2Fvalue"));
    let plain = f.player("fallback_plain").await.unwrap();
    assert!(
        plain["url"]
            .as_str()
            .unwrap()
            .starts_with("https://media.invalid/token/")
    );
    assert!(plain["url"].as_str().unwrap().ends_with(".mp4"));
    let calls = f.calls();
    for call in calls.iter().filter(|call| call.uri.contains("/lines?")) {
        assert_eq!(call.method, Method::GET);
        call.signature(false);
    }
    for call in calls.iter().filter(|call| call.uri.contains("/god/")) {
        assert_eq!(call.method, Method::POST);
        call.signature(true);
        assert_eq!(call.headers["referer"], "origin");
        assert_eq!(
            call.headers["content-type"],
            "application/x-www-form-urlencoded"
        );
        if call.uri.contains("/tos/") {
            assert_eq!(call.form()["verifyCode"], "888");
            assert_eq!(call.query()["type"], "1");
        } else {
            assert_eq!(call.form()["verifyCode"], "666");
            assert!(call.query().is_empty());
        }
    }
}
#[tokio::test]
async fn bdys_gzip_hls_becomes_bounded_native_vod_with_public_headers() {
    let f = Fixture::new().await;
    for mode in ["hls", "cross_media"] {
        let result = f.player(mode).await.unwrap();
        assert_eq!(result["parse"], 0);
        assert_eq!(result["type"], "m3u8");
        assert!(result["url"].is_null());
        let playlist = result["hlsManifest"].as_str().unwrap();
        assert!(playlist.contains("#EXT-X-PLAYLIST-TYPE:VOD"));
        assert!(playlist.contains("https://vod.bdys.me/first.ts?sig=a%2Fb+raw"));
        assert!(playlist.ends_with("#EXT-X-ENDLIST\n"));
        assert_eq!(result["header"], json!({"User-Agent":UA}));
    }
    let calls = f.calls();
    for call in calls.iter().filter(|call| call.uri.ends_with("/blob")) {
        assert_eq!(call.headers["user-agent"], UA);
        assert_eq!(call.headers["origin"], "127.0.0.1");
        for key in ["authorization", "cookie", "x-private"] {
            assert!(!call.headers.contains_key(key));
        }
    }
    for mode in [
        "hls_short",
        "hls_badzip",
        "hls_bomb",
        "hls_key",
        "hls_unsafe",
        "hls_incomplete",
        "hls_control",
    ] {
        assert!(f.player(mode).await.is_err(), "accepted {mode}");
    }
}
#[tokio::test]
async fn bdys_errors_budgets_and_unsafe_inputs_fail_without_parser_fallback() {
    let f = Fixture::new().await;
    for mode in [
        "unsafe_media",
        "unsafe_god",
        "bad_json",
        "wrong_data",
        "bad_pid",
        "missing_pid",
        "many_candidates",
    ] {
        assert!(f.player(mode).await.is_err(), "accepted {mode}");
    }
    for mode in [
        "many_cards",
        "large_field",
        "unsafe_card",
        "broken",
        "challenge",
        "http_error",
        "huge_response",
        "redirect",
    ] {
        let error = f
            .call(mode, "home", json!({}))
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private-upstream-body"));
    }
    assert!(!f.calls().iter().any(|call| call.uri == "/private"));
    for id in [
        "magnet:?xt=x",
        "file:///private",
        "https://evil.invalid/play",
        "bdys:!!!",
        "/good/play/7#fragment",
    ] {
        let before = f.calls().len();
        assert!(f.call("good", "player", json!({"id":id})).await.is_err());
        assert_eq!(f.calls().len(), before);
    }
}
#[tokio::test]
async fn bdys_pre_cancel_and_inflight_cancel_stop_source_requests() {
    let f = Fixture::new().await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        f.spider
            .call(&f.site("good"), "home", json!({}), 5.0, &cancel)
            .await
            .is_err()
    );
    assert!(f.calls().is_empty());
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let cancelling = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        trigger.cancel();
    });
    let started = std::time::Instant::now();
    assert!(
        f.spider
            .call(&f.site("slow"), "home", json!({}), 5.0, &cancel)
            .await
            .is_err()
    );
    cancelling.await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(f.calls().len(), 1);
}
