// Translated from installed WangPan helpers merge/b/G (Quark) and merge/b/K (UC).
// DEX archive SHA-256: e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
// Account saves never delete or empty an existing directory.
use super::*;
use crate::{
    accounts::{Accounts, Provider},
    model::now,
    storage::Store,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::LazyLock};

const MAX_ITEMS: usize = 20_000;
const MAX_SHARES: usize = 64;
const MAX_DEPTH: usize = 64;
const MAX_FIELD: usize = 8192;
const MAX_TOKEN: usize = 64 * 1024;
const PLAY_PREFIX: &str = "quark-uc-play:";
const FOLDER: &str = "CrayonShinChan";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Cloud {
    Quark,
    Uc,
}
impl Cloud {
    fn parse(raw: &str) -> Result<Self> {
        match raw {
            "quark" => Ok(Self::Quark),
            "uc" => Ok(Self::Uc),
            _ => bail!("网盘提供方无效"),
        }
    }
    fn provider(self) -> Provider {
        match self {
            Self::Quark => Provider::Quark,
            Self::Uc => Provider::Uc,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Quark => "夸克",
            Self::Uc => "UC",
        }
    }
    fn referer(self) -> &'static str {
        match self {
            Self::Quark => "https://pan.quark.cn/",
            Self::Uc => "https://drive.uc.cn/",
        }
    }
    fn defaults(self) -> [(&'static str, &'static str); 2] {
        match self {
            Self::Quark => [("pr", "ucpro"), ("fr", "pc")],
            Self::Uc => [("pr", "UCBrowser"), ("fr", "pc")],
        }
    }
}
#[derive(Clone)]
struct File {
    id: String,
    name: String,
    token: String,
    parent: String,
    extension: String,
}
#[derive(Clone, Default)]
struct Share {
    passcode: String,
    token: String,
    expires: u64,
    files: HashMap<String, File>,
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
    provider: Cloud,
    share_id: String,
    file_id: String,
    #[serde(default)]
    subtitles: Vec<Subtitle>,
}
#[derive(Clone, Serialize, Deserialize, Eq, PartialEq, Hash)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Target {
    provider: Cloud,
    kind: String,
    share_id: String,
    file_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    template_id: String,
}
impl Target {
    fn new(id: &PlayId, kind: &str, file_id: &str, template_id: &str) -> Self {
        Self {
            provider: id.provider,
            kind: kind.into(),
            share_id: id.share_id.clone(),
            file_id: file_id.into(),
            template_id: template_id.into(),
        }
    }
    fn key(&self) -> Self {
        self.clone()
    }
    fn validate(&self) -> Result<()> {
        identifier(&self.share_id)?;
        identifier(&self.file_id)?;
        anyhow::ensure!(
            matches!(self.kind.as_str(), "share" | "preview" | "subtitle"),
            "网盘媒体类型无效"
        );
        anyhow::ensure!(
            self.template_id.len() <= MAX_FIELD && !self.template_id.chars().any(char::is_control),
            "网盘清晰度标识无效"
        );
        anyhow::ensure!(
            (self.kind == "preview") != self.template_id.is_empty(),
            "网盘清晰度与目标类型不匹配"
        );
        Ok(())
    }
}
#[derive(Clone)]
struct Resource {
    path: Vec<usize>,
    playlist: bool,
}
#[derive(Clone, Default)]
struct MediaEntry {
    url: String,
    resources: HashMap<String, Resource>,
}
#[derive(Default)]
struct State {
    shares: HashMap<(Cloud, String), Share>,
    saved: HashMap<(Cloud, String, String), String>,
    folders: HashMap<Cloud, String>,
    scopes: HashMap<Cloud, String>,
    media: HashMap<Target, MediaEntry>,
    catalog: HashMap<(Cloud, String, String), CatalogFile>,
}
#[derive(Clone)]
struct CatalogFile {
    scope: String,
    file: File,
}
struct Link {
    url: Url,
    playlist: bool,
}
#[derive(Debug)]
struct PlaylistStatus(u16);
impl std::fmt::Display for PlaylistStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "网盘预览清单 HTTP {}", self.0)
    }
}
impl std::error::Error for PlaylistStatus {}

pub(super) struct QuarkUc {
    roots: [Url; 2],
    store: Arc<Store>,
    accounts: Accounts,
    state: Mutex<State>,
    account_lock: Mutex<()>,
}
#[derive(Clone, Debug)]
pub(super) struct CloudCatalogEntry {
    pub id: String,
    pub name: String,
    pub is_dir: bool,
    pub remarks: String,
    pub token: String,
    pub size: Option<u64>,
}
fn identifier(raw: &str) -> Result<()> {
    anyhow::ensure!(
        !raw.is_empty() && raw.len() <= MAX_FIELD && !raw.chars().any(char::is_control),
        "网盘标识为空或超过预算"
    );
    Ok(())
}
fn field(value: &Value, key: &str) -> Result<String> {
    let raw = match value.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => bail!("网盘字段 {key} 必须为文本或数值"),
    };
    anyhow::ensure!(
        raw.len() <= MAX_FIELD && !raw.chars().any(char::is_control),
        "网盘字段超过预算或含控制字符"
    );
    Ok(raw)
}
fn rows<'a>(value: &'a Value, label: &str) -> Result<&'a [Value]> {
    let values = value
        .as_array()
        .with_context(|| format!("网盘 {label} 必须为数组"))?;
    anyhow::ensure!(values.len() <= MAX_ITEMS, "网盘数组超过预算");
    Ok(values)
}
fn media_url(raw: &str) -> Result<Url> {
    identifier(raw)?;
    let url = Url::parse(raw).context("网盘媒体地址无效")?;
    validate_url(&url)?;
    anyhow::ensure!(url.fragment().is_none(), "网盘媒体地址不能带片段");
    Ok(url)
}
fn extension(raw: &str) -> String {
    raw.rsplit_once('.')
        .map_or("", |(_, ext)| ext)
        .to_ascii_lowercase()
}
fn basename(raw: &str) -> &str {
    raw.rsplit_once('.').map_or(raw, |(name, _)| name)
}
fn subtitle(ext: &str) -> bool {
    matches!(ext, "srt" | "vtt" | "ass" | "ssa")
}
fn playable(ext: &str) -> bool {
    matches!(
        ext,
        "mkv"
            | "mp4"
            | "avi"
            | "mov"
            | "wmv"
            | "flv"
            | "ts"
            | "m2ts"
            | "webm"
            | "rmvb"
            | "m4v"
            | "mpg"
            | "mpeg"
            | "mp3"
            | "flac"
            | "m4a"
            | "aac"
            | "wav"
            | "ogg"
    )
}

impl QuarkUc {
    pub(super) async fn catalog(
        &self,
        provider: &str,
        share_id: &str,
        parent_id: &str,
        request: &mut Request<'_>,
    ) -> Result<Vec<CloudCatalogEntry>> {
        let cloud = Cloud::parse(provider)?;
        identifier(share_id)?;
        identifier(parent_id)?;
        let _lock = self.account_lock.lock().await;
        let scope = self.scope(cloud, false, request).await?;
        let token = self
            .token_scoped(cloud, share_id, Some(&scope), request)
            .await?;
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        let mut page = 1usize;
        loop {
            let value = self
                .api_scoped(
                    cloud,
                    "share/sharepage/detail",
                    &[
                        ("pwd_id", share_id.into()),
                        ("stoken", token.clone()),
                        ("pdir_fid", parent_id.into()),
                        ("force", "0".into()),
                        ("_page", page.to_string()),
                        ("_size", "200".into()),
                        ("_fetch_total", "1".into()),
                        ("_fetch_share", "1".into()),
                        ("_sort", "file_type:asc,file_name:asc".into()),
                    ],
                    None,
                    Some((&scope, false)),
                    request,
                )
                .await?;
            let list = rows(&value["data"]["list"], "分享目录")?;
            for row in list {
                anyhow::ensure!(row.is_object(), "网盘目录项必须为对象");
                let id = field(row, "fid")?;
                identifier(&id)?;
                anyhow::ensure!(seen.insert(id.clone()), "网盘目录或分页重复文件标识");
                anyhow::ensure!(seen.len() <= MAX_ITEMS, "网盘目录项目超过预算");
                let name = field(row, "file_name")?;
                identifier(&name)?;
                let is_dir = row["dir"].as_bool() == Some(true);
                let token = if is_dir {
                    String::new()
                } else {
                    field(row, "share_fid_token")?
                };
                if !is_dir {
                    identifier(&token)?;
                }
                let size = match row.get("size") {
                    None | Some(Value::Null) => None,
                    Some(value) => Some(value.as_u64().context("网盘文件大小必须为非负整数")?),
                };
                let remarks = if is_dir {
                    "文件夹".into()
                } else {
                    size.map_or_else(String::new, |size| {
                        if size < 1024 {
                            format!("{size} B")
                        } else if size < 1024 * 1024 {
                            format!("{:.1} KB", size as f64 / 1024.0)
                        } else if size < 1024 * 1024 * 1024 {
                            format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
                        } else {
                            format!("{:.2} GB", size as f64 / (1024.0 * 1024.0 * 1024.0))
                        }
                    })
                };
                entries.push(CloudCatalogEntry {
                    id,
                    name,
                    is_dir,
                    remarks,
                    token,
                    size,
                });
            }
            let total = value["metadata"]["_total"].as_u64();
            if list.is_empty() {
                anyhow::ensure!(
                    total.is_none_or(|total| entries.len() as u64 >= total),
                    "网盘分页提前终止"
                );
                break;
            }
            if total.is_some_and(|total| entries.len() as u64 >= total)
                || (total.is_none() && list.len() < 200)
            {
                break;
            }
            page += 1;
            anyhow::ensure!(page <= MAX_ITEMS, "网盘分页超过预算");
        }
        self.account(cloud, &scope, false)?;
        let mut state = self.state.lock().await;
        let additions = entries
            .iter()
            .filter(|entry| {
                !entry.is_dir
                    && !state
                        .catalog
                        .contains_key(&(cloud, share_id.into(), entry.id.clone()))
            })
            .count();
        anyhow::ensure!(
            state.catalog.len().saturating_add(additions) <= MAX_ITEMS,
            "网盘目录授权超过预算"
        );
        for entry in &entries {
            if entry.is_dir {
                continue;
            }
            state.catalog.insert(
                (cloud, share_id.into(), entry.id.clone()),
                CatalogFile {
                    scope: scope.clone(),
                    file: File {
                        id: entry.id.clone(),
                        name: entry.name.clone(),
                        token: entry.token.clone(),
                        parent: parent_id.into(),
                        extension: extension(&entry.name),
                    },
                },
            );
        }
        Ok(entries)
    }
    pub(super) async fn catalog_download(
        &self,
        provider: &str,
        share_id: &str,
        file_id: &str,
        force: bool,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let cloud = Cloud::parse(provider)?;
        identifier(share_id)?;
        identifier(file_id)?;
        let _lock = self.account_lock.lock().await;
        let scope = self.account_scope(cloud, request).await?;
        let trusted = self
            .state
            .lock()
            .await
            .catalog
            .get(&(cloud, share_id.into(), file_id.into()))
            .cloned()
            .filter(|entry| entry.scope == scope)
            .context("网盘文件未在当前账号的此分享中列举，请重新打开目录")?;
        let target = Target {
            provider: cloud,
            kind: "share".into(),
            share_id: share_id.into(),
            file_id: file_id.into(),
            template_id: String::new(),
        };
        let url = self
            .download_inner(&target, force, Some((&trusted.file, &scope)), request)
            .await?;
        self.account(cloud, &scope, true)?;
        Ok(json!({"url":url.as_str(),"headers":Self::headers(cloud)}))
    }
    pub fn new(site: &Value, store: Arc<Store>) -> Result<Self> {
        let root = |key: &str, default: &str| -> Result<Url> {
            let mut url = Url::parse(site["native"][key].as_str().unwrap_or(default))
                .context("网盘API根地址无效")?;
            validate_url(&url)?;
            anyhow::ensure!(
                url.query().is_none() && url.fragment().is_none(),
                "网盘API根地址不能带查询参数"
            );
            if !url.path().ends_with('/') {
                url.set_path(&format!("{}/", url.path()));
            }
            Ok(url)
        };
        Ok(Self {
            roots: [
                root("quarkBaseUrl", "https://drive-pc.quark.cn/1/clouddrive/")?,
                root("ucBaseUrl", "https://pc-api.uc.cn/1/clouddrive/")?,
            ],
            accounts: Accounts::new(store.clone()),
            store,
            state: Mutex::new(State::default()),
            account_lock: Mutex::new(()),
        })
    }
    fn root(&self, cloud: Cloud) -> &Url {
        &self.roots[usize::from(cloud == Cloud::Uc)]
    }
    fn headers(cloud: Cloud) -> Value {
        json!({"User-Agent":UA,"Referer":cloud.referer()})
    }
    fn account(&self, cloud: Cloud, scope: &str, required: bool) -> Result<String> {
        let account = self.accounts.credentials(cloud.provider())?;
        anyhow::ensure!(
            account["accountScope"].as_str() == Some(scope),
            "网盘账号已清除或切换，旧请求已停止"
        );
        let cookie = account["cookie"].as_str().unwrap_or("").to_owned();
        anyhow::ensure!(
            !required || !cookie.is_empty(),
            "{} AuthRequired：请在账号设置配置Cookie",
            cloud.name()
        );
        Ok(cookie)
    }
    async fn api(
        &self,
        cloud: Cloud,
        path: &str,
        query: &[(&str, String)],
        body: Option<Value>,
        expected_scope: Option<&str>,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        self.api_scoped(
            cloud,
            path,
            query,
            body,
            expected_scope.map(|scope| (scope, true)),
            request,
        )
        .await
    }
    async fn api_scoped(
        &self,
        cloud: Cloud,
        path: &str,
        query: &[(&str, String)],
        body: Option<Value>,
        expected_scope: Option<(&str, bool)>,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let required = expected_scope.is_some_and(|(_, required)| required);
        let bound = request.account_scope(cloud.provider(), &self.accounts)?;
        let scope = if let Some((scope, _)) = expected_scope {
            anyhow::ensure!(scope == bound, "网盘账号已清除或切换，旧请求已停止");
            scope.to_owned()
        } else {
            bound
        };
        let cookie = self.account(cloud, &scope, required)?;
        let mut address = self.root(cloud).join(path)?;
        {
            let mut pairs = address.query_pairs_mut();
            pairs.extend_pairs(cloud.defaults());
            if cloud == Cloud::Quark {
                pairs.append_pair("uc_param_str", "");
            }
            for (key, value) in query {
                pairs.append_pair(key, value);
            }
        }
        let mut headers = Self::headers(cloud);
        if !cookie.is_empty() {
            let host = if cloud == Cloud::Quark {
                "drive-pc.quark.cn"
            } else {
                "pc-api.uc.cn"
            };
            self.store.authorize_account_endpoint(&address, &[host])?;
            headers["Cookie"] = json!(cookie);
        }
        let packet = body
            .map(|value| serde_json::to_vec(&value).map(|bytes| (bytes, "application/json")))
            .transpose()?;
        let saved_headers = std::mem::replace(&mut request.headers, json!({}));
        let saved_origin = std::mem::replace(&mut request.header_origin, address.origin());
        let result = request
            .send_bytes_status(
                address,
                &headers,
                if packet.is_some() {
                    reqwest::Method::POST
                } else {
                    reqwest::Method::GET
                },
                packet,
                MAX_RESPONSE_BYTES,
            )
            .await;
        request.headers = saved_headers;
        request.header_origin = saved_origin;
        let (status, bytes, _) = result?;
        self.account(cloud, &scope, required)?;
        anyhow::ensure!(status == 200, "{} API HTTP {status}", cloud.name());
        let value: Value = serde_json::from_slice(&bytes).context("网盘API未返回合法JSON")?;
        anyhow::ensure!(value.is_object(), "网盘API响应必须为对象");
        anyhow::ensure!(
            value.get("code").is_none_or(|v| v.as_i64() == Some(0))
                && value.get("status").is_none_or(|v| v.as_i64() == Some(200)),
            "{} API返回业务错误",
            cloud.name()
        );
        if !cookie.is_empty() {
            let rotated = rotate_cookie(&cookie, &request.response_cookies)?;
            if rotated != cookie {
                self.accounts.update_scoped(
                    cloud.provider(),
                    &scope,
                    &json!({"cookie":rotated}),
                )?;
            }
        }
        Ok(value)
    }
    fn share_link(raw: &str) -> Result<(Cloud, String, String)> {
        identifier(raw)?;
        let url = Url::parse(raw.trim()).context("网盘分享链接无效")?;
        validate_url(&url)?;
        let cloud = match url.host_str() {
            Some("pan.quark.cn") => Cloud::Quark,
            Some("drive.uc.cn") => Cloud::Uc,
            _ => bail!("网盘分享链接主机不受支持"),
        };
        let parts = url
            .path_segments()
            .context("网盘分享路径无效")?
            .collect::<Vec<_>>();
        anyhow::ensure!(parts.len() == 2 && parts[0] == "s", "网盘分享路径无效");
        identifier(parts[1])?;
        let mut passcode = String::new();
        for (k, v) in url.query_pairs() {
            if matches!(k.as_ref(), "pwd" | "passcode" | "password") {
                anyhow::ensure!(passcode.is_empty(), "网盘提取码重复");
                passcode = v.into_owned();
                identifier(&passcode)?;
            }
        }
        Ok((cloud, parts[1].into(), passcode))
    }
    fn requested_cloud(params: &Value) -> Result<Option<Cloud>> {
        match params.get("cloudProvider") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(raw)) => match raw.as_str() {
                "quark" => Ok(Some(Cloud::Quark)),
                "uc" => Ok(Some(Cloud::Uc)),
                _ => bail!("网盘提供方无效"),
            },
            _ => bail!("网盘提供方必须为文本"),
        }
    }
    async fn token(
        &self,
        cloud: Cloud,
        share_id: &str,
        request: &mut Request<'_>,
    ) -> Result<String> {
        self.token_scoped(cloud, share_id, None, request).await
    }
    async fn token_scoped(
        &self,
        cloud: Cloud,
        share_id: &str,
        scope: Option<&str>,
        request: &mut Request<'_>,
    ) -> Result<String> {
        if let Some(scope) = scope {
            self.account(cloud, scope, false)?;
        }
        let key = (cloud, share_id.to_owned());
        let share = self
            .state
            .lock()
            .await
            .shares
            .get(&key)
            .cloned()
            .unwrap_or_default();
        if !share.token.is_empty() && share.expires > now() {
            return Ok(share.token);
        }
        let value = self
            .api_scoped(
                cloud,
                "share/sharepage/token",
                &[],
                Some(json!({"pwd_id":share_id,"passcode":share.passcode})),
                scope.map(|scope| (scope, false)),
                request,
            )
            .await?;
        let token = field(&value["data"], "stoken")?;
        identifier(&token)?;
        let mut state = self.state.lock().await;
        if state.shares.len() >= MAX_SHARES && !state.shares.contains_key(&key) {
            bail!("网盘会话分享数量超过预算");
        }
        let entry = state.shares.entry(key).or_default();
        entry.token = token.clone();
        entry.expires = now().saturating_add(10 * 60 * 1000);
        Ok(token)
    }
    async fn enumerate(
        &self,
        cloud: Cloud,
        share_id: &str,
        request: &mut Request<'_>,
    ) -> Result<(Vec<File>, Vec<File>, String)> {
        let token = self.token(cloud, share_id, request).await?;
        let mut stack = vec![("0".to_owned(), String::new(), 0usize)];
        let mut visited = HashSet::new();
        let mut ids = HashSet::new();
        let mut files = Vec::new();
        let mut title = String::new();
        while let Some((folder, parent, depth)) = stack.pop() {
            anyhow::ensure!(
                depth <= MAX_DEPTH && visited.insert(folder.clone()),
                "网盘目录深度超限或出现循环"
            );
            let mut page = 1usize;
            let mut consumed = 0usize;
            loop {
                let value = self
                    .api(
                        cloud,
                        "share/sharepage/detail",
                        &[
                            ("pwd_id", share_id.into()),
                            ("stoken", token.clone()),
                            ("pdir_fid", folder.clone()),
                            ("force", "0".into()),
                            ("_page", page.to_string()),
                            ("_size", "200".into()),
                            ("_fetch_total", "1".into()),
                            ("_fetch_share", "1".into()),
                            ("_sort", "file_type:asc,file_name:asc".into()),
                        ],
                        None,
                        None,
                        request,
                    )
                    .await?;
                if title.is_empty() {
                    title = field(&value["data"]["share"], "title")?;
                }
                let list = rows(&value["data"]["list"], "分享目录")?;
                anyhow::ensure!(
                    files
                        .len()
                        .saturating_add(ids.len())
                        .saturating_add(list.len())
                        <= 2 * MAX_ITEMS,
                    "网盘目录项目超过预算"
                );
                for row in list {
                    anyhow::ensure!(row.is_object(), "网盘目录项必须为对象");
                    let id = field(row, "fid")?;
                    identifier(&id)?;
                    anyhow::ensure!(ids.insert(id.clone()), "网盘目录或分页重复文件标识");
                    anyhow::ensure!(ids.len() <= MAX_ITEMS, "网盘目录项目超过预算");
                    let name = field(row, "file_name")?;
                    identifier(&name)?;
                    if row["dir"].as_bool() == Some(true) {
                        stack.push((
                            id,
                            if parent.is_empty() {
                                name
                            } else {
                                format!("{parent}/{name}")
                            },
                            depth + 1,
                        ));
                        continue;
                    }
                    let token = field(row, "share_fid_token")?;
                    let ext = extension(&name);
                    if playable(&ext) || subtitle(&ext) {
                        identifier(&token)?;
                        files.push(File {
                            id,
                            name,
                            token,
                            parent: parent.clone(),
                            extension: ext,
                        });
                    }
                }
                consumed = consumed
                    .checked_add(list.len())
                    .context("网盘分页预算溢出")?;
                let total = value["metadata"]["_total"].as_u64();
                if list.is_empty() {
                    anyhow::ensure!(
                        total.is_none_or(|total| consumed as u64 >= total),
                        "网盘分页提前终止"
                    );
                    break;
                }
                if total.is_some_and(|total| consumed as u64 >= total)
                    || (total.is_none() && list.len() < 200)
                {
                    break;
                }
                page += 1;
                anyhow::ensure!(page <= MAX_ITEMS, "网盘分页超过预算");
            }
        }
        let mut state = self.state.lock().await;
        let entry = state.shares.entry((cloud, share_id.into())).or_default();
        entry.files = files
            .iter()
            .map(|file| (file.id.clone(), file.clone()))
            .collect();
        files.sort_by(|a, b| (&a.parent, &a.name).cmp(&(&b.parent, &b.name)));
        let (subtitles, videos) = files.into_iter().partition(|f| subtitle(&f.extension));
        Ok((videos, subtitles, title))
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let raw = if let Some(raw) = params["id"].as_str() {
            raw
        } else {
            let ids = rows(&params["ids"], "详情ids")?;
            anyhow::ensure!(ids.len() == 1, "网盘详情每次需要一个分享链接");
            ids[0].as_str().context("网盘分享链接必须为文本")?
        };
        let (cloud, share_id, passcode) = Self::share_link(raw)?;
        anyhow::ensure!(
            Self::requested_cloud(params)?.is_none_or(|requested| requested == cloud),
            "网盘提供方与分享链接不匹配"
        );
        {
            let mut state = self.state.lock().await;
            let key = (cloud, share_id.clone());
            anyhow::ensure!(
                state.shares.len() < MAX_SHARES || state.shares.contains_key(&key),
                "网盘分享数量超过预算"
            );
            let entry = state.shares.entry(key).or_default();
            if entry.passcode != passcode {
                entry.token.clear();
                entry.files.clear();
                entry.passcode = passcode;
            }
        }
        let (videos, subtitles, title) = self.enumerate(cloud, &share_id, request).await?;
        let mut episodes = Vec::new();
        for file in videos {
            let base = basename(&file.name).to_lowercase();
            let selected = subtitles
                .iter()
                .filter(|sub| {
                    let name = basename(&sub.name).to_lowercase();
                    name.contains(&base) || base.contains(&name)
                })
                .collect::<Vec<_>>();
            let selected = if selected.is_empty() {
                subtitles.iter().collect()
            } else {
                selected
            };
            anyhow::ensure!(selected.len() <= 64, "网盘匹配字幕超过预算");
            let id = PlayId {
                provider: cloud,
                share_id: share_id.clone(),
                file_id: file.id,
                subtitles: selected
                    .into_iter()
                    .map(|s| Subtitle {
                        name: s.name.clone(),
                        extension: s.extension.clone(),
                        file_id: s.id.clone(),
                    })
                    .collect(),
            };
            let token = format!(
                "{PLAY_PREFIX}{}",
                URL_SAFE_NO_PAD.encode(serde_json::to_vec(&id)?)
            );
            anyhow::ensure!(token.len() <= MAX_TOKEN, "网盘播放标识超过预算");
            let name = format!(
                "{}{}",
                if file.parent.is_empty() {
                    String::new()
                } else {
                    format!("[{}] ", file.parent)
                },
                file.name
            )
            .replace('#', "＃")
            .replace('$', "＄");
            episodes.push(format!("{name}${token}"));
        }
        let episodes = episodes.join("#");
        Ok(
            json!({"list":[{"vod_id":raw,"vod_name":if title.is_empty(){cloud.name()}else{&title},"type_name":format!("{}网盘",cloud.name()),"vod_play_from":format!("{}原画$$${}预览",cloud.name(),cloud.name()),"vod_play_url":format!("{episodes}$$${episodes}")}]}),
        )
    }
    async fn play_id(&self, params: &Value) -> Result<PlayId> {
        let raw = params["id"].as_str().context("网盘播放缺少id")?;
        anyhow::ensure!(
            !raw.is_empty() && raw.len() <= MAX_TOKEN,
            "网盘播放标识为空或过长"
        );
        let id: PlayId = if let Some(raw) = raw.strip_prefix(PLAY_PREFIX) {
            serde_json::from_slice(
                &URL_SAFE_NO_PAD
                    .decode(raw)
                    .context("网盘播放标识编码无效")?,
            )
            .context("网盘播放标识结构无效")?
        } else {
            let cloud = Self::requested_cloud(params)?
                .or_else(|| {
                    let flag = s(params, "flag");
                    if flag.contains("夸克") {
                        Some(Cloud::Quark)
                    } else if flag.contains("UC") {
                        Some(Cloud::Uc)
                    } else {
                        None
                    }
                })
                .context("旧网盘播放标识缺少提供方")?;
            let parts = raw.split('+').collect::<Vec<_>>();
            anyhow::ensure!(
                parts.len() >= 3 && parts.len() <= 70,
                "旧网盘播放标识缺少分享、文件或令牌"
            );
            if let Some(legacy) = params.get("legacyParts") {
                anyhow::ensure!(legacy == &json!(parts), "旧网盘分段与原标识不一致");
            }
            for part in &parts[..3] {
                identifier(part)?;
            }
            let mut subtitles = Vec::new();
            let mut files = Vec::new();
            files.push(File {
                id: parts[1].into(),
                name: String::new(),
                token: parts[2].into(),
                parent: String::new(),
                extension: String::new(),
            });
            for part in &parts[3..] {
                if !part.contains("@@@") {
                    continue;
                }
                let sub = part.split("@@@").collect::<Vec<_>>();
                anyhow::ensure!(sub.len() == 4, "旧网盘字幕分段无效");
                for raw in &sub {
                    identifier(raw)?;
                }
                anyhow::ensure!(subtitle(sub[1]), "旧网盘字幕格式无效");
                subtitles.push(Subtitle {
                    name: sub[0].into(),
                    extension: sub[1].into(),
                    file_id: sub[2].into(),
                });
                files.push(File {
                    id: sub[2].into(),
                    name: sub[0].into(),
                    token: sub[3].into(),
                    parent: String::new(),
                    extension: sub[1].into(),
                });
            }
            let mut state = self.state.lock().await;
            let key = (cloud, parts[0].to_owned());
            anyhow::ensure!(
                state.shares.len() < MAX_SHARES || state.shares.contains_key(&key),
                "网盘分享数量超过预算"
            );
            let share = state.shares.entry(key).or_default();
            for file in files {
                share.files.insert(file.id.clone(), file);
            }
            PlayId {
                provider: cloud,
                share_id: parts[0].into(),
                file_id: parts[1].into(),
                subtitles,
            }
        };
        identifier(&id.share_id)?;
        identifier(&id.file_id)?;
        anyhow::ensure!(
            Self::requested_cloud(params)?.is_none_or(|cloud| cloud == id.provider),
            "网盘播放提供方不匹配"
        );
        anyhow::ensure!(id.subtitles.len() <= 64, "网盘字幕数量超过预算");
        for sub in &id.subtitles {
            identifier(&sub.file_id)?;
            identifier(&sub.name)?;
            anyhow::ensure!(subtitle(&sub.extension), "网盘字幕格式无效");
        }
        Ok(id)
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = self.play_id(params).await?;
        request.account_scope(id.provider.provider(), &self.accounts)?;
        let mut output = json!({"parse":0,"jx":0,"url":"","header":Self::headers(id.provider)});
        if s(params, "flag").contains("预览") {
            let variants = self.preview(&id, request).await?;
            output["type"] = json!("m3u8");
            output["nativeMedia"] = variants[0]["nativeMedia"].clone();
            output["urls"] = json!(variants);
        } else {
            output["nativeMedia"] = json!(Target::new(&id, "share", &id.file_id, ""));
        }
        output["subtitles"]=json!(id.subtitles.iter().map(|sub|json!({"name":sub.name,"type":sub.extension,"nativeMedia":Target::new(&id,"subtitle",&sub.file_id,"")})).collect::<Vec<_>>());
        Ok(output)
    }
    async fn account_scope(&self, cloud: Cloud, request: &mut Request<'_>) -> Result<String> {
        self.scope(cloud, true, request).await
    }
    async fn scope(
        &self,
        cloud: Cloud,
        required: bool,
        request: &mut Request<'_>,
    ) -> Result<String> {
        let scope = request.account_scope(cloud.provider(), &self.accounts)?;
        self.account(cloud, &scope, required)?;
        let mut state = self.state.lock().await;
        request.assert_account_scope()?;
        if state.scopes.get(&cloud) != Some(&scope) {
            if state.scopes.contains_key(&cloud) {
                state.shares.retain(|(provider, _), _| *provider != cloud);
            }
            state.saved.retain(|(provider, _, _), _| *provider != cloud);
            state.folders.remove(&cloud);
            state.media.retain(|target, _| target.provider != cloud);
            state
                .catalog
                .retain(|(provider, _, _), _| *provider != cloud);
            state.scopes.insert(cloud, scope.clone());
        }
        Ok(scope)
    }
    async fn save_folder(
        &self,
        cloud: Cloud,
        scope: &str,
        request: &mut Request<'_>,
    ) -> Result<String> {
        let cached = self.state.lock().await.folders.get(&cloud).cloned();
        if let Some(folder) = cached {
            return Ok(folder);
        }
        let mut page = 1usize;
        let mut seen = HashSet::new();
        let mut folder = None;
        loop {
            let value = self
                .api(
                    cloud,
                    "file/sort",
                    &[
                        ("pdir_fid", "0".into()),
                        ("_page", page.to_string()),
                        ("_size", "200".into()),
                        ("_fetch_total", "1".into()),
                        ("_sort", "file_type:asc,updated_at:desc".into()),
                    ],
                    None,
                    Some(scope),
                    request,
                )
                .await?;
            let list = rows(&value["data"]["list"], "账号根目录")?;
            for row in list {
                let fid = field(row, "fid")?;
                identifier(&fid)?;
                anyhow::ensure!(
                    seen.insert(fid.clone()) && seen.len() <= MAX_ITEMS,
                    "网盘账号目录分页重复或超过预算"
                );
                if row["dir"].as_bool() == Some(true) && field(row, "file_name")? == FOLDER {
                    folder = Some(fid);
                    break;
                }
            }
            if folder.is_some() {
                break;
            }
            let total = value["metadata"]["_total"].as_u64();
            if list.is_empty() {
                anyhow::ensure!(
                    total.is_none_or(|total| seen.len() as u64 >= total),
                    "网盘账号目录分页提前终止"
                );
                break;
            }
            if total.is_some_and(|total| seen.len() as u64 >= total)
                || (total.is_none() && list.len() < 200)
            {
                break;
            }
            page += 1;
            anyhow::ensure!(page <= MAX_ITEMS, "网盘账号目录分页超过预算");
        }
        let folder = if let Some(folder) = folder {
            folder
        } else {
            let value=self.api(cloud,"file",&[],Some(json!({"pdir_fid":"0","file_name":FOLDER,"dir_path":"","dir_init_lock":false})),Some(scope),request).await?;
            field(&value["data"], "fid")?
        };
        identifier(&folder)?;
        self.account(cloud, scope, true)?;
        self.state
            .lock()
            .await
            .folders
            .insert(cloud, folder.clone());
        Ok(folder)
    }
    async fn own_file(&self, target: &Target, request: &mut Request<'_>) -> Result<String> {
        self.own_file_inner(target, None, request).await
    }
    async fn own_file_inner(
        &self,
        target: &Target,
        trusted: Option<(&File, &str)>,
        request: &mut Request<'_>,
    ) -> Result<String> {
        let cloud = target.provider;
        let scope = self.account_scope(cloud, request).await?;
        anyhow::ensure!(
            trusted.is_none_or(|(_, expected)| expected == scope),
            "网盘账号已清除或切换，旧请求已停止"
        );
        let state = self.state.lock().await;
        let key = (cloud, target.share_id.clone(), target.file_id.clone());
        if let Some(saved) = state.saved.get(&key) {
            return Ok(saved.clone());
        }
        drop(state);
        let stoken = self
            .token_scoped(cloud, &target.share_id, Some(&scope), request)
            .await?;
        let mut file = trusted.map(|(file, _)| file.clone()).or(self
            .state
            .lock()
            .await
            .shares
            .get(&(cloud, target.share_id.clone()))
            .and_then(|share| share.files.get(&target.file_id))
            .cloned());
        if file.is_none() {
            self.enumerate(cloud, &target.share_id, request).await?;
            file = self
                .state
                .lock()
                .await
                .shares
                .get(&(cloud, target.share_id.clone()))
                .and_then(|share| share.files.get(&target.file_id))
                .cloned();
        }
        let file = file.context("网盘分享中找不到目标文件，请重新获取详情")?;
        let folder = self.save_folder(cloud, &scope, request).await?;
        self.account(cloud, &scope, true)?;
        let value=self.api(cloud,"share/sharepage/save",&[],Some(json!({"pdir_fid":"0","pwd_id":target.share_id,"scene":"link","stoken":stoken,"to_pdir_fid":folder,"fid_list":[target.file_id],"fid_token_list":[file.token]})),Some(&scope),request).await?;
        let task = field(&value["data"], "task_id")?;
        identifier(&task)?;
        for retry in 0..10 {
            self.account(cloud, &scope, true)?;
            let value = self
                .api(
                    cloud,
                    "task",
                    &[
                        ("task_id", task.clone()),
                        ("retry_index", retry.to_string()),
                    ],
                    None,
                    Some(&scope),
                    request,
                )
                .await?;
            if let Some(fid) = value["data"]["save_as"]["save_as_top_fids"]
                .as_array()
                .and_then(|ids| ids.first())
                .and_then(Value::as_str)
            {
                identifier(fid)?;
                self.account(cloud, &scope, true)?;
                let mut state = self.state.lock().await;
                anyhow::ensure!(state.saved.len() < MAX_ITEMS, "网盘转存映射超过预算");
                state.saved.insert(key, fid.into());
                return Ok(fid.into());
            }
            anyhow::ensure!(
                value["data"]["status"]
                    .as_i64()
                    .is_none_or(|status| status == 0 || status == 1),
                "网盘转存任务失败或没有文件映射"
            );
            tokio::select! {biased;_ = request.cancel.cancelled()=>bail!("请求已取消"),_ = tokio::time::sleep(Duration::from_millis(200))=>{}}
        }
        bail!("网盘转存任务在轮询预算内未完成")
    }
    async fn preview(&self, id: &PlayId, request: &mut Request<'_>) -> Result<Vec<Value>> {
        let _lock = self.account_lock.lock().await;
        let scope = request.account_scope(id.provider.provider(), &self.accounts)?;
        self.account(id.provider, &scope, true)?;
        let target = Target::new(id, "share", &id.file_id, "");
        let fid = self.own_file(&target, request).await?;
        let value=self.api(id.provider,"file/v2/play",&[],Some(json!({"fid":fid,"resolutions":"normal,low,high,super,2k,4k","supports":"fmp4,m3u8"})),Some(&scope),request).await?;
        let mut parsed = Vec::new();
        let mut seen = HashSet::new();
        for row in rows(&value["data"]["video_list"], "预览清晰度")? {
            if row["accessable"].as_bool() != Some(true) {
                continue;
            }
            let resolution = field(row, "resolution")?;
            identifier(&resolution)?;
            anyhow::ensure!(seen.insert(resolution.clone()), "网盘预览清晰度重复");
            let url = media_url(&field(&row["video_info"], "url")?)?;
            let target = Target::new(id, "preview", &id.file_id, &resolution);
            parsed.push((target, url.to_string()));
            anyhow::ensure!(parsed.len() <= 64, "网盘预览清晰度超过预算");
        }
        anyhow::ensure!(!parsed.is_empty(), "网盘没有可播放预览清晰度");
        self.account(id.provider, &scope, true)?;
        let mut state = self.state.lock().await;
        state.media.retain(|target, _| {
            target.provider != id.provider
                || target.share_id != id.share_id
                || target.file_id != id.file_id
                || target.kind != "preview"
                || seen.contains(&target.template_id)
        });
        anyhow::ensure!(
            state.media.len().saturating_add(parsed.len()) <= MAX_ITEMS,
            "网盘媒体目标超过预算"
        );
        let mut variants = Vec::new();
        for (target, url) in parsed {
            state.media.entry(target.key()).or_default().url = url;
            variants.push(json!({"name":target.template_id,"nativeMedia":target}));
        }
        Ok(variants)
    }
    async fn download(
        &self,
        target: &Target,
        force: bool,
        request: &mut Request<'_>,
    ) -> Result<Url> {
        let _lock = self.account_lock.lock().await;
        self.download_inner(target, force, None, request).await
    }
    async fn download_inner(
        &self,
        target: &Target,
        force: bool,
        trusted: Option<(&File, &str)>,
        request: &mut Request<'_>,
    ) -> Result<Url> {
        let scope = self.account_scope(target.provider, request).await?;
        anyhow::ensure!(
            trusted.is_none_or(|(_, expected)| expected == scope),
            "网盘账号已清除或切换，旧请求已停止"
        );
        if !force
            && let Some(entry) = self.state.lock().await.media.get(&target.key())
            && !expiring(&entry.url)
        {
            return media_url(&entry.url);
        }
        let fid = self.own_file_inner(target, trusted, request).await?;
        let value = self
            .api(
                target.provider,
                "file/download",
                &[],
                Some(json!({"fids":[fid]})),
                Some(&scope),
                request,
            )
            .await?;
        let data = rows(&value["data"], "下载地址")?;
        anyhow::ensure!(data.len() == 1, "网盘下载地址数量无效");
        let url = media_url(&field(&data[0], "download_url")?)?;
        self.account(target.provider, &scope, true)?;
        let mut state = self.state.lock().await;
        anyhow::ensure!(
            state.media.len() < MAX_ITEMS || state.media.contains_key(&target.key()),
            "网盘媒体映射超过预算"
        );
        state.media.entry(target.key()).or_default().url = url.to_string();
        Ok(url)
    }
    async fn send_media(
        address: Url,
        cloud: Cloud,
        request: &mut Request<'_>,
    ) -> Result<(u16, Vec<u8>, String)> {
        let saved_headers = std::mem::replace(&mut request.headers, json!({}));
        let saved_origin = std::mem::replace(&mut request.header_origin, address.origin());
        let result = request
            .send_bytes_status(
                address,
                &Self::headers(cloud),
                reqwest::Method::GET,
                None,
                MAX_RESPONSE_BYTES,
            )
            .await;
        request.headers = saved_headers;
        request.header_origin = saved_origin;
        result
    }
    async fn playlist(
        &self,
        target: &Target,
        address: Url,
        path: &[usize],
        request: &mut Request<'_>,
    ) -> Result<String> {
        anyhow::ensure!(path.len() < MAX_DEPTH, "网盘嵌套清单超过深度预算");
        let (status, bytes, _) =
            Self::send_media(address.clone(), target.provider, request).await?;
        if status != 200 {
            return Err(PlaylistStatus(status).into());
        }
        let manifest = std::str::from_utf8(&bytes)
            .context("网盘预览清单不是UTF-8")?
            .trim_start_matches('\u{feff}');
        anyhow::ensure!(
            manifest
                .lines()
                .next()
                .is_some_and(|line| line.trim() == "#EXTM3U"),
            "网盘预览响应不是HLS清单"
        );
        let links = hls_links(manifest, &address)?;
        let mut state = self.state.lock().await;
        let entry = state
            .media
            .get_mut(&target.key())
            .context("网盘媒体上下文已失效")?;
        anyhow::ensure!(
            entry.resources.len().saturating_add(links.len()) <= MAX_ITEMS,
            "网盘HLS资源超过预算"
        );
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
        absolute_hls(manifest, &address)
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
                    .and_then(|entry| entry.resources.get(raw))
                    .cloned()
                    .context("网盘拒绝不属于已解析清单的子资源")?,
            )
        } else {
            None
        };
        let needs_refresh = force
            || self
                .state
                .lock()
                .await
                .media
                .get(&target.key())
                .is_none_or(|entry| expiring(&entry.url))
            || resource.is_some_and(expiring);
        if needs_refresh {
            self.preview(
                &PlayId {
                    provider: target.provider,
                    share_id: target.share_id.clone(),
                    file_id: target.file_id.clone(),
                    subtitles: Vec::new(),
                },
                request,
            )
            .await?;
        }
        let mut address = media_url(
            &self
                .state
                .lock()
                .await
                .media
                .get(&target.key())
                .context("网盘刷新后没有请求清晰度")?
                .url,
        )?;
        let mut prefix = Vec::new();
        if let Some(associated) = associated {
            if needs_refresh {
                for (depth, index) in associated.path.iter().enumerate() {
                    anyhow::ensure!(depth < MAX_DEPTH, "网盘嵌套清单超过深度预算");
                    let manifest = self
                        .playlist(target, address.clone(), &prefix, request)
                        .await?;
                    let links = hls_links(&manifest, &address)?;
                    let next = links.get(*index).context("网盘刷新后清单资源位置已变化")?;
                    address = next.url.clone();
                    prefix.push(*index);
                }
            } else {
                address = media_url(resource.expect("associated resource exists"))?;
                prefix = associated.path;
            }
            if !associated.playlist {
                return Ok(json!({"url":address.as_str(),"header":Self::headers(target.provider)}));
            }
        }
        let manifest = self
            .playlist(target, address.clone(), &prefix, request)
            .await?;
        Ok(
            json!({"url":address.as_str(),"hlsManifest":manifest,"header":Self::headers(target.provider)}),
        )
    }
    async fn media(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let target: Target =
            serde_json::from_value(params["target"].clone()).context("网盘媒体目标结构无效")?;
        target.validate()?;
        let scope = self.account_scope(target.provider, request).await?;
        let result = self.media_target(&target, params, request).await;
        self.account(target.provider, &scope, true)?;
        result
    }
    async fn media_target(
        &self,
        target: &Target,
        params: &Value,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let force = match params.get("forceRefresh") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(v)) => *v,
            _ => bail!("网盘forceRefresh必须为布尔值"),
        };
        let resource = match params.get("resource") {
            None | Some(Value::Null) => None,
            Some(Value::String(raw)) => Some(raw.as_str()),
            _ => bail!("网盘resource必须为HTTP地址或null"),
        };
        if target.kind == "preview" {
            return match self.preview_media(target, resource, force, request).await {
                Err(error)
                    if !force
                        && error
                            .downcast_ref::<PlaylistStatus>()
                            .is_some_and(|status| matches!(status.0, 401 | 403)) =>
                {
                    self.preview_media(target, resource, true, request).await
                }
                result => result,
            };
        }
        anyhow::ensure!(resource.is_none(), "网盘非预览目标不能有子资源");
        let url = self.download(target, force, request).await?;
        if target.kind == "subtitle" {
            let (status, bytes, content_type) =
                Self::send_media(url, target.provider, request).await?;
            anyhow::ensure!(status == 200, "网盘字幕HTTP {status}");
            let body = decode_subtitle(&bytes, &content_type)?;
            return Ok(
                json!({"body":body,"contentType":"application/octet-stream; charset=utf-8"}),
            );
        }
        Ok(json!({"url":url.as_str(),"header":Self::headers(target.provider)}))
    }
}
fn rotate_cookie(current: &str, headers: &[String]) -> Result<String> {
    let mut cookies = current
        .split(';')
        .filter_map(|part| part.trim().split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect::<Vec<_>>();
    for header in headers {
        if let Some((name, value)) = header
            .split(';')
            .next()
            .and_then(|part| part.trim().split_once('='))
        {
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            {
                continue;
            }
            anyhow::ensure!(
                !value.chars().any(char::is_control),
                "网盘响应Cookie含控制字符"
            );
            if let Some((_, old)) = cookies.iter_mut().find(|(key, _)| key == name) {
                *old = value.into();
            } else {
                cookies.push((name.into(), value.into()));
            }
        }
    }
    let value = cookies
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    anyhow::ensure!(value.len() <= 64 * 1024, "网盘Cookie轮换超过预算");
    Ok(value)
}
fn expiring(raw: &str) -> bool {
    Url::parse(raw).ok().is_some_and(|url| {
        url.query_pairs().any(|(key, value)| {
            matches!(
                key.to_ascii_lowercase().as_str(),
                "x-oss-expires" | "expires" | "expire" | "deadline"
            ) && value
                .parse::<u64>()
                .is_ok_and(|expiry| expiry <= now() / 1000 + 60)
        })
    })
}
static HLS_URI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"URI="([^"]*)""#).expect("constant cloud HLS URI regex"));
fn hls_links(manifest: &str, base: &Url) -> Result<Vec<Link>> {
    let mut links = Vec::new();
    let mut variant = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('#') {
            for capture in HLS_URI.captures_iter(line) {
                let url = media_url(base.join(&capture[1]).context("网盘HLS URI无效")?.as_str())?;
                links.push(Link {
                    url,
                    playlist: line.starts_with("#EXT-X-MEDIA:")
                        || line.starts_with("#EXT-X-I-FRAME-STREAM-INF:"),
                });
            }
            variant = line.starts_with("#EXT-X-STREAM-INF:");
        } else {
            let url = media_url(base.join(line).context("网盘HLS分片地址无效")?.as_str())?;
            let playlist = variant || url.path().to_ascii_lowercase().ends_with(".m3u8");
            links.push(Link { url, playlist });
            variant = false;
        }
        anyhow::ensure!(links.len() <= MAX_ITEMS, "网盘HLS资源超过预算");
    }
    Ok(links)
}
fn absolute_hls(manifest: &str, base: &Url) -> Result<String> {
    let mut output = String::with_capacity(manifest.len());
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            let mut cursor = 0;
            for capture in HLS_URI.captures_iter(line) {
                let matched = capture.get(1).expect("constant capture");
                let url = media_url(
                    base.join(matched.as_str())
                        .context("网盘HLS URI无效")?
                        .as_str(),
                )?;
                output.push_str(&line[cursor..matched.start()]);
                output.push_str(url.as_str());
                cursor = matched.end();
            }
            output.push_str(&line[cursor..]);
        } else if !trimmed.is_empty() {
            output.push_str(
                media_url(base.join(trimmed).context("网盘HLS分片地址无效")?.as_str())?.as_str(),
            );
        }
        output.push('\n');
    }
    Ok(output)
}
fn decode_subtitle(bytes: &[u8], content_type: &str) -> Result<String> {
    anyhow::ensure!(bytes.len() <= 4 * 1024 * 1024, "网盘字幕超过4MB预算");
    let (text, bad) = if let Some((encoding, _)) = encoding_rs::Encoding::for_bom(bytes) {
        let (text, _, bad) = encoding.decode(bytes);
        (text.into_owned(), bad)
    } else if let Some(label) = content_type
        .split(';')
        .find_map(|part| part.trim().strip_prefix("charset="))
    {
        let encoding =
            encoding_rs::Encoding::for_label(label.trim_matches(['\"', '\'']).as_bytes())
                .context("网盘字幕编码不受支持")?;
        let (text, _, bad) = encoding.decode(bytes);
        (text.into_owned(), bad)
    } else if let Ok(text) = std::str::from_utf8(bytes) {
        (text.to_owned(), false)
    } else {
        let (text, _, bad) = encoding_rs::GB18030.decode(bytes);
        (text.into_owned(), bad)
    };
    anyhow::ensure!(!bad && !text.contains('\0'), "网盘字幕编码无效");
    Ok(text.trim_start_matches('\u{feff}').to_owned())
}
impl SourceAdapter for QuarkUc {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "detail" => self.detail(params, request).await,
                "player" => self.player(params, request).await,
                "media" => self.media(params, request).await,
                _ => bail!("Quark/UC没有{method}的已安装协议实现"),
            }
        })
    }
}

#[cfg(test)]
mod catalog_contract {
    use super::*;
    use axum::{
        Router,
        body::Bytes,
        http::{HeaderMap, StatusCode, Uri},
        response::IntoResponse,
        routing::any,
    };
    use std::sync::Mutex as StdMutex;
    use tokio::sync::Notify;

    #[derive(Clone)]
    struct Call {
        path: String,
        query: Value,
        body: Value,
        headers: HeaderMap,
    }
    #[derive(Default)]
    struct FixtureState {
        calls: Vec<Call>,
        mode: String,
    }
    struct Fixture {
        cloud: QuarkUc,
        site: Value,
        accounts: Accounts,
        state: Arc<StdMutex<FixtureState>>,
        started: Arc<Notify>,
        resume: Arc<Notify>,
        task: tokio::task::JoinHandle<()>,
        _folder: tempfile::TempDir,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.task.abort();
        }
    }
    impl Fixture {
        async fn new() -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let state = Arc::new(StdMutex::new(FixtureState::default()));
            let started = Arc::new(Notify::new());
            let resume = Arc::new(Notify::new());
            let app = Router::new().fallback(any({
                let (state, base, started, resume) =
                    (state.clone(), base.clone(), started.clone(), resume.clone());
                move |uri: Uri, headers: HeaderMap, bytes: Bytes| {
                    let (state, base, started, resume) =
                        (state.clone(), base.clone(), started.clone(), resume.clone());
                    async move {
                        let query = json!(url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
                            .map(|(k, v)| (k.into_owned(), json!(v)))
                            .collect::<serde_json::Map<_, _>>());
                        let body = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
                        let mode = {
                            let mut state = state.lock().unwrap();
                            state.calls.push(Call { path: uri.path().into(), query: query.clone(), body, headers });
                            state.mode.clone()
                        };
                        if mode == "pause" && uri.path().ends_with("/detail") {
                            started.notify_one();
                            resume.notified().await;
                        }
                        let path = uri.path().trim_start_matches("/quark").trim_start_matches("/uc");
                        if path == "/share/sharepage/detail" {
                            let parent = query["pdir_fid"].as_str().unwrap_or("0");
                            let page = query["_page"].as_str().unwrap_or("1");
                            let list = if mode == "incomplete" && page != "1" {
                                json!([])
                            } else if mode == "duplicate" || (parent == "0" && page == "1") {
                                json!([
                                    {"fid":"folder","file_name":"安装文件","dir":true},
                                    {"fid":"apk+/$#","file_name":"应用 1.2.apk","share_fid_token":"trusted-apk-token+/%=","size":2048}
                                ])
                            } else if parent == "0" {
                                json!([{"fid":"archive","file_name":"assets.zip","share_fid_token":"trusted-zip-token","size":1_048_576}])
                            } else {
                                json!([{"fid":"readme","file_name":"使用说明.txt","share_fid_token":"trusted-text-token","size":0}])
                            };
                            let total = if parent == "0" {3} else {1};
                            return axum::Json(json!({"status":200,"code":0,"metadata":{"_total":total},"data":{"list":list}})).into_response();
                        }
                        let data = match path {
                            "/share/sharepage/token" => json!({"stoken":"trusted-share-token"}),
                            "/file/sort" => json!({"list":[{"fid":"app-folder","file_name":FOLDER,"dir":true}]}),
                            "/share/sharepage/save" => json!({"task_id":"task"}),
                            "/task" => json!({"status":2,"save_as":{"save_as_top_fids":["owned-file"]}}),
                            "/file/download" => json!([{"download_url":format!("{base}/cdn/package.apk?sign=a+b%2Fc")}]),
                            _ => return (StatusCode::NOT_FOUND, "fixture endpoint missing").into_response(),
                        };
                        axum::Json(json!({"status":200,"code":0,"data":data})).into_response()
                    }
                }
            }));
            let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let folder = tempfile::tempdir().unwrap();
            let store = Arc::new(Store::open(folder.path()).unwrap());
            store.allow_loopback_account_origin(&base).unwrap();
            let site = json!({"spiderClass":"com.github.catvod.spider.WangPan","native":{"quarkBaseUrl":format!("{base}/quark/"),"ucBaseUrl":format!("{base}/uc/")},"header":{"Cookie":"site-private","Authorization":"site-private"}});
            let cloud = QuarkUc::new(&site, store.clone()).unwrap();
            Self {
                cloud,
                site,
                accounts: Accounts::new(store),
                state,
                started,
                resume,
                task,
                _folder: folder,
            }
        }
        async fn list(
            &self,
            provider: &str,
            share: &str,
            parent: &str,
        ) -> Result<Vec<CloudCatalogEntry>> {
            let cancel = CancellationToken::new();
            let mut request = Request::new(&self.site, 5.0, &cancel)?;
            self.cloud
                .catalog(provider, share, parent, &mut request)
                .await
        }
        async fn download(
            &self,
            provider: &str,
            share: &str,
            file: &str,
            force: bool,
        ) -> Result<Value> {
            let cancel = CancellationToken::new();
            let mut request = Request::new(&self.site, 5.0, &cancel)?;
            self.cloud
                .catalog_download(provider, share, file, force, &mut request)
                .await
        }
    }

    #[tokio::test]
    async fn catalogs_every_file_type_and_keeps_prior_directory_authorizations() {
        for (provider, account) in [("quark", Provider::Quark), ("uc", Provider::Uc)] {
            let f = Fixture::new().await;
            f.accounts
                .set_primary(account, "__pus=fixture-account")
                .unwrap();
            let root = f.list(provider, "share", "0").await.unwrap();
            assert_eq!(
                root.iter()
                    .map(|entry| entry.id.as_str())
                    .collect::<Vec<_>>(),
                ["folder", "apk+/$#", "archive"]
            );
            assert!(root[0].is_dir);
            assert_eq!(root[1].name, "应用 1.2.apk");
            assert_eq!(root[1].token, "trusted-apk-token+/%=");
            assert_eq!(root[1].size, Some(2048));
            assert_eq!(root[1].remarks, "2.0 KB");
            assert_eq!(
                f.list(provider, "share", "folder").await.unwrap()[0].id,
                "readme"
            );
            f.list(provider, "share", "0").await.unwrap();
            let downloaded = f
                .download(provider, "share", "readme", false)
                .await
                .unwrap();
            assert!(
                downloaded["url"]
                    .as_str()
                    .unwrap()
                    .ends_with("/cdn/package.apk?sign=a+b%2Fc")
            );
            assert!(downloaded["headers"].get("Cookie").is_none());
            assert!(downloaded["headers"].get("Authorization").is_none());
            let calls = &f.state.lock().unwrap().calls;
            assert_eq!(
                calls
                    .iter()
                    .find(|call| call.path.ends_with("/save"))
                    .unwrap()
                    .body["fid_token_list"],
                json!(["trusted-text-token"])
            );
            assert!(
                calls
                    .iter()
                    .all(|call| call.headers.get("authorization").is_none())
            );
            assert!(calls.iter().all(|call| !call.path.contains("/cdn/")));
            assert_eq!(
                calls
                    .iter()
                    .filter(|call| call.path.ends_with("/detail") && call.query["pdir_fid"] == "0")
                    .count(),
                4
            );
        }
    }

    #[tokio::test]
    async fn catalog_download_requires_listing_in_the_same_provider_share_and_account_scope() {
        let f = Fixture::new().await;
        f.accounts
            .set_primary(Provider::Quark, "__pus=fixture-first")
            .unwrap();
        f.accounts
            .set_primary(Provider::Uc, "__pus=fixture-uc")
            .unwrap();
        assert!(
            f.download("quark", "share", "apk+/$#", false)
                .await
                .is_err()
        );
        assert!(f.state.lock().unwrap().calls.is_empty());
        f.list("quark", "share", "0").await.unwrap();
        let before = f.state.lock().unwrap().calls.len();
        for (provider, share, file) in [
            ("uc", "share", "apk+/$#"),
            ("quark", "other-share", "apk+/$#"),
            ("quark", "share", "unlisted"),
            ("quark", "share", "folder"),
        ] {
            assert!(f.download(provider, share, file, false).await.is_err());
        }
        assert_eq!(f.state.lock().unwrap().calls.len(), before);
        f.accounts
            .set_primary(Provider::Quark, "__pus=fixture-second")
            .unwrap();
        assert!(
            f.download("quark", "share", "apk+/$#", false)
                .await
                .is_err()
        );
        assert_eq!(f.state.lock().unwrap().calls.len(), before);
        f.list("quark", "share", "0").await.unwrap();
        f.download("quark", "share", "apk+/$#", false)
            .await
            .unwrap();
        let first_downloads = f
            .state
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|call| call.path.ends_with("/file/download"))
            .count();
        f.download("quark", "share", "apk+/$#", false)
            .await
            .unwrap();
        assert_eq!(
            f.state
                .lock()
                .unwrap()
                .calls
                .iter()
                .filter(|call| call.path.ends_with("/file/download"))
                .count(),
            first_downloads
        );
        f.download("quark", "share", "apk+/$#", true).await.unwrap();
        assert_eq!(
            f.state
                .lock()
                .unwrap()
                .calls
                .iter()
                .filter(|call| call.path.ends_with("/file/download"))
                .count(),
            first_downloads + 1
        );
    }

    #[tokio::test]
    async fn catalog_tokens_cannot_be_replaced_by_legacy_player_input() {
        let f = Fixture::new().await;
        f.accounts
            .set_primary(Provider::Quark, "__pus=fixture-account")
            .unwrap();
        f.list("quark", "share", "0").await.unwrap();
        f.cloud
            .play_id(&json!({"id":"share+archive+renderer-forged-token","cloudProvider":"quark"}))
            .await
            .unwrap();
        f.download("quark", "share", "archive", false)
            .await
            .unwrap();
        let state = f.state.lock().unwrap();
        let saved = state
            .calls
            .iter()
            .find(|call| call.path.ends_with("/save"))
            .unwrap();
        assert_eq!(saved.body["fid_token_list"], json!(["trusted-zip-token"]));
    }

    #[tokio::test]
    async fn anonymous_catalogs_are_read_only_and_incomplete_pages_authorize_nothing() {
        let f = Fixture::new().await;
        assert_eq!(f.list("uc", "share", "0").await.unwrap().len(), 3);
        let before = f.state.lock().unwrap().calls.len();
        assert!(f.download("uc", "share", "archive", false).await.is_err());
        assert_eq!(f.state.lock().unwrap().calls.len(), before);
        for mode in ["incomplete", "duplicate"] {
            let f = Fixture::new().await;
            f.accounts
                .set_primary(Provider::Quark, "__pus=fixture-account")
                .unwrap();
            f.state.lock().unwrap().mode = mode.into();
            assert!(f.list("quark", "share", "0").await.is_err());
            let before = f.state.lock().unwrap().calls.len();
            assert!(
                f.download("quark", "share", "apk+/$#", false)
                    .await
                    .is_err()
            );
            assert_eq!(f.state.lock().unwrap().calls.len(), before);
        }
    }

    #[tokio::test]
    async fn switching_account_during_catalog_does_not_authorize_the_delayed_response() {
        let f = Fixture::new().await;
        f.accounts
            .set_primary(Provider::Quark, "__pus=fixture-first")
            .unwrap();
        f.state.lock().unwrap().mode = "pause".into();
        let listing = f.list("quark", "share", "0");
        let switching = async {
            f.started.notified().await;
            f.accounts
                .set_primary(Provider::Quark, "__pus=fixture-second")
                .unwrap();
            f.resume.notify_one();
        };
        let (result, _) = tokio::join!(listing, switching);
        assert!(result.is_err());
        let before = f.state.lock().unwrap().calls.len();
        assert!(
            f.download("quark", "share", "apk+/$#", false)
                .await
                .is_err()
        );
        assert_eq!(f.state.lock().unwrap().calls.len(), before);
    }
}
