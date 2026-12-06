// Additional native capability, not a translation of an installed 123 helper.
// Protocol evidence: official 123 share frontend, read 2026-12-05:
// https://statics.123pan.com/assets/js/index.446ef034.js
// Modules 39905 (CRC32 signing), 48209 (version 175), 10449 (/api),
// 33675 (v2 download), and the official /share/get client.
use super::*;
use crate::{
    accounts::{Accounts, Provider},
    storage::Store,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashSet, VecDeque},
    time::Instant,
};

pub(super) const DEFAULT_ROOT: &str = "https://www.123865.com/api/";
const WEB_ROOT: &str = "https://www.123865.com/";
const PLAY: &str = "pan123-play:";
const APP_VERSION: &str = "175";
const MAX_ITEMS: usize = 20_000;
const MAX_FIELD: usize = 8192;
const MAX_PAGES: usize = 200;
const MAX_DEPTH: usize = 64;
const PAGE_SIZE: usize = 100;
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

pub(super) struct Pan123 {
    root: Url,
    web: Url,
    store: Arc<Store>,
    accounts: Accounts,
    state: Mutex<State>,
    calls: Mutex<()>,
}
#[derive(Default)]
struct State {
    scope: String,
    clock: Option<(u64, Instant)>,
    files: HashMap<(String, String), File>,
}
#[derive(Clone)]
struct File {
    id: String,
    name: String,
    etag: String,
    s3_flag: String,
    size: u64,
}
struct Share {
    id: String,
    password: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Target {
    provider: String,
    kind: String,
    share_id: String,
    file_id: String,
}
impl Target {
    fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.provider == "pan123" && self.kind == "share",
            "123 媒体提供方或类型无效"
        );
        share_id(&self.share_id)?;
        file_id(&self.file_id)?;
        Ok(())
    }
}

fn checked(raw: &str) -> Result<&str> {
    anyhow::ensure!(
        raw.len() <= MAX_FIELD && !raw.chars().any(char::is_control),
        "123 字段无效或超过预算"
    );
    Ok(raw)
}
fn field(row: &Value, name: &str) -> Result<String> {
    let raw = row[name].as_str().context("123 文件字段必须为字符串")?;
    Ok(checked(raw)?.to_owned())
}
fn share_id(raw: &str) -> Result<()> {
    anyhow::ensure!(
        !raw.is_empty()
            && raw.len() <= 128
            && raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "123 分享标识无效"
    );
    Ok(())
}
fn file_id(raw: &str) -> Result<u64> {
    let number = raw.parse::<u64>().context("123 文件标识必须为正整数")?;
    anyhow::ensure!(number > 0 && number.to_string() == raw, "123 文件标识无效");
    Ok(number)
}
fn host_allowed(host: &str) -> bool {
    [
        "123pan.com",
        "123pan.cn",
        "123865.com",
        "123684.com",
        "123912.com",
        "123952.com",
    ]
    .iter()
    .any(|root| host == *root || host == format!("www.{root}"))
        || host
            .strip_suffix(".share.123pan.cn")
            .or_else(|| host.strip_suffix(".mshare.123pan.cn"))
            .is_some_and(|uid| !uid.is_empty() && uid.bytes().all(|b| b.is_ascii_digit()))
}
fn parse_share(raw: &str) -> Result<Share> {
    let raw = checked(raw)?.trim();
    let url = Url::parse(raw).context("123 分享地址无效")?;
    validate_url(&url)?;
    anyhow::ensure!(
        url.host_str().is_some_and(host_allowed) && url.port().is_none(),
        "123 分享地址主机无效"
    );
    let parts = url
        .path_segments()
        .context("123 分享路径无效")?
        .collect::<Vec<_>>();
    anyhow::ensure!(
        parts.len() == 2 && matches!(parts[0], "s" | "ps" | "123pan"),
        "123 分享路径无效"
    );
    let id = parts[1].strip_suffix(".html").unwrap_or(parts[1]);
    share_id(id)?;
    let passwords = url
        .query_pairs()
        .filter(|(key, _)| key == "pwd" || key == "password" || key == "passcode")
        .map(|(_, value)| value.into_owned())
        .collect::<Vec<_>>();
    anyhow::ensure!(passwords.len() <= 1, "123 提取码重复");
    let password = passwords.into_iter().next().unwrap_or_default();
    checked(&password)?;
    anyhow::ensure!(password.len() <= 128, "123 提取码过长");
    Ok(Share {
        id: id.into(),
        password,
    })
}
pub(super) fn accepts_share(raw: &str) -> bool {
    parse_share(raw).is_ok()
}
pub(super) fn accepts_player(raw: &str) -> bool {
    raw.starts_with(PLAY)
}
fn video(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "mp4"
                | "mkv"
                | "avi"
                | "mov"
                | "wmv"
                | "flv"
                | "m4v"
                | "ts"
                | "m2ts"
                | "webm"
                | "rmvb"
                | "rm"
                | "mpg"
                | "mpeg"
                | "3gp"
                | "vob"
                | "iso"
        )
    })
}
fn crc32(raw: &str) -> u32 {
    let mut crc = !0_u32;
    for byte in raw.bytes() {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320_u32 & 0_u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}
fn minute(timestamp: u64) -> Result<String> {
    let seconds = timestamp.checked_add(8 * 3600).context("123 时间戳溢出")?;
    let days = i64::try_from(seconds / 86400).context("123 时间戳溢出")?;
    let z = days + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    Ok(format!(
        "{year:04}{month:02}{day:02}{:02}{:02}",
        seconds % 86400 / 3600,
        seconds % 3600 / 60
    ))
}
fn signature(path: &str, timestamp: u64, random: u32) -> Result<(String, String)> {
    const ALPHABET: &[u8] = b"adefghlmyijnopkqrstubcvwsz";
    let date = minute(timestamp)?;
    let mapped = date
        .bytes()
        .map(|b| char::from(ALPHABET[usize::from(b - b'0')]))
        .collect::<String>();
    let key = crc32(&mapped).to_string();
    let checksum = crc32(&format!(
        "{timestamp}|{random}|{path}|web|{APP_VERSION}|{key}"
    ));
    Ok((key, format!("{timestamp}-{random}-{checksum}")))
}

impl Pan123 {
    pub fn new(site: &Value, store: Arc<Store>) -> Result<Self> {
        Ok(Self {
            root: base_url(site, "pan123BaseUrl", DEFAULT_ROOT)?,
            web: base_url(site, "pan123WebBaseUrl", WEB_ROOT)?,
            accounts: Accounts::new(store.clone()),
            store,
            state: Mutex::new(State::default()),
            calls: Mutex::new(()),
        })
    }
    fn account(&self, scope: &str) -> Result<String> {
        let values = self.accounts.credentials(Provider::Pan123)?;
        anyhow::ensure!(
            values["accountScope"].as_str() == Some(scope),
            "123 账号已清除或切换，旧会话已停止"
        );
        let token = values["accessToken"].as_str().unwrap_or("");
        anyhow::ensure!(
            token.len() <= 64 * 1024 && !token.chars().any(char::is_control),
            "123 账号令牌格式无效"
        );
        Ok(token.to_owned())
    }
    async fn scope(&self, request: &mut Request<'_>) -> Result<String> {
        let scope = request.account_scope(Provider::Pan123, &self.accounts)?;
        self.account(&scope)?;
        let mut state = self.state.lock().await;
        request.assert_account_scope()?;
        if state.scope != scope {
            *state = State {
                scope: scope.clone(),
                ..State::default()
            };
        }
        Ok(scope)
    }
    fn public_headers(&self) -> Value {
        json!({"User-Agent":UA,"Referer":self.web.as_str()})
    }
    async fn fetch(
        &self,
        address: Url,
        body: Option<Value>,
        scope: &str,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let token = self.account(scope)?;
        let mut headers = self.public_headers();
        headers["platform"] = json!("web");
        headers["App-Version"] = json!(APP_VERSION);
        if !token.is_empty() {
            self.store
                .authorize_account_endpoint(&address, &["www.123865.com"])?;
            headers["Authorization"] = json!(format!("Bearer {token}"));
        }
        let packet = body
            .map(|value| serde_json::to_vec(&value).map(|bytes| (bytes, "application/json")))
            .transpose()?;
        let method = if packet.is_some() {
            reqwest::Method::POST
        } else {
            reqwest::Method::GET
        };
        let saved = std::mem::replace(&mut request.headers, json!({}));
        let origin = std::mem::replace(&mut request.header_origin, address.origin());
        let result = request
            .send_bytes_status(address, &headers, method, packet, MAX_RESPONSE_BYTES)
            .await;
        request.headers = saved;
        request.header_origin = origin;
        self.account(scope)?;
        let (status, bytes, _) = result?;
        anyhow::ensure!(status == 200, "123 HTTP {status}");
        let value: Value = serde_json::from_slice(&bytes).context("123 未返回合法 JSON")?;
        let code = value["code"].as_i64().context("123 响应缺少业务状态")?;
        anyhow::ensure!(code == 0, "123 业务或认证错误（代码 {code}）");
        anyhow::ensure!(value["data"].is_object(), "123 响应 data 必须为对象");
        Ok(value["data"].clone())
    }
    async fn time(&self, scope: &str, request: &mut Request<'_>) -> Result<u64> {
        if let Some((timestamp, received)) = self.state.lock().await.clock {
            let elapsed = received.elapsed().as_secs();
            if elapsed < 60 {
                return timestamp.checked_add(elapsed).context("123 时间戳溢出");
            }
        }
        let data = self
            .fetch(self.root.join("get/server/time")?, None, scope, request)
            .await?;
        let timestamp = data["timestamp"].as_u64().context("123 服务器时间无效")?;
        anyhow::ensure!(
            (1_000_000_000..=9_999_999_999).contains(&timestamp),
            "123 服务器时间超过范围"
        );
        let mut state = self.state.lock().await;
        self.account(scope)?;
        anyhow::ensure!(state.scope == scope, "123 账号已切换");
        state.clock = Some((timestamp, Instant::now()));
        Ok(timestamp)
    }
    async fn api(
        &self,
        path: &str,
        query: &[(&str, String)],
        body: Option<Value>,
        scope: &str,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let timestamp = self.time(scope, request).await?;
        let mut address = self.root.join(path)?;
        if !query.is_empty() {
            address
                .query_pairs_mut()
                .extend_pairs(query.iter().map(|(k, v)| (*k, v.as_str())));
        }
        let path = match address.query() {
            Some(query) => format!("{}?{query}", address.path()),
            None => address.path().to_owned(),
        };
        let random = rand::thread_rng().gen_range(0..=10_000_000);
        let (key, value) = signature(&path, timestamp, random)?;
        address.query_pairs_mut().append_pair(&key, &value);
        self.fetch(address, body, scope, request).await
    }
    async fn enumerate(
        &self,
        share: &Share,
        scope: &str,
        request: &mut Request<'_>,
    ) -> Result<Vec<File>> {
        let mut queue = VecDeque::from([("0".to_owned(), String::new(), 0)]);
        let mut directories = HashSet::from(["0".to_owned()]);
        let mut ids = HashSet::new();
        let mut files = Vec::new();
        while let Some((parent, prefix, depth)) = queue.pop_front() {
            let mut next = "0".to_owned();
            let mut cursors = HashSet::new();
            for page in 1..=MAX_PAGES {
                let mut query = vec![
                    ("shareKey", share.id.clone()),
                    ("ParentFileId", parent.clone()),
                    ("Page", page.to_string()),
                    ("limit", PAGE_SIZE.to_string()),
                    ("next", next.clone()),
                    ("orderBy", "file_name".into()),
                    ("orderDirection", "asc".into()),
                    ("event", "homeListFile".into()),
                ];
                if !share.password.is_empty() {
                    query.push(("SharePwd", share.password.clone()));
                }
                let data = self.api("share/get", &query, None, scope, request).await?;
                let rows = data["InfoList"]
                    .as_array()
                    .context("123 InfoList 必须为数组")?;
                anyhow::ensure!(rows.len() <= PAGE_SIZE, "123 单页条目超过预算");
                for row in rows {
                    anyhow::ensure!(row.is_object(), "123 文件条目必须为对象");
                    let id = match &row["FileId"] {
                        Value::Number(n) => n.to_string(),
                        Value::String(s) => s.clone(),
                        _ => bail!("123 文件缺少标识"),
                    };
                    file_id(&id)?;
                    anyhow::ensure!(
                        ids.insert(id.clone()) && ids.len() <= MAX_ITEMS,
                        "123 文件重复、目录循环或条目超过预算"
                    );
                    let name = field(row, "FileName")?;
                    anyhow::ensure!(!name.is_empty(), "123 文件名为空");
                    let full = if prefix.is_empty() {
                        name
                    } else {
                        format!("{prefix}/{name}")
                    };
                    checked(&full)?;
                    let trashed = match row.get("Trashed") {
                        None | Some(Value::Null) => false,
                        Some(Value::Bool(v)) => *v,
                        Some(v) => match v.as_u64() {
                            Some(0) => false,
                            Some(1) => true,
                            _ => bail!("123 回收站状态无效"),
                        },
                    };
                    if trashed {
                        continue;
                    }
                    match row["Type"].as_u64() {
                        Some(1) => {
                            anyhow::ensure!(
                                depth < MAX_DEPTH && directories.insert(id.clone()),
                                "123 目录循环或深度超过预算"
                            );
                            queue.push_back((id, full, depth + 1));
                        }
                        Some(0) if video(&full) => {
                            let size = row["Size"].as_u64().context("123 文件大小无效")?;
                            files.push(File {
                                id,
                                name: full,
                                etag: field(row, "Etag")?,
                                s3_flag: field(row, "S3KeyFlag")?,
                                size,
                            });
                        }
                        Some(0) => {}
                        _ => bail!("123 文件类型无效"),
                    }
                }
                next = match data.get("Next") {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(s)) => checked(s)?.to_owned(),
                    Some(Value::Number(n)) => n.to_string(),
                    _ => bail!("123 分页游标类型无效"),
                };
                if next.is_empty() || next == "-1" {
                    anyhow::ensure!(
                        !data["Next"].is_null() || rows.len() < PAGE_SIZE,
                        "123 缺少完整分页状态"
                    );
                    break;
                }
                anyhow::ensure!(
                    !rows.is_empty()
                        && next.len() <= 128
                        && cursors.insert(next.clone())
                        && page < MAX_PAGES,
                    "123 分页重复、为空或未完成"
                );
            }
        }
        Ok(files)
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let raw = first_id(params)?;
        let share = parse_share(&raw)?;
        let _guard = tokio::select! {biased;_=request.cancel.cancelled()=>bail!("请求已取消"),guard=self.calls.lock()=>guard};
        let scope = self.scope(request).await?;
        {
            let mut state = self.state.lock().await;
            self.account(&scope)?;
            anyhow::ensure!(state.scope == scope, "123 账号已切换");
            // A failed refresh must not leave old metadata authorized.
            state.files.retain(|(id, _), _| id != &share.id);
        }
        let files = self.enumerate(&share, &scope, request).await?;
        let mut episodes = Vec::new();
        for file in &files {
            let target = Target {
                provider: "pan123".into(),
                kind: "share".into(),
                share_id: share.id.clone(),
                file_id: file.id.clone(),
            };
            let token = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&target)?);
            episodes.push(format!(
                "{}${PLAY}{token}",
                file.name.replace('#', "＃").replace('$', "＄")
            ));
        }
        let mut state = self.state.lock().await;
        self.account(&scope)?;
        anyhow::ensure!(state.scope == scope, "123 账号已切换");
        let others = state.files.keys().filter(|(id, _)| id != &share.id).count();
        anyhow::ensure!(
            others.saturating_add(files.len()) <= MAX_ITEMS,
            "123 分享缓存超过预算"
        );
        for file in files {
            state
                .files
                .insert((share.id.clone(), file.id.clone()), file);
        }
        Ok(
            json!({"list":[{"vod_id":format!("https://www.123865.com/s/{}.html",share.id),"vod_name":"123云盘分享","type_name":"123云盘","vod_play_from":"123原画","vod_play_url":episodes.join("#")}]}),
        )
    }
    async fn trusted(&self, target: &Target, request: &mut Request<'_>) -> Result<(String, File)> {
        target.validate()?;
        let scope = self.scope(request).await?;
        let state = self.state.lock().await;
        let file = state
            .files
            .get(&(target.share_id.clone(), target.file_id.clone()))
            .cloned()
            .context("123 文件未在当前账号的此分享中列举，请重新打开分享")?;
        self.account(&scope)?;
        Ok((scope, file))
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let raw = params["id"].as_str().context("123 播放需要字符串 ID")?;
        checked(raw)?;
        let data = URL_SAFE_NO_PAD
            .decode(raw.strip_prefix(PLAY).context("123 播放标识无效")?)
            .context("123 播放标识编码无效")?;
        let target: Target = serde_json::from_slice(&data).context("123 播放标识结构无效")?;
        self.trusted(&target, request).await?;
        Ok(json!({"parse":0,"jx":0,"url":"","header":self.public_headers(),"nativeMedia":target}))
    }
    async fn media(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        anyhow::ensure!(
            params.get("resource").is_none_or(Value::is_null),
            "123 原画目标不能请求任意子资源"
        );
        anyhow::ensure!(
            params
                .get("forceRefresh")
                .is_none_or(|v| v.is_null() || v.is_boolean()),
            "123 forceRefresh 必须为布尔值"
        );
        let target: Target =
            serde_json::from_value(params["target"].clone()).context("123 媒体目标结构无效")?;
        let _guard = tokio::select! {biased;_=request.cancel.cancelled()=>bail!("请求已取消"),guard=self.calls.lock()=>guard};
        let (scope, file) = self.trusted(&target, request).await?;
        let body = json!({"ShareKey":target.share_id,"FileID":file_id(&file.id)?,"S3keyFlag":file.s3_flag,"Size":file.size,"Etag":file.etag});
        let data = self
            .api("v2/share/download/info", &[], Some(body), &scope, request)
            .await?;
        let list = data["dispatchList"]
            .as_array()
            .filter(|list| !list.is_empty() && list.len() <= 64)
            .context("123 下载缺少派发节点")?;
        let prefix = field(&list[0], "prefix")?;
        let path = field(&data, "downloadPath")?;
        anyhow::ensure!(
            !prefix.is_empty() && !path.is_empty(),
            "123 下载派发地址为空"
        );
        let raw = format!("{prefix}{path}");
        anyhow::ensure!(!raw.contains('\\'), "123 下载地址包含反斜杠");
        let url = Url::parse(&raw)
            .or_else(|_| self.web.join(&raw))
            .context("123 下载地址无效")?;
        validate_url(&url)?;
        self.account(&scope)?;
        // Validate with Url, but keep the upstream signed bytes unchanged.
        let address = if raw.starts_with("http://") || raw.starts_with("https://") {
            raw
        } else {
            url.to_string()
        };
        Ok(json!({"url":address,"header":self.public_headers()}))
    }
}
impl SourceAdapter for Pan123 {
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
                _ => bail!("123 没有{method}协议"),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Mutex as StdMutex,
        atomic::{AtomicUsize, Ordering},
    };

    struct Fixture {
        pan: Pan123,
        accounts: Accounts,
        store: Arc<Store>,
        site: Value,
        timestamp: Arc<StdMutex<Value>>,
        hits: Arc<AtomicUsize>,
        server: tokio::task::JoinHandle<()>,
        _folder: tempfile::TempDir,
    }
    impl Fixture {
        async fn new() -> Self {
            use axum::{Router, routing::any};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}/", listener.local_addr().unwrap());
            let timestamp = Arc::new(StdMutex::new(json!(1_700_000_000_u64)));
            let hits = Arc::new(AtomicUsize::new(0));
            let router = Router::new().fallback(any({
                let timestamp = timestamp.clone();
                let hits = hits.clone();
                move || {
                    let timestamp = timestamp.clone();
                    let hits = hits.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        let value = timestamp.lock().unwrap().clone();
                        axum::Json(json!({"code":0,"data":{"timestamp":value}}))
                    }
                }
            }));
            let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let folder = tempfile::tempdir().unwrap();
            let store = Arc::new(Store::open(folder.path()).unwrap());
            store.allow_loopback_account_origin(&base).unwrap();
            let accounts = Accounts::new(store.clone());
            accounts
                .set_primary(Provider::Pan123, "first-account")
                .unwrap();
            let site = json!({"spiderClass":"com.github.catvod.spider.WangPan","native":{"pan123BaseUrl":format!("{base}api/"),"pan123WebBaseUrl":base}});
            Self {
                pan: Pan123::new(&site, store.clone()).unwrap(),
                accounts,
                store,
                site,
                timestamp,
                hits,
                server,
                _folder: folder,
            }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    #[tokio::test]
    async fn media_waiting_for_pan123_calls_cannot_adopt_a_replacement_account() {
        let fixture = Fixture::new().await;
        let cancel = CancellationToken::new();
        let mut request = Request::new(&fixture.site, 5.0, &cancel).unwrap();
        let scope = fixture.pan.scope(&mut request).await.unwrap();
        fixture.pan.state.lock().await.files.insert(
            ("demo-share".into(), "11".into()),
            File {
                id: "11".into(),
                name: "listed.mkv".into(),
                etag: "listed-etag".into(),
                s3_flag: "listed-flag".into(),
                size: 1024,
            },
        );
        let params = json!({"target":{"provider":"pan123","kind":"share","shareId":"demo-share","fileId":"11"}});
        let dispatch = fixture.pan.calls.lock().await;
        let queued = fixture.pan.media(&params, &mut request);
        tokio::pin!(queued);
        assert!(futures_util::poll!(queued.as_mut()).is_pending());
        fixture
            .accounts
            .set_primary(Provider::Pan123, "replacement-account")
            .unwrap();
        let before = fixture.store.read("cloud-accounts", json!({})).unwrap();
        drop(dispatch);
        let error = queued.await.unwrap_err().to_string();
        assert!(error.contains("账号已清除或切换"), "{error}");
        assert_eq!(fixture.hits.load(Ordering::SeqCst), 0);
        assert_eq!(
            fixture.store.read("cloud-accounts", json!({})).unwrap(),
            before
        );
        let state = fixture.pan.state.lock().await;
        assert_eq!(state.scope, scope);
        assert!(
            state
                .files
                .contains_key(&("demo-share".into(), "11".into()))
        );
    }

    #[test]
    fn official_signer_matches_fixed_path_query_timestamp_and_nonce_vectors() {
        // Oracle: official bundle modules 39905 (T/x), 48209, and requestInterceptor.
        // https://statics.123pan.com/assets/js/index.446ef034.js, fetched 2026-12-05.
        // SHA256 4bb6d0790701e8a7125b8710bab5b354c370bdd79b7f47dce01a386fe7c6b6ee.
        // Expected literals came from the extracted official JS, with fixed server time/nonce.
        for (path, timestamp, nonce, key, value) in [
            (
                "/api/share/get?shareKey=demo-share&ParentFileId=0&Page=1&limit=100&next=0&orderBy=file_name&orderDirection=asc&SharePwd=p%2B%2F",
                1_700_000_000,
                1_234_567,
                "883022862",
                "1700000000-1234567-3911562521",
            ),
            (
                "/api/share/get?shareKey=demo-share&ParentFileId=0&Page=2&limit=100&next=cursor%2B%2F%25%3D&orderBy=file_name&orderDirection=asc&SharePwd=p%2B%2F",
                1_700_000_000,
                0,
                "883022862",
                "1700000000-0-4095571917",
            ),
            (
                "/api/v2/share/download/info",
                1_709_164_800,
                10_000_000,
                "3264165877",
                "1709164800-10000000-2092718726",
            ),
        ] {
            assert_eq!(
                signature(path, timestamp, nonce).unwrap(),
                (key.into(), value.into()),
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn clock_expiry_refreshes_without_sleep_and_invalid_time_preserves_valid_cache() {
        let fixture = Fixture::new().await;
        let cancel = CancellationToken::new();
        let mut request = Request::new(&fixture.site, 5.0, &cancel).unwrap();
        let scope = fixture.pan.scope(&mut request).await.unwrap();
        let timestamp = 1_700_000_000;
        assert_eq!(
            fixture.pan.time(&scope, &mut request).await.unwrap(),
            timestamp
        );
        assert_eq!(fixture.hits.load(Ordering::SeqCst), 1);
        let received = Instant::now().checked_sub(Duration::from_secs(5)).unwrap();
        fixture.pan.state.lock().await.clock = Some((timestamp, received));
        let minimum = timestamp + received.elapsed().as_secs();
        let cached = fixture.pan.time(&scope, &mut request).await.unwrap();
        let maximum = timestamp + received.elapsed().as_secs();
        assert!((minimum..=maximum).contains(&cached));
        assert_eq!(fixture.hits.load(Ordering::SeqCst), 1);
        let expired = Instant::now().checked_sub(Duration::from_secs(61)).unwrap();
        fixture.pan.state.lock().await.clock = Some((timestamp, expired));
        *fixture.timestamp.lock().unwrap() = json!(1_700_000_000_000_u64);
        let error = fixture.pan.time(&scope, &mut request).await.unwrap_err();
        assert!(error.to_string().contains("时间"));
        assert_eq!(fixture.hits.load(Ordering::SeqCst), 2);
        assert_eq!(
            fixture.pan.state.lock().await.clock,
            Some((timestamp, expired))
        );
        *fixture.timestamp.lock().unwrap() = json!(timestamp + 120);
        assert_eq!(
            fixture.pan.time(&scope, &mut request).await.unwrap(),
            timestamp + 120
        );
        assert_eq!(fixture.hits.load(Ordering::SeqCst), 3);
        assert_eq!(
            fixture.pan.state.lock().await.clock.unwrap().0,
            timestamp + 120
        );
    }

    #[test]
    fn official_crc_and_east_eight_calendar_vectors() {
        assert_eq!(crc32("123456789"), 0xcbf43926);
        assert_eq!(minute(1_700_000_000).unwrap(), "202311150613");
        assert_eq!(minute(1_709_164_800).unwrap(), "202402290800");
    }
    #[test]
    fn share_hosts_and_opaque_tokens_are_narrow() {
        assert!(accepts_share(
            "https://www.123pan.com/s/abc-def.html?pwd=a%2Bb"
        ));
        assert!(accepts_share("https://123.share.123pan.cn/s/abc-def.html"));
        // Url treats explicit default ports as the same official origin.
        assert!(accepts_share("https://www.123pan.com:443/s/abc-def.html"));
        assert!(accepts_share("http://www.123pan.com:80/s/abc-def.html"));
        for raw in [
            "https://www.123pan.com.evil.invalid/s/a-b.html",
            "https://www.123pan.com:8443/s/a-b.html",
            "http://www.123pan.com:8080/s/a-b.html",
            "https://private@www.123pan.com/s/a-b.html",
            "file:///s/a-b.html",
            "https://www.123pan.com/s/a/b.html",
            "https://www.123pan.com/s/a-b.html?pwd=a&pwd=b",
        ] {
            assert!(!accepts_share(raw));
        }
        assert!(accepts_player("pan123-play:opaque"));
        assert!(!accepts_player("https://private.invalid/"));
    }
}
