// Installed WangPan helper merge/b/C, archive SHA-256
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
// The official web client confirms data.list/hasMore/cursor pagination and code.
use super::*;
use crate::{
    accounts::{Accounts, Provider},
    model::now,
    storage::Store,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const PREFIX: &str = "guangya-play:";
const FOLDER: &str = "CrayonShinChan";
const MAX_ITEMS: usize = 20_000;
const MAX_PAGES: usize = 256;
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/147.0.0.0 Safari/537.36 Edg/147.0.0.0";

#[derive(Clone, Default, PartialEq, Eq)]
struct Auth {
    scope: Option<String>,
    access: String,
    refresh: String,
    client: String,
    expires: Option<u64>,
}
#[derive(Clone)]
struct File {
    id: String,
    name: String,
    parent: String,
    directory: bool,
    extension: String,
    mime: String,
    size: Option<u64>,
}
#[derive(Clone)]
struct Share {
    token: String,
    files: HashMap<String, File>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Subtitle {
    file_id: String,
    name: String,
    extension: String,
}
#[derive(Serialize, Deserialize)]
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
    folder: Option<String>,
    saved: HashMap<(String, String), String>,
    media: HashMap<(String, String), Cached>,
}
pub(super) struct Guangya {
    root: Url,
    account_root: Url,
    store: Arc<Store>,
    accounts: Accounts,
    state: Mutex<State>,
    writes: Mutex<()>,
    tokens: Mutex<()>,
}
fn field(raw: &str) -> Result<()> {
    anyhow::ensure!(
        !raw.is_empty() && raw.len() <= 8192 && !raw.chars().any(char::is_control),
        "光鸭字段为空、过长或含控制字符"
    );
    Ok(())
}
fn identifier(raw: &str) -> Result<()> {
    anyhow::ensure!(
        !raw.is_empty()
            && raw.len() <= 512
            && raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "光鸭文件或分享标识无效"
    );
    Ok(())
}
fn extension(raw: &str) -> String {
    raw.rsplit_once('.')
        .map_or("", |(_, ext)| ext)
        .to_ascii_lowercase()
}
fn subtitle(raw: &str) -> bool {
    matches!(raw, "srt" | "vtt" | "ass" | "ssa")
}
fn basename(raw: &str) -> &str {
    raw.rsplit_once('.').map_or(raw, |(name, _)| name)
}
fn media_url(raw: &str) -> Result<Url> {
    field(raw)?;
    anyhow::ensure!(!raw.contains('\\'), "光鸭媒体URL含反斜线");
    let url = Url::parse(raw).context("光鸭媒体URL无效")?;
    validate_url(&url)?;
    anyhow::ensure!(
        url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
        "光鸭媒体URL含凭据或片段"
    );
    Ok(url)
}
fn root(site: &Value, key: &str, default: &str, host: &str) -> Result<Url> {
    let raw = site["native"][key].as_str().unwrap_or(default);
    let url = media_url(raw)?;
    anyhow::ensure!(
        url.query().is_none() && url.path().ends_with('/'),
        "光鸭端点必须为无查询的目录URL"
    );
    anyhow::ensure!(
        (url.scheme() == "https"
            && url.host_str() == Some(host)
            && url.port_or_known_default() == Some(443))
            || (url.scheme() == "http"
                && url.host_str() == Some("127.0.0.1")
                && url.port().is_some()),
        "光鸭账号端点仅允许官方HTTPS或本机测试端点"
    );
    Ok(url)
}
fn parse_file(value: &Value) -> Result<File> {
    let id = value["fileId"]
        .as_str()
        .context("光鸭文件缺少fileId")?
        .to_owned();
    identifier(&id)?;
    let name = value["fileName"]
        .as_str()
        .context("光鸭文件缺少fileName")?
        .to_owned();
    field(&name)?;
    anyhow::ensure!(!name.contains(['/', '\\']), "光鸭文件名含路径分隔符");
    let parent = value["parentId"]
        .as_str()
        .context("光鸭文件缺少parentId")?
        .to_owned();
    if !parent.is_empty() {
        identifier(&parent)?;
    }
    let kind = match &value["resType"] {
        Value::String(v) => v.as_str(),
        Value::Number(v) if v.as_u64() == Some(1) => "1",
        Value::Number(v) if v.as_u64() == Some(2) => "2",
        _ => bail!("光鸭resType无效"),
    };
    anyhow::ensure!(matches!(kind, "1" | "2"), "光鸭resType无效");
    let mime = value["mineType"].as_str().unwrap_or("").to_owned();
    anyhow::ensure!(
        mime.len() <= 256 && !mime.chars().any(char::is_control),
        "光鸭mineType无效"
    );
    let size = match value.get("fileSize") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().context("光鸭文件大小无效")?),
    };
    Ok(File {
        id,
        name: name.clone(),
        parent,
        directory: kind == "2",
        extension: extension(&name),
        mime,
        size,
    })
}
fn rows(value: &Value) -> Result<&Vec<Value>> {
    value.as_array().context("光鸭列表结构无效")
}
fn cursor(data: &Value, len: usize) -> Result<Option<Value>> {
    let more = match data.get("hasMore") {
        None | Some(Value::Null) => len == 200,
        Some(Value::Bool(v)) => *v,
        _ => bail!("光鸭分页标记无效"),
    };
    if !more {
        return Ok(None);
    }
    anyhow::ensure!(len > 0, "光鸭分页空页未完成");
    let value = &data["cursor"];
    match value {
        Value::String(v) => field(v)?,
        Value::Number(v) => {
            anyhow::ensure!(v.as_u64().is_some_and(|v| v > 0), "光鸭游标无效");
        }
        _ => bail!("光鸭分页缺少有效cursor"),
    };
    Ok(Some(value.clone()))
}
fn ok(value: &Value) -> Result<&Value> {
    anyhow::ensure!(
        value.get("code").is_none_or(|v| v.as_i64() == Some(0))
            && value.get("error").is_none_or(Value::is_null)
            && value
                .get("msg")
                .is_none_or(|v| v.as_str() == Some("success")),
        "光鸭API业务错误"
    );
    value
        .get("data")
        .filter(|v| v.is_object())
        .context("光鸭响应缺少data对象")
}
fn target(id: &PlayId, kind: &str, file_id: &str) -> Value {
    json!({"provider":"guangya","kind":kind,"shareId":id.share_id,"fileId":file_id,"templateId":""})
}

impl Guangya {
    pub fn new(site: &Value, store: Arc<Store>) -> Result<Self> {
        Ok(Self {
            root: root(
                site,
                "guangyaBaseUrl",
                "https://api.guangyapan.com/nd.bizuserres.s/v1/",
                "api.guangyapan.com",
            )?,
            account_root: root(
                site,
                "guangyaAuthBaseUrl",
                "https://account.guangyapan.com/v1/",
                "account.guangyapan.com",
            )?,
            accounts: Accounts::new(store.clone()),
            store,
            state: Mutex::new(State::default()),
            writes: Mutex::new(()),
            tokens: Mutex::new(()),
        })
    }
    fn auth(&self, required: bool) -> Result<Auth> {
        let v = self.accounts.credentials(Provider::Guangya)?;
        for key in ["accessToken", "refreshToken", "clientId"] {
            if let Some(raw) = v.get(key).filter(|v| !v.is_null()) {
                let raw = raw.as_str().context("光鸭账号字段类型无效")?;
                anyhow::ensure!(
                    raw.len() <= 64 * 1024
                        && !raw
                            .chars()
                            .any(|c: char| c.is_control() || c.is_whitespace()),
                    "光鸭账号字段过长或含控制字符"
                );
            }
        }
        if let Some(kind) = v.get("tokenType").filter(|v| !v.is_null()) {
            anyhow::ensure!(
                kind.as_str()
                    .is_some_and(|k| k.eq_ignore_ascii_case("Bearer")),
                "光鸭仅支持Bearer OAuth令牌"
            );
        }
        let scope = v["accountScope"].as_str().map(str::to_owned);
        if let Some(scope) = &scope {
            anyhow::ensure!(
                uuid::Uuid::parse_str(scope).is_ok_and(|id| id.to_string() == *scope),
                "光鸭账号标识无效"
            );
        }
        let expires = match v.get("expiresAt") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_u64().context("光鸭有效期无效")?),
        };
        let auth = Auth {
            scope,
            access: v["accessToken"].as_str().unwrap_or("").to_owned(),
            refresh: v["refreshToken"].as_str().unwrap_or("").to_owned(),
            client: v["clientId"].as_str().unwrap_or("").to_owned(),
            expires,
        };
        anyhow::ensure!(
            !required || (!auth.access.is_empty() && auth.scope.is_some()),
            "光鸭 AuthRequired：请在账号设置配置Access Token或自有应用OAuth JSON"
        );
        Ok(auth)
    }
    fn assert_auth(&self, auth: &Auth) -> Result<()> {
        // OAuth rotation preserves the account scope; a user replacement does not.
        anyhow::ensure!(
            self.auth(false)?.scope == auth.scope,
            "光鸭账号已清除或切换，旧请求已停止"
        );
        Ok(())
    }
    async fn sync_auth(&self, auth: &Auth) -> Result<()> {
        let mut state = self.state.lock().await;
        self.assert_auth(auth)?;
        if state
            .auth
            .as_ref()
            .is_some_and(|old| old.scope != auth.scope)
        {
            *state = State::default();
        }
        state.auth = Some(auth.clone());
        Ok(())
    }
    fn headers() -> Value {
        json!({"User-Agent":UA,"Accept":"*/*","Referer":"https://www.guangyapan.com/"})
    }
    async fn send(
        mut url: Url,
        headers: Value,
        body: Option<Value>,
        limit: usize,
        redirects: bool,
        request: &mut Request<'_>,
    ) -> Result<(u16, Vec<u8>, String)> {
        anyhow::ensure!(
            !redirects || body.is_none(),
            "光鸭仅公开媒体GET可跟随重定向"
        );
        let headers = header_map(&headers)?;
        let headers = if redirects {
            public_headers(&headers)
        } else {
            headers
        };
        let mut count = 0;
        let response = loop {
            request.assert_account_scope()?;
            validate_url(&url)?;
            request.remaining = request
                .remaining
                .checked_sub(1)
                .context("光鸭HTTP请求超过预算")?;
            let mut builder = request
                .client
                .request(
                    if body.is_some() {
                        reqwest::Method::POST
                    } else {
                        reqwest::Method::GET
                    },
                    url.clone(),
                )
                .headers(headers.clone())
                .timeout(Duration::from_secs_f64(request.timeout));
            if let Some(body) = &body {
                builder = builder.json(body);
            }
            let response = tokio::select! {biased;_=request.cancel.cancelled()=>bail!("请求已取消"),v=builder.send()=>v.map_err(|e|e.without_url()).context("光鸭网络请求失败")?};
            request.assert_account_scope()?;
            if !response.status().is_redirection() {
                break response;
            }
            anyhow::ensure!(
                redirects,
                "光鸭拒绝重定向HTTP {}",
                response.status().as_u16()
            );
            anyhow::ensure!(count < 5, "光鸭媒体重定向超过5次");
            count += 1;
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .context("光鸭媒体重定向缺少Location")?;
            url = media_url(
                url.join(location)
                    .context("光鸭媒体重定向URL无效")?
                    .as_str(),
            )?;
        };
        let status = response.status().as_u16();
        anyhow::ensure!(
            response.content_length().is_none_or(|n| n <= limit as u64),
            "光鸭响应超过预算"
        );
        let kind = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = tokio::select! {biased;_=request.cancel.cancelled()=>bail!("请求已取消"),v=stream.next()=>v}
        {
            request.assert_account_scope()?;
            let chunk = chunk
                .map_err(|e| e.without_url())
                .context("光鸭响应读取失败")?;
            anyhow::ensure!(
                bytes.len().saturating_add(chunk.len()) <= limit,
                "光鸭响应超过预算"
            );
            bytes.extend_from_slice(&chunk);
        }
        request.assert_account_scope()?;
        Ok((status, bytes, kind))
    }
    async fn refresh(&self, auth: &mut Auth, request: &mut Request<'_>) -> Result<()> {
        let _guard = tokio::select! {biased;_=request.cancel.cancelled()=>bail!("请求已取消"),guard=self.tokens.lock()=>guard};
        let current = self.auth(true)?;
        anyhow::ensure!(
            current.scope == auth.scope,
            "光鸭账号已清除或切换，旧刷新已停止"
        );
        if current != *auth {
            *auth = current;
            self.sync_auth(auth).await?;
            return Ok(());
        }
        anyhow::ensure!(
            !auth.refresh.is_empty(),
            "光鸭 Access Token已失效：请重新填写OAuth授权结果"
        );
        anyhow::ensure!(
            !auth.client.is_empty(),
            "光鸭刷新需要用户自有应用client_id；不会使用归档内置应用"
        );
        let address = self.account_root.join("auth/token")?;
        self.store
            .authorize_account_endpoint(&address, &["account.guangyapan.com"])?;
        let (status,bytes,_)=Self::send(address,json!({"User-Agent":UA,"Accept":"application/json"}),Some(json!({"client_id":auth.client,"grant_type":"refresh_token","refresh_token":auth.refresh})),MAX_RESPONSE_BYTES,false,request).await?;
        self.assert_auth(auth)?;
        anyhow::ensure!(status == 200, "光鸭OAuth刷新HTTP {status}");
        let value: Value = serde_json::from_slice(&bytes).context("光鸭OAuth响应JSON无效")?;
        anyhow::ensure!(value.get("error").is_none(), "光鸭OAuth刷新失败");
        let access = value["access_token"]
            .as_str()
            .context("光鸭OAuth缺少access_token")?;
        field(access)?;
        let refresh = value
            .get("refresh_token")
            .map_or(Ok(auth.refresh.as_str()), |v| {
                v.as_str().context("光鸭refresh_token类型无效")
            })?;
        field(refresh)?;
        let kind = value
            .get("token_type")
            .map_or(Ok("Bearer"), |v| v.as_str().context("光鸭token_type无效"))?;
        anyhow::ensure!(
            kind.eq_ignore_ascii_case("Bearer"),
            "光鸭OAuth仅支持Bearer令牌"
        );
        let seconds = value["expires_in"]
            .as_u64()
            .filter(|v| *v > 0 && *v <= 31_536_000)
            .context("光鸭OAuth有效期无效")?;
        anyhow::ensure!(
            !access.chars().any(char::is_whitespace) && !refresh.chars().any(char::is_whitespace),
            "光鸭OAuth令牌含空白字符"
        );
        let patch = json!({"accessToken":access,"refreshToken":refresh,"tokenType":"Bearer","expiresAt":now().saturating_add(seconds*1000)});
        self.assert_auth(auth)?;
        self.accounts.update_scoped(
            Provider::Guangya,
            auth.scope.as_deref().context("光鸭账号标识缺失")?,
            &patch,
        )?;
        *auth = self.auth(true)?;
        self.sync_auth(auth).await
    }
    async fn api(
        &self,
        endpoint: &str,
        body: Value,
        auth: &mut Auth,
        authorized: bool,
        read: bool,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let address = self.root.join(endpoint)?;
        if authorized {
            self.store
                .authorize_account_endpoint(&address, &["api.guangyapan.com"])?;
        }
        let mut refreshed = authorized && auth.expires.is_some_and(|v| v <= now() + 30_000);
        if refreshed {
            self.refresh(auth, request).await?;
        }
        loop {
            self.assert_auth(auth)?;
            let mut headers = json!({"User-Agent":UA,"Accept":"application/json, text/plain, */*","Referer":"https://www.guangyapan.com/"});
            if authorized {
                headers["Authorization"] = json!(format!("Bearer {}", auth.access));
            }
            let (status, bytes, _) = Self::send(
                address.clone(),
                headers,
                Some(body.clone()),
                MAX_RESPONSE_BYTES,
                false,
                request,
            )
            .await?;
            self.assert_auth(auth)?;
            let value: Value = if matches!(status, 200 | 401) {
                serde_json::from_slice(&bytes).unwrap_or(Value::Null)
            } else {
                Value::Null
            };
            let unauthenticated =
                status == 401 || value["error"].as_str() == Some("unauthenticated");
            if authorized && read && unauthenticated && !refreshed {
                self.refresh(auth, request).await?;
                refreshed = true;
                continue;
            }
            anyhow::ensure!(status == 200, "光鸭API HTTP {status}");
            ok(&value)?;
            return Ok(value);
        }
    }
    fn share_link(raw: &str) -> Result<(String, String)> {
        let url = media_url(raw)?;
        anyhow::ensure!(
            url.scheme() == "https"
                && matches!(
                    url.host_str(),
                    Some("guangyapan.com" | "www.guangyapan.com")
                )
                && url.port_or_known_default() == Some(443),
            "光鸭分享地址域名无效"
        );
        let parts = url
            .path_segments()
            .context("光鸭分享路径无效")?
            .collect::<Vec<_>>();
        anyhow::ensure!(parts.len() == 2 && parts[0] == "s", "光鸭分享路径无效");
        identifier(parts[1])?;
        let mut code = String::new();
        let mut seen = false;
        for (key, value) in url.query_pairs() {
            if key == "code" {
                anyhow::ensure!(!seen, "光鸭提取码重复");
                seen = true;
                field(&value)?;
                anyhow::ensure!(value.len() <= 128, "光鸭提取码过长");
                code = value.into_owned();
            }
        }
        Ok((parts[1].to_owned(), code))
    }
    async fn enumerate(
        &self,
        id: &str,
        code: &str,
        auth: &mut Auth,
        request: &mut Request<'_>,
    ) -> Result<Share> {
        let mut body = json!({"shareId":id});
        if !code.is_empty() {
            body["code"] = json!(code);
        }
        let response = self
            .api("get_share_access_token", body, auth, false, true, request)
            .await?;
        let token = ok(&response)?["accessToken"]
            .as_str()
            .context("光鸭分享缺少accessToken")?
            .to_owned();
        field(&token)?;
        let mut stack = vec![(String::new(), String::new(), 0usize)];
        let mut dirs = HashSet::new();
        let mut files = HashMap::new();
        while let Some((parent, label, depth)) = stack.pop() {
            anyhow::ensure!(
                depth <= 64 && dirs.insert(parent.clone()),
                "光鸭分享目录循环或过深"
            );
            let mut next: Option<Value> = None;
            let mut pages = HashSet::new();
            let mut signatures = HashSet::new();
            for page in 0..MAX_PAGES {
                let mut body = json!({"accessToken":token,"orderBy":0,"pageSize":200,"parentId":parent,"sortType":0});
                if let Some(cursor) = &next {
                    body["cursor"] = cursor.clone();
                }
                let response = self
                    .api(
                        "get_share_page_files_list",
                        body,
                        auth,
                        false,
                        true,
                        request,
                    )
                    .await?;
                let data = ok(&response)?;
                let entries = rows(&data["list"])?;
                let mut signature = Vec::new();
                for row in entries {
                    let mut file = parse_file(row)?;
                    anyhow::ensure!(file.parent == parent, "光鸭分享条目越出请求目录");
                    signature.push(file.id.clone());
                    if file.directory {
                        stack.push((file.id.clone(), format!("{label}{}/", file.name), depth + 1));
                    } else {
                        file.parent = label.clone();
                    }
                    anyhow::ensure!(files.len() < MAX_ITEMS, "光鸭分享条目超过预算");
                    anyhow::ensure!(
                        files.insert(file.id.clone(), file).is_none(),
                        "光鸭分享返回重复文件"
                    );
                }
                anyhow::ensure!(
                    entries.is_empty() || signatures.insert(signature),
                    "光鸭分享返回重复分页"
                );
                next = cursor(data, entries.len())?;
                let Some(cursor) = &next else { break };
                anyhow::ensure!(
                    pages.insert(cursor.to_string()) && page + 1 < MAX_PAGES,
                    "光鸭分享游标重复或分页超过预算"
                );
            }
        }
        let share = Share { token, files };
        let mut state = self.state.lock().await;
        self.assert_auth(auth)?;
        if state.shares.len() >= 64 && !state.shares.contains_key(id) {
            state.shares.clear();
        }
        state.shares.insert(id.to_owned(), share.clone());
        Ok(share)
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let ids = params["ids"]
            .as_array()
            .filter(|v| v.len() == 1)
            .context("光鸭详情需要一个分享链接")?;
        let (id, code) = Self::share_link(ids[0].as_str().context("光鸭分享地址必须是字符串")?)?;
        let mut auth = self.auth(false)?;
        self.sync_auth(&auth).await?;
        let share = self.enumerate(&id, &code, &mut auth, request).await?;
        let mut files = share
            .files
            .values()
            .filter(|f| !f.directory && !subtitle(&f.extension) && f.mime.starts_with("video"))
            .collect::<Vec<_>>();
        files.sort_by(|a, b| a.parent.cmp(&b.parent).then_with(|| a.name.cmp(&b.name)));
        let mut episodes = Vec::new();
        for file in files {
            let name = basename(&file.name).to_lowercase();
            let mut subtitles = share
                .files
                .values()
                .filter(|f| {
                    !f.directory
                        && subtitle(&f.extension)
                        && f.parent == file.parent
                        && (basename(&f.name).to_lowercase().starts_with(&name))
                })
                .map(|f| Subtitle {
                    file_id: f.id.clone(),
                    name: f.name.clone(),
                    extension: f.extension.clone(),
                })
                .collect::<Vec<_>>();
            subtitles.sort_by(|a, b| a.name.cmp(&b.name));
            anyhow::ensure!(subtitles.len() <= 64, "光鸭字幕数量超过预算");
            let play = PlayId {
                share_id: id.clone(),
                file_id: file.id.clone(),
                subtitles,
            };
            let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&play)?);
            let title = format!("{}{}", file.parent, file.name).replace(['#', '$', '+'], " ");
            episodes.push(format!("{title}{sep}{PREFIX}{encoded}", sep = '$'));
        }
        anyhow::ensure!(!episodes.is_empty(), "光鸭分享没有可播放文件");
        Ok(
            json!({"list":[{"vod_id":format!("https://www.guangyapan.com/s/{id}"),"vod_name":"光鸭网盘分享","type_name":"光鸭网盘","vod_play_from":"GY原画","vod_play_url":episodes.join("#")}]}),
        )
    }
    fn player(params: &Value) -> Result<Value> {
        let raw = params["id"].as_str().context("光鸭播放缺少标识")?;
        anyhow::ensure!(raw.len() <= 64 * 1024, "光鸭播放标识超过预算");
        let id: PlayId = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(raw.strip_prefix(PREFIX).context("光鸭播放标识无效")?)
                .context("光鸭播放标识编码无效")?,
        )
        .context("光鸭播放标识结构无效")?;
        identifier(&id.share_id)?;
        identifier(&id.file_id)?;
        anyhow::ensure!(id.subtitles.len() <= 64, "光鸭字幕数量超过预算");
        let mut subtitles = Vec::new();
        for sub in &id.subtitles {
            identifier(&sub.file_id)?;
            field(&sub.name)?;
            anyhow::ensure!(subtitle(&sub.extension), "光鸭字幕格式无效");
            subtitles.push(json!({"name":sub.name,"type":sub.extension,"nativeMedia":target(&id,"subtitle",&sub.file_id)}));
        }
        Ok(
            json!({"parse":0,"jx":0,"url":"","header":Self::headers(),"nativeMedia":target(&id,"share",&id.file_id),"subtitles":subtitles}),
        )
    }
    async fn own_folder(&self, auth: &mut Auth, request: &mut Request<'_>) -> Result<String> {
        let state = self.state.lock().await;
        self.assert_auth(auth)?;
        if let Some(folder) = state.folder.clone() {
            return Ok(folder);
        }
        drop(state);
        let mut seen = HashSet::new();
        let mut folder = None;
        for page in 0..MAX_PAGES {
            let response = self
                .api(
                    "file/search_files",
                    json!({"page":page,"pageSize":200,"name":FOLDER}),
                    auth,
                    true,
                    true,
                    request,
                )
                .await?;
            let list = rows(&ok(&response)?["list"])?;
            let mut signature = Vec::new();
            for row in list {
                let file = parse_file(row)?;
                signature.push(file.id.clone());
                if file.name == FOLDER && file.parent.is_empty() {
                    anyhow::ensure!(file.directory, "光鸭专属目录名被普通文件占用");
                    anyhow::ensure!(folder.is_none(), "光鸭专属目录不唯一");
                    folder = Some(file.id);
                }
            }
            if list.is_empty() {
                break;
            }
            anyhow::ensure!(
                seen.insert(signature) && page + 1 < MAX_PAGES,
                "光鸭搜索分页重复或未完成"
            );
        }
        let folder = if let Some(folder) = folder {
            folder
        } else {
            let response = self
                .api(
                    "file/create_dir",
                    json!({"parentId":"","dirName":FOLDER,"failIfNameExist":true}),
                    auth,
                    true,
                    false,
                    request,
                )
                .await?;
            ok(&response)?["fileId"]
                .as_str()
                .context("光鸭创建目录缺少fileId")?
                .to_owned()
        };
        identifier(&folder)?;
        let mut state = self.state.lock().await;
        self.assert_auth(auth)?;
        state.folder = Some(folder.clone());
        Ok(folder)
    }
    async fn account_files(
        &self,
        parent: &str,
        auth: &mut Auth,
        request: &mut Request<'_>,
    ) -> Result<Vec<File>> {
        let mut next: Option<Value> = None;
        let mut cursors = HashSet::new();
        let mut ids = HashSet::new();
        let mut output = Vec::new();
        for page in 0..MAX_PAGES {
            let mut body = json!({"parentId":parent,"orderBy":0,"sortType":0,"pageSize":200});
            if let Some(cursor) = &next {
                body["cursor"] = cursor.clone();
            }
            let response = self
                .api("file/get_file_list", body, auth, true, true, request)
                .await?;
            let data = ok(&response)?;
            let list = rows(&data["list"])?;
            for row in list {
                let file = parse_file(row)?;
                anyhow::ensure!(file.parent == parent, "光鸭账号条目越出专属目录");
                anyhow::ensure!(
                    ids.insert(file.id.clone()) && output.len() < MAX_ITEMS,
                    "光鸭账号文件重复或超过预算"
                );
                output.push(file);
            }
            next = cursor(data, list.len())?;
            let Some(cursor) = &next else { break };
            anyhow::ensure!(
                cursors.insert(cursor.to_string()) && page + 1 < MAX_PAGES,
                "光鸭账号目录游标重复或未完成"
            );
        }
        Ok(output)
    }
    async fn saved_file(
        &self,
        id: &str,
        file_id: &str,
        auth: &mut Auth,
        request: &mut Request<'_>,
    ) -> Result<String> {
        let _guard = tokio::select! {biased;_=request.cancel.cancelled()=>bail!("请求已取消"),guard=self.writes.lock()=>guard};
        let key = (id.to_owned(), file_id.to_owned());
        let state = self.state.lock().await;
        self.assert_auth(auth)?;
        if let Some(saved) = state.saved.get(&key).cloned() {
            return Ok(saved);
        }
        let cached = state.shares.get(id).cloned();
        drop(state);
        let share = match cached {
            Some(v) => v,
            None => self.enumerate(id, "", auth, request).await?,
        };
        let source = share
            .files
            .get(file_id)
            .filter(|f| !f.directory)
            .context("光鸭分享中不存在请求文件")?;
        let folder = self.own_folder(auth, request).await?;
        let before = self
            .account_files(&folder, auth, request)
            .await?
            .into_iter()
            .map(|f| f.id)
            .collect::<HashSet<_>>();
        let response = self
            .api(
                "restore_share",
                json!({"parentId":folder,"accessToken":share.token,"fileIds":[file_id]}),
                auth,
                true,
                false,
                request,
            )
            .await?;
        let task = ok(&response)?["taskId"]
            .as_str()
            .context("光鸭转存缺少taskId")?
            .to_owned();
        identifier(&task)?;
        for attempt in 0..30 {
            let response = self
                .api(
                    "get_task_status",
                    json!({"taskId":task}),
                    auth,
                    true,
                    true,
                    request,
                )
                .await?;
            let data = ok(&response)?;
            if let Some(code) = data["detail"].get("code") {
                anyhow::ensure!(code.as_i64() == Some(0), "光鸭转存任务业务错误");
            }
            match data["status"].as_u64() {
                Some(2) => break,
                Some(0 | 1) => {
                    anyhow::ensure!(attempt < 29, "光鸭转存任务超时");
                    tokio::select! {biased;_=request.cancel.cancelled()=>bail!("请求已取消"),_=tokio::time::sleep(Duration::from_millis(100))=>{}}
                }
                _ => bail!("光鸭转存任务失败或状态无效"),
            }
        }
        let mut saved = None;
        for attempt in 0..3 {
            let files = self.account_files(&folder, auth, request).await?;
            let candidates = files
                .into_iter()
                .filter(|f| {
                    !f.directory
                        && !before.contains(&f.id)
                        && f.name == source.name
                        && (source.size.is_none() || f.size == source.size)
                })
                .collect::<Vec<_>>();
            anyhow::ensure!(
                candidates.len() <= 1,
                "光鸭转存结果不唯一，拒绝选择无关文件"
            );
            if let Some(file) = candidates.into_iter().next() {
                saved = Some(file.id);
                break;
            }
            if attempt < 2 {
                tokio::select! {biased;_=request.cancel.cancelled()=>bail!("请求已取消"),_=tokio::time::sleep(Duration::from_millis(100))=>{}}
            }
        }
        let saved = saved.context("光鸭转存结果未能与专属目录新文件对应")?;
        let mut state = self.state.lock().await;
        self.assert_auth(auth)?;
        state.saved.insert(key, saved.clone());
        Ok(saved)
    }
    async fn download(
        &self,
        id: &str,
        file_id: &str,
        force: bool,
        auth: &mut Auth,
        request: &mut Request<'_>,
    ) -> Result<Url> {
        let key = (id.to_owned(), file_id.to_owned());
        if !force {
            let state = self.state.lock().await;
            self.assert_auth(auth)?;
            if let Some(cached) = state.media.get(&key).filter(|c| c.expires > now() + 60_000) {
                return Ok(cached.url.clone());
            }
        }
        let saved = self.saved_file(id, file_id, auth, request).await?;
        let token = self
            .state
            .lock()
            .await
            .shares
            .get(id)
            .context("光鸭分享上下文已失效")?
            .token
            .clone();
        let response = self
            .api(
                "get_res_download_url",
                json!({"accessToken":token,"fileId":saved}),
                auth,
                true,
                true,
                request,
            )
            .await?;
        let data = ok(&response)?;
        let raw = data["signedURL"]
            .as_str()
            .or_else(|| data["downloadUrl"].as_str())
            .context("光鸭下载缺少signedURL/downloadUrl")?;
        let url = media_url(raw)?;
        let mut expires = now() + 600_000;
        for (key, value) in url.query_pairs() {
            if matches!(key.as_ref(), "expires" | "expire" | "deadline")
                && let Ok(value) = value.parse::<u64>()
            {
                expires = expires.min(if value < 10_000_000_000 {
                    value.saturating_mul(1000)
                } else {
                    value
                });
            }
        }
        anyhow::ensure!(expires > now(), "光鸭下载地址已过期");
        let mut state = self.state.lock().await;
        self.assert_auth(auth)?;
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
            serde_json::from_value(params["target"].clone()).context("光鸭媒体目标结构无效")?;
        anyhow::ensure!(
            target.provider == "guangya"
                && matches!(target.kind.as_str(), "share" | "subtitle")
                && target.template_id.is_empty(),
            "光鸭媒体目标类型无效"
        );
        identifier(&target.share_id)?;
        identifier(&target.file_id)?;
        anyhow::ensure!(params["resource"].is_null(), "光鸭原画目标不能有子资源");
        let force = match params.get("forceRefresh") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(v)) => *v,
            _ => bail!("光鸭forceRefresh必须为布尔值"),
        };
        let mut auth = self.auth(true)?;
        self.sync_auth(&auth).await?;
        let url = self
            .download(&target.share_id, &target.file_id, force, &mut auth, request)
            .await?;
        if target.kind == "subtitle" {
            let (status, bytes, kind) =
                Self::send(url, Self::headers(), None, 4 * 1024 * 1024, true, request).await?;
            self.assert_auth(&auth)?;
            anyhow::ensure!(status == 200, "光鸭字幕HTTP {status}");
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
            .filter(|(key, _)| key.eq_ignore_ascii_case("charset"))
            .map(|(_, v)| v)
    }) {
        let encoding =
            encoding_rs::Encoding::for_label(label.trim_matches(['\"', '\'']).as_bytes())
                .context("光鸭字幕编码不支持")?;
        let (text, _, bad) = encoding.decode(bytes);
        (text.into_owned(), bad)
    } else if let Ok(text) = std::str::from_utf8(bytes) {
        (text.to_owned(), false)
    } else {
        let (text, _, bad) = encoding_rs::GB18030.decode(bytes);
        (text.into_owned(), bad)
    };
    anyhow::ensure!(!bad && !text.contains('\0'), "光鸭字幕编码无效");
    Ok(text.trim_start_matches('\u{feff}').to_owned())
}
impl SourceAdapter for Guangya {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            if matches!(method, "player" | "media") {
                request.account_scope(Provider::Guangya, &self.accounts)?;
            }
            match method {
                "detail" => self.detail(params, request).await,
                "player" => Self::player(params),
                "media" => self.media(params, request).await,
                _ => bail!("光鸭没有{method}协议"),
            }
        })
    }
}
