use super::*;
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::net::TcpListener;
pub(in crate::media) static FIXTURE_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(in crate::media) fn link(data: &[u8], source: Option<SocketAddrV4>) -> String {
    let hashes = fixture_hashes(data);
    let root = if data.len() < PART_SIZE {
        hashes[0]
    } else {
        md4(&hashes.concat())
    };
    let mut value = format!("ed2k://|file|movie.mp4|{}|{}|/", data.len(), hex(&root));
    if let Some(source) = source {
        value.push_str(&format!("|sources,{source}|/"));
    }
    value
}

fn fixture_hashes(data: &[u8]) -> Vec<[u8; 16]> {
    let mut hashes: Vec<_> = data.chunks(PART_SIZE).map(md4).collect();
    if data.len().is_multiple_of(PART_SIZE) {
        hashes.push(md4(&[]));
    }
    hashes
}

#[test]
fn md4_matches_rfc1320_published_vectors() {
    for (input, expected) in [
        ("", "31d6cfe0d16ae931b73c59d7e0c089c0"),
        ("a", "bde52cb31de33e46245e05fbdbd6fb24"),
        ("abc", "a448017aaf21d8525fc10ae87aa6729d"),
        ("message digest", "d9130a8164549fe818874806e1c7014b"),
        (
            "abcdefghijklmnopqrstuvwxyz",
            "d79e1c308aa5bbcdeea8ed63df412da9",
        ),
        (
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
            "043f8582f241db351ce627e153e7f0e4",
        ),
    ] {
        assert_eq!(hex(&md4(input.as_bytes())), expected);
    }
}

#[test]
fn links_are_strict_and_unsupported_extensions_are_explicit() {
    let valid = link(b"movie", None);
    assert_eq!(Ed2kLink::parse(&valid).unwrap().name, "movie.mp4");
    assert!(Ed2kLink::parse(&valid.replace("movie.mp4", "%E7%89%87.mp4")).is_ok());
    for input in [
        valid.replace("|5|", "|0|"),
        valid.replace("movie.mp4", "..%2fmovie.mp4"),
        valid.replace("movie.mp4", "%ZZ.mp4"),
        valid.replace("movie.mp4", "CON.mp4"),
        format!("{valid}junk"),
        format!("{valid}\n"),
        format!("{valid}|sources,127.0.0.1:0|/"),
        format!("{valid}|sources,127.0.0.1:9,user@host:10|/"),
        valid.replace("|/", "|s=http://host/movie.mp4|/"),
        valid.replace("|/", "|p=00000000000000000000000000000000|/"),
        valid.replace("|5|", &format!("|{}|", MAX_CACHE_BYTES + 1)),
    ] {
        assert!(Ed2kLink::parse(&input).is_err(), "{input}");
    }
}

#[tokio::test]
async fn missing_discovery_configuration_and_precancel_leave_no_cache() {
    let folder = tempfile::tempdir().unwrap();
    let address = link(b"movie", None);
    let error = Ed2kEngine::open(&address, folder.path(), CancellationToken::new())
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("native_protocol"));
    assert!(error.to_string().contains("寻源"));
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        Ed2kEngine::open(&address, folder.path(), cancel)
            .await
            .is_err()
    );
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
}

async fn recv(socket: &mut TcpStream) -> (u8, Vec<u8>) {
    let (protocol, opcode, bytes) = recv_packet(socket).await;
    assert_eq!(protocol, 0xe3);
    (opcode, bytes)
}

async fn recv_packet(socket: &mut TcpStream) -> (u8, u8, Vec<u8>) {
    let protocol = socket.read_u8().await.unwrap();
    let length = socket.read_u32_le().await.unwrap() as usize;
    assert!((1..=MAX_FRAME).contains(&length));
    let opcode = socket.read_u8().await.unwrap();
    let mut bytes = vec![0; length - 1];
    socket.read_exact(&mut bytes).await.unwrap();
    (protocol, opcode, bytes)
}

async fn send(socket: &mut TcpStream, opcode: u8, bytes: &[u8]) {
    send_packet(socket, 0xe3, opcode, bytes).await;
}

async fn send_packet(socket: &mut TcpStream, protocol: u8, opcode: u8, bytes: &[u8]) {
    socket.write_u8(protocol).await.unwrap();
    socket.write_u32_le((bytes.len() + 1) as u32).await.unwrap();
    socket.write_u8(opcode).await.unwrap();
    // Fragmenting actual TCP writes checks read_exact rather than packet-shaped assumptions.
    for chunk in bytes.chunks(16381) {
        socket.write_all(chunk).await.unwrap();
    }
}

#[derive(Clone, Copy)]
pub(in crate::media) enum Damage {
    None,
    Data,
    Hashset,
    Range,
    Stall,
    StallData,
}

pub(in crate::media) async fn peer_fixture(
    data: Arc<Vec<u8>>,
    damage: Damage,
) -> (SocketAddrV4, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let SocketAddr::V4(address) = listener.local_addr().unwrap() else {
        unreachable!()
    };
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let (op, hello) = recv(&mut socket).await;
        assert_eq!(op, 0x01);
        assert_eq!(hello[0], 16);
        if matches!(damage, Damage::Stall) {
            let mut byte = [0];
            assert_eq!(socket.read(&mut byte).await.unwrap(), 0);
            return;
        }
        let mut answer = vec![0x22; 16];
        answer.extend_from_slice(&0x0100007fu32.to_le_bytes());
        answer.extend_from_slice(&4662u16.to_le_bytes());
        answer.extend_from_slice(&0u32.to_le_bytes());
        answer.extend_from_slice(&[0; 6]);
        send(&mut socket, 0x4c, &answer).await;
        let (op, hash) = recv(&mut socket).await;
        assert_eq!(op, 0x58);
        assert_eq!(hash.len(), 16);
        let mut name = hash.clone();
        name.extend_from_slice(&9u16.to_le_bytes());
        name.extend_from_slice(b"movie.mp4");
        send(&mut socket, 0x59, &name).await;
        let (op, requested) = recv(&mut socket).await;
        assert_eq!(op, 0x4f);
        assert_eq!(requested, hash);
        let mut status = hash.clone();
        status.extend_from_slice(&0u16.to_le_bytes());
        send(&mut socket, 0x50, &status).await;
        let (op, requested) = recv(&mut socket).await;
        assert_eq!(op, 0x51);
        assert_eq!(requested, hash);
        let hashes = fixture_hashes(&data);
        let mut set = hash.clone();
        if data.len() < PART_SIZE {
            set.extend_from_slice(&0u16.to_le_bytes());
        } else {
            set.extend_from_slice(&(hashes.len() as u16).to_le_bytes());
            set.extend_from_slice(&hashes.concat());
        }
        if matches!(damage, Damage::Hashset) {
            *set.last_mut().unwrap() ^= 1;
        }
        send(&mut socket, 0x52, &set).await;
        if matches!(damage, Damage::Hashset) {
            return;
        }
        let (op, requested) = recv(&mut socket).await;
        assert_eq!(op, 0x54);
        assert_eq!(requested, hash);
        send(&mut socket, 0x55, &[]).await;
        loop {
            let mut header = [0u8; 6];
            match socket.read_exact(&mut header).await {
                Ok(_) => {}
                Err(_) => break,
            }
            assert_eq!(header[0], 0xe3);
            let length = u32::from_le_bytes(header[1..5].try_into().unwrap()) as usize;
            let mut body = vec![0; length - 1];
            socket.read_exact(&mut body).await.unwrap();
            if header[5] == 0x56 {
                break;
            }
            assert_eq!(header[5], 0x47);
            assert_eq!(&body[..16], hash);
            assert_eq!(body.len(), 40);
            if matches!(damage, Damage::StallData) {
                let mut byte = [0];
                assert_eq!(socket.read(&mut byte).await.unwrap(), 0);
                break;
            }
            let start = u32::from_le_bytes(body[16..20].try_into().unwrap()) as usize;
            let end = u32::from_le_bytes(body[28..32].try_into().unwrap()) as usize;
            assert!(start < end && end <= data.len() && end - start <= BLOCK_SIZE);
            let mut sent = hash.clone();
            sent.extend_from_slice(
                &((start + usize::from(matches!(damage, Damage::Range))) as u32).to_le_bytes(),
            );
            sent.extend_from_slice(&(end as u32).to_le_bytes());
            sent.extend_from_slice(&data[start..end]);
            if matches!(damage, Damage::Data) {
                *sent.last_mut().unwrap() ^= 1;
            }
            if socket.write_all(&[0xe3]).await.is_err() {
                break;
            }
            if socket.write_u32_le((sent.len() + 1) as u32).await.is_err() {
                break;
            }
            if socket.write_u8(0x46).await.is_err() {
                break;
            }
            if socket.write_all(&sent).await.is_err() {
                break;
            }
            if matches!(damage, Damage::Range | Damage::Data) { /* keep alive until engine rejects or finishes the part */
            }
        }
    });
    (address, task)
}

#[tokio::test]
async fn real_tcp_hashset_verified_parts_seek_and_shutdown_cleanup() {
    let _guard = FIXTURE_LOCK.lock().await;
    let data = Arc::new(
        (0..PART_SIZE + 12345)
            .map(|n| (n.wrapping_mul(31) % 251) as u8)
            .collect::<Vec<_>>(),
    );
    let (source, task) = peer_fixture(data.clone(), Damage::None).await;
    let folder = tempfile::tempdir().unwrap();
    let engine = Ed2kEngine::open(
        &link(&data, Some(source)),
        folder.path(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(engine.len(), data.len() as u64);
    let mut stream = engine.stream();
    stream
        .seek(SeekFrom::Start(PART_SIZE as u64 - 3))
        .await
        .unwrap();
    let mut actual = vec![0; 19];
    stream.read_exact(&mut actual).await.unwrap();
    assert_eq!(actual, data[PART_SIZE - 3..PART_SIZE + 16]);
    stream.seek(SeekFrom::Start(7)).await.unwrap();
    stream.read_exact(&mut actual).await.unwrap();
    assert_eq!(actual, data[7..26]);
    assert!(stream.seek(SeekFrom::End(1)).await.is_err());
    engine.shutdown().await.unwrap();
    let error = stream.read(&mut [0; 1]).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
    assert!(stream.read_u8().await.is_err());
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn exact_part_boundary_includes_the_empty_part_hash() {
    let _guard = FIXTURE_LOCK.lock().await;
    let data = Arc::new(vec![0x71; PART_SIZE]);
    let (source, task) = peer_fixture(data.clone(), Damage::None).await;
    let folder = tempfile::tempdir().unwrap();
    let engine = Ed2kEngine::open(
        &link(&data, Some(source)),
        folder.path(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let mut stream = engine.stream();
    stream.seek(SeekFrom::End(-7)).await.unwrap();
    let mut actual = [0; 7];
    stream.read_exact(&mut actual).await.unwrap();
    assert_eq!(actual, [0x71; 7]);
    engine.shutdown().await.unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn corrupt_hashset_range_or_part_never_reaches_reader() {
    let _guard = FIXTURE_LOCK.lock().await;
    for damage in [Damage::Hashset, Damage::Range, Damage::Data] {
        let data = Arc::new(vec![0x52; PART_SIZE + 9]);
        let (source, task) = peer_fixture(data.clone(), damage).await;
        let folder = tempfile::tempdir().unwrap();
        let opened = Ed2kEngine::open(
            &link(&data, Some(source)),
            folder.path(),
            CancellationToken::new(),
        )
        .await;
        if matches!(damage, Damage::Hashset) {
            assert!(opened.is_err());
        } else {
            let engine = opened.unwrap();
            let mut stream = engine.stream();
            let mut actual = [0xcc; 32];
            assert!(stream.read_exact(&mut actual).await.is_err());
            assert_eq!(actual, [0xcc; 32]);
            engine.shutdown().await.unwrap();
        }
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
    }
}

#[tokio::test]
async fn cancellation_interrupts_handshake_and_reclaims_private_directory() {
    let _guard = FIXTURE_LOCK.lock().await;
    let data = Arc::new(b"small-media".to_vec());
    let (source, task) = peer_fixture(data.clone(), Damage::Stall).await;
    let folder = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let signal = cancel.clone();
    let address = link(&data, Some(source));
    let future = Ed2kEngine::open(&address, folder.path(), cancel);
    tokio::pin!(future);
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_millis(30)) => signal.cancel(),
        _ = &mut future => panic!("handshake unexpectedly completed"),
    }
    assert!(
        tokio::time::timeout(Duration::from_secs(1), future)
            .await
            .unwrap()
            .is_err()
    );
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn explicit_server_discovers_a_real_high_id_peer_without_a_default_server() {
    let _guard = FIXTURE_LOCK.lock().await;
    let data = Arc::new(b"server-discovered-media".to_vec());
    let (source, peer) = peer_fixture(data.clone(), Damage::None).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let SocketAddr::V4(server_address) = listener.local_addr().unwrap() else {
        unreachable!()
    };
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let (opcode, login) = recv(&mut socket).await;
        assert_eq!(opcode, 0x01);
        assert!(login.len() >= 26);
        assert_ne!(&login[20..22], &[0; 2]);
        send(&mut socket, 0x40, &0x0100007fu32.to_le_bytes()).await;
        let (opcode, requested) = recv(&mut socket).await;
        assert_eq!(opcode, 0x19);
        assert_eq!(requested.len(), 20);
        assert_eq!(
            u32::from_le_bytes(requested[16..20].try_into().unwrap()),
            23
        );
        let mut found = requested[..16].to_vec();
        found.push(2);
        // A Low-ID record must never be interpreted as an IP endpoint.
        found.extend_from_slice(&123u32.to_le_bytes());
        found.extend_from_slice(&source.port().to_le_bytes());
        found.extend_from_slice(&source.ip().octets());
        found.extend_from_slice(&source.port().to_le_bytes());
        send(&mut socket, 0x42, &found).await;
    });
    let folder = tempfile::tempdir().unwrap();
    let engine = Ed2kEngine::open_with_options(
        &link(&data, None),
        folder.path(),
        CancellationToken::new(),
        Ed2kOptions {
            servers: vec![server_address],
        },
    )
    .await
    .unwrap();
    let mut actual = Vec::new();
    engine.stream().read_to_end(&mut actual).await.unwrap();
    assert_eq!(actual, *data);
    engine.shutdown().await.unwrap();
    server.await.unwrap();
    peer.await.unwrap();
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn shutdown_revokes_a_read_whose_caller_stopped_polling() {
    let _guard = FIXTURE_LOCK.lock().await;
    let data = Arc::new(b"stalled-peer-payload".to_vec());
    let (source, task) = peer_fixture(data.clone(), Damage::StallData).await;
    let folder = tempfile::tempdir().unwrap();
    let engine = Ed2kEngine::open(
        &link(&data, Some(source)),
        folder.path(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let mut stream = engine.stream();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), stream.read_u8())
            .await
            .is_err()
    );
    tokio::time::timeout(Duration::from_secs(1), engine.shutdown())
        .await
        .unwrap()
        .unwrap();
    assert!(stream.read_u8().await.is_err());
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn declared_frame_and_disk_budgets_reject_before_large_allocation() {
    let _guard = FIXTURE_LOCK.lock().await;
    assert!(Reservation::acquire(MAX_CACHE_BYTES + 1).is_err());
    let first = Reservation::acquire(MAX_CACHE_BYTES).unwrap();
    assert!(Reservation::acquire(1).is_err());
    drop(first);
    let first = Reservation::acquire(1).unwrap();
    let second = Reservation::acquire(1).unwrap();
    assert!(Reservation::acquire(1).is_err());
    drop((first, second));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Endpoint::parse(&listener.local_addr().unwrap().to_string()).unwrap();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        socket.write_u8(0xe3).await.unwrap();
        socket.write_u32_le(u32::MAX).await.unwrap();
        socket.write_u8(0x46).await.unwrap();
    });
    let mut wire = Wire::connect(&endpoint, &CancellationToken::new())
        .await
        .unwrap();
    assert!(wire.recv().await.unwrap_err().to_string().contains("预算"));
    task.await.unwrap();
}

fn hello_answer(version: bool, options: Option<u32>) -> Vec<u8> {
    let mut answer = vec![0x22; 16];
    answer.extend_from_slice(&0x0100007fu32.to_le_bytes());
    answer.extend_from_slice(&4662u16.to_le_bytes());
    answer.extend_from_slice(&(u32::from(version) + u32::from(options.is_some())).to_le_bytes());
    if version {
        int_tag(&mut answer, 0xfb, 0xff00_0000);
    }
    if let Some(flags) = options {
        int_tag(&mut answer, 0xfe, flags);
    }
    answer.extend_from_slice(&[0; 6]);
    answer
}

#[test]
fn large_links_hashset_boundaries_and_honest_capabilities_are_bounded() {
    let address = link(b"movie", None);
    for length in [
        OLD_MAX_FILE_SIZE,
        OLD_MAX_FILE_SIZE + 1,
        u64::from(u32::MAX),
        u64::from(u32::MAX) + 1,
        MAX_CACHE_BYTES,
    ] {
        assert_eq!(
            Ed2kLink::parse(&address.replace("|5|", &format!("|{length}|")))
                .unwrap()
                .length,
            length
        );
    }
    let mut hashes =
        vec![[0x42; 16]; usize::try_from(OLD_MAX_FILE_SIZE / PART_SIZE as u64).unwrap()];
    hashes.push(md4(&[]));
    assert!(validate_hashset(OLD_MAX_FILE_SIZE, md4(&hashes.concat()), &hashes).is_ok());
    *hashes.last_mut().unwrap() = md4(b"not-empty");
    assert!(validate_hashset(OLD_MAX_FILE_SIZE, md4(&hashes.concat()), &hashes).is_err());
    hashes.pop();
    assert!(validate_hashset(OLD_MAX_FILE_SIZE, md4(&hashes.concat()), &hashes).is_err());

    let mut own = identity(0, true);
    assert_eq!(u32::from_le_bytes(own[22..26].try_into().unwrap()), 5);
    assert_eq!(own[5], 0);
    assert_eq!(own[14], 0);
    let mut expected = vec![2, 1, 0, 1, 10, 0];
    expected.extend_from_slice(b"CrayonRust");
    expected.extend_from_slice(&[3, 1, 0, 0x11, 0x3c, 0, 0, 0]);
    expected.extend_from_slice(&[3, 1, 0, 0xfb, 0, 0, 0, 0xff]);
    expected.extend_from_slice(&[3, 1, 0, 0xfa, 0, 0, 0, 0]);
    expected.extend_from_slice(&[3, 1, 0, 0xfe, 0x10, 0, 0, 0]);
    assert_eq!(&own[26..], expected);
    own.extend_from_slice(&[0; 6]);
    assert!(validate_hello(&own).unwrap().large_files);
    assert!(
        !validate_hello(&hello_answer(false, Some(0x10)))
            .unwrap()
            .large_files
    );
    assert!(
        !validate_hello(&hello_answer(true, None))
            .unwrap()
            .large_files
    );
    assert!(validate_hello(&hello_answer(true, Some(0x210))).is_err());
    let mut duplicate = hello_answer(true, Some(0x10));
    duplicate.truncate(duplicate.len() - 6);
    duplicate[22..26].copy_from_slice(&3u32.to_le_bytes());
    int_tag(&mut duplicate, 0xfe, 0x10);
    duplicate.extend_from_slice(&[0; 6]);
    assert!(validate_hello(&duplicate).is_err());
    let mut truncated = hello_answer(true, Some(0x10));
    truncated.pop();
    assert!(validate_hello(&truncated).is_err());
    let mut wide = hello_answer(true, None);
    wide.truncate(wide.len() - 6);
    wide[22..26].copy_from_slice(&2u32.to_le_bytes());
    wide.extend_from_slice(&[11, 1, 0, 0xfe]);
    wide.extend_from_slice(&0x10u64.to_le_bytes());
    wide.extend_from_slice(&[0; 6]);
    assert!(validate_hello(&wide).unwrap().large_files);
    let value = wide.len() - 14;
    wide[value..value + 8].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(validate_hello(&wide).is_err());
}

#[tokio::test]
async fn large_peer_without_negotiated_capability_is_rejected_before_file_request() {
    for (version, options) in [(true, None), (false, Some(0x10)), (true, Some(0x210))] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = Endpoint::parse(&listener.local_addr().unwrap().to_string()).unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (opcode, hello) = recv(&mut socket).await;
            assert_eq!(opcode, 0x01);
            assert_eq!(hello[0], 16);
            assert!(validate_hello(&hello[1..]).unwrap().large_files);
            send(&mut socket, 0x4c, &hello_answer(version, options)).await;
            assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
        });
        let value = Ed2kLink {
            name: "large.mp4".into(),
            length: OLD_MAX_FILE_SIZE + 1,
            hash: [7; 16],
            hashes: None,
            sources: vec![],
        };
        let error = match Peer::connect(&endpoint, &value, &CancellationToken::new()).await {
            Ok(_) => panic!("peer without large-file capability accepted"),
            Err(error) => error,
        };
        assert!(error.to_string().contains(if options == Some(0x210) {
            "混淆"
        } else {
            "大文件"
        }));
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
    }
}

#[derive(Clone, Copy)]
enum LargeDamage {
    None,
    Truncated,
    Overlap,
    Data,
    Hash,
    Range,
    WrongProtocol,
}

async fn send_large_range(
    socket: &mut TcpStream,
    hash: &[u8; 16],
    start: u64,
    end: u64,
    data: &[u8],
) {
    let mut body = hash.to_vec();
    let (protocol, opcode) =
        if let (Ok(start), Ok(end)) = (u32::try_from(start), u32::try_from(end)) {
            body.extend_from_slice(&start.to_le_bytes());
            body.extend_from_slice(&end.to_le_bytes());
            (0xe3, 0x46)
        } else {
            body.extend_from_slice(&start.to_le_bytes());
            body.extend_from_slice(&end.to_le_bytes());
            (0xc5, 0xa2)
        };
    body.extend_from_slice(data);
    send_packet(socket, protocol, opcode, &body).await;
}

async fn high_offset_peer(
    index: usize,
    data: Arc<Vec<u8>>,
    damage: LargeDamage,
) -> (Ed2kLink, Peer, tokio::task::JoinHandle<(bool, bool, bool)>) {
    let start = u64::try_from(index).unwrap() * PART_SIZE as u64;
    let length = start + u64::try_from(data.len()).unwrap();
    let mut hashes = vec![[0x33; 16]; index];
    hashes.push(md4(&data));
    if length.is_multiple_of(PART_SIZE as u64) {
        hashes.push(md4(&[]));
    }
    let hash = md4(&hashes.concat());
    validate_hashset(length, hash, &hashes).unwrap();
    let link = Ed2kLink {
        name: "synthetic-large.mp4".into(),
        length,
        hash,
        hashes: None,
        sources: vec![],
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Endpoint::parse(&listener.local_addr().unwrap().to_string()).unwrap();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let (opcode, hello) = recv(&mut socket).await;
        assert_eq!(opcode, 0x01);
        assert!(validate_hello(&hello[1..]).unwrap().large_files);
        send(&mut socket, 0x4c, &hello_answer(true, Some(0x10))).await;
        let (opcode, requested) = recv(&mut socket).await;
        assert_eq!(opcode, 0x58);
        assert_eq!(requested, hash);
        let mut name = hash.to_vec();
        name.extend_from_slice(&9u16.to_le_bytes());
        name.extend_from_slice(b"large.mp4");
        send(&mut socket, 0x59, &name).await;
        let (opcode, requested) = recv(&mut socket).await;
        assert_eq!(opcode, 0x4f);
        assert_eq!(requested, hash);
        let mut status = hash.to_vec();
        status.extend_from_slice(&0u16.to_le_bytes());
        send(&mut socket, 0x50, &status).await;
        let (opcode, requested) = recv(&mut socket).await;
        assert_eq!(opcode, 0x51);
        assert_eq!(requested, hash);
        let mut set = hash.to_vec();
        set.extend_from_slice(&u16::try_from(hashes.len()).unwrap().to_le_bytes());
        set.extend_from_slice(&hashes.concat());
        send(&mut socket, 0x52, &set).await;
        let (opcode, requested) = recv(&mut socket).await;
        assert_eq!(opcode, 0x54);
        assert_eq!(requested, hash);
        send(&mut socket, 0x55, &[]).await;
        let mut seen = (false, false, false);
        loop {
            let (protocol, opcode, body) = recv_packet(&mut socket).await;
            assert_eq!(&body[..16], &hash);
            let (from, to) = match (protocol, opcode) {
                (0xe3, 0x47) => {
                    seen.0 = true;
                    assert_eq!(body.len(), 40);
                    assert!(body[20..28].iter().chain(&body[32..40]).all(|b| *b == 0));
                    (
                        u64::from(u32::from_le_bytes(body[16..20].try_into().unwrap())),
                        u64::from(u32::from_le_bytes(body[28..32].try_into().unwrap())),
                    )
                }
                (0xc5, 0xa3) => {
                    seen.1 = true;
                    assert_eq!(body.len(), 64);
                    assert!(body[24..40].iter().chain(&body[48..64]).all(|b| *b == 0));
                    (
                        u64::from_le_bytes(body[16..24].try_into().unwrap()),
                        u64::from_le_bytes(body[40..48].try_into().unwrap()),
                    )
                }
                _ => panic!("unexpected range request {protocol:x}/{opcode:x}"),
            };
            assert!(from >= start && from < to && to <= length && to - from <= BLOCK_SIZE as u64);
            assert_eq!(opcode == 0xa3, to > u64::from(u32::MAX));
            let bytes =
                &data[usize::try_from(from - start).unwrap()..usize::try_from(to - start).unwrap()];
            match damage {
                LargeDamage::Truncated => {
                    let mut sent = hash.to_vec();
                    sent.extend_from_slice(&from.to_le_bytes());
                    sent.extend_from_slice(&[0; 7]);
                    send_packet(&mut socket, 0xc5, 0xa2, &sent).await;
                    return seen;
                }
                LargeDamage::Overlap => {
                    let middle = from + (to - from) / 2;
                    let half = &bytes[..usize::try_from(middle - from).unwrap()];
                    send_large_range(&mut socket, &hash, from, middle, half).await;
                    send_large_range(&mut socket, &hash, from, middle, half).await;
                    return seen;
                }
                LargeDamage::Data => {
                    let mut corrupt = bytes.to_vec();
                    corrupt[0] ^= 1;
                    send_large_range(&mut socket, &hash, from, to, &corrupt).await;
                }
                LargeDamage::Hash => {
                    let mut wrong = hash;
                    wrong[0] ^= 1;
                    send_large_range(&mut socket, &wrong, from, to, bytes).await;
                    return seen;
                }
                LargeDamage::Range => {
                    send_large_range(&mut socket, &hash, u64::MAX - 31, u64::MAX, bytes).await;
                    return seen;
                }
                LargeDamage::WrongProtocol => {
                    let mut sent = hash.to_vec();
                    sent.extend_from_slice(&from.to_le_bytes());
                    sent.extend_from_slice(&to.to_le_bytes());
                    sent.extend_from_slice(bytes);
                    send_packet(&mut socket, 0xe3, 0xa2, &sent).await;
                    return seen;
                }
                LargeDamage::None => {
                    let boundary = u64::from(u32::MAX);
                    if from < boundary && to > boundary {
                        seen.2 = true;
                        let split = usize::try_from(boundary - from).unwrap();
                        send_large_range(&mut socket, &hash, from, boundary, &bytes[..split]).await;
                        send_large_range(&mut socket, &hash, boundary, to, &bytes[split..]).await;
                    } else {
                        send_large_range(&mut socket, &hash, from, to, bytes).await;
                    }
                }
            }
            if to == length {
                return seen;
            }
        }
    });
    let peer = Peer::connect(&endpoint, &link, &CancellationToken::new())
        .await
        .unwrap();
    (link, peer, task)
}

#[tokio::test]
async fn high_offset_tcp_part_crosses_4gib_with_mixed_32_and_64_bit_frames() {
    let index = usize::try_from(u64::from(u32::MAX) / PART_SIZE as u64).unwrap();
    let data = Arc::new((0..PART_SIZE).map(|i| (i % 251) as u8).collect::<Vec<_>>());
    let (link, mut peer, task) = high_offset_peer(index, data.clone(), LargeDamage::None).await;
    assert_eq!(peer.part(&link, index).await.unwrap(), *data);
    assert_eq!(task.await.unwrap(), (true, true, true));
}

#[tokio::test]
async fn high_offset_tcp_exact_u32_and_8gib_endpoints_keep_their_full_width() {
    for length in [
        u64::from(u32::MAX),
        u64::from(u32::MAX) + 1,
        MAX_CACHE_BYTES,
    ] {
        let index = usize::try_from((length - 1) / PART_SIZE as u64).unwrap();
        let start = u64::try_from(index).unwrap() * PART_SIZE as u64;
        let data = Arc::new(vec![0x27; usize::try_from(length - start).unwrap()]);
        let (link, mut peer, task) = high_offset_peer(index, data.clone(), LargeDamage::None).await;
        assert_eq!(link.length, length);
        assert_eq!(peer.part(&link, index).await.unwrap(), *data);
        assert_eq!(task.await.unwrap().1, length > u64::from(u32::MAX));
    }
}

#[tokio::test]
async fn compressed_and_cross_protocol_control_frames_remain_rejected() {
    for (protocol, opcode, message) in [
        (0xc5, 0x40, "压缩"),
        (0xc5, 0xa1, "压缩"),
        (0xc5, 0x46, "扩展"),
        (0xd4, 0x40, "压缩"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = Endpoint::parse(&listener.local_addr().unwrap().to_string()).unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            send_packet(&mut socket, protocol, opcode, &[0; 4]).await;
        });
        let mut wire = Wire::connect(&endpoint, &CancellationToken::new())
            .await
            .unwrap();
        assert!(
            wire.expected(0x40)
                .await
                .unwrap_err()
                .to_string()
                .contains(message)
        );
        task.await.unwrap();
    }
}

#[tokio::test]
async fn malformed_64_bit_tcp_data_and_legacy_peer_cannot_produce_a_verified_part() {
    let index = usize::try_from(u64::from(u32::MAX) / PART_SIZE as u64 + 1).unwrap();
    let data = Arc::new(vec![0x61; 32]);
    for damage in [
        LargeDamage::Truncated,
        LargeDamage::Overlap,
        LargeDamage::Data,
        LargeDamage::Hash,
        LargeDamage::Range,
        LargeDamage::WrongProtocol,
    ] {
        let (link, mut peer, task) = high_offset_peer(index, data.clone(), damage).await;
        assert!(peer.part(&link, index).await.is_err());
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
    }
    let (link, mut peer, task) = high_offset_peer(index, data, LargeDamage::None).await;
    peer.large_files = false;
    assert!(
        peer.part(&link, index)
            .await
            .unwrap_err()
            .to_string()
            .contains("大文件")
    );
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn server_sources_encode_the_legacy_size_boundary_and_require_large_file_flags() {
    for (length, flags) in [
        (OLD_MAX_FILE_SIZE, 0u32),
        (OLD_MAX_FILE_SIZE + 1, 0x100),
        (u64::from(u32::MAX) + 1, 0x100),
        (MAX_CACHE_BYTES, 0x100),
        (OLD_MAX_FILE_SIZE + 1, 0),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let SocketAddr::V4(address) = listener.local_addr().unwrap() else {
            unreachable!()
        };
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert_eq!(recv(&mut socket).await.0, 0x01);
            let mut login = 0x0100007fu32.to_le_bytes().to_vec();
            login.extend_from_slice(&flags.to_le_bytes());
            send(&mut socket, 0x40, &login).await;
            if length > OLD_MAX_FILE_SIZE && flags == 0 {
                assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
                return;
            }
            let (opcode, request) = recv(&mut socket).await;
            assert_eq!(opcode, 0x19);
            assert_eq!(&request[..16], &[7; 16]);
            if length > OLD_MAX_FILE_SIZE {
                assert_eq!(request.len(), 28);
                assert_eq!(&request[16..20], &[0; 4]);
                assert_eq!(
                    u64::from_le_bytes(request[20..28].try_into().unwrap()),
                    length
                );
            } else {
                assert_eq!(request.len(), 20);
                assert_eq!(
                    u64::from(u32::from_le_bytes(request[16..20].try_into().unwrap())),
                    length
                );
            }
            let mut found = vec![7; 16];
            found.push(1);
            found.extend_from_slice(&[127, 0, 0, 1]);
            found.extend_from_slice(&4662u16.to_le_bytes());
            send(&mut socket, 0x42, &found).await;
        });
        let link = Ed2kLink {
            name: "synthetic-large.mp4".into(),
            length,
            hash: [7; 16],
            hashes: None,
            sources: vec![],
        };
        let result = discover(address, &link, &CancellationToken::new()).await;
        if length > OLD_MAX_FILE_SIZE && flags == 0 {
            assert!(result.unwrap_err().to_string().contains("大文件"));
        } else {
            assert_eq!(
                result.unwrap(),
                vec![Endpoint::parse("127.0.0.1:4662").unwrap()]
            );
        }
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn cleanup_preserves_unknown_entries_and_releases_only_owned_payload() {
    let _guard = FIXTURE_LOCK.lock().await;
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::create(root.path(), 1).unwrap();
    let unknown = cache.path.join("keep.txt");
    std::fs::write(&unknown, b"user-data").unwrap();
    assert!(cache.cleanup().is_err());
    assert_eq!(std::fs::read(&unknown).unwrap(), b"user-data");
    assert!(cache.path.join("verified.part").is_file());
    std::fs::remove_file(unknown).unwrap();
    let unknown = cache.path.join("unknown-directory");
    std::fs::create_dir(&unknown).unwrap();
    assert!(cache.cleanup().is_err());
    assert!(cache.path.join("verified.part").is_file());
    std::fs::remove_dir(unknown).unwrap();
    cache.cleanup().unwrap();
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[cfg(windows)]
#[test]
fn cleanup_rejects_a_replaced_directory_junction_without_touching_its_target() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let protected = outside.path().join("verified.part");
    std::fs::write(&protected, b"must-survive").unwrap();
    let link = root.path().join(format!("ed2k-{}", uuid::Uuid::new_v4()));
    create_junction(&link, outside.path()).unwrap();
    assert!(remove_private_directory(&link).is_err());
    assert_eq!(std::fs::read(&protected).unwrap(), b"must-survive");
    std::fs::remove_dir(&link).unwrap();
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[cfg(windows)]
fn create_junction(link: &Path, target: &Path) -> io::Result<()> {
    use std::{
        ffi::c_void,
        os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    };
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            handle: *mut c_void,
            code: u32,
            input: *const c_void,
            input_length: u32,
            output: *mut c_void,
            output_length: u32,
            returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }
    let print: Vec<u16> = target.as_os_str().encode_wide().collect();
    let substitute: Vec<u16> = "\\??\\"
        .encode_utf16()
        .chain(print.iter().copied())
        .collect();
    let substitute_length = (substitute.len() * 2) as u16;
    let print_length = (print.len() * 2) as u16;
    let data_length = 8 + substitute_length + 2 + print_length + 2;
    let mut data = Vec::new();
    data.extend_from_slice(&0xa0000003u32.to_le_bytes());
    data.extend_from_slice(&data_length.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    for value in [0, substitute_length, substitute_length + 2, print_length] {
        data.extend_from_slice(&value.to_le_bytes());
    }
    for unit in substitute.into_iter().chain([0]).chain(print).chain([0]) {
        data.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::create_dir(link)?;
    let handle = OpenOptions::new()
        .write(true)
        .custom_flags(0x02200000)
        .open(link)?;
    let mut returned = 0u32;
    // The directory handle and input buffer remain alive for this synchronous
    // FSCTL_SET_REPARSE_POINT call; no pointer escapes this test helper.
    let success = unsafe {
        DeviceIoControl(
            handle.as_raw_handle(),
            0x000900a4,
            data.as_ptr().cast(),
            data.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn cleanup_rejects_a_replaced_directory_link_without_touching_its_target() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let protected = outside.path().join("verified.part");
    std::fs::write(&protected, b"must-survive").unwrap();
    let link = root.path().join(format!("ed2k-{}", uuid::Uuid::new_v4()));
    std::os::unix::fs::symlink(outside.path(), &link).unwrap();
    assert!(remove_private_directory(&link).is_err());
    assert_eq!(std::fs::read(&protected).unwrap(), b"must-survive");
    std::fs::remove_file(&link).unwrap();
}
