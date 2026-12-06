use anyhow::{Context, Result, bail};
use regex::Regex;
use std::{collections::HashMap, sync::LazyLock};
use url::Url;

const MAX_MANIFEST: usize = 2 * 1024 * 1024;
const MAX_LINES: usize = 20_000;
const MAX_URL: usize = 8192;
static IDENTIFIER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_]{20,}$").expect("constant Hxq identifier regex"));
static MEDIA_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"/m3u8/([A-Za-z0-9_]+)(?:\.m3u8)?").expect("constant Hxq path regex")
});
static URI_ATTRIBUTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[:,])\s*URI\s*=").expect("constant Hxq URI regex"));

fn checked_url(raw: &str) -> Result<Url> {
    if raw.is_empty()
        || raw.trim() != raw
        || raw.len() > MAX_URL
        || raw.chars().any(char::is_control)
        || raw.contains('\\')
    {
        bail!("Hxq 媒体地址无效或超过大小预算");
    }
    let url = Url::parse(raw).context("Hxq 媒体地址无效")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.host_str().is_some_and(|host| {
            host == "crayon-inline.invalid" || host.ends_with(".crayon-inline.invalid")
        })
    {
        bail!("Hxq 媒体地址必须为无凭据 HTTP(S)");
    }
    Ok(url)
}

fn cdn_url(raw: &str) -> Result<Url> {
    let mut value = checked_url(raw)?;
    if value.query().is_some() || value.path() != "/" {
        bail!("Hxq CDN 地址必须为无查询参数的 HTTP(S) 根地址");
    }
    value.set_fragment(None);
    Ok(value)
}

pub(crate) fn normalize_media_url(raw: &str, cdn_base: &str) -> Result<String> {
    let raw = raw.trim();
    let cdn = cdn_url(cdn_base)?;
    let raw = if raw.starts_with("/m3u8/") || raw.starts_with("/video/") {
        cdn.join(raw).context("Hxq 媒体相对路径无效")?.to_string()
    } else if IDENTIFIER.is_match(raw) {
        cdn.join(&format!("m3u8/{raw}.m3u8"))
            .context("Hxq 媒体标识无效")?
            .to_string()
    } else if raw.starts_with("//") {
        format!("https:{raw}")
    } else {
        raw.to_owned()
    };
    let mut url = checked_url(&raw)?;
    let path = url.path().to_owned();
    let normalized_path = MEDIA_PATH
        .captures(&path)
        .map(|capture| format!("/m3u8/{}.m3u8", &capture[1]));
    let media = normalized_path.is_some() || raw.contains(".m3u8") || raw.contains(".mp4");
    if media
        && url
            .host_str()
            .is_some_and(|host| host.contains("51touxiang.com"))
    {
        url.set_host(cdn.host_str())
            .map_err(|_| anyhow::anyhow!("Hxq CDN 主机无效"))?;
        url.set_port(cdn.port())
            .map_err(|_| anyhow::anyhow!("Hxq CDN 端口无效"))?;
    }
    if let Some(path) = normalized_path {
        url.set_path(&path);
    }
    Ok(checked_url(url.as_str())?.to_string())
}

fn inherited_query(source: &Url) -> String {
    let values = source
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect::<HashMap<_, _>>();
    let selected = ["pid", "utk", "uk", "spl", "t", "sign", "ip"]
        .into_iter()
        .filter_map(|key| {
            values
                .get(key)
                .filter(|value| !value.is_empty())
                .map(|value| (key, value.as_str()))
        })
        .collect::<Vec<_>>();
    if selected.is_empty() {
        source.query().unwrap_or("").to_owned()
    } else {
        url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(selected)
            .finish()
    }
}

fn resolve_uri(raw: &str, source: &Url, cdn: &Url, query: &str, media: bool) -> Result<String> {
    if raw.is_empty()
        || raw.trim() != raw
        || raw.len() > MAX_URL
        || raw.chars().any(char::is_control)
        || raw.contains('\\')
    {
        bail!("Hxq HLS URI 无效或超过大小预算");
    }
    let mut value =
        if raw.starts_with("http://") || raw.starts_with("https://") || raw.starts_with("//") {
            let raw = if raw.starts_with("//") {
                format!("https:{raw}")
            } else {
                raw.to_owned()
            };
            if media {
                checked_url(&normalize_media_url(&raw, cdn.as_str())?)?
            } else {
                checked_url(&raw)?
            }
        } else if raw.starts_with('/') {
            checked_url(cdn.join(raw).context("Hxq HLS 根路径无效")?.as_str())?
        } else {
            // Hxq t deliberately uses the CDN and source directory, rather than the source host.
            let mut directory = cdn.clone();
            let path = source.path();
            let end = path.rfind('/').map_or(0, |position| position + 1);
            directory.set_path(&path[..end]);
            checked_url(
                directory
                    .join(raw)
                    .context("Hxq HLS 相对路径无效")?
                    .as_str(),
            )?
        };
    if value.query().is_none() && !query.is_empty() {
        value.set_query(Some(query));
    }
    Ok(checked_url(value.as_str())?.to_string())
}

fn rewrite_attributes(line: &str, source: &Url, cdn: &Url, query: &str) -> Result<String> {
    if !URI_ATTRIBUTE.is_match(line) {
        return Ok(line.to_owned());
    }
    let (tag, attributes) = line.split_once(':').context("Hxq HLS URI 属性缺少标签")?;
    let media = !matches!(
        tag,
        "#EXT-X-KEY" | "#EXT-X-SESSION-KEY" | "#EXT-X-MAP" | "#EXT-X-SESSION-DATA"
    );
    let mut parts = Vec::new();
    let mut quoted = false;
    let mut start = 0;
    for (index, character) in attributes.char_indices() {
        if character == '"' {
            quoted = !quoted;
        }
        if character == ',' && !quoted {
            parts.push(&attributes[start..index]);
            start = index + 1;
        }
    }
    if quoted {
        bail!("Hxq HLS URI 属性引号无效");
    }
    parts.push(&attributes[start..]);
    let mut count = 0;
    let mut rewritten = Vec::with_capacity(parts.len());
    for part in parts {
        let Some((key, value)) = part.split_once('=') else {
            rewritten.push(part.to_owned());
            continue;
        };
        if key.trim() != "URI" {
            rewritten.push(part.to_owned());
            continue;
        }
        count += 1;
        if count > 1 {
            bail!("Hxq HLS 标签含重复 URI 属性");
        }
        let value = value.trim();
        let raw = value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .filter(|value| !value.contains('"'))
            .context("Hxq HLS URI 属性必须为引号字符串")?;
        let uri = resolve_uri(raw, source, cdn, query, media)?;
        rewritten.push(format!("{key}=\"{uri}\""));
    }
    if count != 1 {
        bail!("Hxq HLS URI 属性无效");
    }
    Ok(format!("{tag}:{}", rewritten.join(",")))
}

pub(crate) fn transform_hls(input: &str, source: &str, cdn_base: &str) -> Result<String> {
    if input.len() > MAX_MANIFEST
        || input
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\r' | '\n' | '\t'))
    {
        bail!("Hxq HLS 清单无效或超过大小预算");
    }
    let source = checked_url(source)?;
    let cdn = cdn_url(cdn_base)?;
    let query = inherited_query(&source);
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    if input.lines().next().map(str::trim) != Some("#EXTM3U") {
        bail!("Hxq 上游未返回 HLS 清单");
    }
    let mut output = String::new();
    for (index, line) in input.lines().enumerate() {
        if index >= MAX_LINES {
            bail!("Hxq HLS 清单超过行数预算");
        }
        let line = line.trim_end_matches('\r');
        let trimmed = line.trim();
        let value = if trimmed.is_empty() {
            line.to_owned()
        } else if trimmed.starts_with('#') {
            rewrite_attributes(line, &source, &cdn, &query)?
        } else {
            resolve_uri(trimmed, &source, &cdn, &query, true)?
        };
        if output.len().saturating_add(value.len()).saturating_add(1) > MAX_MANIFEST {
            bail!("Hxq HLS 改写结果超过大小预算");
        }
        output.push_str(&value);
        output.push('\n');
    }
    Ok(output)
}
