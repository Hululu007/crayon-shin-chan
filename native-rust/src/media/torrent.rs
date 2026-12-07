use anyhow::{Context as _, Result, bail, ensure};
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ManagedTorrent, ManagedTorrentShared,
    Session, SessionOptions, TorrentMetadata,
    storage::{BoxStorageFactory, StorageFactory, StorageFactoryExt, TorrentStorage},
};
use std::{
    collections::HashSet,
    fs::{File, OpenOptions},
    future::Future,
    io::{self, Read, Seek, SeekFrom, Write},
    net::SocketAddr,
    path::{Component, Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncSeek, ReadBuf};
use tokio_util::sync::CancellationToken;

const MAX_METADATA_BYTES: usize = 2 * 1024 * 1024;
const MAX_BENCODE_DEPTH: usize = 32;
const MAX_FILES: usize = 1024;
const MAX_PLAYABLE_FILES: usize = 64;
const MAX_PIECE_BYTES: u32 = 4 * 1024 * 1024;
const MAX_CACHE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MAX_SESSIONS: usize = 2;
const MAX_STREAMS: usize = 4;
const OPEN_TIMEOUT: Duration = Duration::from_secs(60);
#[cfg(test)]
pub(super) static TEST_ENGINE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TorrentFile {
    pub id: usize,
    pub name: String,
    pub length: u64,
    pub playable: bool,
}

pub struct TorrentEngine {
    session: Arc<Session>,
    handle: Arc<ManagedTorrent>,
    files: Vec<TorrentFile>,
    cancel: CancellationToken,
    streams: AtomicUsize,
    selection: tokio::sync::Mutex<bool>,
    cleanup_task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<Result<()>>>>,
    cache: Arc<CacheDirectory>,
}

enum Input {
    Magnet(String),
    Remote(url::Url),
    Bytes(Vec<u8>),
}

impl TorrentEngine {
    pub async fn open(
        input: &str,
        directory: &Path,
        cancel: CancellationToken,
        initial_peers: Option<Vec<SocketAddr>>,
    ) -> Result<Arc<Self>> {
        Self::open_with_headers(
            input,
            directory,
            cancel,
            initial_peers,
            &serde_json::Value::Null,
        )
        .await
    }

    pub async fn open_with_headers(
        input: &str,
        directory: &Path,
        cancel: CancellationToken,
        initial_peers: Option<Vec<SocketAddr>>,
        headers: &serde_json::Value,
    ) -> Result<Arc<Self>> {
        ensure!(
            input.len() <= 16 * 1024 && !input.chars().any(char::is_control),
            "Torrent 地址无效"
        );
        let address = url::Url::parse(input).context("Torrent 地址无效")?;
        let input = match address.scheme() {
            "magnet" => {
                ensure!(
                    librqbit::Magnet::parse(input)?.as_id20().is_some(),
                    "磁链必须包含 BitTorrent v1 infohash"
                );
                ensure!(
                    address.query_pairs().filter(|(key, _)| key == "tr").count() <= 32,
                    "磁链 tracker 数量超出预算"
                );
                Input::Magnet(input.to_owned())
            }
            "http" | "https" => {
                ensure!(
                    address.host_str().is_some()
                        && address.username().is_empty()
                        && address.password().is_none()
                        && address.fragment().is_none(),
                    "Torrent HTTP 地址无效"
                );
                Input::Remote(address)
            }
            _ => bail!("Torrent 引擎仅接受 magnet 或 HTTP(S) 种子"),
        };
        Self::open_input(input, directory, cancel, initial_peers, headers).await
    }

    #[cfg(test)]
    pub async fn open_bytes(
        bytes: Vec<u8>,
        directory: &Path,
        cancel: CancellationToken,
        initial_peers: Option<Vec<SocketAddr>>,
    ) -> Result<Arc<Self>> {
        Self::open_input(
            Input::Bytes(bytes),
            directory,
            cancel,
            initial_peers,
            &serde_json::Value::Null,
        )
        .await
    }

    async fn open_input(
        input: Input,
        directory: &Path,
        owner: CancellationToken,
        initial_peers: Option<Vec<SocketAddr>>,
        headers: &serde_json::Value,
    ) -> Result<Arc<Self>> {
        ensure!(!owner.is_cancelled(), "Torrent 播放已取消");
        ensure!(
            initial_peers.as_ref().is_none_or(|peers| peers.len() <= 16),
            "Torrent 初始 peer 超出预算"
        );
        let cancel = owner.child_token();
        let budget = GLOBAL_BUDGET
            .get_or_init(|| Arc::new(Budget::default()))
            .clone();
        let cache = CacheDirectory::create(directory, cancel.clone(), budget.acquire()?)?;
        let mut guard = OpeningGuard {
            cache: cache.clone(),
            armed: true,
        };
        let operation = async {
            let input = match input {
                Input::Remote(address) => {
                    Input::Bytes(fetch_metadata(address, headers, &cancel).await?)
                }
                value => value,
            };
            if let Input::Bytes(bytes) = &input {
                validate_bencode(bytes)?;
            }
            let session = Session::new_with_opts(
                cache.path.clone(),
                SessionOptions {
                    disable_dht: initial_peers.is_some(),
                    disable_dht_persistence: true,
                    persistence: None,
                    fastresume: false,
                    listen_port_range: None,
                    enable_upnp_port_forwarding: false,
                    cancellation_token: Some(cancel.clone()),
                    concurrent_init_limit: Some(1),
                    defer_writes_up_to: None,
                    disable_upload: true,
                    ..Default::default()
                },
            )
            .await
            .context("无法创建 Rust Torrent 会话")?;
            let response = session
                .add_torrent(
                    match input {
                        Input::Magnet(value) => AddTorrent::from_url(value),
                        Input::Bytes(bytes) => AddTorrent::from_bytes(bytes),
                        Input::Remote(_) => unreachable!(),
                    },
                    Some(AddTorrentOptions {
                        list_only: true,
                        initial_peers: initial_peers.clone(),
                        disable_trackers: initial_peers.is_some(),
                        ..Default::default()
                    }),
                )
                .await
                .context("Torrent 元数据获取失败")?;
            let listing = match response {
                AddTorrentResponse::ListOnly(listing) => listing,
                _ => bail!("Torrent 元数据阶段意外启动了下载"),
            };
            validate_bencode(&listing.torrent_bytes)?;
            let (files, plan, total) = validate_files(&listing.info)?;
            cache.reserve(total)?;
            let factory = PrivateStorageFactory {
                cache: cache.clone(),
                plan,
            };
            let mut peers = listing.seen_peers;
            for peer in initial_peers.iter().flatten() {
                if !peers.contains(peer) {
                    peers.push(*peer);
                }
            }
            let handle = session
                .add_torrent(
                    AddTorrent::from_bytes(listing.torrent_bytes),
                    Some(AddTorrentOptions {
                        paused: true,
                        only_files: Some(Vec::new()),
                        initial_peers: Some(peers),
                        disable_trackers: initial_peers.is_some(),
                        defer_writes: Some(false),
                        output_folder: Some(
                            cache
                                .path
                                .to_str()
                                .context("Torrent 缓存路径不是 UTF-8")?
                                .to_owned(),
                        ),
                        storage_factory: Some(factory.boxed()),
                        ..Default::default()
                    }),
                )
                .await?
                .into_handle()
                .context("Torrent 任务未创建")?;
            handle
                .wait_until_initialized()
                .await
                .context("Torrent 存储初始化失败")?;
            Ok::<_, anyhow::Error>((session, handle, files))
        };
        let (session, handle, files) = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Torrent 播放已取消"),
            result = tokio::time::timeout(OPEN_TIMEOUT, operation) => result.context("Torrent 元数据获取超时")??,
        };
        let cleanup_task = {
            let session = session.clone();
            let cache = cache.clone();
            let cancel = cancel.clone();
            let id = handle.id();
            tokio::spawn(async move {
                cancel.cancelled().await;
                let deleted = session
                    .delete(librqbit::api::TorrentIdOrHash::Id(id), false)
                    .await;
                session.stop().await;
                let cleaned = cache.cleanup();
                deleted.context("Torrent 任务删除失败")?;
                cleaned
            })
        };
        guard.armed = false;
        Ok(Arc::new(Self {
            session,
            handle,
            files,
            cancel,
            streams: AtomicUsize::new(0),
            selection: tokio::sync::Mutex::new(false),
            cleanup_task: tokio::sync::Mutex::new(Some(cleanup_task)),
            cache,
        }))
    }

    pub fn files(&self) -> &[TorrentFile] {
        &self.files
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub async fn shutdown(&self) -> Result<()> {
        self.cancel();
        let mut task = self.cleanup_task.lock().await;
        if let Some(pending) = task.as_mut() {
            let result = pending.await;
            task.take();
            result.context("Torrent 清理任务异常")??;
        }
        self.cache.cleanup()
    }

    pub async fn open_stream(self: &Arc<Self>, file_id: usize) -> Result<TorrentStream> {
        ensure!(!self.cancel.is_cancelled(), "Torrent 播放已取消");
        let file = self
            .files
            .get(file_id)
            .filter(|file| file.playable)
            .context("Torrent 文件不是可播放媒体")?;
        let mut active = self.selection.lock().await;
        ensure!(
            self.streams.load(Ordering::Acquire) < MAX_STREAMS,
            "Torrent 并行读取超出预算"
        );
        let mut selected: HashSet<_> = self
            .handle
            .only_files()
            .unwrap_or_default()
            .into_iter()
            .collect();
        selected.insert(file_id);
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => bail!("Torrent 播放已取消"),
            result = self.session.update_only_files(&self.handle, &selected) => result?,
        }
        let started = !*active;
        if started {
            self.session.unpause(&self.handle).await?;
            *active = true;
        }
        let inner = match self.handle.clone().stream(file_id) {
            Ok(stream) => stream,
            Err(error) => {
                if started {
                    self.session.pause(&self.handle).await?;
                    *active = false;
                }
                return Err(error);
            }
        };
        self.streams.fetch_add(1, Ordering::AcqRel);
        Ok(TorrentStream {
            inner: Box::pin(inner),
            engine: self.clone(),
            length: file.length,
            cancelled: Box::pin(self.cancel.clone().cancelled_owned()),
        })
    }
}

impl Drop for TorrentEngine {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

trait ReadSeek: AsyncRead + AsyncSeek + Send + Unpin {}
impl<T: AsyncRead + AsyncSeek + Send + Unpin> ReadSeek for T {}

pub struct TorrentStream {
    inner: Pin<Box<dyn ReadSeek>>,
    engine: Arc<TorrentEngine>,
    length: u64,
    cancelled: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl TorrentStream {
    pub fn len(&self) -> u64 {
        self.length
    }
    pub fn is_empty(&self) -> bool {
        self.length == 0
    }
}

fn cancelled_io() -> io::Error {
    // Retrying read adapters spin on Interrupted; a closed session is terminal.
    io::Error::new(io::ErrorKind::ConnectionAborted, "Torrent 播放已取消")
}

impl AsyncRead for TorrentStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.cancelled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(cancelled_io()));
        }
        self.inner.as_mut().poll_read(cx, buf)
    }
}

impl AsyncSeek for TorrentStream {
    fn start_seek(mut self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        if self.engine.cancel.is_cancelled() {
            return Err(cancelled_io());
        }
        self.inner.as_mut().start_seek(position)
    }
    fn poll_complete(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        if self.cancelled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(cancelled_io()));
        }
        self.inner.as_mut().poll_complete(cx)
    }
}

impl Drop for TorrentStream {
    fn drop(&mut self) {
        if self.engine.streams.fetch_sub(1, Ordering::AcqRel) == 1
            && !self.engine.cancel.is_cancelled()
        {
            let engine = Arc::downgrade(&self.engine);
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    if let Some(engine) = engine.upgrade() {
                        let mut active = engine.selection.lock().await;
                        if engine.streams.load(Ordering::Acquire) == 0
                            && *active
                            && !engine.cancel.is_cancelled()
                        {
                            match engine.session.pause(&engine.handle).await {
                                Ok(()) => *active = false,
                                Err(_) => engine.cancel(),
                            }
                        }
                    }
                });
            }
        }
    }
}

async fn fetch_metadata(
    first: url::Url,
    headers: &serde_json::Value,
    cancel: &CancellationToken,
) -> Result<Vec<u8>> {
    let client = reqwest::Client::builder()
        .user_agent(crate::http::DEFAULT_UA)
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let net = crate::http::Net::with_clients(client.clone(), client);
    let original = metadata_headers(headers, true)?;
    let public = metadata_headers(headers, false)?;
    let mut address = first.clone();
    for redirects in 0..=4 {
        ensure!(
            matches!(address.scheme(), "http" | "https")
                && address.host_str().is_some()
                && address.username().is_empty()
                && address.password().is_none()
                && address.fragment().is_none()
                && (first.scheme() != "https" || address.scheme() == "https"),
            "Torrent HTTP 跳转地址无效"
        );
        let response = net
            .request_limited(
                crate::http::Request {
                    url: address.as_str(),
                    method: reqwest::Method::GET,
                    headers: if address.origin() == first.origin() {
                        &original
                    } else {
                        &public
                    },
                    body: None,
                    timeout: 20.0,
                    allow_http_error: true,
                },
                cancel,
                MAX_METADATA_BYTES,
            )
            .await?;
        if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            ensure!(redirects < 4, "Torrent HTTP 重定向次数过多");
            let target = response
                .headers
                .get(reqwest::header::LOCATION)
                .context("Torrent HTTP 跳转缺少目标")?
                .to_str()?;
            address = address.join(target).context("Torrent HTTP 跳转目标无效")?;
            continue;
        }
        ensure!(
            (200..300).contains(&response.status) && response.status != 206,
            "Torrent 元数据 HTTP {}",
            response.status
        );
        ensure!(
            !response
                .headers
                .contains_key(reqwest::header::CONTENT_RANGE),
            "Torrent 元数据不能是部分响应"
        );
        return Ok(response.bytes);
    }
    unreachable!()
}

fn metadata_headers(headers: &serde_json::Value, same_origin: bool) -> Result<serde_json::Value> {
    ensure!(
        headers.is_null() || headers.is_object(),
        "Torrent 请求头必须是对象"
    );
    let mut result = serde_json::Map::new();
    let mut names = HashSet::new();
    let mut bytes = 0usize;
    if let Some(headers) = headers.as_object() {
        ensure!(headers.len() <= 32, "Torrent 请求头数量超出预算");
        for (name, value) in headers {
            let value = value.as_str().context("Torrent 请求头内容必须是字符串")?;
            bytes = bytes
                .checked_add(name.len())
                .and_then(|n| n.checked_add(value.len()))
                .context("Torrent 请求头超出预算")?;
            ensure!(
                bytes <= 16 * 1024 && names.insert(name.to_ascii_lowercase()),
                "Torrent 请求头超出预算或名称重复"
            );
            let lower = name.to_ascii_lowercase();
            let excluded = matches!(
                lower.as_str(),
                "host"
                    | "range"
                    | "content-length"
                    | "connection"
                    | "proxy-connection"
                    | "proxy-authorization"
                    | "transfer-encoding"
                    | "upgrade"
                    | "te"
                    | "trailer"
            );
            if !excluded
                && (same_origin
                    || matches!(lower.as_str(), "user-agent" | "accept" | "accept-language"))
            {
                result.insert(name.clone(), serde_json::Value::String(value.to_owned()));
            }
        }
    }
    let result = serde_json::Value::Object(result);
    crate::http::header_map(&result)?;
    Ok(result)
}

fn validate_bencode(bytes: &[u8]) -> Result<()> {
    ensure!(
        !bytes.is_empty() && bytes.len() <= MAX_METADATA_BYTES,
        "Torrent 元数据超出预算"
    );
    fn value(bytes: &[u8], at: &mut usize, depth: usize, nodes: &mut usize) -> Result<()> {
        ensure!(
            depth < MAX_BENCODE_DEPTH && *nodes < 32_768,
            "Torrent bencode 结构超出预算"
        );
        *nodes += 1;
        let first = *bytes.get(*at).context("Torrent bencode 意外结束")?;
        match first {
            b'i' => {
                *at += 1;
                let start = *at;
                while bytes.get(*at).is_some_and(|byte| *byte != b'e') {
                    ensure!(
                        *at - start < 21
                            && (bytes[*at].is_ascii_digit()
                                || (*at == start && bytes[*at] == b'-')),
                        "Torrent 整数无效"
                    );
                    *at += 1;
                }
                ensure!(
                    *at > start
                        && bytes.get(*at) == Some(&b'e')
                        && bytes.get(*at - 1) != Some(&b'-'),
                    "Torrent 整数无效"
                );
                *at += 1;
            }
            b'l' | b'd' => {
                *at += 1;
                while bytes.get(*at) != Some(&b'e') {
                    if first == b'd' {
                        ensure!(
                            bytes.get(*at).is_some_and(u8::is_ascii_digit),
                            "Torrent 字典键无效"
                        );
                        value(bytes, at, depth + 1, nodes)?;
                    }
                    value(bytes, at, depth + 1, nodes)?;
                }
                *at += 1;
            }
            b'0'..=b'9' => {
                let mut length = 0usize;
                while bytes.get(*at).is_some_and(u8::is_ascii_digit) {
                    length = length
                        .checked_mul(10)
                        .and_then(|n| n.checked_add((bytes[*at] - b'0') as usize))
                        .context("Torrent 字符串长度溢出")?;
                    ensure!(length <= MAX_METADATA_BYTES, "Torrent 字符串超出预算");
                    *at += 1;
                }
                ensure!(bytes.get(*at) == Some(&b':'), "Torrent 字符串长度无效");
                *at = at
                    .checked_add(1)
                    .and_then(|n| n.checked_add(length))
                    .filter(|n| *n <= bytes.len())
                    .context("Torrent 字符串越界")?;
            }
            _ => bail!("Torrent bencode 类型无效"),
        }
        Ok(())
    }
    let mut at = 0;
    value(bytes, &mut at, 0, &mut 0)?;
    ensure!(at == bytes.len(), "Torrent bencode 含多余数据");
    Ok(())
}

#[derive(Clone)]
struct FilePlan {
    length: u64,
    padding: bool,
}

fn validate_files(
    info: &librqbit::TorrentMetaV1Info<librqbit::ByteBufOwned>,
) -> Result<(Vec<TorrentFile>, Vec<FilePlan>, u64)> {
    ensure!(
        info.piece_length >= 16 * 1024
            && info.piece_length <= MAX_PIECE_BYTES
            && info.piece_length.is_power_of_two(),
        "Torrent 分片长度超出预算"
    );
    let mut total = 0u64;
    let mut playable_count = 0usize;
    let mut files = Vec::new();
    let mut plan = Vec::new();
    for (id, detail) in info.iter_file_details()?.enumerate() {
        ensure!(id < MAX_FILES, "Torrent 文件数量超出预算");
        ensure!(
            !detail.attrs().symlink && detail.symlink_path.is_none(),
            "Torrent 不允许符号链接"
        );
        let path = detail.filename.to_pathbuf()?;
        let name = validate_name(&path)?;
        total = total
            .checked_add(detail.len)
            .filter(|total| *total <= MAX_CACHE_BYTES)
            .context("Torrent 整任务大小超出 8 GiB 预算")?;
        let padding = detail.attrs().padding;
        let playable = !padding && detail.len > 0 && is_playable(&path);
        playable_count += usize::from(playable);
        ensure!(
            playable_count <= MAX_PLAYABLE_FILES,
            "Torrent 可播放文件超过 64 项"
        );
        files.push(TorrentFile {
            id,
            name,
            length: detail.len,
            playable,
        });
        plan.push(FilePlan {
            length: detail.len,
            padding,
        });
    }
    ensure!(total > 0 && playable_count > 0, "Torrent 没有可播放媒体");
    ensure!(
        info.pieces.as_ref().len() as u64 == total.div_ceil(u64::from(info.piece_length)) * 20,
        "Torrent 分片哈希数量不匹配"
    );
    Ok((files, plan, total))
}

fn validate_name(path: &Path) -> Result<String> {
    let name = path.to_str().context("Torrent 文件名不是 UTF-8")?;
    ensure!(
        !name.is_empty()
            && name.len() <= 4096
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "Torrent 文件路径无效"
    );
    for part in name.split(['/', '\\']) {
        ensure!(!part.is_empty() && part != "." && part != ".." && !part.ends_with(['.', ' ']) && !part.chars().any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*')), "Torrent 文件路径无效");
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        ensure!(
            !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                && !(stem.len() == 4
                    && (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && matches!(stem.as_bytes()[3], b'1'..=b'9')),
            "Torrent 文件名是保留设备名"
        );
    }
    Ok(name.replace('\\', "/"))
}

fn is_playable(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "mp4"
                    | "mkv"
                    | "avi"
                    | "mov"
                    | "m4v"
                    | "ts"
                    | "m2ts"
                    | "mts"
                    | "webm"
                    | "flv"
                    | "wmv"
                    | "mpg"
                    | "mpeg"
                    | "vob"
                    | "rm"
                    | "rmvb"
                    | "3gp"
            )
        })
}

#[derive(Default)]
struct Budget {
    state: Mutex<(usize, u64)>,
}
static GLOBAL_BUDGET: OnceLock<Arc<Budget>> = OnceLock::new();

impl Budget {
    fn acquire(self: &Arc<Self>) -> Result<BudgetLease> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 预算锁异常"))?;
        ensure!(state.0 < MAX_SESSIONS, "Torrent 活动会话超过 2 个");
        state.0 += 1;
        Ok(BudgetLease {
            budget: self.clone(),
            bytes: Mutex::new(0),
        })
    }
}

struct BudgetLease {
    budget: Arc<Budget>,
    bytes: Mutex<u64>,
}
impl BudgetLease {
    fn reserve(&self, bytes: u64) -> Result<()> {
        let mut owned = self
            .bytes
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 预算锁异常"))?;
        let mut state = self
            .budget
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 预算锁异常"))?;
        let total = state
            .1
            .checked_sub(*owned)
            .and_then(|n| n.checked_add(bytes))
            .filter(|n| *n <= MAX_CACHE_BYTES)
            .context("Torrent 全局缓存超过 8 GiB 预算")?;
        state.1 = total;
        *owned = bytes;
        Ok(())
    }
}
impl Drop for BudgetLease {
    fn drop(&mut self) {
        let owned = self
            .bytes
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        let mut state = self
            .budget
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.0 -= 1;
        state.1 -= *owned;
    }
}

fn safe_directory(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "Torrent 缓存目录必须是绝对路径");
    for component in path.ancestors() {
        let metadata = std::fs::symlink_metadata(component).context("Torrent 缓存父目录不存在")?;
        ensure!(
            metadata.is_dir() && !metadata.file_type().is_symlink(),
            "Torrent 缓存目录不允许链接"
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            ensure!(
                metadata.file_attributes() & 0x400 == 0,
                "Torrent 缓存目录不允许重解析点"
            );
        }
    }
    Ok(path.canonicalize()?)
}

struct CacheDirectory {
    path: PathBuf,
    cancel: CancellationToken,
    lease: Mutex<Option<BudgetLease>>,
    storages: Mutex<Vec<Weak<StorageState>>>,
    cleanup_lock: Mutex<()>,
}
impl CacheDirectory {
    fn create(root: &Path, cancel: CancellationToken, lease: BudgetLease) -> Result<Arc<Self>> {
        let path = safe_directory(root)?.join(format!("torrent-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).context("无法创建私有 Torrent 缓存")?;
        Ok(Arc::new(Self {
            path,
            cancel,
            lease: Mutex::new(Some(lease)),
            storages: Mutex::new(Vec::new()),
            cleanup_lock: Mutex::new(()),
        }))
    }
    fn reserve(&self, bytes: u64) -> Result<()> {
        self.lease
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 缓存锁异常"))?
            .as_ref()
            .context("Torrent 缓存已撤销")?
            .reserve(bytes)
    }
    fn cleanup(&self) -> Result<()> {
        let _guard = self
            .cleanup_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 清理锁异常"))?;
        self.cancel.cancel();
        let storages = self
            .storages
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 存储锁异常"))?;
        for storage in storages.iter().filter_map(Weak::upgrade) {
            storage
                .files
                .lock()
                .map_err(|_| anyhow::anyhow!("Torrent 文件锁异常"))?
                .take();
        }
        drop(storages);
        match std::fs::symlink_metadata(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
            Ok(metadata) => {
                ensure!(
                    metadata.is_dir() && !metadata.file_type().is_symlink(),
                    "Torrent 缓存目录被替换"
                );
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    ensure!(
                        metadata.file_attributes() & 0x400 == 0,
                        "Torrent 缓存目录被替换"
                    );
                }
                for entry in std::fs::read_dir(&self.path)? {
                    let entry = entry?;
                    let name = entry.file_name();
                    let name = name.to_str().context("Torrent 缓存含未知文件")?;
                    ensure!(
                        name.strip_prefix("file-")
                            .and_then(|name| name.strip_suffix(".part"))
                            .is_some_and(|id| !id.is_empty()
                                && id.bytes().all(|b| b.is_ascii_digit())
                                && id.parse::<usize>().is_ok_and(|id| id < MAX_FILES)),
                        "Torrent 缓存含未知文件"
                    );
                    ensure!(
                        entry.file_type()?.is_file() && !entry.file_type()?.is_symlink(),
                        "Torrent 缓存含未知链接"
                    );
                    #[cfg(windows)]
                    {
                        use std::os::windows::fs::MetadataExt;
                        ensure!(
                            std::fs::symlink_metadata(entry.path())?.file_attributes() & 0x400 == 0,
                            "Torrent 缓存含重解析点"
                        );
                    }
                    std::fs::remove_file(entry.path())?;
                }
                std::fs::remove_dir(&self.path)?;
            }
        }
        self.lease
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 预算锁异常"))?
            .take();
        Ok(())
    }
}
impl Drop for CacheDirectory {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup() {
            eprintln!("Torrent 私有缓存清理失败：{error:#}");
        }
    }
}
struct OpeningGuard {
    cache: Arc<CacheDirectory>,
    armed: bool,
}
impl Drop for OpeningGuard {
    fn drop(&mut self) {
        if self.armed
            && let Err(error) = self.cache.cleanup()
        {
            eprintln!("Torrent 初始化回滚失败：{error:#}");
        }
    }
}

#[derive(Clone)]
struct PrivateStorageFactory {
    cache: Arc<CacheDirectory>,
    plan: Vec<FilePlan>,
}
impl StorageFactory for PrivateStorageFactory {
    type Storage = PrivateStorage;
    fn create(
        &self,
        _shared: &ManagedTorrentShared,
        _metadata: &TorrentMetadata,
    ) -> Result<Self::Storage> {
        PrivateStorage::create(self.cache.clone(), self.plan.clone())
    }
    fn clone_box(&self) -> BoxStorageFactory {
        self.clone().boxed()
    }
}

struct StorageFile {
    file: Option<File>,
    length: u64,
    padding: bool,
}
struct StorageState {
    files: Mutex<Option<Vec<StorageFile>>>,
}
struct PrivateStorage {
    cache: Arc<CacheDirectory>,
    state: Arc<StorageState>,
    plan: Vec<FilePlan>,
}
impl PrivateStorage {
    fn create(cache: Arc<CacheDirectory>, plan: Vec<FilePlan>) -> Result<Self> {
        let state = Arc::new(StorageState {
            files: Mutex::new(None),
        });
        {
            let mut storages = cache
                .storages
                .lock()
                .map_err(|_| anyhow::anyhow!("Torrent 存储锁异常"))?;
            storages.retain(|storage| storage.strong_count() > 0);
            storages.push(Arc::downgrade(&state));
        }
        Ok(Self { cache, state, plan })
    }
    fn initialize(&self, plan: &[FilePlan]) -> Result<()> {
        let _cleanup = self
            .cache
            .cleanup_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 清理锁异常"))?;
        ensure!(!self.cache.cancel.is_cancelled(), "Torrent 存储已撤销");
        let mut guard = self
            .state
            .files
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 文件锁异常"))?;
        ensure!(guard.is_none(), "Torrent 存储重复初始化");
        let mut files = Vec::with_capacity(plan.len());
        for (id, spec) in plan.iter().enumerate() {
            let file = if spec.padding {
                None
            } else {
                // Metadata names are display-only; opaque flat files prevent path aliasing and traversal.
                let file = OpenOptions::new()
                    .create_new(true)
                    .read(true)
                    .write(true)
                    .open(self.cache.path.join(format!("file-{id}.part")))?;
                file.set_len(spec.length)?;
                Some(file)
            };
            files.push(StorageFile {
                file,
                length: spec.length,
                padding: spec.padding,
            });
        }
        *guard = Some(files);
        Ok(())
    }
    fn with_file<T>(
        &self,
        file_id: usize,
        offset: u64,
        length: usize,
        f: impl FnOnce(&mut StorageFile) -> Result<T>,
    ) -> Result<T> {
        ensure!(!self.cache.cancel.is_cancelled(), "Torrent 存储已撤销");
        let mut files = self
            .state
            .files
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 文件锁异常"))?;
        let file = files
            .as_mut()
            .and_then(|files| files.get_mut(file_id))
            .context("Torrent 文件已关闭")?;
        ensure!(
            offset
                .checked_add(length as u64)
                .is_some_and(|end| end <= file.length),
            "Torrent 文件读取越界"
        );
        f(file)
    }
}
impl TorrentStorage for PrivateStorage {
    fn init(&mut self, _shared: &ManagedTorrentShared, metadata: &TorrentMetadata) -> Result<()> {
        ensure!(
            metadata.file_infos.len() == self.plan.len()
                && metadata
                    .file_infos
                    .iter()
                    .zip(&self.plan)
                    .all(|(file, plan)| file.len == plan.length
                        && file.attrs.padding == plan.padding
                        && !file.attrs.symlink),
            "Torrent 存储计划与元数据不符"
        );
        self.initialize(&self.plan)
    }
    fn pread_exact(&self, file_id: usize, offset: u64, bytes: &mut [u8]) -> Result<()> {
        self.with_file(file_id, offset, bytes.len(), |file| {
            if file.padding {
                bytes.fill(0);
                Ok(())
            } else {
                Ok(read_at(
                    file.file.as_mut().context("Torrent 文件已关闭")?,
                    offset,
                    bytes,
                )?)
            }
        })
    }
    fn pwrite_all(&self, file_id: usize, offset: u64, bytes: &[u8]) -> Result<()> {
        self.with_file(file_id, offset, bytes.len(), |file| {
            if file.padding {
                ensure!(
                    bytes.iter().all(|byte| *byte == 0),
                    "Torrent padding 数据非零"
                );
                Ok(())
            } else {
                Ok(write_at(
                    file.file.as_mut().context("Torrent 文件已关闭")?,
                    offset,
                    bytes,
                )?)
            }
        })
    }
    fn ensure_file_length(&self, file_id: usize, length: u64) -> Result<()> {
        self.with_file(file_id, 0, 0, |file| {
            ensure!(length == file.length, "Torrent 不能扩展已预留文件");
            if let Some(file) = &file.file {
                file.set_len(length)?;
            }
            Ok(())
        })
    }
    fn take(&self) -> Result<Box<dyn TorrentStorage>> {
        let _cleanup = self
            .cache
            .cleanup_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 清理锁异常"))?;
        ensure!(!self.cache.cancel.is_cancelled(), "Torrent 存储已撤销");
        let next = Self::create(self.cache.clone(), self.plan.clone())?;
        let files = self
            .state
            .files
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 文件锁异常"))?
            .take()
            .context("Torrent 文件已转移")?;
        *next
            .state
            .files
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 文件锁异常"))? = Some(files);
        Ok(Box::new(next))
    }
    fn remove_file(&self, file_id: usize, _filename: &Path) -> Result<()> {
        let mut files = self
            .state
            .files
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 文件锁异常"))?;
        let file = files
            .as_mut()
            .and_then(|files| files.get_mut(file_id))
            .context("Torrent 文件不存在")?;
        file.file.take();
        if !file.padding {
            std::fs::remove_file(self.cache.path.join(format!("file-{file_id}.part")))?;
        }
        Ok(())
    }
    fn remove_directory_if_empty(&self, _path: &Path) -> Result<()> {
        Ok(())
    }
}

fn read_at(file: &mut (impl Read + Seek), offset: u64, bytes: &mut [u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(bytes)
}
fn write_at(file: &mut (impl Write + Seek), offset: u64, bytes: &[u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(bytes)
}

#[cfg(test)]
#[path = "torrent_tests.rs"]
mod tests;
