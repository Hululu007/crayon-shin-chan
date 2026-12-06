#![cfg(feature = "desktop")]

use crayon_core::{
    accounts::{
        Accounts, Provider,
        push_auth::{PushAuthorization, PushAuthorizationStatus},
    },
    storage::Store,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use url::Url;

static CONTRACT_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Fixture {
    _folder: tempfile::TempDir,
    store: Arc<Store>,
    client: Client,
}
impl Fixture {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        Self {
            store: Arc::new(Store::open(folder.path()).unwrap()),
            _folder: folder,
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(3))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
        }
    }
    async fn begin(&self) -> PushAuthorization {
        PushAuthorization::begin(
            self.store.clone(),
            Ipv4Addr::LOCALHOST,
            Duration::from_secs(20),
        )
        .await
        .unwrap()
    }
    fn values(&self) -> Value {
        self.store.read("cloud-accounts", json!({})).unwrap()
    }
    fn accounts(&self) -> Accounts {
        Accounts::new(self.store.clone())
    }
    async fn complete(
        &self,
        session: &PushAuthorization,
        provider: &str,
        credential: &str,
    ) -> reqwest::Response {
        self.client
            .post(&session.url)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(form(provider, credential))
            .send()
            .await
            .unwrap()
    }
}
fn form(provider: &str, credential: &str) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .append_pair("provider", provider)
        .append_pair("credential", credential)
        .finish()
}
fn address(session: &PushAuthorization) -> SocketAddr {
    let url = Url::parse(&session.url).unwrap();
    format!("127.0.0.1:{}", url.port().unwrap())
        .parse()
        .unwrap()
}
async fn wait(session: &PushAuthorization) -> anyhow::Result<()> {
    tokio::time::timeout(
        Duration::from_secs(3),
        session.wait(&CancellationToken::new()),
    )
    .await
    .unwrap()
}
fn assert_closed(session: &PushAuthorization) {
    let listener = std::net::TcpListener::bind(address(session))
        .expect("authorization listener must be released before completion");
    drop(listener);
}

#[tokio::test]
async fn push_authorization_rejects_unsafe_bind_and_ttl_without_starting_a_session() {
    let _serial = CONTRACT_GATE.lock().await;
    let f = Fixture::new();
    for bind in [
        Ipv4Addr::UNSPECIFIED,
        Ipv4Addr::BROADCAST,
        Ipv4Addr::new(8, 8, 8, 8),
        Ipv4Addr::new(127, 0, 0, 2),
        Ipv4Addr::new(169, 254, 1, 1),
        Ipv4Addr::new(224, 0, 0, 1),
    ] {
        assert!(
            PushAuthorization::begin(f.store.clone(), bind, Duration::from_secs(1))
                .await
                .is_err()
        );
    }
    for ttl in [Duration::ZERO, Duration::from_secs(601)] {
        assert!(
            PushAuthorization::begin(f.store.clone(), Ipv4Addr::LOCALHOST, ttl)
                .await
                .is_err()
        );
    }
    assert_eq!(f.values(), json!({}));
}

#[tokio::test]
async fn push_authorization_serves_a_script_free_rust_form_without_stored_credentials() {
    let _serial = CONTRACT_GATE.lock().await;
    let f = Fixture::new();
    f.accounts()
        .set_primary(Provider::Quark, "fixture-private-cookie")
        .unwrap();
    let session = f.begin().await;
    assert_eq!(session.status(), PushAuthorizationStatus::Waiting);
    let url = Url::parse(&session.url).unwrap();
    let token = url.path().strip_prefix("/authorize/").unwrap();
    assert_eq!(token.len(), 64);
    assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert!(url.query().is_none());
    let response = f.client.get(&session.url).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["referrer-policy"], "no-referrer");
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    let csp = response.headers()["content-security-policy"]
        .to_str()
        .unwrap();
    assert!(csp.contains("default-src 'none'"));
    assert!(csp.contains("form-action 'self'"));
    assert!(
        response
            .headers()
            .get("access-control-allow-origin")
            .is_none()
    );
    let html = response.text().await.unwrap();
    for content in [
        "<form",
        "method=\"post\"",
        "name=\"credential\"",
        "value=\"ali\"",
        "value=\"quark\"",
        "value=\"uc\"",
        "value=\"bili\"",
    ] {
        assert!(html.contains(content), "missing {content}");
    }
    for forbidden in [
        "<script",
        "javascript:",
        "fixture-private",
        "pan123",
        "9978",
    ] {
        assert!(!html.contains(forbidden));
    }
    session.cancel();
    assert!(wait(&session).await.is_err());
    assert_eq!(session.status(), PushAuthorizationStatus::Cancelled);
    assert_closed(&session);
}

#[tokio::test]
async fn push_authorization_commits_only_one_supported_primary_credential_and_rotates_scope() {
    let _serial = CONTRACT_GATE.lock().await;
    for (name, provider) in [
        ("ali", Provider::Ali),
        ("quark", Provider::Quark),
        ("uc", Provider::Uc),
        ("bili", Provider::Bili),
    ] {
        let f = Fixture::new();
        f.store.write("cloud-accounts", &json!({"ali":{"accessToken":"stale-access","openRefreshToken":"stale-open-refresh","custom":"keep"},"future":{"keep":true}})).unwrap();
        let session = f.begin().await;
        let before = f.values();
        let response = f
            .complete(&session, name, "fixture-private-new-credential")
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let text = response.text().await.unwrap();
        assert!(!text.contains("fixture-private"));
        wait(&session).await.unwrap();
        assert_eq!(session.status(), PushAuthorizationStatus::Completed);
        assert_closed(&session);
        let after = f.values();
        assert_eq!(
            after[name][provider.primary_field()],
            "fixture-private-new-credential"
        );
        assert_ne!(after[name]["accountScope"], before[name]["accountScope"]);
        assert_eq!(after["future"], before["future"]);
        for other in Provider::ALL.into_iter().filter(|other| *other != provider) {
            assert_eq!(after[other.key()], before[other.key()]);
        }
        if provider == Provider::Ali {
            assert!(after["ali"]["accessToken"].is_null());
            assert!(after["ali"]["openRefreshToken"].is_null());
            assert_eq!(after["ali"]["custom"], "keep");
        }
        assert!(
            f.client
                .post(&session.url)
                .body(form(name, "replay"))
                .send()
                .await
                .is_err()
        );
        assert_eq!(f.values(), after);
    }
}

#[tokio::test]
async fn push_authorization_rejects_cross_origin_queries_tokens_and_malformed_form_data() {
    let _serial = CONTRACT_GATE.lock().await;
    let f = Fixture::new();
    let session = f.begin().await;
    let before = f.values();
    let valid = form("quark", "fixture-private-cookie");
    let other_url = format!("{}0", session.url);
    for response in [
        f.client
            .post(&other_url)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(valid.clone())
            .send()
            .await
            .unwrap(),
        f.client
            .post(format!("{}?credential=fixture-private", session.url))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(valid.clone())
            .send()
            .await
            .unwrap(),
        f.client
            .post(&session.url)
            .header("host", "evil.invalid")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(valid.clone())
            .send()
            .await
            .unwrap(),
        f.client
            .post(&session.url)
            .header("origin", "https://evil.invalid")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(valid.clone())
            .send()
            .await
            .unwrap(),
        f.client
            .post(&session.url)
            .header("origin", "null")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(valid.clone())
            .send()
            .await
            .unwrap(),
        f.client
            .post(&session.url)
            .header("sec-fetch-site", "cross-site")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(valid.clone())
            .send()
            .await
            .unwrap(),
        f.client
            .post(&session.url)
            .header("content-type", "application/json")
            .body(valid.clone())
            .send()
            .await
            .unwrap(),
    ] {
        assert!(response.status().is_client_error());
        assert!(!response.text().await.unwrap().contains("fixture-private"));
    }
    for body in [
        "".to_owned(),
        "provider=quark".to_owned(),
        "provider=pan123&credential=fixture-private".to_owned(),
        "provider=baidu&credential=fixture-private".to_owned(),
        "provider=ut&credential=fixture-private".to_owned(),
        "provider=quark&credential=one&credential=two".to_owned(),
        "provider=quark&credential=fixture-private&val=remote".to_owned(),
        "provider=quark&credential=%ZZ".to_owned(),
        "provider=quark&credential=%FF".to_owned(),
        "provider=quark&credential=%0Afixture-private".to_owned(),
        form("quark", ""),
        form("quark", "http://127.0.0.1:1/fixture-private"),
        format!("provider=quark&credential={}", "x".repeat(64 * 1024)),
    ] {
        let response = f
            .client
            .post(&session.url)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .unwrap();
        assert!(response.status().is_client_error());
        assert!(!response.text().await.unwrap().contains("fixture-private"));
    }
    assert_eq!(f.values(), before);
    assert_eq!(session.status(), PushAuthorizationStatus::Waiting);
    let origin = Url::parse(&session.url)
        .unwrap()
        .origin()
        .ascii_serialization();
    assert_eq!(
        f.client
            .post(&session.url)
            .header("origin", origin)
            .header(
                "content-type",
                "application/x-www-form-urlencoded; charset=utf-8"
            )
            .body(valid)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    wait(&session).await.unwrap();
}

#[tokio::test]
async fn push_authorization_limits_active_sessions_and_closes_on_cancel_expiry_and_drop() {
    let _serial = CONTRACT_GATE.lock().await;
    let f = Fixture::new();
    let first = f.begin().await;
    assert!(
        PushAuthorization::begin(f.store.clone(), Ipv4Addr::LOCALHOST, Duration::from_secs(1))
            .await
            .is_err()
    );
    first.cancel();
    assert!(wait(&first).await.is_err());
    assert_closed(&first);
    let second = PushAuthorization::begin(
        f.store.clone(),
        Ipv4Addr::LOCALHOST,
        Duration::from_millis(40),
    )
    .await
    .unwrap();
    assert_ne!(
        Url::parse(&first.url).unwrap().path(),
        Url::parse(&second.url).unwrap().path()
    );
    assert!(wait(&second).await.is_err());
    assert_eq!(second.status(), PushAuthorizationStatus::Expired);
    assert_closed(&second);
    let third = f.begin().await;
    let addr = address(&third);
    drop(third);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(listener) = std::net::TcpListener::bind(addr) {
                drop(listener);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn push_authorization_never_writes_a_submission_after_clear_or_account_replacement() {
    let _serial = CONTRACT_GATE.lock().await;
    for replacement in [false, true] {
        let f = Fixture::new();
        let session = f.begin().await;
        let url = Url::parse(&session.url).unwrap();
        let body = form("quark", "fixture-private-late-cookie");
        let mut stream = tokio::net::TcpStream::connect(address(&session))
            .await
            .unwrap();
        let request = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            url.path(),
            url.authority(),
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.write_all(&body.as_bytes()[..5]).await.unwrap();
        if replacement {
            f.accounts()
                .set_primary(Provider::Quark, "fixture-private-replacement")
                .unwrap();
        } else {
            f.accounts().clear(Provider::Quark).unwrap();
        }
        let before = f.values();
        stream.write_all(&body.as_bytes()[5..]).await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(Duration::from_secs(3), stream.read_to_string(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert!(response.starts_with("HTTP/1.1 409"));
        assert!(!response.contains("fixture-private"));
        assert!(wait(&session).await.is_err());
        assert_eq!(session.status(), PushAuthorizationStatus::Failed);
        assert_eq!(f.values(), before);
        assert_closed(&session);
    }
}

#[tokio::test]
async fn push_authorization_cancels_partial_requests_without_persisting_or_leaving_a_listener() {
    let _serial = CONTRACT_GATE.lock().await;
    let f = Fixture::new();
    let session = f.begin().await;
    let before = f.values();
    let url = Url::parse(&session.url).unwrap();
    let mut stream = tokio::net::TcpStream::connect(address(&session))
        .await
        .unwrap();
    stream.write_all(format!("POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 200\r\n\r\nprovider=quark&credential=fixture-private",url.path(),url.authority()).as_bytes()).await.unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        tokio::time::timeout(Duration::from_secs(3), session.wait(&cancel))
            .await
            .unwrap()
            .is_err()
    );
    assert_eq!(session.status(), PushAuthorizationStatus::Cancelled);
    assert_eq!(f.values(), before);
    assert_closed(&session);
    drop(stream);
}

#[tokio::test]
async fn push_authorization_enforces_a_whole_session_request_budget() {
    let _serial = CONTRACT_GATE.lock().await;
    let f = Fixture::new();
    let session = f.begin().await;
    let before = f.values();
    for _ in 0..32 {
        assert_eq!(
            f.client.get(&session.url).send().await.unwrap().status(),
            StatusCode::OK
        );
    }
    assert_eq!(
        f.client.get(&session.url).send().await.unwrap().status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert!(wait(&session).await.is_err());
    assert_eq!(session.status(), PushAuthorizationStatus::Failed);
    assert_eq!(f.values(), before);
    assert_closed(&session);
}

#[tokio::test]
async fn push_authorization_concurrent_submissions_persist_exactly_one_account() {
    let _serial = CONTRACT_GATE.lock().await;
    let f = Fixture::new();
    let session = f.begin().await;
    let first = f
        .client
        .post(&session.url)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form("quark", "fixture-private-quark"))
        .send();
    let second = f
        .client
        .post(&session.url)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form("uc", "fixture-private-uc"))
        .send();
    let (first, second) = tokio::join!(first, second);
    let accepted = [first, second]
        .into_iter()
        .filter(|response| {
            response
                .as_ref()
                .is_ok_and(|response| response.status() == StatusCode::OK)
        })
        .count();
    assert_eq!(accepted, 1);
    wait(&session).await.unwrap();
    assert_eq!(session.status(), PushAuthorizationStatus::Completed);
    let configured = f
        .accounts()
        .statuses()
        .unwrap()
        .into_iter()
        .filter(|status| status.configured)
        .count();
    assert_eq!(configured, 1);
    assert_closed(&session);
}

#[tokio::test]
async fn push_authorization_cancellation_closes_even_an_unfinished_http_header() {
    let _serial = CONTRACT_GATE.lock().await;
    let f = Fixture::new();
    let session = f.begin().await;
    let mut stream = tokio::net::TcpStream::connect(address(&session))
        .await
        .unwrap();
    stream
        .write_all(b"POST /authorize/ HTTP/1.1\r\nHost:")
        .await
        .unwrap();
    session.cancel();
    assert!(wait(&session).await.is_err());
    assert_closed(&session);
    let mut bytes = Vec::new();
    let result = tokio::time::timeout(Duration::from_secs(1), stream.read_to_end(&mut bytes)).await;
    assert!(
        result.is_ok(),
        "unfinished header connection must close with its session"
    );
}
