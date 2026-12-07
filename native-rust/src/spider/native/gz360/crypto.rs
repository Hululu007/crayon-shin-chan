use super::data;
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use anyhow::{Context, Result, bail};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use rand::{Rng, distributions::Alphanumeric, rngs::OsRng};
use rsa::{
    Pkcs1v15Encrypt, RsaPrivateKey, RsaPublicKey,
    pkcs8::{DecodePrivateKey, DecodePublicKey},
};
use serde_json::{Value, json};

pub(super) const MAX_DECODED: usize = 4 * 1024 * 1024;
pub(super) fn request_public() -> Result<RsaPublicKey> {
    RsaPublicKey::from_public_key_der(&decode64(data::REQUEST_PUBLIC_DER, 1024)?)
        .context("Gz360 内置请求公钥无效")
}
pub(super) fn response_private() -> Result<RsaPrivateKey> {
    RsaPrivateKey::from_pkcs8_der(&decode64(data::RESPONSE_PRIVATE_DER, 2048)?)
        .context("Gz360 内置响应私钥无效")
}
pub(super) fn decode64(raw: &str, limit: usize) -> Result<Vec<u8>> {
    if raw.len() > limit.saturating_mul(2).saturating_add(1024) {
        bail!("Gz360 Base64 超过大小预算");
    }
    let compact = raw
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect::<Vec<_>>();
    let decoded = STANDARD
        .decode(&compact)
        .or_else(|_| STANDARD_NO_PAD.decode(&compact))
        .context("Gz360 Base64 编码无效")?;
    if decoded.len() > limit {
        bail!("Gz360 Base64 解码超过大小预算");
    }
    Ok(decoded)
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}
pub(super) fn unhex(raw: &str) -> Result<Vec<u8>> {
    if raw.len() > MAX_DECODED * 2 + 32 {
        bail!("Gz360 密文超过大小预算");
    }
    if raw.is_empty() || !raw.len().is_multiple_of(2) || !raw.bytes().all(|b| b.is_ascii_hexdigit())
    {
        bail!("Gz360 十六进制密文无效");
    }
    raw.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            u8::from_str_radix(std::str::from_utf8(pair).expect("ASCII hex"), 16)
                .context("Gz360 密文无效")
        })
        .collect()
}
pub(super) fn encrypt(key: &[u8], iv: &[u8], bytes: &[u8]) -> Result<Vec<u8>> {
    if bytes.len() > MAX_DECODED {
        bail!("Gz360 请求超过大小预算");
    }
    Ok(cbc::Encryptor::<aes::Aes128>::new_from_slices(key, iv)
        .map_err(|_| anyhow::anyhow!("Gz360 请求 AES 参数无效"))?
        .encrypt_padded_vec_mut::<Pkcs7>(bytes))
}
fn decrypt(key: &[u8], iv: &[u8], bytes: &[u8]) -> Result<Vec<u8>> {
    macro_rules! aes {
        ($cipher:ty) => {
            cbc::Decryptor::<$cipher>::new_from_slices(key, iv)
                .map_err(|_| anyhow::anyhow!("Gz360 响应 AES 参数无效"))?
                .decrypt_padded_vec_mut::<Pkcs7>(bytes)
                .map_err(|_| anyhow::anyhow!("Gz360 响应 AES 解密失败"))?
        };
    }
    let plain = match key.len() {
        16 => aes!(aes::Aes128),
        24 => aes!(aes::Aes192),
        32 => aes!(aes::Aes256),
        _ => bail!("Gz360 响应 AES 密钥长度无效"),
    };
    if plain.len() > MAX_DECODED {
        bail!("Gz360 解密超过大小预算");
    }
    Ok(plain)
}
pub(super) fn response(value: &Value, key: &RsaPrivateKey) -> Result<Value> {
    let envelope = value["data"]
        .as_object()
        .context("Gz360 响应缺少加密 data 对象")?;
    let keys = decode64(
        envelope
            .get("keys")
            .and_then(Value::as_str)
            .context("Gz360 响应缺少 keys")?,
        1024,
    )?;
    let keys = key
        .decrypt(Pkcs1v15Encrypt, &keys)
        .map_err(|_| anyhow::anyhow!("Gz360 响应 RSA 解密失败"))?;
    let keys: Value = serde_json::from_slice(&keys).context("Gz360 响应 AES 参数不是 JSON")?;
    let key = keys["key"].as_str().context("Gz360 响应缺少 AES key")?;
    let iv = keys["iv"].as_str().context("Gz360 响应缺少 AES iv")?;
    let raw = envelope
        .get("response_key")
        .and_then(Value::as_str)
        .context("Gz360 响应缺少 response_key")?;
    let plain = decrypt(key.as_bytes(), iv.as_bytes(), &unhex(raw)?)?;
    let value: Value = serde_json::from_slice(&plain).context("Gz360 解密内容不是 JSON")?;
    if !value.is_object() {
        bail!("Gz360 解密内容必须是对象");
    }
    Ok(value)
}
pub(super) fn form(
    params: &Value,
    token: &str,
    seconds: u64,
    key: &RsaPublicKey,
) -> Result<Vec<(String, String)>> {
    let random = || {
        OsRng
            .sample_iter(&Alphanumeric)
            .take(16)
            .map(char::from)
            .collect::<String>()
    };
    let aes_key = random();
    let iv = random();
    let request_key = hex(&encrypt(
        aes_key.as_bytes(),
        iv.as_bytes(),
        params.to_string().as_bytes(),
    )?);
    let keys = json!({"key":aes_key,"iv":iv}).to_string();
    let keys = STANDARD.encode(
        key.encrypt(&mut OsRng, Pkcs1v15Encrypt, keys.as_bytes())
            .map_err(|_| anyhow::anyhow!("Gz360 请求 RSA 加密失败"))?,
    );
    let mut fields = vec![
        ("token_id".into(), "".into()),
        ("token".into(), token.into()),
        ("phone_type".into(), "1".into()),
        ("request_key".into(), request_key),
        ("app_id".into(), "1".into()),
        ("time".into(), seconds.to_string()),
        ("keys".into(), keys),
    ];
    let canonical = fields
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(",");
    fields.push((
        "signature".into(),
        format!(
            "{:X}",
            md5::compute(format!("{canonical}{}", data::SIGN_SALT))
        ),
    ));
    // The desktop uses one explicit protocol identity instead of reading hardware identifiers.
    fields.push(("phone_model".into(), "crayon-desktop".into()));
    fields.push(("ad_version".into(), "1".into()));
    Ok(fields)
}
fn sha1(bytes: &[u8]) -> [u8; 20] {
    let mut data = bytes.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    data.push(128);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bits.to_be_bytes());
    let mut state = [
        0x67452301u32,
        0xEFCDAB89,
        0x98BADCFE,
        0x10325476,
        0xC3D2E1F0,
    ];
    for block in data.as_chunks::<64>().0 {
        let mut words = [0u32; 80];
        for (i, w) in block.as_chunks::<4>().0.iter().enumerate() {
            words[i] = u32::from_be_bytes(*w);
        }
        for i in 16..80 {
            words[i] = (words[i - 3] ^ words[i - 8] ^ words[i - 14] ^ words[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (i, w) in words.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*w);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut result = [0u8; 20];
    for (chunk, word) in result.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        chunk.copy_from_slice(&word.to_be_bytes());
    }
    result
}
fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    let hashed;
    if key.len() > 64 {
        hashed = sha1(key);
        return hmac_sha1(&hashed, data);
    }
    let mut inner = [0x36u8; 64];
    let mut outer = [0x5cu8; 64];
    for (i, b) in key.iter().enumerate() {
        inner[i] ^= b;
        outer[i] ^= b;
    }
    let mut value = inner.to_vec();
    value.extend_from_slice(data);
    let digest = sha1(&value);
    let mut value = outer.to_vec();
    value.extend_from_slice(&digest);
    sha1(&value)
}
fn java_hash(value: &str) -> u32 {
    value.encode_utf16().fold(0u32, |hash, c| {
        hash.wrapping_mul(31).wrapping_add(u32::from(c))
    })
}
pub(super) fn device_keys(seconds: u64, random: u32, uuid: &str) -> Value {
    let new_key = hex(&sha1(uuid.as_bytes()));
    let mut old = (seconds as u32).to_be_bytes().to_vec();
    old.extend_from_slice(&random.to_be_bytes());
    old.extend_from_slice(&[3, 0]);
    old.extend_from_slice(&java_hash("1a2b3c4d5e6f7g8h").to_be_bytes());
    let check = STANDARD.encode(hmac_sha1(data::HMAC_SALT, &old));
    old.extend_from_slice(&java_hash(&check).to_be_bytes());
    json!({"new_key":new_key,"old_key":STANDARD.encode(old)})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installed_sha1_hmac_and_java_hash_have_independent_known_vectors() {
        assert_eq!(
            hex(&sha1(b"abc")),
            "A9993E364706816ABA3E25717850C26C9CD0D89D"
        );
        assert_eq!(hex(&sha1(b"")), "DA39A3EE5E6B4B0D3255BFEF95601890AFD80709");
        assert_eq!(
            hex(&hmac_sha1(&[0x0b; 20], b"Hi There")),
            "B617318655057264E28BC0B6FB378C8EF146BE00"
        );
        assert_eq!(java_hash("hello"), 99_162_322);
    }
    #[test]
    fn request_encryption_signature_and_signed_parameters_roundtrip() {
        let private = response_private().unwrap();
        let public = RsaPublicKey::from(&private);
        let params = json!({"vod_id":"11","sig":"a%2Fb+keep==&opaque=$5#part"});
        let fields = form(&params, "fixture-token", 123, &public).unwrap();
        let canonical = fields[..7]
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            fields[7].1,
            format!(
                "{:X}",
                md5::compute(format!("{canonical}{}", data::SIGN_SALT))
            )
        );
        let keys = private
            .decrypt(Pkcs1v15Encrypt, &decode64(&fields[6].1, 1024).unwrap())
            .unwrap();
        let keys: Value = serde_json::from_slice(&keys).unwrap();
        let decoded = decrypt(
            keys["key"].as_str().unwrap().as_bytes(),
            keys["iv"].as_str().unwrap().as_bytes(),
            &unhex(&fields[3].1).unwrap(),
        )
        .unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&decoded).unwrap(), params);
        assert_eq!(fields[0], ("token_id".into(), "".into()));
    }
    #[test]
    fn device_payload_uses_big_endian_frame_and_standard_base64() {
        let keys = device_keys(0x01020304, 0x05060708, "abc");
        assert_eq!(keys["new_key"], "A9993E364706816ABA3E25717850C26C9CD0D89D");
        let old = decode64(keys["old_key"].as_str().unwrap(), 64).unwrap();
        assert_eq!(old.len(), 18);
        assert_eq!(&old[..10], &[1, 2, 3, 4, 5, 6, 7, 8, 3, 0]);
        assert_eq!(&old[10..14], &java_hash("1a2b3c4d5e6f7g8h").to_be_bytes());
    }
    #[test]
    fn invalid_hex_aes_and_base64_are_bounded() {
        for bad in ["GG", "A", ""] {
            assert!(unhex(bad).is_err());
        }
        assert!(unhex(&"0".repeat(MAX_DECODED * 2 + 34)).is_err());
        assert!(decode64(&"A".repeat(5000), 2).is_err());
        assert!(decrypt(b"invalid", b"bad", b"bad").is_err());
    }
}
