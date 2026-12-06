//! eDonkey TCP with bounded 64-bit ranges. Only whole MD4-verified parts enter the cache.
//! Kad, Low-ID callbacks, compression and obfuscation are not negotiated.
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{File, OpenOptions},
    future::Future,
    io::{self, Read, Seek, SeekFrom, Write},
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, LazyLock, Mutex},
    task::{Context as TaskContext, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncWriteExt, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::{Mutex as AsyncMutex, Semaphore},
};
use tokio_util::sync::CancellationToken;

const PART_SIZE: usize = 9_728_000;
const BLOCK_SIZE: usize = 184_320;
const MAX_FRAME: usize = BLOCK_SIZE + 1024;
const MAX_SOURCES: usize = 16;
const MAX_SERVERS: usize = 4;
const MAX_LINK: usize = 32 * 1024;
const MAX_CACHE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
// Legacy clients stop at the last complete part below the 32-bit offset ceiling.
const OLD_MAX_FILE_SIZE: u64 = 4_290_048_000;
const IO_TIMEOUT: Duration = Duration::from_secs(15);
const OPEN_TIMEOUT: Duration = Duration::from_secs(60);
const PART_TIMEOUT: Duration = Duration::from_secs(90);
static BUDGET: LazyLock<Mutex<(usize, u64)>> = LazyLock::new(|| Mutex::new((0, 0)));

#[derive(Clone, Debug, PartialEq, Eq)]
struct Endpoint {
    host: String,
    port: u16,
}
impl Endpoint {
    fn parse(value: &str) -> Result<Self> {
        let (host, port) = value
            .rsplit_once(':')
            .context("native_protocol: eD2k source 缺少端口")?;
        ensure!(
            !host.is_empty()
                && host.len() <= 253
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
                && !host.starts_with(['.', '-'])
                && !host.ends_with(['.', '-'])
                && !host.contains(".."),
            "native_protocol: eD2k source 仅支持 IPv4 或 ASCII 主机名"
        );
        ensure!(
            !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()),
            "native_protocol: eD2k source 端口无效"
        );
        let port = port
            .parse::<u16>()
            .context("native_protocol: eD2k source 端口越界")?;
        ensure!(port != 0, "native_protocol: eD2k source 端口为零");
        if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            host.parse::<Ipv4Addr>()
                .context("native_protocol: eD2k source IPv4 无效")?;
        }
        Ok(Self {
            host: host.to_owned(),
            port,
        })
    }
}

#[derive(Clone, Debug)]
pub(super) struct Ed2kLink {
    pub(super) name: String,
    pub(super) length: u64,
    hash: [u8; 16],
    hashes: Option<Vec<[u8; 16]>>,
    sources: Vec<Endpoint>,
}
impl Ed2kLink {
    pub(super) fn parse(input: &str) -> Result<Self> {
        ensure!(
            input.len() <= MAX_LINK && !input.chars().any(|c| c.is_control() || c.is_whitespace()),
            "native_protocol: eD2k 地址过长或包含空白"
        );
        ensure!(
            input
                .get(..7)
                .unwrap_or_default()
                .eq_ignore_ascii_case("ed2k://"),
            "native_protocol: eD2k 协议无效"
        );
        let (main, extension) = input[7..]
            .split_once("|/")
            .context("native_protocol: eD2k 链接缺少终止符")?;
        let fields: Vec<_> = main.split('|').collect();
        ensure!(
            (5..=7).contains(&fields.len()) && fields[0].is_empty() && fields[1] == "file",
            "native_protocol: eD2k 仅接受 file 链接"
        );
        let name = decode_name(fields[2])?;
        ensure!(
            !fields[3].is_empty() && fields[3].bytes().all(|b| b.is_ascii_digit()),
            "native_protocol: eD2k 文件长度无效"
        );
        let length = fields[3]
            .parse::<u64>()
            .context("native_protocol: eD2k 文件长度越界")?;
        ensure!(
            (1..=MAX_CACHE_BYTES).contains(&length),
            "native_protocol: eD2k 文件长度超过 1..8GiB 缓存预算"
        );
        let hash = parse_hash(fields[4])?;
        let mut hashes = None;
        for field in &fields[5..] {
            if let Some(value) = field.strip_prefix("p=") {
                ensure!(hashes.is_none(), "native_protocol: eD2k 重复 hashset");
                let parsed = value
                    .split(':')
                    .map(parse_hash)
                    .collect::<Result<Vec<_>>>()?;
                validate_hashset(length, hash, &parsed)?;
                hashes = Some(parsed);
            } else {
                bail!("native_protocol: eD2k 链接扩展尚未实现（仅支持 p= 与 sources）");
            }
        }
        let mut sources = Vec::new();
        if !extension.is_empty() {
            let value = extension
                .strip_prefix("|sources,")
                .and_then(|v| v.strip_suffix("|/"))
                .context("native_protocol: eD2k sources 扩展格式无效或尚未实现")?;
            for value in value.split(',') {
                ensure!(
                    sources.len() < MAX_SOURCES,
                    "native_protocol: eD2k sources 超过预算"
                );
                let endpoint = Endpoint::parse(value)?;
                if !sources.contains(&endpoint) {
                    sources.push(endpoint);
                }
            }
        }
        Ok(Self {
            name,
            length,
            hash,
            hashes,
            sources,
        })
    }
}
fn decode_name(value: &str) -> Result<String> {
    let mut decoded = Vec::with_capacity(value.len().min(512));
    let mut input = value.as_bytes();
    while !input.is_empty() {
        if input[0] == b'%' {
            ensure!(
                input.len() >= 3,
                "native_protocol: eD2k 文件名百分号编码不完整"
            );
            let digits = std::str::from_utf8(&input[1..3])
                .context("native_protocol: eD2k 文件名编码无效")?;
            decoded.push(
                u8::from_str_radix(digits, 16).context("native_protocol: eD2k 文件名编码无效")?,
            );
            input = &input[3..];
        } else {
            decoded.push(input[0]);
            input = &input[1..];
        }
        ensure!(decoded.len() <= 512, "native_protocol: eD2k 文件名过长");
    }
    let name = String::from_utf8(decoded).context("native_protocol: eD2k 文件名不是 UTF-8")?;
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    ensure!(
        !name.is_empty()
            && !name.chars().any(|c| c.is_control()
                || matches!(c, '/' | '\\' | ':' | '|' | '<' | '>' | '"' | '?' | '*'))
            && !name.ends_with(['.', ' '])
            && name != "."
            && name != ".."
            && !["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
            && !(stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && matches!(stem.as_bytes()[3], b'1'..=b'9')),
        "native_protocol: eD2k 文件名不安全"
    );
    Ok(name)
}
fn parse_hash(value: &str) -> Result<[u8; 16]> {
    ensure!(
        value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit()),
        "native_protocol: eD2k MD4 必须为 32 个十六进制字符"
    );
    let mut hash = [0; 16];
    for (index, byte) in hash.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)?;
    }
    Ok(hash)
}
fn part_count(length: u64) -> usize {
    usize::try_from(length.div_ceil(PART_SIZE as u64)).expect("bounded eD2k part count")
}
fn validate_hashset(length: u64, root: [u8; 16], hashes: &[[u8; 16]]) -> Result<()> {
    if length < PART_SIZE as u64 {
        ensure!(
            hashes == [root],
            "native_protocol: eD2k 单片 hashset 不匹配"
        );
    } else {
        // The empty final part participates in the eMule eD2k hash at exact boundaries.
        let expected = usize::try_from(length / PART_SIZE as u64)? + 1;
        ensure!(
            hashes.len() == expected && md4(&hashes.concat()) == root,
            "native_protocol: eD2k hashset 根哈希或数量不匹配"
        );
        if length.is_multiple_of(PART_SIZE as u64) {
            ensure!(
                hashes.last() == Some(&md4(&[])),
                "native_protocol: eD2k 边界空片 MD4 不匹配"
            );
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Default)]
pub(super) struct Ed2kOptions {
    /// Explicit caller settings; no public server is implicitly selected.
    pub(super) servers: Vec<SocketAddrV4>,
}
struct Reservation {
    length: u64,
}
impl Reservation {
    fn acquire(length: u64) -> Result<Self> {
        let mut budget = BUDGET
            .lock()
            .map_err(|_| anyhow::anyhow!("native_protocol: eD2k 预算锁损坏"))?;
        ensure!(
            budget.0 < 2 && length <= MAX_CACHE_BYTES.saturating_sub(budget.1),
            "native_protocol: eD2k 活动会话或磁盘预算不足"
        );
        budget.0 += 1;
        budget.1 += length;
        Ok(Self { length })
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        if let Ok(mut budget) = BUDGET.lock() {
            budget.0 = budget.0.saturating_sub(1);
            budget.1 = budget.1.saturating_sub(self.length);
        }
    }
}
struct Cache {
    path: PathBuf,
    file: Mutex<Option<File>>,
    reservation: Mutex<Option<Reservation>>,
}
impl Cache {
    fn create(root: &Path, length: u64) -> Result<Self> {
        let reservation = Reservation::acquire(length)?;
        for ancestor in root.ancestors().filter(|p| !p.as_os_str().is_empty()) {
            match std::fs::symlink_metadata(ancestor) {
                Ok(metadata) => ensure!(
                    !is_link(&metadata),
                    "native_protocol: eD2k 缓存目录不允许链接或重解析点"
                ),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).context("native_protocol: eD2k 检查缓存路径失败"),
            }
        }
        std::fs::create_dir_all(root).context("native_protocol: eD2k 创建缓存根目录失败")?;
        for ancestor in root.ancestors().filter(|p| !p.as_os_str().is_empty()) {
            let metadata = std::fs::symlink_metadata(ancestor)?;
            ensure!(
                !is_link(&metadata),
                "native_protocol: eD2k 缓存目录不允许链接或重解析点"
            );
        }
        let root = root.canonicalize()?;
        let path = root.join(format!("ed2k-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).context("native_protocol: eD2k 创建私有缓存失败")?;
        let result = (|| -> Result<File> {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(path.join("verified.part"))?;
            file.set_len(length)?;
            Ok(file)
        })();
        match result {
            Ok(file) => Ok(Self {
                path,
                file: Mutex::new(Some(file)),
                reservation: Mutex::new(Some(reservation)),
            }),
            Err(error) => {
                remove_private_directory(&path)
                    .context("native_protocol: eD2k 失败缓存清理失败")?;
                Err(error.context("native_protocol: eD2k 初始化缓存失败"))
            }
        }
    }
    fn read(&self, position: u64, length: usize) -> io::Result<Vec<u8>> {
        let mut guard = self
            .file
            .lock()
            .map_err(|_| io::Error::other("native_protocol: eD2k 缓存锁损坏"))?;
        let file = guard.as_mut().ok_or_else(cancelled)?;
        file.seek(SeekFrom::Start(position))?;
        let mut bytes = vec![0; length];
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }
    fn write(&self, position: u64, bytes: &[u8]) -> Result<()> {
        let mut guard = self
            .file
            .lock()
            .map_err(|_| anyhow::anyhow!("native_protocol: eD2k 缓存锁损坏"))?;
        let file = guard.as_mut().context("native_protocol: eD2k 缓存已关闭")?;
        file.seek(SeekFrom::Start(position))?;
        file.write_all(bytes)?;
        Ok(())
    }
    fn cleanup(&self) -> Result<()> {
        self.file
            .lock()
            .map_err(|_| anyhow::anyhow!("native_protocol: eD2k 缓存锁损坏"))?
            .take();
        let result = remove_private_directory(&self.path);
        if result.is_ok() {
            self.reservation
                .lock()
                .map_err(|_| anyhow::anyhow!("native_protocol: eD2k 预算锁损坏"))?
                .take();
        }
        result
    }
}
#[cfg(windows)]
fn is_link(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}
#[cfg(not(windows))]
fn is_link(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}
impl Drop for Cache {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup() {
            eprintln!("native_protocol: eD2k 私有缓存关闭清理失败: {error:#}");
        }
    }
}

fn validate_private_directory(path: &Path) -> Result<()> {
    for ancestor in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        let metadata = std::fs::symlink_metadata(ancestor)
            .context("native_protocol: eD2k 清理前目录检查失败")?;
        ensure!(
            metadata.is_dir() && !is_link(&metadata),
            "native_protocol: eD2k 清理拒绝目录链接、重解析点或非目录"
        );
    }
    Ok(())
}

fn remove_private_directory(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("native_protocol: eD2k 清理目录检查失败"),
    }
    validate_private_directory(path)?;
    let mut payload = None;
    for entry in std::fs::read_dir(path).context("native_protocol: eD2k 清理目录读取失败")?
    {
        let entry = entry.context("native_protocol: eD2k 清理目录条目读取失败")?;
        ensure!(
            entry.file_name() == "verified.part",
            "native_protocol: eD2k 私有缓存出现未知条目，拒绝清理"
        );
        let file = entry.path();
        let metadata = std::fs::symlink_metadata(&file)
            .context("native_protocol: eD2k 清理缓存文件检查失败")?;
        ensure!(
            metadata.is_file() && !is_link(&metadata),
            "native_protocol: eD2k 缓存文件被替换，拒绝清理"
        );
        payload = Some(file);
    }
    validate_private_directory(path)?;
    if let Some(payload) = payload {
        let metadata = std::fs::symlink_metadata(&payload)
            .context("native_protocol: eD2k 清理缓存文件复检失败")?;
        ensure!(
            metadata.is_file() && !is_link(&metadata),
            "native_protocol: eD2k 缓存文件被替换，拒绝清理"
        );
        std::fs::remove_file(payload).context("native_protocol: eD2k 删除私有缓存文件失败")?;
    }
    std::fs::remove_dir(path).context("native_protocol: eD2k 删除私有缓存目录失败")?;
    Ok(())
}

struct DownloadState {
    peer: Option<Peer>,
    next_source: usize,
    verified: Vec<bool>,
}
pub(super) struct Ed2kEngine {
    link: Ed2kLink,
    sources: Vec<Endpoint>,
    cancel: CancellationToken,
    state: AsyncMutex<DownloadState>,
    cache: Cache,
    workers: Arc<Semaphore>,
}
impl Ed2kEngine {
    pub(super) async fn open(
        input: &str,
        directory: &Path,
        cancel: CancellationToken,
    ) -> Result<Arc<Self>> {
        Self::open_with_options(input, directory, cancel, Ed2kOptions::default()).await
    }
    pub(super) async fn open_with_options(
        input: &str,
        directory: &Path,
        cancel: CancellationToken,
        options: Ed2kOptions,
    ) -> Result<Arc<Self>> {
        let link = Ed2kLink::parse(input)?;
        ensure!(!cancel.is_cancelled(), "native_protocol: eD2k 已取消");
        ensure!(
            options.servers.len() <= MAX_SERVERS && options.servers.iter().all(|a| a.port() != 0),
            "native_protocol: eD2k 服务器数量或端口无效"
        );
        ensure!(
            !link.sources.is_empty() || !options.servers.is_empty(),
            "native_protocol: eD2k 缺少显式 sources 或服务器寻源配置（Kad 尚未实现）"
        );
        let cancel = cancel.child_token();
        let cache = Cache::create(directory, link.length)?;
        let connection = async {
            let mut sources = link.sources.clone();
            let mut last = None;
            if sources.is_empty() {
                for server in options.servers {
                    match discover(server, &link, &cancel).await {
                        Ok(found) => {
                            for endpoint in found {
                                if sources.len() < MAX_SOURCES && !sources.contains(&endpoint) {
                                    sources.push(endpoint);
                                }
                            }
                        }
                        Err(error) => last = Some(error),
                    }
                    ensure!(!cancel.is_cancelled(), "native_protocol: eD2k 已取消");
                    if !sources.is_empty() {
                        break;
                    }
                }
            }
            for (index, endpoint) in sources.iter().enumerate() {
                match Peer::connect(endpoint, &link, &cancel).await {
                    Ok(peer) => return Ok((sources.clone(), index + 1, peer)),
                    Err(error) => last = Some(error),
                }
                ensure!(!cancel.is_cancelled(), "native_protocol: eD2k 已取消");
            }
            Err(last.unwrap_or_else(|| {
                anyhow::anyhow!(
                    "native_protocol: eD2k 未找到可连接的高 ID 源（Low-ID 回调/Kad 尚未实现）"
                )
            }))
        };
        let (sources, next_source, peer) = tokio::select! {
            biased; _ = cancel.cancelled() => bail!("native_protocol: eD2k 已取消"),
            result = tokio::time::timeout(OPEN_TIMEOUT, connection) => result.context("native_protocol: eD2k 寻源或握手总超时")??,
        };
        let verified = vec![false; part_count(link.length)];
        Ok(Arc::new(Self {
            link,
            sources,
            cancel,
            state: AsyncMutex::new(DownloadState {
                peer: Some(peer),
                next_source,
                verified,
            }),
            cache,
            workers: Arc::new(Semaphore::new(8)),
        }))
    }
    pub(super) fn len(&self) -> u64 {
        self.link.length
    }
    pub(super) fn name(&self) -> &str {
        &self.link.name
    }
    pub(super) fn stream(self: &Arc<Self>) -> Ed2kStream {
        Ed2kStream {
            engine: self.clone(),
            position: 0,
            pending: None,
        }
    }
    pub(super) fn cancel(&self) {
        self.cancel.cancel();
        if let Ok(mut state) = self.state.try_lock() {
            state.peer.take();
        }
    }
    pub(super) async fn shutdown(&self) -> Result<()> {
        self.cancel.cancel();
        let mut state = self.state.lock().await;
        state.peer.take();
        self.cache.cleanup()
    }
    async fn read_at(&self, position: u64, length: usize) -> io::Result<Vec<u8>> {
        if self.cancel.is_cancelled() {
            return Err(cancelled());
        }
        let index = usize::try_from(position / PART_SIZE as u64)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "eD2k part index overflow"))?;
        let mut state = tokio::select! { biased; _ = self.cancel.cancelled() => return Err(cancelled()), state = self.state.lock() => state };
        if !state.verified[index] {
            let downloaded = tokio::select! {
                biased; _ = self.cancel.cancelled() => return Err(cancelled()),
                result = tokio::time::timeout(PART_TIMEOUT, self.download_part(&mut state, index)) => result.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "native_protocol: eD2k 分片总超时"))?,
            }.map_err(|e| io::Error::other(format!("native_protocol: eD2k 分片传输失败: {e:#}")))?;
            if self.cancel.is_cancelled() {
                return Err(cancelled());
            }
            self.cache
                .write(position / PART_SIZE as u64 * PART_SIZE as u64, &downloaded)
                .map_err(|e| {
                    io::Error::other(format!("native_protocol: eD2k 缓存写入失败: {e:#}"))
                })?;
            state.verified[index] = true;
        }
        if self.cancel.is_cancelled() {
            return Err(cancelled());
        }
        self.cache.read(position, length)
    }
    async fn download_part(&self, state: &mut DownloadState, index: usize) -> Result<Vec<u8>> {
        let mut last = None;
        for attempt in 0..=self.sources.len() {
            ensure!(!self.cancel.is_cancelled(), "native_protocol: eD2k 已取消");
            let mut peer = if let Some(peer) = state.peer.take() {
                peer
            } else {
                if attempt == self.sources.len() {
                    break;
                }
                let endpoint = &self.sources[state.next_source % self.sources.len()];
                state.next_source += 1;
                match Peer::connect(endpoint, &self.link, &self.cancel).await {
                    Ok(peer) => peer,
                    Err(error) => {
                        last = Some(error);
                        continue;
                    }
                }
            };
            if !peer.available[index] {
                last = Some(anyhow::anyhow!("native_protocol: eD2k 源缺少所需分片"));
                continue;
            }
            match peer.part(&self.link, index).await {
                Ok(bytes) => {
                    state.peer = Some(peer);
                    return Ok(bytes);
                }
                Err(error) => last = Some(error),
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("native_protocol: eD2k 所有高 ID 源均失败")))
    }
}
impl Drop for Ed2kEngine {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
fn cancelled() -> io::Error {
    // Retrying read adapters spin on Interrupted; a closed session is terminal.
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "native_protocol: eD2k 会话已取消或关闭",
    )
}
pub(super) struct Ed2kStream {
    engine: Arc<Ed2kEngine>,
    position: u64,
    pending: Option<tokio::task::JoinHandle<io::Result<Vec<u8>>>>,
}
impl Ed2kStream {
    fn abort_read(&mut self) {
        if let Some(task) = self.pending.take() {
            task.abort();
        }
    }
}
impl Drop for Ed2kStream {
    fn drop(&mut self) {
        self.abort_read();
    }
}
impl AsyncRead for Ed2kStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.engine.cancel.is_cancelled() {
            self.abort_read();
            return Poll::Ready(Err(cancelled()));
        }
        if output.remaining() == 0 || self.position == self.engine.len() {
            return Poll::Ready(Ok(()));
        }
        if self.pending.is_none() {
            let engine = self.engine.clone();
            let position = self.position;
            let length = output
                .remaining()
                .min(64 * 1024)
                .min(
                    usize::try_from((engine.len() - position).min(64 * 1024))
                        .expect("bounded read"),
                )
                .min(
                    PART_SIZE - usize::try_from(position % PART_SIZE as u64).expect("part offset"),
                );
            let permit = match engine.workers.clone().try_acquire_owned() {
                Ok(permit) => permit,
                Err(_) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "native_protocol: eD2k 并行读取超过预算",
                    )));
                }
            };
            self.pending = Some(tokio::spawn(async move {
                let _permit = permit;
                engine.read_at(position, length).await
            }));
        }
        let result = Pin::new(self.pending.as_mut().expect("pending read")).poll(cx);
        match result {
            Poll::Pending => Poll::Pending,
            Poll::Ready(result) => {
                self.pending = None;
                match result.unwrap_or_else(|_| Err(cancelled())) {
                    Ok(bytes) => {
                        let count = bytes.len().min(output.remaining());
                        output.put_slice(&bytes[..count]);
                        self.position += count as u64;
                        Poll::Ready(Ok(()))
                    }
                    Err(error) => Poll::Ready(Err(error)),
                }
            }
        }
    }
}
impl AsyncSeek for Ed2kStream {
    fn start_seek(mut self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        if self.engine.cancel.is_cancelled() {
            return Err(cancelled());
        }
        let next = match position {
            SeekFrom::Start(value) => i128::from(value),
            SeekFrom::End(value) => i128::from(self.engine.len()) + i128::from(value),
            SeekFrom::Current(value) => i128::from(self.position) + i128::from(value),
        };
        if next < 0 || next > i128::from(self.engine.len()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "native_protocol: eD2k seek 越界",
            ));
        }
        self.abort_read();
        self.position = next as u64;
        Ok(())
    }
    fn poll_complete(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<io::Result<u64>> {
        if self.engine.cancel.is_cancelled() {
            Poll::Ready(Err(cancelled()))
        } else {
            Poll::Ready(Ok(self.position))
        }
    }
}

struct Wire {
    socket: TcpStream,
    cancel: CancellationToken,
}
impl Wire {
    async fn connect(endpoint: &Endpoint, cancel: &CancellationToken) -> Result<Self> {
        let socket = tokio::select! { biased; _ = cancel.cancelled() => bail!("native_protocol: eD2k 已取消"), result = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect((endpoint.host.as_str(), endpoint.port))) => result.context("native_protocol: eD2k TCP 连接超时")?.context("native_protocol: eD2k TCP 连接失败")? };
        ensure!(
            socket.peer_addr()?.is_ipv4(),
            "native_protocol: eD2k IPv6 源尚未实现"
        );
        socket.set_nodelay(true)?;
        Ok(Self {
            socket,
            cancel: cancel.clone(),
        })
    }
    async fn send(&mut self, opcode: u8, body: &[u8]) -> Result<()> {
        self.send_protocol(0xe3, opcode, body).await
    }
    async fn send_protocol(&mut self, protocol: u8, opcode: u8, body: &[u8]) -> Result<()> {
        ensure!(
            protocol == 0xe3 || (protocol == 0xc5 && opcode == 0xa3),
            "native_protocol: eD2k 发包协议无效"
        );
        ensure!(body.len() < MAX_FRAME, "native_protocol: eD2k 发包超预算");
        let mut packet = Vec::with_capacity(body.len() + 6);
        packet.push(protocol);
        packet.extend_from_slice(&u32::try_from(body.len() + 1)?.to_le_bytes());
        packet.push(opcode);
        packet.extend_from_slice(body);
        tokio::select! { biased; _ = self.cancel.cancelled() => bail!("native_protocol: eD2k 已取消"), result = tokio::time::timeout(IO_TIMEOUT, self.socket.write_all(&packet)) => result.context("native_protocol: eD2k TCP 写入超时")?.context("native_protocol: eD2k TCP 写入失败")? };
        Ok(())
    }
    async fn recv(&mut self) -> Result<(u8, u8, Vec<u8>)> {
        let future = async {
            let mut header = [0; 6];
            self.socket.read_exact(&mut header).await?;
            ensure!(
                matches!(header[0], 0xe3 | 0xc5),
                "native_protocol: eD2k 压缩、混淆或未知协议帧尚未实现"
            );
            if header[0] == 0xc5 {
                ensure!(
                    !matches!(header[5], 0x40 | 0xa1),
                    "native_protocol: eD2k 压缩数据帧尚未实现"
                );
                ensure!(
                    header[5] == 0xa2,
                    "native_protocol: eD2k 该 eMule 扩展帧尚未实现"
                );
            }
            let length = usize::try_from(u32::from_le_bytes(
                header[1..5].try_into().expect("fixed header"),
            ))?;
            ensure!(
                (1..=MAX_FRAME).contains(&length),
                "native_protocol: eD2k 帧长度超预算"
            );
            let mut body = vec![0; length - 1];
            self.socket.read_exact(&mut body).await?;
            Ok((header[0], header[5], body))
        };
        tokio::select! { biased; _ = self.cancel.cancelled() => bail!("native_protocol: eD2k 已取消"), result = tokio::time::timeout(IO_TIMEOUT, future) => result.context("native_protocol: eD2k TCP 读取超时")? }
    }
    async fn expected(&mut self, opcode: u8) -> Result<Vec<u8>> {
        Ok(self.expected_packet(&[(0xe3, opcode)]).await?.2)
    }
    async fn expected_packet(&mut self, expected: &[(u8, u8)]) -> Result<(u8, u8, Vec<u8>)> {
        for _ in 0..16 {
            let (protocol, received, bytes) = self.recv().await?;
            if expected.contains(&(protocol, received)) {
                return Ok((protocol, received, bytes));
            }
            match (protocol, received) {
                (0xe3, 0x48) => bail!("native_protocol: eD2k 源不存在该文件"),
                (0xe3, 0x57) => bail!("native_protocol: eD2k 源已撤销上传许可"),
                (0xe3, 0x5c) if bytes.len() == 4 => {}
                _ => bail!("native_protocol: eD2k 意外协议/操作码 {protocol:#x}/{received:#x}"),
            }
        }
        bail!("native_protocol: eD2k 控制包数量超预算")
    }
}
fn string_tag(out: &mut Vec<u8>, id: u8, value: &[u8]) {
    out.extend_from_slice(&[2, 1, 0, id]);
    out.extend_from_slice(&(value.len() as u16).to_le_bytes());
    out.extend_from_slice(value);
}
fn int_tag(out: &mut Vec<u8>, id: u8, value: u32) {
    out.extend_from_slice(&[3, 1, 0, id]);
    out.extend_from_slice(&value.to_le_bytes());
}
fn identity(port: u16, peer: bool) -> Vec<u8> {
    let mut body = uuid::Uuid::new_v4().as_bytes().to_vec();
    // Keep an unknown-client identity instead of claiming another implementation's magic.
    body[5] = 0;
    body[14] = 0;
    body.extend_from_slice(&0u32.to_le_bytes());
    body.extend_from_slice(&port.to_le_bytes());
    body.extend_from_slice(&(if peer { 5u32 } else { 2 }).to_le_bytes());
    string_tag(&mut body, 1, b"CrayonRust");
    int_tag(&mut body, 0x11, 0x3c);
    if peer {
        int_tag(&mut body, 0xfb, 0xff00_0000);
        int_tag(&mut body, 0xfa, 0);
        int_tag(&mut body, 0xfe, 1 << 4);
    }
    body
}
#[derive(Debug)]
struct PeerCapabilities {
    large_files: bool,
}
fn validate_hello(body: &[u8]) -> Result<PeerCapabilities> {
    ensure!(body.len() >= 32, "native_protocol: eD2k hello 过短");
    let count = usize::try_from(u32::from_le_bytes(body[22..26].try_into()?))?;
    ensure!(count <= 64, "native_protocol: eD2k hello tag 超预算");
    let mut offset = 26usize;
    let mut version = None;
    let mut options = None;
    for _ in 0..count {
        ensure!(
            offset + 3 <= body.len(),
            "native_protocol: eD2k hello tag 截断"
        );
        let kind = body[offset];
        let name_length = usize::from(u16::from_le_bytes(body[offset + 1..offset + 3].try_into()?));
        offset += 3;
        ensure!(
            name_length <= 256 && offset + name_length <= body.len(),
            "native_protocol: eD2k hello tag 名称无效"
        );
        let id = if name_length == 1 {
            Some(body[offset])
        } else {
            None
        };
        offset += name_length;
        let length = match kind {
            1 => 16,
            3 | 4 => 4,
            5 | 9 => 1,
            8 => 2,
            11 => 8,
            2 => {
                ensure!(
                    offset + 2 <= body.len(),
                    "native_protocol: eD2k hello 字符串截断"
                );
                let length = usize::from(u16::from_le_bytes(body[offset..offset + 2].try_into()?));
                offset += 2;
                length
            }
            0x11..=0x20 => usize::from(kind - 0x10),
            _ => bail!("native_protocol: eD2k hello tag 类型尚未实现"),
        };
        ensure!(
            length <= 4096 && offset + length <= body.len(),
            "native_protocol: eD2k hello tag 值截断或超预算"
        );
        if matches!(id, Some(0xfb | 0xfe)) {
            let value = match kind {
                3 => u32::from_le_bytes(body[offset..offset + 4].try_into()?),
                8 => u32::from(u16::from_le_bytes(body[offset..offset + 2].try_into()?)),
                9 => u32::from(body[offset]),
                11 => u32::try_from(u64::from_le_bytes(body[offset..offset + 8].try_into()?))?,
                _ => bail!("native_protocol: eD2k hello 能力 tag 必须是整数"),
            };
            let target = if id == Some(0xfb) {
                &mut version
            } else {
                &mut options
            };
            ensure!(
                target.replace(value).is_none(),
                "native_protocol: eD2k hello 重复能力 tag"
            );
        }
        offset += length;
    }
    ensure!(
        offset + 6 == body.len(),
        "native_protocol: eD2k hello 尾部无效"
    );
    let options = options.unwrap_or_default();
    ensure!(
        options & (1 << 9) == 0,
        "native_protocol: eD2k 源要求混淆传输，尚未实现"
    );
    Ok(PeerCapabilities {
        large_files: version.is_some() && options & (1 << 4) != 0,
    })
}
struct Peer {
    wire: Wire,
    hashes: Vec<[u8; 16]>,
    available: Vec<bool>,
    large_files: bool,
}
impl Peer {
    async fn connect(
        endpoint: &Endpoint,
        link: &Ed2kLink,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        let mut wire = Wire::connect(endpoint, cancel).await?;
        let mut hello = vec![16];
        hello.extend_from_slice(&identity(0, true));
        hello.extend_from_slice(&[0; 6]);
        wire.send(0x01, &hello).await?;
        let capabilities = validate_hello(&wire.expected(0x4c).await?)?;
        ensure!(
            link.length <= OLD_MAX_FILE_SIZE || capabilities.large_files,
            "native_protocol: eD2k 源未协商大文件能力"
        );
        wire.send(0x58, &link.hash).await?;
        let filename = wire.expected(0x59).await?;
        ensure!(
            filename.len() >= 18
                && filename[..16] == link.hash
                && filename.len()
                    == 18 + usize::from(u16::from_le_bytes(filename[16..18].try_into()?)),
            "native_protocol: eD2k 文件名响应无效"
        );
        wire.send(0x4f, &link.hash).await?;
        let status = wire.expected(0x50).await?;
        ensure!(
            status.len() >= 18 && status[..16] == link.hash,
            "native_protocol: eD2k 文件状态哈希无效"
        );
        let bits = usize::from(u16::from_le_bytes(status[16..18].try_into()?));
        let count = part_count(link.length);
        let protocol_count = usize::try_from(link.length / PART_SIZE as u64)? + 1;
        ensure!(
            (bits == 0 || bits == count || bits == protocol_count)
                && status.len() == 18 + bits.div_ceil(8),
            "native_protocol: eD2k 分片状态长度无效"
        );
        let available = (0..count)
            .map(|index| bits == 0 || status[18 + index / 8] & (1 << (index % 8)) != 0)
            .collect();
        wire.send(0x51, &link.hash).await?;
        let payload = wire.expected(0x52).await?;
        ensure!(
            payload.len() >= 18 && payload[..16] == link.hash,
            "native_protocol: eD2k hashset 文件哈希无效"
        );
        let count = usize::from(u16::from_le_bytes(payload[16..18].try_into()?));
        ensure!(
            count <= part_count(link.length) + 1 && payload.len() == 18 + count * 16,
            "native_protocol: eD2k hashset 长度超限或截断"
        );
        let hashes = if count == 0 && link.length < PART_SIZE as u64 {
            vec![link.hash]
        } else {
            payload[18..]
                .chunks_exact(16)
                .map(|part| part.try_into().expect("hash width"))
                .collect()
        };
        validate_hashset(link.length, link.hash, &hashes)?;
        ensure!(
            link.hashes
                .as_ref()
                .is_none_or(|expected| *expected == hashes),
            "native_protocol: eD2k peer hashset 与链接不一致"
        );
        wire.send(0x54, &link.hash).await?;
        let accepted = wire.expected(0x55).await?;
        ensure!(
            accepted.is_empty(),
            "native_protocol: eD2k 上传许可响应无效"
        );
        Ok(Self {
            wire,
            hashes,
            available,
            large_files: capabilities.large_files,
        })
    }
    async fn part(&mut self, link: &Ed2kLink, index: usize) -> Result<Vec<u8>> {
        let expected_hash = *self
            .hashes
            .get(index)
            .context("native_protocol: eD2k 分片索引无效")?;
        let start = u64::try_from(index)?
            .checked_mul(PART_SIZE as u64)
            .context("native_protocol: eD2k 分片偏移越界")?;
        let remaining = link
            .length
            .checked_sub(start)
            .filter(|length| *length != 0)
            .context("native_protocol: eD2k 分片超出文件")?;
        let length = usize::try_from(remaining.min(PART_SIZE as u64))?;
        let mut part = vec![0; length];
        for relative in (0..length).step_by(BLOCK_SIZE) {
            let end = (relative + BLOCK_SIZE).min(length);
            let absolute = start
                .checked_add(u64::try_from(relative)?)
                .context("native_protocol: eD2k range 偏移越界")?;
            let absolute_end = start
                .checked_add(u64::try_from(end)?)
                .context("native_protocol: eD2k range 终点越界")?;
            let large = u32::try_from(absolute_end).is_err();
            ensure!(
                !large || self.large_files,
                "native_protocol: eD2k 源未协商大文件能力"
            );
            let mut request = link.hash.to_vec();
            for value in [absolute, 0, 0, absolute_end, 0, 0] {
                if large {
                    request.extend_from_slice(&value.to_le_bytes());
                } else {
                    request.extend_from_slice(&u32::try_from(value)?.to_le_bytes());
                }
            }
            self.wire
                .send_protocol(
                    if large { 0xc5 } else { 0xe3 },
                    if large { 0xa3 } else { 0x47 },
                    &request,
                )
                .await?;
            let mut covered = vec![false; end - relative];
            let mut received = 0;
            let mut frames = 0;
            while received != covered.len() {
                frames += 1;
                ensure!(frames <= 1024, "native_protocol: eD2k 数据帧碎片过多");
                let (_, opcode, bytes) = self
                    .wire
                    .expected_packet(&[(0xe3, 0x46), (0xc5, 0xa2)])
                    .await?;
                let header_size = if opcode == 0xa2 { 32 } else { 24 };
                ensure!(
                    bytes.len() > header_size && bytes[..16] == link.hash,
                    "native_protocol: eD2k range 响应文件哈希无效"
                );
                let (from, to) = if opcode == 0xa2 {
                    ensure!(
                        self.large_files,
                        "native_protocol: eD2k 未协商的 64 位数据帧"
                    );
                    (
                        u64::from_le_bytes(bytes[16..24].try_into()?),
                        u64::from_le_bytes(bytes[24..32].try_into()?),
                    )
                } else {
                    (
                        u64::from(u32::from_le_bytes(bytes[16..20].try_into()?)),
                        u64::from(u32::from_le_bytes(bytes[20..24].try_into()?)),
                    )
                };
                let data = &bytes[header_size..];
                ensure!(
                    from >= absolute
                        && to <= absolute_end
                        && from < to
                        && to - from == u64::try_from(data.len())?,
                    "native_protocol: eD2k range 响应越界或长度不匹配"
                );
                let local = usize::try_from(from - absolute)?;
                let local_end = local
                    .checked_add(data.len())
                    .filter(|end| *end <= covered.len())
                    .context("native_protocol: eD2k range 长度越界")?;
                let range = local..local_end;
                ensure!(
                    !covered[range.clone()].iter().any(|v| *v),
                    "native_protocol: eD2k range 响应重叠"
                );
                covered[range].fill(true);
                part[usize::try_from(from - start)?..usize::try_from(to - start)?]
                    .copy_from_slice(data);
                received += data.len();
            }
        }
        ensure!(
            md4(&part) == expected_hash,
            "native_protocol: eD2k 分片 MD4 不匹配，拒绝向播放器提供数据"
        );
        Ok(part)
    }
}
async fn discover(
    address: SocketAddrV4,
    link: &Ed2kLink,
    cancel: &CancellationToken,
) -> Result<Vec<Endpoint>> {
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))
        .await
        .context("native_protocol: eD2k 服务器端口检查监听失败")?;
    let port = listener.local_addr()?.port();
    let endpoint = Endpoint {
        host: address.ip().to_string(),
        port: address.port(),
    };
    let mut wire = Wire::connect(&endpoint, cancel).await?;
    wire.send(0x01, &identity(port, false)).await?;
    let mut registered = false;
    let mut large_files = false;
    for _ in 0..32 {
        // The OS backlog permits the server's TCP port probe. Do not cancel a
        // partial read_exact when that connection arrives; peer callbacks are
        // outside this base-protocol downloader's negotiated capabilities.
        let (protocol, opcode, body) = wire.recv().await?;
        ensure!(
            protocol == 0xe3,
            "native_protocol: eD2k server 不支持 eMule 扩展帧"
        );
        match opcode {
            0x40 => {
                ensure!(
                    (4..=24).contains(&body.len()) && body.len().is_multiple_of(4),
                    "native_protocol: eD2k server ID 响应无效"
                );
                large_files =
                    body.len() >= 8 && u32::from_le_bytes(body[4..8].try_into()?) & 0x100 != 0;
                registered = true;
                break;
            }
            0x32 | 0x34 | 0x38 | 0x41 => {}
            _ => bail!("native_protocol: eD2k server 登录意外响应 {opcode:#x}"),
        }
    }
    ensure!(registered, "native_protocol: eD2k server 登录未完成");
    let mut request = link.hash.to_vec();
    if link.length > OLD_MAX_FILE_SIZE {
        ensure!(large_files, "native_protocol: eD2k server 未协商大文件能力");
        request.extend_from_slice(&0u32.to_le_bytes());
        request.extend_from_slice(&link.length.to_le_bytes());
    } else {
        request.extend_from_slice(&u32::try_from(link.length)?.to_le_bytes());
    }
    wire.send(0x19, &request).await?;
    for _ in 0..32 {
        let (protocol, opcode, body) = wire.recv().await?;
        ensure!(
            protocol == 0xe3,
            "native_protocol: eD2k server 不支持 eMule 扩展帧"
        );
        if opcode != 0x42 {
            ensure!(
                matches!(opcode, 0x32 | 0x34 | 0x38 | 0x41),
                "native_protocol: eD2k server 寻源意外响应"
            );
            continue;
        }
        ensure!(
            body.len() >= 17
                && body[..16] == link.hash
                && body.len() == 17 + usize::from(body[16]) * 6,
            "native_protocol: eD2k server 源响应无效"
        );
        let mut endpoints = Vec::new();
        for value in body[17..].chunks_exact(6) {
            let id = u32::from_le_bytes(value[..4].try_into()?);
            let port = u16::from_le_bytes(value[4..].try_into()?);
            if id < 0x01000000 || port == 0 {
                continue;
            }
            let endpoint = Endpoint {
                host: Ipv4Addr::new(value[0], value[1], value[2], value[3]).to_string(),
                port,
            };
            if endpoints.len() < MAX_SOURCES && !endpoints.contains(&endpoint) {
                endpoints.push(endpoint);
            }
        }
        ensure!(
            !endpoints.is_empty(),
            "native_protocol: eD2k server 无高 ID 源（Low-ID 回调/Kad 尚未实现）"
        );
        return Ok(endpoints);
    }
    bail!("native_protocol: eD2k server 寻源控制包超预算")
}

/// Independent implementation of the RFC 1320 arithmetic, with published vectors.
fn md4(input: &[u8]) -> [u8; 16] {
    let mut state = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    let blocks = (input.len() + 9).div_ceil(64);
    for block_index in 0..blocks {
        let mut block = [0; 64];
        let base = block_index * 64;
        for (index, byte) in block.iter_mut().enumerate() {
            let position = base + index;
            if position < input.len() {
                *byte = input[position];
            } else if position == input.len() {
                *byte = 0x80;
            }
        }
        if block_index + 1 == blocks {
            block[56..].copy_from_slice(&((input.len() as u64).wrapping_mul(8)).to_le_bytes());
        }
        let mut words = [0u32; 16];
        for (word, bytes) in words.iter_mut().zip(block.chunks_exact(4)) {
            *word = u32::from_le_bytes(bytes.try_into().expect("word width"));
        }
        let mut registers = state;
        for round in 0..3 {
            let shifts = match round {
                0 => [3, 7, 11, 19],
                1 => [3, 5, 9, 13],
                _ => [3, 9, 11, 15],
            };
            for step in 0..16 {
                let target = (4 - step % 4) % 4;
                let b = registers[(target + 1) % 4];
                let c = registers[(target + 2) % 4];
                let d = registers[(target + 3) % 4];
                let (function, word, constant) = match round {
                    0 => ((b & c) | (!b & d), step, 0),
                    1 => (
                        (b & c) | (b & d) | (c & d),
                        (step % 4) * 4 + step / 4,
                        0x5a827999,
                    ),
                    _ => (
                        b ^ c ^ d,
                        [0, 8, 4, 12, 2, 10, 6, 14, 1, 9, 5, 13, 3, 11, 7, 15][step],
                        0x6ed9eba1,
                    ),
                };
                registers[target] = registers[target]
                    .wrapping_add(function)
                    .wrapping_add(words[word])
                    .wrapping_add(constant)
                    .rotate_left(shifts[step % 4]);
            }
        }
        for index in 0..4 {
            state[index] = state[index].wrapping_add(registers[index]);
        }
    }
    let mut digest = [0; 16];
    for (output, word) in digest.chunks_exact_mut(4).zip(state) {
        output.copy_from_slice(&word.to_le_bytes());
    }
    digest
}
#[cfg(test)]
#[path = "ed2k_tests.rs"]
pub(super) mod tests;
