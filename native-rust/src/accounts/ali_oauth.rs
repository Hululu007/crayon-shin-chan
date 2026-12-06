// PKCE and token packet fields follow alibaba/aliyunpan-android-sdk
// 7a1f62c and alibaba/aliyunpan-ios-sdk 66cdb267, not an OAuth broker.
use super::{Accounts, Provider};
use crate::{model::now, session_listener::SessionListener, storage::Store};
use anyhow::{Context, Result, bail, ensure};
use axum::{
    Router,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::any,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::StreamExt;
use rand::RngCore;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    future::IntoFuture,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Semaphore, oneshot, watch};
use tokio_util::sync::CancellationToken;
use url::Url;

const ENDPOINT: &str = "https://openapi.alipan.com/";
const TTL: Duration = Duration::from_secs(10 * 60);
const SCOPES: &str = "user:base,file:all:read";
const MAX_RESPONSE: usize = 64 * 1024;
static REFRESH_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone)]
pub struct AliOauth {
    store: Arc<Store>,
    client: reqwest::Client,
    endpoint: Url,
    sessions: Arc<Semaphore>,
    ttl: Duration,
}

/// The verifier and callback code never leave the Rust session.
pub struct AliAuthorization {
    pub session_id: String,
    pub url: String,
    pub expires_at: u64,
    completion: watch::Receiver<Option<std::result::Result<(), String>>>,
    cancel: CancellationToken,
}
impl AliAuthorization {
    pub fn cancel(&self) {
        self.cancel.cancel();
    }
    pub async fn wait(&self, cancel: &CancellationToken) -> Result<()> {
        let mut completion = self.completion.clone();
        let mut cancelled = false;
        loop {
            if let Some(result) = completion.borrow().clone() {
                return result.map_err(anyhow::Error::msg);
            }
            tokio::select! {
                _ = cancel.cancelled(), if !cancelled => { self.cancel(); cancelled = true; }
                result = completion.changed() => { result.context("Ali 授权会话已结束")?; }
            }
        }
    }
}
impl Drop for AliAuthorization {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Clone)]
struct Config {
    scope: String,
    client_id: String,
    redirect: Url,
}
struct Pending {
    config: Config,
    state: String,
    verifier: String,
}
struct Callback {
    oauth: AliOauth,
    pending: Mutex<Option<Pending>>,
    path: String,
    host: String,
    cancel: CancellationToken,
    result: Mutex<Option<oneshot::Sender<std::result::Result<(), String>>>>,
}

impl AliOauth {
    pub fn new(store: Arc<Store>) -> Result<Self> {
        Self::with_endpoint(store, ENDPOINT, TTL)
    }
    /// Local endpoint overrides require an explicit process-local Store grant.
    pub fn with_endpoint(store: Arc<Store>, endpoint: &str, ttl: Duration) -> Result<Self> {
        let endpoint = Url::parse(endpoint).context("Ali Open 授权端点无效")?;
        ensure!(
            endpoint.username().is_empty()
                && endpoint.password().is_none()
                && endpoint.query().is_none()
                && endpoint.fragment().is_none()
                && endpoint.path() == "/"
                && ((endpoint.scheme() == "https"
                    && endpoint.port().is_none()
                    && matches!(
                        endpoint.host_str(),
                        Some("openapi.alipan.com" | "open.aliyundrive.com")
                    ))
                    || (endpoint.scheme() == "http"
                        && endpoint.host_str() == Some("127.0.0.1")
                        && endpoint.port().is_some())),
            "Ali Open 授权仅允许官方端点或本机测试端点"
        );
        store.authorize_account_endpoint(
            &endpoint,
            &["openapi.alipan.com", "open.aliyundrive.com"],
        )?;
        ensure!(!ttl.is_zero() && ttl <= TTL, "Ali 授权会话时限无效");
        Ok(Self {
            store,
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(10))
                .build()?,
            endpoint,
            sessions: Arc::new(Semaphore::new(4)),
            ttl,
        })
    }
    fn config(&self) -> Result<(Config, Value)> {
        let accounts = Accounts::new(self.store.clone());
        let account = accounts.credentials(Provider::Ali)?;
        let client_id = scalar(&account, "clientId", 256)?;
        ensure!(
            !client_id.is_empty() && !client_id.chars().any(char::is_whitespace),
            "Ali AuthRequired：请填写自己的官方应用 clientId"
        );
        let redirect = redirect(&scalar(&account, "redirectUri", 8192)?)?;
        let scope = scalar(&account, "accountScope", 64)?;
        ensure!(
            uuid::Uuid::parse_str(&scope).is_ok_and(|id| id.to_string() == scope),
            "Ali 账号未初始化，请重新保存账号设置"
        );
        Ok((
            Config {
                scope,
                client_id,
                redirect,
            },
            account,
        ))
    }
    pub async fn begin(&self, cancel: &CancellationToken) -> Result<AliAuthorization> {
        ensure!(!cancel.is_cancelled(), "Ali 授权已取消");
        let (config, _) = self.config()?;
        let permit = self
            .sessions
            .clone()
            .try_acquire_owned()
            .context("Ali 同时授权会话超过4个")?;
        let port = config
            .redirect
            .port()
            .context("Ali 回调必须有明确的非默认端口")?;
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .context("Ali 本机回调端口无法绑定")?;
        let verifier = random_hex();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let state = random_hex();
        let mut address = self.endpoint.join("oauth/authorize")?;
        address
            .query_pairs_mut()
            .append_pair("client_id", &config.client_id)
            .append_pair("redirect_uri", config.redirect.as_str())
            .append_pair("scope", SCOPES)
            .append_pair("response_type", "code")
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state)
            .append_pair("source", "appLink");
        let value = self
            .request(reqwest::Method::GET, address, None, cancel)
            .await?;
        let url = authorize_url(&scalar(&value, "redirectUri", 16 * 1024)?)?;
        let stop = CancellationToken::new();
        let (result_tx, result_rx) = oneshot::channel();
        let callback = Arc::new(Callback {
            oauth: self.clone(),
            path: config.redirect.path().to_owned(),
            host: format!("127.0.0.1:{port}"),
            pending: Mutex::new(Some(Pending {
                config,
                state,
                verifier,
            })),
            cancel: stop.clone(),
            result: Mutex::new(Some(result_tx)),
        });
        let app = Router::new()
            .fallback(any(callback_request))
            .with_state(callback.clone());
        let (completion_tx, completion) = watch::channel(None);
        let caller = cancel.clone();
        let task_cancel = stop.clone();
        let ttl = self.ttl;
        tokio::spawn(async move {
            let shutdown = CancellationToken::new();
            let connections = CancellationToken::new();
            let listener = SessionListener::new(listener, connections.clone());
            let server = axum::serve(listener, app)
                .with_graceful_shutdown(shutdown.clone().cancelled_owned())
                .into_future();
            tokio::pin!(server);
            let (result, stopped) = tokio::select! {
                result = result_rx => (result.unwrap_or_else(|_| Err("Ali 授权回调已关闭".into())), false),
                _ = task_cancel.cancelled() => (Err("Ali 授权已取消".into()), false),
                _ = caller.cancelled() => (Err("Ali 授权已取消".into()), false),
                _ = tokio::time::sleep(ttl) => (Err("Ali 授权会话已过期".into()), false),
                result = &mut server => (Err(match result { Ok(()) => "Ali 本机回调监听已结束".into(), Err(error) => format!("Ali 本机回调监听失败：{error}") }), true),
            };
            task_cancel.cancel();
            callback
                .pending
                .lock()
                .expect("Ali PKCE session lock")
                .take();
            shutdown.cancel();
            if !stopped
                && tokio::time::timeout(Duration::from_secs(2), &mut server)
                    .await
                    .is_err()
            {
                connections.cancel();
                let _ = server.await;
            }
            drop(permit);
            completion_tx.send_replace(Some(result));
        });
        Ok(AliAuthorization {
            session_id: uuid::Uuid::new_v4().to_string(),
            url,
            expires_at: now().saturating_add(self.ttl.as_millis() as u64),
            completion,
            cancel: stop,
        })
    }
    pub async fn refresh(&self, cancel: &CancellationToken) -> Result<()> {
        let (config, _) = self.config()?;
        self.refresh_scoped(&config.scope, cancel).await
    }
    pub(crate) async fn refresh_scoped(
        &self,
        scope: &str,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let _gate = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Ali 授权刷新已取消"),
            gate = REFRESH_GATE.lock() => gate,
        };
        ensure!(!cancel.is_cancelled(), "Ali 授权刷新已取消");
        let (config, account) = self.config()?;
        ensure!(
            config.scope == scope,
            "Ali 账号已清除或切换，旧授权刷新已停止"
        );
        let refresh = scalar(&account, "openRefreshToken", MAX_RESPONSE)?;
        ensure!(
            !refresh.is_empty(),
            "Ali AuthRequired：官方 Open token 不能刷新，请重新授权"
        );
        let response = self.request(reqwest::Method::POST, self.endpoint.join("oauth/access_token")?, Some(json!({"client_id":config.client_id,"grant_type":"refresh_token","refresh_token":refresh})), cancel).await?;
        self.save(&config, &response, Some(&refresh))
    }
    async fn exchange(
        &self,
        pending: Pending,
        code: &str,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let body = json!({"client_id":pending.config.client_id,"grant_type":"authorization_code","code":code,"code_verifier":pending.verifier});
        let value = self
            .request(
                reqwest::Method::POST,
                self.endpoint.join("oauth/access_token")?,
                Some(body),
                cancel,
            )
            .await?;
        self.save(&pending.config, &value, None)
    }
    fn save(&self, config: &Config, value: &Value, refresh: Option<&str>) -> Result<()> {
        let access = scalar(value, "access_token", MAX_RESPONSE)?;
        let replacement = scalar(value, "refresh_token", MAX_RESPONSE)?;
        let kind = scalar(value, "token_type", 32)?;
        ensure!(
            !access.is_empty() && !access.chars().any(char::is_whitespace),
            "Ali 授权没有返回有效访问 token"
        );
        ensure!(
            kind.is_empty() || kind.eq_ignore_ascii_case("Bearer"),
            "Ali 授权 token_type 无效"
        );
        let seconds = value["expires_in"]
            .as_u64()
            .filter(|seconds| *seconds > 0 && *seconds <= 31_536_000)
            .context("Ali 授权有效期无效")?;
        self.store.update("cloud-accounts", json!({}), |values| {
            let account = values
                .get_mut("ali")
                .and_then(Value::as_object_mut)
                .context("Ali 账号已清除，授权结果未保存")?;
            ensure!(
                account.get("accountScope").and_then(Value::as_str) == Some(config.scope.as_str())
                    && account.get("clientId").and_then(Value::as_str)
                        == Some(config.client_id.as_str())
                    && account.get("redirectUri").and_then(Value::as_str)
                        == Some(config.redirect.as_str()),
                "Ali 账号或应用配置已切换，授权结果未保存"
            );
            if let Some(refresh) = refresh {
                ensure!(
                    account.get("openRefreshToken").and_then(Value::as_str) == Some(refresh),
                    "Ali Open token 已更新，旧刷新结果未保存"
                );
            }
            account.insert("openAccessToken".into(), json!(access));
            account.insert("openTokenType".into(), json!("Bearer"));
            account.insert(
                "openExpiresAt".into(),
                json!(now().saturating_add(seconds * 1000)),
            );
            if replacement.is_empty() {
                account.remove("openRefreshToken");
            } else {
                account.insert("openRefreshToken".into(), json!(replacement));
            }
            account.insert("updatedAt".into(), json!(now()));
            Ok(())
        })
    }
    async fn request(
        &self,
        method: reqwest::Method,
        address: Url,
        body: Option<Value>,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        self.store.authorize_account_endpoint(
            &address,
            &["openapi.alipan.com", "open.aliyundrive.com"],
        )?;
        let operation = async {
            let mut request = self
                .client
                .request(method, address)
                .timeout(Duration::from_secs(30));
            if let Some(body) = body {
                request = request.json(&body);
            }
            let response = request.send().await.context("Ali 官方授权请求失败")?;
            let status = response.status().as_u16();
            ensure!(status == 200, "Ali AuthRequired：官方授权 HTTP {status}");
            ensure!(
                response
                    .content_length()
                    .is_none_or(|length| length <= MAX_RESPONSE as u64),
                "Ali 授权响应过大"
            );
            let mut stream = response.bytes_stream();
            let mut bytes = Vec::new();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.context("Ali 授权响应读取失败")?;
                ensure!(
                    chunk.len() <= MAX_RESPONSE.saturating_sub(bytes.len()),
                    "Ali 授权响应过大"
                );
                bytes.extend_from_slice(&chunk);
            }
            serde_json::from_slice(&bytes).context("Ali 授权响应不是合法 JSON")
        };
        tokio::select! {biased;_=cancel.cancelled()=>bail!("Ali 授权请求已取消"),result=operation=>result}
    }
}

fn scalar(value: &Value, key: &str, max: usize) -> Result<String> {
    let value = match value.get(key) {
        None | Some(Value::Null) => "",
        Some(Value::String(value)) => value,
        _ => bail!("Ali 授权字段 {key} 必须为文本"),
    };
    ensure!(
        value.len() <= max && !value.chars().any(char::is_control),
        "Ali 授权字段 {key} 无效"
    );
    Ok(value.to_owned())
}
fn redirect(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).context("Ali 回调地址无效")?;
    ensure!(
        url.scheme() == "http"
            && url.host_str() == Some("127.0.0.1")
            && url.port().is_some_and(|port| port > 0)
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && !raw.contains('\\'),
        "Ali 桌面回调需要已登记的 http://127.0.0.1:明确端口/路径"
    );
    Ok(url)
}
fn authorize_url(raw: &str) -> Result<String> {
    let mut url = Url::parse(raw).context("Ali 官方授权跳转地址无效")?;
    ensure!(
        url.scheme() == "https"
            && matches!(
                url.host_str(),
                Some("www.alipan.com" | "alipan.com" | "www.aliyundrive.com")
            )
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && matches!(url.path(), "/applink/authorize" | "/o/oauth/authorize"),
        "Ali 拒绝非官方授权跳转"
    );
    if url.path() == "/applink/authorize" {
        url.set_path("/o/oauth/authorize");
        url.query_pairs_mut().append_pair("source", "app_link");
    }
    Ok(url.to_string())
}
fn random_hex() -> String {
    let mut bytes = [0_u8; 30];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
async fn callback_request(
    State(callback): State<Arc<Callback>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let denied = || {
        (
            StatusCode::BAD_REQUEST,
            [("cache-control", "no-store")],
            "Invalid authorization callback",
        )
            .into_response()
    };
    if method != Method::GET
        || uri.path() != callback.path
        || headers.get("host").and_then(|value| value.to_str().ok()) != Some(callback.host.as_str())
    {
        return denied();
    }
    let query = uri.query().unwrap_or("");
    if query.len() > 8192 {
        return denied();
    }
    let pairs = url::form_urlencoded::parse(query.as_bytes()).collect::<Vec<_>>();
    if ["state", "code", "error"]
        .iter()
        .any(|key| pairs.iter().filter(|(name, _)| name == key).count() > 1)
    {
        return denied();
    }
    let one = |key: &str| {
        let mut values = pairs
            .iter()
            .filter(|(name, _)| name == key)
            .map(|(_, value)| value.as_ref());
        let first = values.next();
        if values.next().is_some() { None } else { first }
    };
    let Some(state) = one("state") else {
        return denied();
    };
    let pending = {
        let mut pending = callback.pending.lock().expect("Ali PKCE session lock");
        if pending
            .as_ref()
            .is_none_or(|pending| pending.state != state)
        {
            return denied();
        }
        let code = one("code");
        let error = one("error");
        if code.is_some() == error.is_some()
            || code.is_some_and(|code| {
                code.is_empty() || code.len() > 4096 || code.chars().any(char::is_control)
            })
            || error.is_some_and(|error| {
                error.is_empty() || error.len() > 4096 || error.chars().any(char::is_control)
            })
        {
            return denied();
        }
        pending.take().expect("checked pending session")
    };
    let result = if one("error").is_some() {
        Err(anyhow::anyhow!("Ali 授权被用户拒绝"))
    } else {
        callback
            .oauth
            .exchange(
                pending,
                one("code").expect("validated callback code"),
                &callback.cancel,
            )
            .await
    };
    let succeeded = result.is_ok();
    if let Some(sender) = callback
        .result
        .lock()
        .expect("Ali callback result lock")
        .take()
    {
        let _ = sender.send(result.map_err(|error| error.to_string()));
    }
    (
        if succeeded {
            StatusCode::OK
        } else {
            StatusCode::BAD_REQUEST
        },
        [
            ("cache-control", "no-store"),
            ("referrer-policy", "no-referrer"),
        ],
        if succeeded {
            "Authorization completed. You can close this window."
        } else {
            "Authorization failed. Return to the app."
        },
    )
        .into_response()
}
