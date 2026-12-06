use super::constants;
use aes::cipher::{
    BlockDecryptMut, BlockEncryptMut, KeyIvInit,
    block_padding::{NoPadding, Pkcs7},
};
use anyhow::{Context, Result, bail};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use rand::{Rng, distributions::Alphanumeric, rngs::OsRng};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) fn now_millis() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("Hxq 系统时间无效")?
        .as_millis()
        .try_into()
        .context("Hxq 时间超出范围")
}
pub(super) fn md5_hex(value: &str) -> String {
    format!("{:x}", md5::compute(value.as_bytes()))
}
fn random(length: usize) -> String {
    OsRng
        .sample_iter(&Alphanumeric)
        .take(length)
        .map(char::from)
        .collect()
}
fn random_hex() -> String {
    (0..16)
        .map(|_| char::from(b"0123456789abcdef"[OsRng.gen_range(0..16)]))
        .collect()
}
pub(super) struct Identity {
    pub uid: String,
    pub said: String,
    pub oa: String,
    pub installed: u64,
    pub hash: String,
    pub uk: String,
    pub fixed: bool,
    pub configured: bool,
}
impl Identity {
    pub fn new(uid: &str, said: &str) -> Result<Self> {
        let fixed = !uid.is_empty();
        let uid = if fixed { uid.to_owned() } else { random(20) };
        let hash = md5_hex(&uid);
        let uk = encrypt(&constants::UID_KEY, &constants::UID_IV, uid.as_bytes())?;
        Ok(Self {
            uid,
            said: if said.is_empty() {
                random_hex()
            } else {
                said.to_owned()
            },
            oa: random_hex(),
            installed: now_millis()?.saturating_sub(1_209_600_000),
            hash,
            uk,
            fixed,
            configured: false,
        })
    }
    pub fn refresh(&mut self) -> Result<bool> {
        if self.fixed {
            return Ok(false);
        }
        *self = Self::new("", "")?;
        Ok(true)
    }
    pub fn headers(&self, auth_token: &str, auth_uid: &str) -> Result<Value> {
        let mut plaintext = format!(
            "{{\"emu\":0,\"ou\":0,\"it\":{},\"iit\":{},\"bs\":0,\"uid\":{},\"pc\":0,\"tm\":81,\"d8m\":\"0,0,0,0,0,0,0,4\",\"md\":{},\"maker\":{},\"osv\":{},\"br\":95,\"rpc\":0,\"scc\":2,\"plc\":6,\"toc\":19,\"tsc\":10,\"ts\":{},\"pa\":1,\"crec\":0,\"nw\":2,\"px\":\"0\",\"isp\":\"\",\"ai\":{},\"oa\":{}",
            self.installed,
            self.installed,
            json!(self.uid),
            json!(constants::DEVICE_MODEL),
            json!(constants::MANUFACTURER),
            json!(constants::OS_VERSION),
            now_millis()?,
            json!(self.said),
            json!(self.oa)
        );
        plaintext
            .push_str(",\"dpc\":0,\"dsc\":0,\"qpc\":0,\"apad\":0,\"pk\":\"com.babycloud.hanju\"}");
        let sign = encrypt(
            &self.hash.as_bytes()[..16],
            &self.hash.as_bytes()[16..],
            plaintext.as_bytes(),
        )?;
        let mut headers = api_headers();
        headers["said"] = json!(self.said);
        headers["uk"] = json!(self.uk);
        headers["sign"] = json!(sign);
        if !auth_token.is_empty() {
            headers["auth-token"] = json!(auth_token);
        }
        if !auth_uid.is_empty() {
            headers["auth-uid"] = json!(auth_uid);
        }
        Ok(headers)
    }
}
pub(super) fn api_headers() -> Value {
    json!({"vc":constants::VERSION_CODE,"vn":constants::VERSION,"ch":constants::CHANNEL,"app":"hj","User-Agent":constants::API_UA,"Accept-Encoding":"gzip","Connection":"Keep-Alive"})
}
pub(super) fn media_headers() -> Value {
    json!({"User-Agent":constants::MEDIA_UA,"Accept":"*/*"})
}
pub(super) fn encrypt(key: &[u8], iv: &[u8], plaintext: &[u8]) -> Result<String> {
    let cipher = cbc::Encryptor::<aes::Aes128>::new_from_slices(key, iv)
        .map_err(|_| anyhow::anyhow!("Hxq AES 参数无效"))?;
    Ok(STANDARD.encode(cipher.encrypt_padded_vec_mut::<Pkcs7>(plaintext)))
}
pub(super) fn decode(value: &str) -> Result<Vec<u8>> {
    if value.len() > 12 * 1024 * 1024 {
        bail!("Hxq 加密数据超过大小预算");
    }
    let value: String = value.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    STANDARD
        .decode(&value)
        .or_else(|_| STANDARD_NO_PAD.decode(value.trim_end_matches('=')))
        .context("Hxq 数据编码无效")
}
pub(super) fn decrypt(data: &[u8], key: &[u8], iv: &[u8]) -> Result<Vec<u8>> {
    if data.is_empty() || !data.len().is_multiple_of(16) {
        bail!("Hxq 加密数据块长度无效");
    }
    let cipher = || {
        cbc::Decryptor::<aes::Aes128>::new_from_slices(key, iv)
            .map_err(|_| anyhow::anyhow!("Hxq AES 参数无效"))
    };
    if let Ok(bytes) = cipher()?.decrypt_padded_vec_mut::<Pkcs7>(data) {
        return Ok(bytes);
    }
    let mut bytes = cipher()?
        .decrypt_padded_vec_mut::<NoPadding>(data)
        .map_err(|_| anyhow::anyhow!("Hxq AES 解密失败"))?;
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    Ok(bytes)
}
pub(super) fn decrypt_seed(encoded: &str, seed: &str) -> Result<String> {
    let derived = md5_hex(&format!("{seed}{}", constants::DATA_SALT));
    let bytes = decrypt(
        &decode(encoded)?,
        &derived.as_bytes()[..16],
        &derived.as_bytes()[16..],
    )?;
    String::from_utf8(bytes).context("Hxq 解密文本不是 UTF-8")
}
pub(super) fn decrypt_response(value: Value, identity: &Identity) -> Result<Value> {
    let Some(data) = value
        .get("data")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Ok(value);
    };
    let key = value.get("key").and_then(Value::as_str).unwrap_or("");
    let ts = value
        .get("ts")
        .map(|v| match v {
            Value::String(s) => s.clone(),
            Value::Number(_) => v.to_string(),
            _ => String::new(),
        })
        .unwrap_or_default();
    let seed = if !key.is_empty() {
        key.to_owned()
    } else if !ts.is_empty() {
        md5_hex(&format!("{}{ts}", identity.uid))
    } else {
        bail!("Hxq 加密响应缺少 key 或 ts")
    };
    let plaintext = decrypt_seed(data, &seed)?;
    let clean: String = plaintext
        .chars()
        .filter(|c| !matches!(*c,'\u{0}'..='\u{1f}'|'\u{7f}'..='\u{9f}'))
        .collect();
    let result: Value = serde_json::from_str(&clean).context("Hxq 解密响应不是 JSON")?;
    if !result.is_object() {
        bail!("Hxq 解密响应必须为对象");
    }
    Ok(result)
}
pub(super) fn resolver_parameters(
    identity: &Identity,
    pid: &str,
    scid: &str,
    sq: &str,
) -> Result<Vec<(String, String)>> {
    let t = (now_millis()? / 1000).to_string();
    let uuid = random(32);
    let all = [
        ("t", t.as_str()),
        ("dt", "android"),
        ("version", constants::VERSION),
        ("uuid", uuid.as_str()),
        ("udid", identity.hash.as_str()),
        ("pid", pid),
        ("scid", scid),
        ("re", "1"),
        ("sq", sq),
    ];
    let canonical = all
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");
    let decoded: BTreeMap<String, String> = url::form_urlencoded::parse(canonical.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let mut plaintext = String::new();
    for (k, v) in decoded.iter().rev().filter(|(k, _)| k.as_str() != "sign") {
        plaintext.push_str(&format!("&{k}={v}"));
    }
    plaintext.push('&');
    plaintext.push_str(constants::SIGN_SALT);
    let mut wire = all
        .into_iter()
        .filter(|(k, _)| *k != "udid")
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect::<Vec<_>>();
    wire.push(("sign".to_owned(), md5_hex(&plaintext)));
    Ok(wire)
}
