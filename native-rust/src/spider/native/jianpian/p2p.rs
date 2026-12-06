// TCP fields checked against libp2p ARM64 SHA-256
// e186f1a81531e21fd05157174afc66624fd530f27dcf4dc3281ba1c379c10f8
// and gaopeng2000123/jianpianplayer e1ab732cd205a38116d8229deafaad84e5ee8ad6.
use anyhow::{Context, Result, bail, ensure};
use rand::RngCore;
use std::{
    future::Future,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, lookup_host},
};
use tokio_util::sync::CancellationToken;

const MAGIC: u32 = 0x2234_9123;
const PRIVATE_RC4: u32 = 0x2864_7534;
const MAX_FRAME: usize = 32 * 1024;
const MAX_PEERS: usize = 256;
const MAX_PEER_ATTEMPTS: usize = 4;
const BLOCK: u64 = 1024;
const BATCH_BLOCKS: usize = 64;
const MAX_HASH_UNIT: u64 = 4 * 1024 * 1024;
pub(crate) const MAX_READ: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct FileMetadata {
    file_hash: [u8; 16],
    hashes: Vec<[u8; 16]>,
    size: u64,
    unit: u64,
}

impl FileMetadata {
    pub(super) fn new(file_hash: [u8; 16], all_hash: Vec<u8>, size: u64) -> Result<Self> {
        ensure!(
            size > 0 && size <= (u64::from(u32::MAX) + 1) * BLOCK,
            "Jianpian P2P 文件大小无效"
        );
        let unit = hash_unit(size);
        ensure!(unit <= MAX_HASH_UNIT, "Jianpian P2P 哈希分片超过读取预算");
        let count = usize::try_from(size.div_ceil(unit))?;
        ensure!(
            all_hash.len() == count * 16,
            "Jianpian P2P AllHash 长度与文件大小不符"
        );
        ensure!(
            md5::compute(&all_hash).0 == file_hash,
            "Jianpian P2P FileHash 与 AllHash 不符"
        );
        let hashes = all_hash
            .chunks_exact(16)
            .map(|part| part.try_into().expect("checked hash length"))
            .collect();
        Ok(Self {
            file_hash,
            hashes,
            size,
            unit,
        })
    }

    #[cfg(test)]
    pub(super) fn size(&self) -> u64 {
        self.size
    }
}

fn hash_unit(size: u64) -> u64 {
    if size == 0 {
        return 0;
    }
    let (mut unit, limit) = if size <= 1_u64 << 32 {
        (64 * 1024, 512)
    } else {
        (1024 * 1024, 4096)
    };
    let mut count = size.div_ceil(unit);
    while count > limit {
        unit *= 2;
        count >>= 1;
    }
    if size <= 1_u64 << 32 {
        unit.min(1024 * 1024)
    } else {
        unit
    }
}

#[derive(Clone, Debug)]
pub(super) struct Config {
    pub(super) tracker: String,
    pub(super) connect_timeout: Duration,
    pub(super) open_timeout: Duration,
    pub(super) read_timeout: Duration,
    #[cfg(test)]
    allow_loopback: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            tracker: "jpp2p.jianpianupdate.com:8000".into(),
            connect_timeout: Duration::from_secs(4),
            open_timeout: Duration::from_secs(20),
            read_timeout: Duration::from_secs(30),
            #[cfg(test)]
            allow_loopback: false,
        }
    }
}

impl Config {
    fn permits(&self, address: SocketAddrV4) -> bool {
        #[cfg(test)]
        if self.allow_loopback && *address.ip() == Ipv4Addr::LOCALHOST && address.port() != 0 {
            return true;
        }
        address.port() != 0 && public_ipv4(*address.ip())
    }
}

fn public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0
        || a == 10
        || a == 127
        || a >= 224
        || (a == 100 && (64..=127).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 192 && b == 88 && c == 99)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113))
}

struct Identity {
    machine: [u8; 32],
}

impl Identity {
    fn fresh() -> Self {
        let mut entropy = [0; 12];
        rand::thread_rng().fill_bytes(&mut entropy);
        let machine = format!(
            "crayon-{}",
            entropy
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        let mut out = [0; 32];
        out[..machine.len()].copy_from_slice(machine.as_bytes());
        Self { machine: out }
    }

    fn version(&self, peer: SocketAddrV4, isp: u8, province: u8) -> Vec<u8> {
        let mut out = vec![0; 114];
        out[..5].copy_from_slice(b"jpali");
        out[32..39].copy_from_slice(b"1.0.0.1");
        out[64..96].copy_from_slice(&self.machine);
        // Android sends inet_addr("0.0.0.0") in BuildVer.
        out[100..104].copy_from_slice(&peer.ip().octets());
        put16(&mut out, 104, peer.port());
        out[106] = isp;
        out[107] = province;
        out
    }

    fn client(&self, uid: u64) -> Vec<u8> {
        let mut out = vec![0; 108];
        out[..96].copy_from_slice(
            &self.version(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0), 0, 0)[..96],
        );
        put64(&mut out, 96, uid);
        // CNP = 0, the ordinary client node type.
        out
    }
}

#[derive(Clone, Debug)]
struct Peer {
    uid: u64,
    address: SocketAddrV4,
}

struct Session {
    peer: Wire,
    // Keep the authenticated discovery session alive while its peer is in use.
    _tracker: Wire,
}

struct VerifiedPiece {
    begin: u64,
    bytes: Vec<u8>,
}

pub(crate) struct P2pReader {
    metadata: FileMetadata,
    config: Config,
    session: Option<Session>,
    cached: Option<VerifiedPiece>,
}

impl P2pReader {
    pub(super) async fn open(
        metadata: FileMetadata,
        config: Config,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        ensure!(
            !config.connect_timeout.is_zero()
                && !config.open_timeout.is_zero()
                && !config.read_timeout.is_zero(),
            "Jianpian P2P 超时配置无效"
        );
        ensure!(
            config.tracker.len() <= 255 && !config.tracker.chars().any(char::is_control),
            "Jianpian P2P tracker 配置无效"
        );
        let session = bounded(
            cancel,
            config.open_timeout,
            open_session(&metadata, &config),
        )
        .await?;
        Ok(Self {
            metadata,
            config,
            session: Some(session),
            cached: None,
        })
    }

    pub(crate) fn size(&self) -> u64 {
        self.metadata.size
    }

    pub(crate) async fn read_at(
        &mut self,
        offset: u64,
        len: usize,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>> {
        ensure!(len <= MAX_READ, "Jianpian P2P 单次读取超过 64 KiB");
        let end = offset
            .checked_add(len as u64)
            .context("Jianpian P2P 读取偏移溢出")?;
        ensure!(end <= self.metadata.size, "Jianpian P2P 读取超出文件");
        if cancel.is_cancelled() {
            self.session = None;
            self.cached = None;
            bail!("Jianpian P2P 已取消");
        }
        if len == 0 {
            return Ok(Vec::new());
        }
        // Taking ownership before awaiting also closes the connection if the
        // caller drops this future in the middle of a partially read RC4 frame.
        let mut session = self
            .session
            .take()
            .context("Jianpian P2P 连接已失效，必须重新打开")?;
        let mut cached = self.cached.take();
        let out = bounded(
            cancel,
            self.config.read_timeout,
            read_verified(&mut session.peer, &self.metadata, offset, end, &mut cached),
        )
        .await?;
        self.session = Some(session);
        self.cached = cached;
        Ok(out)
    }
}

async fn bounded<T>(
    cancel: &CancellationToken,
    limit: Duration,
    future: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => bail!("Jianpian P2P 已取消"),
        out = tokio::time::timeout(limit, future) => out.context("Jianpian P2P 操作超时")?,
    }
}

async fn connect(address: SocketAddrV4, config: &Config) -> Result<Wire> {
    ensure!(config.permits(address), "Jianpian P2P 拒绝非公网目标");
    let stream = tokio::time::timeout(config.connect_timeout, TcpStream::connect(address))
        .await
        .context("Jianpian P2P 连接超时")??;
    stream.set_nodelay(true)?;
    Ok(Wire::new(stream))
}

async fn open_session(meta: &FileMetadata, config: &Config) -> Result<Session> {
    let identity = Identity::fresh();
    let addresses = lookup_host(config.tracker.as_str())
        .await
        .context("Jianpian P2P tracker DNS 失败")?;
    let mut register = None;
    for address in addresses.take(16) {
        if let SocketAddr::V4(address) = address
            && config.permits(address)
            && let Ok(wire) = connect(address, config).await
        {
            register = Some(wire);
            break;
        }
    }
    let mut register = register.context("Jianpian P2P 没有可连接的公网 tracker")?;
    register.send(1, &identity.client(0)).await?;
    let registration = register.expect(2).await?;
    ensure!(
        registration.len() == 40 && le16(&registration, 0)? == 0,
        "Jianpian P2P 注册响应无效"
    );
    ensure!(
        le16(&registration, 4)? <= 1,
        "Jianpian P2P tracker 仅允许 UDP 登录"
    );
    let uid = le64(&registration, 6)?;
    ensure!(uid != 0, "Jianpian P2P 注册返回空身份");
    let proxy = address(&registration, 20, 24)?;
    drop(register);
    let mut tracker = connect(proxy, config).await?;
    let local = match tracker.stream.local_addr()? {
        SocketAddr::V4(value) => value,
        _ => bail!("Jianpian P2P 需要 IPv4"),
    };
    let mut login = vec![0; 142];
    login[..108].copy_from_slice(&identity.client(uid));
    login[108..112].copy_from_slice(&local.ip().octets());
    put16(&mut login, 112, local.port());
    put16(&mut login, 118, local.port());
    tracker.send(3, &login).await?;
    let logged_in = tracker.expect(4).await?;
    ensure!(
        logged_in.len() == 22 && le16(&logged_in, 0)? == 0,
        "Jianpian P2P 登录失败"
    );
    let wan: [u8; 4] = logged_in[2..6].try_into()?;
    let mut search = vec![0; 33];
    search[..16].copy_from_slice(&meta.file_hash);
    tracker.send(12, &search).await?;
    let peers = parse_peers(&tracker.expect(13).await?, &meta.file_hash, uid, config)?;
    let mut last = None;
    for peer in peers.into_iter().take(MAX_PEER_ATTEMPTS) {
        let attempt = async {
            let mut wire = connect(peer.address, config).await?;
            let mut handshake = vec![0; 256];
            put64(&mut handshake, 0, uid);
            handshake[8..12].copy_from_slice(&wan);
            put16(&mut handshake, 14, local.port());
            handshake[16..20].copy_from_slice(&local.ip().octets());
            put16(&mut handshake, 22, local.port());
            handshake[30..34].copy_from_slice(&proxy.ip().octets());
            put16(&mut handshake, 34, proxy.port());
            handshake[36..38].copy_from_slice(&logged_in[6..8]);
            handshake[44] = 4;
            handshake[54..168].copy_from_slice(&identity.version(
                peer.address,
                logged_in[6],
                logged_in[7],
            ));
            handshake[168..184].copy_from_slice(&meta.file_hash);
            put64(&mut handshake, 184, meta.size);
            wire.send(16, &handshake).await?;
            validate_handshake(&wire.expect(17).await?, meta, &peer)?;
            let mut empty_ranges = vec![0; 34];
            put16(&mut empty_ranges, 0, 21);
            empty_ranges[2..18].copy_from_slice(&meta.file_hash);
            put32(&mut empty_ranges, 26, BLOCK as u32);
            put16(&mut empty_ranges, 30, 8);
            wire.send(21, &empty_ranges).await?;
            Ok::<_, anyhow::Error>(wire)
        };
        match tokio::time::timeout(config.connect_timeout, attempt).await {
            Ok(Ok(peer)) => {
                return Ok(Session {
                    peer,
                    _tracker: tracker,
                });
            }
            Ok(Err(error)) => last = Some(error),
            Err(_) => last = Some(anyhow::anyhow!("Jianpian P2P peer 握手超时")),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("Jianpian P2P 没有符合要求的完整 TCP 节点")))
}

fn parse_peers(body: &[u8], hash: &[u8; 16], own_uid: u64, config: &Config) -> Result<Vec<Peer>> {
    ensure!(
        body.len() >= 37 && body[0] == 0,
        "Jianpian P2P 不支持压缩或截断的节点列表"
    );
    ensure!(&body[1..17] == hash, "Jianpian P2P 节点列表 FileHash 不符");
    let count = usize::try_from(le32(body, 25)?)?;
    ensure!(
        count <= MAX_PEERS && body.len() == 37 + count * 54,
        "Jianpian P2P 节点列表长度无效"
    );
    let mut peers = Vec::new();
    for row in body[37..].chunks_exact(54) {
        let uid = le64(row, 0)?;
        let address = address(row, 8, 14)?;
        if uid != 0
            && uid != own_uid
            && row[43] == 100
            && row[44] & 4 != 0
            && config.permits(address)
            && !peers
                .iter()
                .any(|peer: &Peer| peer.uid == uid || peer.address == address)
        {
            peers.push(Peer { uid, address });
        }
    }
    Ok(peers)
}

fn validate_handshake(body: &[u8], meta: &FileMetadata, peer: &Peer) -> Result<()> {
    ensure!(
        body.len() == 203 && body[138] == 0,
        "Jianpian P2P peer 拒绝文件握手"
    );
    ensure!(
        body[114..130] == meta.file_hash
            && le64(body, 130)? == meta.size
            && le64(body, 139)? == peer.uid,
        "Jianpian P2P peer 文件或身份与 tracker 不符"
    );
    Ok(())
}

async fn read_verified(
    wire: &mut Wire,
    meta: &FileMetadata,
    offset: u64,
    end: u64,
    cached: &mut Option<VerifiedPiece>,
) -> Result<Vec<u8>> {
    let first = offset / meta.unit;
    let last = (end - 1) / meta.unit;
    let mut out = vec![0; usize::try_from(end - offset)?];
    for piece in first..=last {
        let begin = piece * meta.unit;
        let finish = (begin + meta.unit).min(meta.size);
        if cached.as_ref().is_none_or(|cached| cached.begin != begin) {
            // Drop the old piece before allocating a replacement, keeping the
            // reader's retained data bounded by one MAX_HASH_UNIT piece.
            *cached = None;
            let mut bytes = Vec::with_capacity(usize::try_from(finish - begin)?);
            let mut md5 = md5::Context::new();
            let mut position = begin;
            while position < finish {
                let batch_end = (position + BATCH_BLOCKS as u64 * BLOCK).min(finish);
                let batch = read_batch(wire, meta, position, batch_end).await?;
                md5.consume(&batch);
                bytes.extend_from_slice(&batch);
                position = batch_end;
            }
            let digest = md5.compute().0;
            ensure!(
                digest == meta.hashes[usize::try_from(piece)?],
                "Jianpian P2P 数据与 P2S AllHash 不符"
            );
            let mut verify = vec![0; 50];
            put16(&mut verify, 0, 23);
            verify[2..18].copy_from_slice(&meta.file_hash);
            put32(&mut verify, 18, 1);
            put64(&mut verify, 26, begin);
            put64(&mut verify, 34, finish - begin);
            wire.send(23, &verify).await?;
            let response = peer_response(wire, 24, &meta.file_hash).await?;
            validate_verify(&response, &verify, &digest)?;
            *cached = Some(VerifiedPiece { begin, bytes });
        }
        let bytes = &cached
            .as_ref()
            .context("Jianpian P2P 已验证分片缺失")?
            .bytes;
        let copy_start = begin.max(offset);
        let copy_end = finish.min(end);
        out[usize::try_from(copy_start - offset)?..usize::try_from(copy_end - offset)?]
            .copy_from_slice(
                &bytes[usize::try_from(copy_start - begin)?..usize::try_from(copy_end - begin)?],
            );
    }
    Ok(out)
}

async fn read_batch(wire: &mut Wire, meta: &FileMetadata, begin: u64, end: u64) -> Result<Vec<u8>> {
    let blocks = usize::try_from((end - begin).div_ceil(BLOCK))?;
    ensure!(
        begin.is_multiple_of(BLOCK) && blocks > 0 && blocks <= BATCH_BLOCKS,
        "Jianpian P2P 块请求范围无效"
    );
    let mut request = vec![0; 12 + blocks * 4];
    put32(&mut request, 8, blocks as u32);
    for index in 0..blocks {
        put32(
            &mut request,
            12 + index * 4,
            u32::try_from(begin / BLOCK + index as u64)?,
        );
    }
    wire.send(19, &request).await?;
    let mut data = vec![0; usize::try_from(end - begin)?];
    let mut received = vec![false; blocks];
    let mut remaining = blocks;
    while remaining > 0 {
        let body = peer_response(wire, 20, &meta.file_hash).await?;
        accept_data(
            &body,
            begin,
            end,
            meta.size,
            &mut data,
            &mut received,
            &mut remaining,
        )?;
    }
    Ok(data)
}

fn accept_data(
    body: &[u8],
    begin: u64,
    end: u64,
    size: u64,
    data: &mut [u8],
    received: &mut [bool],
    remaining: &mut usize,
) -> Result<()> {
    ensure!(body.len() >= 6, "Jianpian P2P 数据包截断");
    let length = usize::from(le16(body, 4)?);
    ensure!(
        length > 0 && length <= 8192 && body.len() == 6 + length,
        "Jianpian P2P 数据包长度无效"
    );
    let start = u64::from(le32(body, 0)?) * BLOCK;
    let finish = start
        .checked_add(length as u64)
        .context("Jianpian P2P 块偏移溢出")?;
    ensure!(
        start >= begin
            && finish <= end
            && finish <= size
            && ((length as u64).is_multiple_of(BLOCK) || finish == size),
        "Jianpian P2P 数据包超出请求块或 EOF"
    );
    let first = usize::try_from((start - begin) / BLOCK)?;
    let count = usize::try_from((length as u64).div_ceil(BLOCK))?;
    ensure!(
        received
            .get(first..first + count)
            .is_some_and(|entries| entries.iter().all(|present| !present)),
        "Jianpian P2P 重复或越界数据块"
    );
    let from = usize::try_from(start - begin)?;
    data.get_mut(from..from + length)
        .context("Jianpian P2P 数据超出缓冲区")?
        .copy_from_slice(&body[6..]);
    for present in &mut received[first..first + count] {
        *present = true;
    }
    *remaining -= count;
    Ok(())
}

async fn peer_response(wire: &mut Wire, expected: u16, hash: &[u8; 16]) -> Result<Vec<u8>> {
    for _ in 0..9 {
        let (command, body) = wire.receive().await?;
        if command == expected {
            return Ok(body);
        }
        ensure!(command == 22, "Jianpian P2P 收到非预期命令");
        validate_ranges(&body, hash)?;
    }
    bail!("Jianpian P2P 控制包超过预算")
}

fn validate_ranges(body: &[u8], hash: &[u8; 16]) -> Result<()> {
    ensure!(
        body.len() >= 34 && body[2..18] == *hash && body[18] <= 1,
        "Jianpian P2P 完成范围响应无效"
    );
    let width = usize::from(le16(body, 30)?);
    let count = usize::from(le16(body, 32)?);
    ensure!(
        [2, 4, 8, 16].contains(&width) && count * width <= 1300 && body.len() == 34 + count * width,
        "Jianpian P2P 完成范围长度无效"
    );
    Ok(())
}

fn validate_verify(body: &[u8], request: &[u8], digest: &[u8; 16]) -> Result<()> {
    ensure!(body.len() >= 92, "Jianpian P2P Verify 响应截断");
    let count = usize::from(le16(body, 90)?);
    // Android's outer CMD=24 response has the older inner CMD=57.
    ensure!(
        le16(body, 0)? == 57 && count == 0 && body.len() == 92,
        "Jianpian P2P Verify 响应头无效"
    );
    ensure!(
        body[2..42] == request[2..42] && &body[50..66] == digest,
        "Jianpian P2P Verify 范围或 MD5 不符"
    );
    Ok(())
}

struct Rc4 {
    state: [u8; 256],
    i: u8,
    j: u8,
}

impl Rc4 {
    fn new(key: &[u8]) -> Self {
        let mut state = [0; 256];
        for (index, value) in state.iter_mut().enumerate() {
            *value = index as u8;
        }
        let mut j = 0_u8;
        for i in 0..256 {
            j = j.wrapping_add(state[i]).wrapping_add(key[i % key.len()]);
            state.swap(i, usize::from(j));
        }
        Self { state, i: 0, j: 0 }
    }
    fn apply(&mut self, bytes: &mut [u8]) {
        for byte in bytes {
            self.i = self.i.wrapping_add(1);
            self.j = self.j.wrapping_add(self.state[usize::from(self.i)]);
            self.state.swap(usize::from(self.i), usize::from(self.j));
            let index =
                self.state[usize::from(self.i)].wrapping_add(self.state[usize::from(self.j)]);
            *byte ^= self.state[usize::from(index)];
        }
    }
}

struct Wire {
    stream: TcpStream,
    tx: Option<Rc4>,
    rx: Option<Rc4>,
}

impl Wire {
    fn new(stream: TcpStream) -> Self {
        Self {
            stream,
            tx: None,
            rx: None,
        }
    }
    async fn send(&mut self, command: u16, body: &[u8]) -> Result<()> {
        let seed = rand::thread_rng().next_u32();
        let bytes = encode(&mut self.tx, seed, command, body)?;
        self.stream
            .write_all(&bytes)
            .await
            .context("Jianpian P2P 发送失败")?;
        Ok(())
    }
    async fn receive(&mut self) -> Result<(u16, Vec<u8>)> {
        if self.rx.is_none() {
            let mut seed = [0; 4];
            self.stream.read_exact(&mut seed).await?;
            let key = u32::from_le_bytes(seed)
                .wrapping_add(PRIVATE_RC4)
                .to_le_bytes();
            let mut cipher = Rc4::new(&key);
            let mut header = [0; 12];
            self.stream.read_exact(&mut header).await?;
            cipher.apply(&mut header);
            ensure!(
                le32(&header, 0)? == MAGIC
                    && le32(&header, 4)? == 1
                    && matches!(le32(&header, 8)?, 1 | 3),
                "Jianpian P2P TCP 协议头无效"
            );
            self.rx = Some(cipher);
        }
        let cipher = self.rx.as_mut().context("Jianpian P2P 解密状态缺失")?;
        let mut header = [0; 6];
        self.stream.read_exact(&mut header).await?;
        cipher.apply(&mut header);
        let length = usize::try_from(le32(&header, 0)?)?;
        ensure!(
            (4..=MAX_FRAME).contains(&length),
            "Jianpian P2P TCP 帧长度超过预算"
        );
        let mut bytes = vec![0; length];
        self.stream.read_exact(&mut bytes).await?;
        cipher.apply(&mut bytes);
        let random = usize::try_from(le32(&bytes, 0)?)?;
        ensure!(
            random <= 16 && 4 + random <= bytes.len(),
            "Jianpian P2P 随机扩展无效"
        );
        Ok((le16(&header, 4)?, bytes[4 + random..].to_vec()))
    }
    async fn expect(&mut self, command: u16) -> Result<Vec<u8>> {
        let (actual, body) = self.receive().await?;
        ensure!(actual == command, "Jianpian P2P 响应命令不符");
        Ok(body)
    }
}

fn encode(state: &mut Option<Rc4>, seed: u32, command: u16, body: &[u8]) -> Result<Vec<u8>> {
    ensure!(body.len() <= MAX_FRAME - 4, "Jianpian P2P 发送帧超过预算");
    let first = state.is_none();
    let mut out = Vec::with_capacity(26 + body.len());
    if first {
        out.extend_from_slice(&seed.to_le_bytes());
        out.extend_from_slice(&MAGIC.to_le_bytes());
        out.extend_from_slice(&1_u32.to_le_bytes());
        // Compressed tracker lists are unsupported; advertise random bytes only.
        out.extend_from_slice(&1_u32.to_le_bytes());
        *state = Some(Rc4::new(&seed.wrapping_add(PRIVATE_RC4).to_le_bytes()));
    }
    out.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
    out.extend_from_slice(&command.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(body);
    state
        .as_mut()
        .context("Jianpian P2P 加密状态缺失")?
        .apply(&mut out[if first { 4 } else { 0 }..]);
    Ok(out)
}

fn le16(bytes: &[u8], offset: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(
        bytes
            .get(offset..offset + 2)
            .context("Jianpian P2P u16 截断")?
            .try_into()?,
    ))
}
fn le32(bytes: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        bytes
            .get(offset..offset + 4)
            .context("Jianpian P2P u32 截断")?
            .try_into()?,
    ))
}
fn le64(bytes: &[u8], offset: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(
        bytes
            .get(offset..offset + 8)
            .context("Jianpian P2P u64 截断")?
            .try_into()?,
    ))
}
fn put16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}
fn put32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
fn put64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}
fn address(bytes: &[u8], ip: usize, port: usize) -> Result<SocketAddrV4> {
    Ok(SocketAddrV4::new(
        Ipv4Addr::from(<[u8; 4]>::try_from(
            bytes.get(ip..ip + 4).context("Jianpian P2P IPv4 截断")?,
        )?),
        le16(bytes, port)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::{net::TcpListener, sync::Notify, task::JoinHandle};

    fn hex(text: &str) -> Vec<u8> {
        text.as_bytes()
            .chunks_exact(2)
            .map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap())
            .collect()
    }

    #[test]
    fn rc4_and_protocol_fixed_vectors_keep_stream_state() {
        let mut bytes = [0; 16];
        Rc4::new(&[1, 2, 3, 4, 5]).apply(&mut bytes);
        // RFC 6229, 40-bit key, stream offset zero.
        assert_eq!(bytes.as_slice(), hex("b2396305f03dc027ccc3524a0a1118a8"));
        let mut state = None;
        let bytes = encode(&mut state, 0xdb9e8ccd, 19, b"abc").unwrap();
        // Independent PowerShell implementation, key bytes 01 02 03 04.
        assert_eq!(
            bytes,
            hex("cd8c9edb3f7ba543efbc6f4d5dd694324072789576585bd1cfcd2f562b")
        );
        let mut header = bytes[4..16].to_vec();
        Rc4::new(&[1, 2, 3, 4]).apply(&mut header);
        assert_eq!(header, hex("239134220100000001000000"));
        let second = encode(&mut state, 0, 19, b"abc").unwrap();
        let mut reference = Rc4::new(&[1, 2, 3, 4]);
        let mut consumed = [0; 25];
        reference.apply(&mut consumed);
        let mut plain = hex("07000000130000000000616263");
        reference.apply(&mut plain);
        assert_eq!(second, plain);
    }

    #[test]
    fn metadata_checks_independent_hash_chain_and_piece_boundaries() {
        let piece = hex("900150983cd24fb0d6963f7d28e17f72");
        let file: [u8; 16] = hex("af5da9f45af7a300e3aded972f8ff687").try_into().unwrap();
        assert_eq!(FileMetadata::new(file, piece.clone(), 3).unwrap().size(), 3);
        assert!(FileMetadata::new([0; 16], piece.clone(), 3).is_err());
        assert!(FileMetadata::new(file, piece.clone(), 65537).is_err());
        assert!(FileMetadata::new(file, piece, 0).is_err());
        for (size, unit) in [
            (1, 65536),
            (33554432, 65536),
            (33554433, 131072),
            (1_u64 << 32, 1048576),
            ((1_u64 << 32) + 1, 2097152),
        ] {
            assert_eq!(hash_unit(size), unit);
        }
    }

    #[test]
    fn peer_policy_rejects_private_reserved_and_duplicate_nodes() {
        let config = Config::default();
        for ip in [
            "0.0.0.0",
            "10.0.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.168.0.1",
            "100.64.0.1",
            "198.18.0.1",
            "203.0.113.2",
            "224.0.0.1",
            "255.255.255.255",
        ] {
            assert!(
                !config.permits(SocketAddrV4::new(ip.parse().unwrap(), 8000)),
                "{ip}"
            );
        }
        assert!(config.permits("8.8.8.8:8000".parse().unwrap()));
        let mut body = vec![0; 37 + 108];
        put32(&mut body, 25, 2);
        for row in body[37..].chunks_exact_mut(54) {
            put64(row, 0, 7);
            row[8..12].copy_from_slice(&[8, 8, 8, 8]);
            put16(row, 14, 8000);
            row[43] = 100;
            row[44] = 4;
        }
        assert_eq!(parse_peers(&body, &[0; 16], 8, &config).unwrap().len(), 1);
        assert!(parse_peers(&body[..body.len() - 1], &[0; 16], 8, &config).is_err());
        body[0] = 1;
        assert!(parse_peers(&body, &[0; 16], 8, &config).is_err());
    }

    #[test]
    fn data_bounds_reject_overlap_wrong_index_and_partial_non_eof() {
        let mut data = vec![0; 2048];
        let mut received = vec![false; 2];
        let mut remaining = 2;
        let mut body = vec![0; 1030];
        put16(&mut body, 4, 1024);
        accept_data(
            &body,
            0,
            2048,
            2048,
            &mut data,
            &mut received,
            &mut remaining,
        )
        .unwrap();
        assert!(
            accept_data(
                &body,
                0,
                2048,
                2048,
                &mut data,
                &mut received,
                &mut remaining
            )
            .is_err()
        );
        put32(&mut body, 0, 2);
        assert!(
            accept_data(
                &body,
                0,
                2048,
                2048,
                &mut data,
                &mut received,
                &mut remaining
            )
            .is_err()
        );
        put32(&mut body, 0, 1);
        body.truncate(7);
        put16(&mut body, 4, 1);
        assert!(
            accept_data(
                &body,
                0,
                2048,
                2048,
                &mut data,
                &mut received,
                &mut remaining
            )
            .is_err()
        );
        assert_eq!(remaining, 1);
    }

    #[test]
    fn handshake_rejects_wrong_hash_size_and_uid() {
        let hash = hex("900150983cd24fb0d6963f7d28e17f72");
        let file = FileMetadata::new(md5::compute(&hash).0, hash, 3).unwrap();
        let peer = Peer {
            uid: 7,
            address: "8.8.8.8:8000".parse().unwrap(),
        };
        let mut valid = vec![0; 203];
        valid[114..130].copy_from_slice(&file.file_hash);
        put64(&mut valid, 130, 3);
        put64(&mut valid, 139, 7);
        validate_handshake(&valid, &file, &peer).unwrap();
        for position in [114, 130, 138, 139] {
            let mut invalid = valid.clone();
            invalid[position] ^= 1;
            assert!(validate_handshake(&invalid, &file, &peer).is_err());
        }
        assert!(validate_handshake(&valid[..202], &file, &peer).is_err());
    }

    #[tokio::test]
    async fn tcp_decoder_accepts_random_only_and_legacy_compression_capabilities() {
        for extension in [1_u8, 3] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let task = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = encode(&mut None, 0xdb9e8ccd, 19, b"abc").unwrap();
                bytes[12] ^= 1 ^ extension;
                stream.write_all(&bytes).await.unwrap();
            });
            let mut wire = Wire::new(TcpStream::connect(address).await.unwrap());
            assert_eq!(wire.receive().await.unwrap(), (19, b"abc".to_vec()));
            task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn tcp_decoder_rejects_bad_magic_version_flags_random_and_truncation() {
        for position in [4, 8, 12, 22, usize::MAX] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let task = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = encode(&mut None, 0xdb9e8ccd, 19, b"abc").unwrap();
                match position {
                    usize::MAX => bytes.truncate(9),
                    12 => bytes[position] ^= 4,
                    22 => bytes[position] ^= 17,
                    _ => bytes[position] ^= 1,
                }
                stream.write_all(&bytes).await.unwrap();
            });
            let mut wire = Wire::new(TcpStream::connect(address).await.unwrap());
            assert!(wire.receive().await.is_err());
            task.await.unwrap();
        }
    }

    #[derive(Clone, Copy)]
    enum Mode {
        Good,
        WrongIdentity,
        BadData,
        BadVerify,
        Duplicate,
        Stall,
        StallVerify,
        Oversized,
        Truncated,
    }

    #[derive(Default)]
    struct Traffic {
        requests: AtomicUsize,
        verifies: AtomicUsize,
    }

    impl Traffic {
        fn snapshot(&self) -> (usize, usize) {
            (
                self.requests.load(Ordering::SeqCst),
                self.verifies.load(Ordering::SeqCst),
            )
        }
    }

    struct Fixture {
        config: Config,
        meta: FileMetadata,
        data: Vec<u8>,
        requested: Arc<Notify>,
        verify_requested: Arc<Notify>,
        traffic: Arc<Traffic>,
        task: JoinHandle<Result<()>>,
    }

    async fn expect_peer_closed(wire: &mut Wire) -> Result<()> {
        let mut byte = [0; 1];
        match wire.stream.read(&mut byte).await {
            Ok(0) => Ok(()),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                ) =>
            {
                Ok(())
            }
            Ok(_) => bail!("cancelled reader sent unexpected peer bytes"),
            Err(error) => Err(error).context("waiting for cancelled reader to close peer"),
        }
    }

    async fn fixture(mode: Mode) -> Fixture {
        fixture_sized(mode, 70 * 1024 + 13).await
    }

    async fn fixture_sized(mode: Mode, size: usize) -> Fixture {
        let tracker = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tracker_addr = match tracker.local_addr().unwrap() {
            SocketAddr::V4(a) => a,
            _ => unreachable!(),
        };
        let peer_addr = match peer.local_addr().unwrap() {
            SocketAddr::V4(a) => a,
            _ => unreachable!(),
        };
        let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        let hashes: Vec<u8> = data
            .chunks(hash_unit(size as u64) as usize)
            .flat_map(|part| md5::compute(part).0)
            .collect();
        let meta = FileMetadata::new(md5::compute(&hashes).0, hashes, data.len() as u64).unwrap();
        let request = Arc::new(Notify::new());
        let notified = request.clone();
        let verify_requested = Arc::new(Notify::new());
        let verify_notified = verify_requested.clone();
        let traffic = Arc::new(Traffic::default());
        let counted = traffic.clone();
        let file = meta.clone();
        let content = data.clone();
        let task = tokio::spawn(async move {
            let mut reg = Wire::new(tracker.accept().await?.0);
            let register = reg.expect(1).await?;
            ensure!(
                register.len() == 108
                    && &register[..5] == b"jpali"
                    && &register[32..39] == b"1.0.0.1",
                "registration contract"
            );
            let mut response = vec![0; 40];
            put64(&mut response, 6, 123);
            response[20..24].copy_from_slice(&tracker_addr.ip().octets());
            put16(&mut response, 24, tracker_addr.port());
            reg.send(2, &response).await?;
            drop(reg);
            let mut proxy = Wire::new(tracker.accept().await?.0);
            let login = proxy.expect(3).await?;
            ensure!(
                login.len() == 142 && le64(&login, 96)? == 123,
                "login contract"
            );
            let mut response = vec![0; 22];
            response[2..6].copy_from_slice(&[127, 0, 0, 1]);
            proxy.send(4, &response).await?;
            let search = proxy.expect(12).await?;
            ensure!(
                search.len() == 33 && search[..16] == file.file_hash,
                "search contract"
            );
            let mut response = vec![0; 91];
            response[1..17].copy_from_slice(&file.file_hash);
            put32(&mut response, 25, 1);
            put64(&mut response, 37, 456);
            response[45..49].copy_from_slice(&peer_addr.ip().octets());
            put16(&mut response, 51, peer_addr.port());
            response[80] = 100;
            response[81] = 4;
            proxy.send(13, &response).await?;
            let mut wire = Wire::new(peer.accept().await?.0);
            let handshake = wire.expect(16).await?;
            ensure!(
                handshake.len() == 256
                    && handshake[168..184] == file.file_hash
                    && le64(&handshake, 184)? == file.size,
                "handshake contract"
            );
            let mut response = vec![0; 203];
            response[114..130].copy_from_slice(&file.file_hash);
            put64(&mut response, 130, file.size);
            put64(
                &mut response,
                139,
                if matches!(mode, Mode::WrongIdentity) {
                    457
                } else {
                    456
                },
            );
            wire.send(17, &response).await?;
            if matches!(mode, Mode::WrongIdentity) {
                return Ok(());
            }
            let ranges = wire.expect(21).await?;
            ensure!(
                ranges.len() == 34 && le16(&ranges, 0)? == 21 && le16(&ranges, 32)? == 0,
                "finish-range contract"
            );
            let mut response = ranges;
            put16(&mut response, 0, 22);
            wire.send(22, &response).await?;
            loop {
                let (cmd, request) = match wire.receive().await {
                    Ok(frame) => frame,
                    Err(_) => break,
                };
                match cmd {
                    19 => {
                        counted.requests.fetch_add(1, Ordering::SeqCst);
                        notified.notify_one();
                        if matches!(mode, Mode::Stall) {
                            expect_peer_closed(&mut wire).await?;
                            break;
                        }
                        if matches!(mode, Mode::Oversized | Mode::Truncated) {
                            let mut bytes = Vec::new();
                            bytes.extend_from_slice(
                                &(if matches!(mode, Mode::Oversized) {
                                    u32::MAX
                                } else {
                                    100
                                })
                                .to_le_bytes(),
                            );
                            bytes.extend_from_slice(&20_u16.to_le_bytes());
                            wire.tx.as_mut().unwrap().apply(&mut bytes);
                            wire.stream.write_all(&bytes).await?;
                            break;
                        }
                        let count = le32(&request, 8)? as usize;
                        ensure!(
                            count > 0 && count <= 64 && request.len() == 12 + count * 4,
                            "block request contract"
                        );
                        // Reverse order ensures the reader does not hash arrival order.
                        for n in (0..count).rev() {
                            let index = le32(&request, 12 + n * 4)?;
                            let from = index as usize * 1024;
                            let to = (from + 1024).min(content.len());
                            ensure!(from < to, "requested block out of file");
                            let mut response = vec![0; 6];
                            put32(&mut response, 0, index);
                            put16(&mut response, 4, (to - from) as u16);
                            response.extend_from_slice(&content[from..to]);
                            if matches!(mode, Mode::BadData) {
                                response[6] ^= 1;
                            }
                            if wire.send(20, &response).await.is_err() {
                                return Ok(());
                            }
                            if matches!(mode, Mode::Duplicate) {
                                let _ = wire.send(20, &response).await;
                                return Ok(());
                            }
                        }
                    }
                    23 => {
                        ensure!(
                            request.len() == 50
                                && le16(&request, 0)? == 23
                                && le32(&request, 18)? == 1
                                && le32(&request, 22)? == 0,
                            "verify contract"
                        );
                        counted.verifies.fetch_add(1, Ordering::SeqCst);
                        verify_notified.notify_one();
                        if matches!(mode, Mode::StallVerify) {
                            expect_peer_closed(&mut wire).await?;
                            break;
                        }
                        let begin = usize::try_from(le64(&request, 26)?)?;
                        let len = usize::try_from(le64(&request, 34)?)?;
                        let mut response = vec![0; 92];
                        response[..50].copy_from_slice(&request);
                        put16(&mut response, 0, 57);
                        response[50..66]
                            .copy_from_slice(&md5::compute(&content[begin..begin + len]).0);
                        if matches!(mode, Mode::BadVerify) {
                            response[50] ^= 1;
                        }
                        if wire.send(24, &response).await.is_err() {
                            break;
                        }
                    }
                    _ => bail!("unexpected fixture command {cmd}"),
                }
            }
            Ok(())
        });
        Fixture {
            config: Config {
                tracker: tracker_addr.to_string(),
                allow_loopback: true,
                ..Config::default()
            },
            meta,
            data,
            requested: request,
            verify_requested,
            traffic,
            task,
        }
    }

    async fn finish(task: JoinHandle<Result<()>>) {
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn tcp_cache_contract_reuses_verified_piece_for_sequential_and_seek_reads() {
        let f = fixture_sized(Mode::Good, 33_554_433).await;
        assert_eq!(f.meta.unit, 128 * 1024);
        let cancel = CancellationToken::new();
        let mut reader = P2pReader::open(f.meta, f.config, &cancel).await.unwrap();
        assert_eq!(
            reader.read_at(0, MAX_READ, &cancel).await.unwrap(),
            f.data[..MAX_READ]
        );
        assert_eq!(
            reader
                .read_at(MAX_READ as u64, MAX_READ, &cancel)
                .await
                .unwrap(),
            f.data[MAX_READ..2 * MAX_READ]
        );
        assert_eq!(
            reader.read_at(17, 33, &cancel).await.unwrap(),
            f.data[17..50]
        );
        let traffic = f.traffic.snapshot();
        drop(reader);
        finish(f.task).await;
        assert_eq!(
            traffic,
            (2, 1),
            "a verified 128 KiB piece needs only two data batches and one Verify, including cache hits"
        );
    }

    #[tokio::test]
    async fn tcp_cache_contract_cross_piece_reads_keep_only_the_most_recent_piece() {
        let f = fixture(Mode::Good).await;
        let cancel = CancellationToken::new();
        let mut reader = P2pReader::open(f.meta, f.config, &cancel).await.unwrap();
        let mut traffic = Vec::new();
        assert_eq!(
            reader.read_at(0, MAX_READ, &cancel).await.unwrap(),
            f.data[..MAX_READ]
        );
        traffic.push(f.traffic.snapshot());
        assert_eq!(
            reader.read_at(64000, 7000, &cancel).await.unwrap(),
            f.data[64000..71000]
        );
        traffic.push(f.traffic.snapshot());
        assert_eq!(
            reader
                .read_at((f.data.len() - 13) as u64, 13, &cancel)
                .await
                .unwrap(),
            f.data[f.data.len() - 13..]
        );
        traffic.push(f.traffic.snapshot());
        assert_eq!(reader.read_at(0, 16, &cancel).await.unwrap(), f.data[..16]);
        traffic.push(f.traffic.snapshot());
        drop(reader);
        finish(f.task).await;
        assert_eq!(
            traffic,
            [(1, 1), (2, 2), (2, 2), (3, 3)],
            "crossing pieces must reuse validated data and evict the previous piece"
        );
    }

    #[tokio::test]
    async fn tcp_cache_contract_corrupt_hash_or_verify_never_serves_candidate_bytes() {
        for mode in [Mode::BadData, Mode::BadVerify] {
            let f = fixture(mode).await;
            let cancel = CancellationToken::new();
            let mut reader = P2pReader::open(f.meta, f.config, &cancel).await.unwrap();
            assert!(reader.read_at(0, 32768, &cancel).await.is_err());
            let error = reader
                .read_at(0, 32768, &CancellationToken::new())
                .await
                .unwrap_err();
            assert!(error.to_string().contains("连接已失效"));
            let traffic = f.traffic.snapshot();
            drop(reader);
            finish(f.task).await;
            assert_eq!(traffic, (1, usize::from(matches!(mode, Mode::BadVerify))));
        }
    }

    #[tokio::test]
    async fn tcp_cache_contract_cancellation_before_verify_response_discards_candidate_piece() {
        let f = fixture(Mode::StallVerify).await;
        let cancel = CancellationToken::new();
        let mut reader = P2pReader::open(f.meta, f.config, &cancel).await.unwrap();
        {
            let operation = reader.read_at(0, 32768, &cancel);
            tokio::pin!(operation);
            tokio::time::timeout(Duration::from_secs(2), async {
                tokio::select! {
                    _ = f.verify_requested.notified() => {},
                    result = &mut operation => panic!("read completed without the Verify response: {result:?}"),
                }
            }).await.unwrap();
            cancel.cancel();
            assert!(operation.await.is_err());
        }
        let error = reader
            .read_at(0, 32768, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("连接已失效"));
        let traffic = f.traffic.snapshot();
        drop(reader);
        finish(f.task).await;
        assert_eq!(traffic, (1, 1));
    }

    #[tokio::test]
    async fn tcp_contract_reads_verified_cross_piece_range_and_eof() {
        let f = fixture(Mode::Good).await;
        let cancel = CancellationToken::new();
        let mut reader = P2pReader::open(f.meta, f.config, &cancel).await.unwrap();
        assert_eq!(
            reader.read_at(64000, 7000, &cancel).await.unwrap(),
            f.data[64000..71000]
        );
        assert_eq!(
            reader
                .read_at((f.data.len() - 13) as u64, 13, &cancel)
                .await
                .unwrap(),
            f.data[f.data.len() - 13..]
        );
        assert!(reader.read_at(0, MAX_READ + 1, &cancel).await.is_err());
        assert!(reader.read_at(u64::MAX, 1, &cancel).await.is_err());
        drop(reader);
        finish(f.task).await;
    }

    #[tokio::test]
    async fn tcp_contract_rejects_peer_identity_and_corrupt_block_verification() {
        for mode in [
            Mode::WrongIdentity,
            Mode::BadData,
            Mode::BadVerify,
            Mode::Duplicate,
            Mode::Oversized,
            Mode::Truncated,
        ] {
            let f = fixture(mode).await;
            let cancel = CancellationToken::new();
            let reader = P2pReader::open(f.meta, f.config, &cancel).await;
            if matches!(mode, Mode::WrongIdentity) {
                assert!(reader.is_err());
            } else {
                let mut reader = reader.unwrap();
                assert!(reader.read_at(0, 32, &cancel).await.is_err());
                assert!(reader.session.is_none());
                assert!(reader.read_at(0, 32, &cancel).await.is_err());
            }
            finish(f.task).await;
        }
    }

    #[tokio::test]
    async fn tcp_contract_cancellation_and_timeout_close_partial_session() {
        for cancelled in [false, true] {
            let mut f = fixture(Mode::Stall).await;
            f.config.read_timeout = Duration::from_millis(100);
            let cancel = CancellationToken::new();
            let mut reader = P2pReader::open(f.meta, f.config, &cancel).await.unwrap();
            {
                let operation = reader.read_at(0, 32, &cancel);
                tokio::pin!(operation);
                if cancelled {
                    tokio::select! { _=f.requested.notified()=>{},out=&mut operation=>panic!("read completed before cancellation: {out:?}") }
                    cancel.cancel();
                }
                assert!(operation.await.is_err());
            }
            assert!(reader.session.is_none());
            finish(f.task).await;
        }
    }

    #[tokio::test]
    async fn dropping_pending_read_closes_the_taken_session() {
        let f = fixture(Mode::Stall).await;
        let cancel = CancellationToken::new();
        let mut reader = P2pReader::open(f.meta, f.config, &cancel).await.unwrap();
        {
            let operation = reader.read_at(0, 32, &cancel);
            tokio::pin!(operation);
            tokio::select! {
                _ = f.requested.notified() => {},
                result = &mut operation => panic!("read unexpectedly completed: {result:?}"),
            }
        }
        assert!(reader.session.is_none());
        finish(f.task).await;
    }
}
