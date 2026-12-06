use super::*;
use aes::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use scraper::Html;
use std::{io::Read, sync::LazyLock};

const SUBTITLE_PACKET_LIMIT: usize = 2 * 1024 * 1024;
const SUBTITLE_TEXT_LIMIT: usize = 4 * 1024 * 1024;

pub(super) async fn load(
    address: Url,
    headers: &Value,
    request: &mut Request<'_>,
) -> Result<String> {
    let (packet, _) = request
        .send_bytes(
            address,
            headers,
            reqwest::Method::GET,
            None,
            SUBTITLE_PACKET_LIMIT,
        )
        .await?;
    if packet.len() <= 16 {
        bail!("字幕缺少加密内容");
    }
    let key = &packet[..16];
    let compressed = cbc::Decryptor::<aes::Aes128>::new_from_slices(key, key)
        .expect("packet prefix supplies a 16-byte key and IV")
        .decrypt_padded_vec_mut::<Pkcs7>(&packet[16..])
        .map_err(|_| anyhow::anyhow!("字幕 AES 解密或填充校验失败"))?;
    let mut gzip = flate2::read::GzDecoder::new(compressed.as_slice());
    let mut plain = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        if request.cancel.is_cancelled() {
            bail!("请求已取消");
        }
        let read = gzip.read(&mut buffer).context("字幕 gzip 无效")?;
        if read == 0 {
            break;
        }
        if plain.len().saturating_add(read) > SUBTITLE_TEXT_LIMIT {
            bail!("字幕解压超过 4MB 上限");
        }
        plain.extend_from_slice(&buffer[..read]);
    }
    let text = std::str::from_utf8(&plain).context("字幕不是合法 UTF-8")?;
    let vtt = normalize_vtt(text)?;
    Ok(format!(
        "data:text/vtt;base64,{}",
        STANDARD.encode(vtt.as_bytes())
    ))
}
fn normalize_vtt(input: &str) -> Result<String> {
    static TIMING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(\d{2,}:\d{2}:\d{2}\.\d{3}|\d{2}:\d{2}\.\d{3})[ \t]+-->[ \t]+(\d{2,}:\d{2}:\d{2}\.\d{3}|\d{2}:\d{2}\.\d{3})(?:[ \t].*)?$").expect("constant VTT timing pattern")
    });
    fn stamp(value: &str) -> Result<(String, u64)> {
        let value = if value.matches(':').count() == 1 {
            format!("00:{value}")
        } else {
            value.to_owned()
        };
        let parts = value
            .split([':', '.'])
            .map(str::parse::<u64>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if parts.len() != 4 || parts[1] >= 60 || parts[2] >= 60 {
            bail!("字幕时间戳无效");
        }
        let millis = parts[0]
            .checked_mul(3_600_000)
            .and_then(|v| v.checked_add(parts[1] * 60_000 + parts[2] * 1000 + parts[3]))
            .context("字幕时间戳溢出")?;
        Ok((value, millis))
    }
    let input = input
        .trim_start_matches('﻿')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if !input.lines().next().is_some_and(|line| {
        line == "WEBVTT" || line.starts_with("WEBVTT ") || line.starts_with("WEBVTT\t")
    }) {
        bail!("字幕缺少 WEBVTT 标记");
    }
    let mut out = String::from("WEBVTT\n\n");
    let mut cues = 0;
    for block in input.split("\n\n").skip(1) {
        let lines = block.lines().collect::<Vec<_>>();
        if lines.is_empty() || lines[0].starts_with("NOTE") {
            continue;
        }
        let index = if lines[0].contains("-->") { 0 } else { 1 };
        let timing = lines
            .get(index)
            .and_then(|line| TIMING.captures(line))
            .context("字幕 cue 时间行无效")?;
        let (start, start_ms) = stamp(&timing[1])?;
        let (end, end_ms) = stamp(&timing[2])?;
        if start_ms >= end_ms {
            bail!("字幕结束时间必须晚于开始时间");
        }
        let caption = lines
            .iter()
            .skip(index + 1)
            .map(|line| {
                Html::parse_fragment(line)
                    .root_element()
                    .text()
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        if caption.trim().is_empty() {
            bail!("字幕 cue 没有文本");
        }
        cues += 1;
        out.push_str(&format!("{cues}\n{start} --> {end}\n{caption}\n\n"));
        if out.len() > SUBTITLE_TEXT_LIMIT {
            bail!("字幕规范化超过 4MB 上限");
        }
    }
    if cues == 0 {
        bail!("字幕没有有效 cue");
    }
    Ok(format!("{}\n", out.trim_end()))
}
