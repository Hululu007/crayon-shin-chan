use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};

const MAX_ADDRESS: usize = 16 * 1024;

pub(super) fn unwrap(input: &str) -> Result<Option<String>> {
    let Some((scheme, encoded)) = input.split_once(':') else {
        return Ok(None);
    };
    if !scheme.eq_ignore_ascii_case("thunder") {
        return Ok(None);
    }
    ensure!(
        input.len() <= MAX_ADDRESS,
        "native_protocol: Thunder 地址超过预算"
    );
    let encoded = encoded
        .strip_prefix("//")
        .context("native_protocol: Thunder 地址格式无效")?;
    ensure!(
        !encoded.is_empty(),
        "native_protocol: Thunder 缺少 Base64 载荷"
    );
    let decoded = STANDARD
        .decode(encoded)
        .context("native_protocol: Thunder 载荷不是规范 Base64")?;
    let decoded =
        std::str::from_utf8(&decoded).context("native_protocol: Thunder 载荷不是 UTF-8")?;
    let address = decoded
        .strip_prefix("AA")
        .and_then(|value| value.strip_suffix("ZZ"))
        .context("native_protocol: Thunder 缺少 AA/ZZ 封装")?;
    ensure!(
        !address.is_empty()
            && !address.chars().any(|c| c.is_control() || c.is_whitespace())
            && !address.contains('\\'),
        "native_protocol: Thunder 内层地址为空或包含不安全字符"
    );
    let (scheme, remainder) = address
        .split_once("://")
        .context("native_protocol: Thunder 仅支持完整 HTTP(S) 地址")?;
    ensure!(
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"),
        "native_protocol: Thunder 内层协议尚无 Rust 传输实现"
    );
    let authority = remainder.split(['/', '?', '#']).next().unwrap_or_default();
    ensure!(
        !authority.is_empty() && !authority.contains('@'),
        "native_protocol: Thunder HTTP(S) 地址缺少主机或包含凭据"
    );
    let url = url::Url::parse(address).context("native_protocol: Thunder 内层 HTTP(S) 地址无效")?;
    ensure!(
        url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "native_protocol: Thunder 需要无凭据、无片段的 HTTP(S) 地址"
    );
    // Signed query strings must survive the envelope byte-for-byte.
    Ok(Some(address.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thunder(address: &str) -> String {
        format!("thunder://{}", STANDARD.encode(format!("AA{address}ZZ")))
    }

    #[test]
    fn unwrap_preserves_the_inner_http_address_without_url_or_form_decoding() {
        for address in [
            "https://media.invalid/movie.mp4?sig=a%2Fb+raw&empty=&encoded=%252f&Case=%2F",
            "HTTP://media.invalid:8080/Film.MKV?sig=%2f%2F%25+value",
        ] {
            assert_eq!(unwrap(&thunder(address)).unwrap().as_deref(), Some(address));
        }
        let mixed_case =
            thunder("https://media.invalid/movie.mp4").replacen("thunder:", "ThUnDeR:", 1);
        assert_eq!(
            unwrap(&mixed_case).unwrap().as_deref(),
            Some("https://media.invalid/movie.mp4")
        );
    }

    #[test]
    fn unrelated_protocols_are_left_for_their_own_transport() {
        for address in [
            "https://media.invalid/movie.mp4",
            "magnet:?xt=urn:btih:1234",
            "ed2k://|file|movie.mkv|1|0123456789abcdef0123456789abcdef|/",
            "tvbox://opaque/resource",
            "spider://source/player",
            "thunder",
        ] {
            assert_eq!(unwrap(address).unwrap(), None, "{address}");
        }
    }

    #[test]
    fn malformed_base64_utf8_and_envelopes_are_rejected() {
        let valid = thunder("https://media.invalid/movie.mp4");
        for address in [
            "thunder:".to_owned(),
            "thunder:/payload".to_owned(),
            "thunder://".to_owned(),
            "thunder://not base64".to_owned(),
            "thunder://Zh==".to_owned(),
            format!("thunder://{}", STANDARD.encode(b"AA\xffZZ")),
            format!(
                "thunder://{}",
                STANDARD.encode("https://media.invalid/a.mp4")
            ),
            format!(
                "thunder://{}",
                STANDARD.encode("AAhttps://media.invalid/a.mp4")
            ),
            format!(
                "thunder://{}",
                STANDARD.encode("https://media.invalid/a.mp4ZZ")
            ),
            format!("{valid}\n"),
            format!("thunder://{}", "A".repeat(MAX_ADDRESS)),
        ] {
            let error = unwrap(&address).unwrap_err();
            assert!(format!("{error:#}").contains("native_protocol"));
        }
        let padded = thunder("https://media.invalid/a.mp4?x=1");
        assert!(padded.ends_with('='));
        assert!(unwrap(padded.trim_end_matches('=')).is_err());
    }

    #[test]
    fn nested_downloads_unsafe_protocols_and_ambiguous_http_addresses_are_rejected() {
        let nested = thunder("https://media.invalid/movie.mp4");
        for address in [
            nested.as_str(),
            "magnet:?xt=urn:btih:1234",
            "ed2k://|file|movie.mkv|1|0123456789abcdef0123456789abcdef|/",
            "tvbox://opaque/resource",
            "file:///C:/private/movie.mp4",
            "javascript:alert(1)",
            "ftp://media.invalid/movie.mp4",
            "https:media.invalid/movie.mp4",
            "https:///media.invalid/movie.mp4",
            "https://user:secret@media.invalid/movie.mp4",
            "https://@media.invalid/movie.mp4",
            "https://media.invalid/movie.mp4#fragment",
            "https://media.invalid/movie.mp4\n",
            "https://media.invalid/movie.mp4?x=\0",
            "https://media.invalid/movie.mp4?x=two words",
            "https://media.invalid/movie\\name.mp4",
            "",
        ] {
            assert!(unwrap(&thunder(address)).is_err(), "{address:?}");
        }
    }
}
