// Local ticket preprocessing from Gulu.playerContent(), DEX method offset 1072888,
// instructions 0x0009a..0x00197 in artifact SHA-256:
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
use anyhow::{Result, bail};
use std::borrow::Cow;

const MAX_TICKET_BYTES: usize = 128 * 1024;

/// Apply the installed ticket transformation exactly once before resolution.
pub(super) fn normalize(id: &str) -> Result<Cow<'_, str>> {
    if id.len() > MAX_TICKET_BYTES || id.chars().any(char::is_control) {
        bail!("Gulu 播放标识超过预算或包含控制字符");
    }
    if !(id.starts_with("CO4K_") || id.starts_with("rose_"))
        || !id.contains('+')
        || id.contains("%2B")
    {
        return Ok(Cow::Borrowed(id));
    }

    let mut encoded = String::with_capacity(id.len());
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in id.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'*' | b'_' => {
                encoded.push(char::from(byte));
            }
            // rfM.d("65") is a space; Java URLEncoder maps it back to '+'.
            b'+' | b' ' => encoded.push('+'),
            _ => {
                encoded.push('%');
                encoded.push(char::from(HEX[usize::from(byte >> 4)]));
                encoded.push(char::from(HEX[usize::from(byte & 15)]));
            }
        }
    }
    for (escaped, literal) in [("%3A", ":"), ("%2C", ","), ("%5F", "_"), ("%2D", "-")] {
        encoded = encoded.replace(escaped, literal);
    }
    Ok(Cow::Owned(encoded))
}

#[cfg(test)]
#[path = "gulu_ticket_tests.rs"]
mod tests;
