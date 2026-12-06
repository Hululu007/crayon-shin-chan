use super::*;
use std::{io::SeekFrom, path::Path};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

pub(super) fn byte_range(value: &str, size: u64) -> Option<(u64, u64)> {
    let range = value.strip_prefix("bytes=")?;
    let (start, end) = range.split_once('-')?;
    let number = |raw: &str| {
        (!raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| raw.parse::<u64>().ok())
            .flatten()
    };
    if size == 0 {
        return None;
    }
    if start.is_empty() {
        let suffix = number(end)?;
        return (suffix > 0).then(|| (size.saturating_sub(suffix), size - 1));
    }
    let start = number(start)?;
    let end = if end.is_empty() {
        size - 1
    } else {
        number(end)?.min(size - 1)
    };
    (start <= end && start < size).then_some((start, end))
}

pub(super) async fn response(
    payload: &Value,
    method: &axum::http::Method,
    headers: &HeaderMap,
) -> Result<Response> {
    let raw = payload["localFile"].as_str().context("本地媒体缺少路径")?;
    anyhow::ensure!(
        !raw.is_empty() && raw.len() <= 32 * 1024 && !raw.chars().any(char::is_control),
        "本地媒体路径无效"
    );
    let path = Path::new(raw);
    anyhow::ensure!(path.is_absolute(), "本地媒体必须使用绝对路径");
    #[cfg(windows)]
    anyhow::ensure!(
        (!raw.starts_with(r"\\") || raw.starts_with(r"\\?\"))
            && !raw.to_ascii_lowercase().starts_with(r"\\?\unc\")
            && !raw.starts_with(r"\\.\"),
        "本地媒体不允许网络或设备路径"
    );
    let metadata = tokio::fs::symlink_metadata(path)
        .await
        .context("本地媒体已移除或无法读取")?;
    anyhow::ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "本地媒体不是普通文件"
    );
    let canonical = tokio::fs::canonicalize(path)
        .await
        .context("本地媒体路径无法确认")?;
    anyhow::ensure!(canonical == path, "本地媒体路径已变化，请重新打开");
    let mut file = tokio::fs::File::open(path)
        .await
        .context("本地媒体无法打开")?;
    let metadata = file.metadata().await.context("本地媒体无法读取文件信息")?;
    anyhow::ensure!(metadata.is_file(), "本地媒体不是普通文件");
    let size = metadata.len();
    let mut out = Response::builder()
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            "Content-Length,Content-Range,Accept-Ranges",
        );
    let range = (method != axum::http::Method::HEAD)
        .then(|| headers.get(header::RANGE))
        .flatten();
    let (start, length) = if let Some(range) = range {
        let Some((start, end)) = range
            .to_str()
            .ok()
            .and_then(|range| byte_range(range, size))
        else {
            return Ok(out
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                .header(header::CONTENT_LENGTH, 0)
                .body(Body::empty())?);
        };
        out = out
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
        (start, end - start + 1)
    } else {
        (0, size)
    };
    let content_type = payload["contentType"]
        .as_str()
        .unwrap_or("application/octet-stream");
    anyhow::ensure!(
        content_type.len() <= 128
            && ["video/", "audio/", "application/octet-stream"]
                .iter()
                .any(|prefix| content_type.starts_with(prefix)),
        "本地媒体内容类型无效"
    );
    out = out
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, length);
    if method == axum::http::Method::HEAD || length == 0 {
        return Ok(out.body(Body::empty())?);
    }
    file.seek(SeekFrom::Start(start))
        .await
        .context("本地媒体无法定位")?;
    let body = stream::try_unfold((file, length), |(mut file, remaining)| async move {
        if remaining == 0 {
            return Ok::<_, std::io::Error>(None);
        }
        let mut bytes = vec![0; remaining.min(64 * 1024) as usize];
        let count = file.read(&mut bytes).await?;
        if count == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "本地媒体在播放时变短",
            ));
        }
        bytes.truncate(count);
        Ok(Some((bytes, (file, remaining - count as u64))))
    });
    Ok(out.body(Body::from_stream(body))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::to_bytes, http::Method};

    #[test]
    fn single_byte_ranges_handle_suffix_open_end_overflow_and_invalid_input() {
        for (raw, expected) in [
            ("bytes=0-0", Some((0, 0))),
            ("bytes=4-", Some((4, 9))),
            ("bytes=-3", Some((7, 9))),
            ("bytes=-99", Some((0, 9))),
            ("bytes=4-99", Some((4, 9))),
            ("bytes=10-", None),
            ("bytes=-0", None),
            ("bytes=4-2", None),
            ("bytes=0-1,4-5", None),
            ("bytes=+1-2", None),
            ("bytes=18446744073709551616-", None),
            ("items=0-1", None),
        ] {
            assert_eq!(byte_range(raw, 10), expected, "{raw}");
        }
        assert_eq!(byte_range("bytes=0-", 0), None);
    }

    #[tokio::test]
    async fn regular_files_stream_get_head_and_ranges_without_exposing_the_path() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("private-name.mp4");
        std::fs::write(&path, b"0123456789").unwrap();
        let payload = json!({"localFile":path.canonicalize().unwrap(),"contentType":"video/mp4"});
        for (method, range, status, expected) in [
            (Method::GET, None, StatusCode::OK, "0123456789"),
            (
                Method::GET,
                Some("bytes=3-5"),
                StatusCode::PARTIAL_CONTENT,
                "345",
            ),
            (
                Method::GET,
                Some("bytes=-2"),
                StatusCode::PARTIAL_CONTENT,
                "89",
            ),
            (
                Method::GET,
                Some("bytes=99-"),
                StatusCode::RANGE_NOT_SATISFIABLE,
                "",
            ),
            (Method::HEAD, Some("bytes=3-5"), StatusCode::OK, ""),
        ] {
            let mut headers = HeaderMap::new();
            if let Some(range) = range {
                headers.insert(header::RANGE, range.parse().unwrap());
            }
            let response = response(&payload, &method, &headers).await.unwrap();
            assert_eq!(response.status(), status);
            assert!(!format!("{:?}", response.headers()).contains("private-name"));
            if method == Method::HEAD {
                assert_eq!(response.headers()[header::CONTENT_LENGTH], "10");
            }
            assert_eq!(
                to_bytes(response.into_body(), 1024).await.unwrap().as_ref(),
                expected.as_bytes()
            );
        }
        assert!(
            response(
                &json!({"localFile":folder.path()}),
                &Method::GET,
                &HeaderMap::new()
            )
            .await
            .is_err()
        );
        assert!(
            response(
                &json!({"localFile":"relative.mp4"}),
                &Method::GET,
                &HeaderMap::new()
            )
            .await
            .is_err()
        );
    }
}
