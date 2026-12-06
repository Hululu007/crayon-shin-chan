use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::HashSet;
use url::Url;

const MAX_BYTES: usize = 1024 * 1024;
const MAX_SEGMENTS: usize = 20_000;

fn destination(raw: &str) -> Result<Url> {
    ensure!(
        raw.len() <= 8192
            && raw.trim() == raw
            && !raw.chars().any(char::is_control)
            && !raw.contains('\\'),
        "原生 HLS 分片地址无效"
    );
    let url = Url::parse(raw).context("原生 HLS 分片必须为绝对 HTTP/HTTPS 地址")?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && !super::dash_manifest::is_internal(raw)
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "原生 HLS 分片地址不能含凭据、片段或内部清单引用"
    );
    Ok(url)
}

fn unsigned(raw: &str) -> Result<u64> {
    ensure!(
        !raw.is_empty() && raw.len() <= 20 && raw.bytes().all(|byte| byte.is_ascii_digit()),
        "原生 HLS 数值无效"
    );
    raw.parse().context("原生 HLS 数值超限")
}

fn duration(raw: &str) -> Result<f64> {
    let mut parts = raw.split('.');
    unsigned(parts.next().unwrap_or_default())?;
    if let Some(fraction) = parts.next() {
        ensure!(
            !fraction.is_empty()
                && fraction.len() <= 9
                && fraction.bytes().all(|byte| byte.is_ascii_digit()),
            "原生 HLS 时长无效"
        );
    }
    ensure!(parts.next().is_none(), "原生 HLS 时长无效");
    let value = raw.parse::<f64>().context("原生 HLS 时长无效")?;
    ensure!(
        value.is_finite() && value > 0.0 && value <= 86400.0,
        "原生 HLS 时长超限"
    );
    Ok(value)
}

pub(super) fn validate(playlist: &str) -> Result<Vec<String>> {
    ensure!(playlist.len() <= MAX_BYTES, "原生 HLS 清单超过 1MiB 上限");
    ensure!(
        !playlist
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r')),
        "原生 HLS 清单包含无效字符"
    );
    let mut lines = playlist.lines();
    ensure!(lines.next() == Some("#EXTM3U"), "原生 HLS 缺少 EXTM3U 标记");
    let mut target = None;
    let mut max_duration = 0.0_f64;
    let mut pending = false;
    let mut ended = false;
    let mut vod = false;
    let mut count = 0;
    let mut unique = HashSet::new();
    let mut destinations = Vec::new();
    for (index, line) in lines.enumerate() {
        ensure!(
            index < 2 * MAX_SEGMENTS + 32 && line.len() <= 8192,
            "原生 HLS 行数或行长度超限"
        );
        if line.is_empty() {
            continue;
        }
        ensure!(
            !ended && line.trim() == line,
            "原生 HLS 结束标记后有内容或包含多余空白"
        );
        if let Some(raw) = line.strip_prefix("#EXTINF:") {
            ensure!(!pending, "原生 HLS 分片缺少地址");
            let (raw, _) = raw.split_once(',').context("原生 HLS EXTINF 格式无效")?;
            max_duration = max_duration.max(duration(raw)?);
            pending = true;
        } else if let Some(raw) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            ensure!(
                target.is_none() && count == 0 && !pending,
                "原生 HLS TARGETDURATION 重复或顺序无效"
            );
            let value = unsigned(raw)?;
            ensure!(value > 0 && value <= 86400, "原生 HLS TARGETDURATION 超限");
            target = Some(value);
        } else if let Some(raw) = line.strip_prefix("#EXT-X-VERSION:") {
            ensure!(
                unsigned(raw)? > 0 && unsigned(raw)? <= 10 && count == 0,
                "原生 HLS 版本无效"
            );
        } else if let Some(raw) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            unsigned(raw)?;
            ensure!(count == 0, "原生 HLS MEDIA-SEQUENCE 顺序无效");
        } else if line == "#EXT-X-PLAYLIST-TYPE:VOD" {
            ensure!(!vod && count == 0, "原生 HLS VOD 标记重复或顺序无效");
            vod = true;
        } else if line == "#EXT-X-ENDLIST" {
            ensure!(!pending, "原生 HLS 最后一个分片缺少地址");
            ended = true;
        } else if line == "#EXT-X-DISCONTINUITY" {
            ensure!(!pending, "原生 HLS DISCONTINUITY 顺序无效");
        } else if line.starts_with('#') {
            bail!("原生 HLS 分片列表包含未支持的指令");
        } else {
            ensure!(
                pending && target.is_some(),
                "原生 HLS 分片缺少时长或 TARGETDURATION"
            );
            let url = destination(line)?;
            count += 1;
            ensure!(count <= MAX_SEGMENTS, "原生 HLS 分片数量超过预算");
            if unique.insert(url.to_string()) {
                destinations.push(url.to_string());
            }
            pending = false;
        }
    }
    ensure!(
        ended && vod && count > 0 && !pending,
        "原生 HLS 仅接受完整的非空 VOD 分片列表"
    );
    ensure!(
        max_duration.round() <= target.unwrap_or(0) as f64,
        "原生 HLS 分片时长超过 TARGETDURATION"
    );
    Ok(destinations)
}

pub(super) fn public_headers(input: &Value) -> Result<Value> {
    if input.is_null() {
        return Ok(json!({}));
    }
    let mut other = input
        .as_object()
        .context("原生 HLS 请求头必须为对象")?
        .clone();
    let accept_keys = other
        .keys()
        .filter(|key| key.eq_ignore_ascii_case("accept"))
        .cloned()
        .collect::<Vec<_>>();
    ensure!(accept_keys.len() <= 1, "原生 HLS Accept 请求头重复");
    let accept = accept_keys.first().and_then(|key| other.remove(key));
    let mut headers = super::dash_manifest::public_headers(&Value::Object(other))?;
    if let Some(value) = accept {
        let value = value.as_str().context("原生 HLS Accept 请求头必须为文本")?;
        ensure!(
            value.len() <= 4096 && !value.chars().any(char::is_control),
            "原生 HLS Accept 请求头无效"
        );
        headers["Accept"] = json!(value);
    }
    crate::http::header_map(&headers)?;
    Ok(headers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playlist(segments: &str) -> String {
        format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:600\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n{segments}#EXT-X-ENDLIST\n"
        )
    }

    #[test]
    fn vod_list_keeps_order_and_opaque_queries_while_deduplicating_grants() {
        let first = "https://media.invalid/one.mp4?sig=a%2Fb%2Bz&blank=";
        let second = "https://other.invalid/two.mp4";
        let input = playlist(&format!(
            "#EXTINF:600,one\n{first}\n#EXTINF:599.999,two\n{second}\n#EXTINF:600,repeat\n{first}\n"
        ));
        assert_eq!(validate(&input).unwrap(), [first, second]);
        assert_eq!(
            validate(&input.replace('\n', "\r\n")).unwrap(),
            [first, second]
        );
    }

    #[test]
    fn incomplete_or_ambiguous_lists_are_rejected() {
        let valid = playlist("#EXTINF:600,\nhttps://media.invalid/one.mp4\n");
        for input in [
            valid.replacen("#EXTM3U", "#EXTFOO", 1),
            playlist(""),
            valid.replace("#EXT-X-ENDLIST", ""),
            valid.replace("#EXT-X-PLAYLIST-TYPE:VOD\n", ""),
            playlist("#EXTINF:600,\n"),
            valid.replace("#EXTINF:600", "#EXTINF:601"),
            valid.replace("#EXTINF:600", "#EXTINF:NaN"),
            valid.replace("#EXTINF:600", "#EXTINF:-1"),
            valid.replace("#EXTINF:600", "#EXTINF:6e2"),
            valid.replace("#EXTINF:600", "#EXTINF:0"),
            valid.replace("#EXTINF:600", "#EXTINF:1.0000000001"),
            valid.replace("#EXT-X-TARGETDURATION:600\n", ""),
            valid.replace("#EXT-X-ENDLIST", "#EXT-X-UNKNOWN\n#EXT-X-ENDLIST"),
            format!("{valid}https://media.invalid/extra.ts\n"),
            valid.replace("one.mp4", "one\t.mp4"),
        ] {
            assert!(validate(&input).is_err(), "accepted malformed playlist");
        }
    }

    #[test]
    fn invalid_destinations_never_become_grants() {
        for target in [
            "file:///C:/private",
            "ftp://media.invalid/video",
            "//media.invalid/one.mp4",
            "segment.ts",
            "https://user:secret@media.invalid/one.mp4",
            "https://media.invalid/one.mp4#fragment",
            "https://media.invalid/dir\\one.mp4",
            "https://crayon-inline.invalid/hls/recursive.m3u8",
            "http://crayon-inline.invalid/dash/recursive.mpd",
        ] {
            assert!(validate(&playlist(&format!("#EXTINF:600,\n{target}\n"))).is_err());
        }
    }

    #[test]
    fn list_bytes_segments_and_fields_have_bounded_budgets() {
        assert!(validate(&"x".repeat(MAX_BYTES + 1)).is_err());
        assert!(
            validate(&playlist(&format!(
                "#EXTINF:600,{}\nhttps://media.invalid/one.mp4\n",
                "x".repeat(8192)
            )))
            .is_err()
        );
        let segment = "#EXTINF:600,\nhttps://m.invalid/a\n";
        let input = playlist(&segment.repeat(MAX_SEGMENTS));
        assert!(input.len() < MAX_BYTES);
        assert_eq!(validate(&input).unwrap().len(), 1);
        assert!(validate(&playlist(&segment.repeat(MAX_SEGMENTS + 1))).is_err());
    }

    #[test]
    fn headers_only_grant_public_values_without_case_aliases_or_controls() {
        assert_eq!(
            public_headers(
                &json!({"User-Agent":"fixture","Referer":"https://source.invalid/","accept":"*/*"})
            )
            .unwrap(),
            json!({"User-Agent":"fixture","Referer":"https://source.invalid/","Accept":"*/*"})
        );
        for input in [
            json!({"Cookie":"secret"}),
            json!({"Authorization":"Bearer secret"}),
            json!({"Accept":"*/*","accept":"text/plain"}),
            json!({"User-Agent":"one","user-agent":"two"}),
            json!({"Referer":"https://user:secret@source.invalid/"}),
            json!({"Accept":"bad\r\nvalue"}),
            json!({"Accept":1}),
            json!({"Accept":"x".repeat(4097)}),
        ] {
            assert!(public_headers(&input).is_err());
        }
    }
}
