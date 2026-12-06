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
    spider::{Spider, native_manifest, native_supported},
    storage::Store,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct Call {
    method: Method,
    uri: String,
    headers: HeaderMap,
    body: String,
}
struct Fixture {
    base: String,
    calls: Arc<Mutex<Vec<Call>>>,
    responses: Arc<Mutex<HashMap<String, Value>>>,
    spider: Spider,
    task: tokio::task::JoinHandle<()>,
    _folder: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
fn huya() -> Value {
    json!({"data":{"liveStatus":"ON","profileInfo":{"uid":123},"stream":{
    "flv":{"multiLine":[{"cdnType":"TX","url":"http://hy.invalid/a.flv?sig=a%2Fb+keep&ratio=9"},{"cdnType":"HS","url":"https://hy.invalid/b.flv?sig=second"}],"rateArray":[{"iBitRate":0,"sDisplayName":"原画"},{"iBitRate":4000,"sDisplayName":"超清"}]},
    "hls":{"multiLine":[{"cdnType":"AL","url":"https://hy.invalid/a.m3u8?sig=a%2Fb+keep&ratio=9"},{"cdnType":"TX","url":"https://hy.invalid/b.m3u8?sig=second"}],"rateArray":[{"iBitRate":0,"sDisplayName":"原画"},{"iBitRate":2000,"sDisplayName":"高清"}]},"baseSteamInfoList":[]}}})
}
fn bili() -> Value {
    json!({"code":0,"data":{"live_status":1,"playurl_info":{"playurl":{"stream":[{"format":[{"format_name":"ts","codec":[
    {"codec_name":"avc","current_qn":10000,"base_url":"/avc.m3u8","url_info":[{"host":"https://bili-a.invalid","extra":"?sig=a%2Fb+keep"},{"host":"https://bili-b.invalid","extra":"?sig=second"}]},
    {"codec_name":"hevc","current_qn":400,"base_url":"/hevc.m3u8","url_info":[{"host":"https://bili-a.invalid","extra":"?sig=hevc"},{"host":"https://bili-b.invalid","extra":"?sig=hevc-second"}]}]}]}]}}}})
}
impl Fixture {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let responses = Arc::new(Mutex::new(HashMap::<String, Value>::new()));
        let app=Router::new().fallback(any({let calls=calls.clone();let responses=responses.clone();move |method:Method,uri:Uri,headers:HeaderMap,body:Bytes|{let calls=calls.clone();let responses=responses.clone();async move{
            calls.lock().unwrap().push(Call{method,uri:uri.to_string(),headers,body:String::from_utf8(body.to_vec()).unwrap()});
            if uri.path().starts_with("/slow/"){tokio::time::sleep(Duration::from_secs(3)).await;return axum::Json(huya()).into_response();}
            if uri.path().starts_with("/large/"){return "x".repeat(8*1024*1024+1).into_response();}
            if uri.path().starts_with("/redirect/"){return (StatusCode::FOUND,[("Location","https://must-not-probe.invalid/?secret=private")]).into_response();}
            if let Some(value)=responses.lock().unwrap().get(uri.path()).cloned(){return axum::Json(value).into_response();}
            let payload=match uri.path(){
                "/hy-categories/liveconfig/game/bussLive"=>json!({"data":[{"gid":1,"gameFullName":"英雄联盟"},{"gid":2168,"gameFullName":"颜值"}]}),
                "/dy-mobile/api/cate/list"=>json!({"code":0,"data":{"cate2Info":[{"shortName":"science","cate2Id":9,"cate2Name":"科技文化","pic":"https://pic.invalid/dy.jpg"}]}}),
                "/bl/room/v1/Area/getList"=>json!({"code":0,"data":[{"id":2,"list":[{"id":86,"name":"英雄联盟","pic":"https://pic.invalid/bl.jpg"}]},{"id":3,"list":[{"id":100,"name":"音乐"}]}]}),
                "/hy/cache.php"=>json!({"data":{"datas":[{"profileRoom":123,"roomName":"虎牙 房间+一","screenshot":"https://pic.invalid/hy.jpg","totalCount":1000},{"roomId":456,"nick":"主播二","totalCount":400}]}}),
                "/dy/gapi/rkc/directory/mixListV1/3_32/2"=>json!({"error":0,"data":{"rl":[{"rid":20,"rn":"斗鱼推荐","rs1":"https://pic.invalid/dy-rec.jpg","ol":300}]}}),
                "/dy-mobile/api/room/list"=>json!({"code":0,"data":{"list":[{"rid":23,"roomName":"斗鱼房间","cate2Id":9,"roomSrc":"https://pic.invalid/dy.jpg","hn":400},{"rid":24,"roomName":"其他分类","cate2Id":7}]}}),
                "/bl/room/v3/area/getRoomList"=>json!({"code":0,"data":{"list":[{"roomid":789,"title":"哔哩直播","uname":"主播","cover":"https://pic.invalid/bl.jpg","online":90}]}}),
                "/hy-profile/cache.php"=>huya(),
                "/bl/xlive/web-room/v2/index/getRoomPlayInfo"=>bili(),
                "/dy/wgapi/livenc/liveweb/websec/getEncryption"=>json!({"error":0,"data":{"rand_str":"public-challenge","key":"public-key","enc_time":2,"enc_data":"opaque+challenge/slash="}}),
                "/dy/lapi/live/getH5PlayV1/23"=>json!({"error":0,"data":{"rate":3,"rtmp_url":"https://dy.invalid/live","rtmp_live":"room23.flv?sig=a%2Fb+keep","multirates":[{"rate":0,"name":"蓝光"},{"rate":2,"name":"高清"},{"rate":2,"name":"重复"}]}}),
                _=>return (StatusCode::NOT_FOUND,"unknown fixture").into_response(),
            };axum::Json(payload).into_response()
        }}}));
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
            spider,
            task,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"alllive-fixture","spiderClass":"com.github.catvod.spider.Alllive","jar":"must-not-load-java.jar","ext":{"douyu_cookie":"dy_did=public-did; acf_auth=private-douyu"},"header":{"Cookie":"generic-private-cookie","Authorization":"Bearer private-api","X-Api-Key":"private-key"},"native":{"baseUrl":self.base,"huyaBaseUrl":format!("{}/hy/",self.base),"huyaProfileBaseUrl":format!("{}/hy-profile/",self.base),"huyaCategoryBaseUrl":format!("{}/hy-categories/",self.base),"douyuBaseUrl":format!("{}/dy/",self.base),"douyuMobileBaseUrl":format!("{}/dy-mobile/",self.base),"biliBaseUrl":format!("{}/bl/",self.base)}})
    }
    async fn call(&self, site: &Value, method: &str, params: Value) -> anyhow::Result<Value> {
        assert!(
            native_supported(site),
            "Alllive must use Rust before any plugin execution"
        );
        self.spider
            .call(site, method, params, 5.0, &CancellationToken::new())
            .await
    }
    fn response(&self, path: &str, payload: Value) {
        self.responses.lock().unwrap().insert(path.into(), payload);
    }
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
    async fn detail(&self, platform: &str) -> Value {
        self.call(&self.site(),"detail",json!({"ids":[format!("play|{platform}|{}|{}",match platform{"douyu"=>"23","huya"=>"123",_=>"789"},"直播+房间%2B一")]})).await.unwrap()
    }
}
fn episodes(detail: &Value) -> Vec<String> {
    detail["list"][0]["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .map(|line| line.split_once('$').unwrap().1.to_owned())
        .collect()
}
fn query(uri: &str) -> HashMap<String, String> {
    url::Url::parse(&format!("http://fixture.invalid{uri}"))
        .unwrap()
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}
fn form(call: &Call) -> HashMap<String, String> {
    url::form_urlencoded::parse(call.body.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}
fn token(id: &str) -> Value {
    serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(id.strip_prefix("alllive:").unwrap())
            .unwrap(),
    )
    .unwrap()
}
fn play_token(url: &str) -> String {
    format!(
        "alllive:{}",
        URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&json!({"platform":"huya","room":"123","name":"直播","url":url}))
                .unwrap()
        )
    )
}

#[tokio::test]
async fn alllive_douyu_rtmp_fields_keep_signed_stream_and_do_not_connect_to_media() {
    let f = Fixture::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("rtmp://{}/live", listener.local_addr().unwrap());
    let stream = "room23?sig=a%2Fb+keep&blank=&token=signed%2Bkey";
    let expected = format!("{root}/{stream}");
    for rates in [json!([]), json!([{"rate":3,"name":"蓝光"}])] {
        f.response("/dy/lapi/live/getH5PlayV1/23", json!({"error":0,"data":{"rate":3,"rtmp_url":root,"rtmp_live":stream,"multirates":rates}}));
        let detail = f.detail("douyu").await;
        let id = &episodes(&detail)[0];
        let played = f.call(&f.site(), "player", json!({"id":id})).await.unwrap();
        assert_eq!(played["url"], expected);
        assert_eq!(played["header"], json!({}));
        assert_eq!(played["parse"], 0);
    }
    assert_eq!(f.calls().len(), 8);
    for call in f.calls() {
        assert!(call.uri.starts_with("/dy/"));
        assert_eq!(
            call.headers["cookie"],
            "dy_did=public-did; acf_auth=private-douyu"
        );
        assert!(!call.headers.contains_key("authorization"));
        assert!(!call.headers.contains_key("x-api-key"));
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(40), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn alllive_live_transports_return_no_http_headers_or_media_connections() {
    let f = Fixture::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = listener.local_addr().unwrap();
    for address in [
        format!("rtmp://{host}/live/room%2F23?sig=a%2Fb+keep&blank=&ratio=9"),
        format!("rtsp://user:private-secret@{host}/live/room%2F23"),
        format!("udp://@:{port}", port = host.port()),
        format!("rtp://127.0.0.1:{port}", port = host.port()),
    ] {
        for id in [address.clone(), play_token(&address)] {
            let played = f
                .call(&f.site(), "player", json!({"id":id,"flag":"douyu"}))
                .await
                .unwrap();
            assert_eq!(played["url"], address);
            assert_eq!(played["header"], json!({}));
        }
    }
    assert!(f.calls().is_empty());
    assert!(
        tokio::time::timeout(Duration::from_millis(40), listener.accept())
            .await
            .is_err()
    );
    let http = f
        .call(
            &f.site(),
            "player",
            json!({"id":"https://hy.invalid/live/room.flv?sig=a%2Fb+keep","flag":"huya"}),
        )
        .await
        .unwrap();
    assert_eq!(http["header"]["Origin"], "https://www.huya.com");
    assert_eq!(http["header"].as_object().unwrap().len(), 3);
    assert!(f.calls().is_empty());
}

#[tokio::test]
async fn alllive_huya_rtmp_multilines_preserve_protocol_signed_octets_and_ratio() {
    let f = Fixture::new().await;
    let address = "rtmp://hy.invalid/live/room?sig=a%2Fb+keep&ratio=9&blank=";
    f.response("/hy-profile/cache.php", json!({"data":{"liveStatus":"ON","stream":{"flv":{"multiLine":[{"cdnType":"TX","url":address}],"rateArray":[{"iBitRate":0,"sDisplayName":"原画"},{"iBitRate":4000,"sDisplayName":"超清"}]}}}}));
    let detail = f.detail("huya").await;
    let ids = episodes(&detail);
    assert_eq!(ids.len(), 2);
    assert_eq!(
        token(&ids[0])["url"],
        "rtmp://hy.invalid/live/room?sig=a%2Fb+keep&ratio=0&blank="
    );
    assert_eq!(
        token(&ids[1])["url"],
        "rtmp://hy.invalid/live/room?sig=a%2Fb+keep&ratio=4000&blank="
    );
    let count = f.calls().len();
    let played = f
        .call(&f.site(), "player", json!({"id":ids[1]}))
        .await
        .unwrap();
    assert_eq!(played["header"], json!({}));
    assert_eq!(played["url"], token(&ids[1])["url"]);
    assert_eq!(f.calls().len(), count);
}

#[tokio::test]
async fn alllive_rejects_unvalidated_stream_protocols_before_any_media_connection() {
    let f = Fixture::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = listener.local_addr().unwrap();
    for address in [
        format!("rtmp://user:private-secret@{host}/live/room"),
        format!("rtmp://@{host}/live/room?private-secret"),
        format!("rtmp://{host}/live/room#private-secret"),
        format!("rtmp://{host}/live/room\u{0000}?private-secret"),
        format!("rtmp://{host}/live/room\t?private-secret"),
        format!("rtmp://{host}/live/room\\private-secret"),
        format!("rtmps://{host}/live/private-secret"),
        format!("rtmpe://{host}/live/private-secret"),
        format!("rtsp://@{host}/live/private-secret"),
        format!("rtsp://{host}/live/room#private-secret"),
        "rtsp://224.0.0.1/live/private-secret".to_owned(),
        format!("rtsps://{host}/live/private-secret"),
        format!("udp://{host}/private-secret"),
        format!("rtp://{host}/private-secret"),
        "file:///C:/private-secret".to_owned(),
    ] {
        for id in [address.clone(), play_token(&address)] {
            let error = f
                .call(&f.site(), "player", json!({"id":id}))
                .await
                .unwrap_err();
            assert!(!format!("{error:#}").contains("private-secret"));
        }
        let (root, stream) = address.rsplit_once('/').unwrap();
        f.response(
            "/dy/lapi/live/getH5PlayV1/23",
            json!({"error":0,"data":{"rtmp_url":root,"rtmp_live":stream}}),
        );
        let error = f
            .call(&f.site(), "player", json!({"id":"play|douyu|23|0"}))
            .await
            .unwrap_err();
        assert!(!format!("{error:#}").contains("private-secret"));
    }
    assert!(f.calls().iter().all(|call| call.uri.starts_with("/dy/")));
    assert!(
        tokio::time::timeout(Duration::from_millis(40), listener.accept())
            .await
            .is_err()
    );
    let before = f.calls().len();
    for field in ["huyaBaseUrl", "douyuBaseUrl", "biliBaseUrl"] {
        let mut site = f.site();
        site["native"][field] = json!(format!("rtmp://{host}/live/room"));
        assert!(f.call(&site, "init", json!({})).await.is_err());
    }
    assert_eq!(f.calls().len(), before);
}

#[tokio::test]
async fn alllive_home_and_lifecycle_are_native_and_do_not_probe_a_host() {
    let f = Fixture::new().await;
    let site = f.site();
    assert_eq!(
        f.call(&site, "init", json!({})).await.unwrap()["initialized"],
        true
    );
    let home = f.call(&site, "home", json!({})).await.unwrap();
    assert_eq!(
        home["class"],
        json!([{"type_id":"huya","type_name":"虎牙"},{"type_id":"douyu","type_name":"斗鱼"},{"type_id":"bili","type_name":"哔哩"}])
    );
    for method in ["homeVideo", "search"] {
        assert!(
            f.call(&site, method, json!({"key":"直播"}))
                .await
                .unwrap_err()
                .to_string()
                .contains("不支持")
        );
    }
    assert_eq!(
        f.call(&site, "destroy", json!({})).await.unwrap()["destroyed"],
        true
    );
    assert_eq!(
        f.call(&site, "destroy", json!({})).await.unwrap()["destroyed"],
        false
    );
    assert!(f.calls().is_empty());
}

#[tokio::test]
async fn alllive_categories_keep_platform_ids_and_bili_parent_areas() {
    let f = Fixture::new().await;
    let site = f.site();
    let hy = f
        .call(&site, "category", json!({"tid":"huya","pg":1}))
        .await
        .unwrap();
    assert_eq!(hy["list"].as_array().unwrap().len(), 2);
    assert_eq!(hy["list"][0]["vod_id"], "room|huya|1");
    assert_eq!(hy["list"][0]["vod_tag"], "folder");
    let dy = f
        .call(&site, "category", json!({"tid":"douyu"}))
        .await
        .unwrap();
    assert_eq!(dy["list"][0]["vod_id"], "room|douyu|science~9");
    let bl = f
        .call(&site, "category", json!({"tid":"bili"}))
        .await
        .unwrap();
    assert_eq!(bl["list"][1]["vod_id"], "room|bili|3~100");
    let calls = f.calls();
    let buss = calls
        .iter()
        .filter(|c| c.uri.contains("bussLive"))
        .map(|c| query(&c.uri)["bussType"].clone())
        .collect::<Vec<_>>();
    assert_eq!(buss, ["1", "2", "8"]);
    f.response("/bl/room/v1/Area/getList", json!({"code":0,"data":[]}));
    let fallback = f
        .call(&site, "category", json!({"tid":"bili"}))
        .await
        .unwrap();
    assert_eq!(fallback["list"][0]["vod_id"], "room|bili|86");
}

#[tokio::test]
async fn alllive_room_lists_preserve_paging_titles_and_legacy_ids() {
    let f = Fixture::new().await;
    let site = f.site();
    let hy = f
        .call(&site, "category", json!({"tid":"room|huya|1","pg":2}))
        .await
        .unwrap();
    assert_eq!(hy["page"], 2);
    assert_eq!(hy["pagecount"], 3);
    assert_eq!(
        hy["list"][0]["vod_id"],
        "play|huya|123|%E8%99%8E%E7%89%99+%E6%88%BF%E9%97%B4%2B%E4%B8%80"
    );
    let recommend = f
        .call(&site, "category", json!({"tid":"room|douyu|LOL","pg":2}))
        .await
        .unwrap();
    assert_eq!(recommend["list"][0]["vod_name"], "斗鱼推荐");
    let dy = f
        .call(
            &site,
            "category",
            json!({"tid":"room|douyu|science~9","pg":3}),
        )
        .await
        .unwrap();
    assert_eq!(dy["list"].as_array().unwrap().len(), 1);
    assert_eq!(
        dy["list"][0]["vod_id"],
        "play|douyu|23|%E6%96%97%E9%B1%BC%E6%88%BF%E9%97%B4"
    );
    f.call(&site, "category", json!({"tid":"room|bili|3~100","pg":4}))
        .await
        .unwrap();
    f.call(&site, "category", json!({"tid":"room|bili|86","pg":2}))
        .await
        .unwrap();
    let calls = f.calls();
    let hy_query = query(
        &calls
            .iter()
            .find(|c| c.uri.starts_with("/hy/cache.php"))
            .unwrap()
            .uri,
    );
    assert_eq!(hy_query["gameId"], "1");
    assert_eq!(hy_query["page"], "2");
    let dy_query = query(
        &calls
            .iter()
            .find(|c| c.uri.starts_with("/dy-mobile/api/room/list"))
            .unwrap()
            .uri,
    );
    assert_eq!(dy_query["type"], "science");
    assert_eq!(dy_query["page"], "3");
    let bl = calls
        .iter()
        .filter(|c| c.uri.starts_with("/bl/room/v3/area/getRoomList"))
        .map(|c| query(&c.uri))
        .collect::<Vec<_>>();
    assert_eq!(bl[0]["parent_area_id"], "3");
    assert_eq!(bl[0]["area_id"], "100");
    assert_eq!(bl[0]["page"], "4");
    assert_eq!(bl[1]["parent_area_id"], "2");
    assert_eq!(bl[1]["area_id"], "86");
    f.response("/hy/cache.php", json!({"data":{"datas":[]}}));
    let empty = f
        .call(&site, "category", json!({"tid":"room|huya|1","pg":5}))
        .await
        .unwrap();
    assert_eq!(empty["pagecount"], 5);
    assert_eq!(empty["list"], json!([]));
}

#[tokio::test]
async fn alllive_huya_exposes_all_flv_hls_cdn_and_quality_combinations() {
    let f = Fixture::new().await;
    let detail = f.detail("huya").await;
    assert_eq!(detail["list"][0]["vod_name"], "直播 房间+一");
    let ids = episodes(&detail);
    assert_eq!(ids.len(), 8);
    assert_eq!(
        detail["list"][0]["vod_play_from"]
            .as_str()
            .unwrap()
            .split("$$$")
            .count(),
        8
    );
    let urls = ids
        .iter()
        .map(|id| token(id)["url"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert!(
        urls.iter()
            .all(|url| url.starts_with("https://") && !url.contains("18771"))
    );
    assert!(
        urls.iter()
            .any(|url| url == "https://hy.invalid/a.flv?sig=a%2Fb+keep&ratio=4000")
    );
    assert!(
        urls.iter()
            .any(|url| url == "https://hy.invalid/a.m3u8?sig=a%2Fb+keep&ratio=2000")
    );
    let before = f.calls().len();
    let player = f
        .call(&f.site(), "player", json!({"id":ids[3]}))
        .await
        .unwrap();
    assert_eq!(player["parse"], 0);
    assert_eq!(player["url"], urls[3]);
    assert_eq!(f.calls().len(), before);
    let old = f
        .call(
            &f.site(),
            "player",
            json!({"id":"play|huya|123|%E8%B6%85%E6%B8%85"}),
        )
        .await
        .unwrap();
    assert!(old["url"].as_str().unwrap().ends_with("ratio=4000"));
}

#[tokio::test]
async fn alllive_huya_signs_all_base_streams_in_rust_and_keeps_raw_anticode() {
    let f = Fixture::new().await;
    f.response("/hy-profile/cache.php",json!({"data":{"liveStatus":"ON","profileInfo":{"uid":123},"stream":{"baseSteamInfoList":[{"sHlsUrl":"http://hy-a.invalid/old/path","sStreamName":"stream_a","sCdnType":"AL"},{"sHlsUrl":"https://hy-b.invalid","sStreamName":"stream_b","sCdnType":"TX"}]}}}));
    let detail = f.detail("huya").await;
    let ids = episodes(&detail);
    assert_eq!(ids.len(), 8);
    for id in ids {
        let t = token(&id);
        let url = url::Url::parse(t["url"].as_str().unwrap()).unwrap();
        let q = url.query_pairs().into_owned().collect::<HashMap<_, _>>();
        let now = q["seqid"]
            .strip_prefix("123")
            .unwrap()
            .parse::<u128>()
            .unwrap();
        let stream = url
            .path()
            .strip_prefix("/src/")
            .unwrap()
            .strip_suffix(".m3u8")
            .unwrap();
        let inner = format!("{:x}", md5::compute(format!("{}|huya_adr|102", q["seqid"])));
        let secret = format!(
            "{:x}",
            md5::compute(format!(
                "DWq8BcJ3h6DJt6TY_123_{stream}_{inner}_{}",
                q["wsTime"]
            ))
        );
        assert_eq!(q["wsSecret"], secret);
        assert_eq!(q["wsTime"], format!("{:x}", now / 1000 + 21600));
        assert_eq!(q["ctype"], "huya_adr");
        assert_eq!(q["uid"], "123");
        assert_eq!(q["fs"], "bgct");
        assert_eq!(q["ver"], "1");
        assert_eq!(q["t"], "102");
        assert!(["0", "2000", "4000", "8000"].contains(&q["ratio"].as_str()));
    }
    f.response("/hy-profile/cache.php",json!({"data":{"stream":{"baseSteamInfoList":[{"sHlsUrl":"https://hy.invalid/live","sStreamName":"stream_a","sHlsUrlSuffix":"m3u8","sHlsAntiCode":"sig=a%2Fb+keep&ratio=9"}]}}}));
    let detail = f.detail("huya").await;
    assert_eq!(
        token(&episodes(&detail)[0])["url"],
        "https://hy.invalid/live/stream_a.m3u8?sig=a%2Fb+keep&ratio=0"
    );
}

#[test]
fn alllive_registers_only_the_exact_cached_class_and_redacts_its_manifest() {
    let site = json!({"spiderClass":"com.github.catvod.spider.Alllive","ext":"douyu_cookie=acf_auth=fixture-secret"});
    assert!(native_supported(&site));
    let manifest = native_manifest(&site).unwrap();
    assert_eq!(manifest["id"], "alllive");
    assert_eq!(manifest["liveVerified"], false);
    assert_eq!(
        manifest["capabilities"],
        json!(["init", "home", "category", "detail", "player", "destroy"])
    );
    assert!(!manifest.to_string().contains("fixture-secret"));
    assert!(!native_supported(
        &json!({"spiderClass":"com.github.catvod.spider.ALLLive"})
    ));
    assert!(!native_supported(
        &json!({"spiderClass":"com.github.catvod.spider.AllLive"})
    ));
}

#[tokio::test]
async fn alllive_douyu_solves_md5_challenge_and_preserves_all_unique_rates() {
    let f = Fixture::new().await;
    let detail = f.detail("douyu").await;
    let ids = episodes(&detail);
    assert_eq!(ids.len(), 2);
    assert_eq!(token(&ids[0])["rate"], "3");
    assert_eq!(token(&ids[1])["rate"], "2");
    assert_eq!(token(&ids[0])["name"], "蓝光");
    let played = f
        .call(&f.site(), "player", json!({"id":ids[1]}))
        .await
        .unwrap();
    assert_eq!(
        played["url"],
        "https://dy.invalid/live/room23.flv?sig=a%2Fb+keep"
    );
    f.call(&f.site(), "player", json!({"id":"play|douyu|23|3"}))
        .await
        .unwrap();
    let calls = f.calls();
    let challenges = calls
        .iter()
        .filter(|c| c.uri.contains("getEncryption"))
        .collect::<Vec<_>>();
    assert_eq!(challenges.len(), 3);
    assert!(
        challenges
            .iter()
            .all(|c| query(&c.uri)["did"] == "public-did")
    );
    let posts = calls
        .iter()
        .filter(|c| c.method == Method::POST)
        .collect::<Vec<_>>();
    assert_eq!(posts.len(), 3);
    for (call, rate) in posts.iter().zip(["0", "2", "3"]) {
        assert_eq!(call.headers["referer"], "https://www.douyu.com/23");
        assert_eq!(
            call.headers["content-type"],
            "application/x-www-form-urlencoded"
        );
        let values = form(call);
        assert_eq!(values.len(), 6);
        assert_eq!(values["v"], "22032021");
        assert_eq!(values["rate"], rate);
        assert_eq!(values["did"], "public-did");
        assert_eq!(values["enc_data"], "opaque+challenge/slash=");
        let mut rand = "public-challenge".to_owned();
        for _ in 0..2 {
            rand = format!("{:x}", md5::compute(format!("{rand}public-key")));
        }
        assert_eq!(
            values["auth"],
            format!(
                "{:x}",
                md5::compute(format!("{rand}public-key23{}", values["tt"]))
            )
        );
        assert!(values["tt"].parse::<u64>().unwrap() > 0);
    }
}

#[tokio::test]
async fn alllive_bili_preserves_all_returned_codecs_cdns_and_signed_octets() {
    let f = Fixture::new().await;
    let detail = f.detail("bili").await;
    let ids = episodes(&detail);
    assert_eq!(ids.len(), 4);
    let values = ids.iter().map(|id| token(id)).collect::<Vec<_>>();
    assert_eq!(
        values[0]["url"],
        "https://bili-a.invalid/avc.m3u8?sig=a%2Fb+keep"
    );
    assert_eq!(
        values[3]["url"],
        "https://bili-b.invalid/hevc.m3u8?sig=hevc-second"
    );
    assert!(values[0]["name"].as_str().unwrap().contains("AVC"));
    assert!(values[3]["name"].as_str().unwrap().contains("HEVC"));
    assert_eq!(values[3]["rate"], "400");
    let before = f.calls().len();
    let played = f
        .call(&f.site(), "player", json!({"id":ids[3]}))
        .await
        .unwrap();
    assert_eq!(played["url"], values[3]["url"]);
    assert_eq!(f.calls().len(), before);
    let old = f
        .call(&f.site(), "player", json!({"id":"play|bili|789"}))
        .await
        .unwrap();
    assert_eq!(old["url"], values[0]["url"]);
    let direct = f
        .call(
            &f.site(),
            "player",
            json!({"id":"https://bili.invalid/raw.m3u8?sig=a%2Fb+keep","flag":"bili"}),
        )
        .await
        .unwrap();
    assert_eq!(
        direct["url"],
        "https://bili.invalid/raw.m3u8?sig=a%2Fb+keep"
    );
    let calls = f.calls();
    let q = query(&calls[0].uri);
    assert_eq!(q.len(), 7);
    assert_eq!(q["room_id"], "789");
    assert_eq!(q["protocol"], "1");
    assert_eq!(q["format"], "0,1,2");
    assert_eq!(q["codec"], "0,1");
    assert_eq!(q["qn"], "10000");
    assert_eq!(q["platform"], "h5");
    assert_eq!(q["ptype"], "8");
}

#[tokio::test]
async fn alllive_keeps_credentials_platform_scoped_even_on_the_same_origin() {
    let f = Fixture::new().await;
    for name in ["huya", "douyu", "bili"] {
        let detail = f.detail(name).await;
        let played = f
            .call(&f.site(), "player", json!({"id":episodes(&detail)[0]}))
            .await
            .unwrap();
        let header = played["header"].as_object().unwrap();
        assert_eq!(header.len(), 3);
        assert!(!played.to_string().contains("private"));
        assert!(
            header.contains_key("User-Agent")
                && header.contains_key("Referer")
                && header.contains_key("Origin")
        );
    }
    for call in f.calls() {
        assert!(!call.headers.contains_key("authorization"));
        assert!(!call.headers.contains_key("x-api-key"));
        if call.uri.starts_with("/dy/") {
            assert_eq!(
                call.headers["cookie"],
                "dy_did=public-did; acf_auth=private-douyu"
            );
        } else {
            assert!(!call.headers.contains_key("cookie"));
        }
        assert!(!format!("{:?}", call.headers).contains("generic-private"));
    }
    let second = Fixture::new().await;
    let mut site = f.site();
    site["native"]["biliBaseUrl"] = json!(format!("{}/bl/", second.base));
    f.call(&site, "detail", json!({"ids":["play|bili|789"]}))
        .await
        .unwrap();
    assert!(
        second
            .calls()
            .iter()
            .all(|c| !c.headers.contains_key("cookie") && !c.headers.contains_key("authorization"))
    );
}

#[tokio::test]
async fn alllive_accepts_the_installed_cookie_forms_and_device_fallbacks() {
    let f = Fixture::new().await;
    for (ext, did) in [
        (
            json!({"douyu_cookie":"dy_did=primary; acf_did=secondary; acf_auth=value"}),
            "primary",
        ),
        (
            json!("douyu_cookie=acf_did=secondary; acf_auth=value"),
            "secondary",
        ),
        (json!("acf_auth=value"), "10000000000000000000000000001501"),
        (json!("ijk"), "10000000000000000000000000001501"),
    ] {
        let mut site = f.site();
        site["ext"] = ext;
        f.call(&site, "detail", json!({"ids":["play|douyu|23"]}))
            .await
            .unwrap();
        let call = f
            .calls()
            .into_iter()
            .rev()
            .find(|c| c.uri.contains("getEncryption"))
            .unwrap();
        assert_eq!(query(&call.uri)["did"], did);
    }
}

#[tokio::test]
async fn alllive_rejects_invalid_ids_offline_rooms_and_platform_errors_without_secrets() {
    let f = Fixture::new().await;
    let site = f.site();
    for (method, params) in [
        ("category", json!({"tid":"unknown"})),
        ("category", json!({"tid":"room|huya|../private"})),
        ("category", json!({"tid":"room|huya|1","pg":0})),
        ("detail", json!({"ids":[]})),
        ("detail", json!({"ids":["play|unknown|123"]})),
        ("detail", json!({"ids":["play|huya|../private"]})),
        ("player", json!({"id":"alllive:!private"})),
        ("player", json!({"id":"alllive:e30"})),
        ("player", json!({"id":"play|douyu|23|../private"})),
        ("player", json!({"id":"x".repeat(32*1024+1)})),
    ] {
        let err = f.call(&site, method, params).await.unwrap_err();
        assert!(!format!("{err:#}").contains("private"));
    }
    assert!(f.calls().is_empty());
    for payload in [
        json!({"code":-400,"message":"private","data":[]}),
        json!({"code":"-400","message":"private","data":[]}),
        json!({"code":200,"data":[]}),
        json!({"error":"1","data":[]}),
        json!({"status":"500","data":[]}),
    ] {
        f.response("/hy-categories/liveconfig/game/bussLive", payload);
        let err = f
            .call(&site, "category", json!({"tid":"huya"}))
            .await
            .unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("平台接口返回错误"));
        assert!(!message.contains("private"));
    }
    f.response(
        "/hy-categories/liveconfig/game/bussLive",
        json!({"status":200,"data":[]}),
    );
    assert!(
        f.call(&site, "category", json!({"tid":"huya"}))
            .await
            .is_ok()
    );
    f.response(
        "/hy-profile/cache.php",
        json!({"data":{"liveStatus":"OFF"}}),
    );
    assert!(
        f.call(&site, "detail", json!({"ids":["play|huya|123"]}))
            .await
            .unwrap_err()
            .to_string()
            .contains("未开播")
    );
    f.response(
        "/bl/xlive/web-room/v2/index/getRoomPlayInfo",
        json!({"code":0,"data":{"live_status":0}}),
    );
    assert!(
        f.call(&site, "detail", json!({"ids":["play|bili|789"]}))
            .await
            .unwrap_err()
            .to_string()
            .contains("未开播")
    );
    f.response(
        "/dy/wgapi/livenc/liveweb/websec/getEncryption",
        json!({"data":{"rand_str":"x","key":"y","enc_time":10001}}),
    );
    assert!(
        f.call(&site, "detail", json!({"ids":["play|douyu|23"]}))
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
    for ext in [
        json!({"douyu_cookie":7}),
        json!({"douyu_cookie":format!("acf_auth=secret{}X-Leak: secret",char::from(10))}),
        json!({"douyu_cookie":"x".repeat(16*1024+1)}),
        json!("{invalid"),
    ] {
        let mut site = site.clone();
        site["ext"] = ext;
        let err = f.call(&site, "init", json!({})).await.unwrap_err();
        assert!(!format!("{err:#}").contains("secret"));
    }
}

#[tokio::test]
async fn alllive_enforces_response_collection_and_combinatorial_line_budgets() {
    let f = Fixture::new().await;
    let site = f.site();
    for (prefix, expected) in [("large", "8MB"), ("redirect", "跨域")] {
        let mut site = site.clone();
        site["native"]["huyaProfileBaseUrl"] = json!(format!("{}/{prefix}/", f.base));
        let err = f
            .call(&site, "detail", json!({"ids":["play|huya|123"]}))
            .await
            .unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains(expected), "{message}");
        assert!(!message.contains("private"));
    }
    f.response(
        "/hy/cache.php",
        json!({"data":{"datas":vec![json!({"roomId":123});2049]}}),
    );
    assert!(
        f.call(&site, "category", json!({"tid":"room|huya|1"}))
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
    let lines = (0..65)
        .map(|i| json!({"url":format!("https://hy.invalid/{i}.m3u8")}))
        .collect::<Vec<_>>();
    let rates = (0..65)
        .map(|i| json!({"iBitRate":i,"sDisplayName":format!("清晰度{i}")}))
        .collect::<Vec<_>>();
    f.response(
        "/hy-profile/cache.php",
        json!({"data":{"stream":{"hls":{"multiLine":lines,"rateArray":rates}}}}),
    );
    assert!(
        f.call(&site, "detail", json!({"ids":["play|huya|123"]}))
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
    let parents=(0..2).map(|p|json!({"id":p,"list":(0..1200).map(|i|json!({"id":p*1200+i,"name":"分类"})).collect::<Vec<_>>()})).collect::<Vec<_>>();
    f.response("/bl/room/v1/Area/getList", json!({"code":0,"data":parents}));
    assert!(
        f.call(&site, "category", json!({"tid":"bili"}))
            .await
            .unwrap_err()
            .to_string()
            .contains("预算")
    );
}

#[tokio::test]
async fn alllive_cancellation_timeout_and_destroy_abort_pending_requests() {
    let f = Fixture::new().await;
    let mut site = f.site();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = f
        .spider
        .call(&site, "home", json!({}), 5.0, &cancel)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("取消"));
    assert!(f.calls().is_empty());
    site["native"]["huyaProfileBaseUrl"] = json!(format!("{}/slow/", f.base));
    let cancel = CancellationToken::new();
    let pending = f.spider.call(
        &site,
        "detail",
        json!({"ids":["play|huya|123"]}),
        5.0,
        &cancel,
    );
    let stop = async {
        let deadline = Instant::now() + Duration::from_secs(1);
        while f.calls().is_empty() {
            assert!(Instant::now() < deadline);
            tokio::task::yield_now().await;
        }
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(pending, stop);
    assert!(result.unwrap_err().to_string().contains("取消"));
    let start = Instant::now();
    let err = f
        .spider
        .call(
            &site,
            "detail",
            json!({"ids":["play|huya|123"]}),
            1.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    let diagnostic = format!("{err:#}");
    assert!(
        diagnostic.contains("超时") || diagnostic.contains("operation timed out"),
        "{diagnostic}"
    );
    assert!(start.elapsed() < Duration::from_secs(2));
    let prior = f.calls().len();
    let pending = f.call(&site, "detail", json!({"ids":["play|huya|123"]}));
    let destroy = async {
        let deadline = Instant::now() + Duration::from_secs(1);
        while f.calls().len() == prior {
            assert!(Instant::now() < deadline);
            tokio::task::yield_now().await;
        }
        f.call(&site, "destroy", json!({})).await.unwrap()
    };
    let (result, destroyed) = tokio::join!(pending, destroy);
    assert!(result.unwrap_err().to_string().contains("销毁"));
    assert_eq!(destroyed["destroyed"], true);
}
