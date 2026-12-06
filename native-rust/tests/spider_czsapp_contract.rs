use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, Uri},
    response::IntoResponse,
    routing::any,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use crayon_core::{http::Net, spider::Spider, storage::Store};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

const KEY: &[u8; 16] = b"1234567890abcdef";
const IV: &[u8; 16] = b"1234567890123456";

fn encrypted(bytes: &[u8], key: &[u8], iv: &[u8]) -> Vec<u8> {
    cbc::Encryptor::<aes::Aes128>::new_from_slices(key, iv)
        .unwrap()
        .encrypt_padded_vec_mut::<Pkcs7>(bytes)
}

fn player_page(subtitle: &str) -> String {
    let payload = format!(
        r#"video: {{url: "https://media.invalid/a.m3u8?sig=a%2Fb"}}, subtitle: {{url:"{subtitle}"}}"#
    );
    let encoded = STANDARD.encode(encrypted(payload.as_bytes(), KEY, IV));
    format!(
        r#"<script>var encrypted="{encoded}";var x=function dncry(){{md5.enc.Utf8.parse("1234567890abcdef");md5.enc.Utf8.parse(1234567890123456);}}</script>"#
    )
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

type RecordedCall = (Method, String, HashMap<String, String>, HeaderMap);

struct Fixture {
    base: String,
    calls: Arc<Mutex<Vec<RecordedCall>>>,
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
        let app=Router::new().fallback(any({let calls=calls.clone();move |method:Method,uri:Uri,headers:HeaderMap,body:Bytes|{
            let calls=calls.clone();
            async move {
                let query=url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).into_owned().collect::<HashMap<_,_>>();
                let form=url::form_urlencoded::parse(&body).into_owned().collect::<HashMap<_,_>>();
                calls.lock().unwrap().push((method.clone(),uri.path().to_owned(),if method==Method::POST{form.clone()}else{query.clone()},headers));
                let path=uri.path();
                if path=="/cz/subtitle.vtt" {
                    let zipped=STANDARD.decode("H4sIAAAAAAAACgt3dQoLCeHiMjCwMjDUMzAwUNDVtVMA8Yz0TA0MFAryizNLMvPzrEwNVLlskvWKUlPsnuxd8HTpXhv9ZDsuAHczSn4/AAAA").unwrap();
                    let mut packet=KEY.to_vec();packet.extend(encrypted(&zipped,KEY,KEY));
                    return ([("Content-Type","application/octet-stream")],packet).into_response();
                }
                if path=="/cz/oversized.vtt"{return vec![0;2*1024*1024+1].into_response();}
                if ["/cz/bomb.vtt","/cz/invalid-utf8.vtt","/cz/invalid-time.vtt"].contains(&path){
                    let zipped=match path{
                        "/cz/bomb.vtt"=>gzip(&vec![b'a';4*1024*1024+1]),
                        "/cz/invalid-utf8.vtt"=>gzip(&[0xff]),
                        _=>gzip(b"WEBVTT\n\n00:02.000 --> 00:01.000\nbad\n"),
                    };
                    let mut packet=KEY.to_vec();packet.extend(encrypted(&zipped,KEY,KEY));return packet.into_response();
                }
                let body=match path {
                    "/cz/"|"/cz/movie_bt_series/page/2"|"/cz/xssearch"=>r#"<ul class='navlist'><li><a href='/cz/movie_bt_series'>剧集</a></li></ul><div class='mi_ne_kd'><ul><li><a href='/cz/movie/42.html'><img alt='厂长影片' data-original='/poster.jpg'></a><div class='hdinfo'><span>更新2集</span></div></li></ul></div><div class='pagenavi_txt'><a class='extend' href='/cz/movie_bt_series/page/3'>尾页</a></div>"#.to_owned(),
                    "/cz/movie/42.html"=>r#"<div class='moviedteail_tt'><h1>厂长影片</h1></div><div class='dyimg'><img src='/poster.jpg'></div><ul class='moviedteail_list'><li>年份：2026</li><li>主演：演员甲</li></ul><div class='yp_context'>详情简介</div><div class='paly_list_btn'><a href='/cz/v_play/a.html'>第1集</a><a href='/cz/v_play/b.html'>第2集</a><a href='/cz/v_play/c.html'>第3集</a></div>"#.to_owned(),
                    "/cz/v_play/a.html"=>player_page("/cz/subtitle.vtt"),
                    "/cz/v_play/oversized.html"=>player_page("/cz/oversized.vtt"),
                    "/cz/v_play/bomb.html"=>player_page("/cz/bomb.vtt"),
                    "/cz/v_play/invalid-utf8.html"=>player_page("/cz/invalid-utf8.vtt"),
                    "/cz/v_play/invalid-time.html"=>player_page("/cz/invalid-time.vtt"),
                    "/cz/v_play/missing.html"=>player_page("/cz/missing.vtt"),
                    "/cz/v_play/local.html"=>"<iframe class='viframe' src='http://localhost:1/private'></iframe>".to_owned(),
                    "/cz/v_play/external.html"=>"<iframe class='viframe' src='https://parser.invalid/embed?url=https%3A%2F%2Fmedia.invalid%2Fraw'></iframe>".to_owned(),
                    "/cz/v_play/b.html"=>"<iframe class='viframe' src='/cz/iframe/plain'></iframe>".to_owned(),
                    "/cz/iframe/plain"=>"src: 'https://media.invalid/media.css',".to_owned(),
                    "/cz/v_play/c.html"=>"<iframe class='viframe' src='/cz/iframe/jx'></iframe>".to_owned(),
                    "/cz/iframe/jx"=>"var time = '123'; var url = 'https://media.invalid/raw?sig=a%2Fb';".to_owned(),
                    "/player.php"=>{assert_eq!(query["url"],"https://media.invalid/raw?sig=a%2Fb");"var vkey='fixture-vkey';var fvkey='1234567890abcdef1234567890abcdef';var ua='fixture-ua';var cip='127.0.0.1';var time='456';".to_owned()},
                    // Pinned Czsapp protocol: dummy fvkey bytes; lowercase MD5 hex ASCII as AES-256 key,
                    // IV UVE1NTY4MDY2NQ==; CBC NoPadding. This is a fixed golden, not an implementation-generated expectation.
                    "/xmflv-1.SVG"=>{assert_eq!(method,Method::POST);assert_eq!(form["vkey"],"fixture-vkey");assert_eq!(form["time"],"456");assert_eq!(form["url"],"https://media.invalid/raw?sig=a%2Fb");assert_eq!(form["fvkey"],"S817QQn2ZrmjsUhyeFvQl8M4nmwkuI2bYJbIn4XYPl4=");return axum::Json(json!({"url":"https://media.invalid/c.m3u8?sig=keep"})).into_response();},
                    "/cz/v_play/bad.html"=>"<script>throw Error('must never execute')</script>".to_owned(),
                    _=>return (axum::http::StatusCode::NOT_FOUND,"not found").into_response(),
                };
                ([("Content-Type","text/html; charset=utf-8")],body).into_response()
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
        json!({"key":"czsapp-fixture","spiderClass":"com.github.catvod.spider.Czsapp","jar":"missing-native-must-not-load.jar","native":{"baseUrl":format!("{}/cz/",self.base)}})
    }
    async fn call(&self, method: &str, params: Value) -> Value {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn czsapp_reads_home_category_search_and_detail_in_rust() {
    let f = Fixture::new().await;
    let home = f.call("home", json!({})).await;
    assert_eq!(home["class"][0]["type_id"], "movie_bt_series");
    assert_eq!(home["list"][0]["vod_id"], "42");
    let category = f
        .call("category", json!({"tid":"movie_bt_series","pg":2}))
        .await;
    assert_eq!(category["pagecount"], 3);
    let search = f.call("search", json!({"key":"厂长"})).await;
    assert_eq!(search["list"][0]["vod_name"], "厂长影片");
    let detail = f.call("detail", json!({"ids":["42"]})).await;
    assert_eq!(detail["list"][0]["vod_actor"], "演员甲");
    assert_eq!(detail["list"][0]["vod_year"], "2026");
    assert_eq!(detail["list"][0]["vod_play_url"], "第1集$a#第2集$b#第3集$c");
}

#[tokio::test]
async fn czsapp_decrypts_page_derived_aes_and_encrypted_gzip_subtitles() {
    let f = Fixture::new().await;
    let player = f.call("player", json!({"id":"a"})).await;
    assert_eq!(player["url"], "https://media.invalid/a.m3u8?sig=a%2Fb");
    assert_eq!(player["parse"], 0);
    let subt = player["subt"]
        .as_str()
        .unwrap()
        .strip_prefix("data:text/vtt;base64,")
        .unwrap();
    let vtt = String::from_utf8(STANDARD.decode(subt).unwrap()).unwrap();
    assert_eq!(vtt, "WEBVTT\n\n1\n00:00:01.000 --> 00:00:02.500\n你好\n");
}

#[tokio::test]
async fn czsapp_resolves_both_same_origin_iframe_protocols_without_executing_javascript() {
    let f = Fixture::new().await;
    assert_eq!(
        f.call("player", json!({"id":"b"})).await["url"],
        "https://media.invalid/media.css"
    );
    assert_eq!(
        f.call("player", json!({"id":"c"})).await["url"],
        "https://media.invalid/c.m3u8?sig=keep"
    );
    let calls = f.calls.lock().unwrap();
    assert!(
        calls
            .iter()
            .any(|(method, path, _, _)| method == Method::POST && path == "/xmflv-1.SVG")
    );
}

#[tokio::test]
async fn czsapp_missing_protocol_is_an_explicit_native_failure() {
    let f = Fixture::new().await;
    let error = f
        .spider
        .call(
            &f.site(),
            "player",
            json!({"id":"bad"}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("播放器"), "{error:#}");
}

#[tokio::test]
async fn czsapp_subtitle_limits_and_invalid_content_are_explicit_failures() {
    let f = Fixture::new().await;
    for (id, expected) in [
        ("oversized", "2MB"),
        ("bomb", "4MB"),
        ("invalid-utf8", "UTF-8"),
        ("invalid-time", "结束时间"),
        ("missing", "HTTP 404"),
    ] {
        let result = f
            .spider
            .call(
                &f.site(),
                "player",
                json!({"id":id}),
                5.0,
                &CancellationToken::new(),
            )
            .await;
        let player = result.expect("subtitle failure must preserve the valid video");
        assert_eq!(player["url"], "https://media.invalid/a.m3u8?sig=a%2Fb");
        assert_eq!(player["parse"], 0);
        assert!(player["subt"].is_null());
        assert!(
            player["subtitleError"].as_str().unwrap().contains(expected),
            "{id}: {player}"
        );
    }
}

#[tokio::test]
async fn czsapp_does_not_fetch_local_addresses_discovered_in_iframes() {
    let f = Fixture::new().await;
    let error = f
        .spider
        .call(
            &f.site(),
            "player",
            json!({"id":"local"}),
            5.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("公开 HTTPS"), "{error:#}");
    assert_eq!(f.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn czsapp_reports_external_iframe_as_an_unmigrated_native_branch() {
    let mut f = Fixture::new().await;
    let result = f
        .spider
        .call(
            &f.site(),
            "player",
            json!({"id":"external"}),
            5.0,
            &CancellationToken::new(),
        )
        .await;
    f.task.abort();
    assert!((&mut f.task).await.unwrap_err().is_cancelled());
    let error = result.unwrap_err();
    let error = format!("{error:#}");
    assert!(error.contains("外域 iframe"), "{error}");
    assert!(error.contains("未原生迁移"), "{error}");
    assert_eq!(f.calls.lock().unwrap().len(), 1);
}
