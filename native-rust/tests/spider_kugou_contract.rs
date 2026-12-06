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

const PRIMARY: &str =
    "https://audio.invalid/track-name.mp3?sig=a%2Fb+keep&token=opaque==&cash=$5#part";
const FALLBACK: &str = "https://audio.invalid/fallback-track.mp3?sig=a%2Fb+keep&cash=$5#opaque";
const AITING: &str = "https://audio.invalid/first-track-name.mp3?sig=a%2Fb+keep&cash=$5";
const MV: &str = "https://video.invalid/mv-track.mp4?sig=a%2Fb+keep&cash=$5#part";
const MV_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/117.0.0.0 Safari/537.36";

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
fn ranks() -> Value {
    let mut ranks = (1..=6)
        .map(|i| json!({"classify":i,"rankid":i,"rankname":format!(" 榜单 {i} "),"imgurl":format!("https://images.invalid/{{size}}/{i}-{{size}}.jpg")}))
        .collect::<Vec<_>>();
    ranks.extend([
        json!({"classify":"1","rankid":"99","rankname":""}),
        json!({"classify":"1","rankname":"缺少标识"}),
        Value::Null,
    ]);
    json!({"data":{"info":ranks}})
}
fn songs() -> Value {
    json!({"data":{"info":[
        {"filename":"  歌$曲#甲|一\n  ","album_id":"10","album_audio_id":20,"sqhash":"SQ1","hash":"NORMAL1","mvhash":"MV1"},
        {"filename":"歌曲二","album_id":"","album_audio_id":null,"sqhash":"","hash":"NORMAL2","mvhash":""},
        {"filename":"只有 MV","sqhash":"","hash":"","mvhash":"MVONLY"},
        {"filename":"没有音源","sqhash":"","hash":""},
        null
    ]}})
}
fn aiting() -> Value {
    json!({"list":[
        {"vod_name":"  爱听合集\n ","vod_play_url":format!("第一|条${AITING}#第二条$https://audio.invalid/second-track.mp3?x=opaque==")},
        {"vod_name":"不使用第二项","vod_play_url":"第二项$https://audio.invalid/wrong.mp3"}
    ]})
}
fn paid() -> Value {
    json!({"error":"这首歌要付费收听","songName":"歌 & +%","author_name":"歌手甲","url":"https://audio.invalid/must-not-use-paid.mp3"})
}
impl Fixture {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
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
                    let body = match uri.path() {
                        "/rank/rank/list" | "/rank/redirected" => ranks().to_string(),
                        "/rank/rank/song" => songs().to_string(),
                        "/play/getSongInfo.php" => json!({"url":PRIMARY,"backup_url":["https://audio.invalid/unused.mp3"]}).to_string(),
                        "/play/mv.php" => json!({"mvdata":{"sq":{"downurl":MV},"le":{"downurl":"https://video.invalid/unused.mp4"}}}).to_string(),
                        "/aiting/yy.php" => aiting().to_string(),
                        "/fallback/search" => "<ul class=mul><li><a href=wrong-song>别的歌曲 歌手甲</a></li><li><a href=wrong-author>歌 &amp; +% 别的歌手</a></li><li><a href=song/42><b>歌 &amp; +%</b> \n 歌手甲</a></li><li><a href=must-not-follow>歌 &amp; +% 歌手甲</a></li></ul>".into(),
                        "/fallback/song/42" => format!("<a id=btn-download-mp3>missing attribute</a><a id=btn-download-mp3 href='{}'>Download</a><a id=btn-download-mp3 href='https://audio.invalid/unused.mp3'>Unused</a>",FALLBACK.replace('&',"&amp;")),
                        _ => return (StatusCode::NOT_FOUND, "unknown fixture").into_response(),
                    };
                    body.into_response()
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
        json!({"key":"kugou-fixture","spiderClass":"com.github.catvod.spider.Kugou","jar":"never-execute-plugin.jar","ext":"ignored-installed-ext","native":{"baseUrl":format!("{}rank/",self.base),"playBaseUrl":format!("{}play/",self.base),"fallbackBaseUrl":format!("{}fallback/",self.base),"aitingBaseUrl":format!("{}aiting/",self.base)},"header":{"Cookie":"private-subscription-cookie","Authorization":"Bearer private-subscription","Referer":"https://private-source.invalid/","X-Private":"private-value"}})
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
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
fn episodes(detail: &Value) -> Vec<Vec<(String, String)>> {
    detail["list"][0]["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .map(|source| {
            source
                .split('#')
                .filter(|item| !item.is_empty())
                .map(|item| {
                    let (name, id) = item.split_once('$').unwrap();
                    (name.into(), id.into())
                })
                .collect()
        })
        .collect()
}
fn no_private_headers(calls: &[Call]) {
    for call in calls {
        for key in ["cookie", "authorization", "referer", "x-private"] {
            assert!(!call.headers.contains_key(key));
        }
    }
}

#[test]
fn kugou_registers_only_the_exact_installed_class_and_capabilities() {
    let site = json!({"spiderClass":"com.github.catvod.spider.Kugou"});
    assert!(native_supported(&site));
    let manifest = native_manifest(&site).unwrap();
    assert_eq!(manifest["id"], "kugou");
    assert_eq!(manifest["fixture"], "spider-kugou-contract-v1");
    assert_eq!(manifest["protocol"], "kugou-rank-music-v1");
    assert_eq!(manifest["liveVerified"], false);
    assert_eq!(
        manifest["capabilities"],
        json!(["init", "home", "category", "detail", "player", "destroy"])
    );
    for class in [
        "Kugou",
        "com.github.catvod.spider.KuGou",
        "com.github.catvod.spider.KugouExtra",
    ] {
        assert!(!native_supported(&json!({"spiderClass":class})));
    }
}

#[tokio::test]
async fn kugou_home_and_lifecycle_do_not_invent_search_home_video_or_aiting_categories() {
    let f = Fixture::new().await;
    assert_eq!(
        f.call("init", json!({})).await.unwrap()["initialized"],
        true
    );
    for filter in [true, false] {
        assert_eq!(
            f.call("home", json!({"filter":filter})).await.unwrap(),
            json!({"class":[{"type_id":"hot","type_name":"热门榜"},{"type_id":"special","type_name":"特色榜"},{"type_id":"global","type_name":"全球榜"}]})
        );
    }
    for method in ["search", "homeVideo", "action", "live"] {
        assert!(f.call(method, json!({"key":"不允许"})).await.is_err());
    }
    assert!(f.calls().is_empty());
    assert_eq!(
        f.call("destroy", json!({})).await.unwrap()["destroyed"],
        true
    );
    assert_eq!(
        f.call("destroy", json!({})).await.unwrap()["destroyed"],
        false
    );
}

#[tokio::test]
async fn kugou_categories_keep_classify_overlap_page_one_and_exact_public_rank_query() {
    let f = Fixture::new().await;
    for (tid, ids) in [
        ("hot", vec!["kugou_1", "kugou_2"]),
        ("special", vec!["kugou_3", "kugou_5"]),
        ("global", vec!["kugou_2", "kugou_4"]),
    ] {
        let result = f
            .call(
                "category",
                json!({"tid":tid,"pg":"1","extend":{"ignored":"do-not-send"}}),
            )
            .await
            .unwrap();
        assert_eq!(result.as_object().unwrap().len(), 1);
        assert_eq!(result["list"].as_array().unwrap().len(), ids.len());
        for (item, id) in result["list"].as_array().unwrap().iter().zip(ids) {
            let rank = id.strip_prefix("kugou_").unwrap();
            assert_eq!(item["vod_id"], id);
            assert_eq!(item["vod_name"], format!(" 榜单 {rank} "));
            assert_eq!(
                item["vod_pic"],
                format!("https://images.invalid/400/{rank}-400.jpg")
            );
        }
    }
    let before = f.calls().len();
    for pg in ["2", "0", "-1", "01", "+1", " 1", "1 ", "not-a-page"] {
        assert_eq!(
            f.call("category", json!({"tid":"hot","pg":pg}))
                .await
                .unwrap(),
            json!({"list":[]})
        );
    }
    assert_eq!(
        f.call("category", json!({"tid":"aiting","pg":"1"}))
            .await
            .unwrap(),
        json!({"list":[]})
    );
    assert_eq!(f.calls().len(), before);
    for call in f.calls() {
        assert_eq!(call.path, "/rank/rank/list");
        assert_eq!(
            call.query,
            HashMap::from([
                ("version".into(), "9108".into()),
                ("plat".into(), "0".into()),
                ("showtype".into(), "2".into()),
                ("parentid".into(), "0".into()),
                ("apiver".into(), "6".into()),
                ("area_code".into(), "1".into()),
                ("withsong".into(), "0".into()),
                ("with_res_tag".into(), "0".into()),
            ])
        );
    }
    no_private_headers(&f.calls());
}

#[tokio::test]
async fn kugou_detail_keeps_sqhash_fallback_album_tokens_mv_and_static_metadata() {
    let f = Fixture::new().await;
    let result = f.call("detail", json!({"ids":["kugou_42"]})).await.unwrap();
    let detail = &result["list"][0];
    assert_eq!(detail["vod_id"], "42");
    assert_eq!(detail["vod_name"], "酷狗音乐");
    assert_eq!(detail["vod_remarks"], "爱音乐爱生活");
    assert_eq!(detail["vod_content"], "花语提醒你:如无法播放请使用影视...");
    assert_eq!(detail["vod_play_from"], "MP3$$$MV");
    let groups = episodes(&result);
    assert_eq!(groups.len(), 2);
    assert_eq!(
        groups[0],
        vec![
            ("  歌 曲 甲 一   ".into(), "kugou-mp3_SQ1_10_20".into()),
            ("歌曲二".into(), "kugou-mp3_NORMAL2__".into()),
        ]
    );
    assert_eq!(
        groups[1],
        vec![
            ("  歌 曲 甲 一   ".into(), "kugou-mv_MV1".into()),
            ("只有 MV".into(), "kugou-mv_MVONLY".into()),
        ]
    );
    assert!(!result.to_string().contains("没有音源"));
    let calls = f.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].path, "/rank/rank/song");
    assert_eq!(
        calls[0].query,
        HashMap::from([
            ("version".into(), "9108".into()),
            ("ranktype".into(), "0".into()),
            ("plat".into(), "0".into()),
            ("pagesize".into(), "200".into()),
            ("area_code".into(), "1".into()),
            ("page".into(), "1".into()),
            ("volid".into(), "35050".into()),
            ("rankid".into(), "42".into()),
            ("with_res_tag".into(), "0".into()),
        ])
    );
    let player = f
        .call("player", json!({"id":groups[0][0].1}))
        .await
        .unwrap();
    assert_eq!(player, json!({"parse":0,"url":PRIMARY,"header":""}));
    assert_eq!(f.calls().last().unwrap().query["hash"], "SQ1");
    no_private_headers(&f.calls());
}

#[tokio::test]
async fn kugou_mp3_preserves_primary_and_first_backup_without_probing_or_guessing() {
    let f = Fixture::new().await;
    assert_eq!(
        f.call("player", json!({"id":"kugou-mp3_HASH_album_audio"}))
            .await
            .unwrap(),
        json!({"parse":0,"url":PRIMARY,"header":""})
    );
    f.reply("/play/getSongInfo.php", json!({"error":"other error","url":"","backup_url":[PRIMARY,"https://audio.invalid/unused.mp3"]}).to_string());
    assert_eq!(
        f.call("player", json!({"id":"kugou-mp3_HASH"}))
            .await
            .unwrap()["url"],
        PRIMARY
    );
    for payload in [
        json!({"url":"","backup_url":["",PRIMARY]}),
        json!({"url":"","backup_url":[]}),
        json!({"url":"javascript:private-media","backup_url":[PRIMARY]}),
        json!({"url":"https://private:secret@audio.invalid/file.mp3","backup_url":[PRIMARY]}),
    ] {
        f.reply("/play/getSongInfo.php", payload.to_string());
        let error = format!(
            "{:#}",
            f.call("player", json!({"id":"kugou-mp3_HASH"}))
                .await
                .unwrap_err()
        );
        for private in ["private-media", "secret", PRIMARY] {
            assert!(!error.contains(private));
        }
    }
    assert_eq!(f.calls().len(), 6);
    for call in f.calls() {
        assert_eq!(call.path, "/play/getSongInfo.php");
        assert_eq!(
            call.query,
            HashMap::from([
                ("cmd".into(), "playInfo".into()),
                ("hash".into(), "HASH".into())
            ])
        );
    }
    no_private_headers(&f.calls());
}

#[tokio::test]
async fn kugou_mv_keeps_sq_key_presence_priority_le_fallback_and_exact_media_user_agent() {
    let f = Fixture::new().await;
    let player = f
        .call("player", json!({"id":"kugou-mv_MV1"}))
        .await
        .unwrap();
    assert_eq!(player["parse"], 0);
    assert_eq!(player["url"], MV);
    let headers: Value = serde_json::from_str(player["header"].as_str().unwrap()).unwrap();
    assert_eq!(headers, json!({"User-Agent":MV_UA}));
    f.reply(
        "/play/mv.php",
        json!({"mvdata":{"le":{"downurl":MV}}}).to_string(),
    );
    assert_eq!(
        f.call("player", json!({"id":"kugou-mv_MV2"}))
            .await
            .unwrap()["url"],
        MV
    );
    for value in [
        json!({"mvdata":{"sq":{"downurl":""},"le":{"downurl":MV}}}),
        json!({"mvdata":{"sq":null,"le":{"downurl":MV}}}),
        json!({"mvdata":{}}),
    ] {
        f.reply("/play/mv.php", value.to_string());
        assert!(
            f.call("player", json!({"id":"kugou-mv_MV1"}))
                .await
                .is_err()
        );
    }
    assert_eq!(f.calls().len(), 5);
    let calls = f.calls();
    assert_eq!(
        calls[0].query,
        HashMap::from([
            ("cmd".into(), "100".into()),
            ("hash".into(), "MV1".into()),
            ("ismp3".into(), "1".into()),
            ("ext".into(), "mp4".into())
        ])
    );
    assert!(calls.iter().all(|call| call.path == "/play/mv.php"));
    no_private_headers(&calls);
}

#[tokio::test]
async fn kugou_aiting_detail_uses_first_record_and_roundtrips_opaque_and_legacy_direct_urls() {
    let f = Fixture::new().await;
    let result = f
        .call("detail", json!({"ids":["aiting_99"]}))
        .await
        .unwrap();
    assert_eq!(result["list"][0]["vod_id"], "99");
    assert_eq!(result["list"][0]["vod_name"], "  爱听合集\n ");
    assert_eq!(result["list"][0]["vod_play_from"], "爱音乐:爱生活");
    let groups = episodes(&result);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].len(), 2);
    assert_eq!(groups[0][0].0, "第一 条");
    let id = &groups[0][0].1;
    assert_eq!(
        String::from_utf8(
            URL_SAFE_NO_PAD
                .decode(id.strip_prefix("aiting:").unwrap())
                .unwrap()
        )
        .unwrap(),
        AITING
    );
    assert_eq!(
        f.call("player", json!({"id":id})).await.unwrap(),
        json!({"parse":0,"url":AITING,"header":""})
    );
    assert_eq!(
        f.call("player", json!({"id":format!("aiting-{PRIMARY}")}))
            .await
            .unwrap()["url"],
        PRIMARY
    );
    assert_eq!(f.calls().len(), 1);
    assert_eq!(f.calls()[0].path, "/aiting/yy.php");
    assert_eq!(
        f.calls()[0].query,
        HashMap::from([
            ("ac".into(), "videolist".into()),
            ("ids".into(), "99".into())
        ])
    );
    no_private_headers(&f.calls());
}

#[tokio::test]
async fn kugou_paid_notice_extracts_first_song_and_author_match_and_first_download_href() {
    let f = Fixture::new().await;
    f.reply("/play/getSongInfo.php", paid().to_string());
    let result = f
        .call("player", json!({"id":"kugou-mp3_PAID_1_2"}))
        .await
        .unwrap();
    assert_eq!(result, json!({"parse":0,"url":FALLBACK,"header":""}));
    let calls = f.calls();
    assert_eq!(
        calls
            .iter()
            .map(|call| call.path.as_str())
            .collect::<Vec<_>>(),
        vec![
            "/play/getSongInfo.php",
            "/fallback/search",
            "/fallback/song/42"
        ]
    );
    assert_eq!(
        calls[1].query,
        HashMap::from([("ac".into(), "歌 & +%".into())])
    );
    assert!(calls[1].raw_query.ends_with("%26+%2B%25"));
    assert!(!calls[1].raw_query.contains("%2525"));
    no_private_headers(&calls);
}

#[tokio::test]
async fn kugou_rejects_invalid_detail_player_and_endpoint_inputs_before_any_request() {
    let f = Fixture::new().await;
    for ids in [
        json!([]),
        json!(["kugou_1", "kugou_2"]),
        json!([123]),
        json!(["kugou_"]),
        json!(["kugou_1&private=secret"]),
        json!(["kugou_../outside"]),
        json!(["aiting_1_other"]),
        json!(["not-the-protocol"]),
        json!([format!("kugou_{}", "x".repeat(513))]),
    ] {
        assert!(f.call("detail", json!({"ids":ids})).await.is_err());
    }
    let mut ids = vec![
        "".into(),
        "kugou-mp3_".into(),
        "kugou-mp3_HASH_1_2_3".into(),
        "kugou-mp3_HASH?private=secret".into(),
        "kugou-mv_".into(),
        "kugou-mv_HASH_extra".into(),
        "aiting:!".into(),
        format!("aiting:{}", URL_SAFE_NO_PAD.encode([255, 254])),
        "aiting-javascript:private-media".into(),
        "aiting-https://private:secret@audio.invalid/file.mp3".into(),
        "aiting-https://audio.invalid/file.mp3\r\nprivate".into(),
        PRIMARY.into(),
        "x".repeat(128 * 1024 + 1),
    ];
    ids.push(format!(
        "aiting:{}",
        URL_SAFE_NO_PAD.encode("https://audio.invalid/".to_owned() + &"x".repeat(64 * 1024))
    ));
    for id in ids {
        let error = format!(
            "{:#}",
            f.call("player", json!({"id":id})).await.unwrap_err()
        );
        assert!(!error.contains("secret"));
        assert!(!error.contains("private-media"));
    }
    assert!(
        f.call("category", json!({"tid":"hot","pg":"x".repeat(33)}))
            .await
            .is_err()
    );
    assert!(
        f.call("category", json!({"tid":"x".repeat(129)}))
            .await
            .is_err()
    );
    for field in ["baseUrl", "playBaseUrl", "fallbackBaseUrl", "aitingBaseUrl"] {
        for address in [
            "file:///private",
            "https://private:secret@example.invalid/",
            "https://example.invalid/?private=secret",
            "https://example.invalid/#private",
        ] {
            let mut site = f.site();
            site["native"][field] = json!(address);
            let error = format!(
                "{:#}",
                f.spider
                    .call(&site, "init", json!({}), 5.0, &CancellationToken::new())
                    .await
                    .unwrap_err()
            );
            assert!(!error.contains("secret"));
        }
    }
    assert!(f.calls().is_empty());
}

#[tokio::test]
async fn kugou_html_fallback_never_uses_unmatched_links_missing_metadata_or_empty_first_matches() {
    let f = Fixture::new().await;
    for value in [
        json!({"error":"要付费","songName":"","author_name":"歌手甲"}),
        json!({"error":"要付费","songName":"歌 & +%","author_name":""}),
    ] {
        let before = f.calls().len();
        f.reply("/play/getSongInfo.php", value.to_string());
        assert!(
            f.call("player", json!({"id":"kugou-mp3_PAID"}))
                .await
                .is_err()
        );
        assert_eq!(f.calls().len(), before + 1);
    }
    for html in [
        "<ul class=mul><li><a href=song/42>歌 &amp; +% 别的歌手</a></li></ul>",
        "<ul class=mul><li><a href=''>歌 &amp; +% 歌手甲</a></li><li><a href=song/42>歌 &amp; +% 歌手甲</a></li></ul>",
        "<a href=song/42>歌 &amp; +% 歌手甲</a>",
    ] {
        let before = f.calls().len();
        f.reply("/play/getSongInfo.php", paid().to_string());
        f.reply("/fallback/search", html.into());
        assert!(
            f.call("player", json!({"id":"kugou-mp3_PAID"}))
                .await
                .is_err()
        );
        assert_eq!(f.calls().len(), before + 2);
    }
    for html in [
        "<video src='https://audio.invalid/not-a-download.mp3'></video>",
        "<a id=btn-download-mp3 href=''>First empty</a><a id=btn-download-mp3 href='https://audio.invalid/must-not-use.mp3'>Next</a>",
        "<a id=btn-download-mp3 href='javascript:private-download'>Invalid</a>",
    ] {
        let before = f.calls().len();
        f.reply("/play/getSongInfo.php", paid().to_string());
        f.reply("/fallback/song/42", html.into());
        let error = format!(
            "{:#}",
            f.call("player", json!({"id":"kugou-mp3_PAID"}))
                .await
                .unwrap_err()
        );
        assert!(!error.contains("private-download"));
        assert_eq!(f.calls().len(), before + 3);
    }
    no_private_headers(&f.calls());
}

#[tokio::test]
async fn kugou_fallback_pages_cannot_escape_the_configured_source_or_forward_private_headers() {
    let f = Fixture::new().await;
    let other = Fixture::new().await;
    for address in [
        format!("{}private", other.base),
        "../private".into(),
        "//outside.invalid/private".into(),
        "https://user:secret@outside.invalid/private".into(),
        "song/42#private".into(),
        r"\outside.invalid\private".into(),
    ] {
        let before = f.calls().len();
        f.reply("/play/getSongInfo.php", paid().to_string());
        f.reply(
            "/fallback/search",
            format!("<ul class=mul><li><a href='{address}'>歌 &amp; +% 歌手甲</a></li></ul>"),
        );
        let error = format!(
            "{:#}",
            f.call("player", json!({"id":"kugou-mp3_PAID"}))
                .await
                .unwrap_err()
        );
        assert!(!error.contains("secret"));
        assert!(!error.contains("/private"));
        assert_eq!(f.calls().len(), before + 2);
    }
    assert!(other.calls().is_empty());
    no_private_headers(&f.calls());
}

#[tokio::test]
async fn kugou_malformed_http_json_and_required_arrays_fail_without_exposing_response_payloads() {
    let f = Fixture::new().await;
    for body in [
        "<private-fixture-json>",
        "[]",
        "null",
        "{}",
        "{\"data\":{\"info\":null}}",
    ] {
        f.reply("/rank/rank/list", body.into());
        let error = format!(
            "{:#}",
            f.call("category", json!({"tid":"hot","pg":"1"}))
                .await
                .unwrap_err()
        );
        assert!(!error.contains("private-fixture-json"));
    }
    for body in ["{}", "{\"data\":{}}"] {
        f.reply("/rank/rank/song", body.into());
        assert!(f.call("detail", json!({"ids":["kugou_42"]})).await.is_err());
    }
    for value in [
        json!({}),
        json!({"list":[]}),
        json!({"list":[null]}),
        json!({"list":[{"vod_play_url":"not-an-episode"}]}),
    ] {
        f.reply("/aiting/yy.php", value.to_string());
        assert!(
            f.call("detail", json!({"ids":["aiting_99"]}))
                .await
                .is_err()
        );
    }
    f.reply(
        "/aiting/yy.php",
        json!({"list":[{"vod_name":"空合集","vod_play_url":""}]}).to_string(),
    );
    assert_eq!(
        f.call("detail", json!({"ids":["aiting_99"]}))
            .await
            .unwrap()["list"][0]["vod_play_url"],
        ""
    );
    f.special(
        "/play/getSongInfo.php",
        Reply {
            status: 503,
            body: "private-fixture-error".into(),
            location: None,
            delay: 0,
        },
    );
    let error = format!(
        "{:#}",
        f.call("player", json!({"id":"kugou-mp3_HASH"}))
            .await
            .unwrap_err()
    );
    assert!(error.contains("503"));
    assert!(!error.contains("private-fixture-error"));
}

#[tokio::test]
async fn kugou_enforces_item_field_episode_html_and_four_megabyte_response_budgets() {
    let f = Fixture::new().await;
    for path in ["/rank/rank/list", "/rank/rank/song"] {
        f.reply(
            path,
            json!({"data":{"info":vec![json!({});2049]}}).to_string(),
        );
        let result = if path.ends_with("list") {
            f.call("category", json!({"tid":"hot","pg":"1"})).await
        } else {
            f.call("detail", json!({"ids":["kugou_42"]})).await
        };
        assert!(format!("{:#}", result.unwrap_err()).contains("预算"));
    }
    f.reply(
        "/rank/rank/list",
        json!({"data":{"info":[{"classify":"1","rankid":"1","rankname":"x".repeat(64*1024+1)}]}})
            .to_string(),
    );
    assert!(
        format!(
            "{:#}",
            f.call("category", json!({"tid":"hot"})).await.unwrap_err()
        )
        .contains("预算")
    );
    let episodes = (0..2049)
        .map(|i| format!("{i}$http://a/1"))
        .collect::<Vec<_>>()
        .join("#");
    f.reply(
        "/aiting/yy.php",
        json!({"list":[{"vod_play_url":episodes}]}).to_string(),
    );
    assert!(
        format!(
            "{:#}",
            f.call("detail", json!({"ids":["aiting_99"]}))
                .await
                .unwrap_err()
        )
        .contains("预算")
    );
    f.reply("/play/getSongInfo.php", paid().to_string());
    f.reply(
        "/fallback/search",
        format!(
            "<ul class=mul>{}</ul>",
            "<li><a href=song/42>不匹配歌曲</a></li>".repeat(2049)
        ),
    );
    assert!(
        format!(
            "{:#}",
            f.call("player", json!({"id":"kugou-mp3_PAID"}))
                .await
                .unwrap_err()
        )
        .contains("预算")
    );
    f.reply("/rank/rank/list", "x".repeat(4 * 1024 * 1024 + 1));
    assert!(
        format!(
            "{:#}",
            f.call("category", json!({"tid":"hot"})).await.unwrap_err()
        )
        .contains("4MB")
    );
}

#[tokio::test]
async fn kugou_follows_same_origin_redirects_and_rejects_cross_origin_before_target_requests() {
    let f = Fixture::new().await;
    let other = Fixture::new().await;
    f.special(
        "/rank/rank/list",
        Reply {
            status: 302,
            body: String::new(),
            location: Some("/rank/redirected".into()),
            delay: 0,
        },
    );
    assert!(f.call("category", json!({"tid":"hot"})).await.is_ok());
    assert_eq!(f.calls().len(), 2);
    for path in [
        "/rank/rank/list",
        "/play/getSongInfo.php",
        "/fallback/search",
    ] {
        if path == "/fallback/search" {
            f.reply("/play/getSongInfo.php", paid().to_string());
        }
        f.special(
            path,
            Reply {
                status: 307,
                body: String::new(),
                location: Some(format!("{}private-target", other.base)),
                delay: 0,
            },
        );
        let result = if path == "/rank/rank/list" {
            f.call("category", json!({"tid":"hot"})).await
        } else {
            f.call("player", json!({"id":"kugou-mp3_HASH"})).await
        };
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("跨域"));
        assert!(!error.contains("private-target"));
    }
    assert!(other.calls().is_empty());
    no_private_headers(&f.calls());
}

#[tokio::test]
async fn kugou_cancellation_timeout_and_destroy_abort_the_current_request() {
    let f = Fixture::new().await;
    let site = f.site();
    let params = json!({"tid":"hot"});
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        f.spider
            .call(&site, "category", params.clone(), 5.0, &cancel)
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    assert!(f.calls().is_empty());
    f.special(
        "/rank/rank/list",
        Reply {
            status: 200,
            body: ranks().to_string(),
            location: None,
            delay: 3000,
        },
    );
    let cancel = CancellationToken::new();
    let pending = f
        .spider
        .call(&site, "category", params.clone(), 5.0, &cancel);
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
        "/rank/rank/list",
        Reply {
            status: 200,
            body: ranks().to_string(),
            location: None,
            delay: 3000,
        },
    );
    let start = Instant::now();
    let error = format!(
        "{:#}",
        f.spider
            .call(
                &site,
                "category",
                params.clone(),
                1.0,
                &CancellationToken::new()
            )
            .await
            .unwrap_err()
    );
    assert!(error.contains("超时") || error.contains("timed out"));
    assert!(start.elapsed() < Duration::from_secs(2));
    f.special(
        "/rank/rank/list",
        Reply {
            status: 200,
            body: ranks().to_string(),
            location: None,
            delay: 3000,
        },
    );
    let before = f.calls().len();
    let pending = f.call("category", params);
    let destroy = async {
        let end = Instant::now() + Duration::from_secs(2);
        while f.calls().len() == before {
            assert!(Instant::now() < end);
            tokio::task::yield_now().await;
        }
        f.call("destroy", json!({})).await.unwrap()
    };
    let (result, destroyed) = tokio::join!(pending, destroy);
    assert!(result.unwrap_err().to_string().contains("销毁"));
    assert_eq!(destroyed["destroyed"], true);
}
