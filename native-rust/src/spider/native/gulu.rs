// Independent translation of the exact installed Gulu DEX, artifact SHA-256:
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
use super::*;
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, Decompress, FlushDecompress, Status};
use hmac::{Hmac, Mac};
use p256::{PublicKey, ecdh::EphemeralSecret, elliptic_curve::sec1::ToEncodedPoint};
use rand::{RngCore, rngs::OsRng};
use regex::Regex;
use sha2::Sha256;
use std::{
    io::Write,
    sync::LazyLock,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::MutexGuard;

pub(super) const DEFAULT_ROOT: &str = "http://103.45.132.22:19987/";
const API_PATH: &str = "app/bn/v2";
const API_UA: &str = "Dalvik/2.1.0 (Linux; U; Android 11; Pixel 4)";
const VERSION_HEADER: &str = "X-Player-Page-Protection";
const KEY_HEADER: &str = "X-Handshake-Key";
const SESSION_HEADER: &str = "X-Session-Id";
const PLAYER_UA: &str = "Dalvik/2.1.0 (Linux; U; Android 11; Pixel 4)";
const MAX_RESPONSE: usize = 4 * 1024 * 1024;
const MAX_FIELD: usize = 64 * 1024;
const MAX_FIELDS: usize = 32768;
const MAX_ITEMS: usize = 2048;

pub(super) struct Gulu {
    endpoint: Url,
    session: Mutex<Session>,
}
struct Session {
    device: String,
    id: String,
    key: Option<[u8; 32]>,
    booted: bool,
    parsers: Vec<Parser>,
}
struct Parser {
    id: u64,
    name: String,
    server: bool,
}
impl Gulu {
    pub fn new(site: &Value) -> Result<Self> {
        Ok(Self {
            endpoint: base_url(site, "baseUrl", DEFAULT_ROOT)?.join(API_PATH)?,
            session: Mutex::new(Session {
                device: random_hex(8),
                id: String::new(),
                key: None,
                booted: false,
                parsers: Vec::new(),
            }),
        })
    }
    async fn post(
        &self,
        body: Vec<u8>,
        headers: Value,
        content_type: &'static str,
        request: &mut Request<'_>,
    ) -> Result<Vec<u8>> {
        if body.len() > MAX_RESPONSE {
            bail!("Gulu 请求超过大小预算");
        }
        // Installed API calls use their own protocol headers, never subscription credentials.
        let saved = std::mem::replace(&mut request.headers, json!({}));
        let origin = std::mem::replace(&mut request.header_origin, self.endpoint.origin());
        let result = request
            .send_bytes(
                self.endpoint.clone(),
                &headers,
                reqwest::Method::POST,
                Some((body, content_type)),
                MAX_RESPONSE,
            )
            .await;
        request.headers = saved;
        request.header_origin = origin;
        Ok(result?.0)
    }
    async fn handshake(&self, session: &mut Session, request: &mut Request<'_>) -> Result<()> {
        session.key = None;
        session.id.clear();
        session.booted = false;
        session.parsers.clear();
        let secret = EphemeralSecret::random(&mut OsRng);
        let public = secret.public_key().to_encoded_point(false);
        let mut capabilities = Vec::new();
        for number in 1..=3 {
            put_number(&mut capabilities, number, 1);
        }
        let mut payload = Vec::new();
        put_bytes(&mut payload, 1, public.as_bytes());
        put_bytes(&mut payload, 2, b"1.0.0");
        put_bytes(&mut payload, 3, &capabilities);
        let key = random_hex(16);
        let mut iv = [0u8; 16];
        OsRng.fill_bytes(&mut iv);
        let encrypted = cbc::Encryptor::<aes::Aes256>::new_from_slices(key.as_bytes(), &iv)
            .map_err(|_| anyhow::anyhow!("Gulu 握手 AES 参数无效"))?
            .encrypt_padded_vec_mut::<Pkcs7>(&compress(&payload, false, 5)?);
        let mut body = iv.to_vec();
        body.extend_from_slice(&encrypted);
        let response = self
            .post(
                STANDARD.encode(body).into_bytes(),
                json!({"User-Agent":API_UA,(VERSION_HEADER):"1",(KEY_HEADER):key}),
                "text/plain",
                request,
            )
            .await?;
        let compact = response
            .into_iter()
            .filter(|b| !b.is_ascii_whitespace())
            .collect::<Vec<_>>();
        let encrypted = STANDARD
            .decode(compact)
            .context("Gulu 握手响应不是 Base64")?;
        if encrypted.len() < 32 || !(encrypted.len() - 16).is_multiple_of(16) {
            bail!("Gulu 握手密文长度无效");
        }
        let plain =
            cbc::Decryptor::<aes::Aes256>::new_from_slices(key.as_bytes(), &encrypted[..16])
                .map_err(|_| anyhow::anyhow!("Gulu 握手 AES 参数无效"))?
                .decrypt_padded_vec_mut::<Pkcs7>(&encrypted[16..])
                .map_err(|_| anyhow::anyhow!("Gulu 握手 AES 填充校验失败"))?;
        let plain = inflate(&plain, false)?;
        let message = Message::parse(&plain)?;
        let id = message.string(1)?;
        if id.is_empty() || id.len() > 4096 || id.bytes().any(|b| !b.is_ascii_graphic()) {
            bail!("Gulu 握手 session 无效");
        }
        let point = message.bytes(2)?.context("Gulu 握手缺少服务端公钥")?;
        if point.len() != 65 || point[0] != 4 {
            bail!("Gulu 服务端公钥不是未压缩 P-256 点");
        }
        let public = PublicKey::from_sec1_bytes(point)
            .map_err(|_| anyhow::anyhow!("Gulu 服务端 P-256 公钥无效"))?;
        let shared = secret.diffie_hellman(&public);
        session.key = Some(derive_key(id.as_bytes(), shared.raw_secret_bytes())?);
        session.id = id;
        Ok(())
    }
    async fn api(
        &self,
        session: &Session,
        command: u64,
        subcommand: u64,
        payload: &[u8],
        request: &mut Request<'_>,
    ) -> Result<Vec<u8>> {
        self.api_payload(session, command, subcommand, payload, request)
            .await?
            .context("Gulu 响应缺少 payload field 4")
    }
    async fn api_payload(
        &self,
        session: &Session,
        command: u64,
        subcommand: u64,
        payload: &[u8],
        request: &mut Request<'_>,
    ) -> Result<Option<Vec<u8>>> {
        let key = session.key.as_ref().context("Gulu 尚未完成握手")?;
        let timestamp = u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("Gulu 系统时间无效")?
                .as_millis(),
        )
        .context("Gulu 时间戳溢出")?;
        let mut inner = Vec::new();
        put_number(&mut inner, 1, timestamp);
        put_number(&mut inner, 2, command);
        put_number(&mut inner, 3, subcommand);
        put_bytes(&mut inner, 4, session.device.as_bytes());
        put_bytes(&mut inner, 5, &[]);
        put_bytes(&mut inner, 6, payload);
        put_number(&mut inner, 7, timestamp);
        let mut nonce = [0u8; 12];
        OsRng.fill_bytes(&mut nonce);
        let encrypted = gcm(key, &nonce, &compress(&inner, true, 6)?, true)?;
        let mut sealed = nonce.to_vec();
        sealed.extend_from_slice(&encrypted);
        let mut outer = Vec::new();
        put_number(&mut outer, 1, timestamp);
        put_bytes(&mut outer, 2, &sealed);
        let response = self
            .post(
                outer,
                json!({"User-Agent":API_UA,(VERSION_HEADER):"1",(SESSION_HEADER):session.id}),
                "application/x-protobuf",
                request,
            )
            .await?;
        let outer = Message::parse(&response)?;
        let sealed = outer.bytes(2)?.context("Gulu 响应缺少加密 field 2")?;
        if sealed.len() < 28 {
            bail!("Gulu GCM 响应过短");
        }
        let plain = gcm(key, &sealed[..12], &sealed[12..], false)?;
        let plain = inflate(&plain, true)?;
        let inner = Message::parse(&plain)?;
        let status = inner.string(3)?;
        if !status.is_empty() && !matches!(status.as_str(), "ok" | "success") {
            bail!("Gulu 上游返回业务或认证错误");
        }
        Ok(inner.bytes(4)?.map(<[u8]>::to_vec))
    }
    async fn ready<'a>(&'a self, request: &mut Request<'_>) -> Result<MutexGuard<'a, Session>> {
        let mut session = self.session.lock().await;
        if session.booted && session.key.is_some() {
            return Ok(session);
        }
        self.handshake(&mut session, request).await?;
        let payload = boot_payload(&session.device);
        let boot = self.api(&session, 1, 0, &payload, request).await?;
        let boot = Message::parse(&boot)?;
        let mut parsers = Vec::new();
        // Installed boot reads field 7, name field 2, and URL field 3.
        for raw in boot.repeated(7)? {
            let row = Message::parse(raw)?;
            let id = row.number(1)?.unwrap_or(0);
            let name = row.string(2)?;
            row.string(3)?;
            let server = row.number(20)?.unwrap_or(0);
            if server > 1 {
                bail!("Gulu parser 服务端标志无效");
            }
            if id == 0 || name.is_empty() {
                continue;
            }
            if parsers
                .iter()
                .any(|p: &Parser| p.id == id || p.name == name)
            {
                bail!("Gulu parser 标识重复");
            }
            parsers.push(Parser {
                id,
                name,
                server: server == 1,
            });
        }
        session.parsers = parsers;
        session.booted = true;
        Ok(session)
    }
    async fn resolve_player(&self, id: &str, request: &mut Request<'_>) -> Result<Value> {
        let source = prefix_source(id).context("Gulu 播放标识前缀无效")?;
        let session = self.ready(request).await?;
        let parser = session
            .parsers
            .iter()
            .find(|parser| parser.name == source)
            .context("Gulu boot 未下发此播放标识的 parser")?;
        if !parser.server {
            // Raw ZIP artifact SHA-256:
            // e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
            // Its same-stem JAR's GuluCrypto.boot() stores parser fields 2/3;
            // Gulu.playerContent() GETs template + URLEncoder(full_id, "UTF-8")
            // and reads response.url. It contains no local opaque-ID/Youku-VID
            // algorithm to port; the missing implementation is behind that
            // remote parser, rather than in this HTTP-forwarding wrapper.
            bail!("Gulu 此播放标识依赖外部解析服务，尚无本地算法实现");
        }
        // The same content API exposes opcode 69 for explicitly server-side parsers.
        // Never follow boot URL templates or re-encode the opaque ticket itself.
        let mut payload = Vec::new();
        put_number(&mut payload, 1, parser.id);
        put_bytes(&mut payload, 2, id.as_bytes());
        let response = self.api(&session, 3, 69, &payload, request).await?;
        let response = Message::parse(&response)?;
        let url = media(&response.string(2)?)?;
        Ok(player_result(url, 0))
    }
}
fn random_hex(bytes: usize) -> String {
    let mut value = vec![0u8; bytes];
    OsRng.fill_bytes(&mut value);
    value.iter().map(|b| format!("{b:02x}")).collect()
}
fn derive_key(session: &[u8], shared: &[u8]) -> Result<[u8; 32]> {
    let mut first = <Hmac<Sha256> as Mac>::new_from_slice(session).context("Gulu HMAC 参数无效")?;
    first.update(shared);
    let mut second = <Hmac<Sha256> as Mac>::new_from_slice(&first.finalize().into_bytes())
        .context("Gulu HMAC 参数无效")?;
    second.update(b"v2-session\x01");
    Ok(second.finalize().into_bytes().into())
}
fn gcm(key: &[u8; 32], nonce: &[u8], data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    if nonce.len() != 12 || data.len() > MAX_RESPONSE {
        bail!("Gulu GCM 参数超过预算或长度无效");
    }
    let cipher =
        Aes256Gcm::new_from_slice(key).map_err(|_| anyhow::anyhow!("Gulu AES 密钥无效"))?;
    let nonce = Nonce::from_slice(nonce);
    if encrypt {
        cipher.encrypt(nonce, data)
    } else {
        cipher.decrypt(nonce, data)
    }
    .map_err(|_| anyhow::anyhow!("Gulu GCM 完整性校验失败"))
}
fn compress(bytes: &[u8], raw: bool, level: u32) -> Result<Vec<u8>> {
    if bytes.len() > MAX_RESPONSE {
        bail!("Gulu 压缩输入超过预算");
    }
    if raw {
        let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), Compression::new(level));
        encoder.write_all(bytes)?;
        Ok(encoder.finish()?)
    } else {
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), Compression::new(level));
        encoder.write_all(bytes)?;
        Ok(encoder.finish()?)
    }
}
fn inflate(bytes: &[u8], raw: bool) -> Result<Vec<u8>> {
    if bytes.len() > MAX_RESPONSE {
        bail!("Gulu 压缩响应超过预算");
    }
    let mut decoder = Decompress::new(!raw);
    let mut out = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let old_in = decoder.total_in();
        let old_out = decoder.total_out();
        let status = decoder
            .decompress(
                &bytes[old_in as usize..],
                &mut buffer,
                // Finish requires an output buffer large enough for the whole stream.
                FlushDecompress::None,
            )
            .context("Gulu 压缩流无效")?;
        let count = (decoder.total_out() - old_out) as usize;
        if out.len().saturating_add(count) > MAX_RESPONSE {
            bail!("Gulu 解压响应超过大小预算");
        }
        out.extend_from_slice(&buffer[..count]);
        if status == Status::StreamEnd {
            if decoder.total_in() as usize != bytes.len() {
                bail!("Gulu 压缩流存在尾随数据");
            }
            return Ok(out);
        }
        if old_in == decoder.total_in() && old_out == decoder.total_out() {
            bail!("Gulu 压缩流被截断");
        }
    }
}
fn boot_payload(device: &str) -> Vec<u8> {
    let mut app = Vec::new();
    for (number, value) in [
        (1, "咕噜咕噜"),
        (2, "2.1.2"),
        (3, "com.jymqfh.xee"),
        (4, device),
        (5, "212"),
    ] {
        put_bytes(&mut app, number, value.as_bytes());
    }
    let mut hardware = Vec::new();
    for (number, value) in [
        (1, device),
        (3, "11"),
        (4, "Pixel 4"),
        (5, "google/redfin/redfin:11/RQ3A.211001.001"),
        (6, "google"),
        (7, "redfin"),
        (9, "unknown"),
        (10, "unknown"),
    ] {
        put_bytes(&mut hardware, number, value.as_bytes());
    }
    for (number, value) in [(2, 0), (8, 0), (11, 0), (12, 30)] {
        put_number(&mut hardware, number, value);
    }
    let mut out = Vec::new();
    for (number, value) in [(1, "v1"), (2, "Android 11"), (3, "gulu")] {
        put_bytes(&mut out, number, value.as_bytes());
    }
    put_bytes(&mut out, 4, &app);
    put_bytes(&mut out, 5, &hardware);
    out
}

#[derive(Clone, Copy)]
enum Field<'a> {
    Bytes(&'a [u8]),
    Number(u64),
    Fixed,
}
struct Message<'a> {
    fields: Vec<(u32, Field<'a>)>,
}
impl<'a> Message<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Self> {
        if bytes.len() > MAX_RESPONSE {
            bail!("Gulu protobuf 超过大小预算");
        }
        let mut at = 0;
        let mut fields = Vec::new();
        while at < bytes.len() {
            if fields.len() >= MAX_FIELDS {
                bail!("Gulu protobuf 字段超过预算");
            }
            let tag = varint(bytes, &mut at)?;
            let number = u32::try_from(tag >> 3).context("Gulu protobuf 字段号溢出")?;
            if number == 0 || number > 0x1fff_ffff {
                bail!("Gulu protobuf 字段号无效");
            }
            let field = match tag & 7 {
                0 => Field::Number(varint(bytes, &mut at)?),
                2 => {
                    let len = usize::try_from(varint(bytes, &mut at)?)
                        .context("Gulu protobuf 长度溢出")?;
                    let end = at
                        .checked_add(len)
                        .filter(|n| *n <= bytes.len())
                        .context("Gulu protobuf 字段被截断")?;
                    let value = &bytes[at..end];
                    at = end;
                    Field::Bytes(value)
                }
                wire @ (1 | 5) => {
                    let size = if wire == 1 { 8 } else { 4 };
                    at = at
                        .checked_add(size)
                        .filter(|n| *n <= bytes.len())
                        .context("Gulu protobuf 固定字段被截断")?;
                    Field::Fixed
                }
                _ => bail!("Gulu protobuf wire type 无效"),
            };
            fields.push((number, field));
        }
        Ok(Self { fields })
    }
    fn single(&self, number: u32) -> Result<Option<Field<'a>>> {
        let mut fields = self.fields.iter().filter(|(n, _)| *n == number);
        let first = fields.next().map(|(_, v)| *v);
        if fields.next().is_some() {
            bail!("Gulu protobuf 单值字段重复");
        }
        Ok(first)
    }
    fn bytes(&self, number: u32) -> Result<Option<&'a [u8]>> {
        match self.single(number)? {
            Some(Field::Bytes(v)) => Ok(Some(v)),
            None => Ok(None),
            _ => bail!("Gulu protobuf bytes 字段类型无效"),
        }
    }
    fn number(&self, number: u32) -> Result<Option<u64>> {
        match self.single(number)? {
            Some(Field::Number(v)) => Ok(Some(v)),
            None => Ok(None),
            _ => bail!("Gulu protobuf 数值字段类型无效"),
        }
    }
    fn string(&self, number: u32) -> Result<String> {
        self.bytes(number)?
            .map(decode_text)
            .transpose()
            .map(Option::unwrap_or_default)
    }
    fn repeated(&self, number: u32) -> Result<Vec<&'a [u8]>> {
        let mut out = Vec::new();
        for (_, field) in self.fields.iter().filter(|(n, _)| *n == number) {
            if out.len() >= MAX_ITEMS {
                bail!("Gulu protobuf 重复字段超过预算");
            }
            match field {
                Field::Bytes(value) => out.push(*value),
                _ => bail!("Gulu protobuf 重复消息类型无效"),
            }
        }
        Ok(out)
    }
}
fn decode_text(bytes: &[u8]) -> Result<String> {
    if bytes.len() > MAX_FIELD {
        bail!("Gulu 文本超过大小预算");
    }
    let value = std::str::from_utf8(bytes).context("Gulu 文本不是 UTF-8")?;
    if value
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        bail!("Gulu 文本含无效控制字符");
    }
    Ok(value.to_owned())
}
fn varint(bytes: &[u8], at: &mut usize) -> Result<u64> {
    let mut value = 0u64;
    for shift in (0..70).step_by(7) {
        let b = *bytes.get(*at).context("Gulu protobuf varint 被截断")?;
        *at += 1;
        if shift == 63 && b > 1 {
            bail!("Gulu protobuf varint 溢出");
        }
        value |= u64::from(b & 127) << shift;
        if b & 128 == 0 {
            return Ok(value);
        }
    }
    bail!("Gulu protobuf varint 过长")
}
fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 128 {
        out.push((value as u8 & 127) | 128);
        value >>= 7;
    }
    out.push(value as u8);
}
fn put_number(out: &mut Vec<u8>, number: u32, value: u64) {
    put_varint(out, u64::from(number) << 3);
    put_varint(out, value);
}
fn put_bytes(out: &mut Vec<u8>, number: u32, value: &[u8]) {
    put_varint(out, (u64::from(number) << 3) | 2);
    put_varint(out, value.len() as u64);
    out.extend_from_slice(value);
}

const CLASSES: &[(&str, &str, u64)] = &[
    ("movie", "电影", 8),
    ("tv", "电视剧", 9),
    ("variety", "综艺", 10),
    ("anime", "动漫", 11),
    ("short", "短剧", 12),
    ("doc", "纪录片", 6),
    ("cn", "大陆剧", 34),
    ("hk", "港剧", 41),
    ("tw", "台剧", 42),
    ("us", "美剧", 35),
    ("kr", "韩剧", 36),
    ("jp", "日剧", 38),
];
fn category_id(value: &str) -> u64 {
    CLASSES
        .iter()
        .find(|(id, _, _)| *id == value)
        .map(|(_, _, n)| *n)
        .unwrap_or_else(|| match value {
            "th" => 39,
            "uk" => 37,
            "ru" => 45,
            _ => 9,
        })
}
fn page_number(params: &Value) -> Result<u64> {
    let value = params
        .get("pg")
        .or_else(|| params.get("page"))
        .map(|v| match v {
            Value::String(v) => v.clone(),
            v => v.to_string(),
        })
        .unwrap_or_else(|| "1".into());
    let page = value.parse::<i32>().unwrap_or(1);
    if !(1..=100_000).contains(&page) {
        bail!("Gulu 分页参数超过允许范围");
    }
    Ok(page as u64)
}
fn home() -> Value {
    let mut years = vec![json!({"n":"全部","v":""})];
    years.extend(
        (2010..=2026)
            .rev()
            .map(|year| json!({"n":year.to_string(),"v":year.to_string()})),
    );
    years.push(json!({"n":"更早","v":"2009"}));
    let filter = json!([
        {"key":"year","name":"年份","init":"","value":years},
        {"key":"sort","name":"排序","init":"vod_hits_week","value":[{"n":"最热","v":"vod_hits_week"},{"n":"最新","v":"vod_time"},{"n":"评分","v":"vod_score"}]}
    ]);
    let filters = CLASSES
        .iter()
        .map(|(id, _, _)| ((*id).to_owned(), filter.clone()))
        .collect::<serde_json::Map<String, Value>>();
    json!({"class":CLASSES.iter().map(|(id,name,_)|json!({"type_id":id,"type_name":name})).collect::<Vec<_>>(),"list":[],"filters":filters})
}
fn card(bytes: &[u8]) -> Result<Option<Value>> {
    let message = Message::parse(bytes)?;
    let id = message
        .number(1)?
        .map(|n| n.to_string())
        .unwrap_or_default();
    let name = message.string(3)?;
    if id.is_empty() || name.is_empty() {
        return Ok(None);
    }
    let mut remarks = String::new();
    for (number, field) in &message.fields {
        if matches!(number, 9 | 11) && remarks.is_empty() {
            match field {
                Field::Bytes(raw) => remarks = decode_text(raw)?,
                _ => bail!("Gulu 卡片备注类型无效"),
            }
        }
    }
    Ok(Some(
        json!({"vod_id":id,"vod_name":name,"vod_pic":message.string(6)?,"vod_remarks":remarks,"vod_year":message.number(2)?.map(|n|n.to_string()).unwrap_or_default()}),
    ))
}
fn append_card(out: &mut Vec<Value>, raw: &[u8]) -> Result<()> {
    if let Some(value) = card(raw)? {
        if out.len() >= MAX_ITEMS {
            bail!("Gulu 卡片数量超过预算");
        }
        out.push(value);
    }
    Ok(())
}
fn cards(bytes: &[u8], limit: usize) -> Result<Vec<Value>> {
    let top = Message::parse(bytes)?;
    let mut out = Vec::new();
    for (_, field) in top.fields {
        let Field::Bytes(raw) = field else { continue };
        if raw.len() < 30 {
            continue;
        }
        let nested = Message::parse(raw)?;
        let repeated = nested.repeated(66)?;
        if !repeated.is_empty() {
            for raw in repeated {
                append_card(&mut out, raw)?;
            }
        } else if nested.number(2)?.is_some() {
            append_card(&mut out, raw)?;
        } else {
            for raw in nested.repeated(3)? {
                if raw.len() > 30 {
                    append_card(&mut out, raw)?;
                }
            }
        }
        if out.len() >= limit {
            break;
        }
    }
    out.truncate(limit);
    Ok(out)
}
fn listing_result(list: Vec<Value>, page: u64, threshold: usize) -> Value {
    let next = if list.len() >= threshold {
        page + 1
    } else {
        page
    };
    let size = list.len();
    json!({"list":list,"page":page,"pagecount":next,"limit":size.max(12),"total":size})
}
fn input_text(value: &Value) -> Result<String> {
    let value = match value {
        Value::Null => String::new(),
        Value::String(v) => v.clone(),
        v => v.to_string(),
    };
    decode_text(value.as_bytes())
}
fn source_alias(value: &str) -> &str {
    match value {
        "dyttm3u8" => "电影天堂",
        "bfzym3u8" => "暴风资源",
        "lzm3u8" => "量子资源",
        "ffm3u8" => "非凡资源",
        "qq" => "腾讯视频",
        "qiyi" => "爱奇艺",
        "youku" => "优酷",
        "newxfyun" => "咕噜4K",
        "xfyun" => "咕噜4K二线",
        "CO4K" => "咖啡4K超清",
        "jplink" => "金牌极速",
        "rose" => "玫瑰4K",
        "NBY" => "蚂蚁资源",
        "qsvip" => "旋风VIP",
        "qingshan" => "青山资源",
        _ => value,
    }
}
fn known_prefix(value: &str) -> bool {
    prefix_source(value).is_some()
}
fn prefix_source(value: &str) -> Option<&'static str> {
    [
        ("CO4K_", "咖啡4K"),
        ("rose_", "咖啡4K"),
        ("NBY-", "蚂蚁"),
        ("qsvip-", "熊出没"),
        ("qingshan-", "熊出没"),
        ("JP-", "旋风金牌"),
        ("xfy-", "新咕噜4K"),
    ]
    .into_iter()
    .find_map(|(prefix, source)| value.starts_with(prefix).then_some(source))
}
fn name(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '$' | '#' | '|') {
                ' '
            } else {
                c
            }
        })
        .collect()
}
fn media(value: &str) -> Result<String> {
    if value.is_empty()
        || value.len() > MAX_FIELD
        || value.trim() != value
        || value.contains('\\')
        || value.chars().any(char::is_control)
    {
        bail!("Gulu 媒体地址无效");
    }
    let mut url = Url::parse(value).context("Gulu 媒体地址无效")?;
    url.set_fragment(None);
    validate_url(&url)?;
    Ok(value.to_owned())
}
fn detail(bytes: &[u8], id: &str) -> Result<Value> {
    let message = Message::parse(bytes)?;
    let mut vod = json!({"vod_id":id,"vod_name":message.string(5)?,"vod_pic":message.string(13)?,"vod_remarks":message.string(22)?,"vod_content":message.string(21)?,"vod_year":message.string(30)?,"vod_area":message.string(28)?});
    let repeated_text = |number, limit| -> Result<String> {
        Ok(message
            .repeated(number)?
            .into_iter()
            .take(limit)
            .map(decode_text)
            .collect::<Result<Vec<_>>>()?
            .join(if number == 12 { "/" } else { "、" }))
    };
    vod["vod_actor"] = json!(repeated_text(17, 12)?);
    vod["vod_director"] = json!(repeated_text(18, MAX_ITEMS)?);
    vod["type_name"] = json!(repeated_text(12, 4)?);
    let mut sources = Vec::new();
    let mut groups = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut episode_count = 0usize;
    let mut total_size = 0usize;
    for raw in message.repeated(75)? {
        let group = Message::parse(raw)?;
        let label = group.string(1)?;
        let mut episodes = Vec::new();
        for raw in group.repeated(2)? {
            if raw.len() <= 10 {
                continue;
            }
            episode_count += 1;
            if episode_count > MAX_ITEMS {
                bail!("Gulu 剧集数量超过预算");
            }
            let episode = Message::parse(raw)?;
            let url = episode.string(3)?;
            if url.is_empty() {
                continue;
            }
            if url.starts_with("http") {
                media(&url)?;
            } else if !known_prefix(&url) {
                continue;
            }
            let mut title = episode.string(4)?;
            if title.is_empty() {
                title = format!("第{}集", episode.number(1)?.unwrap_or(0));
            }
            let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(url.as_bytes());
            let entry = format!("{}$gulu:{token}", name(&title));
            total_size = total_size.saturating_add(entry.len());
            if total_size > MAX_RESPONSE {
                bail!("Gulu 播放列表超过大小预算");
            }
            episodes.push(entry);
        }
        if episodes.is_empty() {
            continue;
        }
        let base = name(source_alias(&label));
        let mut label = base.clone();
        let mut suffix = 2;
        while !seen.insert(label.clone()) {
            label = format!("{base}{suffix}");
            suffix += 1;
        }
        sources.push(label);
        groups.push(episodes.join("#"));
    }
    vod["vod_play_from"] = json!(sources.join("$$$"));
    vod["vod_play_url"] = json!(groups.join("$$$"));
    Ok(json!({"list":[vod]}))
}
fn player_id(params: &Value) -> Result<String> {
    let raw = params["id"].as_str().context("Gulu 播放需要字符串 ID")?;
    if raw.len() > 128 * 1024 {
        bail!("Gulu 播放 ID 超过预算");
    }
    if let Some(token) = raw.strip_prefix("gulu:") {
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(token)
            .context("Gulu 播放标识编码无效")?;
        decode_text(&bytes)
    } else {
        decode_text(raw.as_bytes())
    }
}
fn player(id: &str) -> Result<Value> {
    let mut url = media(id)?;
    let parse = u8::from(!(id.contains(".m3u8") || id.contains("m.php")));
    let parsed = Url::parse(&url).context("Gulu 媒体地址无效")?;
    // Unlike the installed global replacement, preserve signed URL bytes and the
    // original origin; only bare HLS paths use its proven local quality rules.
    if id.contains(".m3u8")
        && parsed.query().is_none()
        && parsed.fragment().is_none()
        && let Some(start) = id
            .find("://")
            .and_then(|scheme| id[scheme + 3..].find('/').map(|path| scheme + 3 + path))
    {
        static QUALITY: LazyLock<[(Regex, &str); 3]> = LazyLock::new(|| {
            [
                (
                    Regex::new(r"/[0-9]{3,4}k[bB]?/").expect("constant Gulu bitrate regex"),
                    "/2000k/",
                ),
                (
                    Regex::new(r"index_[0-9]+k").expect("constant Gulu index regex"),
                    "index_2000k",
                ),
                (
                    Regex::new(r"/720[pP]/").expect("constant Gulu resolution regex"),
                    "/1080p/",
                ),
            ]
        });
        let mut path = id[start..].to_owned();
        for (pattern, replacement) in QUALITY.iter() {
            path = pattern.replace_all(&path, *replacement).into_owned();
        }
        url = media(&format!("{}{path}", &id[..start]))?;
    }
    Ok(player_result(url, parse))
}
fn player_result(url: String, parse: u8) -> Value {
    json!({"url":url,"parse":parse,"header":json!({"User-Agent":PLAYER_UA}).to_string()})
}
impl SourceAdapter for Gulu {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            if method == "player" {
                let id = player_id(params)?;
                let id = super::gulu_ticket::normalize(&id)?;
                return if known_prefix(&id) {
                    self.resolve_player(&id, request).await
                } else {
                    player(&id)
                };
            }
            let session = self.ready(request).await?;
            match method {
                "home" => Ok(home()),
                "homeVideo" => {
                    let mut payload = Vec::new();
                    put_number(&mut payload, 1, 9);
                    put_number(&mut payload, 2, 1);
                    let bytes = self.api(&session, 3, 66, &payload, request).await?;
                    Ok(json!({"list":cards(&bytes,24)?}))
                }
                "category" => {
                    let page = page_number(params)?;
                    let category = category_id(&input_text(&params["tid"])?);
                    let mut payload = Vec::new();
                    put_number(&mut payload, 1, category);
                    put_number(&mut payload, 2, page);
                    let year = input_text(&params["extend"]["year"])?;
                    if !year.is_empty() {
                        put_bytes(&mut payload, 3, year.as_bytes());
                    }
                    let sort = input_text(&params["extend"]["sort"])?;
                    if !sort.is_empty() {
                        let mut order = Vec::new();
                        put_number(&mut order, 1, 1);
                        put_number(&mut order, 2, 0);
                        put_bytes(&mut order, 3, sort.as_bytes());
                        put_bytes(&mut payload, 5, &order);
                    }
                    let bytes = self.api(&session, 3, 66, &payload, request).await?;
                    Ok(listing_result(
                        cards(&bytes, 100)?,
                        page,
                        if (8..=12).contains(&category) {
                            10
                        } else if category == 6 {
                            3
                        } else {
                            2
                        },
                    ))
                }
                "search" => {
                    let page = page_number(params)?;
                    let query = input_text(
                        params
                            .get("wd")
                            .or_else(|| params.get("key"))
                            .unwrap_or(&Value::Null),
                    )?;
                    let mut payload = Vec::new();
                    put_bytes(&mut payload, 1, query.as_bytes());
                    put_number(&mut payload, 2, page);
                    let mut order = Vec::new();
                    put_number(&mut order, 1, 1);
                    put_number(&mut order, 2, 0);
                    put_bytes(&mut order, 3, b"vod_hits_week");
                    put_bytes(&mut payload, 5, &order);
                    let mut list = Vec::new();
                    // The installed loop uses 200, then its previous backoff as the threshold.
                    for (minimum, delay) in [(200, 500), (500, 1000), (1000, 2000)] {
                        if let Some(bytes) =
                            self.api_payload(&session, 3, 61, &payload, request).await?
                        {
                            Message::parse(&bytes)?;
                            if bytes.len() > minimum {
                                list = cards(&bytes, 100)?;
                                break;
                            }
                        }
                        tokio::select! {
                            biased;
                            _ = request.cancel.cancelled() => bail!("Gulu 请求已取消"),
                            _ = tokio::time::sleep(Duration::from_millis(delay)) => {}
                        }
                    }
                    Ok(listing_result(list, page, 10))
                }
                "detail" => {
                    let id = first_id(params)?;
                    let number = id.parse::<i64>().context("Gulu 详情 ID 必须为整数")?;
                    if number <= 0 {
                        bail!("Gulu 详情 ID 必须为正整数");
                    }
                    let mut payload = Vec::new();
                    put_number(&mut payload, 1, number as u64);
                    put_bytes(&mut payload, 4, b"APP_PLATFORM_ANDROID_TV");
                    put_number(&mut payload, 5, 0);
                    let bytes = self.api(&session, 3, 62, &payload, request).await?;
                    detail(&bytes, &number.to_string())
                }
                _ => bail!("Gulu 不支持该能力"),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "live source-owned Gulu handshake/boot; emits metadata only"]
    async fn live_boot_parser_metadata() -> Result<()> {
        use sha2::Digest;

        let site = json!({"spiderClass":"com.github.catvod.spider.Gulu"});
        let cancel = CancellationToken::new();
        let mut request = Request::new(&site, 15.0, &cancel)?;
        let gulu = Gulu::new(&site)?;
        let mut session = gulu.session.lock().await;
        gulu.handshake(&mut session, &mut request)
            .await
            .context("Gulu live metadata handshake stage failed")?;
        let boot = gulu
            .api(&session, 1, 0, &boot_payload(&session.device), &mut request)
            .await
            .context("Gulu live metadata boot stage failed")?;
        let boot = Message::parse(&boot)?;
        for raw in boot.repeated(7)? {
            let row = Message::parse(raw)?;
            let name = row.string(2)?;
            let template = row.string(3)?;
            let endpoint = Url::parse(&template).ok();
            let endpoint = endpoint.as_ref().map(|url| {
                let path_shape = url
                    .path_segments()
                    .into_iter()
                    .flatten()
                    .map(|segment| format!("{{{}}}", segment.len()))
                    .collect::<Vec<_>>()
                    .join("/");
                json!({
                    "scheme":url.scheme(),
                    "host":url.host_str(),
                    "port":url.port(),
                    "path_shape":format!("/{path_shape}"),
                    "path_sha256":format!("{:x}", Sha256::digest(url.path().as_bytes())),
                    "query_keys":url.query_pairs().map(|(key, _)| key.into_owned()).collect::<Vec<_>>(),
                })
            });
            println!(
                "{}",
                json!({
                    "id":row.number(1)?,
                    "known_name":(["咖啡4K","蚂蚁","熊出没","旋风金牌","新咕噜4K"]
                        .into_iter().find(|candidate| *candidate == name)),
                    "name_sha256":format!("{:x}", Sha256::digest(name.as_bytes())),
                    "server":row.number(20)?,
                    "template_bytes":template.len(),
                    "template_sha256":format!("{:x}", Sha256::digest(template.as_bytes())),
                    "endpoint":endpoint,
                    "field_numbers":row.fields.iter().map(|(number, _)| *number).collect::<Vec<_>>(),
                })
            );
        }
        Ok(())
    }

    #[test]
    fn protobuf_rejects_invalid_wire_data_and_ambiguous_scalars() {
        for bytes in [
            vec![0],
            vec![0x80],
            vec![0xff; 10],
            vec![0x0a, 2, 1],
            vec![0x09, 1, 2, 3],
            vec![0x0d, 1, 2, 3],
            vec![0x0b],
        ] {
            assert!(Message::parse(&bytes).is_err());
        }
        let duplicate = Message::parse(&[8, 1, 8, 2]).unwrap();
        assert!(duplicate.number(1).is_err());
        let scalar = Message::parse(&[8, 1]).unwrap();
        assert!(scalar.bytes(1).is_err());
        assert!(scalar.repeated(1).is_err());
    }

    #[test]
    fn protobuf_limits_apply_before_allocating_text_or_repeated_messages() {
        assert!(Message::parse(&vec![0; MAX_RESPONSE + 1]).is_err());
        let too_many_fields = [8, 1].repeat(MAX_FIELDS + 1);
        assert!(Message::parse(&too_many_fields).is_err());
        let too_many_messages = [10, 0].repeat(MAX_ITEMS + 1);
        let message = Message::parse(&too_many_messages).unwrap();
        assert!(message.repeated(1).is_err());
        assert!(decode_text(&vec![b'a'; MAX_FIELD + 1]).is_err());
        assert!(decode_text(&[0xff]).is_err());
        assert!(decode_text(b"embedded\0control").is_err());
    }

    #[test]
    fn protobuf_preserves_maximum_integer_and_ordered_repeated_fields() {
        let mut bytes = Vec::new();
        put_number(&mut bytes, 1, u64::MAX);
        put_bytes(&mut bytes, 2, b"first");
        put_bytes(&mut bytes, 2, b"second");
        let message = Message::parse(&bytes).unwrap();
        assert_eq!(message.number(1).unwrap(), Some(u64::MAX));
        assert_eq!(
            message.repeated(2).unwrap(),
            [b"first".as_slice(), b"second"]
        );
    }

    #[test]
    fn aes256_gcm_matches_the_empty_nist_vector_and_rejects_a_modified_tag() {
        let expected = [
            0x53, 0x0f, 0x8a, 0xfb, 0xc7, 0x45, 0x36, 0xb9, 0xa9, 0x63, 0xb4, 0xf1, 0xc4, 0xcb,
            0x73, 0x8b,
        ];
        let sealed = gcm(&[0; 32], &[0; 12], &[], true).unwrap();
        assert_eq!(sealed, expected);
        assert!(gcm(&[0; 32], &[0; 12], &sealed, false).unwrap().is_empty());
        let mut modified = sealed;
        modified[0] ^= 1;
        assert!(gcm(&[0; 32], &[0; 12], &modified, false).is_err());
    }

    #[test]
    fn wrapped_and_raw_deflate_reject_truncation_and_trailing_bytes() {
        let data = b"Gulu protocol payload".repeat(1000);
        for raw in [false, true] {
            let mut compressed = compress(&data, raw, 6).unwrap();
            assert_eq!(inflate(&compressed, raw).unwrap(), data);
            assert!(inflate(&compressed[..compressed.len() / 2], raw).is_err());
            compressed.push(0);
            assert!(inflate(&compressed, raw).is_err());
        }
    }
}
