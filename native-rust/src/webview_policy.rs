//! Browser documents and native IPC share a trust boundary. Media URLs are
//! resources, never replacement documents with access to the desktop bridge.

use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug)]
pub enum AppDocument {
    Windows,
    Android,
    CustomProtocol,
}

impl AppDocument {
    pub const fn url(self) -> &'static str {
        match self {
            Self::Windows => "http://dioxus.index.html/",
            Self::Android => "https://dioxus.index.html/",
            Self::CustomProtocol => "dioxus://index.html/",
        }
    }

    pub const fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "android") {
            Self::Android
        } else {
            Self::CustomProtocol
        }
    }
}

pub struct NavigationPolicy {
    document: AppDocument,
    loaded: AtomicBool,
}

impl NavigationPolicy {
    pub const fn new(document: AppDocument) -> Self {
        Self {
            document,
            loaded: AtomicBool::new(false),
        }
    }

    pub fn allows(&self, candidate: &str) -> bool {
        // Exact matching avoids URL parser normalization, ambiguous authorities,
        // and loading arbitrary same-origin filesystem assets as IPC documents.
        candidate == self.document.url()
            && self
                .loaded
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
    }
}

pub fn explicit_external_url(candidate: &str) -> anyhow::Result<url::Url> {
    if candidate.trim() != candidate
        || candidate.chars().any(char::is_control)
        || candidate.contains('\\')
    {
        anyhow::bail!("浏览器地址包含空白、控制字符或无效分隔符");
    }
    let url = url::Url::parse(candidate).map_err(|_| anyhow::anyhow!("浏览器地址无效"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        anyhow::bail!("浏览器仅支持不含凭据的 HTTP 或 HTTPS 地址");
    }
    Ok(url)
}

// Dioxus 0.7.10 boots through inline modules and uses AsyncFunction for eval;
// the locked player libraries are also inline. Remote scripts stay disallowed.
// Loopback WebSocket is Dioxus's authenticated edits transport. Blob workers
// are required by HLS, and blob connections/media preserve local subtitles.
pub const CONTENT_SECURITY_POLICY: &str = concat!(
    "default-src 'none'; ",
    "script-src 'self' 'unsafe-inline' 'unsafe-eval'; ",
    "style-src 'self' 'unsafe-inline'; ",
    "img-src 'self' data: blob: http: https:; ",
    "font-src 'self' data:; ",
    "media-src 'self' blob: data: http: https:; ",
    "connect-src 'self' http: https: blob: ws://127.0.0.1:*; ",
    "worker-src 'self' blob:; ",
    "frame-src 'none'; child-src 'none'; object-src 'none'; ",
    "form-action 'none'; base-uri 'none'; manifest-src 'none'",
);

#[cfg(test)]
mod tests {
    use super::explicit_external_url;

    #[test]
    fn explicit_browser_open_accepts_only_http_urls_without_credentials() {
        for candidate in [
            "https://media.example.test/watch?id=12#episode",
            "http://127.0.0.1:1234/media",
            "https://例子.test/电影",
        ] {
            let parsed = explicit_external_url(candidate).unwrap();
            assert!(["http", "https"].contains(&parsed.scheme()));
        }
        for candidate in [
            "https://user:secret@example.test/",
            "https://user@example.test/",
            "https://:secret@example.test/",
            " https://example.test/",
            "https://example.test/\r\n",
            "https://exam\tple.test/",
            "https://example.test/\0",
            "https://example.test\\@attacker.test/",
            "javascript:alert(1)",
            "file:///C:/Windows/win.ini",
            "data:text/html,hello",
            "blob:https://example.test/id",
            "mailto:user@example.test",
            "ms-settings:privacy-webcam",
            "shell:AppsFolder",
            "ftp://example.test/video",
            "https://",
            "",
        ] {
            assert!(
                explicit_external_url(candidate).is_err(),
                "accepted {candidate:?}"
            );
        }
    }
}
