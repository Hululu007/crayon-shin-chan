// Translated from the installed Ali DEX (JAR SHA-256
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f).
// Share-preview is an additional direct protocol; it does not imply anonymous
// availability on the current service or replace the account/Open API path.
use super::*;
use crate::{
    accounts::{Accounts, Provider, ali_oauth::AliOauth},
    model::now,
    storage::Store,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, sync::LazyLock};

pub(super) const DEFAULT_ROOT: &str = "https://api.aliyundrive.com/";
pub(super) const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/117.0.0.0 Safari/537.36";
const MAX_ITEMS: usize = 20_000;
const MAX_FIELD: usize = 8192;
const MAX_TOKEN: usize = 64 * 1024;
const PLAY_TOKEN: &str = "ali-play:";
const MAX_SHARES: usize = 64;
const MAX_DEPTH: usize = 64;

#[derive(Clone)]
struct ShareToken {
    value: String,
    expires: u64,
}
#[derive(Default)]
struct State {
    tokens: HashMap<String, ShareToken>,
    drives: HashMap<String, String>,
    downloads: HashMap<String, String>,
    media: HashMap<String, MediaEntry>,
}
#[derive(Clone, Default)]
struct MediaEntry {
    url: String,
    resources: HashMap<String, Resource>,
}
#[derive(Clone)]
struct Resource {
    path: Vec<usize>,
    playlist: bool,
}
struct Link {
    url: Url,
    playlist: bool,
}
#[derive(Debug)]
struct PlaylistStatus(u16);
impl std::fmt::Display for PlaylistStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Ali 预览清单 HTTP {}", self.0)
    }
}
impl std::error::Error for PlaylistStatus {}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Target {
    kind: String,
    share_id: String,
    file_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    template_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subtitle_index: Option<u32>,
}
impl Target {
    fn key(&self) -> String {
        serde_json::to_string(self).expect("Ali target is serializable")
    }
    fn validate(&self) -> Result<()> {
        identifier(&self.share_id)?;
        identifier(&self.file_id)?;
        if !matches!(
            self.kind.as_str(),
            "preview" | "open" | "share" | "subtitle" | "previewSubtitle"
        ) {
            bail!("Ali 媒体类型不受支持");
        }
        if self.kind == "preview" {
            identifier(&self.template_id)?;
        } else if !self.template_id.is_empty() {
            bail!("Ali 非预览目标不能含清晰度");
        }
        if self.kind == "previewSubtitle" {
            if self.subtitle_index.is_none_or(|index| index >= 64) {
                bail!("Ali 预览字幕下标必须为0到63");
            }
        } else if self.subtitle_index.is_some() {
            bail!("Ali 非预览字幕目标不能含字幕下标");
        }
        Ok(())
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Subtitle {
    name: String,
    extension: String,
    file_id: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlayId {
    share_id: String,
    file_id: String,
    #[serde(default)]
    subtitles: Vec<Subtitle>,
}
struct File {
    id: String,
    name: String,
    parent: String,
    size: u64,
    extension: String,
}

pub(super) struct Ali {
    root: Url,
    auth_root: Url,
    open_root: Url,
    user_root: Url,
    ext: String,
    accounts: Accounts,
    store: Arc<Store>,
    state: Mutex<State>,
    account_lock: Mutex<()>,
}
pub(super) fn field(value: &Value, key: &str) -> Result<String> {
    let value = match value.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(raw)) => raw.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => bail!("Ali 字段 {key} 必须为标量"),
    };
    if value.len() > MAX_FIELD || value.chars().any(|c| c == '\0') {
        bail!("Ali 字段 {key} 超过安全预算");
    }
    Ok(value)
}
fn rows<'a>(value: &'a Value, label: &str) -> Result<&'a [Value]> {
    let rows = value
        .as_array()
        .with_context(|| format!("Ali {label} 必须为数组"))?;
    if rows.len() > MAX_ITEMS {
        bail!("Ali {label} 超过数量预算");
    }
    Ok(rows)
}
fn identifier(raw: &str) -> Result<()> {
    if raw.is_empty() || raw.len() > MAX_FIELD || raw.chars().any(char::is_control) {
        bail!("Ali 标识为空或超过安全预算");
    }
    Ok(())
}
fn root(site: &Value, key: &str, default: &str) -> Result<Url> {
    let raw = site["native"][key].as_str().unwrap_or(default);
    let mut url = Url::parse(raw).context("Ali API 根地址无效")?;
    validate_url(&url)?;
    if url.query().is_some() || url.fragment().is_some() {
        bail!("Ali API 根地址不能带查询参数或片段");
    }
    if !url.path().ends_with('/') {
        url.set_path(&format!("{}/", url.path()));
    }
    Ok(url)
}
impl Ali {
    pub fn new(site: &Value, store: Arc<Store>) -> Result<Self> {
        let ext = match site.get("ext") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.trim().to_owned(),
            _ => bail!("Ali ext 必须为用户配置 token 字符串"),
        };
        if ext.len() > MAX_TOKEN || ext.chars().any(char::is_control) {
            bail!("Ali ext 过长或含控制字符");
        }
        Ok(Self {
            root: root(site, "baseUrl", DEFAULT_ROOT)?,
            auth_root: root(site, "authBaseUrl", "https://auth.aliyundrive.com/")?,
            open_root: root(site, "openBaseUrl", "https://openapi.alipan.com/")?,
            user_root: root(site, "userBaseUrl", "https://user.aliyundrive.com/")?,
            ext,
            accounts: Accounts::new(store.clone()),
            store,
            state: Mutex::new(State::default()),
            account_lock: Mutex::new(()),
        })
    }
    fn headers() -> Value {
        json!({"User-Agent":UA,"Referer":"https://www.aliyundrive.com/"})
    }
    async fn send(
        address: Url,
        headers: Value,
        method: reqwest::Method,
        body: Option<Value>,
        request: &mut Request<'_>,
    ) -> Result<(u16, Vec<u8>, String)> {
        let packet = body
            .map(|body| serde_json::to_vec(&body).map(|b| (b, "application/json")))
            .transpose()?;
        let saved_headers = std::mem::replace(&mut request.headers, json!({}));
        let saved_origin = std::mem::replace(&mut request.header_origin, address.origin());
        let result = request
            .send_bytes_status(address, &headers, method, packet, MAX_RESPONSE_BYTES)
            .await;
        request.headers = saved_headers;
        request.header_origin = saved_origin;
        result
    }
    async fn post(
        address: Url,
        headers: Value,
        body: Value,
        request: &mut Request<'_>,
    ) -> Result<(u16, Value)> {
        let (status, bytes, _) =
            Self::send(address, headers, reqwest::Method::POST, Some(body), request).await?;
        // Error bodies can contain personal identifiers or request credentials.
        // Only the HTTP status is used for diagnostics and refresh decisions.
        let value = if status == 200 {
            serde_json::from_slice(&bytes).context("Ali 接口未返回合法 JSON")?
        } else {
            Value::Null
        };
        Ok((status, value))
    }
    fn ok(status: u16, value: Value) -> Result<Value> {
        if status != 200 {
            bail!("Ali HTTP {status}");
        }
        if value.get("code").is_some_and(|c| {
            c.as_str()
                .is_some_and(|s| !s.is_empty() && s != "200" && s != "OK")
        }) {
            bail!("Ali 接口返回失败状态");
        }
        Ok(value)
    }
    async fn token(&self, share: &str, request: &mut Request<'_>) -> Result<String> {
        identifier(share)?;
        let mut state = self.state.lock().await;
        if let Some(token) = state.tokens.get(share).filter(|t| t.expires > now()) {
            return Ok(token.value.clone());
        }
        let (status, value) = Self::post(
            self.root.join("v2/share_link/get_share_token")?,
            Self::headers(),
            json!({"share_id":share,"share_pwd":""}),
            request,
        )
        .await?;
        let value = Self::ok(status, value)?;
        let token = field(&value, "share_token")?;
        if token.is_empty() {
            bail!("Ali 分享已失效或需要提取码");
        }
        if state.tokens.len() >= MAX_SHARES {
            let oldest = state
                .tokens
                .iter()
                .min_by_key(|(_, v)| v.expires)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                state.tokens.remove(&k);
                state.drives.remove(&k);
            }
        }
        state.tokens.insert(
            share.to_owned(),
            ShareToken {
                value: token.clone(),
                expires: now().saturating_add(3_600_000),
            },
        );
        Ok(token)
    }
    async fn share_post(
        &self,
        path: &str,
        body: Value,
        share: &str,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let mut retried = false;
        loop {
            let token = self.token(share, request).await?;
            let mut headers = Self::headers();
            headers["x-share-token"] = json!(token);
            headers["X-Canary"] = json!("client=Android,app=adrive,version=v4.3.1");
            let (status, value) =
                Self::post(self.root.join(path)?, headers, body.clone(), request).await?;
            if !retried && matches!(status, 401 | 429) {
                retried = true;
                if status == 401 {
                    self.state.lock().await.tokens.remove(share);
                }
                continue;
            }
            return Self::ok(status, value);
        }
    }
    fn share_link(raw: &str) -> Result<(String, String)> {
        if raw.is_empty() || raw.len() > MAX_FIELD {
            bail!("Ali 分享链接为空或过长");
        }
        let url = Url::parse(raw.trim()).context("Ali 分享链接无效")?;
        validate_url(&url)?;
        if !matches!(
            url.host_str(),
            Some("www.aliyundrive.com" | "www.alipan.com")
        ) {
            bail!("Ali 分享链接主机不受支持");
        }
        let parts = url
            .path_segments()
            .context("Ali 分享链接路径无效")?
            .collect::<Vec<_>>();
        if parts.len() < 2 || parts[0] != "s" {
            bail!("Ali 分享链接缺少分享标识");
        }
        identifier(parts[1])?;
        let folder = if parts.get(2) == Some(&"folder") {
            let id = parts.get(3).context("Ali 分享链接缺少目录标识")?;
            identifier(id)?;
            (*id).to_owned()
        } else {
            String::new()
        };
        Ok((parts[1].to_owned(), folder))
    }
    async fn enumerate(
        &self,
        share: &str,
        folder: String,
        parent: String,
        request: &mut Request<'_>,
    ) -> Result<(Vec<File>, Vec<File>)> {
        let mut stack = vec![(folder, parent, 0usize)];
        let mut visited = HashSet::new();
        let mut videos = Vec::new();
        let mut subtitles = Vec::new();
        let mut count = 0usize;
        while let Some((folder, parent, depth)) = stack.pop() {
            if depth > MAX_DEPTH {
                bail!("Ali 目录深度超过预算");
            }
            if !visited.insert(folder.clone()) {
                bail!("Ali 目录出现循环引用");
            }
            let mut marker = String::new();
            let mut markers = HashSet::new();
            let mut children = Vec::new();
            loop {
                if !markers.insert(marker.clone()) {
                    bail!("Ali 分页 marker 出现循环");
                }
                let mut body = json!({"limit":200,"share_id":share,"parent_file_id":folder,"order_by":"name","order_direction":"ASC"});
                if !marker.is_empty() {
                    body["marker"] = json!(marker);
                }
                let page = self
                    .share_post("adrive/v3/file/list", body, share, request)
                    .await?;
                for row in rows(&page["items"], "目录 items")? {
                    if !row.is_object() {
                        bail!("Ali 目录项必须为对象");
                    }
                    count = count.checked_add(1).context("Ali 项目预算溢出")?;
                    if count > MAX_ITEMS {
                        bail!("Ali 项目总数超过预算");
                    }
                    let id = field(row, "file_id")?;
                    identifier(&id)?;
                    let name = field(row, "name")?;
                    if field(row, "type")? == "folder" {
                        children.push((id, name, depth + 1));
                        continue;
                    }
                    let category = field(row, "category")?;
                    let extension = field(row, "file_extension")?;
                    let file = File {
                        id,
                        name,
                        parent: parent.clone(),
                        size: row["size"].as_u64().unwrap_or(0),
                        extension: extension.clone(),
                    };
                    if matches!(category.as_str(), "video" | "audio") {
                        videos.push(file);
                    } else if matches!(extension.as_str(), "srt" | "ass" | "ssa" | "vtt") {
                        subtitles.push(file);
                    }
                }
                marker = field(&page, "next_marker")?;
                if marker.is_empty() {
                    break;
                }
            }
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }
        Ok((videos, subtitles))
    }
    pub(super) async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let ids = rows(&params["ids"], "详情 ids")?;
        if ids.len() != 1 {
            bail!("Ali 详情每次需要一个分享链接");
        }
        let raw = ids[0].as_str().context("Ali 分享链接必须为字符串")?;
        let (share, explicit) = Self::share_link(raw)?;
        self.token(&share, request).await?;
        let (status, info) = Self::post(
            self.root
                .join("adrive/v3/share_link/get_share_by_anonymous")?,
            Self::headers(),
            json!({"share_id":share}),
            request,
        )
        .await?;
        let info = Self::ok(status, info)?;
        let infos = rows(&info["file_infos"], "file_infos")?;
        let (folder, parent) = if !explicit.is_empty() {
            (explicit, String::new())
        } else if let Some(first) = infos.first() {
            if field(first, "type")? == "folder" {
                (field(first, "file_id")?, String::new())
            } else {
                ("root".to_owned(), String::new())
            }
        } else {
            (String::new(), String::new())
        };
        let drive = field(&info, "drive_id")?;
        if !drive.is_empty() {
            self.state.lock().await.drives.insert(share.clone(), drive);
        }
        let (mut videos, subtitles) = self.enumerate(&share, folder, parent, request).await?;
        videos.sort_by_cached_key(sort_key);
        let mut episodes = Vec::new();
        for file in videos {
            let base = basename(&file.name).to_lowercase();
            let matching = subtitles
                .iter()
                .filter(|s| {
                    let name = basename(&s.name).to_lowercase();
                    base.contains(&name) || name.contains(&base)
                })
                .collect::<Vec<_>>();
            let selected = if matching.is_empty() {
                subtitles.iter().collect()
            } else {
                matching
            };
            let subtitles = selected
                .into_iter()
                .map(|s| Subtitle {
                    name: basename(&s.name).to_owned(),
                    extension: s.extension.clone(),
                    file_id: s.id.clone(),
                })
                .collect::<Vec<_>>();
            let id = PlayId {
                share_id: share.clone(),
                file_id: file.id,
                subtitles,
            };
            let token = format!(
                "{PLAY_TOKEN}{}",
                URL_SAFE_NO_PAD.encode(serde_json::to_vec(&id)?)
            );
            let parent = if file.parent.is_empty() {
                String::new()
            } else {
                format!("[{}]", file.parent)
            };
            let size = size_label(file.size);
            let name = format!("{parent} {} {size}", file.name)
                .trim()
                .replace('#', "＃")
                .replace('$', "＄");
            episodes.push(format!("{name}${token}"));
        }
        let episodes = episodes.join("#");
        Ok(
            json!({"list":[{"vod_id":raw,"vod_name":field(&info,"share_name")?,"vod_pic":field(&info,"avatar")?,"vod_content":raw,"type_name":"阿里云盘","vod_play_from":"阿里原画$$$阿里普画","vod_play_url":format!("{episodes}$$${episodes}")}],"parse":0,"jx":0}),
        )
    }
    fn play_id(raw: &str) -> Result<PlayId> {
        if raw.is_empty() || raw.len() > MAX_TOKEN {
            bail!("Ali 播放标识为空或过长");
        }
        let id = if let Some(raw) = raw.strip_prefix(PLAY_TOKEN) {
            let bytes = URL_SAFE_NO_PAD
                .decode(raw)
                .context("Ali 播放标识编码无效")?;
            serde_json::from_slice(&bytes).context("Ali 播放标识结构无效")?
        } else {
            let mut parts = raw.split('+');
            let share_id = parts.next().unwrap_or_default().to_owned();
            let file_id = parts
                .next()
                .context("Ali legacy 播放标识缺少文件")?
                .to_owned();
            let mut subtitles = Vec::new();
            for part in parts {
                let fields = part.split("@@@").collect::<Vec<_>>();
                if fields.len() != 3 {
                    bail!("Ali legacy 字幕标识无效");
                }
                subtitles.push(Subtitle {
                    name: fields[0].to_owned(),
                    extension: fields[1].to_owned(),
                    file_id: fields[2].to_owned(),
                });
            }
            PlayId {
                share_id,
                file_id,
                subtitles,
            }
        };
        identifier(&id.share_id)?;
        identifier(&id.file_id)?;
        if id.subtitles.len() > MAX_ITEMS {
            bail!("Ali 字幕数量超过预算");
        }
        for sub in &id.subtitles {
            identifier(&sub.file_id)?;
            if sub.name.len() > MAX_FIELD
                || !matches!(sub.extension.as_str(), "srt" | "ssa" | "ass" | "vtt")
            {
                bail!("Ali 字幕类型或名称无效");
            }
        }
        Ok(id)
    }
    fn account(&self, expected_scope: &str) -> Result<Value> {
        anyhow::ensure!(
            expected_scope != ANONYMOUS_ALI_SCOPE,
            "Ali AuthRequired：此操作要求登录，请配置官方账号/Open token"
        );
        let account = self.accounts.credentials(Provider::Ali)?;
        if account["accountScope"].as_str() != Some(expected_scope) {
            bail!("Ali 账号已清除或切换，旧请求已停止");
        }
        Ok(account)
    }
    fn journal_scope(&self, scope: &str) -> String {
        // Site ext can refer to a different credential even under one UI account.
        format!("{scope}:{:x}", Sha256::digest(self.ext.as_bytes()))
    }
    async fn user(&self, force: bool, scope: &str, request: &mut Request<'_>) -> Result<Value> {
        let _lock = self.account_lock.lock().await;
        let account = self.account(scope)?;
        let access = field(&account, "accessToken")?;
        let expires = account["expiresAt"].as_u64().unwrap_or(0);
        if !force && !access.is_empty() && (expires == 0 || expires > now().saturating_add(60_000))
        {
            return Ok(account);
        }
        let mut refresh = field(&account, "refreshToken")?;
        if !refresh.is_empty() {
            self.store.authorize_account_endpoint(
                &self.auth_root.join("v2/account/token")?,
                &["auth.aliyundrive.com"],
            )?;
        }
        if refresh.is_empty() {
            refresh = self.ext.clone();
        }
        if refresh.is_empty() {
            bail!("Ali AuthRequired：请在账号设置配置用户 token");
        }
        if refresh.starts_with("http://") || refresh.starts_with("https://") {
            let address = Url::parse(&refresh).context("Ali token 配置地址无效")?;
            let (status, bytes, _) =
                Self::send(address, json!({}), reqwest::Method::GET, None, request).await?;
            if status != 200 {
                bail!("Ali token 配置地址 HTTP {status}");
            }
            refresh = std::str::from_utf8(&bytes)
                .context("Ali token 配置不是 UTF-8")?
                .trim()
                .to_owned();
        }
        if refresh.is_empty() || refresh.len() > MAX_FIELD || refresh.chars().any(char::is_control)
        {
            bail!("Ali 用户 token 为空或格式无效");
        }
        let (status, value) = Self::post(
            self.auth_root.join("v2/account/token")?,
            Self::headers(),
            json!({"refresh_token":refresh,"grant_type":"refresh_token"}),
            request,
        )
        .await?;
        if status != 200 {
            self.accounts.update_scoped(
                Provider::Ali,
                scope,
                &json!({"accessToken":null,"tokenType":null,"expiresAt":null}),
            )?;
            bail!("Ali AuthRequired：用户 token 刷新失败 HTTP {status}");
        }
        let access = field(&value, "access_token")?;
        if access.is_empty() {
            bail!("Ali AuthRequired：刷新未返回用户访问 token");
        }
        let token_type = field(&value, "token_type")?;
        let replacement = field(&value, "refresh_token")?;
        let expires = value["expires_in"].as_u64().unwrap_or(3600).min(31_536_000);
        self.accounts.update_scoped(Provider::Ali,scope,&json!({"accessToken":access,"tokenType":if token_type.is_empty(){"Bearer"}else{&token_type},"refreshToken":if replacement.is_empty(){&refresh}else{&replacement},"expiresAt":now().saturating_add(expires.saturating_mul(1000))}))?;
        self.account(scope)
    }
    fn authorize(headers: &mut Value, account: &Value, open: bool) -> Result<()> {
        let access = field(
            account,
            if open {
                "openAccessToken"
            } else {
                "accessToken"
            },
        )?;
        if access.is_empty() {
            bail!("Ali AuthRequired：需要配置官方 Open API 访问 token");
        }
        let kind = field(account, if open { "openTokenType" } else { "tokenType" })?;
        let kind = if kind.is_empty() { "Bearer" } else { &kind };
        if kind.chars().any(char::is_whitespace) || access.chars().any(char::is_control) {
            bail!("Ali 访问 token 格式无效");
        }
        headers["Authorization"] = json!(format!("{kind} {access}"));
        Ok(())
    }
    async fn account_post(
        &self,
        address: Url,
        official_host: &str,
        body: Value,
        share: Option<&str>,
        write: bool,
        scope: &str,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        self.store
            .authorize_account_endpoint(&address, &[official_host])?;
        let mut retried = false;
        loop {
            let account = self.user(false, scope, request).await?;
            let mut headers = Self::headers();
            Self::authorize(&mut headers, &account, false)?;
            headers["X-Canary"] = json!("client=Android,app=adrive,version=v4.3.1");
            if let Some(share) = share {
                headers["x-share-token"] = json!(self.token(share, request).await?);
            }
            self.account(scope)?;
            let (status, value) =
                Self::post(address.clone(), headers, body.clone(), request).await?;
            if !retried && (status == 401 || (status == 429 && !write)) {
                retried = true;
                if status == 401 {
                    self.user(true, scope, request).await?;
                }
                continue;
            }
            return Self::ok(status, value);
        }
    }
    async fn open_account(&self, force: bool, scope: &str, request: &Request<'_>) -> Result<Value> {
        let mut account = self.account(scope)?;
        if force
            || field(&account, "openAccessToken")?.is_empty()
            || account["openExpiresAt"]
                .as_u64()
                .is_some_and(|expiry| expiry > 0 && expiry <= now().saturating_add(60_000))
        {
            let oauth = AliOauth::with_endpoint(
                self.store.clone(),
                self.open_root.as_str(),
                Duration::from_secs(600),
            )?;
            oauth.refresh_scoped(scope, request.cancel).await?;
            account = self.account(scope)?;
        }
        Self::authorize(&mut Self::headers(), &account, true)?;
        Ok(account)
    }
    async fn open_post(
        &self,
        path: &str,
        body: Value,
        scope: &str,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let address = self.open_root.join(path)?;
        self.store.authorize_account_endpoint(
            &address,
            &["openapi.alipan.com", "open.aliyundrive.com"],
        )?;
        let mut retried = false;
        loop {
            let account = self.open_account(false, scope, request).await?;
            let mut headers = Self::headers();
            Self::authorize(&mut headers, &account, true)?;
            let (status, value) =
                Self::post(address.clone(), headers, body.clone(), request).await?;
            if status == 401 && !retried {
                retried = true;
                self.open_account(true, scope, request).await?;
                continue;
            }
            if matches!(status, 400 | 401 | 403) {
                bail!("Ali AuthRequired：官方 Open API 授权无效 HTTP {status}");
            }
            return Self::ok(status, value);
        }
    }
    async fn drive(&self, scope: &str, request: &mut Request<'_>) -> Result<String> {
        let account = self.user(false, scope, request).await?;
        for key in ["resourceDriveId", "defaultDriveId"] {
            let drive = field(&account, key)?;
            if !drive.is_empty() {
                return Ok(drive);
            }
        }
        let value = self
            .account_post(
                self.user_root.join("v2/user/get")?,
                "user.aliyundrive.com",
                json!({}),
                None,
                false,
                scope,
                request,
            )
            .await?;
        let resource = field(&value, "resource_drive_id")?;
        let default = field(&value, "default_drive_id")?;
        self.accounts.update_scoped(
            Provider::Ali,
            scope,
            &json!({"resourceDriveId":resource,"defaultDriveId":default}),
        )?;
        let drive = if resource.is_empty() {
            default
        } else {
            resource
        };
        identifier(&drive)?;
        Ok(drive)
    }
    fn journal(&self) -> Result<Vec<Value>> {
        let value = self.store.read("ali-owned-copies", json!([]))?;
        let entries = value
            .as_array()
            .context("Ali 转存所有权记录不是数组，原文件已保留")?;
        if entries.len() > 128 {
            bail!("Ali 待清理转存超过128项，请先处理账号清理");
        }
        Ok(entries.clone())
    }
    async fn cleanup(&self, account_scope: &str, request: &mut Request<'_>) -> Result<()> {
        let scope = self.journal_scope(account_scope);
        let entries = self.journal()?;
        for entry in entries {
            if field(&entry, "scope")? != scope {
                continue;
            }
            let drive = field(&entry, "driveId")?;
            let file = field(&entry, "fileId")?;
            identifier(&drive)?;
            identifier(&file)?;
            let body = json!({"requests":[{"body":{"drive_id":drive,"file_id":file},"headers":{"Content-Type":"application/json"},"id":"0","method":"POST","url":"/file/delete"}],"resource":"file"});
            let response = self
                .account_post(
                    self.root.join("adrive/v2/batch")?,
                    "api.aliyundrive.com",
                    body,
                    None,
                    true,
                    account_scope,
                    request,
                )
                .await?;
            let first = rows(&response["responses"], "清理 responses")?
                .first()
                .context("Ali 清理未返回子响应")?;
            let status = first["status"].as_u64().context("Ali 清理缺少HTTP子状态")?;
            if !matches!(status, 200 | 204 | 404) {
                bail!("Ali 本次转存文件清理失败 HTTP {status}");
            }
            self.store.update("ali-owned-copies", json!([]), |value| {
                let entries = value.as_array_mut().context("Ali 转存所有权记录不是数组")?;
                entries.retain(|e| {
                    e["scope"] != scope || e["driveId"] != drive || e["fileId"] != file
                });
                Ok(())
            })?;
        }
        Ok(())
    }
    async fn copy(
        &self,
        share: &str,
        file: &str,
        account_scope: &str,
        request: &mut Request<'_>,
    ) -> Result<(String, String)> {
        self.cleanup(account_scope, request).await?;
        let drive = self.drive(account_scope, request).await?;
        let scope = self.journal_scope(account_scope);
        if self.journal()?.len() >= 128 {
            bail!("Ali 待清理转存已达128项");
        }
        let body = json!({"requests":[{"body":{"file_id":file,"share_id":share,"auto_rename":true,"to_parent_file_id":"root","to_drive_id":drive},"headers":{"Content-Type":"application/json"},"id":"0","method":"POST","url":"/file/copy"}],"resource":"file"});
        let result = self
            .account_post(
                self.root.join("adrive/v2/batch")?,
                "api.aliyundrive.com",
                body,
                Some(share),
                true,
                account_scope,
                request,
            )
            .await?;
        let first = rows(&result["responses"], "转存 responses")?
            .first()
            .context("Ali 转存未返回子响应")?;
        if !matches!(first["status"].as_u64(), Some(200 | 201)) {
            bail!("Ali 转存子请求失败");
        }
        let copied = field(&first["body"], "file_id")?;
        identifier(&copied)?;
        self.store.update("ali-owned-copies", json!([]), |value| {
            let entries = value.as_array_mut().context("Ali 转存所有权记录不是数组")?;
            if entries.len() >= 128 {
                bail!("Ali 待清理转存已达128项");
            }
            entries.push(json!({"scope":scope,"driveId":drive,"fileId":copied}));
            Ok(())
        })?;
        Ok((drive, copied))
    }
    async fn copied_open(
        &self,
        id: &PlayId,
        preview: bool,
        scope: &str,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        self.open_account(false, scope, request).await?;
        let (drive, file) = self.copy(&id.share_id, &id.file_id, scope, request).await?;
        let (path, body) = if preview {
            (
                "adrive/v1.0/openFile/getVideoPreviewPlayInfo",
                json!({"file_id":file,"drive_id":drive,"category":"live_transcoding","url_expire_sec":900}),
            )
        } else {
            (
                "adrive/v1.0/openFile/getDownloadUrl",
                json!({"file_id":file,"drive_id":drive,"expire_sec":900}),
            )
        };
        let result = self.open_post(path, body, scope, request).await;
        let cleaned = self.cleanup(scope, request).await;
        match (result, cleaned) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error.context("Ali 媒体已解析但本次转存尚待清理")),
        }
    }
    async fn preview(&self, id: &PlayId, request: &mut Request<'_>) -> Result<Value> {
        let token = self.token(&id.share_id, request).await?;
        let mut headers = Self::headers();
        headers["x-share-token"] = json!(token);
        headers["X-Canary"] = json!("client=Android,app=adrive,version=v4.3.1");
        let mut body = json!({"share_id":id.share_id,"file_id":id.file_id,"category":"live_transcoding","template_id":"","get_preview_url":true});
        if let Some(drive) = self.state.lock().await.drives.get(&id.share_id) {
            body["drive_id"] = json!(drive);
        }
        let (status, value) = Self::post(
            self.root
                .join("v2/file/get_share_link_video_preview_play_info")?,
            headers,
            body,
            request,
        )
        .await?;
        let value = if matches!(status, 401 | 403) {
            let account = self.accounts.credentials(Provider::Ali)?;
            if field(&account, "openAccessToken")?.is_empty()
                && field(&account, "openRefreshToken")?.is_empty()
            {
                bail!("Ali AuthRequired：分享预览要求登录，请配置官方账号/Open token");
            }
            let scope = request.account_scope(Provider::Ali, &self.accounts)?;
            self.copied_open(id, true, &scope, request).await?
        } else {
            Self::ok(status, value)?
        };
        let info = &value["video_preview_play_info"];
        let tasks = rows(&info["live_transcoding_task_list"], "预览清晰度")?;
        if tasks.is_empty() || tasks.len() > 64 {
            bail!("Ali 没有可用预览清晰度或数量超过64项");
        }
        let mut state = self.state.lock().await;
        for task in tasks {
            let template = field(task, "template_id")?;
            identifier(&template)?;
            let url = field(task, "url")?;
            let url = media_url(&url)?;
            let target = Target {
                kind: "preview".to_owned(),
                share_id: id.share_id.clone(),
                file_id: id.file_id.clone(),
                template_id: template,
                subtitle_index: None,
            };
            if state.media.len() >= MAX_SHARES && !state.media.contains_key(&target.key()) {
                bail!("Ali 媒体上下文超过预算");
            }
            state.media.entry(target.key()).or_default().url = url.to_string();
        }
        Ok(info.clone())
    }
    pub(super) async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = Self::play_id(params["id"].as_str().context("Ali 播放标识必须为字符串")?)?;
        let flag = field(params, "flag")?;
        let flag = flag.split('#').next().unwrap_or_default();
        let mut subtitles=id.subtitles.iter().map(|sub|json!({"name":sub.name,"type":subtitle_mime(&sub.extension),"url":"","aliMedia":Target{kind:"subtitle".to_owned(),share_id:id.share_id.clone(),file_id:sub.file_id.clone(),template_id:String::new(),subtitle_index:None}})).collect::<Vec<_>>();
        if flag == "阿里普画" {
            let preview = self.preview(&id, request).await?;
            let mut variants = Vec::new();
            for task in rows(&preview["live_transcoding_task_list"], "预览清晰度")?
                .iter()
                .rev()
            {
                let template = field(task, "template_id")?;
                variants.push(json!({"name":template,"url":"","type":"m3u8","aliMedia":Target{kind:"preview".to_owned(),share_id:id.share_id.clone(),file_id:id.file_id.clone(),template_id:template,subtitle_index:None}}));
            }
            let builtin = if preview["live_transcoding_subtitle_task_list"].is_null() {
                &[][..]
            } else {
                rows(&preview["live_transcoding_subtitle_task_list"], "预览字幕")?
            };
            if builtin.len() > 64 {
                bail!("Ali 预览字幕数量超过64项");
            }
            let mut combined = Vec::new();
            for (index, task) in builtin.iter().enumerate() {
                let url = field(task, "url")?;
                media_url(&url)?;
                combined.push(json!({"name":field(task,"language")?,"url":"","type":"text/vtt","aliMedia":Target{kind:"previewSubtitle".to_owned(),share_id:id.share_id.clone(),file_id:id.file_id.clone(),template_id:String::new(),subtitle_index:Some(index as u32)}}));
            }
            combined.append(&mut subtitles);
            Ok(
                json!({"parse":0,"type":"m3u8","url":"","aliMedia":variants[0]["aliMedia"],"urls":variants,"subtitles":combined}),
            )
        } else if flag.contains("阿里原画") {
            Ok(
                json!({"parse":0,"type":"mp4","url":"","aliMedia":Target{kind:"open".to_owned(),share_id:id.share_id,file_id:id.file_id,template_id:String::new(),subtitle_index:None},"subtitles":subtitles}),
            )
        } else {
            bail!("Ali 播放线路不受支持");
        }
    }
    async fn download(
        &self,
        target: &Target,
        force: bool,
        request: &mut Request<'_>,
    ) -> Result<Url> {
        let scope = request.account_scope(Provider::Ali, &self.accounts)?;
        let key = format!("{}:{}", self.journal_scope(&scope), target.key());
        if !force
            && let Some(raw) = self.state.lock().await.downloads.get(&key)
            && !expiring(raw)
        {
            return media_url(raw);
        }
        let value = if target.kind == "share" {
            self.account_post(
                self.root.join("v2/file/get_share_link_download_url")?,
                "api.aliyundrive.com",
                json!({"file_id":target.file_id,"share_id":target.share_id,"expire_sec":600}),
                Some(&target.share_id),
                false,
                &scope,
                request,
            )
            .await?
        } else {
            let id = PlayId {
                share_id: target.share_id.clone(),
                file_id: target.file_id.clone(),
                subtitles: Vec::new(),
            };
            self.token(&target.share_id, request).await?;
            self.copied_open(&id, false, &scope, request).await?
        };
        let raw = field(
            &value,
            if target.kind == "share" {
                "download_url"
            } else {
                "url"
            },
        )?;
        let url = media_url(&raw)?;
        let mut state = self.state.lock().await;
        if state.downloads.len() >= MAX_SHARES && !state.downloads.contains_key(&key) {
            state.downloads.clear();
        }
        state.downloads.insert(key, url.to_string());
        Ok(url)
    }
    async fn preview_url(
        &self,
        target: &Target,
        force: bool,
        request: &mut Request<'_>,
    ) -> Result<Url> {
        let cached = self
            .state
            .lock()
            .await
            .media
            .get(&target.key())
            .map(|e| e.url.clone());
        if !force
            && let Some(raw) = cached
            && !expiring(&raw)
        {
            return media_url(&raw);
        }
        let id = PlayId {
            share_id: target.share_id.clone(),
            file_id: target.file_id.clone(),
            subtitles: Vec::new(),
        };
        self.preview(&id, request).await?;
        let raw = self
            .state
            .lock()
            .await
            .media
            .get(&target.key())
            .map(|e| e.url.clone())
            .context("Ali 预览没有请求的清晰度")?;
        media_url(&raw)
    }
    async fn playlist(
        &self,
        target: &Target,
        address: Url,
        path: &[usize],
        request: &mut Request<'_>,
    ) -> Result<String> {
        let (status, bytes, _) = Self::send(
            address.clone(),
            Self::headers(),
            reqwest::Method::GET,
            None,
            request,
        )
        .await?;
        if status != 200 {
            return Err(PlaylistStatus(status).into());
        }
        let manifest = std::str::from_utf8(&bytes)
            .context("Ali 预览清单不是 UTF-8")?
            .trim_start_matches('\u{feff}')
            .to_owned();
        if manifest
            .lines()
            .next()
            .is_none_or(|line| line.trim() != "#EXTM3U")
        {
            bail!("Ali 预览响应不是HLS清单");
        }
        let links = hls_links(&manifest, &address)?;
        let mut state = self.state.lock().await;
        let entry = state
            .media
            .get_mut(&target.key())
            .context("Ali 媒体上下文已失效")?;
        if entry.resources.len().saturating_add(links.len()) > MAX_ITEMS {
            bail!("Ali 清单资源超过预算");
        }
        for (index, link) in links.into_iter().enumerate() {
            let mut next = path.to_vec();
            next.push(index);
            entry.resources.insert(
                link.url.to_string(),
                Resource {
                    path: next,
                    playlist: link.playlist,
                },
            );
        }
        absolute_hls(&manifest, &address)
    }
    async fn media(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let target: Target =
            serde_json::from_value(params["target"].clone()).context("Ali 媒体目标结构无效")?;
        target.validate()?;
        let force = match params.get("forceRefresh") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(v)) => *v,
            _ => bail!("Ali forceRefresh 必须为布尔值"),
        };
        let resource = match params.get("resource") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_str()),
            _ => bail!("Ali resource 必须为HTTP地址或null"),
        };
        if target.kind != "preview" {
            if resource.is_some() {
                bail!("Ali 非预览目标不接受子资源");
            }
            let url = if target.kind == "previewSubtitle" {
                let id = PlayId {
                    share_id: target.share_id.clone(),
                    file_id: target.file_id.clone(),
                    subtitles: Vec::new(),
                };
                let preview = self.preview(&id, request).await?;
                let subtitles = rows(&preview["live_transcoding_subtitle_task_list"], "预览字幕")?;
                if subtitles.len() > 64 {
                    bail!("Ali 预览字幕数量超过64项");
                }
                let task = subtitles
                    .get(target.subtitle_index.expect("validated subtitle index") as usize)
                    .context("Ali 刷新后预览字幕不存在")?;
                media_url(&field(task, "url")?)?
            } else {
                self.download(&target, force, request).await?
            };
            if matches!(target.kind.as_str(), "subtitle" | "previewSubtitle") {
                let (status, bytes, content_type) =
                    Self::send(url, Self::headers(), reqwest::Method::GET, None, request).await?;
                if status != 200 {
                    bail!("Ali 字幕 HTTP {status}");
                }
                let body = decode_subtitle(&bytes, &content_type)?;
                return Ok(
                    json!({"body":body,"contentType":"application/octet-stream; charset=utf-8"}),
                );
            }
            return Ok(json!({"url":url.as_str(),"header":Self::headers()}));
        }
        match self.preview_media(&target, resource, force, request).await {
            Err(error)
                if !force
                    && error
                        .downcast_ref::<PlaylistStatus>()
                        .is_some_and(|status| matches!(status.0, 401 | 403)) =>
            {
                self.preview_media(&target, resource, true, request).await
            }
            result => result,
        }
    }
    async fn preview_media(
        &self,
        target: &Target,
        resource: Option<&str>,
        force: bool,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let associated = if let Some(raw) = resource {
            media_url(raw)?;
            Some(
                self.state
                    .lock()
                    .await
                    .media
                    .get(&target.key())
                    .and_then(|e| e.resources.get(raw))
                    .cloned()
                    .context("Ali 拒绝不属于已解析清单的子资源")?,
            )
        } else {
            None
        };
        let root_expiring = self
            .state
            .lock()
            .await
            .media
            .get(&target.key())
            .is_some_and(|entry| expiring(&entry.url));
        let needs_refresh = force || root_expiring || resource.is_some_and(expiring);
        let mut address = self.preview_url(target, needs_refresh, request).await?;
        let mut prefix = Vec::new();
        if let Some(associated) = associated {
            if needs_refresh {
                for (depth, index) in associated.path.iter().enumerate() {
                    if depth >= MAX_DEPTH {
                        bail!("Ali 嵌套清单深度超过预算");
                    }
                    let manifest = self
                        .playlist(target, address.clone(), &prefix, request)
                        .await?;
                    let links = hls_links(&manifest, &address)?;
                    let next = links.get(*index).context("Ali 刷新后清单资源位置已变化")?;
                    address = next.url.clone();
                    prefix.push(*index);
                }
            } else {
                address = media_url(resource.expect("associated resource exists"))?;
                prefix = associated.path;
            }
            if !associated.playlist {
                return Ok(json!({"url":address.as_str(),"header":Self::headers()}));
            }
        }
        let manifest = self
            .playlist(target, address.clone(), &prefix, request)
            .await?;
        Ok(json!({"url":address.as_str(),"hlsManifest":manifest,"header":Self::headers()}))
    }
}
fn basename(raw: &str) -> &str {
    raw.rsplit_once('.').map_or(raw, |(name, _)| name)
}
fn media_url(raw: &str) -> Result<Url> {
    if raw.is_empty() || raw.len() > MAX_FIELD || raw.chars().any(char::is_control) {
        bail!("Ali 媒体地址为空或过长");
    }
    let url = Url::parse(raw).context("Ali 媒体地址无效")?;
    validate_url(&url)?;
    if url.fragment().is_some() {
        bail!("Ali 媒体地址不能含片段");
    }
    Ok(url)
}
fn expiring(raw: &str) -> bool {
    Url::parse(raw)
        .ok()
        .and_then(|url| {
            url.query_pairs()
                .find(|(k, _)| k.eq_ignore_ascii_case("x-oss-expires"))
                .and_then(|(_, v)| v.parse::<u64>().ok())
        })
        .is_some_and(|expiry| expiry <= now() / 1000 + 60)
}
static HLS_URI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"URI="([^"]*)""#).expect("constant HLS URI regex"));
fn hls_links(manifest: &str, base: &Url) -> Result<Vec<Link>> {
    let mut out = Vec::new();
    let mut variant = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('#') {
            for m in HLS_URI.captures_iter(line) {
                let address = base.join(&m[1]).context("Ali HLS URI 无效")?;
                let address = media_url(address.as_str())?;
                out.push(Link {
                    playlist: line.starts_with("#EXT-X-MEDIA:")
                        || line.starts_with("#EXT-X-I-FRAME-STREAM-INF:"),
                    url: address,
                });
            }
            variant = line.starts_with("#EXT-X-STREAM-INF:");
        } else {
            let address = base.join(line).context("Ali HLS 分片地址无效")?;
            let address = media_url(address.as_str())?;
            let playlist = variant || address.path().to_ascii_lowercase().ends_with(".m3u8");
            out.push(Link {
                url: address,
                playlist,
            });
            variant = false;
        }
        if out.len() > MAX_ITEMS {
            bail!("Ali HLS 资源超过数量预算");
        }
    }
    Ok(out)
}
fn absolute_hls(manifest: &str, base: &Url) -> Result<String> {
    let mut output = String::with_capacity(manifest.len());
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            let mut cursor = 0;
            for captures in HLS_URI.captures_iter(line) {
                let value = captures.get(1).expect("HLS URI capture");
                let address = base.join(value.as_str()).context("Ali HLS URI 无效")?;
                let address = media_url(address.as_str())?;
                output.push_str(&line[cursor..value.start()]);
                output.push_str(address.as_str());
                cursor = value.end();
            }
            output.push_str(&line[cursor..]);
        } else if !trimmed.is_empty() {
            let address = base.join(trimmed).context("Ali HLS 分片地址无效")?;
            output.push_str(media_url(address.as_str())?.as_str());
        }
        output.push('\n');
    }
    Ok(output)
}
fn subtitle_mime(extension: &str) -> &'static str {
    match extension {
        "vtt" => "text/vtt",
        "ass" | "ssa" => "text/x-ssa",
        _ => "application/x-subrip",
    }
}
fn decode_subtitle(bytes: &[u8], content_type: &str) -> Result<String> {
    if bytes.len() > 4 * 1024 * 1024 {
        bail!("Ali 字幕超过4MB预算");
    }
    let (text, bad) = if let Some((encoding, _)) = encoding_rs::Encoding::for_bom(bytes) {
        let (text, _, bad) = encoding.decode(bytes);
        (text.into_owned(), bad)
    } else if let Some(label) = content_type
        .split(';')
        .find_map(|part| part.trim().strip_prefix("charset="))
    {
        let encoding =
            encoding_rs::Encoding::for_label(label.trim_matches(['\"', '\'']).as_bytes())
                .context("Ali 字幕声明了不支持的编码")?;
        let (text, _, bad) = encoding.decode(bytes);
        (text.into_owned(), bad)
    } else if let Ok(text) = std::str::from_utf8(bytes) {
        (text.to_owned(), false)
    } else {
        let (text, _, bad) = encoding_rs::GB18030.decode(bytes);
        (text.into_owned(), bad)
    };
    if bad || text.contains('\0') {
        bail!("Ali 字幕编码无效；支持BOM、声明编码、UTF-8和GB18030");
    }
    Ok(text.trim_start_matches('\u{feff}').to_owned())
}
fn size_label(size: u64) -> String {
    if size == 0 {
        return String::new();
    }
    let mut value = size as f64;
    let mut unit = "KB";
    for next in ["KB", "MB", "GB", "TB"] {
        value /= 1024.0;
        unit = next;
        if value < 1024.0 {
            break;
        }
    }
    format!("[{value:.2}{unit}]")
}
fn sort_key(file: &File) -> String {
    static RES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r".*(1080|720|2160|4k|4K).*").expect("constant Ali sort regex")
    });
    let mut name = RES
        .captures(&file.name)
        .map_or_else(|| file.name.clone(), |m| format!("{} {}", &m[1], file.name));
    let leading = file
        .name
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    if !leading.is_empty() {
        name = format!("{leading} {name}");
    }
    let digits = name
        .chars()
        .filter(char::is_ascii_digit)
        .collect::<String>();
    let other = name
        .chars()
        .filter(|c| !c.is_ascii_digit())
        .collect::<String>();
    let parent = if file.parent.is_empty() {
        String::new()
    } else {
        format!("[{}]", file.parent)
    };
    format!("{parent} {digits} {other}").trim().to_owned()
}
impl SourceAdapter for Ali {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            if matches!(method, "player" | "media") {
                request.account_scope(Provider::Ali, &self.accounts)?;
            }
            match method {
                "detail" => self.detail(params, request).await,
                "player" => self.player(params, request).await,
                "media" => self.media(params, request).await,
                _ => bail!("Ali 没有 {method} 的已安装协议实现"),
            }
        })
    }
}
