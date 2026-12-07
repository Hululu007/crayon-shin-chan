use super::{Accounts, Provider};
use crate::{model::now, session_listener::SessionListener, storage::Store};
use anyhow::{Context, Result, bail, ensure};
use axum::{
    Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
};
use dioxus::prelude::*;
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha2::Sha256;
use std::{
    collections::HashMap,
    future::IntoFuture,
    net::Ipv4Addr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Semaphore, oneshot, watch};
use tokio_util::sync::CancellationToken;

const MAX_FORM_BYTES: usize = 64 * 1024;
const MAX_REQUESTS: usize = 32;
const MAX_TTL: Duration = Duration::from_secs(10 * 60);
const BODY_TIMEOUT: Duration = Duration::from_secs(5);
const PROVIDERS: [Provider; 4] = [Provider::Ali, Provider::Quark, Provider::Uc, Provider::Bili];
static SESSION_GATE: Semaphore = Semaphore::const_new(1);
type TokenVerifier = Hmac<Sha256>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PushAuthorizationStatus {
    Waiting,
    Completed,
    Cancelled,
    Expired,
    Failed,
}

/// A user-started, one-use listener. Dropping the handle cancels the listener.
pub struct PushAuthorization {
    pub url: String,
    pub expires_at: u64,
    completion: watch::Receiver<PushAuthorizationStatus>,
    state: Arc<Session>,
}
impl PushAuthorization {
    pub async fn begin(store: Arc<Store>, bind: Ipv4Addr, ttl: Duration) -> Result<Self> {
        ensure!(
            valid_bind(bind),
            "推送授权仅允许本机或明确的私有局域网 IPv4 地址"
        );
        ensure!(
            !ttl.is_zero() && ttl <= MAX_TTL,
            "推送授权时限必须在10分钟内"
        );
        let permit = SESSION_GATE
            .try_acquire()
            .context("已有推送授权会话，请先取消或等待结束")?;
        let listener = tokio::net::TcpListener::bind((bind, 0))
            .await
            .context("推送授权监听无法绑定所选地址")?;
        let host = listener
            .local_addr()
            .context("推送授权监听地址不可用")?
            .to_string();
        let mut key = [0_u8; 32];
        rand::rngs::OsRng
            .try_fill_bytes(&mut key)
            .context("无法生成安全的推送授权令牌")?;
        let mut verifier =
            <TokenVerifier as Mac>::new_from_slice(&key).context("推送授权令牌生成失败")?;
        verifier.update(b"crayon-push-authorization-v1");
        let token = verifier
            .clone()
            .finalize()
            .into_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let accounts = Accounts::new(store);
        let scopes = PROVIDERS
            .into_iter()
            .map(|provider| Ok((provider.key(), accounts.scope(provider)?)))
            .collect::<Result<HashMap<_, _>>>()?;
        let deadline = tokio::time::Instant::now() + ttl;
        let (result_tx, result_rx) = oneshot::channel();
        let state = Arc::new(Session {
            accounts,
            scopes,
            verifier,
            host: host.clone(),
            deadline,
            requests: AtomicUsize::new(0),
            gate: Mutex::new(Submission { terminal: None }),
            stop: CancellationToken::new(),
            result: Mutex::new(Some(result_tx)),
        });
        let app = Router::new()
            .fallback(any(authorize_request))
            .with_state(state.clone());
        let (completion_tx, completion) = watch::channel(PushAuthorizationStatus::Waiting);
        let task_state = state.clone();
        tokio::spawn(async move {
            let status = {
                let shutdown = CancellationToken::new();
                let connections = CancellationToken::new();
                let listener = SessionListener::new(listener, connections.clone());
                let server = axum::serve(listener, app)
                    .with_graceful_shutdown(shutdown.clone().cancelled_owned())
                    .into_future();
                tokio::pin!(server);
                let (status, stopped) = tokio::select! {
                    biased;
                    result = result_rx => (result.unwrap_or(PushAuthorizationStatus::Failed), false),
                    _ = task_state.stop.cancelled() => (PushAuthorizationStatus::Cancelled, false),
                    _ = tokio::time::sleep_until(deadline) => (PushAuthorizationStatus::Expired, false),
                    _ = &mut server => (PushAuthorizationStatus::Failed, true),
                };
                let status = task_state.terminate(status);
                shutdown.cancel();
                if !stopped
                    && tokio::time::timeout(Duration::from_secs(2), &mut server)
                        .await
                        .is_err()
                {
                    connections.cancel();
                    let _ = server.await;
                }
                status
            };
            drop(permit);
            completion_tx.send_replace(status);
        });
        Ok(Self {
            url: format!("http://{host}/authorize/{token}"),
            expires_at: now().saturating_add(ttl.as_millis() as u64),
            completion,
            state,
        })
    }
    pub fn status(&self) -> PushAuthorizationStatus {
        *self.completion.borrow()
    }
    pub fn cancel(&self) {
        self.state.terminate(PushAuthorizationStatus::Cancelled);
    }
    pub async fn wait(&self, cancel: &CancellationToken) -> Result<()> {
        let mut completion = self.completion.clone();
        let mut cancelled = false;
        loop {
            match *completion.borrow() {
                PushAuthorizationStatus::Completed => return Ok(()),
                PushAuthorizationStatus::Cancelled => bail!("推送授权已取消"),
                PushAuthorizationStatus::Expired => bail!("推送授权已过期"),
                PushAuthorizationStatus::Failed => bail!("推送授权未完成，凭据未更新"),
                PushAuthorizationStatus::Waiting => {}
            }
            tokio::select! {
                _ = cancel.cancelled(), if !cancelled => { self.cancel(); cancelled = true; }
                result = completion.changed() => { result.context("推送授权监听已结束")?; }
            }
        }
    }
}
impl Drop for PushAuthorization {
    fn drop(&mut self) {
        self.cancel();
    }
}

struct Submission {
    terminal: Option<PushAuthorizationStatus>,
}
struct Session {
    accounts: Accounts,
    scopes: HashMap<&'static str, String>,
    verifier: TokenVerifier,
    host: String,
    deadline: tokio::time::Instant,
    requests: AtomicUsize,
    gate: Mutex<Submission>,
    stop: CancellationToken,
    result: Mutex<Option<oneshot::Sender<PushAuthorizationStatus>>>,
}
impl Session {
    fn terminate(&self, status: PushAuthorizationStatus) -> PushAuthorizationStatus {
        let terminal = match self.gate.lock() {
            Ok(mut gate) => *gate.terminal.get_or_insert(status),
            Err(_) => PushAuthorizationStatus::Failed,
        };
        self.finish(terminal);
        self.stop.cancel();
        terminal
    }
    fn finish(&self, status: PushAuthorizationStatus) {
        if let Ok(mut result) = self.result.lock()
            && let Some(result) = result.take()
        {
            let _ = result.send(status);
        }
    }
    fn commit(&self, provider: Provider, credential: &str) -> Result<()> {
        // Cancellation and the synchronous store commit share a linearization point.
        let mut gate = self
            .gate
            .lock()
            .map_err(|_| anyhow::anyhow!("推送授权状态不可用"))?;
        ensure!(
            gate.terminal.is_none()
                && !self.stop.is_cancelled()
                && tokio::time::Instant::now() < self.deadline,
            "推送授权已结束"
        );
        let result = self
            .scopes
            .get(provider.key())
            .context("推送授权服务不受支持")
            .and_then(|scope| {
                self.accounts
                    .set_primary_scoped(provider, credential, scope)
            });
        let status = if result.is_ok() {
            PushAuthorizationStatus::Completed
        } else {
            PushAuthorizationStatus::Failed
        };
        gate.terminal = Some(status);
        drop(gate);
        self.finish(status);
        result
    }
    fn authenticates(&self, path: &str) -> bool {
        let Some(token) = path.strip_prefix("/authorize/") else {
            return false;
        };
        if token.len() != 64 {
            return false;
        }
        let mut decoded = [0_u8; 32];
        for (index, pair) in token.as_bytes().as_chunks::<2>().0.iter().enumerate() {
            let (Some(high), Some(low)) = (hex(pair[0]), hex(pair[1])) else {
                return false;
            };
            decoded[index] = high * 16 + low;
        }
        self.verifier.clone().verify_slice(&decoded).is_ok()
    }
}
fn valid_bind(bind: Ipv4Addr) -> bool {
    bind == Ipv4Addr::LOCALHOST || bind.is_private()
}
fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
fn same_origin(headers: &HeaderMap, host: &str) -> bool {
    let origin = format!("http://{host}");
    headers.get_all("host").iter().count() == 1
        && headers.get("host").and_then(|value| value.to_str().ok()) == Some(host)
        && headers.get_all("origin").iter().count() <= 1
        && headers
            .get("origin")
            .is_none_or(|value| value.to_str().ok() == Some(origin.as_str()))
        && headers.get("sec-fetch-site").is_none_or(|value| {
            value
                .to_str()
                .is_ok_and(|value| matches!(value, "same-origin" | "none"))
        })
        && headers
            .iter()
            .map(|(name, value)| name.as_str().len() + value.as_bytes().len())
            .sum::<usize>()
            <= 8192
}
fn form_type(headers: &HeaderMap) -> bool {
    if headers.get_all("content-type").iter().count() != 1 {
        return false;
    }
    let Some(value) = headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let mut parts = value.split(';').map(str::trim);
    parts
        .next()
        .is_some_and(|part| part.eq_ignore_ascii_case("application/x-www-form-urlencoded"))
        && parts.all(|part| part.eq_ignore_ascii_case("charset=utf-8"))
}
async fn authorize_request(State(state): State<Arc<Session>>, request: Request) -> Response {
    if state.requests.fetch_add(1, Ordering::Relaxed) >= MAX_REQUESTS {
        state.terminate(PushAuthorizationStatus::Failed);
        return response(
            StatusCode::TOO_MANY_REQUESTS,
            "请求次数超过限额，请重新开启授权",
            false,
        );
    }
    let uri = request.uri();
    if uri.query().is_some()
        || uri.scheme().is_some()
        || uri.authority().is_some()
        || !state.authenticates(uri.path())
        || !same_origin(request.headers(), &state.host)
    {
        return response(StatusCode::FORBIDDEN, "授权请求无效", false);
    }
    if state.stop.is_cancelled() || tokio::time::Instant::now() >= state.deadline {
        return response(StatusCode::GONE, "授权已结束", false);
    }
    if request.method() == Method::GET {
        return response(StatusCode::OK, &render_form(uri.path()), true);
    }
    if request.method() != Method::POST {
        return response(
            StatusCode::METHOD_NOT_ALLOWED,
            "仅支持打开表单或提交授权",
            false,
        );
    }
    if !form_type(request.headers()) {
        return response(StatusCode::UNSUPPORTED_MEDIA_TYPE, "仅支持表单提交", false);
    }
    if request
        .headers()
        .get("content-length")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length > MAX_FORM_BYTES as u64)
    {
        return response(StatusCode::PAYLOAD_TOO_LARGE, "授权内容过大", false);
    }
    let body = tokio::select! {
        biased;
        _ = state.stop.cancelled() => return response(StatusCode::GONE,"授权已结束",false),
        result = tokio::time::timeout(BODY_TIMEOUT,to_bytes(request.into_body(),MAX_FORM_BYTES)) => match result {
            Ok(Ok(body)) => body,
            Ok(Err(_)) => return response(StatusCode::PAYLOAD_TOO_LARGE,"授权内容不可读取或过大",false),
            Err(_) => return response(StatusCode::REQUEST_TIMEOUT,"授权提交读取超时",false),
        }
    };
    let Ok((provider, credential)) = parse_form(&body) else {
        return response(StatusCode::BAD_REQUEST, "授权内容无效", false);
    };
    match state.commit(provider, &credential) {
        Ok(()) => response(StatusCode::OK, "授权已保存，请返回桌面应用", false),
        Err(_) => response(
            StatusCode::CONFLICT,
            "账号或授权会话已变更，凭据未保存",
            false,
        ),
    }
}
fn decode_form(value: &[u8]) -> Result<String> {
    let mut output = Vec::with_capacity(value.len());
    let mut index = 0;
    while index < value.len() {
        match value[index] {
            b'+' => output.push(b' '),
            b'%' => {
                let high = value
                    .get(index + 1)
                    .copied()
                    .and_then(hex)
                    .context("表单编码无效")?;
                let low = value
                    .get(index + 2)
                    .copied()
                    .and_then(hex)
                    .context("表单编码无效")?;
                output.push(high * 16 + low);
                index += 2;
            }
            byte => output.push(byte),
        }
        index += 1;
    }
    String::from_utf8(output).context("表单不是有效 UTF-8")
}
fn parse_form(body: &[u8]) -> Result<(Provider, String)> {
    let mut provider = None;
    let mut credential = None;
    for field in body.split(|byte| *byte == b'&') {
        let Some(index) = field.iter().position(|byte| *byte == b'=') else {
            bail!("表单字段无效");
        };
        let key = decode_form(&field[..index])?;
        let value = decode_form(&field[index + 1..])?;
        match key.as_str() {
            "provider" if provider.is_none() => provider = Some(value),
            "credential" if credential.is_none() => credential = Some(value),
            _ => bail!("表单包含未知或重复字段"),
        }
    }
    let provider = provider.context("缺少服务")?;
    let provider = PROVIDERS
        .into_iter()
        .find(|candidate| candidate.key() == provider)
        .context("服务不受支持")?;
    let credential = credential.context("缺少凭据")?;
    ensure!(
        !credential.trim().is_empty()
            && credential.len() <= MAX_FORM_BYTES
            && !credential.chars().any(char::is_control),
        "凭据无效"
    );
    ensure!(
        !url::Url::parse(credential.trim())
            .is_ok_and(|url| matches!(url.scheme(), "http" | "https")),
        "请直接填写凭据，不接受远程地址"
    );
    Ok((provider, credential))
}
fn response(status: StatusCode, body: &str, html: bool) -> Response {
    (
        status,
        [
            (
                "content-type",
                if html {
                    "text/html; charset=utf-8"
                } else {
                    "text/plain; charset=utf-8"
                },
            ),
            ("cache-control", "no-store"),
            ("referrer-policy", "no-referrer"),
            ("x-content-type-options", "nosniff"),
            ("x-frame-options", "DENY"),
            (
                "content-security-policy",
                "default-src 'none'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
            ),
        ],
        body.to_owned(),
    )
        .into_response()
}
fn render_form(path: &str) -> String {
    let content = dioxus_ssr::render_element(rsx! {
            head { meta { charset: "utf-8" } meta { name: "viewport", content: "width=device-width, initial-scale=1" } title { "蜡笔小新 · 临时账号授权" } }
            body { main {
                h1 { "临时账号授权" }
                p { "仅在你信任的本机或局域网中提交。凭据只保存到当前桌面应用；此链接提交一次后关闭，最迟10分钟失效。" }
                form { method: "post", action: "{path}", autocomplete: "off",
                    label { r#for: "provider", "账号服务" }
                    select { id: "provider", name: "provider",
                        for provider in PROVIDERS { option { value: provider.key(), "{provider.label()}" } }
                    }
                    label { r#for: "credential", "Cookie 或阿里刷新 Token" }
                    input { id: "credential", name: "credential", r#type: "password", autocomplete: "off", required: true, maxlength: "65536" }
                    button { r#type: "submit", "保存授权" }
                }
            } }
    });
    format!("<!doctype html><html lang=\"zh-CN\">{content}</html>")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_private_interfaces_are_allowed_but_unspecified_public_and_link_local_are_not() {
        for bind in [
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::new(10, 0, 0, 4),
            Ipv4Addr::new(172, 16, 0, 4),
            Ipv4Addr::new(192, 168, 1, 4),
        ] {
            assert!(valid_bind(bind));
        }
        for bind in [
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::BROADCAST,
            Ipv4Addr::new(127, 0, 0, 2),
            Ipv4Addr::new(169, 254, 1, 4),
            Ipv4Addr::new(172, 15, 0, 4),
            Ipv4Addr::new(192, 0, 2, 4),
        ] {
            assert!(!valid_bind(bind));
        }
    }
}
