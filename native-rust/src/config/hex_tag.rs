use aes::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
use anyhow::{Context, Result, bail};

/// FongMi's embedded-key format, not an external decryption API.
/// https://github.com/FongMi/TV/blob/e296b5905ddb2ba34914f55c205b8cfb92279bc6/catvod/src/main/java/com/github/catvod/utils/Decoder.java
/// AES/CBC/PKCS5Padding there is PKCS#7 padding for AES's 16-byte block.
pub(super) fn decrypt(input: &str) -> Result<String> {
    let compact: Vec<u8> = input
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    if !compact.len().is_multiple_of(2) {
        bail!("2423 配置的十六进制长度必须为偶数");
    }
    let bytes: Vec<u8> = compact
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            Ok(
                (nibble(pair[0]).context("2423 配置含非法十六进制字符")? << 4)
                    | nibble(pair[1]).context("2423 配置含非法十六进制字符")?,
            )
        })
        .collect::<Result<_>>()?;
    if !bytes.starts_with(b"$#") {
        bail!("2423 配置缺少密钥起始标记");
    }
    let marker = bytes
        .windows(2)
        .position(|pair| pair == b"#$")
        .context("2423 配置缺少内嵌密钥结束标记；不会发送到远端解密")?;
    let key = std::str::from_utf8(&bytes[2..marker]).context("2423 配置的内嵌密钥不是 UTF-8")?;
    let key = padded_parameter(key)?;
    let payload_start = marker + 2;
    let iv_start = bytes
        .len()
        .checked_sub(13)
        .filter(|end| *end > payload_start)
        .context("2423 配置缺少密文或 13 字节 IV")?;
    let iv = std::str::from_utf8(&bytes[iv_start..]).context("2423 配置的 IV 不是 UTF-8")?;
    let iv = padded_parameter(iv)?;
    if iv.len() != 16 {
        bail!("2423 配置的 IV 填充后必须为 16 字节");
    }
    let mut ciphertext = bytes[payload_start..iv_start].to_vec();
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        bail!("2423 配置的 AES-CBC 密文必须按 16 字节分组");
    }
    let plaintext = match key.len() {
        16 => cbc::Decryptor::<aes::Aes128>::new_from_slices(&key, &iv)
            .expect("validated AES key and IV sizes")
            .decrypt_padded_mut::<Pkcs7>(&mut ciphertext),
        24 => cbc::Decryptor::<aes::Aes192>::new_from_slices(&key, &iv)
            .expect("validated AES key and IV sizes")
            .decrypt_padded_mut::<Pkcs7>(&mut ciphertext),
        32 => cbc::Decryptor::<aes::Aes256>::new_from_slices(&key, &iv)
            .expect("validated AES key and IV sizes")
            .decrypt_padded_mut::<Pkcs7>(&mut ciphertext),
        _ => bail!("2423 配置的内嵌密钥填充后不是有效的 AES 密钥长度"),
    }
    .map_err(|_| anyhow::anyhow!("2423 配置 AES-CBC 解密失败：密文、密钥或 PKCS#7 填充无效"))?;
    String::from_utf8(plaintext.to_vec()).context("2423 配置解密结果不是 UTF-8")
}

fn padded_parameter(input: &str) -> Result<Vec<u8>> {
    let mut normalized = input.to_lowercase();
    let length = normalized.encode_utf16().count();
    if length > 16 {
        bail!("2423 配置的密钥或 IV 超过 16 个字符");
    }
    normalized.extend(std::iter::repeat_n('0', 16 - length));
    Ok(normalized.into_bytes())
}

fn nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
