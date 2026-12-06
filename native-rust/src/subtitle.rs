use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_SUBTITLE_BYTES: usize = 4 * 1024 * 1024;
const PREFIX: &str = "data:text/vtt;base64,";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitleTrack {
    pub url: String,
    pub kind: String,
    pub label: String,
}

impl SubtitleTrack {
    pub fn from_text(input: &str, format: &str, label: &str) -> Result<Self> {
        check_text(input)?;
        let normalized = input
            .trim_start_matches('\u{feff}')
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        let output = match format
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase()
            .as_str()
        {
            "vtt" | "webvtt" | "text/vtt" | "/vtt/utf-8" => normalize_cues(&normalized, false)?,
            "srt" | "subrip" | "application/x-subrip" | "/srt/utf-8" => {
                normalize_cues(&normalized, true)?
            }
            "ass" | "ssa" | "text/x-ssa" | "text/x-ass" | "application/x-ass"
            | "application/x-ssa" | "/ass/utf-8" | "/ssa/utf-8" => normalize_ass(&normalized)?,
            _ => bail!("字幕格式不受支持"),
        };
        let track = Self {
            url: format!(
                "{PREFIX}{}",
                base64::engine::general_purpose::STANDARD.encode(output.as_bytes())
            ),
            kind: "vtt".into(),
            label: label.into(),
        };
        track.validate()?;
        Ok(track)
    }

    pub fn from_spider(payload: &Value) -> Result<Option<Self>> {
        let Some(address) = payload.get("subt").filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        let address = address.as_str().context("Spider 字幕地址格式无效")?;
        if address.is_empty() {
            return Ok(None);
        }
        let format = payload.get("subf").and_then(Value::as_str).unwrap_or("");
        ensure!(
            matches!(format, "" | "/vtt/utf-8" | "vtt"),
            "Spider 字幕格式尚未转换为 WebVTT"
        );
        let track = Self {
            url: address.into(),
            kind: "vtt".into(),
            label: "字幕".into(),
        };
        track.validate()?;
        Ok(Some(track))
    }

    pub fn from_result(payload: &Value) -> Result<Option<Self>> {
        let Some(value) = payload.get("subtitle").filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        let track: Self = serde_json::from_value(value.clone()).context("字幕播放计划格式无效")?;
        track.validate()?;
        Ok(Some(track))
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.kind == "vtt"
                && self.label.len() <= 128
                && !self.label.chars().any(char::is_control),
            "字幕类型或标签无效"
        );
        let encoded = self
            .url
            .strip_prefix(PREFIX)
            .context("字幕必须由 Rust 转换为本地 WebVTT 数据")?;
        ensure!(
            encoded.len() <= MAX_SUBTITLE_BYTES.div_ceil(3) * 4,
            "字幕超过 4MiB 上限"
        );
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .context("字幕 Base64 无效")?;
        ensure!(bytes.len() <= MAX_SUBTITLE_BYTES, "字幕超过 4MiB 上限");
        let content = std::str::from_utf8(&bytes)
            .context("字幕不是 UTF-8 文本")?
            .trim_start_matches('\u{feff}');
        check_text(content)?;
        normalize_cues(&content.replace("\r\n", "\n").replace('\r', "\n"), false)?;
        Ok(())
    }
}

fn check_text(input: &str) -> Result<()> {
    ensure!(input.len() <= MAX_SUBTITLE_BYTES, "字幕超过 4MiB 上限");
    ensure!(
        !input
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t')),
        "字幕含无效控制字符"
    );
    Ok(())
}

fn push(out: &mut String, value: &str) -> Result<()> {
    ensure!(
        out.len().saturating_add(value.len()) <= MAX_SUBTITLE_BYTES,
        "字幕规范化超过 4MiB 上限"
    );
    out.push_str(value);
    Ok(())
}

fn timestamp(value: &str, ass: bool, srt: bool) -> Result<u64> {
    let parts = value.splitn(4, ':').collect::<Vec<_>>();
    ensure!(
        parts.len() == 3 || (!ass && !srt && parts.len() == 2),
        "字幕时间戳无效"
    );
    let (hours, minutes, seconds) = if parts.len() == 3 {
        ensure!(
            parts[0].len() >= if ass { 1 } else { 2 },
            "字幕小时格式无效"
        );
        (parts[0], parts[1], parts[2])
    } else {
        ("00", parts[0], parts[1])
    };
    let (seconds, fraction) = seconds
        .split_once(if srt && seconds.contains(',') {
            ','
        } else {
            '.'
        })
        .context("字幕毫秒格式无效")?;
    ensure!(
        minutes.len() == 2 && seconds.len() == 2 && fraction.len() == if ass { 2 } else { 3 },
        "字幕时间戳精度无效"
    );
    ensure!(
        [hours, minutes, seconds, fraction]
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|c| c.is_ascii_digit())),
        "字幕时间戳必须为数字"
    );
    let number = |part: &str| part.parse::<u64>().context("字幕时间戳溢出");
    let (h, m, s, f) = (
        number(hours)?,
        number(minutes)?,
        number(seconds)?,
        number(fraction)?,
    );
    ensure!(m < 60 && s < 60, "字幕分秒超出范围");
    h.checked_mul(3_600_000)
        .and_then(|v| v.checked_add(m * 60_000 + s * 1000 + f * if ass { 10 } else { 1 }))
        .context("字幕时间戳溢出")
}

fn stamp(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

fn cue(out: &mut String, index: &mut usize, start: u64, end: u64, text: &str) -> Result<()> {
    ensure!(start < end, "字幕结束时间必须晚于开始时间");
    let caption = safe_caption(text)?;
    ensure!(!caption.trim().is_empty(), "字幕 cue 没有文本");
    *index += 1;
    push(
        out,
        &format!("{}\n{} --> {}\n", index, stamp(start), stamp(end)),
    )?;
    push(out, &caption)?;
    push(out, "\n\n")
}

fn normalize_cues(input: &str, srt: bool) -> Result<String> {
    let body = if srt {
        input
    } else {
        let (header, tail) = input.split_once('\n').unwrap_or((input, ""));
        let suffix = header
            .strip_prefix("WEBVTT")
            .context("字幕缺少 WEBVTT 标识")?;
        ensure!(
            suffix.is_empty() || suffix.starts_with([' ', '\t']),
            "字幕 WEBVTT 标识无效"
        );
        ensure!(!header.contains(['<', '>']), "字幕头含无效标记");
        ensure!(
            tail.is_empty() || tail.starts_with('\n'),
            "字幕头后缺少空行"
        );
        tail
    };
    let mut output = String::from("WEBVTT\n\n");
    let mut index = 0;
    for block in body
        .split("\n\n")
        .map(|s| s.trim_matches('\n'))
        .filter(|s| !s.is_empty())
    {
        let mut lines = block.lines();
        let first = lines.next().context("字幕 cue 为空")?;
        if !srt && (first == "NOTE" || first.starts_with("NOTE ") || first.starts_with("NOTE\t")) {
            continue;
        }
        ensure!(
            !matches!(first, "STYLE" | "REGION"),
            "字幕不支持外部样式或区域块"
        );
        let timing = if first.contains("-->") {
            first
        } else {
            ensure!(
                !first.contains(['<', '>'])
                    && (!srt || first.trim().bytes().all(|c| c.is_ascii_digit())),
                "字幕 cue 标识无效"
            );
            lines.next().context("字幕 cue 缺少时间行")?
        };
        let (start, end) = timing.split_once("-->").context("字幕 cue 时间行无效")?;
        let mut end = end.split_whitespace();
        let end_stamp = end.next().context("字幕 cue 缺少结束时间")?;
        for setting in end {
            validate_setting(setting)?;
        }
        let start = timestamp(start.trim(), false, srt)?;
        let end = timestamp(end_stamp, false, srt)?;
        cue(
            &mut output,
            &mut index,
            start,
            end,
            &lines.collect::<Vec<_>>().join("\n"),
        )?;
    }
    ensure!(!srt || index > 0, "字幕没有有效 cue");
    if index > 0 {
        output.pop();
    }
    Ok(output)
}

fn percentage(value: &str) -> bool {
    value.strip_suffix('%').is_some_and(|number| {
        !number.is_empty()
            && number.bytes().all(|c| c.is_ascii_digit() || c == b'.')
            && number
                .parse::<f64>()
                .is_ok_and(|n| (0.0..=100.0).contains(&n))
    })
}

fn validate_setting(setting: &str) -> Result<()> {
    let (key, value) = setting.split_once(':').context("字幕 cue 设置无效")?;
    let valid = match key {
        "align" => matches!(value, "start" | "center" | "end" | "left" | "right"),
        "vertical" => matches!(value, "rl" | "lr"),
        "size" => percentage(value),
        "line" | "position" => {
            let (number, align) = value.split_once(',').unwrap_or((value, ""));
            let number_ok = percentage(number)
                || (key == "line" && (number == "auto" || number.parse::<i64>().is_ok()));
            number_ok
                && matches!(
                    align,
                    "" | "start" | "center" | "end" | "line-left" | "line-right" | "auto"
                )
        }
        _ => false,
    };
    ensure!(valid, "字幕 cue 设置无效");
    Ok(())
}

fn safe_caption(input: &str) -> Result<String> {
    ensure!(!input.contains("-->"), "字幕文本含有结构标记");
    let mut output = String::new();
    let mut rest = input;
    while !rest.is_empty() {
        if let Some(tail) = rest.strip_prefix('<') {
            let close = tail.find('>').context("字幕文本标记未闭合")?;
            let tag = &tail[..close];
            let lower = tag.to_ascii_lowercase();
            let basic = matches!(
                lower.as_str(),
                "b" | "/b"
                    | "i"
                    | "/i"
                    | "u"
                    | "/u"
                    | "ruby"
                    | "/ruby"
                    | "rt"
                    | "/rt"
                    | "c"
                    | "/c"
                    | "/v"
                    | "/lang"
                    | "/font"
            );
            let class = lower.strip_prefix("c.").is_some_and(|value| {
                !value.is_empty()
                    && value
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
            });
            let annotation = ["v ", "lang "]
                .iter()
                .find_map(|prefix| lower.strip_prefix(prefix))
                .is_some_and(|value| {
                    !value.is_empty() && !value.contains(['<', '>', '&', '=', '\"', '\''])
                });
            let font = lower.strip_prefix("font color=").is_some_and(|value| {
                let value = value.trim_matches(['\"', '\'']);
                !value.is_empty()
                    && (value.strip_prefix('#').is_some_and(|v| {
                        matches!(v.len(), 3 | 6 | 8) && v.bytes().all(|c| c.is_ascii_hexdigit())
                    }) || value.bytes().all(|c| c.is_ascii_alphabetic()))
            });
            let inline_timestamp = timestamp(tag, false, false).is_ok();
            ensure!(
                basic || class || annotation || font || inline_timestamp,
                "字幕文本含不受支持或危险的标记"
            );
            rest = &tail[close + 1..];
        } else if rest.starts_with('&') {
            let entity = rest
                .as_bytes()
                .iter()
                .take(17)
                .position(|c| *c == b';')
                .map(|end| &rest[..=end]);
            if let Some(entity) = entity
                .filter(|s| matches!(*s, "&amp;" | "&lt;" | "&gt;" | "&nbsp;" | "&lrm;" | "&rlm;"))
            {
                push(&mut output, entity)?;
                rest = &rest[entity.len()..];
            } else if let Some(numeric) = entity
                .and_then(|s| s.strip_prefix("&#"))
                .and_then(|s| s.strip_suffix(';'))
            {
                let value = if let Some(hex) = numeric
                    .strip_prefix('x')
                    .or_else(|| numeric.strip_prefix('X'))
                {
                    u32::from_str_radix(hex, 16).ok()
                } else {
                    numeric.parse::<u32>().ok()
                }
                .and_then(char::from_u32)
                .context("字幕字符实体无效")?;
                ensure!(!value.is_control(), "字幕字符实体含有控制字符");
                let mut buffer = [0; 4];
                let escaped = match value {
                    '<' => "&lt;",
                    '>' => "&gt;",
                    '&' => "&amp;",
                    _ => value.encode_utf8(&mut buffer),
                };
                push(&mut output, escaped)?;
                rest = &rest[entity.context("字幕字符实体无效")?.len()..];
            } else {
                push(&mut output, "&amp;")?;
                rest = &rest[1..];
            }
        } else {
            let next = rest.find(['<', '&', '>']).unwrap_or(rest.len());
            if next == 0 {
                push(&mut output, "&gt;")?;
                rest = &rest[1..];
            } else {
                push(&mut output, &rest[..next])?;
                rest = &rest[next..];
            }
        }
    }
    Ok(output)
}

fn ass_text(input: &str) -> Result<String> {
    let mut output = String::new();
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '{' && chars.peek() == Some(&'\\') {
            let mut closed = false;
            let mut override_tag = String::new();
            for next in chars.by_ref() {
                if next == '}' {
                    closed = true;
                    break;
                }
                override_tag.push(next);
            }
            ensure!(closed, "ASS 字幕样式标记未闭合");
            for tag in override_tag.split('\\') {
                if let Some(value) = tag
                    .strip_prefix('p')
                    .filter(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()))
                {
                    ensure!(value.bytes().all(|c| c == b'0'), "ASS 字幕不支持绘图内容");
                }
            }
        } else if ch == '\\' {
            match chars.peek() {
                Some('N' | 'n') => {
                    chars.next();
                    push(&mut output, "\n")?;
                }
                Some('h') => {
                    chars.next();
                    push(&mut output, "&nbsp;")?;
                }
                Some('\\') => {
                    chars.next();
                    push(&mut output, "\\")?;
                }
                _ => push(&mut output, "\\")?,
            }
        } else {
            push(&mut output, ch.encode_utf8(&mut [0; 4]))?;
        }
    }
    ensure!(!output.trim().is_empty(), "ASS 字幕没有文本");
    let mut text = String::new();
    for (index, line) in output.lines().enumerate() {
        if index > 0 {
            push(&mut text, "\n")?;
        }
        push(
            &mut text,
            if line.trim().is_empty() {
                "&nbsp;"
            } else {
                line
            },
        )?;
    }
    Ok(text)
}

fn normalize_ass(input: &str) -> Result<String> {
    let mut events = false;
    let mut fields = [
        "layer", "start", "end", "style", "name", "marginl", "marginr", "marginv", "effect", "text",
    ]
    .map(str::to_owned)
    .to_vec();
    let mut output = String::from("WEBVTT\n\n");
    let mut index = 0;
    for line in input
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with(';'))
    {
        if line.starts_with('[') && line.ends_with(']') {
            events = line.eq_ignore_ascii_case("[Events]");
            continue;
        }
        if !events {
            continue;
        }
        let Some((kind, data)) = line.split_once(':') else {
            continue;
        };
        if kind.eq_ignore_ascii_case("Format") {
            fields = data
                .splitn(33, ',')
                .map(|s| s.trim().to_ascii_lowercase())
                .collect();
            ensure!((3..=32).contains(&fields.len()), "ASS 字幕字段数量无效");
            let unique = fields.iter().collect::<std::collections::HashSet<_>>();
            ensure!(
                unique.len() == fields.len()
                    && ["start", "end", "text"]
                        .iter()
                        .all(|name| fields.iter().any(|f| f == name)),
                "ASS 字幕字段定义无效"
            );
        } else if kind.eq_ignore_ascii_case("Dialogue") {
            let text_at = fields
                .iter()
                .position(|s| s == "text")
                .context("ASS 字幕缺少文本字段")?;
            // Split the trailing fields from the right because dialogue text may contain commas.
            let mut left = data.splitn(text_at + 1, ',').collect::<Vec<_>>();
            ensure!(left.len() == text_at + 1, "ASS 字幕事件字段不足");
            let rest = left.pop().context("ASS 字幕缺少文本")?;
            let trailing = fields.len() - text_at - 1;
            let mut right = rest.rsplitn(trailing + 1, ',').collect::<Vec<_>>();
            ensure!(right.len() == trailing + 1, "ASS 字幕事件字段不足");
            right.reverse();
            left.extend(right);
            let start_at = fields
                .iter()
                .position(|s| s == "start")
                .context("ASS 字幕缺少开始时间")?;
            let end_at = fields
                .iter()
                .position(|s| s == "end")
                .context("ASS 字幕缺少结束时间")?;
            let start = timestamp(left[start_at].trim(), true, false)?;
            let end = timestamp(left[end_at].trim(), true, false)?;
            cue(
                &mut output,
                &mut index,
                start,
                end,
                &ass_text(left[text_at])?,
            )?;
        }
    }
    ensure!(index > 0, "ASS 字幕没有有效事件");
    output.pop();
    Ok(output)
}
