use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use axum::{
    Router,
    body::Body,
    http::{HeaderMap, StatusCode, Uri},
    response::IntoResponse,
    routing::get,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use crayon_core::{http::Net, spider::Spider, storage::Store};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

type ObservedRequest = (String, HashMap<String, String>, HeaderMap);

struct Fixture {
    base: String,
    calls: Arc<Mutex<Vec<ObservedRequest>>>,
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
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let app=Router::new().fallback(get({let base=base.clone();let calls=calls.clone();move |uri:Uri,headers:HeaderMap|{
            let base=base.clone();let calls=calls.clone();async move {
                let q=url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).into_owned().collect::<HashMap<_,_>>();
                calls.lock().unwrap().push((uri.path().to_owned(),q.clone(),headers.clone()));
                let page=match uri.path() {
                    "/"|"/category/drama/asian/page/2/"=>"<li class='menu-item'><a title='欧美剧' href='/category/drama/'>欧美剧</a></li><div class='post-box-container'><div class='post-box-title'><a href='/fixture-show/'>独播剧 (更新2集)</a></div><div class='post-box-image' style=\"background-image:url('/poster.jpg')\"></div></div><div class='nav-links'><span class='current'>2</span><a href='/category/drama/asian/page/4/'>4</a></div>".to_owned(),
                    "/fixture-show/"|"/fixture-show/2/"=>{
                        let (season,id)=if uri.path().contains("/2/"){(2,"part-two")}else{(1,"part-one")};
                        let tracks=json!({"tracks":[{"caption":format!("第{season}集"),"src1":format!("{id}+token"),"src0":format!("/direct/{id}.mp4"),"src2":"overseas+a/b","subsrc":format!("{id}.vtt")} ]});
                        format!("<link rel='canonical' href='{base}/fixture-show/'><h1 class='post-title'>独播剧 (更新2集)</h1><div class='post'><img src='/poster.jpg'></div><div class='abstract'>导演:导演甲 演员:演员甲 类型:剧情 制片国家/地区:中国 年份:2026 简介:独播简介</div><script class='wp-playlist-script'>{tracks}</script><a class='post-page-numbers' href='/fixture-show/'>1</a><a class='post-page-numbers' href='/fixture-show/2/'>2</a>")
                    },
                    "/search"=>{assert_eq!(q["q"],"site:ddys.tv 独播");format!("<div class='yuRUbf'><a href='{base}/fixture-show/'><h3>独播剧</h3></a></div>")},
                    "/empty-search/search"=>"<html><title>Search</title><body>unexpected markup</body></html>".to_owned(),
                    "/empty-result/search"=>"<div id='topstuff'>did not match any documents</div>".to_owned(),
                    "/getvddr/video"=>{assert_eq!(q["id"],"part-one+token");assert_eq!(q["dim"],"1080P+");assert_eq!(q["type"],"mix");assert_eq!(headers.get("cookie").unwrap(),"session=fixture");return axum::Json(json!({"url":"https://media.invalid/inside.m3u8?sig=a%2Fb"})).into_response();},
                    "/direct/part-one.mp4"=>{assert_eq!(q["ddrkey"],"overseas+a/b");return axum::http::Response::builder().status(StatusCode::FOUND).header("Location","https://media.invalid/outside.mp4?sig=a%2Fb").body(Body::empty()).unwrap().into_response();},
                    "/subddr/part-one.vtt"=>{
                        let key=b"1234567890abcdef";
                        let zipped=STANDARD.decode("H4sIAAAAAAAACgt3dQoLCeHiMjCwMjDUMzAwUNDVtVMA8Yz0TA0MFAryizNLMvPzrEwNVLlskvWKUlPsnuxd8HTpXhv9ZDsuAHczSn4/AAAA").unwrap();
                        let mut bytes=key.to_vec();bytes.extend(cbc::Encryptor::<aes::Aes128>::new(key.into(),key.into()).encrypt_padded_vec_mut::<Pkcs7>(&zipped));return bytes.into_response();
                    },
                    "/bad/"=>"<html><title>Just a moment...</title><form id='challenge-form'></form></html>".to_owned(),
                    "/incomplete/"=>"<h1 class='post-title'>坏详情</h1><script class='wp-playlist-script'>{\"tracks\":[{\"caption\":\"1\",\"src1\":\"id\",\"subsrc\":\"a.vtt\"}]}</script>".to_owned(),
                    "/external/"=>"<h1 class='post-title'>坏详情</h1><a class='post-page-numbers' href='http://localhost:1/private'>2</a><script class='wp-playlist-script'>{\"tracks\":[]}</script>".to_owned(),
                    _=>return (StatusCode::NOT_FOUND,"not found").into_response(),
                };
                ([("Content-Type","text/html; charset=utf-8"),("Set-Cookie","session=fixture; Path=/; HttpOnly")],page).into_response()
            }
        }}));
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
        json!({"key":"ddys-fixture","spiderClass":"com.github.catvod.spider.Ddys","jar":"missing-native-must-not-load.jar","native":{"baseUrl":self.base,"searchBaseUrl":self.base,"overseasBaseUrl":self.base}})
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
            .await
    }
}

#[tokio::test]
async fn ddys_reads_categories_filters_google_search_and_every_season_line() {
    let f = Fixture::new().await;
    let home = f.call("home", json!({"filter":true})).await.unwrap();
    assert_eq!(home["class"][0]["type_id"], "drama");
    assert_eq!(home["list"][0]["vod_id"], "fixture-show");
    let category = f
        .call(
            "category",
            json!({"tid":"drama","pg":2,"extend":{"area":"asian"}}),
        )
        .await
        .unwrap();
    assert_eq!(category["pagecount"], 4);
    assert_eq!(category["list"][0]["vod_remarks"], "更新2集");
    let search = f.call("search", json!({"key":"独播"})).await.unwrap();
    assert_eq!(search["list"][0]["vod_name"], "独播剧");
    let detail = f
        .call("detail", json!({"ids":["fixture-show"]}))
        .await
        .unwrap();
    let vod = &detail["list"][0];
    assert_eq!(
        vod["vod_play_from"],
        "第1季$$$第1季:海外$$$第2季$$$第2季:海外"
    );
    assert_eq!(vod["vod_actor"], "演员甲");
    assert_eq!(vod["vod_year"], "2026");
    let lines = vod["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .collect::<Vec<_>>();
    assert_eq!(lines.len(), 4);
    assert!(lines[0].starts_with("第1集$"));
    assert!(lines[2].starts_with("第2集$"));
    let calls = f.calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|(path, _, _)| path == "/fixture-show/2/")
            .count(),
        1
    );
}

#[tokio::test]
async fn ddys_resolves_domestic_json_overseas_redirect_and_encrypted_subtitle_in_rust() {
    let f = Fixture::new().await;
    f.call("home", json!({})).await.unwrap();
    let detail = f
        .call("detail", json!({"ids":["fixture-show"]}))
        .await
        .unwrap();
    let play = detail["list"][0]["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .take(2)
        .map(|line| line.split_once('$').unwrap().1.to_owned())
        .collect::<Vec<_>>();
    for (index, id) in play.into_iter().enumerate() {
        let player = f.call("player", json!({"id":id})).await.unwrap();
        assert_eq!(player["parse"], 0);
        assert_eq!(
            player["url"],
            if index == 0 {
                "https://media.invalid/inside.m3u8?sig=a%2Fb"
            } else {
                "https://media.invalid/outside.mp4?sig=a%2Fb"
            }
        );
        let vtt = String::from_utf8(
            STANDARD
                .decode(
                    player["subt"]
                        .as_str()
                        .unwrap()
                        .strip_prefix("data:text/vtt;base64,")
                        .unwrap(),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(vtt, "WEBVTT\n\n1\n00:00:01.000 --> 00:00:02.500\n你好\n");
    }
}

#[tokio::test]
async fn ddys_rejects_incomplete_business_data_and_untrusted_addresses() {
    let f = Fixture::new().await;
    for (method, params, expected) in [
        ("detail", json!({"ids":["incomplete"]}), "src0"),
        ("detail", json!({"ids":["bad"]}), "验证"),
        (
            "player",
            json!({"id":"http://localhost:1/private|https://ddys.tv/subddr/a"}),
            "站点",
        ),
        ("search", json!({"key":"独播","pg":2}), "分页"),
    ] {
        let error = f.call(method, params).await.unwrap_err();
        assert!(format!("{error:#}").contains(expected), "{error:#}");
    }
    assert!(
        f.calls
            .lock()
            .unwrap()
            .iter()
            .all(|(path, _, _)| path != "/private")
    );
}

#[tokio::test]
async fn ddys_subtitle_failure_preserves_video_and_search_drift_is_not_a_false_empty_success() {
    let f = Fixture::new().await;
    f.call("home", json!({})).await.unwrap();
    let id = format!(
        "{}/getvddr/video?id=part-one%2Btoken&dim=1080P%2B&type=mix|{}/subddr/missing.vtt",
        f.base, f.base
    );
    let player = f.call("player", json!({"id":id})).await.unwrap();
    assert_eq!(player["url"], "https://media.invalid/inside.m3u8?sig=a%2Fb");
    assert!(player["subt"].is_null());
    assert!(
        player["subtitleError"]
            .as_str()
            .unwrap()
            .contains("HTTP 404")
    );
    let mut site = f.site();
    site["native"]["searchBaseUrl"] = json!(format!("{}/empty-search/", f.base));
    let error = f
        .spider
        .call(
            &site,
            "search",
            json!({"key":"独播"}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("搜索页面"), "{error:#}");
    site["native"]["searchBaseUrl"] = json!(format!("{}/empty-result/", f.base));
    let empty = f
        .spider
        .call(
            &site,
            "search",
            json!({"key":"独播"}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(empty["list"], json!([]));
}
