// Installed WangPan helper merge/b/z, archive SHA-256
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
// Original downloads use its official locatedownload route; no directory is emptied.
use super::*;
use crate::{
    accounts::{Accounts, Provider},
    model::now,
    storage::Store,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{Rng, distributions::Alphanumeric};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const FOLDER: &str = "/CrayonShinChan";
const PREFIX: &str = "baidu-play:";
const MAX_ITEMS: usize = 20_000;
const MAX_PAGES: usize = 512;
const MAX_SHARES: usize = 64;
const MAX_FIELD: usize = 8192;
const UA: &str = "com.android.chrome/131.0.6778.200 (Linux;Android 10) AndroidXMedia3/1.5.1";
const PCS_UA: &str = "netdisk;P2SP;2.2.81.80;netdisk;11.10.4;2407FRK8EC;android-android;9;JSbridge4.4.0;jointBridge;1.1.0;";

#[derive(Clone, PartialEq, Eq)]
struct Auth {
    scope: Option<String>,
    cookie: String,
}
#[derive(Clone)]
struct File {
    id: String,
    name: String,
    path: String,
    directory: bool,
    extension: String,
}
#[derive(Clone, Default)]
struct Share {
    passcode: String,
    token: String,
    owner: String,
    id: String,
    files: HashMap<String, File>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Subtitle {
    file_id: String,
    name: String,
    extension: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlayId {
    share_id: String,
    file_id: String,
    #[serde(default)]
    subtitles: Vec<Subtitle>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Target {
    provider: String,
    kind: String,
    share_id: String,
    file_id: String,
    #[serde(default)]
    template_id: String,
}
struct Cached {
    url: Url,
    expires: u64,
}
#[derive(Default)]
struct State {
    auth: Option<Auth>,
    shares: HashMap<String, Share>,
    saved: HashMap<(String, String), String>,
    media: HashMap<(String, String), Cached>,
    token: String,
    folder: bool,
}
pub(super) struct Baidu {
    root: Url,
    pcs: Url,
    store: Arc<Store>,
    accounts: Accounts,
    state: Mutex<State>,
    writes: Mutex<()>,
}

fn field(raw: &str) -> Result<()> {
    anyhow::ensure!(
        !raw.is_empty() && raw.len() <= MAX_FIELD && !raw.chars().any(char::is_control),
        "百度字段为空、过长或含控制字符"
    );
    Ok(())
}
fn share_id(raw: &str) -> Result<()> {
    anyhow::ensure!(
        !raw.is_empty()
            && raw.len() <= 512
            && raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
        "百度分享标识无效"
    );
    Ok(())
}
fn numeric(raw: &str) -> Result<()> {
    anyhow::ensure!(
        !raw.is_empty()
            && raw.len() <= 20
            && raw.bytes().all(|b| b.is_ascii_digit())
            && raw.parse::<u64>().is_ok_and(|n| n > 0),
        "百度文件或用户标识无效"
    );
    Ok(())
}
fn number(value: &Value) -> Result<String> {
    let raw = match value {
        Value::String(v) => v.clone(),
        Value::Number(v) => v.to_string(),
        _ => bail!("百度数字标识类型无效"),
    };
    numeric(&raw)?;
    Ok(raw)
}
fn path(raw: &str) -> Result<()> {
    field(raw)?;
    anyhow::ensure!(
        raw.starts_with('/')
            && !raw.contains('\\')
            && !raw.split('/').any(|p| matches!(p, "." | "..")),
        "百度文件路径无效"
    );
    Ok(())
}
fn extension(raw: &str) -> String {
    raw.rsplit_once('.')
        .map_or("", |(_, v)| v)
        .to_ascii_lowercase()
}
fn subtitle(raw: &str) -> bool {
    matches!(raw, "srt" | "vtt" | "ass" | "ssa")
}
fn playable(raw: &str) -> bool {
    matches!(
        raw,
        "mkv"
            | "mp4"
            | "avi"
            | "mov"
            | "wmv"
            | "flv"
            | "ts"
            | "m2ts"
            | "webm"
            | "m4v"
            | "mp3"
            | "flac"
            | "m4a"
            | "wav"
            | "aac"
            | "ogg"
    )
}
fn basename(raw: &str) -> &str {
    raw.rsplit_once('.').map_or(raw, |(name, _)| name)
}
fn media_url(raw: &str) -> Result<Url> {
    field(raw)?;
    let url = Url::parse(raw).context("百度媒体地址无效")?;
    validate_url(&url)?;
    Ok(url)
}
fn target(id: &PlayId, kind: &str, file_id: &str) -> Value {
    json!({"provider":"baidu","kind":kind,"shareId":id.share_id,"fileId":file_id})
}
fn root(site: &Value, key: &str, default: &str, host: &str) -> Result<Url> {
    let url = base_url(site, key, default)?;
    anyhow::ensure!(
        (url.scheme() == "https"
            && url.host_str() == Some(host)
            && url.port_or_known_default() == Some(443))
            || (url.scheme() == "http"
                && url.host_str() == Some("127.0.0.1")
                && url.port().is_some()),
        "百度账号端点仅允许官方HTTPS或本机测试端点"
    );
    Ok(url)
}
fn rows(value: &Value) -> Result<&Vec<Value>> {
    value.as_array().context("百度列表结构无效")
}
fn more(value: &Value, len: usize, size: usize) -> Result<bool> {
    match value.get("has_more").or_else(|| value.get("hasMore")) {
        None | Some(Value::Null) => Ok(len == size),
        Some(Value::Bool(v)) => Ok(*v),
        Some(Value::Number(v)) => match v.as_u64() {
            Some(0) => Ok(false),
            Some(1) => Ok(true),
            _ => bail!("百度分页标记无效"),
        },
        _ => bail!("百度分页标记无效"),
    }
}
fn file(value: &Value) -> Result<File> {
    let id = number(&value["fs_id"])?;
    let name = value["server_filename"]
        .as_str()
        .context("百度文件缺少名称")?
        .to_owned();
    field(&name)?;
    anyhow::ensure!(
        !name.contains('/') && !name.contains('\\'),
        "百度文件名含路径分隔符"
    );
    let path_value = value["path"]
        .as_str()
        .context("百度文件缺少路径")?
        .to_owned();
    path(&path_value)?;
    let directory = match &value["isdir"] {
        Value::Bool(v) => *v,
        Value::Number(v) => match v.as_u64() {
            Some(0) => false,
            Some(1) => true,
            _ => bail!("百度目录标记无效"),
        },
        _ => bail!("百度目录标记无效"),
    };
    Ok(File {
        id,
        extension: extension(&name),
        name,
        path: path_value,
        directory,
    })
}

impl Baidu {
    pub fn new(site: &Value, store: Arc<Store>) -> Result<Self> {
        Ok(Self {
            root: root(
                site,
                "baiduBaseUrl",
                "https://pan.baidu.com/",
                "pan.baidu.com",
            )?,
            pcs: root(
                site,
                "baiduPcsBaseUrl",
                "https://d.pcs.baidu.com/",
                "d.pcs.baidu.com",
            )?,
            accounts: Accounts::new(store.clone()),
            store,
            state: Mutex::new(State::default()),
            writes: Mutex::new(()),
        })
    }
    fn auth(&self, required: bool) -> Result<Auth> {
        let value = self.accounts.credentials(Provider::Baidu)?;
        let cookie = value["cookie"].as_str().unwrap_or("").to_owned();
        anyhow::ensure!(
            cookie.len() <= 64 * 1024 && !cookie.chars().any(char::is_control),
            "百度Cookie格式无效"
        );
        let scope = value["accountScope"].as_str().map(str::to_owned);
        if let Some(scope) = &scope {
            anyhow::ensure!(
                uuid::Uuid::parse_str(scope).is_ok_and(|id| id.to_string() == *scope),
                "百度账号标识无效"
            );
        }
        anyhow::ensure!(
            !required || (!cookie.is_empty() && scope.is_some()),
            "百度 AuthRequired：请在账号设置配置Cookie"
        );
        Ok(Auth { scope, cookie })
    }
    fn assert_auth(&self, auth: &Auth) -> Result<()> {
        anyhow::ensure!(
            self.auth(false)? == *auth,
            "百度账号已清除或切换，旧请求已停止"
        );
        Ok(())
    }
    async fn sync_auth(&self, auth: &Auth) -> Result<()> {
        self.assert_auth(auth)?;
        let mut state = self.state.lock().await;
        if state.auth.as_ref() != Some(auth) {
            *state = State {
                auth: Some(auth.clone()),
                ..State::default()
            };
        }
        Ok(())
    }
    fn headers() -> Value {
        json!({"User-Agent":PCS_UA,"Accept":"*/*","Referer":"https://pan.baidu.com/"})
    }
    async fn send(
        mut address: Url,
        headers: Value,
        method: reqwest::Method,
        body: Option<(Vec<u8>, &'static str)>,
        limit: usize,
        allow_redirects: bool,
        request: &mut Request<'_>,
    ) -> Result<(u16, Vec<u8>, String)> {
        anyhow::ensure!(
            !allow_redirects || (method == reqwest::Method::GET && body.is_none()),
            "百度仅公开媒体GET可跟随重定向"
        );
        let headers = header_map(&headers)?;
        let headers = if allow_redirects {
            public_headers(&headers)
        } else {
            headers
        };
        let mut redirects = 0;
        let response = loop {
            request.assert_account_scope()?;
            validate_url(&address)?;
            request.remaining = request
                .remaining
                .checked_sub(1)
                .context("百度HTTP请求超过预算")?;
            let mut builder = request
                .client
                .request(method.clone(), address.clone())
                .headers(headers.clone())
                .timeout(Duration::from_secs_f64(request.timeout));
            if let Some((bytes, kind)) = &body {
                builder = builder
                    .header(header::CONTENT_TYPE, *kind)
                    .body(bytes.clone());
            }
            let response = tokio::select! {biased;_=request.cancel.cancelled()=>bail!("请求已取消"),response=builder.send()=>response.map_err(|e|e.without_url()).context("百度网络请求失败")?};
            request.assert_account_scope()?;
            if !response.status().is_redirection() {
                break response;
            }
            anyhow::ensure!(
                allow_redirects,
                "百度拒绝重定向HTTP {}",
                response.status().as_u16()
            );
            anyhow::ensure!(redirects < 5, "百度媒体重定向超过5次");
            redirects += 1;
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .context("百度媒体重定向缺少Location")?;
            let next = address.join(location).context("百度媒体重定向地址无效")?;
            address = next;
        };
        let status = response.status().as_u16();
        anyhow::ensure!(
            response.content_length().is_none_or(|n| n <= limit as u64),
            "百度响应超过预算"
        );
        let kind = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let mut output = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = tokio::select! {biased;_=request.cancel.cancelled()=>bail!("请求已取消"),item=stream.next()=>item}
        {
            request.assert_account_scope()?;
            let chunk = chunk
                .map_err(|e| e.without_url())
                .context("百度响应读取失败")?;
            anyhow::ensure!(
                output.len().saturating_add(chunk.len()) <= limit,
                "百度响应超过预算"
            );
            output.extend_from_slice(&chunk);
        }
        request.assert_account_scope()?;
        Ok((status, output, kind))
    }
    async fn api(
        &self,
        endpoint: &str,
        query: &[(&str, String)],
        form: Option<&[(&str, String)]>,
        auth: &Auth,
        share_token: &str,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        self.assert_auth(auth)?;
        let mut address = self.root.join(endpoint)?;
        address.query_pairs_mut().extend_pairs(query);
        if !auth.cookie.is_empty() {
            self.store
                .authorize_account_endpoint(&address, &["pan.baidu.com"])?;
        }
        let mut headers = json!({"User-Agent":UA,"Accept":"application/json;charset=UTF-8","Referer":"https://pan.baidu.com/"});
        let mut cookie = auth.cookie.clone();
        if !share_token.is_empty() {
            anyhow::ensure!(
                share_token.len() <= MAX_FIELD
                    && !share_token
                        .chars()
                        .any(|c| c.is_control() || matches!(c, ';' | '\r' | '\n')),
                "百度分享令牌格式无效"
            );
            cookie = cookie
                .split(';')
                .filter(|part| !part.trim().starts_with("BDCLND="))
                .collect::<Vec<_>>()
                .join(";");
            if !cookie.is_empty() {
                cookie.push_str("; ");
            }
            cookie.push_str("BDCLND=");
            cookie.push_str(share_token);
        }
        if !cookie.is_empty() {
            headers["Cookie"] = json!(cookie);
        }
        let body = form.map(|form| {
            (
                url::form_urlencoded::Serializer::new(String::new())
                    .extend_pairs(form)
                    .finish()
                    .into_bytes(),
                "application/x-www-form-urlencoded; charset=UTF-8",
            )
        });
        let method = if body.is_some() {
            reqwest::Method::POST
        } else {
            reqwest::Method::GET
        };
        let (status, bytes, _) = Self::send(
            address,
            headers,
            method,
            body,
            MAX_RESPONSE_BYTES,
            false,
            request,
        )
        .await?;
        self.assert_auth(auth)?;
        anyhow::ensure!(status == 200, "百度API HTTP {status}");
        let value: Value = serde_json::from_slice(&bytes).context("百度API未返回合法JSON")?;
        anyhow::ensure!(value.is_object(), "百度API响应结构无效");
        anyhow::ensure!(
            value.get("errno").is_some_and(|v| v.as_i64() == Some(0)),
            "百度API业务错误"
        );
        Ok(value)
    }
    fn share_link(raw: &str) -> Result<(String, String)> {
        field(raw)?;
        let url = Url::parse(raw.trim()).context("百度分享地址无效")?;
        validate_url(&url)?;
        anyhow::ensure!(
            url.host_str() == Some("pan.baidu.com")
                && url.port_or_known_default()
                    == Some(if url.scheme() == "https" { 443 } else { 80 }),
            "百度分享主机无效"
        );
        let parts = url
            .path_segments()
            .context("百度分享路径无效")?
            .collect::<Vec<_>>();
        anyhow::ensure!(parts.len() == 2 && parts[0] == "s", "百度分享路径无效");
        let id = parts[1]
            .strip_prefix('1')
            .context("百度分享路径缺少前导1")?
            .to_owned();
        share_id(&id)?;
        let mut code = None;
        for (key, value) in url.query_pairs() {
            if key == "pwd" {
                anyhow::ensure!(code.is_none(), "百度提取码重复");
                anyhow::ensure!(
                    value.len() <= 128 && !value.chars().any(char::is_control),
                    "百度提取码无效"
                );
                code = Some(value.into_owned());
            }
        }
        Ok((id, code.unwrap_or_default()))
    }
    async fn enumerate(
        &self,
        id: &str,
        passcode: &str,
        auth: &Auth,
        request: &mut Request<'_>,
    ) -> Result<Share> {
        let old = {
            let state = self.state.lock().await;
            state
                .shares
                .get(id)
                .filter(|s| s.passcode == passcode)
                .cloned()
        };
        let mut share = Share {
            passcode: passcode.into(),
            token: old.as_ref().map(|s| s.token.clone()).unwrap_or_default(),
            ..Share::default()
        };
        if share.token.is_empty() && !passcode.is_empty() {
            let response = self
                .api(
                    "share/verify",
                    &[
                        ("t", now().to_string()),
                        ("surl", id.into()),
                        ("channel", "chunlei".into()),
                        ("web", "1".into()),
                        ("app_id", "250528".into()),
                    ],
                    Some(&[("pwd", passcode.into())]),
                    auth,
                    "",
                    request,
                )
                .await?;
            share.token = response["randsk"]
                .as_str()
                .context("百度分享校验缺少令牌")?
                .to_owned();
            field(&share.token)?;
        }
        let mut stack = vec![(String::new(), 0_usize)];
        let mut directories = HashSet::new();
        let mut all_ids = HashSet::new();
        let mut count = 0;
        while let Some((dir, depth)) = stack.pop() {
            anyhow::ensure!(
                depth <= 64 && directories.insert(dir.clone()),
                "百度目录循环或深度超过预算"
            );
            let size = if dir.is_empty() { 20 } else { 100 };
            let mut page = 1;
            let mut signatures = HashSet::new();
            loop {
                anyhow::ensure!(page <= MAX_PAGES, "百度分享分页超过预算");
                let mut query = vec![
                    ("web", "1".into()),
                    ("app_id", "250528".into()),
                    ("channel", "chunlei".into()),
                    ("showempty", "0".into()),
                    ("view_mode", "1".into()),
                    ("desc", "1".into()),
                    ("page", page.to_string()),
                    ("num", size.to_string()),
                ];
                if dir.is_empty() {
                    query.extend([
                        ("shorturl", id.into()),
                        ("root", "1".into()),
                        ("order", "time".into()),
                    ]);
                } else {
                    query.extend([
                        ("is_from_web", "true".into()),
                        ("sekey", share.token.clone()),
                        ("uk", share.owner.clone()),
                        ("shareid", share.id.clone()),
                        ("dir", dir.clone()),
                        ("order", "other".into()),
                    ]);
                }
                let response = self
                    .api("share/list", &query, None, auth, &share.token, request)
                    .await?;
                if dir.is_empty() {
                    let owner = number(&response["uk"])?;
                    let numeric_id = number(&response["shareid"])?;
                    anyhow::ensure!(
                        (share.owner.is_empty() || share.owner == owner)
                            && (share.id.is_empty() || share.id == numeric_id),
                        "百度分享分页身份改变"
                    );
                    share.owner = owner;
                    share.id = numeric_id;
                }
                let entries = rows(&response["list"])?;
                count += entries.len();
                anyhow::ensure!(count <= MAX_ITEMS, "百度分享项目超过预算");
                let parsed = entries.iter().map(file).collect::<Result<Vec<_>>>()?;
                let signature = parsed
                    .iter()
                    .map(|f| f.id.as_str())
                    .collect::<Vec<_>>()
                    .join(",");
                anyhow::ensure!(
                    entries.is_empty() || signatures.insert(signature),
                    "百度分享返回重复分页"
                );
                for item in parsed {
                    anyhow::ensure!(
                        all_ids.insert(item.id.clone()),
                        "百度分享重复文件或目录循环"
                    );
                    let parent = item.path.rsplit_once('/').map_or("", |(p, _)| p);
                    anyhow::ensure!(
                        dir.is_empty() || parent == dir,
                        "百度分享条目不属于请求目录"
                    );
                    if item.directory {
                        anyhow::ensure!(!directories.contains(&item.path), "百度分享目录循环");
                        stack.push((item.path.clone(), depth + 1));
                    } else if playable(&item.extension) || subtitle(&item.extension) {
                        share.files.insert(item.id.clone(), item);
                    }
                }
                if !more(&response, entries.len(), size)? {
                    break;
                }
                anyhow::ensure!(!entries.is_empty(), "百度分享分页未完成却返回空页");
                page += 1;
            }
        }
        self.assert_auth(auth)?;
        let mut state = self.state.lock().await;
        anyhow::ensure!(state.auth.as_ref() == Some(auth), "百度账号上下文已失效");
        anyhow::ensure!(
            state.shares.len() < MAX_SHARES || state.shares.contains_key(id),
            "百度分享数量超过预算"
        );
        state.shares.insert(id.into(), share.clone());
        Ok(share)
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let raw = params["ids"]
            .as_array()
            .filter(|ids| ids.len() == 1)
            .and_then(|ids| ids[0].as_str())
            .or_else(|| params["id"].as_str())
            .context("百度详情需要一个分享地址")?;
        let (id, mut code) = Self::share_link(raw)?;
        let auth = self.auth(false)?;
        self.sync_auth(&auth).await?;
        if code.is_empty()
            && let Some(share) = self.state.lock().await.shares.get(&id)
        {
            code.clone_from(&share.passcode);
        }
        let share = self.enumerate(&id, &code, &auth, request).await?;
        let mut files = share
            .files
            .values()
            .filter(|f| playable(&f.extension))
            .collect::<Vec<_>>();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let subs = share
            .files
            .values()
            .filter(|f| subtitle(&f.extension))
            .collect::<Vec<_>>();
        let mut episodes = Vec::new();
        for file in files {
            let base = basename(&file.name).to_lowercase();
            let matched = subs
                .iter()
                .copied()
                .filter(|sub| {
                    let name = basename(&sub.name).to_lowercase();
                    name.contains(&base) || base.contains(&name)
                })
                .collect::<Vec<_>>();
            let selected = if matched.is_empty() {
                subs.clone()
            } else {
                matched
            };
            anyhow::ensure!(selected.len() <= 64, "百度匹配字幕超过预算");
            let play = PlayId {
                share_id: id.clone(),
                file_id: file.id.clone(),
                subtitles: selected
                    .into_iter()
                    .map(|f| Subtitle {
                        file_id: f.id.clone(),
                        name: f.name.clone(),
                        extension: f.extension.clone(),
                    })
                    .collect(),
            };
            let token = format!(
                "{PREFIX}{}",
                URL_SAFE_NO_PAD.encode(serde_json::to_vec(&play)?)
            );
            anyhow::ensure!(token.len() <= 64 * 1024, "百度播放标识超过预算");
            episodes.push(format!(
                "{}{}{}",
                file.path
                    .trim_start_matches('/')
                    .replace('#', "＃")
                    .replace('$', "＄"),
                '$',
                token
            ));
        }
        Ok(
            json!({"list":[{"vod_id":format!("https://pan.baidu.com/s/1{id}"),"vod_name":"百度网盘分享","type_name":"百度网盘","vod_play_from":"B度原画","vod_play_url":episodes.join("#")}]}),
        )
    }
    async fn player(&self, params: &Value) -> Result<Value> {
        let raw = params["id"].as_str().context("百度播放缺少标识")?;
        anyhow::ensure!(raw.len() <= 64 * 1024, "百度播放标识超过预算");
        let encoded = raw.strip_prefix(PREFIX).context("百度播放标识无效")?;
        let id: PlayId = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(encoded)
                .context("百度播放标识编码无效")?,
        )
        .context("百度播放标识结构无效")?;
        share_id(&id.share_id)?;
        numeric(&id.file_id)?;
        anyhow::ensure!(id.subtitles.len() <= 64, "百度字幕数量超过预算");
        let mut subtitles = Vec::new();
        for sub in &id.subtitles {
            numeric(&sub.file_id)?;
            field(&sub.name)?;
            anyhow::ensure!(subtitle(&sub.extension), "百度字幕格式无效");
            subtitles.push(json!({"name":sub.name,"type":sub.extension,"nativeMedia":target(&id,"subtitle",&sub.file_id)}));
        }
        Ok(
            json!({"parse":0,"jx":0,"url":"","header":Self::headers(),"nativeMedia":target(&id,"share",&id.file_id),"subtitles":subtitles}),
        )
    }
    async fn own_folder(&self, auth: &Auth, request: &mut Request<'_>) -> Result<String> {
        {
            let state = self.state.lock().await;
            if state.folder {
                return Ok(state.token.clone());
            }
        }
        let response = self
            .api(
                "api/gettemplatevariable",
                &[
                    ("clienttype", "0".into()),
                    ("app_id", "250528".into()),
                    ("web", "1".into()),
                    (
                        "fields",
                        r#"["bdstoken","token","uk","isdocuser","servertime"]"#.into(),
                    ),
                ],
                None,
                auth,
                "",
                request,
            )
            .await?;
        let token = response["result"]["bdstoken"]
            .as_str()
            .context("百度账号缺少bdstoken")?
            .to_owned();
        field(&token)?;
        let mut exists = false;
        let mut seen = HashSet::new();
        for page in 1..=MAX_PAGES {
            let response = self
                .api(
                    "api/list",
                    &[
                        ("clienttype", "0".into()),
                        ("app_id", "250528".into()),
                        ("web", "1".into()),
                        ("dir", "/".into()),
                        ("order", "time".into()),
                        ("desc", "1".into()),
                        ("num", "100".into()),
                        ("page", page.to_string()),
                    ],
                    None,
                    auth,
                    "",
                    request,
                )
                .await?;
            let entries = rows(&response["list"])?;
            let mut signature = Vec::new();
            for item in entries {
                let item = file(item)?;
                signature.push(item.id);
                if item.path == FOLDER {
                    anyhow::ensure!(item.directory, "百度专属目录名称被普通文件占用");
                    exists = true;
                }
            }
            anyhow::ensure!(
                entries.is_empty() || seen.insert(signature.join(",")),
                "百度账号目录返回重复分页"
            );
            if exists {
                break;
            }
            if !more(&response, entries.len(), 100)? {
                break;
            }
            anyhow::ensure!(
                !entries.is_empty() && page < MAX_PAGES,
                "百度账号目录分页未完成"
            );
        }
        if !exists {
            let response = self
                .api(
                    "api/create",
                    &[
                        ("a", "commit".into()),
                        ("bdstoken", token.clone()),
                        ("clienttype", "0".into()),
                        ("app_id", "250528".into()),
                        ("web", "1".into()),
                    ],
                    Some(&[
                        ("path", FOLDER.into()),
                        ("isdir", "1".into()),
                        ("block_list", "[]".into()),
                    ]),
                    auth,
                    "",
                    request,
                )
                .await?;
            number(&response["fs_id"])?;
            if let Some(returned) = response["path"].as_str() {
                anyhow::ensure!(returned == FOLDER, "百度创建目录与目标不符");
            }
        }
        self.assert_auth(auth)?;
        let mut state = self.state.lock().await;
        anyhow::ensure!(state.auth.as_ref() == Some(auth), "百度账号上下文已失效");
        state.token = token.clone();
        state.folder = true;
        Ok(token)
    }
    async fn saved_path(
        &self,
        id: &str,
        file_id: &str,
        auth: &Auth,
        request: &mut Request<'_>,
    ) -> Result<String> {
        let _guard = tokio::select! {biased;_=request.cancel.cancelled()=>bail!("请求已取消"),guard=self.writes.lock()=>guard};
        self.assert_auth(auth)?;
        let key = (id.to_owned(), file_id.to_owned());
        if let Some(path) = self.state.lock().await.saved.get(&key).cloned() {
            return Ok(path);
        }
        let cached = { self.state.lock().await.shares.get(id).cloned() };
        let share = match cached {
            Some(s) => s,
            None => self.enumerate(id, "", auth, request).await?,
        };
        anyhow::ensure!(
            share.files.contains_key(file_id),
            "百度分享中不存在请求文件"
        );
        let token = self.own_folder(auth, request).await?;
        let response = self
            .api(
                "share/transfer",
                &[
                    ("shareid", share.id),
                    ("from", share.owner),
                    ("sekey", share.token.clone()),
                    ("ondup", "newcopy".into()),
                    ("async", "1".into()),
                    ("channel", "chunlei".into()),
                    ("web", "1".into()),
                    ("app_id", "250528".into()),
                    ("bdstoken", token),
                ],
                Some(&[
                    ("fsidlist", format!("[{file_id}]")),
                    ("path", FOLDER.into()),
                ]),
                auth,
                &share.token,
                request,
            )
            .await?;
        let list = rows(&response["extra"]["list"])?;
        anyhow::ensure!(list.len() == 1, "百度转存结果数量无效");
        let saved = list[0]["to"]
            .as_str()
            .context("百度转存未返回目标路径")?
            .to_owned();
        path(&saved)?;
        anyhow::ensure!(
            saved.starts_with(&format!("{FOLDER}/")),
            "百度转存目标越出专属目录"
        );
        self.assert_auth(auth)?;
        let mut state = self.state.lock().await;
        anyhow::ensure!(state.auth.as_ref() == Some(auth), "百度账号上下文已失效");
        state.saved.insert(key, saved.clone());
        Ok(saved)
    }
    async fn download(
        &self,
        id: &str,
        file_id: &str,
        force: bool,
        auth: &Auth,
        request: &mut Request<'_>,
    ) -> Result<Url> {
        let key = (id.to_owned(), file_id.to_owned());
        if !force {
            let state = self.state.lock().await;
            if let Some(cached) = state.media.get(&key).filter(|c| c.expires > now() + 60_000) {
                return Ok(cached.url.clone());
            }
        }
        let saved = self.saved_path(id, file_id, auth, request).await?;
        let mut address = self.pcs.join("rest/2.0/pcs/file")?;
        let random = || {
            rand::thread_rng()
                .sample_iter(&Alphanumeric)
                .take(40)
                .map(char::from)
                .collect::<String>()
        };
        address.query_pairs_mut().extend_pairs([
            ("app_id", "250528".into()),
            ("method", "locatedownload".into()),
            ("check_blue", "1".into()),
            ("es", "1".into()),
            ("esl", "1".into()),
            ("path", saved),
            ("ver", "4.0".into()),
            ("dtype", "1".into()),
            ("err_ver", "1.0".into()),
            ("ehps", "1".into()),
            ("eck", "1".into()),
            ("vip", "0".into()),
            ("clienttype", "17".into()),
            ("version", "2.2.81.80".into()),
            ("time", now().to_string()),
            ("rand", random()),
            ("devuid", format!("{}|0", uuid::Uuid::new_v4().simple())),
            ("channel", "0".into()),
            ("version_app", "11.10.4".into()),
            ("apn_id", "1_0".into()),
            ("freeisp", "0".into()),
            ("queryfree", "0".into()),
            ("cuid", format!("{}|0", uuid::Uuid::new_v4().simple())),
            ("use", "0".into()),
        ]);
        let mut headers = Self::headers();
        self.store
            .authorize_account_endpoint(&address, &["d.pcs.baidu.com"])?;
        headers["Cookie"] = json!(auth.cookie);
        self.assert_auth(auth)?;
        let (status, bytes, _) = Self::send(
            address,
            headers,
            reqwest::Method::POST,
            Some((Vec::new(), "application/json; charset=utf-8")),
            MAX_RESPONSE_BYTES,
            false,
            request,
        )
        .await?;
        self.assert_auth(auth)?;
        anyhow::ensure!(status == 200, "百度下载定位HTTP {status}");
        let value: Value = serde_json::from_slice(&bytes).context("百度下载定位JSON无效")?;
        anyhow::ensure!(
            value
                .get("error_code")
                .is_none_or(|v| v.as_i64() == Some(0))
                && value.get("errno").is_none_or(|v| v.as_i64() == Some(0)),
            "百度下载定位业务错误"
        );
        let list = rows(&value["urls"])?;
        let raw = list
            .first()
            .and_then(|item| item["url"].as_str())
            .context("百度下载定位缺少地址")?;
        let url = media_url(raw)?;
        let mut expires = now() + 10 * 60 * 1000;
        for (key, value) in url.query_pairs() {
            if matches!(
                key.to_ascii_lowercase().as_str(),
                "expires" | "expire" | "deadline"
            ) && let Ok(value) = value.parse::<u64>()
            {
                expires = expires.min(if value < 100_000_000_000 {
                    value.saturating_mul(1000)
                } else {
                    value
                });
            }
        }
        anyhow::ensure!(expires > now(), "百度下载地址已过期");
        let mut state = self.state.lock().await;
        anyhow::ensure!(state.auth.as_ref() == Some(auth), "百度账号上下文已失效");
        state.media.insert(
            key,
            Cached {
                url: url.clone(),
                expires,
            },
        );
        Ok(url)
    }
    async fn media(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let target: Target =
            serde_json::from_value(params["target"].clone()).context("百度媒体目标结构无效")?;
        anyhow::ensure!(
            target.provider == "baidu"
                && matches!(target.kind.as_str(), "share" | "subtitle")
                && target.template_id.is_empty(),
            "百度媒体目标类型无效"
        );
        share_id(&target.share_id)?;
        numeric(&target.file_id)?;
        anyhow::ensure!(params["resource"].is_null(), "百度原画目标不能有子资源");
        let force = match params.get("forceRefresh") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(v)) => *v,
            _ => bail!("百度forceRefresh必须为布尔值"),
        };
        let auth = self.auth(true)?;
        self.sync_auth(&auth).await?;
        let url = self
            .download(&target.share_id, &target.file_id, force, &auth, request)
            .await?;
        if target.kind == "subtitle" {
            let (status, bytes, kind) = Self::send(
                url,
                Self::headers(),
                reqwest::Method::GET,
                None,
                4 * 1024 * 1024,
                true,
                request,
            )
            .await?;
            self.assert_auth(&auth)?;
            anyhow::ensure!(status == 200, "百度字幕HTTP {status}");
            return Ok(
                json!({"body":decode_subtitle(&bytes,&kind)?,"contentType":"application/octet-stream; charset=utf-8"}),
            );
        }
        self.assert_auth(&auth)?;
        Ok(json!({"url":url.as_str(),"header":Self::headers()}))
    }
}
fn decode_subtitle(bytes: &[u8], kind: &str) -> Result<String> {
    let (text, bad) = if let Some((encoding, _)) = encoding_rs::Encoding::for_bom(bytes) {
        let (text, _, bad) = encoding.decode(bytes);
        (text.into_owned(), bad)
    } else if let Some(label) = kind.split(';').find_map(|part| {
        part.trim()
            .split_once('=')
            .filter(|(k, _)| k.eq_ignore_ascii_case("charset"))
            .map(|(_, v)| v)
    }) {
        let encoding =
            encoding_rs::Encoding::for_label(label.trim_matches(['\"', '\'']).as_bytes())
                .context("百度字幕编码不支持")?;
        let (text, _, bad) = encoding.decode(bytes);
        (text.into_owned(), bad)
    } else if let Ok(text) = std::str::from_utf8(bytes) {
        (text.to_owned(), false)
    } else {
        let (text, _, bad) = encoding_rs::GB18030.decode(bytes);
        (text.into_owned(), bad)
    };
    anyhow::ensure!(!bad && !text.contains('\0'), "百度字幕编码无效");
    Ok(text.trim_start_matches('\u{feff}').to_owned())
}
impl SourceAdapter for Baidu {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            if matches!(method, "player" | "media") {
                request.account_scope(Provider::Baidu, &self.accounts)?;
            }
            match method {
                "detail" => self.detail(params, request).await,
                "player" => self.player(params).await,
                "media" => self.media(params, request).await,
                _ => bail!("百度没有{method}协议"),
            }
        })
    }
}
