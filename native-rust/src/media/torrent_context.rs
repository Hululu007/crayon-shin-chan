use super::*;
use anyhow::{Context as _, ensure};
use std::{
    io::{self, SeekFrom},
    pin::Pin,
    task::{Context as TaskContext, Poll},
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt, ReadBuf, Take};

const HOST: &str = "crayon-inline.invalid";
const PREFIX: &str = "/download/";
const TTL: Duration = Duration::from_secs(2 * 60 * 60);

pub(super) fn is_input(address: &str) -> bool {
    url::Url::parse(address).is_ok_and(|url| {
        url.scheme() == "magnet"
            || (matches!(url.scheme(), "http" | "https")
                && url.path().to_ascii_lowercase().ends_with(".torrent"))
    })
}

pub(super) fn token(raw: &str) -> Result<Option<(String, usize, String)>> {
    let Ok(url) = url::Url::parse(raw) else {
        return Ok(None);
    };
    if url.host_str() != Some(HOST) || !url.path().starts_with(PREFIX) {
        return Ok(None);
    }
    let (id, file) = url.path()[PREFIX.len()..]
        .split_once('/')
        .context("Torrent 本地会话路径无效")?;
    let (index, extension) = file.split_once('.').context("Torrent 文件路径无效")?;
    let index = index.parse::<usize>().context("Torrent 文件编号无效")?;
    ensure!(
        url.scheme() == "https"
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
            && extension.len() <= 8
            && !extension.is_empty()
            && extension
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            && raw == format!("https://{HOST}{PREFIX}{id}/{index}.{extension}"),
        "Torrent 本地会话地址无效"
    );
    Ok(Some((id.to_owned(), index, extension.to_owned())))
}

enum Engine {
    Torrent(Arc<super::torrent::TorrentEngine>),
    Ed2k(Arc<super::ed2k::Ed2kEngine>),
}

struct DownloadFile<'a> {
    id: usize,
    name: &'a str,
    length: u64,
    playable: bool,
}

impl Engine {
    fn kind(&self) -> &'static str {
        match self {
            Self::Torrent(_) => "torrent",
            Self::Ed2k(_) => "ed2k",
        }
    }

    fn files(&self) -> Vec<DownloadFile<'_>> {
        match self {
            Self::Torrent(engine) => engine
                .files()
                .iter()
                .map(|file| DownloadFile {
                    id: file.id,
                    name: &file.name,
                    length: file.length,
                    playable: file.playable,
                })
                .collect(),
            Self::Ed2k(engine) => vec![DownloadFile {
                id: 0,
                name: engine.name(),
                length: engine.len(),
                playable: matches!(
                    extension(engine.name()).as_str(),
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
                ),
            }],
        }
    }

    fn file(&self, id: usize) -> Option<DownloadFile<'_>> {
        self.files().into_iter().find(|file| file.id == id)
    }

    fn cancel(&self) {
        match self {
            Self::Torrent(engine) => engine.cancel(),
            Self::Ed2k(engine) => engine.cancel(),
        }
    }

    async fn shutdown(&self) -> Result<()> {
        match self {
            Self::Torrent(engine) => engine.shutdown().await,
            Self::Ed2k(engine) => engine.shutdown().await,
        }
    }

    async fn open_stream(&self, file: usize) -> Result<Stream> {
        let length = self
            .file(file)
            .filter(|entry| entry.playable && entry.length > 0)
            .context("下载文件不存在或为空")?
            .length;
        match self {
            Self::Torrent(engine) => {
                let stream = engine.open_stream(file).await?;
                ensure!(
                    !stream.is_empty() && stream.len() == length,
                    "Torrent 读流长度与元数据不一致"
                );
                Ok(Stream::Torrent(stream))
            }
            Self::Ed2k(engine) => {
                ensure!(file == 0, "eD2k 文件不存在");
                Ok(Stream::Ed2k(engine.stream()))
            }
        }
    }
}

enum Stream {
    Torrent(super::torrent::TorrentStream),
    Ed2k(super::ed2k::Ed2kStream),
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Torrent(stream) => Pin::new(stream).poll_read(cx, buffer),
            Self::Ed2k(stream) => Pin::new(stream).poll_read(cx, buffer),
        }
    }
}

impl AsyncSeek for Stream {
    fn start_seek(self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        match self.get_mut() {
            Self::Torrent(stream) => Pin::new(stream).start_seek(position),
            Self::Ed2k(stream) => Pin::new(stream).start_seek(position),
        }
    }

    fn poll_complete(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<u64>> {
        match self.get_mut() {
            Self::Torrent(stream) => Pin::new(stream).poll_complete(cx),
            Self::Ed2k(stream) => Pin::new(stream).poll_complete(cx),
        }
    }
}

struct Context {
    engine: Engine,
    owner: CancellationToken,
    created: Instant,
    cleanup: tokio::sync::Mutex<()>,
    cleaned: CancellationToken,
}
impl Context {
    fn new(engine: Engine, owner: CancellationToken) -> Self {
        Self {
            engine,
            owner,
            created: Instant::now(),
            cleanup: tokio::sync::Mutex::new(()),
            cleaned: CancellationToken::new(),
        }
    }

    fn is_cleaned(&self) -> bool {
        self.cleaned.is_cancelled()
    }

    async fn shutdown(&self) -> Result<()> {
        let _guard = self.cleanup.lock().await;
        if !self.is_cleaned() {
            self.engine.shutdown().await?;
            self.cleaned.cancel();
        }
        Ok(())
    }
}
impl Drop for Context {
    fn drop(&mut self) {
        self.engine.cancel();
    }
}

#[derive(Clone)]
struct Grant {
    context: Arc<Context>,
    file: usize,
    session: String,
    cancel: CancellationToken,
}

#[derive(Default)]
struct Entries {
    contexts: HashMap<String, Arc<Context>>,
    grants: HashMap<String, Grant>,
    retired: Vec<Arc<Context>>,
    closed: CancellationToken,
}

#[derive(Default)]
pub(super) struct TorrentContexts(Arc<Mutex<Entries>>);

impl TorrentContexts {
    fn retire(entries: &mut Entries, context: &Arc<Context>) {
        entries
            .contexts
            .retain(|_, entry| !Arc::ptr_eq(entry, context));
        entries.grants.retain(|_, grant| {
            if Arc::ptr_eq(&grant.context, context) {
                grant.cancel.cancel();
                false
            } else {
                true
            }
        });
        if !context.is_cleaned()
            && !entries
                .retired
                .iter()
                .any(|entry| Arc::ptr_eq(entry, context))
        {
            entries.retired.push(context.clone());
        }
    }

    fn watch(&self, context: &Arc<Context>, closed: CancellationToken) {
        let registry = Arc::downgrade(&self.0);
        let owner = context.owner.clone();
        let cleaned = context.cleaned.clone();
        let deadline = tokio::time::Instant::from_std(context.created + TTL);
        let context = Arc::downgrade(context);
        tokio::spawn(async move {
            tokio::select! { biased;
                _ = closed.cancelled() => return,
                _ = cleaned.cancelled() => return,
                _ = owner.cancelled() => {},
                _ = tokio::time::sleep_until(deadline) => {},
            }
            let (Some(registry), Some(context)) = (registry.upgrade(), context.upgrade()) else {
                return;
            };
            context.engine.cancel();
            // Retain the context while awaiting, so window shutdown can join the same cleanup.
            match registry.lock() {
                Ok(mut entries) => Self::retire(&mut entries, &context),
                Err(error) => eprintln!("[download] 生命周期回收锁异常：{error}"),
            }
            let result = context.shutdown().await;
            match registry.lock() {
                Ok(mut entries) if context.is_cleaned() => {
                    entries
                        .contexts
                        .retain(|_, entry| !Arc::ptr_eq(entry, &context));
                    entries
                        .retired
                        .retain(|entry| !Arc::ptr_eq(entry, &context));
                }
                Ok(mut entries) => Self::retire(&mut entries, &context),
                Err(error) => eprintln!("[download] 生命周期清理结果锁异常：{error}"),
            }
            if let Err(error) = result {
                eprintln!("[download] 生命周期清理失败，保留待重试：{error:#}");
            }
        });
    }

    fn prune(entries: &mut Entries) {
        let retired = entries
            .contexts
            .iter()
            .filter(|(_, context)| context.owner.is_cancelled() || context.created.elapsed() >= TTL)
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for id in retired {
            if let Some(context) = entries.contexts.remove(&id) {
                context.engine.cancel();
                entries.retired.push(context);
            }
        }
        entries.grants.retain(|_, grant| {
            let keep = !grant.cancel.is_cancelled()
                && !grant.context.owner.is_cancelled()
                && grant.context.created.elapsed() < TTL;
            if !keep {
                grant.cancel.cancel();
            }
            keep
        });
    }

    fn insert(
        &self,
        engine: Arc<super::torrent::TorrentEngine>,
        owner: &CancellationToken,
        elapsed_ms: u64,
    ) -> Result<Value> {
        self.insert_engine(Engine::Torrent(engine), owner, elapsed_ms)
    }

    fn insert_engine(
        &self,
        engine: Engine,
        owner: &CancellationToken,
        elapsed_ms: u64,
    ) -> Result<Value> {
        ensure!(!owner.is_cancelled(), "下载播放已取消");
        let kind = engine.kind();
        let id = uuid::Uuid::new_v4().to_string();
        let mut variants = Vec::new();
        let mut files = Vec::new();
        for file in engine.files() {
            files.push(json!({"id":file.id,"name":file.name,"length":file.length,"playable":file.playable}));
            if file.playable {
                let extension = extension(file.name);
                variants.push(json!({
                    "name":file.name,"url":format!("https://{HOST}{PREFIX}{id}/{}.{extension}",file.id),
                    "header":{}
                }));
            }
        }
        ensure!(!variants.is_empty(), "下载没有可播放文件");
        let select = variants.len() > 1;
        let address = if select {
            String::new()
        } else {
            s(&variants[0], "url")
        };
        let mut entries = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 会话锁异常"))?;
        Self::prune(&mut entries);
        ensure!(entries.contexts.len() < 2, "Torrent 活动会话超过预算");
        let context = Arc::new(Context::new(engine, owner.clone()));
        entries.contexts.insert(id, context.clone());
        let closed = entries.closed.clone();
        drop(entries);
        self.watch(&context, closed);
        Ok(json!({
            "ok":true,"url":address,"urls":variants,"torrentFiles":files,
            "selectionRequired":select,"selectionKind":"file","kind":kind,
            "decodeVerified":false,"direct":false,"header":{},"ms":elapsed_ms,"attempts":[]
        }))
    }

    fn grant(&self, id: &str, file: usize, key: &str) -> Result<Option<Grant>> {
        let mut entries = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 会话锁异常"))?;
        Self::prune(&mut entries);
        Ok(entries
            .grants
            .get(key)
            .filter(|grant| {
                grant.file == file
                    && entries
                        .contexts
                        .get(id)
                        .is_some_and(|context| Arc::ptr_eq(context, &grant.context))
            })
            .cloned())
    }

    async fn shutdown(&self) -> Result<()> {
        let contexts = {
            let mut entries = self
                .0
                .lock()
                .map_err(|_| anyhow::anyhow!("Torrent 会话锁异常"))?;
            for grant in entries.grants.drain().map(|(_, grant)| grant) {
                grant.cancel.cancel();
            }
            let contexts = entries
                .contexts
                .drain()
                .map(|(_, context)| context)
                .collect::<Vec<_>>();
            for context in contexts {
                Self::retire(&mut entries, &context);
            }
            // Keep in-flight cleanup registered so concurrent shutdown waits for it.
            entries.retired.clone()
        };
        self.cleanup(contexts).await
    }

    async fn reap(&self) -> Result<()> {
        let retired = {
            let mut entries = self
                .0
                .lock()
                .map_err(|_| anyhow::anyhow!("Torrent 会话锁异常"))?;
            Self::prune(&mut entries);
            entries.retired.clone()
        };
        self.cleanup(retired).await
    }

    async fn cleanup(&self, contexts: Vec<Arc<Context>>) -> Result<()> {
        for context in &contexts {
            context.engine.cancel();
        }
        let mut errors = Vec::new();
        for context in contexts {
            if let Err(error) = context.shutdown().await {
                errors.push(format!("{error:#}"));
            }
        }
        {
            let mut entries = self
                .0
                .lock()
                .map_err(|_| anyhow::anyhow!("下载会话锁异常"))?;
            entries.retired.retain(|context| !context.is_cleaned());
        }
        ensure!(errors.is_empty(), "下载关闭失败：{}", errors.join("；"));
        Ok(())
    }
}

impl Drop for TorrentContexts {
    fn drop(&mut self) {
        if let Ok(entries) = self.0.lock() {
            entries.closed.cancel();
            for context in entries.contexts.values() {
                context.engine.cancel();
            }
            for context in &entries.retired {
                context.engine.cancel();
            }
            for grant in entries.grants.values() {
                grant.cancel.cancel();
            }
        }
    }
}

fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map_or("bin", |(_, extension)| extension)
        .to_ascii_lowercase()
}

impl Media {
    pub(super) async fn torrent_result(
        &self,
        address: &str,
        headers: &Value,
        owner: &CancellationToken,
        elapsed_ms: u64,
    ) -> Result<Value> {
        self.torrent_contexts.reap().await?;
        let directory = self.catalogue.sources.store.root.join("torrent-cache");
        let engine = if headers.is_null()
            || headers
                .as_object()
                .is_some_and(|headers| headers.is_empty())
        {
            super::torrent::TorrentEngine::open(address, &directory, owner.clone(), None).await
        } else {
            super::torrent::TorrentEngine::open_with_headers(
                address,
                &directory,
                owner.clone(),
                None,
                headers,
            )
            .await
        }
        .context("native_protocol: Rust Torrent 打开失败")?;
        self.torrent_contexts.insert(engine, owner, elapsed_ms)
    }

    pub(super) async fn ed2k_result(
        &self,
        address: &str,
        owner: &CancellationToken,
        elapsed_ms: u64,
    ) -> Result<Value> {
        self.torrent_contexts.reap().await?;
        let directory = self.catalogue.sources.store.root.join("ed2k-cache");
        let settings = self.catalogue.sources.store.settings()?;
        let servers = crate::storage::ed2k_servers(&settings["ed2kServers"])?;
        let engine = if servers.is_empty() {
            super::ed2k::Ed2kEngine::open(address, &directory, owner.clone()).await
        } else {
            super::ed2k::Ed2kEngine::open_with_options(
                address,
                &directory,
                owner.clone(),
                super::ed2k::Ed2kOptions { servers },
            )
            .await
        }
        .context("native_protocol: Rust eD2k 打开失败")?;
        self.torrent_contexts
            .insert_engine(Engine::Ed2k(engine), owner, elapsed_ms)
    }

    pub fn torrent_source(
        &self,
        address: &str,
        proxy: &MediaProxy,
        session: &str,
        owner: &CancellationToken,
    ) -> Result<Option<String>> {
        let Some((id, file, ext)) = token(address)? else {
            return Ok(None);
        };
        ensure!(
            !owner.is_cancelled() && !proxy.cancel.is_cancelled(),
            "Torrent 播放器已关闭"
        );
        ensure!(
            !session.is_empty()
                && session.len() <= 64
                && session.bytes().all(|byte| byte.is_ascii_graphic()),
            "Torrent 播放器会话无效"
        );
        let mut entries = self
            .torrent_contexts
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 会话锁异常"))?;
        TorrentContexts::prune(&mut entries);
        let context = entries
            .contexts
            .get(&id)
            .cloned()
            .context("Torrent 本地会话已关闭")?;
        ensure!(
            context
                .engine
                .file(file)
                .is_some_and(|entry| entry.playable && extension(entry.name) == ext),
            "Torrent 文件不存在"
        );
        for grant in entries
            .grants
            .values()
            .filter(|grant| grant.session == session)
        {
            grant.cancel.cancel();
        }
        TorrentContexts::prune(&mut entries);
        ensure!(entries.grants.len() < 8, "Torrent 播放授权超过预算");
        let key = uuid::Uuid::new_v4().to_string();
        entries.grants.insert(
            key.clone(),
            Grant {
                context,
                file,
                session: session.to_owned(),
                cancel: owner.child_token(),
            },
        );
        Ok(Some(format!("{}&download={key}", proxy.url(address))))
    }

    pub fn release_torrent_session(&self, session: &str) -> Result<()> {
        let mut entries = self
            .torrent_contexts
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Torrent 会话锁异常"))?;
        for grant in entries
            .grants
            .values()
            .filter(|grant| grant.session == session)
        {
            grant.cancel.cancel();
        }
        TorrentContexts::prune(&mut entries);
        Ok(())
    }

    pub async fn shutdown_torrents(&self) -> Result<()> {
        self.torrent_contexts.shutdown().await
    }
}

async fn chunk(
    reader: &mut Take<Stream>,
    grant: &Grant,
    proxy: &CancellationToken,
) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; 64 * 1024];
    let count = tokio::select! { biased;
        _ = grant.cancel.cancelled() => return Err(io::Error::new(io::ErrorKind::Interrupted, "下载播放会话已关闭")),
        _ = grant.context.owner.cancelled() => return Err(io::Error::new(io::ErrorKind::Interrupted, "下载解析会话已关闭")),
        _ = proxy.cancelled() => return Err(io::Error::new(io::ErrorKind::Interrupted, "Torrent 本地代理已关闭")),
        result = tokio::time::timeout(Duration::from_secs(30), reader.read(&mut bytes)) => result.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Torrent 读取超时"))??,
    };
    bytes.truncate(count);
    Ok(bytes)
}

fn check_stream_grant(grant: &Grant, proxy: &CancellationToken) -> io::Result<()> {
    if grant.cancel.is_cancelled() || grant.context.owner.is_cancelled() || proxy.is_cancelled() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "下载播放授权已撤销",
        ));
    }
    Ok(())
}

pub(super) async fn proxy(
    state: &ProxyState,
    address: &str,
    key: Option<&str>,
    method: &axum::http::Method,
    headers: &HeaderMap,
) -> Result<Response> {
    let (id, file, ext) = token(address)?.context("Torrent 媒体上下文缺失")?;
    let mut response = Response::builder()
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            "Content-Length,Content-Range,Accept-Ranges",
        );
    let grant = match key {
        Some(key) => state.media.torrent_contexts.grant(&id, file, key)?,
        None => None,
    };
    let Some(grant) = grant else {
        return Ok(response.status(StatusCode::NOT_FOUND).body(Body::empty())?);
    };
    let entry = grant
        .context
        .engine
        .file(file)
        .filter(|entry| entry.playable && extension(entry.name) == ext)
        .context("Torrent 文件不存在")?;
    let size = entry.length;
    let range = headers.get(header::RANGE);
    let (start, end) = if let Some(value) = range {
        match value
            .to_str()
            .ok()
            .and_then(|value| local_file::byte_range(value, size))
            .filter(|_| headers.get_all(header::RANGE).iter().count() == 1)
        {
            Some(value) => value,
            None => {
                return Ok(response
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                    .body(Body::empty())?);
            }
        }
    } else {
        (0, size - 1)
    };
    let length = end - start + 1;
    response = response.header(header::CONTENT_LENGTH, length).header(
        header::CONTENT_TYPE,
        match ext.as_str() {
            "mp4" | "m4v" => "video/mp4",
            "webm" => "video/webm",
            "mkv" => "video/x-matroska",
            "ts" | "m2ts" | "mts" => "video/mp2t",
            "flv" => "video/x-flv",
            _ => "application/octet-stream",
        },
    );
    if range.is_some() {
        response = response
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
    }
    if *method == axum::http::Method::HEAD {
        return Ok(response.body(Body::empty())?);
    }
    ensure!(
        *method == axum::http::Method::GET,
        "Torrent 本地代理方法无效"
    );
    let mut reader = grant.context.engine.open_stream(file).await?;
    reader.seek(SeekFrom::Start(start)).await?;
    let mut reader = reader.take(length);
    // A metadata response is not evidence that a peer supplied a verified piece.
    let first = chunk(&mut reader, &grant, &state.cancel).await?;
    ensure!(!first.is_empty(), "Torrent 首块数据为空");
    let body = stream::try_unfold(
        (reader, Some(first), grant, state.cancel.clone()),
        |(mut reader, first, grant, proxy)| async move {
            let bytes = match first {
                Some(bytes) => bytes,
                None => chunk(&mut reader, &grant, &proxy).await?,
            };
            check_stream_grant(&grant, &proxy)?;
            if bytes.is_empty() {
                if reader.limit() != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Torrent 文件提前结束",
                    ));
                }
                return Ok(None);
            }
            Ok(Some((bytes, (reader, None, grant, proxy))))
        },
    );
    Ok(response.body(Body::from_stream(body))?)
}

#[cfg(test)]
mod tests {
    use super::super::ed2k::tests::{Damage, FIXTURE_LOCK, link, peer_fixture};
    use super::*;
    use crate::{catalogue::Catalogue, sources::Sources, storage::Store};
    use librqbit::{AddTorrent, AddTorrentOptions, Session, SessionOptions};

    fn test_media(root: &std::path::Path) -> Result<Arc<Media>> {
        let store = Arc::new(Store::open(root)?);
        let sources = Arc::new(Sources::new(store)?);
        Ok(Arc::new(Media::new(Arc::new(Catalogue::new(sources)))?))
    }

    async fn automatic_cleanup(media: &Media, cache: &std::path::Path) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let empty = {
                    let entries = media.torrent_contexts.0.lock().unwrap();
                    entries.contexts.is_empty()
                        && entries.retired.is_empty()
                        && entries.grants.is_empty()
                };
                if empty && std::fs::read_dir(cache)?.next().is_none() {
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .context("owner cancellation did not reclaim its context and cache")?
    }

    async fn ed2k_budget_reusable(cache: &std::path::Path) -> Result<()> {
        let content = Arc::new(vec![17; 32]);
        let (first_source, first_peer) = peer_fixture(content.clone(), Damage::None).await;
        let (second_source, second_peer) = peer_fixture(content.clone(), Damage::None).await;
        let first = super::super::ed2k::Ed2kEngine::open(
            &link(&content, Some(first_source)),
            cache,
            CancellationToken::new(),
        )
        .await?;
        let second = super::super::ed2k::Ed2kEngine::open(
            &link(&content, Some(second_source)),
            cache,
            CancellationToken::new(),
        )
        .await?;
        let first_cleaned = first.shutdown().await;
        let second_cleaned = second.shutdown().await;
        first_cleaned?;
        second_cleaned?;
        tokio::time::timeout(Duration::from_secs(3), first_peer).await??;
        tokio::time::timeout(Duration::from_secs(3), second_peer).await??;
        Ok(())
    }

    fn grant_key(local: &str) -> Result<String> {
        Ok(url::Url::parse(local)?
            .query_pairs()
            .find(|(key, _)| key == "download")
            .context("download grant query")?
            .1
            .into_owned())
    }

    #[test]
    fn tokens_are_canonical_and_never_contain_peer_or_filesystem_addresses() {
        let id = uuid::Uuid::new_v4();
        let address = format!("https://{HOST}{PREFIX}{id}/2.mp4");
        assert_eq!(
            token(&address).unwrap(),
            Some((id.to_string(), 2, "mp4".to_owned()))
        );
        for address in [
            format!("https://{HOST}{PREFIX}{id}/02.mp4"),
            format!("https://{HOST}{PREFIX}{id}/2.mp4?peer=private"),
            format!("http://{HOST}{PREFIX}{id}/2.mp4"),
            format!("https://user@{HOST}{PREFIX}{id}/2.mp4"),
            format!("https://{HOST}{PREFIX}{id}/2.MP4"),
        ] {
            assert!(token(&address).is_err(), "{address}");
        }
        assert!(token("https://media.invalid/video.mp4").unwrap().is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn real_torrent_files_require_selection_and_proxy_verified_ranges_with_revocable_grants()
    -> Result<()> {
        let _serial = super::super::torrent::TEST_ENGINE_LOCK.lock().await;
        let seed_root = tempfile::tempdir()?;
        let data_root = tempfile::tempdir()?;
        let cache_root = tempfile::tempdir()?;
        let content = (0..70_123)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        std::fs::write(seed_root.path().join("first.mp4"), &content)?;
        std::fs::write(
            seed_root.path().join("second.mkv"),
            b"a second real peer file",
        )?;
        std::fs::write(
            seed_root.path().join("readme.txt"),
            b"visible non-media file",
        )?;
        let metadata = librqbit::create_torrent(
            seed_root.path(),
            librqbit::CreateTorrentOptions {
                name: None,
                piece_length: Some(16 * 1024),
            },
        )
        .await?;
        let bytes = metadata.as_bytes()?;
        let seed = Session::new_with_opts(
            seed_root.path().to_owned(),
            SessionOptions {
                disable_dht: true,
                disable_dht_persistence: true,
                persistence: None,
                listen_port_range: Some(45_300..45_400),
                enable_upnp_port_forwarding: false,
                ..Default::default()
            },
        )
        .await?;
        let operation = async {
            let seeded = seed
                .add_torrent(
                    AddTorrent::from_bytes(bytes.clone()),
                    Some(AddTorrentOptions {
                        overwrite: true,
                        output_folder: Some(seed_root.path().to_string_lossy().into_owned()),
                        ..Default::default()
                    }),
                )
                .await?
                .into_handle()
                .context("seed handle")?;
            seeded.wait_until_completed().await?;
            let peer = std::net::SocketAddr::from((
                [127, 0, 0, 1],
                seed.tcp_listen_port().context("seed port")?,
            ));
            let owner = CancellationToken::new();
            let engine = super::super::torrent::TorrentEngine::open_bytes(
                bytes.to_vec(),
                cache_root.path(),
                owner.clone(),
                Some(vec![peer]),
            )
            .await?;
            let store = Arc::new(Store::open(data_root.path())?);
            let sources = Arc::new(Sources::new(store)?);
            let media = Arc::new(Media::new(Arc::new(Catalogue::new(sources)))?);
            let result = media.torrent_contexts.insert(engine, &owner, 0)?;
            let proxy = media.start_proxy().await?;
            let operation = async {
                assert_eq!(result["url"], "");
                assert_eq!(result["selectionRequired"], true);
                assert_eq!(result["decodeVerified"], false);
                assert_eq!(result["torrentFiles"].as_array().unwrap().len(), 3);
                let variants = playback_variants(&result)?;
                assert_eq!(variants.len(), 2);
                let first = variants
                    .iter()
                    .find(|entry| entry["name"] == "first.mp4")
                    .context("file selection")?;
                let second = variants
                    .iter()
                    .find(|entry| entry["name"] == "second.mkv")
                    .context("second file selection")?;
                let client = reqwest::Client::builder()
                    .no_proxy()
                    .timeout(Duration::from_secs(10))
                    .build()?;
                let address = s(first, "url");
                assert_eq!(
                    client.get(proxy.url(&address)).send().await?.status(),
                    StatusCode::NOT_FOUND
                );
                let stage = CancellationToken::new();
                let local = media
                    .torrent_source(&address, &proxy, "file-one", &stage)?
                    .context("local grant")?;
                let response = client.head(&local).send().await?;
                assert_eq!(response.status(), StatusCode::OK);
                assert_eq!(
                    response.headers()[header::CONTENT_LENGTH]
                        .to_str()?
                        .parse::<u64>()?,
                    content.len() as u64
                );
                assert!(response.bytes().await?.is_empty());
                let response = client
                    .get(&local)
                    .header(header::RANGE, "bytes=16380-32800")
                    .send()
                    .await?;
                assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
                assert_eq!(
                    response.headers()[header::CONTENT_RANGE],
                    format!("bytes 16380-32800/{}", content.len())
                );
                assert_eq!(response.bytes().await?.as_ref(), &content[16380..32801]);
                let response = client
                    .get(&local)
                    .header(header::RANGE, "bytes=-19")
                    .send()
                    .await?;
                assert_eq!(
                    response.bytes().await?.as_ref(),
                    &content[content.len() - 19..]
                );
                for range in ["bytes=999999-", "bytes=0-1,4-5", "bytes=-0"] {
                    assert_eq!(
                        client
                            .get(&local)
                            .header(header::RANGE, range)
                            .send()
                            .await?
                            .status(),
                        StatusCode::RANGE_NOT_SATISFIABLE
                    );
                }
                let key = url::Url::parse(&local)?
                    .query_pairs()
                    .find(|(key, _)| key == "download")
                    .context("grant query")?
                    .1
                    .into_owned();
                assert_eq!(
                    client
                        .get(format!("{}&download={key}", proxy.url(&s(second, "url"))))
                        .send()
                        .await?
                        .status(),
                    StatusCode::NOT_FOUND
                );
                assert_eq!(
                    client
                        .get(format!("{local}&native=fake"))
                        .send()
                        .await?
                        .status(),
                    StatusCode::BAD_GATEWAY
                );
                media.release_torrent_session("file-one")?;
                assert_eq!(
                    client.get(&local).send().await?.status(),
                    StatusCode::NOT_FOUND
                );
                let stage_two = CancellationToken::new();
                let second_local = media
                    .torrent_source(&s(second, "url"), &proxy, "file-two", &stage_two)?
                    .context("second grant")?;
                assert_eq!(
                    client
                        .get(&second_local)
                        .send()
                        .await?
                        .bytes()
                        .await?
                        .as_ref(),
                    b"a second real peer file"
                );
                owner.cancel();
                automatic_cleanup(&media, cache_root.path()).await?;
                assert_eq!(
                    client.get(&second_local).send().await?.status(),
                    StatusCode::NOT_FOUND
                );
                let probe_owner = CancellationToken::new();
                let first_probe = super::super::torrent::TorrentEngine::open_bytes(
                    bytes.to_vec(),
                    cache_root.path(),
                    probe_owner.clone(),
                    Some(vec![peer]),
                )
                .await?;
                let second_probe = super::super::torrent::TorrentEngine::open_bytes(
                    bytes.to_vec(),
                    cache_root.path(),
                    probe_owner,
                    Some(vec![peer]),
                )
                .await?;
                first_probe.shutdown().await?;
                second_probe.shutdown().await?;
                Ok::<_, anyhow::Error>(())
            }
            .await;
            let cleaned = media.shutdown_torrents().await;
            drop(proxy);
            operation?;
            cleaned?;
            ensure!(
                std::fs::read_dir(cache_root.path())?.next().is_none(),
                "Torrent cache remained"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        seed.stop().await;
        operation
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ed2k_context_proxies_verified_ranges_with_revocable_opaque_grants() -> Result<()> {
        let _serial = FIXTURE_LOCK.lock().await;
        for spider_entry in [false, true] {
            let data_root = tempfile::tempdir()?;
            if spider_entry {
                Store::open(data_root.path())?.write("sources", &json!([{
                    "id":"ed2k-fixture","enabled":true,"url":"https://context.invalid/config",
                    "raw":{"sites":[{"key":"xunlei","api":"csp_Xunlei8","ext":"https://context.invalid/"}]}
                }]))?;
            }
            let media = test_media(data_root.path())?;
            let site_key = if spider_entry {
                let site = media
                    .catalogue
                    .sources
                    .sites()?
                    .into_iter()
                    .find(|site| s(site, "api") == "csp_Xunlei8")
                    .context("Xunlei8 site")?;
                Some(s(&site, "key"))
            } else {
                None
            };
            let content = Arc::new(
                (0..70_123)
                    .map(|index| (index % 251) as u8)
                    .collect::<Vec<_>>(),
            );
            let (source, peer) = peer_fixture(content.clone(), Damage::None).await;
            let owner = CancellationToken::new();
            let input = link(&content, Some(source));
            let raw = if let Some(key) = site_key {
                crate::spider::make_url(&key, "迅雷电影天堂", &input)
            } else {
                input
            };
            let resolved = media.resolve(&raw, &json!({}), &owner).await?;
            let local_proxy = media.start_proxy().await?;
            let operation = async {
                assert_eq!(resolved["kind"], "ed2k");
                assert_eq!(resolved["selectionKind"], "file");
                assert_eq!(resolved["selectionRequired"], false);
                assert_eq!(resolved["decodeVerified"], false);
                assert_eq!(resolved["urls"].as_array().unwrap().len(), 1);
                let address = s(&resolved, "url");
                assert!(address.starts_with(&format!("https://{HOST}{PREFIX}")));
                assert!(!address.contains(&source.to_string()));
                assert_eq!(token(&address)?.context("opaque token")?.1, 0);
                let client = reqwest::Client::builder()
                    .no_proxy()
                    .timeout(Duration::from_secs(5))
                    .build()?;
                assert_eq!(
                    client.get(local_proxy.url(&address)).send().await?.status(),
                    StatusCode::NOT_FOUND
                );
                let stage = CancellationToken::new();
                let local = media
                    .torrent_source(&address, &local_proxy, "ed2k-first", &stage)?
                    .context("eD2k grant")?;
                let response = client
                    .head(&local)
                    .header(header::RANGE, "bytes=13-27")
                    .send()
                    .await?;
                assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
                assert_eq!(response.headers()[header::CONTENT_LENGTH], "15");
                assert_eq!(
                    response.headers()[header::CONTENT_RANGE],
                    format!("bytes 13-27/{}", content.len())
                );
                assert!(response.bytes().await?.is_empty());
                let response = client
                    .get(&local)
                    .header(header::RANGE, "bytes=16380-32800")
                    .send()
                    .await?;
                assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
                assert_eq!(response.bytes().await?.as_ref(), &content[16380..32801]);
                let response = client
                    .get(&local)
                    .header(header::RANGE, "bytes=-19")
                    .send()
                    .await?;
                assert_eq!(
                    response.bytes().await?.as_ref(),
                    &content[content.len() - 19..]
                );
                assert_eq!(
                    client
                        .get(&local)
                        .header(header::RANGE, "bytes=0-1,4-5")
                        .send()
                        .await?
                        .status(),
                    StatusCode::RANGE_NOT_SATISFIABLE
                );
                let wrong_file = address.replace("/0.mp4", "/1.mp4");
                assert_eq!(
                    client
                        .get(format!(
                            "{}&download={}",
                            local_proxy.url(&wrong_file),
                            grant_key(&local)?
                        ))
                        .send()
                        .await?
                        .status(),
                    StatusCode::NOT_FOUND
                );
                stage.cancel();
                assert_eq!(
                    client.get(&local).send().await?.status(),
                    StatusCode::NOT_FOUND
                );
                let next_stage = CancellationToken::new();
                let next = media
                    .torrent_source(&address, &local_proxy, "ed2k-next", &next_stage)?
                    .context("new grant")?;
                media.release_torrent_session("ed2k-next")?;
                assert_eq!(
                    client.get(&next).send().await?.status(),
                    StatusCode::NOT_FOUND
                );
                let last = media
                    .torrent_source(&address, &local_proxy, "ed2k-last", &next_stage)?
                    .context("owner grant")?;
                owner.cancel();
                automatic_cleanup(&media, &data_root.path().join("ed2k-cache")).await?;
                ed2k_budget_reusable(&data_root.path().join("ed2k-cache")).await?;
                assert_eq!(
                    client.get(&last).send().await?.status(),
                    StatusCode::NOT_FOUND
                );
                Ok::<_, anyhow::Error>(())
            }
            .await;
            let cleaned = media.shutdown_torrents().await;
            drop(local_proxy);
            let stopped = tokio::time::timeout(Duration::from_secs(3), peer).await;
            operation?;
            cleaned?;
            stopped.context("eD2k peer did not stop")??;
            ensure!(
                std::fs::read_dir(data_root.path().join("ed2k-cache"))?
                    .next()
                    .is_none(),
                "eD2k cache remained"
            );
        }
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ed2k_context_revocation_discards_an_already_prefetched_response() -> Result<()> {
        let _serial = FIXTURE_LOCK.lock().await;
        for revocation in 0..4 {
            let root = tempfile::tempdir()?;
            let content = Arc::new(vec![29; 70_123]);
            let (source, peer) = peer_fixture(content.clone(), Damage::None).await;
            let owner = CancellationToken::new();
            let stage = CancellationToken::new();
            let media = test_media(root.path())?;
            let resolved = media
                .ed2k_result(&link(&content, Some(source)), &owner, 0)
                .await?;
            let local_proxy = media.start_proxy().await?;
            let address = s(&resolved, "url");
            let local = media
                .torrent_source(&address, &local_proxy, "prefetched", &stage)?
                .context("prefetched grant")?;
            let key = grant_key(&local)?;
            let state = ProxyState {
                media: media.clone(),
                base: local_proxy.base.clone(),
                cancel: local_proxy.cancel.clone(),
            };
            let operation = async {
                let response = proxy(
                    &state,
                    &address,
                    Some(&key),
                    &axum::http::Method::GET,
                    &HeaderMap::new(),
                )
                .await?;
                assert_eq!(response.status(), StatusCode::OK);
                match revocation {
                    0 => media.release_torrent_session("prefetched")?,
                    1 => stage.cancel(),
                    2 => owner.cancel(),
                    _ => state.cancel.cancel(),
                }
                tokio::time::timeout(Duration::from_secs(2), async {
                    let mut body = response.into_body().into_data_stream();
                    while let Some(chunk) = body.next().await {
                        match chunk {
                            Ok(bytes) => ensure!(
                                bytes.is_empty(),
                                "revoked response yielded {} prefetched bytes",
                                bytes.len()
                            ),
                            Err(_) => break,
                        }
                    }
                    Ok::<_, anyhow::Error>(())
                })
                .await
                .context("revoked response body did not stop")??;
                if revocation == 2 {
                    automatic_cleanup(&media, &root.path().join("ed2k-cache")).await?;
                }
                Ok::<_, anyhow::Error>(())
            }
            .await;
            let cleaned = media.shutdown_torrents().await;
            drop(local_proxy);
            let stopped = tokio::time::timeout(Duration::from_secs(3), peer).await;
            operation?;
            cleaned?;
            stopped??;
        }
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ed2k_context_waits_for_verified_first_chunk_and_cancels_pending_reads() -> Result<()> {
        use std::future::Future as _;
        let _serial = FIXTURE_LOCK.lock().await;
        for damage in [Damage::Data, Damage::StallData] {
            let data_root = tempfile::tempdir()?;
            let content = Arc::new(vec![42; 70_123]);
            let (source, peer) = peer_fixture(content.clone(), damage).await;
            let owner = CancellationToken::new();
            let media = test_media(data_root.path())?;
            let resolved = media
                .ed2k_result(&link(&content, Some(source)), &owner, 0)
                .await?;
            let local_proxy = media.start_proxy().await?;
            let stage = CancellationToken::new();
            let address = s(&resolved, "url");
            let local = media
                .torrent_source(&address, &local_proxy, "ed2k-pending", &stage)?
                .context("pending grant")?;
            let key = grant_key(&local)?;
            let state = ProxyState {
                media: media.clone(),
                base: local_proxy.base.clone(),
                cancel: local_proxy.cancel.clone(),
            };
            let headers = HeaderMap::new();
            let operation = async {
                let head = proxy(
                    &state,
                    &address,
                    Some(&key),
                    &axum::http::Method::HEAD,
                    &headers,
                )
                .await?;
                assert_eq!(head.status(), StatusCode::OK);
                let method = axum::http::Method::GET;
                let mut pending = Box::pin(proxy(&state, &address, Some(&key), &method, &headers));
                if matches!(damage, Damage::StallData) {
                    let completed = std::future::poll_fn(|cx| match pending.as_mut().poll(cx) {
                        Poll::Pending => Poll::Ready(false),
                        Poll::Ready(_) => Poll::Ready(true),
                    })
                    .await;
                    assert!(!completed, "GET responded before a verified part arrived");
                    stage.cancel();
                }
                assert!(
                    tokio::time::timeout(Duration::from_secs(3), pending)
                        .await
                        .context("pending eD2k GET did not stop")?
                        .is_err(),
                    "GET returned headers for unverified data"
                );
                Ok::<_, anyhow::Error>(())
            }
            .await;
            let cleaned = media.shutdown_torrents().await;
            drop(local_proxy);
            let stopped = tokio::time::timeout(Duration::from_secs(3), peer).await;
            operation?;
            cleaned?;
            stopped.context("damaged eD2k peer did not stop")??;
            ensure!(
                std::fs::read_dir(data_root.path().join("ed2k-cache"))?
                    .next()
                    .is_none(),
                "unverified eD2k cache remained"
            );
        }
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ed2k_context_shutdown_joins_inflight_reap_and_shutdown() -> Result<()> {
        use std::future::Future as _;
        let _serial = FIXTURE_LOCK.lock().await;
        for reaping in [true, false] {
            let root = tempfile::tempdir()?;
            let content = Arc::new(vec![31; 32]);
            let (source, peer) = peer_fixture(content.clone(), Damage::None).await;
            let owner = CancellationToken::new();
            let engine = super::super::ed2k::Ed2kEngine::open(
                &link(&content, Some(source)),
                root.path(),
                owner.clone(),
            )
            .await?;
            let context = Arc::new(Context::new(Engine::Ed2k(engine), owner));
            let contexts = TorrentContexts::default();
            contexts.0.lock().unwrap().retired.push(context.clone());
            let held = context.cleanup.lock().await;
            let mut first = Box::pin(async {
                if reaping {
                    contexts.reap().await
                } else {
                    contexts.shutdown().await
                }
            });
            let first_polled =
                std::future::poll_fn(|cx| Poll::Ready(first.as_mut().poll(cx))).await;
            let retained = contexts.0.lock().unwrap().retired.len();
            let mut closing = Box::pin(contexts.shutdown());
            let closing_polled =
                std::future::poll_fn(|cx| Poll::Ready(closing.as_mut().poll(cx))).await;
            let first_pending = first_polled.is_pending();
            let closing_pending = closing_polled.is_pending();
            drop(held);
            tokio::time::timeout(Duration::from_secs(3), async {
                match first_polled {
                    Poll::Pending => first.await,
                    Poll::Ready(result) => result,
                }?;
                match closing_polled {
                    Poll::Pending => closing.await,
                    Poll::Ready(result) => result,
                }?;
                Ok::<_, anyhow::Error>(())
            })
            .await
            .context("concurrent eD2k cleanup did not finish")??;
            tokio::time::timeout(Duration::from_secs(3), peer)
                .await
                .context("concurrent cleanup left its eD2k peer running")??;
            assert!(first_pending, "first cleanup did not wait for its context");
            assert_eq!(retained, 1, "in-flight cleanup left the registry");
            assert!(closing_pending, "shutdown skipped an in-flight cleanup");
            let entries = contexts.0.lock().unwrap();
            assert!(entries.contexts.is_empty());
            assert!(entries.grants.is_empty());
            assert!(entries.retired.is_empty());
            ensure!(
                std::fs::read_dir(root.path())?.next().is_none(),
                "concurrent cleanup left its eD2k cache"
            );
        }
        Ok(())
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ed2k_context_cleanup_awaits_all_and_retains_failed_contexts_for_retry() -> Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        let _serial = FIXTURE_LOCK.lock().await;
        for closing in [false, true] {
            let root = tempfile::tempdir()?;
            let first_root = root.path().join("first");
            let second_root = root.path().join("second");
            let content = Arc::new(vec![23; 32]);
            let (first_source, first_peer) = peer_fixture(content.clone(), Damage::None).await;
            let (second_source, second_peer) = peer_fixture(content.clone(), Damage::None).await;
            let owner = CancellationToken::new();
            let first = super::super::ed2k::Ed2kEngine::open(
                &link(&content, Some(first_source)),
                &first_root,
                owner.clone(),
            )
            .await?;
            let second = super::super::ed2k::Ed2kEngine::open(
                &link(&content, Some(second_source)),
                &second_root,
                owner.clone(),
            )
            .await?;
            let first_cache = std::fs::read_dir(&first_root)?
                .next()
                .context("first cache")??
                .path();
            let held = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(3)
                .open(first_cache.join("verified.part"))?;
            let contexts = TorrentContexts::default();
            contexts.0.lock().unwrap().retired = vec![
                Arc::new(Context::new(Engine::Ed2k(first), owner.clone())),
                Arc::new(Context::new(Engine::Ed2k(second), owner.clone())),
            ];
            let failure = if closing {
                contexts.shutdown().await
            } else {
                contexts.reap().await
            };
            assert!(failure.is_err(), "locked cache unexpectedly removed");
            assert_eq!(contexts.0.lock().unwrap().retired.len(), 1);
            ensure!(
                std::fs::read_dir(&second_root)?.next().is_none(),
                "later context was not awaited after first failure"
            );
            tokio::time::timeout(Duration::from_secs(3), first_peer)
                .await
                .context("first peer remained")??;
            tokio::time::timeout(Duration::from_secs(3), second_peer)
                .await
                .context("second peer remained")??;
            drop(held);
            contexts.reap().await?;
            assert!(contexts.0.lock().unwrap().retired.is_empty());
            ensure!(
                std::fs::read_dir(&first_root)?.next().is_none(),
                "failed cache was not retried"
            );
        }
        Ok(())
    }
}
