use super::*;
use std::io::Cursor;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

#[test]
fn short_reads_and_writes_advance_the_offset_and_buffer() -> Result<()> {
    struct ShortIo(Cursor<Vec<u8>>);
    impl Read for ShortIo {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            let count = bytes.len().min(2);
            Read::read(&mut self.0, &mut bytes[..count])
        }
    }
    impl Write for ShortIo {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            Write::write(&mut self.0, &bytes[..bytes.len().min(2)])
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl Seek for ShortIo {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            Seek::seek(&mut self.0, position)
        }
    }
    let mut file = ShortIo(Cursor::new(vec![0; 16]));
    write_at(&mut file, 3, b"abcdefgh")?;
    let mut actual = [0; 8];
    read_at(&mut file, 3, &mut actual)?;
    assert_eq!(&actual, b"abcdefgh");
    assert_eq!(&file.0.get_ref()[..3], &[0; 3]);
    assert!(read_at(&mut file, 14, &mut actual).is_err());
    Ok(())
}

#[test]
fn metadata_preflight_rejects_unbounded_or_malformed_bencode() {
    assert!(validate_bencode(b"d4:infod6:lengthi1e4:name5:a.mp412:piece lengthi16384e6:pieces20:01234567890123456789ee").is_ok());
    for value in [
        b"999999999999999999999999999999:x".as_slice(),
        b"d1:ae",
        b"i1ee",
        b"d1:ali1eeee",
    ] {
        assert!(validate_bencode(value).is_err());
    }
    let mut nested = vec![b'l'; MAX_BENCODE_DEPTH + 1];
    nested.extend(std::iter::repeat_n(b'e', MAX_BENCODE_DEPTH + 1));
    assert!(validate_bencode(&nested).is_err());
}

#[test]
fn logical_paths_reject_traversal_devices_and_alternate_streams() {
    for path in [
        "../film.mp4",
        "/film.mp4",
        "C:\\film.mp4",
        "a/../film.mp4",
        "a\\..\\film.mp4",
        "film.mp4:payload",
        "CON.mp4",
        "a/film.mp4.",
    ] {
        assert!(validate_name(Path::new(path)).is_err(), "{path}");
    }
    assert!(validate_name(Path::new("Season 1/01.mkv")).is_ok());
}

#[test]
fn reservations_count_whole_torrents_and_release_after_cleanup() -> Result<()> {
    let budget = Arc::new(Budget::default());
    let first = budget.acquire()?;
    first.reserve(MAX_CACHE_BYTES)?;
    let second = budget.acquire()?;
    assert!(second.reserve(1).is_err());
    assert!(budget.acquire().is_err());
    drop(first);
    second.reserve(1024)?;
    drop(second);
    assert_eq!(*budget.state.lock().unwrap(), (0, 0));
    Ok(())
}

#[test]
fn cache_storage_is_flat_bounded_and_revoked() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cancel = CancellationToken::new();
    let lease = Arc::new(Budget::default()).acquire()?;
    let cache = CacheDirectory::create(root.path(), cancel.clone(), lease)?;
    cache.reserve(8)?;
    let plan = vec![FilePlan {
        length: 8,
        padding: false,
    }];
    let storage = PrivateStorage::create(cache.clone(), plan.clone())?;
    storage.initialize(&plan)?;
    storage.pwrite_all(0, 2, b"abcd")?;
    let mut actual = [0; 4];
    storage.pread_exact(0, 2, &mut actual)?;
    assert_eq!(&actual, b"abcd");
    assert!(storage.pwrite_all(0, 7, b"xx").is_err());
    assert!(storage.pread_exact(0, u64::MAX, &mut actual).is_err());
    assert!(storage.ensure_file_length(0, 9).is_err());
    let moved = storage.take()?;
    assert!(storage.pread_exact(0, 2, &mut actual).is_err());
    moved.pread_exact(0, 2, &mut actual)?;
    cancel.cancel();
    assert!(moved.pread_exact(0, 2, &mut actual).is_err());
    cache.cleanup()?;
    assert!(!cache.path.exists());
    assert_eq!(std::fs::read_dir(root.path())?.count(), 0);
    Ok(())
}

#[cfg(windows)]
#[test]
fn cache_accepts_a_regular_windows_directory() -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    let root = tempfile::tempdir()?;
    assert_eq!(
        std::fs::symlink_metadata(root.path())?.file_attributes() & 0x400,
        0
    );
    assert!(safe_directory(root.path()).is_ok());
    Ok(())
}

#[test]
fn file_listing_preserves_all_files_and_rejects_unsafe_metadata() -> Result<()> {
    let mut info = librqbit::TorrentMetaV1Info {
        name: Some(b"first.mp4".to_vec().into()),
        length: Some(1),
        piece_length: 16 * 1024,
        pieces: vec![0; 20].into(),
        ..Default::default()
    };
    let (files, _, total) = validate_files(&info)?;
    assert_eq!(files[0].name, "first.mp4");
    assert_eq!(total, 1);
    info.piece_length = MAX_PIECE_BYTES * 2;
    assert!(validate_files(&info).is_err());
    info.piece_length = 16 * 1024;
    info.length = Some(MAX_CACHE_BYTES + 1);
    assert!(validate_files(&info).is_err());
    info.length = Some(1);
    info.attr = Some(b"l".to_vec().into());
    assert!(validate_files(&info).is_err());
    info.attr = None;
    info.length = None;
    info.files = Some(
        (0..65)
            .map(|id| librqbit::TorrentMetaV1File {
                length: 1,
                path: vec![format!("{id}.mp4").into_bytes().into()],
                attr: None,
                sha1: None,
                symlink_path: None,
            })
            .collect(),
    );
    assert!(validate_files(&info).is_err());
    info.files.as_mut().unwrap()[64].path = vec![b"readme.txt".to_vec().into()];
    let (files, _, _) = validate_files(&info)?;
    assert_eq!(files.len(), 65);
    assert_eq!(files.iter().filter(|file| file.playable).count(), 64);
    Ok(())
}

#[test]
fn piece_hash_count_remains_exact_at_full_piece_boundaries() -> Result<()> {
    for length in [16_383_u64, 16_384, 16_385, 32_768] {
        let hash_bytes = usize::try_from(length.div_ceil(16 * 1024) * 20)?;
        let mut info = librqbit::TorrentMetaV1Info {
            name: Some(b"verified.mp4".to_vec().into()),
            length: Some(length),
            piece_length: 16 * 1024,
            pieces: vec![0; hash_bytes].into(),
            ..Default::default()
        };
        assert_eq!(validate_files(&info)?.2, length);
        info.pieces = vec![0; hash_bytes + 20].into();
        assert!(validate_files(&info).is_err(), "接受额外空分片：{length}");
        info.pieces = vec![0; hash_bytes - 1].into();
        assert!(validate_files(&info).is_err(), "接受截断分片哈希：{length}");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn localhost_magnet_resolves_real_files_streams_seeks_and_cleans_up() -> Result<()> {
    let _serial = TEST_ENGINE_LOCK.lock().await;
    tokio::time::timeout(Duration::from_secs(40), async {
        let seed_root = tempfile::tempdir()?;
        let cache_root = tempfile::tempdir()?;
        let content: Vec<u8> = (0..196_713).map(|i| (i % 251) as u8).collect();
        std::fs::write(seed_root.path().join("first.mp4"), &content)?;
        std::fs::write(seed_root.path().join("second.mkv"), b"second real file")?;
        std::fs::write(seed_root.path().join("readme.txt"), b"not a media variant")?;
        let torrent = librqbit::create_torrent(
            seed_root.path(),
            librqbit::CreateTorrentOptions {
                name: None,
                piece_length: Some(16 * 1024),
            },
        )
        .await?;
        let seed_cancel = CancellationToken::new();
        let _seed_cancel = CancelOnDrop(seed_cancel.clone());
        let seed = Session::new_with_opts(
            seed_root.path().to_owned(),
            SessionOptions {
                disable_dht: true,
                disable_dht_persistence: true,
                persistence: None,
                listen_port_range: Some(45_200..45_300),
                enable_upnp_port_forwarding: false,
                cancellation_token: Some(seed_cancel),
                ..Default::default()
            },
        )
        .await?;
        let handle = seed
            .add_torrent(
                AddTorrent::from_bytes(torrent.as_bytes()?),
                Some(AddTorrentOptions {
                    overwrite: true,
                    output_folder: Some(seed_root.path().to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            )
            .await?
            .into_handle()
            .context("seed handle")?;
        handle.wait_until_completed().await?;
        let peer = SocketAddr::from(([127, 0, 0, 1], seed.tcp_listen_port().context("seed port")?));
        let magnet = format!("magnet:?xt=urn:btih:{}", handle.info_hash().as_string());
        let owner = CancellationToken::new();
        let opened =
            TorrentEngine::open(&magnet, cache_root.path(), owner.clone(), Some(vec![peer])).await;
        let engine = match opened {
            Ok(engine) => engine,
            Err(error) => {
                seed.stop().await;
                return Err(error);
            }
        };
        let result: Result<()> = async {
            assert_eq!(engine.files().len(), 3);
            assert_eq!(
                engine.files().iter().filter(|file| file.playable).count(),
                2
            );
            let file = engine
                .files()
                .iter()
                .find(|file| file.name == "first.mp4")
                .context("real file listing")?;
            assert_eq!(file.length, content.len() as u64);
            let mut stream = engine.open_stream(file.id).await?;
            stream.seek(SeekFrom::Start(16_380)).await?;
            let mut actual = vec![0; 65_555];
            stream.read_exact(&mut actual).await?;
            assert_eq!(actual, content[16_380..81_935]);
            stream.seek(SeekFrom::End(-19)).await?;
            let mut tail = Vec::new();
            stream.read_to_end(&mut tail).await?;
            assert_eq!(tail, content[content.len() - 19..]);
            owner.cancel();
            assert_eq!(
                stream.read(&mut [0]).await.unwrap_err().kind(),
                io::ErrorKind::ConnectionAborted
            );
            assert_eq!(
                stream.read_u8().await.unwrap_err().kind(),
                io::ErrorKind::ConnectionAborted
            );
            assert!(stream.seek(SeekFrom::Start(0)).await.is_err());
            drop(stream);
            Ok(())
        }
        .await;
        let cleanup = engine.shutdown().await;
        seed.stop().await;
        result?;
        cleanup?;
        assert_eq!(std::fs::read_dir(cache_root.path())?.count(), 0);
        Ok(())
    })
    .await
    .context("localhost torrent fixture timed out")?
}

struct HttpFixture {
    address: String,
    requests: Arc<Mutex<Vec<String>>>,
    cancel: CancellationToken,
    task: Option<tokio::task::JoinHandle<Result<()>>>,
}

impl HttpFixture {
    async fn start(respond: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static) -> Result<Self> {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let address = format!("http://{}", listener.local_addr()?);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let cancel = CancellationToken::new();
        let stopped = cancel.clone();
        let task = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! { biased;
                    _ = stopped.cancelled() => return Ok(()),
                    accepted = listener.accept() => accepted?,
                };
                let (mut stream, _) = accepted;
                let request = async {
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        ensure!(request.len() < 32 * 1024, "fixture HTTP headers too long");
                        let byte = stream.read_u8().await?;
                        request.push(byte);
                    }
                    let request = String::from_utf8(request)?;
                    seen.lock().unwrap().push(request.clone());
                    let response = respond(&request);
                    // Oversized-response clients may deliberately disconnect before the body.
                    let _ = stream.write_all(&response).await;
                    Ok::<_, anyhow::Error>(())
                };
                tokio::select! { biased;
                    _ = stopped.cancelled() => return Ok(()),
                    result = request => result?,
                }
            }
        });
        Ok(Self {
            address,
            requests,
            cancel,
            task: Some(task),
        })
    }

    async fn shutdown(mut self) -> Result<()> {
        self.cancel.cancel();
        self.task.take().context("fixture task")?.await??;
        Ok(())
    }
}

impl Drop for HttpFixture {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[tokio::test]
async fn http_metadata_is_bounded_and_scopes_source_headers_to_its_origin() -> Result<()> {
    let target = HttpFixture::start(|_| {
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nde".to_vec()
    })
    .await?;
    let other = target.address.clone();
    let source = HttpFixture::start(move |request| {
        if request.starts_with("GET /start ") {
            b"HTTP/1.1 302 Found\r\nLocation: /same\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
        } else if request.starts_with("GET /same ") {
            format!("HTTP/1.1 302 Found\r\nLocation: {other}/file.torrent\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
        } else if request.starts_with("GET /declared ") {
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", MAX_METADATA_BYTES + 1).into_bytes()
        } else if request.starts_with("GET /streamed ") {
            let mut response = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
            response.resize(response.len() + MAX_METADATA_BYTES + 1, b'x');
            response
        } else if request.starts_with("GET /loop ") {
            b"HTTP/1.1 302 Found\r\nLocation: /loop\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
        } else {
            b"HTTP/1.1 206 Partial Content\r\nContent-Length: 2\r\nContent-Range: bytes 0-1/2\r\nConnection: close\r\n\r\nde".to_vec()
        }
    }).await?;
    let cancel = CancellationToken::new();
    let headers = serde_json::json!({"User-Agent":"torrent-fixture", "Cookie":"source-only",
        "Authorization":"Bearer source-only", "X-Source-Token":"source-only",
        "Referer":"https://source.invalid/private"});
    let result = async {
        assert_eq!(
            fetch_metadata(
                url::Url::parse(&format!("{}/start", source.address))?,
                &headers,
                &cancel
            )
            .await?,
            b"de"
        );
        for request in source.requests.lock().unwrap().iter().take(2) {
            let request = request.to_ascii_lowercase();
            assert!(request.contains("user-agent: torrent-fixture"));
            assert!(request.contains("cookie: source-only"));
            assert!(request.contains("authorization: bearer source-only"));
        }
        {
            let requests = target.requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            let request = requests[0].to_ascii_lowercase();
            assert!(request.contains("user-agent: torrent-fixture"));
            for private in ["cookie:", "authorization:", "x-source-token:", "referer:"] {
                assert!(!request.contains(private), "{private}");
            }
        }
        for path in ["declared", "streamed", "loop", "partial"] {
            assert!(
                fetch_metadata(
                    url::Url::parse(&format!("{}/{path}", source.address))?,
                    &serde_json::Value::Null,
                    &cancel
                )
                .await
                .is_err(),
                "{path}"
            );
        }
        for headers in [
            serde_json::json!({"User-Agent":"bad\r\nCookie: injected"}),
            serde_json::json!({"Accept":"one","accept":"two"}),
        ] {
            assert!(metadata_headers(&headers, true).is_err());
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    source.shutdown().await?;
    target.shutdown().await?;
    result
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn corrupt_peer_piece_never_reaches_the_stream() -> Result<()> {
    use sha1::{Digest, Sha1};

    let _serial = TEST_ENGINE_LOCK.lock().await;
    tokio::time::timeout(Duration::from_secs(20), async {
        let cache_root = tempfile::tempdir()?;
        // The upstream creator appends SHA1(empty) at an exact piece boundary.
        let mut torrent = b"d4:infod6:lengthi16384e4:name12:verified.mp412:piece lengthi16384e6:pieces20:".to_vec();
        torrent.extend_from_slice(&Sha1::digest(vec![0x2a; 16 * 1024]));
        torrent.extend_from_slice(b"ee");
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let peer = listener.local_addr()?;
        let stop = CancellationToken::new();
        let stopped = stop.clone();
        let (sent, received) = tokio::sync::oneshot::channel();
        let peer_task = tokio::spawn(async move {
            let operation = async {
                let (mut socket, _) = listener.accept().await?;
                let mut handshake = [0; 68];
                socket.read_exact(&mut handshake).await?;
                ensure!(&handshake[..20] == b"\x13BitTorrent protocol", "fixture handshake");
                handshake[20..28].fill(0);
                handshake[48..68].fill(b'X');
                socket.write_all(&handshake).await?;
                socket.write_all(&[0, 0, 0, 2, 5, 0x80, 0, 0, 0, 1, 1]).await?;
                let mut sent = Some(sent);
                loop {
                    let length = socket.read_u32().await? as usize;
                    ensure!(length <= 64 * 1024, "fixture peer message too large");
                    if length == 0 { continue; }
                    let mut message = vec![0; length];
                    socket.read_exact(&mut message).await?;
                    if message[0] != 6 { continue; }
                    ensure!(length == 13, "fixture request length");
                    let index = u32::from_be_bytes(message[1..5].try_into()?);
                    let begin = u32::from_be_bytes(message[5..9].try_into()?);
                    let count = u32::from_be_bytes(message[9..13].try_into()?);
                    ensure!(index == 0 && begin.checked_add(count).is_some_and(|end| end <= 16 * 1024), "fixture request bounds");
                    let mut response = Vec::with_capacity(13 + count as usize);
                    response.extend_from_slice(&(9 + count).to_be_bytes());
                    response.push(7);
                    response.extend_from_slice(&index.to_be_bytes());
                    response.extend_from_slice(&begin.to_be_bytes());
                    response.resize(response.len() + count as usize, 0xd3);
                    socket.write_all(&response).await?;
                    if let Some(sent) = sent.take() { let _ = sent.send(()); }
                }
            };
            tokio::select! { biased; _ = stopped.cancelled() => Ok::<_, anyhow::Error>(()), result = operation => result }
        });
        let peer_task = PeerFixture { cancel: stop, task: Some(peer_task) };
        let opened = TorrentEngine::open_bytes(torrent, cache_root.path(), CancellationToken::new(), Some(vec![peer])).await;
        let engine = match opened {
            Ok(engine) => engine,
            Err(error) => { peer_task.shutdown().await?; return Err(error); }
        };
        let result = async {
            let mut stream = engine.open_stream(0).await?;
            received.await.context("corrupt fixture did not transmit a piece")?;
            let mut bytes = [0x55; 32];
            if let Ok(Ok(count)) = tokio::time::timeout(Duration::from_millis(500), stream.read(&mut bytes)).await {
                ensure!(count == 0, "unverified piece bytes escaped: {count}");
            }
            assert_eq!(bytes, [0x55; 32]);
            let cancelled = async { tokio::task::yield_now().await; engine.cancel(); };
            let (read, ()) = tokio::join!(stream.read(&mut bytes), cancelled);
            assert!(read.is_err());
            drop(stream);
            Ok::<_, anyhow::Error>(())
        }.await;
        let cleanup = engine.shutdown().await;
        peer_task.shutdown().await?;
        result?;
        cleanup?;
        assert_eq!(std::fs::read_dir(cache_root.path())?.count(), 0);
        Ok(())
    }).await.context("corrupt peer fixture timed out")?
}

struct PeerFixture {
    cancel: CancellationToken,
    task: Option<tokio::task::JoinHandle<Result<()>>>,
}

struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl PeerFixture {
    async fn shutdown(mut self) -> Result<()> {
        self.cancel.cancel();
        let result = self.task.take().context("peer fixture task")?.await?;
        if let Err(error) = result {
            ensure!(
                error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| matches!(
                        error.kind(),
                        io::ErrorKind::UnexpectedEof
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::ConnectionAborted
                    )),
                "fixture peer failed: {error:#}"
            );
        }
        Ok(())
    }
}

impl Drop for PeerFixture {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}
