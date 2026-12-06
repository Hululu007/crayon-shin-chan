use crayon_core::webview_policy::{AppDocument, CONTENT_SECURITY_POLICY, NavigationPolicy};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Barrier};

#[test]
fn only_the_exact_platform_document_can_initialize_the_bridge() {
    for (document, expected) in [
        (AppDocument::Windows, "http://dioxus.index.html/"),
        (AppDocument::Android, "https://dioxus.index.html/"),
        (AppDocument::CustomProtocol, "dioxus://index.html/"),
    ] {
        assert_eq!(document.url(), expected);
        let policy = NavigationPolicy::new(document);
        assert!(policy.allows(expected));
        assert!(
            !policy.allows(expected),
            "reload must not recreate the IPC document"
        );
    }
}

#[test]
fn remote_documents_and_url_parser_edge_cases_are_rejected() {
    let policy = NavigationPolicy::new(AppDocument::Windows);
    for candidate in [
        "http://dioxus.index.html.attacker.test/",
        "http://dioxus.attacker.test/",
        "http://dioxus.index.html@attacker.test/",
        "http://attacker.test@dioxus.index.html/",
        "http://dioxus.index.html:80/",
        "http://dioxus.index.html:1234/",
        "http://dioxus.index.html./",
        "http://dioxus%2eindex.html/",
        "http://dioxus.index.html/evil.html",
        "http://dioxus.index.html/?url=https://attacker.test",
        "http://dioxus.index.html/#payload",
        "http://dioxus.index.html\\@attacker.test/",
        " http://dioxus.index.html/",
        "http://dioxus.index.html/\n",
        "http://dioxus.index.html/\0",
        "HTTP://DIOXUS.INDEX.HTML/",
        "https://dioxus.index.html/",
        "dioxus://index.html/",
        "https://example.test/",
        "//dioxus.index.html/",
        "",
    ] {
        assert!(!policy.allows(candidate), "accepted {candidate:?}");
    }
    assert!(policy.allows(AppDocument::Windows.url()));
}

#[test]
fn media_schemes_and_os_protocols_never_become_trusted_documents() {
    let policy = NavigationPolicy::new(AppDocument::Windows);
    for candidate in [
        "javascript:alert(1)",
        "data:text/html,<script>window.ipc.postMessage('x')</script>",
        "data:video/mp4;base64,AAAA",
        "blob:http://dioxus.index.html/id",
        "about:blank",
        "file:///C:/Windows/win.ini",
        "mailto:user@example.test",
        "ms-settings:privacy-webcam",
        "shell:AppsFolder",
        "https://media.example.test/video.mp4",
    ] {
        assert!(!policy.allows(candidate), "accepted {candidate:?}");
    }
}

#[test]
fn initial_document_permission_is_consumed_atomically() {
    let policy = Arc::new(NavigationPolicy::new(AppDocument::Windows));
    let barrier = Arc::new(Barrier::new(8));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let policy = policy.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                policy.allows(AppDocument::Windows.url())
            })
        })
        .collect();
    let allowed = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .filter(|allowed| *allowed)
        .count();
    assert_eq!(allowed, 1);
}

fn directive(name: &str) -> Vec<&str> {
    CONTENT_SECURITY_POLICY
        .split(';')
        .map(str::split_whitespace)
        .find_map(|mut words| (words.next() == Some(name)).then(|| words.collect()))
        .unwrap_or_else(|| panic!("missing CSP directive {name}"))
}

#[test]
fn csp_blocks_embedded_documents_plugins_forms_and_base_rewrites() {
    for name in [
        "default-src",
        "frame-src",
        "child-src",
        "object-src",
        "form-action",
        "base-uri",
        "manifest-src",
    ] {
        assert_eq!(directive(name), ["'none'"], "{name}");
    }
    assert!(
        !directive("script-src")
            .iter()
            .any(|item| ["*", "http:", "https:", "data:", "blob:"].contains(item))
    );
}

#[test]
fn csp_preserves_locked_dioxus_media_worker_and_subtitle_requirements() {
    let script = directive("script-src");
    assert!(
        script.contains(&"'unsafe-inline'"),
        "locked Dioxus bootstrap and embedded player libraries"
    );
    assert!(
        script.contains(&"'unsafe-eval'"),
        "locked Dioxus uses AsyncFunction for native eval"
    );
    assert!(directive("worker-src").contains(&"blob:"));
    for scheme in ["http:", "https:", "blob:", "data:"] {
        assert!(directive("media-src").contains(&scheme));
    }
    for source in ["'self'", "http:", "https:", "blob:", "ws://127.0.0.1:*"] {
        assert!(directive("connect-src").contains(&source));
    }
}

#[test]
fn vendored_native_eval_bindings_are_the_published_bytes() {
    for (bytes, expected) in [
        (
            include_bytes!("../vendor/dioxus-desktop/src/js/native_eval.js").as_slice(),
            "fc39bfae6f037e44dafa80b9e8ec022dd9f76f7a515dd455a30afb3d5966ca85",
        ),
        (
            include_bytes!("../vendor/dioxus-desktop/src/ts/native_eval.ts").as_slice(),
            "12780a5b3bdc0ad30dbe4ff5b39f3a5a4d60ee7ef8727ad3d8efcf6782c5e0f7",
        ),
    ] {
        assert_eq!(format!("{:x}", Sha256::digest(bytes)), expected);
    }
}
