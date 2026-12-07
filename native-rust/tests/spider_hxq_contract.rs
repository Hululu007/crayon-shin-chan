#[path = "../src/spider/native/hxq/hls.rs"]
mod hls;

use hls::{normalize_media_url, transform_hls};

#[test]
fn hxq_exact_installed_class_is_registered_without_live_verification() {
    use crayon_core::spider::{native_manifest, native_supported};
    use serde_json::json;
    let site = json!({"spiderClass":"com.github.catvod.spider.Hxq"});
    assert!(native_supported(&site));
    for class in ["Hxq", "csp_Hxq", "com.github.catvod.spider.HxqOther"] {
        assert!(!native_supported(&json!({"spiderClass":class})));
    }
    let manifest = native_manifest(&site).unwrap();
    assert_eq!(manifest["id"], "hxq");
    assert_eq!(manifest["liveVerified"], false);
    for method in [
        "init",
        "home",
        "homeVideo",
        "category",
        "search",
        "detail",
        "player",
        "destroy",
    ] {
        assert!(
            manifest["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == method)
        );
    }
}

#[test]
fn hxq_hls_preserves_live_structure_and_rewrites_relative_signed_uris() {
    let input = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:12\n#EXTINF:6,\npart12.ts\n#EXTINF:6,\n/stream/part13.ts?own=a%2Fb+raw\n";
    let output = transform_hls(
        input,
        "https://old.invalid/a/live.m3u8?secret=drop&sign=x%2Fy+z&pid=7&t=5&utk=",
        "https://cdn.invalid/",
    )
    .unwrap();
    assert_eq!(
        output,
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:12\n#EXTINF:6,\nhttps://cdn.invalid/a/part12.ts?pid=7&t=5&sign=x%2Fy+z\n#EXTINF:6,\nhttps://cdn.invalid/stream/part13.ts?own=a%2Fb+raw\n"
    );
    assert!(!output.contains("ENDLIST"));
}

#[test]
fn hxq_hls_master_and_key_map_attributes_are_absolute_without_media_coercion() {
    let input = "#EXTM3U\r\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",URI=\"audio/index.m3u8\"\r\n#EXT-X-STREAM-INF:BANDWIDTH=12,AUDIO=\"a\"\r\nvariant.m3u8\r\n#EXT-X-KEY:METHOD=AES-128,URI=\"../keys/abcdefghijklmnopqrstuv\",IV=0x01\r\n#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"32@0\"\r\n#EXT-X-PART:DURATION=0.3,URI=\"segment.part\"\r\n";
    let output = transform_hls(
        input,
        "https://old.invalid/a/list.m3u8?auth=a%2Fb+raw",
        "https://cdn.invalid",
    )
    .unwrap();
    assert!(output.contains("URI=\"https://cdn.invalid/a/audio/index.m3u8?auth=a%2Fb+raw\""));
    assert!(output.contains("https://cdn.invalid/a/variant.m3u8?auth=a%2Fb+raw\n"));
    assert!(
        output.contains("URI=\"https://cdn.invalid/keys/abcdefghijklmnopqrstuv?auth=a%2Fb+raw\"")
    );
    assert!(
        output.contains("URI=\"https://cdn.invalid/a/init.mp4?auth=a%2Fb+raw\",BYTERANGE=\"32@0\"")
    );
    assert!(output.contains("URI=\"https://cdn.invalid/a/segment.part?auth=a%2Fb+raw\""));
    assert!(!output.contains('\r'));
}

#[test]
fn hxq_hls_uses_last_duplicate_and_fixed_signed_query_order_or_original_query() {
    let input = "#EXTM3U\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n";
    let value = transform_hls(input, "https://old.invalid/p.m3u8?pid=first&ip=a+b&pid=last&uk=k&spl=s&utk=u&t=t&sign=x&other=drop", "https://cdn.invalid").unwrap();
    assert!(value.contains("https://cdn.invalid/a.ts?pid=last&utk=u&uk=k&spl=s&t=t&sign=x&ip=a+b"));
    let value = transform_hls(
        input,
        "https://old.invalid/p.m3u8?opaque=a%2fb+raw&pid=&x=$raw",
        "https://cdn.invalid",
    )
    .unwrap();
    assert!(value.contains("?opaque=a%2fb+raw&pid=&x=$raw"));
}

#[test]
fn hxq_media_normalizes_only_evidenced_forms_and_legacy_media_host() {
    let cdn = "https://cdn.invalid";
    for (raw, expected) in [
        (
            "/m3u8/abcdefghijklmnopqrstuv",
            "https://cdn.invalid/m3u8/abcdefghijklmnopqrstuv.m3u8",
        ),
        (
            "abcdefghijklmnopqrstuv",
            "https://cdn.invalid/m3u8/abcdefghijklmnopqrstuv.m3u8",
        ),
        (
            "https://video.51touxiang.com/path/m3u8/abc?sign=x%2Fy+z",
            "https://cdn.invalid/m3u8/abc.m3u8?sign=x%2Fy+z",
        ),
        (
            "https://keep.invalid/video/a.mp4?x=1",
            "https://keep.invalid/video/a.mp4?x=1",
        ),
        (
            "https://keep.invalid/a.ts?x=1",
            "https://keep.invalid/a.ts?x=1",
        ),
    ] {
        assert_eq!(normalize_media_url(raw, cdn).unwrap(), expected);
    }
}

#[test]
fn hxq_hls_rejects_non_http_credentials_fragments_and_malformed_uri_attributes() {
    for input in [
        "<html>private-upstream-text</html>",
        "#EXTM3U\nfile:///private-upstream-text\n",
        "#EXTM3U\nhttps://name:private-upstream-text@media.invalid/a.ts\n",
        "#EXTM3U\nhttps://media.invalid/a.ts#private-upstream-text\n",
        "#EXTM3U\n#EXT-X-KEY:URI=private-upstream-text\n",
        "#EXTM3U\n#EXT-X-KEY:URI=\"data:private-upstream-text\"\n",
        "#EXTM3U\n#EXT-X-MAP:URI=\"//name:private-upstream-text@media.invalid/init.mp4\"\n",
        "#EXTM3U\n#EXT-X-KEY:URI=\"a\",URI=\"b\"\n",
        "#EXTM3U\nhttps://crayon-inline.invalid/internal\n",
        "#EXTM3U\n#EXT-X-KEY:URI=\" https://media.invalid/key\"\n",
    ] {
        let error = transform_hls(
            input,
            "https://source.invalid/a.m3u8",
            "https://cdn.invalid",
        )
        .unwrap_err()
        .to_string();
        assert!(!error.contains("private-upstream-text"));
    }
    assert!(
        transform_hls(
            "#EXTM3U\na.ts\n",
            "https://name:password@source.invalid/a.m3u8",
            "https://cdn.invalid"
        )
        .is_err()
    );
    assert!(
        normalize_media_url("javascript:private-upstream-text", "https://cdn.invalid").is_err()
    );
}

#[test]
fn hxq_hls_enforces_manifest_line_and_url_budgets() {
    assert!(
        transform_hls(
            &format!("#EXTM3U\n{}", "#x\n".repeat(20_001)),
            "https://source.invalid/a.m3u8",
            "https://cdn.invalid"
        )
        .is_err()
    );
    assert!(
        transform_hls(
            &format!("#EXTM3U\nhttps://media.invalid/{}\n", "x".repeat(8193)),
            "https://source.invalid/a.m3u8",
            "https://cdn.invalid"
        )
        .is_err()
    );
    assert!(
        transform_hls(
            &format!("#EXTM3U\n#{}\n", "x".repeat(2 * 1024 * 1024)),
            "https://source.invalid/a.m3u8",
            "https://cdn.invalid"
        )
        .is_err()
    );
}

use aes::cipher::{
    BlockDecryptMut, BlockEncryptMut, KeyIvInit,
    block_padding::{NoPadding, Pkcs7},
};
use axum::{
    Router,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use crayon_core::{http::Net, spider::Spider, storage::Store};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;
const HXQ_CLASS: &str = "com.github.catvod.spider.Hxq";
const FIXTURE_UID: &str = "fixture-user-identity";
const MEDIA_A: &str = "https://media.invalid/video/first.mp4?sign=a%2Fb+raw&x=$opaque";
const MEDIA_B: &str = "https://media.invalid/video/second.mp4?sign=b%2Fc+raw";
const MEDIA_HLS: &str = "https://media.invalid/list/live.m3u8?pid=7&sign=a%2Fb+raw";
const UID_KEY: [u8; 16] = [
    102, 51, 52, 57, 119, 103, 104, 104, 101, 55, 56, 52, 116, 113, 119, 104,
];
const UID_IV: [u8; 16] = [
    100, 51, 119, 56, 104, 102, 57, 52, 102, 105, 100, 107, 51, 56, 108, 107,
];
const SOURCE_KEY: [u8; 16] = [
    101, 50, 51, 50, 48, 97, 48, 99, 53, 99, 55, 51, 50, 48, 97, 57,
];
const SOURCE_IV: [u8; 16] = [
    99, 102, 57, 57, 49, 54, 55, 102, 49, 102, 48, 56, 55, 52, 55, 53,
];
const DATA_SALT: &str = "34F9Q53w/HJW8E6Q";
const SIGN_SALT: &str = "2E159Q/Z8979WckQ";
const VERSION: &str = "6.9";
const VERSION_CODE: &str = "a_8350";
const CHANNEL: &str = "qq";
const API_UA: &str = "HanjuTV/6.9 (25128PNA1C; Android 17; Scale/2.00)";
const MEDIA_UA: &str = "tdc.8350";
fn hash(s: &str) -> String {
    format!("{:x}", md5::compute(s.as_bytes()))
}
fn enc(raw: &[u8], key: &[u8], iv: &[u8], zero: bool) -> String {
    let cipher = cbc::Encryptor::<aes::Aes128>::new_from_slices(key, iv).unwrap();
    if zero {
        let mut bytes = raw.to_vec();
        bytes.resize(bytes.len().div_ceil(16) * 16, 0);
        STANDARD.encode(cipher.encrypt_padded_vec_mut::<NoPadding>(&bytes))
    } else {
        STANDARD.encode(cipher.encrypt_padded_vec_mut::<Pkcs7>(raw))
    }
}
fn dec(encoded: &str, key: &[u8], iv: &[u8]) -> Vec<u8> {
    cbc::Decryptor::<aes::Aes128>::new_from_slices(key, iv)
        .unwrap()
        .decrypt_padded_vec_mut::<Pkcs7>(&STANDARD.decode(encoded).unwrap())
        .unwrap()
}
fn seeded(value: &str, seed: &str, zero: bool) -> String {
    let derived = hash(&format!("{seed}{DATA_SALT}"));
    enc(
        value.as_bytes(),
        &derived.as_bytes()[..16],
        &derived.as_bytes()[16..],
        zero,
    )
}
fn sign_data(headers: &HeaderMap) -> Option<Value> {
    let uk = headers.get("uk")?.to_str().ok()?;
    let uid = String::from_utf8(dec(uk, &UID_KEY, &UID_IV)).unwrap();
    let derived = hash(&uid);
    let sign = headers.get("sign")?.to_str().ok()?;
    Some(
        serde_json::from_slice(&dec(
            sign,
            &derived.as_bytes()[..16],
            &derived.as_bytes()[16..],
        ))
        .unwrap(),
    )
}
fn wrapped(value: Value, mode: &str, headers: &HeaderMap) -> Value {
    let data = sign_data(headers).unwrap();
    let uid = data["uid"].as_str().unwrap();
    if mode == "ts-key" {
        let ts = "123456";
        let seed = hash(&format!("{uid}{ts}"));
        json!({"ts":ts,"data":seeded(&value.to_string(),&seed,false)})
    } else {
        json!({"key":"fixture-response-key","data":seeded(&value.to_string(),"fixture-response-key",mode=="zero-pad")})
    }
}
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
    mode: Arc<std::sync::atomic::AtomicU8>,
    spider: Spider,
    task: tokio::task::JoinHandle<()>,
    _folder: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
fn row(id: &str, name: &str, updated: i64) -> Value {
    json!({"sid":id,"name":name,"image":{"poster":"https://images.invalid/poster.jpg"},"category":1,"count":3,"isFinished":false,"score":"9.1","updateTime":updated,"publishTime":1_700_000_000_000i64})
}
impl Fixture {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls: Calls = Arc::new(Mutex::new(Vec::new()));
        let mode = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let router=Router::new().fallback(any({let calls=calls.clone();let mode=mode.clone();move|method:Method,uri:Uri,headers:HeaderMap|{let calls=calls.clone();let mode=mode.clone();async move{
            calls.lock().unwrap().push(Call{method,path:uri.path().to_owned(),query:uri.query().unwrap_or("").to_owned(),headers:headers.clone()});
            let query:BTreeMap<String,String>=url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).map(|(k,v)|(k.into_owned(),v.into_owned())).collect();let q=|k:&str|query.get(k).map(String::as_str).unwrap_or("");
            let mode=mode.load(std::sync::atomic::Ordering::SeqCst);
            if uri.path()=="/api/search/s5"&&q("k")=="slow"{tokio::time::sleep(std::time::Duration::from_secs(2)).await;}
            if uri.path()=="/api/search/s5"&&q("k")=="redirect"{return (StatusCode::FOUND,[("location","http://127.0.0.1:1/private-upstream-text?secret=private-token")],"").into_response();}
            if uri.path()=="/api/series/rslvV4"&&(mode==1||mode==2){let current=sign_data(&headers).unwrap();let calls=calls.lock().unwrap();let first=calls.iter().find(|c|c.path=="/api/series/rslvV4").and_then(|c|sign_data(&c.headers)).unwrap();if mode==2||current["uid"]==first["uid"]{return axum::Json(json!({"rescode":10401})).into_response();}}
            let value=match uri.path(){
                "/api/common/configs"=>json!({"rescode":0}),
                "/api/series/index"=>json!({"seriesList":[row("shared","精选",1),row("index-only","首页",2)]}),
                "/api/series/rank" if q("rid").is_empty()=>json!({"rankings":[{"rid":999,"title":"年榜"},{"rid":31,"title":"ignored"},{"rid":1,"title":"ignored"},{"rid":1,"title":"duplicate"}]}),
                "/api/series/rank" if q("rid")=="capped"=>json!({"seriesList":(0..8).map(|n|row(&format!("rank-{}-{n}",q("page")),"分页榜",1)).collect::<Vec<_>>(),"more":true}),
                "/api/series/rank"=>json!({"seriesList":[row(&format!("rank-{}",q("rid")),"榜单",5),row("shared","共享",q("rid").parse().unwrap_or(0))]}),
                "/api/series/cate"=>{let stype=q("stype");let cid=if q("cate").is_empty(){q("cid")}else{q("cate")};let page=q("page");
                    if cid=="paged"&&page=="1"{json!({"seriesList":(0..12).map(|n|row(&format!("paged-{n}"),"分页",n+1)).collect::<Vec<_>>()})}
                    else if cid=="paged"{json!({"seriesList":[row("paged-0","重复",0),row("paged-12","第二页",13)]})}
                    else if cid=="capped"{json!({"seriesList":(0..12).map(|n|row(&format!("cap-{page}-{n}"),"分页",1)).collect::<Vec<_>>()})}
                    else if cid=="repeated"{json!({"seriesList":(0..12).map(|n|row(&format!("repeat-{n}"),"重复",1)).collect::<Vec<_>>()})}
                    else if mode==4&&!cid.is_empty(){json!({"seriesList":[]})}
                    else if mode==3{json!({"seriesList":[row(&format!("up-{stype}-{page}"),"追更",1)],"more":true})}
                    else if cid=="bad-array"{json!({"seriesList":"private-upstream-text"})}
                    else{json!({"seriesList":[row("shared","共享",3),row(&format!("{stype}-{cid}-{}",q("sort")),"分类",stype.parse().unwrap_or(1)),json!({"sid":format!("finished-{stype}"),"name":"完结","isFinished":true,"updateTime":100}),json!({"sid":format!("unknown-{stype}"),"name":"未知状态","updateTime":200})],"more":false})}
                },
                "/api/search/s5"=>{let key=q("k");if key=="bad-cipher"{json!({"key":"fixture-response-key","data":"malformed-private-upstream-text"})}else if key=="large"{wrapped(json!({"seriesList":[{"sid":"large","name":"x".repeat(8193)}]}),key,&headers)}else if key=="many"{wrapped(json!({"seriesList":vec![row("x","many",0);20_001]}),key,&headers)}else{
                    let data=if q("srefer")=="star"{json!({"starList":[{"sid":"star-id","name":"明星甲","fansCount":if key=="金"{10}else{20},"rank":2,"thumb":"https://images.invalid/star.jpg"},{"id":"second","name":"明星乙","fansCount":2,"rank":1}],"seriesList":[row("star-work","作品#一$",1),row("star-empty","作品二",2)]})}else{json!({"seriesData":{"seriesList":[row("search-a","结果甲",1),row("search-a","重复",2),{"seriesId":"search-b","title":"结果乙","posterThumb":"https://images.invalid/b.jpg","totalEpisode":8,"rankScore":"8.8"}]},"starList":[{"sid":"star-id","name":"明星甲","fansCount":10,"rank":2,"thumb":"https://images.invalid/star.jpg"}]})};wrapped(data,key,&headers)}},
                "/api/series/detail"=>if q("sid")=="missing"{json!({"series":{}})}else{let mut item=row(q("sid"),"详情#标题$",9);if q("sid")=="no-identity"{let object=item.as_object_mut().unwrap();object.remove("sid");object.remove("name");}item["intro"]=json!("<script>private-script</script>导演：导演甲<br>主演: 演员乙<br/>制片国家/地区：中国<br>编剧:忽略<br>语言：中文<br>剧情 &amp; &quot;说明&quot;<style>private-style</style>");item["publishTime"]=json!(1_700_049_600_000i64);json!({"series":item})},
                "/api/series2/detail/normal"=>{let sid=q("sid");let data=if sid=="bucketed"{json!({"buckets":[{"sid":"bucketed","title":"正#片$"},{"sid":"side","title":"特别篇"},{"sid":"side","title":"重复"}],"playItems":[{"pid":"segments","serialNo":2,"title":"第二#集$"},{"pid":"hls","serialNo":1,"title":"第一集","permission":{"type":101}},{"programId":"explicit","sort":3,"title":"第三集"},{"id":"regex","serialNo":"bad","sort":-10,"name":"第四集"}]})}else if sid=="split"{json!({"playItems":[{"pid":"segments","serialNo":1,"title":"一二三四五六七八九十甲乙丙丁"},{"pid":"explicit","serialNo":2,"title":"第二集"}]})}else if sid=="probe-second"{json!({"playItems":[{"pid":"empty","serialNo":1},{"pid":"segments","serialNo":2}]})}else if sid=="quick"{json!({"playItems":[{"pid":"fallback","serialNo":1}]})}else if sid=="star-work"{json!({"playItems":[{"pid":"hls","serialNo":1,"title":"作品集"}]})}else{json!({"playItems":[]})};wrapped(data,"",&headers)},
                "/api/series2/episodes"=>wrapped(if q("sid")=="side"{json!({"playItems":[{"pid":"explicit","serialNo":1,"name":"花絮","permission":{"allowPlay":0}}]})}else{json!({"playItems":[]})},"",&headers),
                "/api/series2/episode/detail"=>wrapped(json!({"playItem":{"sources":[{"scid":"fixture-scid","data":enc(br#"[{"smid":"source-smid-is-not-the-seed"}]"#,&SOURCE_KEY,&SOURCE_IV,false)}]}}),"",&headers),
                "/api/series/rslvV4"=>{let pid=q("pid");if pid=="fallback"{json!({"rescode":10401})}else if pid=="null"{Value::Null}else if pid=="empty"{json!({"rescode":0,"datas":[]})}else if pid=="invalid-json"{return (StatusCode::OK,"private-upstream-text").into_response();}else{
                    let metadata=sign_data(&headers).unwrap();let uid=metadata["uid"].as_str().unwrap();let seed=hash(uid);
                    let texts=match pid{"segments"=>vec![json!({"playUrl":MEDIA_A}).to_string(),json!({"url":MEDIA_B}).to_string()],"hls"=>vec![json!({"m3u8":MEDIA_HLS}).to_string()],"mixed"=>vec![json!({"url":MEDIA_A}).to_string(),json!({"url":MEDIA_HLS}).to_string()],"unsafe"=>vec![json!({"url":"javascript:private-upstream-text"}).to_string()],"regex"=>vec!["media='https://media.invalid/video/clip.mp4?sign=a%2Fb+raw&x=$opaque'".to_owned()],"relative"=>vec!["/m3u8/abcdefghijklmnopqrstuv?sign=a%2Fb+raw".to_owned()],_=>vec![json!({"url":MEDIA_A}).to_string()]};
                    json!({"rescode":0,"datas":texts.into_iter().map(|text|json!({"data":seeded(&text,&seed,pid=="zero")})).collect::<Vec<_>>()})}},
                _=>return (StatusCode::NOT_FOUND,"private-upstream-text").into_response(),
            };axum::Json(value).into_response()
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
            mode,
            spider,
            task,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"hxq-fixture","spiderClass":HXQ_CLASS,"native":{"baseUrl":self.base},"ext":{"uid":FIXTURE_UID,"said":"fixture-said","refer":"fixture refer+&/","carrier":"carrier-fixture","auth-token":"auth-fixture","auth_token":"wrong","auth-uid":"uid-fixture","rpc":"https://rpc.invalid/never"},"header":{"Cookie":"fixture-private-cookie","X-Private":"private-header"}})
    }
    async fn call_site(&self, site: &Value, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(site, method, params, 10.0, &CancellationToken::new())
            .await
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.call_site(&self.site(), method, params).await
    }
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

fn query(call: &Call) -> Vec<(String, String)> {
    url::form_urlencoded::parse(call.query.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}
fn param(call: &Call, key: &str) -> String {
    query(call)
        .into_iter()
        .find_map(|(k, v)| (k == key).then_some(v))
        .unwrap_or_default()
}
fn ids(value: &Value) -> Vec<&str> {
    value["list"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["vod_id"].as_str().unwrap())
        .collect()
}
fn sign_plain(headers: &HeaderMap) -> String {
    let uk = headers.get("uk").unwrap().to_str().unwrap();
    let uid = String::from_utf8(dec(uk, &UID_KEY, &UID_IV)).unwrap();
    let derived = hash(&uid);
    String::from_utf8(dec(
        headers.get("sign").unwrap().to_str().unwrap(),
        &derived.as_bytes()[..16],
        &derived.as_bytes()[16..],
    ))
    .unwrap()
}

#[tokio::test]
async fn hxq_detail_missing_identity_keeps_metadata_and_requested_id_fallback() {
    let f = Fixture::new().await;
    let value = f
        .call("detail", json!({"ids":["no-identity"]}))
        .await
        .unwrap();
    let item = &value["list"][0];
    assert_eq!(item["vod_id"], "no-identity");
    assert_eq!(item["vod_name"], "no-identity");
    assert_eq!(item["vod_pic"], "https://images.invalid/poster.jpg");
    assert!(item["vod_remarks"].as_str().unwrap().contains("3集"));
}

#[tokio::test]
async fn hxq_signed_session_is_local_and_preserves_header_signature_contract() {
    let f = Fixture::new().await;
    let init = f.call("init", json!({})).await.unwrap();
    assert_eq!(init["initialized"], true);
    assert!(f.calls().is_empty());
    f.call("home", json!({})).await.unwrap();
    assert_eq!(f.calls().len(), 1);
    assert!(!f.calls()[0].headers.contains_key("sign"));
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let value = f
        .call("search", json!({"keyword":"  韩 & +?  ","pg":1}))
        .await
        .unwrap();
    assert_eq!(ids(&value), ["star|star-id|明星甲", "search-a", "search-b"]);
    assert_eq!(value["page"], 1);
    assert_eq!(value["pagecount"], 1);
    let calls = f.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.path == "/api/common/configs")
            .count(),
        1
    );
    assert_eq!(calls[1].path, "/api/common/configs");
    let signed = &calls[2];
    assert_eq!(signed.method, Method::GET);
    assert_eq!(signed.path, "/api/search/s5");
    assert_eq!(
        query(signed),
        [
            ("k", "韩 & +?"),
            ("srefer", "search_input"),
            ("type", "0"),
            ("page", "1")
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
    );
    for (name, value) in [
        ("vc", VERSION_CODE),
        ("vn", VERSION),
        ("ch", CHANNEL),
        ("app", "hj"),
        ("user-agent", API_UA),
        ("auth-token", "auth-fixture"),
        ("auth-uid", "uid-fixture"),
        ("said", "fixture-said"),
        ("cookie", "fixture-private-cookie"),
    ] {
        assert!(signed.headers.get(name).is_some_and(|v| v == value));
    }
    let raw = sign_plain(&signed.headers);
    let data = sign_data(&signed.headers).unwrap();
    assert_eq!(data["uid"], FIXTURE_UID);
    assert_eq!(data["ai"], "fixture-said");
    assert_eq!(data["rpc"], 0);
    assert_eq!(data["it"], data["iit"]);
    let it = data["it"].as_u64().unwrap();
    assert!((before - 1_209_600_000 - 1000..=before - 1_209_600_000 + 1000).contains(&it));
    assert!(data["ts"].as_u64().unwrap() >= before);
    let expected = [
        "emu", "ou", "it", "iit", "bs", "uid", "pc", "tm", "d8m", "md", "maker", "osv", "br",
        "rpc", "scc", "plc", "toc", "tsc", "ts", "pa", "crec", "nw", "px", "isp", "ai", "oa",
        "dpc", "dsc", "qpc", "apad", "pk",
    ];
    let positions = expected.map(|key| raw.find(&format!("\"{key}\":")).unwrap());
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(
        data["oa"].as_str().unwrap().len() == 16
            && data["oa"]
                .as_str()
                .unwrap()
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
    for key in ["zero-pad", "ts-key"] {
        let value = f
            .call("search", json!({"keyword":key,"page":2}))
            .await
            .unwrap();
        assert_eq!(ids(&value), ["search-a", "search-b", "star|star-id|明星甲"]);
    }
    assert_eq!(
        f.calls()
            .iter()
            .filter(|c| c.path == "/api/common/configs")
            .count(),
        1
    );
}

#[tokio::test]
async fn hxq_home_rank_filters_and_rank_aggregation_are_deduplicated_and_cached() {
    let f = Fixture::new().await;
    let home = f.call("home", json!({})).await.unwrap();
    assert_eq!(home["class"].as_array().unwrap().len(), 5);
    for tid in ["1", "2", "3"] {
        assert_eq!(home["filters"][tid].as_array().unwrap().len(), 3);
        assert!(home["filters"][tid][0]["value"].as_array().unwrap().len() > 2);
    }
    let ranks = home["filters"]["rank"][0]["value"].as_array().unwrap();
    assert_eq!(ranks.len(), 4);
    assert_eq!(ranks.last().unwrap()["v"], "999");
    assert!(
        ranks.last().unwrap()["n"]
            .as_str()
            .unwrap()
            .ends_with("年榜")
    );
    assert_ne!(ranks[1]["n"], "ignored");
    f.call("home", json!({})).await.unwrap();
    assert_eq!(f.calls().len(), 1);
    let all = f
        .call("category", json!({"tid":"rank","extend":{"rid":"-1"}}))
        .await
        .unwrap();
    assert_eq!(all["total"], 4);
    assert_eq!(ids(&all)[0], "shared");
    let before = f.calls().len();
    f.call("category", json!({"tid":"rank","pg":2}))
        .await
        .unwrap();
    assert_eq!(f.calls().len(), before);
    let direct = f
        .call("category", json!({"tid":"rank","extend":{"rid":"31"}}))
        .await
        .unwrap();
    assert_eq!(ids(&direct), ["rank-31", "shared"]);
    assert_eq!(f.calls().len(), before);
}

#[tokio::test]
async fn hxq_category_paginates_locally_and_uses_year_specific_cate_wire_key() {
    let f = Fixture::new().await;
    let value = f
        .call("category", json!({"tid":"1","extend":{"cid":"paged"}}))
        .await
        .unwrap();
    assert_eq!(value["total"], 13);
    assert_eq!(ids(&value)[0], "paged-12");
    let calls = f.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(param(&calls[0], "cid"), "paged");
    assert_eq!(param(&calls[1], "page"), "2");
    let value = f
        .call(
            "category",
            json!({"tid":"1","pg":2,"extend":{"cid":"paged"}}),
        )
        .await
        .unwrap();
    assert_eq!(value["list"], json!([]));
    assert_eq!(f.calls().len(), 2);
    f.call(
        "category",
        json!({"type_id":"variety","extend":"{\"cate\":\"selected\",\"year\":\"2026\"}"}),
    )
    .await
    .unwrap();
    let last = f.calls().last().unwrap().clone();
    assert_eq!(
        query(&last),
        [
            ("stype", "2"),
            ("sort", "hot"),
            ("page", "1"),
            ("year", "2026"),
            ("cate", "selected")
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
    );
    let all = f
        .call("category", json!({"tid":"c3","extend":{"sort":"score"}}))
        .await
        .unwrap();
    let all_ids = ids(&all);
    assert_eq!(all_ids.iter().filter(|id| **id == "shared").count(), 1);
    assert!(all_ids[0].starts_with("unknown-"));
    let calls = f.calls();
    assert!(
        calls
            .iter()
            .skip(3)
            .all(|c| param(c, "stype") == "3" && param(c, "sort") == "score")
    );
}

#[tokio::test]
async fn hxq_stars_updating_and_home_video_keep_distinct_catalogue_contracts() {
    let f = Fixture::new().await;
    let stars = f.call("category", json!({"tid":"star"})).await.unwrap();
    assert_eq!(ids(&stars), ["star|star-id|明星甲", "star|second|明星乙"]);
    assert!(
        stars["list"][0]["vod_remarks"]
            .as_str()
            .unwrap()
            .contains("20")
    );
    assert_eq!(
        f.calls()
            .iter()
            .filter(|c| c.path == "/api/search/s5")
            .count(),
        16
    );
    let count = f.calls().len();
    f.call("category", json!({"tid":"star","page":2}))
        .await
        .unwrap();
    assert_eq!(f.calls().len(), count);
    let rank = f
        .call("category", json!({"tid":"star","extend":{"smode":"rank"}}))
        .await
        .unwrap();
    assert_eq!(ids(&rank)[0], "star|second|明星乙");
    f.call(
        "category",
        json!({"tid":"star","pg":3,"extend":{"letter":"name:金"}}),
    )
    .await
    .unwrap();
    let last = f.calls().last().unwrap().clone();
    assert_eq!(param(&last, "k"), "金");
    assert_eq!(param(&last, "page"), "3");
    let updating = f
        .call("category", json!({"tid":"追剧不能停"}))
        .await
        .unwrap();
    assert!(
        ids(&updating)
            .iter()
            .all(|id| !id.starts_with("finished") && !id.starts_with("unknown"))
    );
    let home = f.call("homeVideo", json!({})).await.unwrap();
    let rows = home["list"].as_array().unwrap();
    let all_ids = ids(&home);
    assert_eq!(
        all_ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        all_ids.len()
    );
    assert!(rows.len() <= 48);
    assert!(rows[0]["vod_remarks"].as_str().unwrap().starts_with("精选"));
    assert!(
        rows.iter()
            .any(|v| v["vod_remarks"].as_str().unwrap().starts_with("热播综艺"))
    );
}

#[tokio::test]
async fn hxq_detail_buckets_permissions_split_probe_and_metadata_match_contract() {
    let f = Fixture::new().await;
    let value = f.call("detail", json!({"ids":["bucketed"]})).await.unwrap();
    let item = &value["list"][0];
    assert_eq!(item["vod_play_from"], "正 片$$$特别篇");
    assert_eq!(item["vod_director"], "导演甲");
    assert_eq!(item["vod_actor"], "演员乙");
    assert_eq!(item["vod_area"], "中国");
    assert_eq!(item["vod_content"], "剧情 & \"说明\"");
    // Midday UTC keeps the expected local date stable on UTC and UTC+8 hosts.
    assert_eq!(item["vod_year"], "2023-11-15");
    let lines = item["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .collect::<Vec<_>>();
    let normal = lines[0].split('#').collect::<Vec<_>>();
    assert_eq!(normal.len(), 4);
    assert!(normal[0].ends_with("$hls"));
    assert!(normal[1].ends_with("$segments"));
    assert!(normal[2].ends_with("$explicit"));
    assert!(normal[3].starts_with("第4集"));
    assert!(!lines[0].contains("~~"));
    assert!(lines[1].ends_with("$explicit"));
    assert!(item["vod_remarks"].as_str().unwrap().contains("特别篇1集"));
    f.call("player", json!({"id":"fallback"})).await.unwrap();
    let calls = f.calls();
    let pids = calls
        .iter()
        .filter(|c| c.path == "/api/series/rslvV4")
        .map(|c| param(c, "pid"))
        .collect::<Vec<_>>();
    assert!(pids.ends_with(&["fallback".to_owned(), "segments".to_owned()]));
    assert_eq!(
        f.call("detail", json!({"ids":["missing"]})).await.unwrap()["list"],
        json!([])
    );
    let empty = f.call("detail", json!({"ids":["empty"]})).await.unwrap();
    assert!(
        empty["list"][0]["vod_play_url"]
            .as_str()
            .unwrap()
            .contains("ep_3")
    );
    assert!(f.call("player", json!({"id":"ep_1"})).await.is_err());
    let star = f
        .call("detail", json!({"ids":["star|star-id|明星甲"]}))
        .await
        .unwrap();
    let item = &star["list"][0];
    assert_eq!(item["vod_actor"], "明星甲");
    assert_eq!(item["vod_pic"], "https://images.invalid/star.jpg");
    assert!(
        item["vod_play_url"]
            .as_str()
            .unwrap()
            .starts_with("[作品 一]第1集")
    );
    assert!(item["vod_remarks"].as_str().unwrap().contains("1部可播"));
}

#[tokio::test]
async fn hxq_player_local_crypto_signature_multi_part_and_proxy_modes_are_exact() {
    let f = Fixture::new().await;
    let value = f.call("player", json!({"id":"segments"})).await.unwrap();
    assert_eq!(value["parse"], 0);
    assert_eq!(value["type"], "m3u8");
    assert_eq!(value["url"], "");
    assert!(value.get("urls").is_none());
    let hls = value["hlsManifest"].as_str().unwrap();
    assert!(hls.contains(&format!(
        "#EXTINF:600,\n{MEDIA_A}\n#EXTINF:600,\n{MEDIA_B}\n"
    )));
    assert!(hls.ends_with("#EXT-X-ENDLIST\n"));
    assert_eq!(
        value["header"],
        json!({"User-Agent":MEDIA_UA,"Accept":"*/*"})
    );
    let count = f.calls().len();
    for (id, expected) in [
        ("prefix|title$segments~~1", MEDIA_B),
        ("segments~~999", MEDIA_B),
        ("segments~~-2", MEDIA_A),
        ("segments~~invalid", MEDIA_A),
    ] {
        assert_eq!(
            f.call("player", json!({"id":id})).await.unwrap()["url"],
            expected
        );
    }
    assert_eq!(f.calls().len(), count);
    let calls = f.calls();
    let resolver = calls
        .iter()
        .find(|c| c.path == "/api/series/rslvV4")
        .unwrap();
    let keys = query(resolver)
        .into_iter()
        .map(|(k, _)| k)
        .collect::<Vec<_>>();
    assert_eq!(
        keys,
        [
            "t", "dt", "version", "uuid", "pid", "scid", "re", "sq", "sign"
        ]
    );
    assert_eq!(param(resolver, "scid"), "fixture-scid");
    assert_eq!(param(resolver, "version"), VERSION);
    assert_eq!(param(resolver, "uuid").len(), 32);
    assert!(param(resolver, "t").parse::<u64>().unwrap() < 10_000_000_000);
    let mut canonical: BTreeMap<String, String> = query(resolver)
        .into_iter()
        .filter(|(k, _)| k != "sign")
        .collect();
    canonical.insert("udid".to_owned(), hash(FIXTURE_UID));
    let mut text = canonical
        .iter()
        .rev()
        .map(|(k, v)| format!("&{k}={v}"))
        .collect::<String>();
    text.push('&');
    text.push_str(SIGN_SALT);
    assert!(param(resolver, "sign") == hash(&text));
    let source = calls
        .iter()
        .find(|c| c.path == "/api/series2/episode/detail")
        .unwrap();
    assert_eq!(param(source, "refer"), "fixture refer+&/");
    let hls = f.call("player", json!({"id":"hls"})).await.unwrap();
    assert_eq!(hls["url"], MEDIA_HLS);
    assert_eq!(hls["hlsTransform"]["kind"], "hxq-v1");
    assert_eq!(hls["type"], "m3u8");
    assert!(hls["header"].get("Cookie").is_none());
    let mut no_proxy = f.site();
    no_proxy["ext"]["use_proxy"] = json!(false);
    let hls = f
        .call_site(&no_proxy, "player", json!({"id":"hls"}))
        .await
        .unwrap();
    assert!(hls.get("hlsTransform").is_none());
    assert_eq!(hls["url"], MEDIA_HLS);
    let count = f.calls().len();
    let direct = f.call("player", json!({"id":MEDIA_HLS})).await.unwrap();
    assert_eq!(direct["url"], MEDIA_HLS);
    assert!(direct.get("hlsTransform").is_none());
    assert_eq!(f.calls().len(), count);
    assert_eq!(
        f.call("player", json!({"id":"mixed"})).await.unwrap()["url"],
        MEDIA_A
    );
    assert_eq!(
        f.call("player", json!({"id":"zero"})).await.unwrap()["url"],
        MEDIA_A
    );
    assert_eq!(
        f.call("player", json!({"id":"regex"})).await.unwrap()["url"],
        "https://media.invalid/video/clip.mp4?sign=a%2Fb+raw&x=$opaque"
    );
    assert!(
        f.call("player", json!({"id":"relative"})).await.unwrap()["url"]
            .as_str()
            .unwrap()
            .ends_with("/m3u8/abcdefghijklmnopqrstuv.m3u8?sign=a%2Fb+raw")
    );
}

#[tokio::test]
async fn hxq_fixed_identity_fallback_failed_cache_and_destroy_are_bounded() {
    let f = Fixture::new().await;
    for id in ["fallback", "null"] {
        assert_eq!(
            f.call("player", json!({"id":id})).await.unwrap()["url"],
            MEDIA_A
        );
        let calls = f.calls();
        let pids = calls
            .iter()
            .filter(|c| c.path == "/api/series/rslvV4")
            .map(|c| param(c, "pid"))
            .collect::<Vec<_>>();
        assert!(pids.ends_with(&[id.to_owned(), "carrier-fixture".to_owned()]));
    }
    for _ in 0..2 {
        assert!(f.call("player", json!({"id":"empty"})).await.is_err());
    }
    let calls = f.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.path == "/api/series/rslvV4" && param(c, "pid") == "empty")
            .count(),
        2
    );
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.path == "/api/common/configs")
            .count(),
        1
    );
    assert!(
        calls
            .iter()
            .filter_map(|c| sign_data(&c.headers))
            .all(|data| data["uid"] == FIXTURE_UID)
    );
    assert_eq!(
        f.call("destroy", json!({})).await.unwrap()["destroyed"],
        true
    );
    f.call("search", json!({"keyword":"again"})).await.unwrap();
    assert_eq!(
        f.calls()
            .iter()
            .filter(|c| c.path == "/api/common/configs")
            .count(),
        2
    );
}

#[tokio::test]
async fn hxq_rejects_malformed_upstream_config_and_unsafe_media_without_echo() {
    let f = Fixture::new().await;
    for keyword in ["bad-cipher", "large", "many"] {
        let err = f
            .call("search", json!({"keyword":keyword}))
            .await
            .unwrap_err();
        assert!(!format!("{err:#}").contains("private-upstream-text"));
    }
    for id in [
        "unsafe",
        "invalid-json",
        "https://name:private-upstream-text@media.invalid/a.mp4",
        "https://media.invalid/a.mp4#private-upstream-text",
        "https://crayon-inline.invalid/a.m3u8",
    ] {
        let err = f.call("player", json!({"id":id})).await.unwrap_err();
        assert!(!format!("{err:#}").contains("private-upstream-text"));
    }
    assert!(
        f.call("category", json!({"tid":"1","extend":{"cid":"bad-array"}}))
            .await
            .is_err()
    );
    for ext in [
        json!(7),
        json!("{broken"),
        json!({"uid":8}),
        json!({"use_proxy":"invalid"}),
        json!({"refer":"bad\nheader"}),
    ] {
        let mut site = f.site();
        site["ext"] = ext;
        assert!(f.call_site(&site, "init", json!({})).await.is_err());
    }
    let mut site = f.site();
    site["ext"] = json!("ordinary-ignored-ext");
    assert_eq!(
        f.call_site(&site, "init", json!({})).await.unwrap()["initialized"],
        true
    );
    assert!(
        f.call("category", json!({"tid":"1","extend":"[1]"}))
            .await
            .is_err()
    );
    let count = f.calls().len();
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        f.spider
            .call(
                &f.site(),
                "search",
                json!({"keyword":"cancel"}),
                2.0,
                &cancel
            )
            .await
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    assert_eq!(f.calls().len(), count);
}

#[tokio::test]
async fn hxq_aggregation_stops_at_exact_page_caps_repeats_and_empty_fallback() {
    let f = Fixture::new().await;
    let capped = f
        .call("category", json!({"tid":"1","extend":{"cid":"capped"}}))
        .await
        .unwrap();
    assert_eq!(capped["total"], 720);
    assert_eq!(capped["pagecount"], 30);
    let calls = f.calls();
    assert_eq!(calls.len(), 60);
    assert_eq!(param(calls.last().unwrap(), "page"), "60");
    let count = calls.len();
    let repeated = f
        .call("category", json!({"tid":"1","extend":{"cid":"repeated"}}))
        .await
        .unwrap();
    assert_eq!(repeated["total"], 12);
    assert_eq!(f.calls().len() - count, 2);
    let count = f.calls().len();
    let rank = f
        .call("category", json!({"tid":"rank","extend":{"rid":"capped"}}))
        .await
        .unwrap();
    assert_eq!(rank["total"], 160);
    assert_eq!(f.calls().len() - count, 20);
    assert_eq!(param(f.calls().last().unwrap(), "page"), "20");
    f.mode.store(3, std::sync::atomic::Ordering::SeqCst);
    let count = f.calls().len();
    let updating = f.call("category", json!({"tid":"updating"})).await.unwrap();
    assert_eq!(updating["total"], 9);
    let calls = f.calls();
    assert_eq!(calls.len() - count, 9);
    assert_eq!(param(calls.last().unwrap(), "page"), "3");
    f.mode.store(4, std::sync::atomic::Ordering::SeqCst);
    let home = f.call("home", json!({})).await.unwrap();
    let expected = home["filters"]["2"][0]["value"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["v"] != "-1")
        .count();
    let count = f.calls().len();
    let fallback = f.call("category", json!({"tid":"2"})).await.unwrap();
    assert!(!ids(&fallback).is_empty());
    let calls = f.calls();
    assert_eq!(calls.len() - count, expected + 1);
    assert!(param(calls.last().unwrap(), "cid").is_empty());
}

#[tokio::test]
async fn hxq_split_probe_uses_first_nonempty_count_uniformly_and_can_be_disabled() {
    let f = Fixture::new().await;
    let value = f.call("detail", json!({"ids":["split"]})).await.unwrap();
    let play = value["list"][0]["vod_play_url"].as_str().unwrap();
    let entries = play.split('#').collect::<Vec<_>>();
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0], "第1集 一二三四五六七八九十甲乙 1/2$segments~~0");
    assert_eq!(entries[1], "第1集 2/2$segments~~1");
    assert!(entries[2].ends_with("$explicit~~0"));
    assert!(entries[3].ends_with("$explicit~~1"));
    assert_eq!(
        f.calls()
            .iter()
            .filter(|c| c.path == "/api/series/rslvV4")
            .count(),
        1
    );
    let count = f.calls().len();
    let value = f
        .call("detail", json!({"ids":["probe-second"]}))
        .await
        .unwrap();
    assert_eq!(
        value["list"][0]["vod_play_url"]
            .as_str()
            .unwrap()
            .split('#')
            .count(),
        4
    );
    let calls = f.calls();
    assert_eq!(
        calls
            .iter()
            .skip(count)
            .filter(|c| c.path == "/api/series/rslvV4")
            .map(|c| param(c, "pid"))
            .collect::<Vec<_>>(),
        ["empty"]
    );
    let mut site = f.site();
    site["ext"]["split_parts"] = json!(false);
    let count = f.calls().len();
    let value = f
        .call_site(&site, "detail", json!({"ids":["split"]}))
        .await
        .unwrap();
    let play = value["list"][0]["vod_play_url"].as_str().unwrap();
    assert_eq!(play.split('#').count(), 2);
    assert!(!play.contains("~~"));
    assert!(
        f.calls()
            .iter()
            .skip(count)
            .all(|c| c.path != "/api/series/rslvV4")
    );
    f.mode.store(2, std::sync::atomic::Ordering::SeqCst);
    let count = f.calls().len();
    f.call("detail", json!({"ids":["quick"]})).await.unwrap();
    let calls = f.calls();
    let pids = calls
        .iter()
        .skip(count)
        .filter(|c| c.path == "/api/series/rslvV4")
        .map(|c| param(c, "pid"))
        .collect::<Vec<_>>();
    assert_eq!(pids, ["fallback", "empty"]);
}

#[tokio::test]
async fn hxq_generated_identity_refreshes_locally_and_reinitializes_only_before_next_signed_api() {
    let f = Fixture::new().await;
    f.mode.store(1, std::sync::atomic::Ordering::SeqCst);
    let mut site = f.site();
    site["ext"].as_object_mut().unwrap().remove("uid");
    site["ext"].as_object_mut().unwrap().remove("said");
    let result = f
        .call_site(&site, "player", json!({"id":"refresh"}))
        .await
        .unwrap();
    assert_eq!(result["url"], MEDIA_A);
    let calls = f.calls();
    let resolver = calls
        .iter()
        .filter(|c| c.path == "/api/series/rslvV4")
        .collect::<Vec<_>>();
    assert_eq!(resolver.len(), 3);
    let first = sign_data(&resolver[0].headers).unwrap();
    let second = sign_data(&resolver[1].headers).unwrap();
    let refreshed = sign_data(&resolver[2].headers).unwrap();
    assert_eq!(first["uid"], second["uid"]);
    assert_ne!(first["uid"], refreshed["uid"]);
    assert_ne!(first["ai"], refreshed["ai"]);
    assert_ne!(first["oa"], refreshed["oa"]);
    assert_eq!(first["uid"].as_str().unwrap().len(), 20);
    assert!(
        first["uid"]
            .as_str()
            .unwrap()
            .bytes()
            .all(|c| c.is_ascii_alphanumeric())
    );
    assert_eq!(first["ai"].as_str().unwrap().len(), 16);
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.path == "/api/common/configs")
            .count(),
        1
    );
    f.call_site(&site, "search", json!({"keyword":"after-refresh"}))
        .await
        .unwrap();
    let calls = f.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.path == "/api/common/configs")
            .count(),
        2
    );
    assert_eq!(
        sign_data(&calls.last().unwrap().headers).unwrap()["uid"],
        refreshed["uid"]
    );
    f.call_site(&site, "destroy", json!({})).await.unwrap();
    f.call_site(&site, "search", json!({"keyword":"after-destroy"}))
        .await
        .unwrap();
    assert_ne!(
        sign_data(&f.calls().last().unwrap().headers).unwrap()["uid"],
        refreshed["uid"]
    );
}

#[tokio::test]
async fn hxq_timeout_and_cross_origin_redirect_fail_with_redacted_context() {
    let f = Fixture::new().await;
    let result = f
        .spider
        .call(
            &f.site(),
            "search",
            json!({"keyword":"slow"}),
            1.0,
            &CancellationToken::new(),
        )
        .await;
    assert!(result.is_err());
    let before = f.calls().len();
    let result = f
        .call("search", json!({"keyword":"redirect"}))
        .await
        .unwrap_err();
    let error = format!("{result:#}");
    assert!(error.contains("跨域"));
    assert!(!error.contains("private-token"));
    assert!(!error.contains("private-upstream-text"));
    assert_eq!(f.calls().len(), before + 1);
}
