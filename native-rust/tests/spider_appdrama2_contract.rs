use aes::cipher::{
    BlockDecrypt, BlockDecryptMut, BlockEncrypt, KeyInit, KeyIvInit, block_padding::Pkcs7,
};
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use crayon_core::{
    http::Net,
    spider::{Spider, native_manifest, native_supported},
    storage::Store,
};
use rand::{SeedableRng, rngs::StdRng};
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey, RsaPublicKey, pkcs8::EncodePublicKey};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

// Deterministic synthetic fixture keys; no installed subscription material is used.
const DATA_KEY: &[u8; 32] = b"0123456789abcdef0123456789abcdef";
const DATA_IV: &[u8; 32] = b"fedcba9876543210fedcba9876543210";
const COMMON: &[u8; 16] = b"fixture-common!!";
fn keys() -> &'static (RsaPrivateKey, RsaPrivateKey) {
    static KEYS: OnceLock<(RsaPrivateKey, RsaPrivateKey)> = OnceLock::new();
    KEYS.get_or_init(|| {
        let mut rng = StdRng::seed_from_u64(593_2026);
        (
            RsaPrivateKey::new(&mut rng, 1024).unwrap(),
            RsaPrivateKey::new(&mut rng, 1024).unwrap(),
        )
    })
}
fn public(key: &RsaPrivateKey) -> String {
    STANDARD.encode(
        RsaPublicKey::from(key)
            .to_public_key_der()
            .unwrap()
            .as_bytes(),
    )
}
fn decrypt_rsa(key: &RsaPrivateKey, raw: &str) -> String {
    String::from_utf8(
        key.decrypt(Pkcs1v15Encrypt, &STANDARD.decode(raw).unwrap())
            .unwrap(),
    )
    .unwrap()
}
fn ecb_encrypt(raw: &[u8], key: &[u8; 32]) -> String {
    let mut out = raw.to_vec();
    let pad = 16 - out.len() % 16;
    out.resize(out.len() + pad, pad as u8);
    let cipher = aes::Aes256::new(key.into());
    for chunk in out.as_chunks_mut::<16>().0 {
        cipher.encrypt_block(aes::Block::from_mut_slice(chunk));
    }
    STANDARD.encode(out)
}
fn ecb_decrypt(raw: &str, key: &[u8; 32]) -> String {
    let mut out = STANDARD.decode(raw).unwrap();
    let cipher = aes::Aes256::new(key.into());
    for chunk in out.as_chunks_mut::<16>().0 {
        cipher.decrypt_block(aes::Block::from_mut_slice(chunk));
    }
    let pad = usize::from(*out.last().unwrap());
    assert!((1..=16).contains(&pad));
    assert!(
        out[out.len() - pad..]
            .iter()
            .all(|b| usize::from(*b) == pad)
    );
    out.truncate(out.len() - pad);
    String::from_utf8(out).unwrap()
}
fn verify_headers(headers: &HeaderMap, key: &RsaPrivateKey, protobuf: bool, common: &[u8; 16]) {
    assert_eq!(headers["user-agent"], "okhttp/3.12.1");
    assert_eq!(
        headers["accept"],
        if protobuf {
            "application/x-protobuf"
        } else {
            "application/json"
        }
    );
    let outer: Value = serde_json::from_str(headers["publicparams"].to_str().unwrap()).unwrap();
    let raw = outer["paramsData"].as_str().unwrap();
    assert!(
        raw.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    let raw = raw
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
        .collect::<Vec<_>>();
    let plain = cbc::Decryptor::<aes::Aes128>::new(common.into(), common.into())
        .decrypt_padded_vec_mut::<Pkcs7>(&raw)
        .unwrap();
    let params: Value = serde_json::from_slice(&plain).unwrap();
    assert_eq!(params["pkg"], "fixture.package");
    assert_eq!(params["appName"], "原生短剧");
    assert_eq!(params["vName"], "3.0.19");
    assert_eq!(params["vApp"], "3019");
    assert_eq!(params["uuid"], params["udid"]);
    assert_eq!(params["uuid"].as_str().unwrap().len(), 32);
    let now = params["timestamp"].as_u64().unwrap();
    let random = params["random_str"].as_str().unwrap();
    assert_eq!(random.len(), 16);
    assert!(random.bytes().all(|b| b.is_ascii_alphanumeric()));
    assert_eq!(
        decrypt_rsa(key, params["sig"].as_str().unwrap()),
        format!("{now}{random}3019")
    );
    let sig2 = params["sig2"].as_str().unwrap();
    assert_eq!(sig2.len(), 8);
    assert_eq!(
        ecb_decrypt(
            &format!("{sig2}{}", params["sig3"].as_str().unwrap()),
            DATA_IV
        ),
        format!("{now}{random}")
    );
}
#[derive(Debug)]
enum Field {
    Number(u64),
    Bytes(Vec<u8>),
}
fn number(bytes: &[u8], at: &mut usize) -> u64 {
    let mut n = 0;
    for shift in (0..70).step_by(7) {
        let b = bytes[*at];
        *at += 1;
        n |= u64::from(b & 127) << shift;
        if b & 128 == 0 {
            return n;
        }
    }
    panic!("fixture invalid varint")
}
fn read_message(bytes: &[u8]) -> Vec<(u32, Field)> {
    let mut at = 0;
    let mut fields = Vec::new();
    while at < bytes.len() {
        let tag = number(bytes, &mut at);
        let value = match tag & 7 {
            0 => Field::Number(number(bytes, &mut at)),
            2 => {
                let length = number(bytes, &mut at) as usize;
                let data = bytes[at..at + length].to_vec();
                at += length;
                Field::Bytes(data)
            }
            _ => panic!("fixture unexpected wire"),
        };
        fields.push(((tag >> 3) as u32, value));
    }
    fields
}
fn field_text(fields: &[(u32, Field)], n: u32) -> String {
    match &fields.iter().find(|(tag, _)| *tag == n).unwrap().1 {
        Field::Number(n) => n.to_string(),
        Field::Bytes(b) => String::from_utf8(b.clone()).unwrap(),
    }
}
fn put_number(bytes: &mut Vec<u8>, mut n: u64) {
    loop {
        let b = (n & 127) as u8;
        n >>= 7;
        bytes.push(if n == 0 { b } else { b | 128 });
        if n == 0 {
            return;
        }
    }
}
fn put_bytes(bytes: &mut Vec<u8>, tag: u32, value: &[u8]) {
    put_number(bytes, (u64::from(tag) << 3) | 2);
    put_number(bytes, value.len() as u64);
    bytes.extend_from_slice(value);
}
fn put_text(bytes: &mut Vec<u8>, tag: u32, value: &str) {
    put_bytes(bytes, tag, value.as_bytes());
}
fn message(fields: &[(u32, &str)]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (tag, value) in fields {
        put_text(&mut bytes, *tag, value);
    }
    bytes
}
fn envelope(payload: &[u8]) -> Vec<u8> {
    let mut bytes = vec![8, 0];
    put_bytes(&mut bytes, 3, payload);
    bytes
}
fn business_query(body: &[u8]) -> String {
    let fields = read_message(body);
    assert_eq!(fields.len(), 5);
    let random = field_text(&fields, 5);
    assert_eq!(random.len(), 8);
    let joined = format!("{}{}", field_text(&fields, 1), field_text(&fields, 2));
    assert_eq!(field_text(&fields, 1).len(), 20);
    assert!(joined.starts_with(&random));
    assert_eq!(field_text(&fields, 3).len(), 20);
    let plain = ecb_decrypt(&joined[8..], DATA_KEY);
    plain
        .strip_suffix(&field_text(&fields, 4))
        .unwrap()
        .to_owned()
}
fn video_list() -> Vec<u8> {
    let mut row = message(&[
        (1, "中国"),
        (5, "原生影片"),
        (13, "更新至2集"),
        (14, "2026"),
    ]);
    put_number(&mut row, 3 << 3);
    put_number(&mut row, 42);
    put_bytes(&mut row, 2, &message(&[(1, "full.jpg"), (2, "thumb.jpg")]));
    let mut list = Vec::new();
    put_bytes(&mut list, 1, &row);
    envelope(&list)
}
fn detail() -> Vec<u8> {
    let mut data = message(&[
        (1, "中国"),
        (6, "原生详情"),
        (9, "原生影片"),
        (12, "导演甲"),
        (18, "2026"),
        (25, "演员甲"),
        (26, "更新至2集"),
    ]);
    put_bytes(&mut data, 2, &message(&[(1, "full.jpg")]));
    for row in [
        message(&[
            (4, "https://media.invalid/direct.m3u8?sig=a%2Fb+keep"),
            (2, "第1$集#"),
            (9, "direct"),
            (10, "直连"),
        ]),
        message(&[
            (4, "opaque+值&keep=1"),
            (2, "第2集"),
            (9, "line-code"),
            (10, "线路甲"),
        ]),
        message(&[
            (4, "second-opaque"),
            (2, "第3集"),
            (9, "line-code"),
            (10, "线路甲"),
        ]),
    ] {
        put_bytes(&mut data, 29, &row);
    }
    envelope(&data)
}
type Calls = Arc<Mutex<Vec<(String, String, bool)>>>;

#[derive(Clone, Copy, Default)]
enum Recommendations {
    #[default]
    Encrypted,
    Plain,
    Array,
    BadBase64,
    TruncatedCipher,
}
#[derive(Clone, Copy)]
struct FixtureOptions {
    recommendations: Recommendations,
    common: [u8; 16],
    bad_zone: bool,
    rejected_zone: bool,
}
impl Default for FixtureOptions {
    fn default() -> Self {
        Self {
            recommendations: Recommendations::Encrypted,
            common: *COMMON,
            bad_zone: false,
            rejected_zone: false,
        }
    }
}
#[derive(Clone)]
struct FixtureState {
    calls: Calls,
    started: Arc<Notify>,
    options: FixtureOptions,
}
async fn serve_fixture(
    State(state): State<FixtureState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    let path = uri.path();
    let zone = path.ends_with("/zone");
    let proto = path.contains("/proto/") || zone;
    verify_headers(
        &headers,
        if zone { &keys().0 } else { &keys().1 },
        proto,
        &state.options.common,
    );
    assert_eq!(method, if proto { Method::POST } else { Method::GET });
    let private_headers = headers.contains_key("cookie") || headers.contains_key("authorization");
    if zone {
        let fields = read_message(&body);
        assert_eq!(fields.len(), 5);
        let now = field_text(&fields, 1);
        let nonce = field_text(&fields, 4);
        assert_eq!(nonce.len(), 16);
        assert_eq!(
            decrypt_rsa(&keys().0, &field_text(&fields, 2)),
            format!("{now}{nonce}")
        );
        assert_eq!(field_text(&fields, 3).len(), 16);
        assert_eq!(field_text(&fields, 5).len(), 16);
        state
            .calls
            .lock()
            .unwrap()
            .push((path.to_owned(), String::new(), private_headers));
        if state.options.rejected_zone {
            let mut error = vec![8];
            put_number(&mut error, 100002);
            put_text(&mut error, 2, "sensitive-upstream-message-must-not-escape");
            return error.into_response();
        }
        let key = if state.options.bad_zone {
            "invalid-dynamic-key".to_owned()
        } else {
            public(&keys().1)
        };
        let mut data = Vec::new();
        for (i, part) in key.as_bytes().chunks(key.len().div_ceil(4)).enumerate() {
            put_bytes(&mut data, i as u32 + 2, part);
        }
        return envelope(&data).into_response();
    }
    let query = if proto {
        business_query(&body)
    } else {
        uri.query().unwrap_or("").to_owned()
    };
    state
        .calls
        .lock()
        .unwrap()
        .push((path.to_owned(), query.clone(), private_headers));
    match path {
        "/app/api/v3/drama/getCategory" => {
            assert_eq!(query, "orderBy=type_id");
            axum::Json(json!({"data":[{"id":1,"name":"短剧","converUrl":json!({"extend_sort":"最新,最热","area":"中国,美国"}).to_string()},{"id":2,"name":"公告"}]})).into_response()
        }
        "/app/api/ex/v3/security/tag/list" => {
            let plain = json!([{"sections":[{"vodList":[{"id":"43","name":"推荐影片","coverImage":{"path":"recommend.jpg"},"remark":"完结"}]}]}]).to_string();
            if matches!(state.options.recommendations, Recommendations::Array) {
                return axum::Json(
                    json!({"code":200,"data":serde_json::from_str::<Value>(&plain).unwrap()}),
                )
                .into_response();
            }
            let data = match state.options.recommendations {
                Recommendations::Encrypted => {
                    ecb_encrypt(ecb_encrypt(plain.as_bytes(), DATA_IV).as_bytes(), DATA_KEY)
                }
                Recommendations::Plain => plain,
                Recommendations::Array => unreachable!(),
                Recommendations::BadBase64 => "not/base64%".to_owned(),
                Recommendations::TruncatedCipher => STANDARD.encode([0; 15]),
            };
            axum::Json(json!({"data":data})).into_response()
        }
        "/app/api/proto/v5/drama/category" => {
            if query.contains("typeId1=truncated") {
                return vec![0x1a, 0xff].into_response();
            }
            if query.contains("typeId1=wire") {
                return envelope(&[0x0b]).into_response();
            }
            if query.contains("typeId1=denied") {
                return (StatusCode::FORBIDDEN, "denied").into_response();
            }
            if query.contains("typeId1=slow") {
                state.started.notify_one();
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            video_list().into_response()
        }
        "/app/api/proto/v5/drama/search" => envelope(&[]).into_response(),
        "/app/api/proto/v5/drama/getDetail" => {
            if query == "id=missing" {
                return envelope(&[]).into_response();
            }
            detail().into_response()
        }
        "/app/api/proto/v5/videoUsableUrl" => {
            if query.contains("playUrl=no-url") {
                return envelope(&[]).into_response();
            }
            let mut data = message(&[(1, "https://media.invalid/resolved.mp4?sig=a%2Fb+keep")]);
            let pair = if query.contains("playUrl=invalid-header") {
                ("X-Fixture", "invalid\nvalue")
            } else {
                ("User-Agent", "native-media")
            };
            for h in [
                message(&[(1, pair.0), (2, pair.1)]),
                message(&[(1, "Referer"), (2, "https://media.invalid/")]),
            ] {
                put_bytes(&mut data, 6, &h);
            }
            envelope(&data).into_response()
        }
        _ => (StatusCode::NOT_FOUND, "unknown fixture route").into_response(),
    }
}
struct Fixture {
    base: String,
    calls: Calls,
    spider: Spider,
    started: Arc<Notify>,
    options: FixtureOptions,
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
        Self::with_options(FixtureOptions::default()).await
    }
    async fn with_options(options: FixtureOptions) -> Self {
        let _ = keys();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls: Calls = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::new(Notify::new());
        let app = Router::new()
            .fallback(any(serve_fixture))
            .with_state(FixtureState {
                calls: calls.clone(),
                started: started.clone(),
                options,
            });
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
            started,
            options,
            task,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"appdrama2-fixture","spiderClass":"com.github.catvod.spider.AppDrama2","jar":"missing.jar","ext":{"host":format!("{}/app",self.base),"publicKey":public(&keys().0),"dataKey":std::str::from_utf8(DATA_KEY).unwrap(),"dataIv":std::str::from_utf8(DATA_IV).unwrap(),"commonKey":std::str::from_utf8(&self.options.common).unwrap(),"version":"3.0.19","pkg":"fixture.package","appName":"原生短剧","decrypt":if matches!(self.options.recommendations, Recommendations::Plain) { "0" } else { "1" }}})
    }
    async fn call(&self, site: &Value, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(site, method, params, 10.0, &CancellationToken::new())
            .await
    }
}

#[test]
fn appdrama2_registers_only_the_exact_class_with_an_unverified_live_manifest() {
    let site = json!({"spiderClass":"com.github.catvod.spider.AppDrama2","ext":{"host":"https://fixture.invalid","site":"https://discovery.invalid/publication"}});
    assert!(native_supported(&site));
    let manifest = native_manifest(&site).unwrap();
    assert_eq!(manifest["id"], "appdrama2");
    assert_eq!(manifest["protocol"], "appdrama2-proto-v5-rsa-aes-v1");
    assert_eq!(manifest["liveVerified"], false);
    assert!(
        manifest["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "player")
    );
    assert!(!native_supported(
        &json!({"spiderClass":"com.github.catvod.spider.AppDrama"})
    ));
    assert!(!native_supported(
        &json!({"spiderClass":"com.github.catvod.spider.AppDrama2Other"})
    ));
}

#[tokio::test]
async fn appdrama2_performs_rsa_zone_aes_headers_json_home_and_double_encrypted_recommendations() {
    let f = Fixture::new().await;
    let site = f.site();
    let home = f.call(&site, "home", json!({})).await.unwrap();
    assert_eq!(home["class"], json!([{"type_id":"1","type_name":"短剧"}]));
    assert_eq!(home["filters"]["1"].as_array().unwrap().len(), 2);
    let list = f.call(&site, "homeVideo", json!({})).await.unwrap();
    assert_eq!(list["list"][0]["vod_id"], "43");
    assert_eq!(list["list"][0]["vod_pic"], "recommend.jpg");
    let calls = f.calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|(p, _, _)| p.ends_with("/zone"))
            .count(),
        1
    );
    let manifest = native_manifest(&site).unwrap().to_string();
    assert!(!manifest.contains(std::str::from_utf8(DATA_KEY).unwrap()));
    assert!(!manifest.contains(&public(&keys().0)));
}

#[tokio::test]
async fn appdrama2_protobuf_category_search_detail_and_source_owned_player_preserve_protocol_values()
 {
    let f = Fixture::new().await;
    let site = f.site();
    let category=f.call(&site,"category",json!({"tid":"1","pg":2,"extend":{"extend_sort":"最热","area":"中国","lang":"中文","class":"动作","year":"2026"}})).await.unwrap();
    assert_eq!(category["list"][0]["vod_id"], "42");
    assert_eq!(category["list"][0]["vod_pic"], "thumb.jpg");
    assert_eq!(category["page"], 2);
    assert_eq!(category["pagecount"], 2);
    assert_eq!(
        f.call(&site, "search", json!({"key":"原生+词&保留","pg":3}))
            .await
            .unwrap()["list"],
        json!([])
    );
    let detail = f
        .call(&site, "detail", json!({"ids":["42"]}))
        .await
        .unwrap();
    let vod = &detail["list"][0];
    assert_eq!(vod["vod_actor"], "演员甲");
    assert_eq!(vod["vod_content"], "原生详情");
    assert_eq!(vod["vod_play_from"], "直连$$$线路甲");
    let lines = vod["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .collect::<Vec<_>>();
    let direct = lines[0].split_once('$').unwrap().1;
    assert!(lines[0].starts_with("第1＄集＃$"));
    assert_eq!(
        f.call(&site, "player", json!({"id":direct})).await.unwrap()["url"],
        "https://media.invalid/direct.m3u8?sig=a%2Fb+keep"
    );
    let token = lines[1]
        .split('#')
        .next()
        .unwrap()
        .split_once('$')
        .unwrap()
        .1;
    let player = f.call(&site, "player", json!({"id":token})).await.unwrap();
    assert_eq!(player["parse"], 0);
    assert_eq!(
        player["url"],
        "https://media.invalid/resolved.mp4?sig=a%2Fb+keep"
    );
    assert_eq!(player["header"]["User-Agent"], "native-media");
    assert!(!player.to_string().contains("publicParams"));
    let calls = f.calls.lock().unwrap();
    assert!(calls.iter().any(|(_,q,_)|q=="pagesize=21&typeId1=1&page=2&vodOrderBy=最热&vodArea=中国&vodLang=中文&vodClass=动作&vodYear=2026"));
    assert!(
        calls
            .iter()
            .any(|(_, q, _)| q == "searchKeys=原生+词&保留&page=3&pagesize=21")
    );
    assert!(
        calls
            .iter()
            .any(|(_, q, _)| q == "vodPlayFrom=line-code&playUrl=opaque+值&keep=1")
    );
}

#[tokio::test]
async fn appdrama2_rejects_malformed_protobuf_source_failures_missing_titles_and_empty_resolution()
{
    let f = Fixture::new().await;
    let site = f.site();
    for tid in ["truncated", "wire", "denied"] {
        assert!(f.call(&site, "category", json!({"tid":tid})).await.is_err());
    }
    assert!(
        f.call(&site, "detail", json!({"ids":["missing"]}))
            .await
            .unwrap_err()
            .to_string()
            .contains("标题")
    );
    let token = format!(
        "appdrama2:{}",
        URL_SAFE_NO_PAD.encode(json!({"vodPlayFrom":"line-code","playUrl":"no-url"}).to_string())
    );
    let error = f
        .call(&site, "player", json!({"id":token}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("不使用远程解析器"));
    assert!(
        f.call(&site, "player", json!({"id":"opaque-arbitrary-code"}))
            .await
            .is_err()
    );
    assert!(
        f.call(&site, "player", json!({"id":"file:///unsafe.mp4"}))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn appdrama2_json_publication_drops_private_headers_when_binding_discovered_api() {
    let f = Fixture::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let publication = format!(
        "http://{}/published?channel=fixture",
        listener.local_addr().unwrap()
    );
    let base = f.base.clone();
    let publication_headers = Arc::new(Mutex::new(Vec::new()));
    let captured = publication_headers.clone();
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().fallback(any(move |headers: HeaderMap| {
                let base = base.clone();
                let captured = captured.clone();
                async move {
                    captured.lock().unwrap().push((
                        headers.contains_key("cookie"),
                        headers.contains_key("authorization"),
                    ));
                    axum::Json(json!({"domain":format!("{base}/app")}))
                }
            })),
        )
        .await
        .unwrap()
    });
    let mut site = f.site();
    site["ext"]["host"] = json!("");
    site["ext"]["site"] = json!(publication);
    site["header"] = json!({"Cookie":"private-fixture","Authorization":"Bearer private-fixture"});
    let result = f.call(&site, "home", json!({})).await;
    task.abort();
    result.unwrap();
    assert_eq!(*publication_headers.lock().unwrap(), vec![(false, false)]);
    assert!(
        f.calls
            .lock()
            .unwrap()
            .iter()
            .all(|(_, _, cookie)| !*cookie)
    );
}

#[tokio::test]
async fn appdrama2_validates_configuration_and_destroy_restarts_the_rsa_session() {
    let f = Fixture::new().await;
    let site = f.site();
    for (field, value) in [
        ("dataKey", json!("short")),
        ("dataIv", json!("short")),
        ("commonKey", json!("short")),
        ("publicKey", json!("bad")),
        ("decrypt", json!("2")),
    ] {
        let mut bad = site.clone();
        bad["ext"][field] = value;
        assert!(f.call(&bad, "init", json!({})).await.is_err());
    }
    assert!(f.calls.lock().unwrap().is_empty());
    f.call(&site, "home", json!({})).await.unwrap();
    assert_eq!(
        f.call(&site, "destroy", json!({})).await.unwrap()["destroyed"],
        true
    );
    f.call(&site, "home", json!({})).await.unwrap();
    assert_eq!(
        f.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _, _)| p.ends_with("/zone"))
            .count(),
        2
    );
}

#[tokio::test]
async fn appdrama2_invalid_inputs_and_direct_media_need_no_handshake() {
    let f = Fixture::new().await;
    let site = f.site();
    for (method, params) in [
        ("category", json!({"tid":"1","pg":0})),
        ("category", json!({"tid":""})),
        ("category", json!({"tid":"1","extend":[]})),
        ("search", json!({"key":""})),
        ("detail", json!({"ids":[]})),
        ("player", json!({"id":"file:///unsafe.mp4"})),
        ("player", json!({"id":"opaque-arbitrary-code"})),
    ] {
        assert!(f.call(&site, method, params).await.is_err());
    }
    let media = "https://media.invalid/direct.MP4?sig=a%2Fb+keep";
    let value = f.call(&site, "player", json!({"id":media})).await.unwrap();
    assert_eq!(value["url"], media);
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn appdrama2_default_common_key_and_unencrypted_recommendations_follow_the_configuration() {
    let f = Fixture::with_options(FixtureOptions {
        recommendations: Recommendations::Plain,
        common: *b"ed5fdsgucxumegqa",
        ..FixtureOptions::default()
    })
    .await;
    let mut site = f.site();
    site["ext"].as_object_mut().unwrap().remove("commonKey");
    let value = f.call(&site, "homeVideo", json!({})).await.unwrap();
    assert_eq!(value["list"][0]["vod_name"], "推荐影片");
}

#[tokio::test]
async fn appdrama2_observed_native_json_recommendations_are_explicitly_supported() {
    let f = Fixture::with_options(FixtureOptions {
        recommendations: Recommendations::Array,
        ..FixtureOptions::default()
    })
    .await;
    for decrypt in ["1", "0"] {
        let mut site = f.site();
        site["key"] = json!(format!("native-array-{decrypt}"));
        site["ext"]["decrypt"] = json!(decrypt);
        let value = f.call(&site, "homeVideo", json!({})).await.unwrap();
        assert_eq!(value["list"][0]["vod_id"], "43");
        assert_eq!(value["list"][0]["vod_name"], "推荐影片");
    }
}

#[tokio::test]
async fn appdrama2_upstream_rejection_reports_only_the_numeric_code() {
    let f = Fixture::with_options(FixtureOptions {
        rejected_zone: true,
        ..FixtureOptions::default()
    })
    .await;
    let error = f
        .call(&f.site(), "home", json!({}))
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(error, "AppDrama2 上游协议错误码 100002");
    assert!(!error.contains("sensitive-upstream"));
    assert_eq!(f.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn appdrama2_rejects_corrupted_encryption_dynamic_keys_and_media_headers() {
    for recommendations in [Recommendations::BadBase64, Recommendations::TruncatedCipher] {
        let f = Fixture::with_options(FixtureOptions {
            recommendations,
            ..FixtureOptions::default()
        })
        .await;
        let error = f
            .call(&f.site(), "homeVideo", json!({}))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("AES"));
    }
    let f = Fixture::with_options(FixtureOptions {
        bad_zone: true,
        ..FixtureOptions::default()
    })
    .await;
    let site = f.site();
    for _ in 0..2 {
        let error = f
            .call(&site, "home", json!({}))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("动态公钥"));
    }
    assert_eq!(f.calls.lock().unwrap().len(), 2);
    let f = Fixture::new().await;
    let token = format!(
        "appdrama2:{}",
        URL_SAFE_NO_PAD
            .encode(json!({"vodPlayFrom":"fixture","playUrl":"invalid-header"}).to_string())
    );
    let error = f
        .call(&f.site(), "player", json!({"id":token}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("媒体响应头无效"));
}

#[tokio::test]
async fn appdrama2_cancellation_and_destroy_interrupt_active_native_requests() {
    let f = Fixture::new().await;
    let site = f.site();
    let cancel = CancellationToken::new();
    let interrupt = async {
        f.started.notified().await;
        cancel.cancel();
    };
    let operation = f
        .spider
        .call(&site, "category", json!({"tid":"slow"}), 10.0, &cancel);
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(operation, interrupt)
    })
    .await
    .unwrap();
    assert!(result.unwrap_err().to_string().contains("已取消"));
    f.call(&site, "home", json!({})).await.unwrap();
    let cancel = CancellationToken::new();
    let interrupt = async {
        f.started.notified().await;
        f.call(&site, "destroy", json!({})).await.unwrap()
    };
    let operation = f
        .spider
        .call(&site, "category", json!({"tid":"slow"}), 10.0, &cancel);
    let (result, destroyed) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(operation, interrupt)
    })
    .await
    .unwrap();
    assert_eq!(destroyed["destroyed"], true);
    assert!(result.unwrap_err().to_string().contains("已销毁"));
    f.call(&site, "home", json!({})).await.unwrap();
}
