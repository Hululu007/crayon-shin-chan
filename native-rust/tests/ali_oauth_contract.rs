use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{Method, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use crayon_core::{accounts::ali_oauth::AliOauth, storage::Store};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU16, Ordering},
    },
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use url::Url;

static NEXT_CALLBACK_PORT: AtomicU16 = AtomicU16::new(30_000);

#[derive(Clone)]
struct Call {
    method: Method,
    uri: Uri,
    body: Value,
}
struct StateData {
    calls: Mutex<Vec<Call>>,
    delay: Duration,
    status: StatusCode,
    omit_refresh: bool,
}
struct Fixture {
    _folder: tempfile::TempDir,
    store: Arc<Store>,
    data: Arc<StateData>,
    endpoint: String,
    redirect: String,
    server: tokio::task::JoinHandle<()>,
}
impl Fixture {
    async fn new(delay: Duration, status: StatusCode, omit_refresh: bool) -> Self {
        let f = Self::untrusted(delay, status, omit_refresh).await;
        f.store.allow_loopback_account_origin(&f.endpoint).unwrap();
        f
    }
    async fn untrusted(delay: Duration, status: StatusCode, omit_refresh: bool) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        // Assign unique callback ports because tests run concurrently and a released `:0` port
        // can be reused before the OAuth listener binds it.
        let port = loop {
            let candidate = NEXT_CALLBACK_PORT.fetch_add(1, Ordering::Relaxed);
            if let Ok(listener) = std::net::TcpListener::bind(("127.0.0.1", candidate)) {
                drop(listener);
                break candidate;
            }
        };
        let redirect = format!("http://127.0.0.1:{port}/oauth/callback");
        store.write("cloud-accounts",&json!({"ali":{"accountScope":"30df3ce9-f009-448d-a926-cc16ed69e7d6","clientId":"own-client","redirectUri":redirect,"refreshToken":"user-refresh","openRefreshToken":"open-refresh","custom":"keep"},"quark":{"cookie":"other-account"}})).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/", listener.local_addr().unwrap());
        let data = Arc::new(StateData {
            calls: Mutex::new(Vec::new()),
            delay,
            status,
            omit_refresh,
        });
        let app = Router::new()
            .fallback(any(upstream))
            .with_state(data.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            _folder: folder,
            store,
            data,
            endpoint,
            redirect,
            server,
        }
    }
    async fn standard() -> Self {
        Self::new(Duration::ZERO, StatusCode::OK, false).await
    }
    fn oauth(&self, ttl: Duration) -> AliOauth {
        AliOauth::with_endpoint(self.store.clone(), &self.endpoint, ttl).unwrap()
    }
    fn values(&self) -> Value {
        self.store.read("cloud-accounts", Value::Null).unwrap()
    }
    fn state(&self) -> String {
        let calls = self.data.calls.lock().unwrap();
        let query = calls
            .iter()
            .find(|call| call.uri.path() == "/oauth/authorize")
            .unwrap()
            .uri
            .query()
            .unwrap();
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(key, _)| key == "state")
            .unwrap()
            .1
            .into_owned()
    }
    fn callback(&self, state: &str) -> String {
        format!("{}?state={state}&code=fixture-code", self.redirect)
    }
    async fn port_released(&self) {
        let port = Url::parse(&self.redirect).unwrap().port().unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(listener) =
                    tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await
                {
                    drop(listener);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("callback listener must close");
    }
    async fn token_started(&self) {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if self
                    .data
                    .calls
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|call| call.uri.path() == "/oauth/access_token")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("token endpoint must be called");
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
async fn upstream(
    State(data): State<Arc<StateData>>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> axum::response::Response {
    let body = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    let path = uri.path().to_owned();
    data.calls.lock().unwrap().push(Call { method, uri, body });
    if path == "/oauth/authorize" {
        return axum::Json(
            json!({"redirectUri":"https://www.alipan.com/applink/authorize?fixture=true"}),
        )
        .into_response();
    }
    if path == "/oauth/access_token" {
        tokio::time::sleep(data.delay).await;
        if data.status != StatusCode::OK {
            return (data.status, "private-upstream-error").into_response();
        }
        let mut response =
            json!({"access_token":"new-open-access","token_type":"Bearer","expires_in":3600});
        if !data.omit_refresh {
            response["refresh_token"] = json!("rotated-open-refresh");
        }
        return axum::Json(response).into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

#[tokio::test]
async fn saved_account_rejects_untrusted_endpoint_before_network() {
    let f = Fixture::untrusted(Duration::ZERO, StatusCode::OK, false).await;
    if let Ok(oauth) =
        AliOauth::with_endpoint(f.store.clone(), &f.endpoint, Duration::from_secs(30))
    {
        let result = oauth.refresh(&CancellationToken::new()).await;
        assert!(
            f.data.calls.lock().unwrap().is_empty(),
            "saved Open refresh token reached an untrusted endpoint"
        );
        assert!(result.is_err());
    }
    assert!(f.data.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn ali_oauth_pkce_callback_exchanges_once_and_closes_listener() {
    let f = Fixture::standard().await;
    let session = f
        .oauth(Duration::from_secs(2))
        .begin(&CancellationToken::new())
        .await
        .unwrap();
    assert!(
        session
            .url
            .starts_with("https://www.alipan.com/o/oauth/authorize?")
    );
    assert!(!session.url.contains("code_verifier"));
    let response =
        tokio::time::timeout(Duration::from_secs(1), reqwest::get(f.callback(&f.state())))
            .await
            .expect("callback server must accept while waiting")
            .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let page = response.text().await.unwrap();
    assert!(!page.contains("fixture-code"));
    assert!(!page.contains("new-open-access"));
    session.wait(&CancellationToken::new()).await.unwrap();
    f.port_released().await;
    {
        let calls = f.data.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].method, Method::GET);
        assert_eq!(calls[1].method, Method::POST);
        let query = url::form_urlencoded::parse(calls[0].uri.query().unwrap().as_bytes())
            .collect::<std::collections::HashMap<_, _>>();
        let verifier = calls[1].body["code_verifier"].as_str().unwrap();
        assert_eq!(verifier.len(), 60);
        assert_eq!(
            query["code_challenge"],
            URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
        );
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(query["scope"], "user:base,file:all:read");
        assert_eq!(query["client_id"], "own-client");
        assert_eq!(query["redirect_uri"], f.redirect);
        assert_eq!(
            calls[1].body,
            json!({"client_id":"own-client","grant_type":"authorization_code","code":"fixture-code","code_verifier":verifier})
        );
    }
    assert_eq!(f.values()["ali"]["openAccessToken"], "new-open-access");
    assert_eq!(
        f.values()["ali"]["openRefreshToken"],
        "rotated-open-refresh"
    );
    assert_eq!(f.values()["ali"]["refreshToken"], "user-refresh");
    assert_eq!(f.values()["quark"]["cookie"], "other-account");
    assert!(reqwest::get(f.callback(&f.state())).await.is_err());
}
#[tokio::test]
async fn ali_oauth_invalid_host_path_state_and_duplicates_do_not_consume_session() {
    let f = Fixture::standard().await;
    let session = f
        .oauth(Duration::from_secs(3))
        .begin(&CancellationToken::new())
        .await
        .unwrap();
    let state = f.state();
    let client = reqwest::Client::new();
    for address in [
        f.callback("wrong-state"),
        format!("{}?state={state}&state={state}&code=c", f.redirect),
        format!("{}?state={state}&code=c&code=d", f.redirect),
        format!("{}?state={state}&code=c&error=denied", f.redirect),
        format!("{}?state={state}&code=c&error=x&error=y", f.redirect),
        f.callback(&state).replace("/oauth/callback?", "/wrong?"),
    ] {
        assert_eq!(
            client.get(address).send().await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        client
            .get(f.callback(&state))
            .header("host", "localhost:9999")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        client
            .get(f.callback(&state))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    session.wait(&CancellationToken::new()).await.unwrap();
    assert_eq!(
        f.data
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| call.uri.path() == "/oauth/access_token")
            .count(),
        1
    );
}
#[tokio::test]
async fn ali_oauth_denied_callback_finishes_without_token_request() {
    let f = Fixture::standard().await;
    let session = f
        .oauth(Duration::from_secs(2))
        .begin(&CancellationToken::new())
        .await
        .unwrap();
    let response = reqwest::get(format!(
        "{}?state={}&error=access_denied",
        f.redirect,
        f.state()
    ))
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    drop(response);
    assert!(
        session
            .wait(&CancellationToken::new())
            .await
            .unwrap_err()
            .to_string()
            .contains("拒绝")
    );
    f.port_released().await;
    assert_eq!(f.data.calls.lock().unwrap().len(), 1);
}
#[tokio::test]
async fn ali_oauth_cancelled_token_exchange_does_not_save_late_response() {
    let f = Fixture::new(Duration::from_millis(200), StatusCode::OK, false).await;
    let session = f
        .oauth(Duration::from_secs(3))
        .begin(&CancellationToken::new())
        .await
        .unwrap();
    let address = f.callback(&f.state());
    let task = tokio::spawn(async move { reqwest::get(address).await });
    f.token_started().await;
    let before = f.values();
    session.cancel();
    assert!(session.wait(&CancellationToken::new()).await.is_err());
    let _ = task.await;
    f.port_released().await;
    assert_eq!(f.values(), before);
}
#[tokio::test]
async fn ali_oauth_cancel_timeout_and_drop_release_callback_port() {
    for mode in 0..3 {
        let f = Fixture::standard().await;
        let session = f
            .oauth(Duration::from_millis(80))
            .begin(&CancellationToken::new())
            .await
            .unwrap();
        let address = Url::parse(&f.redirect).unwrap();
        let mut stream =
            tokio::net::TcpStream::connect((address.host_str().unwrap(), address.port().unwrap()))
                .await
                .unwrap();
        stream
            .write_all(b"GET /oauth/callback HTTP/1.1\r\nHost:")
            .await
            .unwrap();
        if mode == 0 {
            session.cancel();
            assert!(
                session
                    .wait(&CancellationToken::new())
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("取消")
            );
        }
        if mode == 1 {
            assert!(
                session
                    .wait(&CancellationToken::new())
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("过期")
            );
        }
        drop(session);
        f.port_released().await;
        let mut bytes = Vec::new();
        assert!(
            tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut bytes))
                .await
                .is_ok(),
            "unfinished callback header must close when its session ends"
        );
        assert_eq!(f.data.calls.lock().unwrap().len(), 1);
        assert!(f.values()["ali"]["openAccessToken"].is_null());
    }
}
#[tokio::test]
async fn ali_oauth_callback_does_not_restore_cleared_or_replaced_credentials() {
    for change in 0..3 {
        let f = Fixture::new(Duration::from_millis(120), StatusCode::OK, false).await;
        let session = f
            .oauth(Duration::from_secs(3))
            .begin(&CancellationToken::new())
            .await
            .unwrap();
        let address = f.callback(&f.state());
        let callback = tokio::spawn(async move { reqwest::get(address).await.unwrap().status() });
        f.token_started().await;
        f.store
            .update("cloud-accounts", json!({}), |values| {
                if change == 0 {
                    values.as_object_mut().unwrap().remove("ali");
                } else if change == 1 {
                    values["ali"]["accountScope"] = json!("replacement-scope");
                } else {
                    values["ali"]["clientId"] = json!("replacement-client");
                }
                Ok(())
            })
            .unwrap();
        let before = f.values();
        assert_eq!(callback.await.unwrap(), StatusCode::BAD_REQUEST);
        assert!(session.wait(&CancellationToken::new()).await.is_err());
        assert_eq!(f.values(), before);
    }
}
#[tokio::test]
async fn ali_oauth_refresh_rotates_token_and_preserves_user_api_credentials() {
    let f = Fixture::standard().await;
    f.oauth(Duration::from_secs(2))
        .refresh(&CancellationToken::new())
        .await
        .unwrap();
    let calls = f.data.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].body,
        json!({"client_id":"own-client","grant_type":"refresh_token","refresh_token":"open-refresh"})
    );
    drop(calls);
    assert_eq!(f.values()["ali"]["openAccessToken"], "new-open-access");
    assert_eq!(
        f.values()["ali"]["openRefreshToken"],
        "rotated-open-refresh"
    );
    assert_eq!(f.values()["ali"]["refreshToken"], "user-refresh");
    assert_eq!(f.values()["ali"]["custom"], "keep");
}
#[tokio::test]
async fn ali_oauth_refresh_without_replacement_drops_single_use_refresh_token() {
    let f = Fixture::new(Duration::ZERO, StatusCode::OK, true).await;
    f.oauth(Duration::from_secs(2))
        .refresh(&CancellationToken::new())
        .await
        .unwrap();
    assert!(f.values()["ali"]["openRefreshToken"].is_null());
}
#[tokio::test]
async fn ali_oauth_failed_refresh_is_not_retried_and_does_not_echo_body() {
    let f = Fixture::new(Duration::ZERO, StatusCode::UNAUTHORIZED, false).await;
    let before = f.values();
    let error = f
        .oauth(Duration::from_secs(2))
        .refresh(&CancellationToken::new())
        .await
        .unwrap_err();
    assert!(!format!("{error:#}").contains("private-upstream-error"));
    assert_eq!(f.values(), before);
    assert_eq!(f.data.calls.lock().unwrap().len(), 1);
}
#[tokio::test]
async fn ali_oauth_refresh_result_is_rejected_after_clear_or_token_rotation() {
    for clear in [true, false] {
        let f = Fixture::new(Duration::from_millis(100), StatusCode::OK, false).await;
        let oauth = f.oauth(Duration::from_secs(2));
        let task = tokio::spawn(async move { oauth.refresh(&CancellationToken::new()).await });
        f.token_started().await;
        f.store
            .update("cloud-accounts", json!({}), |values| {
                if clear {
                    values.as_object_mut().unwrap().remove("ali");
                } else {
                    values["ali"]["openRefreshToken"] = json!("replacement-refresh");
                }
                Ok(())
            })
            .unwrap();
        let before = f.values();
        assert!(task.await.unwrap().is_err());
        assert_eq!(f.values(), before);
    }
}
#[tokio::test]
async fn ali_oauth_cancel_does_not_wait_for_another_refresh_to_unlock() {
    let busy = Fixture::new(Duration::from_millis(250), StatusCode::OK, false).await;
    let first = busy.oauth(Duration::from_secs(2));
    let task = tokio::spawn(async move { first.refresh(&CancellationToken::new()).await });
    busy.token_started().await;
    let waiting = Fixture::standard().await;
    let cancel = CancellationToken::new();
    let oauth = waiting.oauth(Duration::from_secs(2));
    let request = oauth.refresh(&cancel);
    tokio::pin!(request);
    tokio::select! {result=&mut request=>panic!("refresh unexpectedly completed: {result:?}"),_=tokio::time::sleep(Duration::from_millis(10))=>{}}
    cancel.cancel();
    assert!(
        tokio::time::timeout(Duration::from_millis(80), request)
            .await
            .expect("cancel must interrupt refresh lock wait")
            .is_err()
    );
    assert!(waiting.data.calls.lock().unwrap().is_empty());
    task.await.unwrap().unwrap();
}
#[tokio::test]
async fn ali_oauth_rejects_external_callback_and_broker_endpoints() {
    let f = Fixture::standard().await;
    for endpoint in [
        "https://api.xhofe.top/",
        "https://openapi.alipan.com.evil.invalid/",
        "https://user:secret@openapi.alipan.com/",
        "http://openapi.alipan.com/",
        "https://openapi.alipan.com/oauth/",
    ] {
        assert!(
            AliOauth::with_endpoint(f.store.clone(), endpoint, Duration::from_secs(1)).is_err()
        );
    }
    for address in [
        "https://source.invalid/callback",
        "http://localhost:8765/callback",
        "http://127.0.0.1/callback",
        "http://127.0.0.1:8765/callback?query=x",
    ] {
        f.store
            .update("cloud-accounts", json!({}), |values| {
                values["ali"]["redirectUri"] = json!(address);
                Ok(())
            })
            .unwrap();
        assert!(
            f.oauth(Duration::from_secs(1))
                .begin(&CancellationToken::new())
                .await
                .is_err()
        );
    }
    assert!(f.data.calls.lock().unwrap().is_empty());
}
