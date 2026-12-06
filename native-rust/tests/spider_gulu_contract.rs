use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, StatusCode, Uri},
    response::IntoResponse,
    routing::post,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use crayon_core::spider::{native_manifest, native_supported};
use crayon_core::{http::Net, spider::Spider, storage::Store};
use flate2::{
    Compression,
    read::{DeflateDecoder, ZlibDecoder},
    write::{DeflateEncoder, ZlibEncoder},
};
use hmac::{Hmac, Mac};
use p256::{PublicKey, SecretKey, ecdh::diffie_hellman, elliptic_curve::sec1::ToEncodedPoint};
use serde_json::Value;
use serde_json::json;
use sha2::Sha256;
use std::{
    io::{Read, Write},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const KEY_HEADER: &str = "X-Handshake-Key";
const SESSION_HEADER: &str = "X-Session-Id";
const VERSION_HEADER: &str = "X-Player-Page-Protection";
const MEDIA: &str =
    "https://media.invalid/1234k/index_500k.m3u8?sig=a%2Fb+keep&token=opaque==&cash=$5#part";
const SESSION: &str = "fixture-session-opaque";
#[derive(Clone, Debug)]
enum Field {
    Number(u64),
    Bytes(Vec<u8>),
}
fn vint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while value >= 128 {
        out.push((value as u8 & 127) | 128);
        value >>= 7;
    }
    out.push(value as u8);
    out
}
fn num(n: u32, value: u64) -> Vec<u8> {
    [vint(u64::from(n) << 3), vint(value)].concat()
}
fn bin(n: u32, value: &[u8]) -> Vec<u8> {
    [
        vint((u64::from(n) << 3) | 2),
        vint(value.len() as u64),
        value.to_vec(),
    ]
    .concat()
}
fn string(n: u32, value: &str) -> Vec<u8> {
    bin(n, value.as_bytes())
}
fn read_var(bytes: &[u8], at: &mut usize) -> u64 {
    let mut value = 0;
    for shift in (0..70).step_by(7) {
        let b = bytes[*at];
        *at += 1;
        value |= u64::from(b & 127) << shift;
        if b & 128 == 0 {
            return value;
        }
    }
    panic!("fixture varint");
}
fn unpack(bytes: &[u8]) -> Vec<(u32, Field)> {
    let mut at = 0;
    let mut out = Vec::new();
    while at < bytes.len() {
        let tag = read_var(bytes, &mut at);
        let field = match tag & 7 {
            0 => Field::Number(read_var(bytes, &mut at)),
            2 => {
                let n = read_var(bytes, &mut at) as usize;
                let v = bytes[at..at + n].to_vec();
                at += n;
                Field::Bytes(v)
            }
            _ => panic!("fixture wire"),
        };
        out.push(((tag >> 3) as u32, field));
    }
    out
}
fn bfield(fields: &[(u32, Field)], n: u32) -> Vec<u8> {
    fields
        .iter()
        .find_map(|(id, value)| {
            if *id == n {
                if let Field::Bytes(v) = value {
                    Some(v.clone())
                } else {
                    None
                }
            } else {
                None
            }
        })
        .unwrap_or_default()
}
fn nfield(fields: &[(u32, Field)], n: u32) -> u64 {
    fields
        .iter()
        .find_map(|(id, value)| {
            if *id == n {
                if let Field::Number(v) = value {
                    Some(*v)
                } else {
                    None
                }
            } else {
                None
            }
        })
        .unwrap_or_default()
}
fn text_field(fields: &[(u32, Field)], n: u32) -> String {
    String::from_utf8(bfield(fields, n)).unwrap()
}
fn deflate(bytes: &[u8], raw: bool) -> Vec<u8> {
    if raw {
        let mut e = DeflateEncoder::new(Vec::new(), Compression::new(6));
        e.write_all(bytes).unwrap();
        e.finish().unwrap()
    } else {
        let mut e = ZlibEncoder::new(Vec::new(), Compression::new(5));
        e.write_all(bytes).unwrap();
        e.finish().unwrap()
    }
}
fn inflate(bytes: &[u8], raw: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if raw {
        DeflateDecoder::new(bytes).read_to_end(&mut out).unwrap();
    } else {
        ZlibDecoder::new(bytes).read_to_end(&mut out).unwrap();
    }
    out
}
fn key(session: &[u8], shared: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(session).unwrap();
    mac.update(shared);
    let first = mac.finalize().into_bytes();
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&first).unwrap();
    mac.update(b"v2-session\x01");
    mac.finalize().into_bytes().into()
}
fn card(id: u64) -> Vec<u8> {
    [
        num(1, id),
        num(2, 2026),
        string(3, &format!(" 电影 {id} ")),
        string(6, "https://images.invalid/poster.jpg"),
        string(9, "先到备注"),
        string(11, "后到备注"),
    ]
    .concat()
}
fn listing(count: usize, shape: u8) -> Vec<u8> {
    let records = (1..=count).map(|id| card(id as u64)).collect::<Vec<_>>();
    match shape {
        1 => records.iter().flat_map(|r| bin(1, r)).collect(),
        2 => records.iter().flat_map(|r| bin(1, &bin(3, r))).collect(),
        _ => bin(
            1,
            &records.iter().flat_map(|r| bin(66, r)).collect::<Vec<_>>(),
        ),
    }
}
fn ep(number: u64, url: &str, title: &str) -> Vec<u8> {
    [num(1, number), string(3, url), string(4, title)].concat()
}
fn group(source: &str, episodes: Vec<Vec<u8>>) -> Vec<u8> {
    let mut out = string(1, source);
    for ep in episodes {
        out.extend(bin(2, &ep));
    }
    bin(75, &out)
}
fn detail_payload() -> Vec<u8> {
    let mut out = [
        string(5, " 详情标题 "),
        string(13, "https://images.invalid/detail.jpg"),
        string(21, " 内容保留空白 "),
        string(22, "更新备注"),
        string(28, "地区字段"),
        string(30, "2026"),
    ]
    .concat();
    for i in 0..14 {
        out.extend(string(17, &format!("演员{i}")));
    }
    for v in ["导演甲", "导演乙"] {
        out.extend(string(18, v));
    }
    for v in ["大陆", "香港", "台湾", "美国", "不显示"] {
        out.extend(string(12, v));
    }
    out.extend(group(
        "ffm3u8",
        vec![
            ep(1, MEDIA, "第$一#集|"),
            ep(2, "https://media.invalid/second.mp4", ""),
        ],
    ));
    out.extend(group(
        "ffm3u8",
        vec![ep(3, "https://media.invalid/third.mp4", "第三集")],
    ));
    out.extend(group(
        "CO4K",
        vec![
            ep(4, "CO4K_opaque+value", "付费协议"),
            ep(5, "unsupported-token-value", "不显示"),
            ep(6, "", "无地址"),
        ],
    ));
    out
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    BadPoint,
    BadPadding,
    BadGcm,
    ShortGcm,
    MissingPayload,
    DuplicateEnvelope,
    MalformedProtobuf,
    Bomb,
    TrailingDeflate,
    BusinessError,
    Unauthorized,
    MalformedSearchPayload,
}
#[derive(Clone)]
struct Call {
    path: String,
    headers: HeaderMap,
    command: u64,
    subcommand: u64,
    payload: Vec<u8>,
    device: String,
}
struct State {
    key: Option<[u8; 32]>,
    calls: Vec<Call>,
    mode: Mode,
    count: usize,
    shape: u8,
    delay: u64,
    redirect: Option<String>,
    server_parsers: bool,
    player_url: String,
    search_replies: Vec<Option<Vec<u8>>>,
}
struct Fixture {
    base: String,
    state: Arc<Mutex<State>>,
    spider: Arc<Spider>,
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
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State {
            key: None,
            calls: Vec::new(),
            mode: Mode::Normal,
            count: 2,
            shape: 0,
            delay: 0,
            redirect: None,
            server_parsers: false,
            player_url: MEDIA.into(),
            search_replies: Vec::new(),
        }));
        let app = Router::new().fallback(post({
            let state = state.clone();
            move |uri: Uri, headers: HeaderMap, body: Bytes| {
                let state = state.clone();
                async move {
                    let (delay, redirect) = {
                        let state = state.lock().unwrap();
                        (state.delay, state.redirect.clone())
                    };
                    if delay > 0 {
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                    }
                    if let Some(redirect) = redirect {
                        return (
                            StatusCode::TEMPORARY_REDIRECT,
                            [("location", redirect)],
                            Vec::new(),
                        )
                            .into_response();
                    }
                    let mut state = state.lock().unwrap();
                    let mode = state.mode;
                    if let Some(transport) = headers.get(KEY_HEADER) {
                        let transport = transport.as_bytes();
                        assert_eq!(transport.len(), 32);
                        assert!(transport.iter().all(u8::is_ascii_hexdigit));
                        let wire = STANDARD.decode(&body).unwrap();
                        let plain =
                            cbc::Decryptor::<aes::Aes256>::new_from_slices(transport, &wire[..16])
                                .unwrap()
                                .decrypt_padded_vec_mut::<Pkcs7>(&wire[16..])
                                .unwrap();
                        let request = unpack(&inflate(&plain, false));
                        assert_eq!(text_field(&request, 2), "1.0.0");
                        let caps = unpack(&bfield(&request, 3));
                        for n in 1..=3 {
                            assert_eq!(nfield(&caps, n), 1);
                        }
                        let client = PublicKey::from_sec1_bytes(&bfield(&request, 1)).unwrap();
                        let secret = SecretKey::from_slice(&[7u8; 32]).unwrap();
                        let shared = diffie_hellman(secret.to_nonzero_scalar(), client.as_affine());
                        state.key = Some(key(SESSION.as_bytes(), shared.raw_secret_bytes()));
                        let point = if mode == Mode::BadPoint {
                            vec![4u8; 65]
                        } else {
                            secret
                                .public_key()
                                .to_encoded_point(false)
                                .as_bytes()
                                .to_vec()
                        };
                        let response = [string(1, SESSION), bin(2, &point)].concat();
                        let mut encoded = vec![3u8; 16];
                        let mut cipher =
                            cbc::Encryptor::<aes::Aes256>::new_from_slices(transport, &encoded)
                                .unwrap()
                                .encrypt_padded_vec_mut::<Pkcs7>(&deflate(&response, false));
                        if mode == Mode::BadPadding {
                            *cipher.last_mut().unwrap() ^= 0xff;
                        }
                        encoded.extend(cipher);
                        state.calls.push(Call {
                            path: uri.path().into(),
                            headers,
                            command: 0,
                            subcommand: 0,
                            payload: Vec::new(),
                            device: String::new(),
                        });
                        return STANDARD.encode(encoded).into_response();
                    }
                    assert_eq!(headers.get(SESSION_HEADER).unwrap(), SESSION);
                    let outer = unpack(&body);
                    let sealed = bfield(&outer, 2);
                    let cipher = Aes256Gcm::new_from_slice(state.key.as_ref().unwrap()).unwrap();
                    let plain = cipher
                        .decrypt(Nonce::from_slice(&sealed[..12]), &sealed[12..])
                        .unwrap();
                    let inner = unpack(&inflate(&plain, true));
                    assert_eq!(nfield(&outer, 1), nfield(&inner, 1));
                    assert_eq!(nfield(&inner, 1), nfield(&inner, 7));
                    assert!(bfield(&inner, 5).is_empty());
                    let device = text_field(&inner, 4);
                    assert_eq!(device.len(), 16);
                    assert!(device.bytes().all(|b| b.is_ascii_hexdigit()));
                    let command = nfield(&inner, 2);
                    let subcommand = nfield(&inner, 3);
                    let payload = bfield(&inner, 6);
                    state.calls.push(Call {
                        path: uri.path().into(),
                        headers,
                        command,
                        subcommand,
                        payload,
                        device,
                    });
                    if mode == Mode::Unauthorized && (command, subcommand) == (3, 61) {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    let mut null_payload = false;
                    let response = match (command, subcommand) {
                        (1, 0) => [
                            (23, "咖啡4K"),
                            (25, "蚂蚁"),
                            (26, "熊出没"),
                            (30, "旋风金牌"),
                            (38, "新咕噜4K"),
                        ]
                        .into_iter()
                        .flat_map(|(id, name)| {
                            bin(
                                7,
                                &[
                                    num(1, id),
                                    string(2, name),
                                    string(3, "https://must-not-call.invalid/parse?url="),
                                    num(20, u64::from(state.server_parsers)),
                                ]
                                .concat(),
                            )
                        })
                        .collect(),
                        (3, 61) if mode == Mode::MalformedSearchPayload => vec![0],
                        (3, 61) if !state.search_replies.is_empty() => {
                            state.search_replies.remove(0).unwrap_or_else(|| {
                                null_payload = true;
                                Vec::new()
                            })
                        }
                        (3, 66 | 61) => listing(state.count, state.shape),
                        (3, 62) => detail_payload(),
                        (3, 69) => string(2, &state.player_url),
                        _ => panic!("unexpected fixture command"),
                    };
                    if mode == Mode::ShortGcm {
                        return bin(2, &[0u8; 27]).into_response();
                    }
                    let plain = if mode == Mode::Bomb {
                        vec![0u8; 4 * 1024 * 1024 + 1]
                    } else if mode == Mode::MalformedProtobuf {
                        vec![0]
                    } else if mode == Mode::BusinessError && subcommand == 61 {
                        string(3, "authentication-required")
                    } else if mode == Mode::MissingPayload {
                        num(1, 200)
                    } else if null_payload {
                        Vec::new()
                    } else {
                        bin(4, &response)
                    };
                    let mut compressed = deflate(&plain, true);
                    if mode == Mode::TrailingDeflate {
                        compressed.push(0);
                    }
                    let nonce = [9u8; 12];
                    let mut sealed = nonce.to_vec();
                    sealed.extend(
                        cipher
                            .encrypt(Nonce::from_slice(&nonce), compressed.as_slice())
                            .unwrap(),
                    );
                    if mode == Mode::BadGcm {
                        *sealed.last_mut().unwrap() ^= 1;
                    }
                    let mut response = bin(2, &sealed);
                    if mode == Mode::DuplicateEnvelope {
                        response.extend(bin(2, &sealed));
                    }
                    response.into_response()
                }
            }
        }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let spider = Arc::new(Spider::new(
            Arc::new(Store::open(folder.path()).unwrap()),
            Net::new().unwrap(),
        ));
        Self {
            base,
            state,
            spider,
            task,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"gulu-fixture","spiderClass":"com.github.catvod.spider.Gulu","jar":"never-execute-plugin.jar","ext":"private-ext-ignored","native":{"baseUrl":self.base},"header":{"Cookie":"private-cookie","Authorization":"private-auth","Referer":"https://private.invalid/","X-Private":"private-value"}})
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
            .await
    }
}

#[test]
fn exact_gulu_class_has_a_native_protocol_contract() {
    let site = json!({"spiderClass":"com.github.catvod.spider.Gulu"});
    assert!(native_supported(&site));
    let manifest = native_manifest(&site).unwrap();
    assert_eq!(manifest["id"], "gulu");
    assert_eq!(manifest["protocol"], "gulu-ecdh-protobuf-v2");
    assert_eq!(manifest["liveVerified"], false);
    assert_eq!(manifest["fixture"], "spider-gulu-contract-v1");
    assert_eq!(
        manifest["capabilities"],
        json!([
            "init",
            "home",
            "homeVideo",
            "category",
            "detail",
            "search",
            "player",
            "destroy"
        ])
    );
    for class in ["com.github.catvod.spider.GuluCopy", "csp_Gulu"] {
        assert!(!native_supported(&json!({"spiderClass":class})));
    }
}

#[tokio::test]
async fn real_ecdh_cbc_gcm_boot_and_session_reuse_match_the_installed_protocol() {
    let fixture = Fixture::new().await;
    assert_eq!(
        fixture.call("init", json!({})).await.unwrap()["initialized"],
        true
    );
    assert!(fixture.state.lock().unwrap().calls.is_empty());
    let home = fixture.call("home", json!({"filter":false})).await.unwrap();
    assert_eq!(home["class"].as_array().unwrap().len(), 12);
    assert_eq!(
        home["class"][0],
        json!({"type_id":"movie","type_name":"电影"})
    );
    let years = home["filters"]["movie"][0]["value"].as_array().unwrap();
    assert_eq!(years.len(), 19);
    assert_eq!(years[1]["v"], "2026");
    assert_eq!(years[17]["v"], "2010");
    assert_eq!(years[18]["v"], "2009");
    fixture.call("homeVideo", json!({})).await.unwrap();
    fixture.call("search", json!({"wd":"影片"})).await.unwrap();
    let state = fixture.state.lock().unwrap();
    assert_eq!(state.calls.len(), 6);
    assert!(state.calls[3..].iter().all(|c| c.subcommand == 61));
    assert_eq!(state.calls.iter().filter(|c| c.command == 0).count(), 1);
    assert!(state.calls.iter().all(|c| c.path == "/app/bn/v2"));
    for call in &state.calls {
        for private in ["cookie", "authorization", "referer", "x-private"] {
            assert!(!call.headers.contains_key(private));
        }
        assert_eq!(call.headers.get(VERSION_HEADER).unwrap(), "1");
    }
    assert_eq!(
        state.calls[0].headers.get("content-type").unwrap(),
        "text/plain"
    );
    assert_eq!(
        state.calls[1].headers.get("content-type").unwrap(),
        "application/x-protobuf"
    );
    let boot = unpack(&state.calls[1].payload);
    assert_eq!((state.calls[1].command, state.calls[1].subcommand), (1, 0));
    assert_eq!(text_field(&boot, 1), "v1");
    assert_eq!(text_field(&boot, 2), "Android 11");
    assert_eq!(text_field(&boot, 3), "gulu");
    let app = unpack(&bfield(&boot, 4));
    assert_eq!(text_field(&app, 1), "咕噜咕噜");
    assert_eq!(text_field(&app, 2), "2.1.2");
    assert_eq!(text_field(&app, 4), state.calls[1].device);
    let device = unpack(&bfield(&boot, 5));
    assert_eq!(text_field(&device, 1), state.calls[1].device);
    assert_eq!(nfield(&device, 12), 30);
    assert_eq!(state.calls[1].device, state.calls[2].device);
    assert_eq!(state.calls[2].device, state.calls[3].device);
}
#[tokio::test]
async fn listing_variants_and_card_fields_preserve_wire_semantics() {
    let fixture = Fixture::new().await;
    for shape in 0..=2 {
        fixture.state.lock().unwrap().shape = shape;
        let result = fixture.call("homeVideo", json!({})).await.unwrap();
        assert_eq!(result["list"].as_array().unwrap().len(), 2);
        assert_eq!(
            result["list"][0],
            json!({"vod_id":"1","vod_name":" 电影 1 ","vod_pic":"https://images.invalid/poster.jpg","vod_remarks":"先到备注","vod_year":"2026"})
        );
    }
    fixture.state.lock().unwrap().count = 40;
    let result = fixture.call("homeVideo", json!({})).await.unwrap();
    assert_eq!(result["list"].as_array().unwrap().len(), 24);
}
#[tokio::test]
async fn category_and_search_build_exact_protobuf_fields_and_pagination() {
    let fixture = Fixture::new().await;
    fixture.state.lock().unwrap().count = 10;
    let result = fixture
        .call(
            "category",
            json!({"tid":"movie","pg":"2","extend":{"year":" 2026 ","sort":"vod_time"}}),
        )
        .await
        .unwrap();
    assert_eq!(result["page"], 2);
    assert_eq!(result["pagecount"], 3);
    assert_eq!(result["limit"], 12);
    assert_eq!(result["total"], 10);
    let call = fixture.state.lock().unwrap().calls.last().unwrap().clone();
    assert_eq!((call.command, call.subcommand), (3, 66));
    let payload = unpack(&call.payload);
    assert_eq!(nfield(&payload, 1), 8);
    assert_eq!(nfield(&payload, 2), 2);
    assert_eq!(text_field(&payload, 3), " 2026 ");
    let order = unpack(&bfield(&payload, 5));
    assert_eq!(nfield(&order, 1), 1);
    assert_eq!(nfield(&order, 2), 0);
    assert_eq!(text_field(&order, 3), "vod_time");
    fixture
        .call("category", json!({"tid":"ru","pg":"bad"}))
        .await
        .unwrap();
    let call = fixture.state.lock().unwrap().calls.last().unwrap().clone();
    let payload = unpack(&call.payload);
    assert_eq!(nfield(&payload, 1), 45);
    assert_eq!(nfield(&payload, 2), 1);
    assert!(bfield(&payload, 5).is_empty());
    fixture.state.lock().unwrap().count = 2;
    let result = fixture
        .call("search", json!({"key":" 空 白 & +% ","pg":"3"}))
        .await
        .unwrap();
    assert_eq!(result["page"], 3);
    assert_eq!(result["pagecount"], 3);
    let call = fixture.state.lock().unwrap().calls.last().unwrap().clone();
    assert_eq!((call.command, call.subcommand), (3, 61));
    let payload = unpack(&call.payload);
    assert_eq!(text_field(&payload, 1), " 空 白 & +% ");
    assert_eq!(nfield(&payload, 2), 3);
    assert_eq!(
        text_field(&unpack(&bfield(&payload, 5)), 3),
        "vod_hits_week"
    );
}
#[tokio::test]
async fn details_keep_metadata_and_encode_delimiter_bearing_episode_urls() {
    let fixture = Fixture::new().await;
    let result = fixture
        .call("detail", json!({"ids":["00042"]}))
        .await
        .unwrap();
    let vod = &result["list"][0];
    assert_eq!(vod["vod_id"], "42");
    assert_eq!(vod["vod_name"], " 详情标题 ");
    assert_eq!(vod["vod_content"], " 内容保留空白 ");
    assert_eq!(vod["vod_area"], "地区字段");
    assert_eq!(vod["vod_year"], "2026");
    assert_eq!(vod["type_name"], "大陆/香港/台湾/美国");
    assert_eq!(vod["vod_actor"].as_str().unwrap().split('、').count(), 12);
    assert_eq!(vod["vod_director"], "导演甲、导演乙");
    assert_eq!(vod["vod_play_from"], "非凡资源$$$非凡资源2$$$咖啡4K超清");
    let groups = vod["vod_play_url"]
        .as_str()
        .unwrap()
        .split("$$$")
        .collect::<Vec<_>>();
    assert_eq!(groups.len(), 3);
    let episodes = groups[0].split('#').collect::<Vec<_>>();
    assert_eq!(episodes.len(), 2);
    assert!(episodes[0].starts_with("第 一 集 $gulu:"));
    assert!(episodes[1].starts_with("第2集$gulu:"));
    let token = episodes[0].split_once('$').unwrap().1;
    let played = fixture.call("player", json!({"id":token})).await.unwrap();
    assert_eq!(played["url"], MEDIA);
    assert_eq!(played["parse"], 0);
    let call = fixture.state.lock().unwrap().calls.last().unwrap().clone();
    assert_eq!((call.command, call.subcommand), (3, 62));
    let payload = unpack(&call.payload);
    assert_eq!(nfield(&payload, 1), 42);
    assert_eq!(text_field(&payload, 4), "APP_PLATFORM_ANDROID_TV");
    assert_eq!(nfield(&payload, 5), 0);
}
#[tokio::test]
async fn direct_player_preserves_signed_url_bytes_without_authentication() {
    let fixture = Fixture::new().await;
    for (id, parse) in [
        (MEDIA, 0),
        ("https://media.invalid/file.mp4?x=a%2Fb+==", 1),
        ("https://media.invalid/m.php?id=a%2Fb", 0),
    ] {
        let result = fixture.call("player", json!({"id":id})).await.unwrap();
        assert_eq!(result["url"], id);
        assert_eq!(result["parse"], parse);
        let headers: Value = serde_json::from_str(result["header"].as_str().unwrap()).unwrap();
        assert_eq!(
            headers,
            json!({"User-Agent":"Dalvik/2.1.0 (Linux; U; Android 11; Pixel 4)"})
        );
    }
    assert!(fixture.state.lock().unwrap().calls.is_empty());
}
#[tokio::test]
async fn unsigned_direct_hls_applies_only_the_proven_local_quality_rewrites() {
    let fixture = Fixture::new().await;
    for (id, expected, parse) in [
        (
            "https://media.invalid/1234k/index_500k/720P/main.m3u8",
            "https://media.invalid/2000k/index_2000k/1080p/main.m3u8",
            0,
        ),
        (
            "https://media.invalid/999kB/index_12k/720p/main.m3u8",
            "https://media.invalid/2000k/index_2000k/1080p/main.m3u8",
            0,
        ),
        (
            "https://media.invalid/12k/12345k/index_unknown/720/main.m3u8",
            "https://media.invalid/12k/12345k/index_unknown/720/main.m3u8",
            0,
        ),
        (
            "https://media.invalid/1234k/index_500k/720P/main.M3U8",
            "https://media.invalid/1234k/index_500k/720P/main.M3U8",
            1,
        ),
        (
            "https://media.invalid/1234k/index_500k/720P/main.m3u8?",
            "https://media.invalid/1234k/index_500k/720P/main.m3u8?",
            0,
        ),
        (
            "https://media.invalid/1234k/index_500k/720P/main.m3u8#signed-path",
            "https://media.invalid/1234k/index_500k/720P/main.m3u8#signed-path",
            0,
        ),
    ] {
        for raw in [
            id.to_owned(),
            format!("gulu:{}", URL_SAFE_NO_PAD.encode(id)),
        ] {
            let result = fixture.call("player", json!({"id":raw})).await.unwrap();
            assert_eq!(result["url"], expected);
            assert_eq!(result["parse"], parse);
        }
    }
    assert!(fixture.state.lock().unwrap().calls.is_empty());
}
#[tokio::test]
async fn remote_parser_tokens_never_leave_the_content_origin() {
    let fixture = Fixture::new().await;
    for prefix in [
        "CO4K_",
        "rose_",
        "NBY-",
        "qsvip-",
        "qingshan-",
        "JP-",
        "xfy-",
    ] {
        let token = format!("{prefix}opaque+value");
        for id in [
            token.clone(),
            format!("gulu:{}", URL_SAFE_NO_PAD.encode(token)),
        ] {
            let error = fixture
                .call("player", json!({"id":id}))
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("外部解析"));
        }
    }
    let state = fixture.state.lock().unwrap();
    assert_eq!(state.calls.len(), 2);
    assert_eq!(state.calls[0].command, 0);
    assert_eq!((state.calls[1].command, state.calls[1].subcommand), (1, 0));
}

#[tokio::test]
async fn server_parsers_use_the_existing_encrypted_origin_and_preserve_raw_ids() {
    let fixture = Fixture::new().await;
    fixture.state.lock().unwrap().server_parsers = true;
    for (prefix, parser) in [
        ("CO4K_", 23),
        ("rose_", 23),
        ("NBY-", 25),
        ("qsvip-", 26),
        ("qingshan-", 26),
        ("JP-", 30),
        ("xfy-", 38),
    ] {
        let raw = format!("{prefix}opaque+value%2B/%=$#");
        for id in [
            raw.clone(),
            format!("gulu:{}", URL_SAFE_NO_PAD.encode(&raw)),
        ] {
            let result = fixture.call("player", json!({"id":id})).await.unwrap();
            assert_eq!(result["url"], MEDIA);
            assert_eq!(result["parse"], 0);
            let state = fixture.state.lock().unwrap();
            let call = state.calls.last().unwrap();
            assert_eq!((call.command, call.subcommand), (3, 69));
            let payload = unpack(&call.payload);
            assert_eq!(nfield(&payload, 1), parser);
            assert_eq!(text_field(&payload, 2), raw);
            assert_eq!(payload.len(), 2);
            assert_eq!(call.path, "/app/bn/v2");
            assert!(!call.headers.contains_key("cookie"));
            assert!(!call.headers.contains_key("authorization"));
            assert!(!call.headers.contains_key("x-private"));
        }
    }
    let state = fixture.state.lock().unwrap();
    assert_eq!(state.calls.len(), 16);
    assert_eq!(state.calls.iter().filter(|c| c.command == 0).count(), 1);
}

#[tokio::test]
async fn server_parser_results_must_contain_a_valid_http_media_address() {
    let fixture = Fixture::new().await;
    fixture.state.lock().unwrap().server_parsers = true;
    for url in [
        "",
        "javascript:alert(1)",
        "http://user:password@media.invalid/a.m3u8",
        "https://media.invalid/a\nb.m3u8",
    ] {
        fixture.state.lock().unwrap().player_url = url.into();
        assert!(
            fixture
                .call("player", json!({"id":"CO4K_opaque+value"}))
                .await
                .is_err()
        );
    }
    let state = fixture.state.lock().unwrap();
    assert_eq!(state.calls.len(), 6);
    assert_eq!(state.calls.iter().filter(|c| c.subcommand == 69).count(), 4);
}

#[tokio::test]
async fn search_retries_only_safe_null_or_short_payloads_with_original_backoff() {
    let fixture = Fixture::new().await;
    fixture.state.lock().unwrap().search_replies =
        vec![None, Some(Vec::new()), Some(listing(12, 0))];
    let at = Instant::now();
    let result = fixture.call("search", json!({"wd":"影片"})).await.unwrap();
    assert_eq!(result["list"].as_array().unwrap().len(), 12);
    assert!(at.elapsed() >= Duration::from_millis(1400));
    assert_eq!(
        fixture
            .state
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|c| c.subcommand == 61)
            .count(),
        3
    );

    let fixture = Fixture::new().await;
    fixture.state.lock().unwrap().search_replies = vec![Some(Vec::new()); 3];
    let at = Instant::now();
    let result = fixture
        .call("search", json!({"wd":"空结果"}))
        .await
        .unwrap();
    assert!(result["list"].as_array().unwrap().is_empty());
    assert!(at.elapsed() >= Duration::from_millis(3400));
    assert_eq!(fixture.state.lock().unwrap().calls.len(), 5);
}

#[tokio::test]
async fn search_does_not_retry_business_authentication_or_integrity_errors() {
    for mode in [
        Mode::BusinessError,
        Mode::Unauthorized,
        Mode::BadGcm,
        Mode::MalformedSearchPayload,
    ] {
        let fixture = Fixture::new().await;
        fixture.call("home", json!({})).await.unwrap();
        fixture.state.lock().unwrap().mode = mode;
        let at = Instant::now();
        assert!(fixture.call("search", json!({"wd":"影片"})).await.is_err());
        assert!(at.elapsed() < Duration::from_millis(400));
        assert_eq!(fixture.state.lock().unwrap().calls.len(), 3);
    }
}

#[tokio::test]
async fn search_backoff_is_interruptible_by_cancellation_and_the_total_deadline() {
    let fixture = Fixture::new().await;
    fixture.call("home", json!({})).await.unwrap();
    fixture.state.lock().unwrap().search_replies = vec![Some(Vec::new()); 3];
    let cancel = CancellationToken::new();
    let later = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        later.cancel();
    });
    let at = Instant::now();
    assert!(
        fixture
            .spider
            .call(
                &fixture.site(),
                "search",
                json!({"wd":"影片"}),
                5.0,
                &cancel
            )
            .await
            .is_err()
    );
    assert!(at.elapsed() < Duration::from_millis(400));
    assert_eq!(fixture.state.lock().unwrap().calls.len(), 3);

    fixture.state.lock().unwrap().search_replies = vec![Some(Vec::new()); 3];
    let at = Instant::now();
    assert!(
        fixture
            .spider
            .call(
                &fixture.site(),
                "search",
                json!({"wd":"影片"}),
                1.0,
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert!(at.elapsed() >= Duration::from_millis(900));
    assert!(at.elapsed() < Duration::from_secs(2));
    assert_eq!(fixture.state.lock().unwrap().calls.len(), 5);
}

#[tokio::test]
async fn malformed_player_inputs_are_rejected_locally() {
    let fixture = Fixture::new().await;
    for value in [
        "",
        "gulu:%%%",
        "file:///C:/private",
        "http://user:password@media.invalid/a.m3u8",
        "https://media.invalid/a\n.m3u8",
        "https://media.invalid/a\\b.m3u8",
        " https://media.invalid/a.m3u8",
    ] {
        assert!(fixture.call("player", json!({"id":value})).await.is_err());
    }
    assert!(
        fixture
            .call("player", json!({"id":"A".repeat(128*1024+1)}))
            .await
            .is_err()
    );
    assert!(fixture.state.lock().unwrap().calls.is_empty());
}
#[tokio::test]
async fn malformed_crypto_and_protobuf_responses_fail_closed() {
    for mode in [
        Mode::BadPoint,
        Mode::BadPadding,
        Mode::BadGcm,
        Mode::ShortGcm,
        Mode::MissingPayload,
        Mode::DuplicateEnvelope,
        Mode::MalformedProtobuf,
        Mode::Bomb,
        Mode::TrailingDeflate,
    ] {
        let fixture = Fixture::new().await;
        fixture.state.lock().unwrap().mode = mode;
        assert!(fixture.call("home", json!({})).await.is_err());
        assert!(fixture.state.lock().unwrap().calls.len() <= 2);
    }
}
#[tokio::test]
async fn handshake_failure_can_recover_with_a_fresh_session() {
    let fixture = Fixture::new().await;
    fixture.state.lock().unwrap().mode = Mode::BadGcm;
    assert!(fixture.call("home", json!({})).await.is_err());
    fixture.state.lock().unwrap().mode = Mode::Normal;
    fixture.call("home", json!({})).await.unwrap();
    let state = fixture.state.lock().unwrap();
    assert_eq!(state.calls.iter().filter(|c| c.command == 0).count(), 2);
}
#[tokio::test]
async fn cross_origin_redirects_do_not_forward_protocol_headers_or_bodies() {
    let fixture = Fixture::new().await;
    let other = Fixture::new().await;
    fixture.state.lock().unwrap().redirect = Some(format!("{}app/bn/v2", other.base));
    assert!(fixture.call("home", json!({})).await.is_err());
    assert!(other.state.lock().unwrap().calls.is_empty());
}
#[tokio::test]
async fn cancellation_timeout_and_destroy_release_inflight_work() {
    let fixture = Fixture::new().await;
    fixture.state.lock().unwrap().delay = 1500;
    let cancel = CancellationToken::new();
    let cancel_later = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel_later.cancel();
    });
    let at = Instant::now();
    assert!(
        fixture
            .spider
            .call(&fixture.site(), "home", json!({}), 5.0, &cancel)
            .await
            .is_err()
    );
    assert!(at.elapsed() < Duration::from_secs(1));
    let at = Instant::now();
    assert!(
        fixture
            .spider
            .call(
                &fixture.site(),
                "home",
                json!({}),
                1.0,
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert!(at.elapsed() < Duration::from_secs(2));
    let spider = fixture.spider.clone();
    let site = fixture.site();
    let inflight = tokio::spawn(async move {
        spider
            .call(&site, "home", json!({}), 5.0, &CancellationToken::new())
            .await
    });
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(
        fixture.call("destroy", json!({})).await.unwrap()["destroyed"],
        true
    );
    assert!(inflight.await.unwrap().is_err());
    fixture.state.lock().unwrap().delay = 0;
    fixture.call("home", json!({})).await.unwrap();
}
