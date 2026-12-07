//! Passive UDP MPEG-TS and RTP/AVP MP2T (static PT 33) reception.
//! RFC 2250 §2: each RTP payload contains an integral number of 188-byte TS packets.
//! RFC 3550 §§5.1, 5.3.1: RTP v2, CSRC, extension and padding wire boundaries.
//! RFC 3551 table 5: MP2T uses PT 33 and a 90 kHz transport clock.
//! ITU-T H.222.0 §2.4.3: TS headers, adaptation fields and PID continuity.
//! https://www.rfc-editor.org/rfc/rfc2250
//! https://www.rfc-editor.org/rfc/rfc3550
//! https://www.rfc-editor.org/rfc/rfc3551
//! https://www.itu.int/rec/T-REC-H.222.0
//! https://docs.videolan.me/vlc-user/desktop/3.0/en/advanced/streaming/udp_url.html
//!
//! This receiving subset binds IP:port locally; IPv4 multicast joins that group
//! on the default interface. A single leading empty `@` is a receive marker,
//! not authentication. Source-address filters, interface queries, IPv6 multicast,
//! RTCP reports, SRTP, TS204/M2TS192 and packet-loss/reordering recovery are absent.
//! Media is never prefetched. The only background task waits for cancellation
//! and removes the owned socket, even while a Body read is pending but unpolled.
use anyhow::{Result, bail, ensure};
use axum::body::{Body, Bytes};
use futures_util::{future::poll_fn, stream};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    ops::Range,
    sync::{Arc, Mutex},
    task::Poll,
    time::Duration,
};
use tokio::{io::ReadBuf, net::UdpSocket, task::JoinHandle, time::timeout};
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

const TS_PACKET: usize = 188;
const MAX_DATAGRAM: usize = 65_536;
const MAX_URL: usize = 8192;
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Protocol {
    Udp,
    Rtp,
}
struct Address {
    protocol: Protocol,
    endpoint: SocketAddr,
}
impl Address {
    fn parse(raw: &str) -> Result<Self> {
        ensure!(
            !raw.is_empty()
                && raw.len() <= MAX_URL
                && !raw
                    .chars()
                    .any(|value| value.is_control() || value.is_whitespace() || value == '\\'),
            "UDP/RTP 接收地址为空、过长或包含控制字符、空白或反斜杠"
        );
        let (scheme, rest) = raw
            .split_once("://")
            .ok_or_else(|| anyhow::anyhow!("UDP/RTP 接收地址格式无效"))?;
        let protocol = match scheme.to_ascii_lowercase().as_str() {
            "udp" => Protocol::Udp,
            "rtp" => Protocol::Rtp,
            _ => bail!("仅支持 udp:// MPEG-TS 或 rtp:// RTP/AVP MP2T 接收"),
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let suffix = &rest[authority.len()..];
        ensure!(
            matches!(suffix, "" | "/"),
            "UDP/RTP 接收地址不支持路径、查询参数或片段"
        );
        let receiver_marker = authority.starts_with('@');
        let authority = authority.strip_prefix('@').unwrap_or(authority);
        ensure!(
            !authority.contains('@'),
            "UDP/RTP 不支持凭据、源地址过滤或多个接收标记"
        );
        let wildcard;
        let authority = if receiver_marker && authority.starts_with(':') {
            wildcard = format!("0.0.0.0{authority}");
            wildcard.as_str()
        } else {
            authority
        };
        let url = Url::parse(&format!("{scheme}://{authority}"))
            .map_err(|_| anyhow::anyhow!("UDP/RTP 接收地址格式无效"))?;
        ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "UDP/RTP 接收地址不支持凭据、查询参数或片段"
        );
        let ip = match url.host() {
            Some(Host::Ipv4(value)) => IpAddr::V4(value),
            Some(Host::Ipv6(value)) => IpAddr::V6(value),
            Some(Host::Domain(value)) => value.parse::<IpAddr>().map_err(|_| {
                anyhow::anyhow!("UDP/RTP 接收端点必须是明确的本地 IP 或 IPv4 组播 IP；不解析主机名")
            })?,
            None => bail!("UDP/RTP 接收地址缺少 IP"),
        };
        let port = url
            .port()
            .filter(|value| *value != 0)
            .ok_or_else(|| anyhow::anyhow!("UDP/RTP 接收地址必须有非零端口"))?;
        match ip {
            IpAddr::V4(value) => ensure!(!value.is_broadcast(), "UDP/RTP 不接收广播地址"),
            IpAddr::V6(value) => ensure!(
                !value.is_multicast() && value.to_ipv4_mapped().is_none(),
                "UDP/RTP IPv6 组播接口及映射 IPv4 地址尚未支持"
            ),
        }
        Ok(Self {
            protocol,
            endpoint: SocketAddr::new(ip, port),
        })
    }
    fn bind(&self) -> Result<UdpSocket> {
        let endpoint = match self.endpoint.ip() {
            IpAddr::V4(group) if group.is_multicast() => {
                SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), self.endpoint.port())
            }
            _ => self.endpoint,
        };
        let socket = std::net::UdpSocket::bind(endpoint).map_err(|_| {
            anyhow::anyhow!("UDP/RTP 无法绑定本地接收端口；端点必须属于本机且端口未占用")
        })?;
        if let IpAddr::V4(group) = self.endpoint.ip()
            && group.is_multicast()
        {
            socket
                .join_multicast_v4(&group, &Ipv4Addr::UNSPECIFIED)
                .map_err(|_| anyhow::anyhow!("UDP/RTP 无法在默认 IPv4 接口加入组播组"))?;
        }
        socket
            .set_nonblocking(true)
            .map_err(|_| anyhow::anyhow!("UDP/RTP 无法设置非阻塞接收"))?;
        UdpSocket::from_std(socket).map_err(|_| anyhow::anyhow!("UDP/RTP 无法注册接收套接字"))
    }
}
pub(super) fn validate(address: &str) -> Result<()> {
    Address::parse(address).map(|_| ())
}

struct SocketOwner {
    socket: Mutex<Option<UdpSocket>>,
    stopped: CancellationToken,
    #[cfg(test)]
    received: std::sync::atomic::AtomicUsize,
}
impl SocketOwner {
    fn close(&self) {
        self.stopped.cancel();
        // Cleanup must still release the port if an unrelated panic poisoned a lock.
        self.socket
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }
    async fn datagram(&self, bytes: &mut [u8]) -> Result<(usize, SocketAddr)> {
        poll_fn(|cx| {
            let guard = match self.socket.lock() {
                Ok(guard) => guard,
                Err(_) => return Poll::Ready(Err(anyhow::anyhow!("UDP/RTP 接收套接字状态异常"))),
            };
            let Some(socket) = guard.as_ref() else {
                return Poll::Ready(Err(anyhow::anyhow!("UDP/RTP 接收已关闭或取消")));
            };
            // No socket reference survives this poll. Cancellation can drop it
            // even if the consumer never polls this pending read again.
            let mut buffer = ReadBuf::new(bytes);
            match socket.poll_recv_from(cx, &mut buffer) {
                Poll::Ready(Ok(sender)) => {
                    #[cfg(test)]
                    self.received
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Poll::Ready(Ok((buffer.filled().len(), sender)))
                }
                Poll::Ready(Err(_)) => {
                    Poll::Ready(Err(anyhow::anyhow!("UDP/RTP 接收报文失败或已截断")))
                }
                Poll::Pending => Poll::Pending,
            }
        })
        .await
    }
}
#[derive(Clone, Copy)]
struct RtpState {
    sequence: u16,
    ssrc: u32,
}
struct Receiver {
    owner: Arc<SocketOwner>,
    watch: JoinHandle<()>,
    cancel: CancellationToken,
    protocol: Protocol,
    sender: Option<SocketAddr>,
    rtp: Option<RtpState>,
    continuity: Box<[Option<u8>; 8192]>,
    idle: Duration,
}
impl Drop for Receiver {
    fn drop(&mut self) {
        self.owner.close();
        self.watch.abort();
    }
}
impl Receiver {
    fn bind(address: Address, cancel: CancellationToken, idle: Duration) -> Result<Self> {
        let owner = Arc::new(SocketOwner {
            socket: Mutex::new(Some(address.bind()?)),
            stopped: CancellationToken::new(),
            #[cfg(test)]
            received: std::sync::atomic::AtomicUsize::new(0),
        });
        let observer = owner.clone();
        let token = cancel.clone();
        let watch = tokio::spawn(async move {
            token.cancelled().await;
            observer.close();
        });
        Ok(Self {
            owner,
            watch,
            cancel,
            protocol: address.protocol,
            sender: None,
            rtp: None,
            continuity: Box::new([None; 8192]),
            idle,
        })
    }
    async fn receive(&mut self) -> Result<Bytes> {
        let mut bytes = vec![0; MAX_DATAGRAM];
        let (length, sender) = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => bail!("UDP/RTP 接收已取消"),
            _ = self.owner.stopped.cancelled() => bail!("UDP/RTP 接收已关闭"),
            result = timeout(self.idle, self.owner.datagram(&mut bytes)) => result.map_err(|_| anyhow::anyhow!("UDP/RTP 等待 MPEG-TS 报文超时"))??,
        };
        ensure!(
            length != 0 && length < MAX_DATAGRAM,
            "UDP/RTP 报文为空或超过接收预算"
        );
        ensure!(
            self.sender.is_none_or(|previous| previous == sender),
            "UDP/RTP 发送端发生变化；不合并多个未认证源"
        );
        bytes.truncate(length);
        let payload = if self.protocol == Protocol::Rtp {
            let (state, range) = rtp_payload(&bytes)?;
            if let Some(previous) = self.rtp {
                ensure!(
                    previous.ssrc == state.ssrc,
                    "RTP SSRC 发生变化；需重新建立接收会话"
                );
                ensure!(
                    previous.sequence.wrapping_add(1) == state.sequence,
                    "RTP 序号不连续：检测到丢包、重复或乱序；当前不做恢复"
                );
            }
            self.rtp = Some(state);
            range
        } else {
            0..length
        };
        validate_ts(&bytes[payload.clone()], &mut self.continuity)?;
        self.sender = Some(sender);
        let size = payload.len();
        bytes.copy_within(payload, 0);
        bytes.truncate(size);
        Ok(Bytes::from(bytes))
    }
    fn into_body(self, first: Bytes) -> Body {
        Body::from_stream(stream::try_unfold(
            (self, Some(first)),
            |(mut receiver, pending)| async move {
                if receiver.cancel.is_cancelled() || receiver.owner.stopped.is_cancelled() {
                    return Err(std::io::Error::other("UDP/RTP 接收已取消或关闭"));
                }
                let bytes = match pending {
                    Some(first) => first,
                    None => receiver
                        .receive()
                        .await
                        .map_err(|error| std::io::Error::other(error.to_string()))?,
                };
                Ok::<_, std::io::Error>(Some((bytes, (receiver, None))))
            },
        ))
    }
}
fn rtp_payload(bytes: &[u8]) -> Result<(RtpState, Range<usize>)> {
    ensure!(
        bytes.len() >= 12 && bytes[0] >> 6 == 2,
        "RTP v2 固定头缺失或版本不受支持"
    );
    ensure!(
        bytes[1] & 0x7f == 33,
        "RTP 仅支持静态 PT33 的 RTP/AVP MP2T；不支持动态 PT、RTCP 或 SRTP"
    );
    let mut start = 12 + usize::from(bytes[0] & 15) * 4;
    ensure!(start <= bytes.len(), "RTP CSRC 列表截断");
    if bytes[0] & 0x10 != 0 {
        let extension = bytes
            .get(start..start + 4)
            .ok_or_else(|| anyhow::anyhow!("RTP 扩展头截断"))?;
        let words = usize::from(u16::from_be_bytes([extension[2], extension[3]]));
        start += 4 + words * 4;
        ensure!(start <= bytes.len(), "RTP 扩展字段超过报文边界");
    }
    let padding = if bytes[0] & 0x20 != 0 {
        let padding = usize::from(*bytes.last().expect("fixed RTP header exists"));
        ensure!(
            padding != 0 && padding <= bytes.len() - start,
            "RTP 填充长度无效或覆盖头部"
        );
        padding
    } else {
        0
    };
    let end = bytes.len() - padding;
    ensure!(start < end, "RTP MP2T 负载为空");
    Ok((
        RtpState {
            sequence: u16::from_be_bytes([bytes[2], bytes[3]]),
            ssrc: u32::from_be_bytes(bytes[8..12].try_into().expect("fixed RTP header exists")),
        },
        start..end,
    ))
}
fn validate_ts(bytes: &[u8], continuity: &mut [Option<u8>; 8192]) -> Result<()> {
    ensure!(
        !bytes.is_empty() && bytes.len().is_multiple_of(TS_PACKET),
        "MPEG-TS 必须由完整 188 字节包组成；不支持 M2TS192、TS204 或跨报文拼接"
    );
    for packet in bytes.as_chunks::<TS_PACKET>().0 {
        ensure!(
            packet[0] == 0x47,
            "MPEG-TS 同步字节无效；不扫描或丢弃损坏数据"
        );
        ensure!(packet[1] & 0x80 == 0, "MPEG-TS TEI 标记传输错误");
        ensure!(packet[3] & 0xc0 == 0, "MPEG-TS 加扰或加密负载尚未支持");
        let pid = (usize::from(packet[1] & 31) << 8) | usize::from(packet[2]);
        let adaptation = (packet[3] >> 4) & 3;
        let counter = packet[3] & 15;
        ensure!(
            adaptation != 0,
            "MPEG-TS adaptation_field_control 使用保留值"
        );
        ensure!(pid != 8191 || adaptation == 1, "MPEG-TS 空包不得带适配字段");
        if adaptation & 2 != 0 {
            let length = usize::from(packet[4]);
            ensure!(
                if adaptation == 2 {
                    length == 183
                } else {
                    length <= 182
                },
                "MPEG-TS 适配字段长度与负载标记不一致"
            );
            let field = &packet[5..5 + length];
            if let Some(flags) = field.first() {
                ensure!(
                    flags & 0x80 == 0 || continuity[pid].is_none(),
                    "MPEG-TS 显式不连续标记；需重新建立接收会话"
                );
                validate_adaptation(field)?;
            }
        }
        if pid != 8191 {
            if let Some(previous) = continuity[pid] {
                let expected = if adaptation & 1 != 0 {
                    (previous + 1) & 15
                } else {
                    previous
                };
                ensure!(
                    counter == expected,
                    "MPEG-TS PID 连续计数中断：检测到丢包、重复或乱序；当前不做恢复"
                );
            }
            continuity[pid] = Some(counter);
        }
    }
    Ok(())
}
fn validate_adaptation(field: &[u8]) -> Result<()> {
    let flags = field[0];
    let mut offset = 1;
    for flag in [0x10, 8] {
        if flags & flag != 0 {
            let clock = field
                .get(offset..offset + 6)
                .ok_or_else(|| anyhow::anyhow!("MPEG-TS PCR/OPCR 字段截断"))?;
            ensure!(
                clock[4] & 0x7e == 0x7e
                    && (u16::from(clock[4] & 1) << 8 | u16::from(clock[5])) < 300,
                "MPEG-TS PCR/OPCR 保留位或扩展无效"
            );
            offset += 6;
        }
    }
    if flags & 4 != 0 {
        offset += 1;
        ensure!(offset <= field.len(), "MPEG-TS 拼接倒计数字段截断");
    }
    for flag in [2, 1] {
        if flags & flag != 0 {
            let length = usize::from(
                *field
                    .get(offset)
                    .ok_or_else(|| anyhow::anyhow!("MPEG-TS 适配扩展长度截断"))?,
            );
            offset += 1 + length;
            ensure!(offset <= field.len(), "MPEG-TS 适配扩展超过字段边界");
        }
    }
    ensure!(
        field[offset..].iter().all(|byte| *byte == 0xff),
        "MPEG-TS 适配字段填充不是 0xff"
    );
    Ok(())
}

/// Returns only after receiving and validating real TS packets, without decoding them.
/// The Body forwards original TS bytes; no media/control payload is transmitted.
pub(crate) async fn open(address: &str, cancel: CancellationToken) -> Result<Body> {
    open_with_timing(address, cancel, OPEN_TIMEOUT, IDLE_TIMEOUT).await
}
async fn open_with_timing(
    address: &str,
    cancel: CancellationToken,
    opening: Duration,
    idle: Duration,
) -> Result<Body> {
    let address = Address::parse(address)?;
    let guard = cancel.clone();
    tokio::select! {
        biased;
        _ = guard.cancelled() => bail!("UDP/RTP 接收建立已取消"),
        result = timeout(opening, async {
            let mut receiver = Receiver::bind(address, cancel, idle)?;
            let first = receiver.receive().await?;
            Ok(receiver.into_body(first))
        }) => result.map_err(|_| anyhow::anyhow!("UDP/RTP 等待首批 MPEG-TS 报文超时"))?,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{StreamExt, poll};
    use std::sync::atomic::Ordering;
    use tokio::time::sleep;

    fn endpoint() -> SocketAddr {
        std::net::UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
    }
    fn packet(pid: u16, cc: u8) -> Vec<u8> {
        let mut bytes = vec![0xff; 188];
        bytes[..4].copy_from_slice(&[0x47, (pid >> 8) as u8, pid as u8, 0x10 | cc]);
        bytes
    }
    fn rtp(sequence: u16, ssrc: u32, ts: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0x80, 33];
        bytes.extend(sequence.to_be_bytes());
        bytes.extend([0, 1, 0x5f, 0x90]);
        bytes.extend(ssrc.to_be_bytes());
        bytes.extend(ts);
        bytes
    }
    fn receiver(protocol: &str, endpoint: SocketAddr, cancel: CancellationToken) -> Receiver {
        Receiver::bind(
            Address::parse(&format!("{protocol}://{endpoint}")).unwrap(),
            cancel,
            Duration::from_secs(1),
        )
        .unwrap()
    }
    async fn wait_released(endpoint: SocketAddr) {
        timeout(Duration::from_secs(1), async {
            loop {
                match std::net::UdpSocket::bind(endpoint) {
                    Ok(socket) => {
                        drop(socket);
                        return;
                    }
                    Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse),
                }
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("receiver retained local UDP port");
    }
    async fn send_first(
        protocol: &str,
        cancel: CancellationToken,
    ) -> (Body, UdpSocket, SocketAddr) {
        let endpoint = endpoint();
        let address = format!("{protocol}://{endpoint}");
        let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let future = open(&address, cancel);
        tokio::pin!(future);
        assert!(poll!(future.as_mut()).is_pending());
        let ts = packet(256, 15);
        sender
            .send_to(
                &if protocol == "rtp" {
                    rtp(65535, 0x12345678, &ts)
                } else {
                    ts
                },
                endpoint,
            )
            .await
            .unwrap();
        (future.await.unwrap(), sender, endpoint)
    }

    #[test]
    fn uri_receive_markers_wildcard_multicast_and_explicit_binding_are_unambiguous() {
        for (raw, expected) in [
            ("udp://@:1234", "0.0.0.0:1234"),
            ("udp://@127.0.0.1:1234", "127.0.0.1:1234"),
            ("udp://@225.0.0.42:1234", "225.0.0.42:1234"),
            ("udp://127.0.0.1:1234", "127.0.0.1:1234"),
            ("rtp://127.0.0.1:1234/", "127.0.0.1:1234"),
            ("udp://[::1]:1234", "[::1]:1234"),
        ] {
            validate(raw).unwrap();
            assert_eq!(Address::parse(raw).unwrap().endpoint.to_string(), expected);
        }
    }
    #[test]
    fn uri_rejects_credentials_queries_paths_broadcast_and_unsupported_formats() {
        for raw in [
            "udp://127.0.0.1",
            "udp://127.0.0.1:0",
            "udp://:1234",
            "udp://localhost:1234",
            "udp://127.0.0.1:1234/path",
            "udp://127.0.0.1:1234/a/../",
            "udp://127.0.0.1:1234?interface=private-secret",
            "udp://127.0.0.1:1234#private-secret",
            "udp://user:private-secret@127.0.0.1:1234",
            "udp://127.0.0.2@127.0.0.1:1234",
            "udp://@@127.0.0.1:1234",
            "udp://127.0.0.1:1234\u{0}private-secret",
            "udp://127.0.0.1:1234\tprivate-secret",
            "udp://127.0.0.1:1234\\private-secret",
            "udp://255.255.255.255:1234",
            "udp://[ff02::1]:1234",
            "udp://[::ffff:255.255.255.255]:1234",
            "srtp://127.0.0.1:1234",
            "udplite://127.0.0.1:1234",
            "http://127.0.0.1:1234",
        ] {
            let error = validate(raw).unwrap_err().to_string();
            assert!(!error.contains("private-secret"), "error reflected input");
        }
        assert!(validate(&format!("udp://127.0.0.1:1234/{}", "a".repeat(MAX_URL))).is_err());
    }
    #[test]
    fn golden_rtp_csrc_extension_padding_and_marker_strip_exactly() {
        let ts = packet(0x100, 7);
        let mut bytes = vec![
            0xb2, 0xa1, 0x12, 0x34, 0, 1, 0x5f, 0x90, 0x89, 0xab, 0xcd, 0xef,
        ];
        bytes.extend([0, 0, 0, 1, 0, 0, 0, 2]);
        bytes.extend([0xbe, 0xde, 0, 1, 0x10, 0x22, 0, 0]);
        bytes.extend(&ts);
        bytes.extend([0, 0, 0, 4]);
        let (state, payload) = rtp_payload(&bytes).unwrap();
        assert_eq!((state.sequence, state.ssrc), (0x1234, 0x89ab_cdef));
        assert_eq!(payload, 28..216);
        assert_eq!(&bytes[payload], ts);
    }
    #[test]
    fn rtp_malformed_headers_and_unnegotiated_payload_types_fail_closed() {
        let valid = rtp(1, 2, &packet(100, 0));
        for bytes in [vec![], vec![0x80; 11], vec![0; 12]] {
            assert!(rtp_payload(&bytes).is_err());
        }
        for (offset, value) in [(0, 0x40), (1, 32), (1, 96), (1, 200)] {
            let mut bytes = valid.clone();
            bytes[offset] = value;
            assert!(rtp_payload(&bytes).is_err());
        }
        let mut bytes = valid[..12].to_vec();
        bytes[0] = 0x8f;
        assert!(rtp_payload(&bytes).is_err());
        let mut bytes = valid[..12].to_vec();
        bytes[0] = 0x90;
        assert!(rtp_payload(&bytes).is_err());
        bytes.extend([0xbe, 0xde, 0xff, 0xff]);
        assert!(rtp_payload(&bytes).is_err());
        let mut bytes = valid.clone();
        bytes[0] |= 0x20;
        *bytes.last_mut().unwrap() = 0;
        assert!(rtp_payload(&bytes).is_err());
        *bytes.last_mut().unwrap() = 255;
        assert!(rtp_payload(&bytes).is_err());
        assert!(rtp_payload(&valid[..12]).is_err());
    }
    #[test]
    fn ts_alignment_sync_tei_scrambling_and_adaptation_lengths_are_validated() {
        let original = packet(100, 0);
        for (index, value) in [
            (0, 0x46),
            (1, 0x80),
            (3, 0x90),
            (3, 0),
            (3, 0x20),
            (3, 0x30),
        ] {
            let mut bytes = original.clone();
            bytes[index] = value;
            assert!(validate_ts(&bytes, &mut [None; 8192]).is_err());
        }
        for length in [0, 1, 187, 189, 192, 204] {
            assert!(validate_ts(&vec![0x47; length], &mut [None; 8192]).is_err());
        }
        let mut null = packet(8191, 0);
        null[3] = 0x20;
        null[4] = 183;
        null[5] = 0;
        assert!(validate_ts(&null, &mut [None; 8192]).is_err());
        let mut two = original.clone();
        two.extend(packet(200, 8));
        validate_ts(&two, &mut [None; 8192]).unwrap();
    }
    #[test]
    fn ts_pid_continuity_wraps_and_adaptation_only_does_not_increment() {
        let mut state = [None; 8192];
        validate_ts(&packet(100, 15), &mut state).unwrap();
        let mut adaptation = packet(100, 15);
        adaptation[3] = 0x2f;
        adaptation[4] = 183;
        adaptation[5] = 0;
        validate_ts(&adaptation, &mut state).unwrap();
        validate_ts(&packet(100, 0), &mut state).unwrap();
        validate_ts(&packet(200, 4), &mut state).unwrap();
        assert!(
            validate_ts(&packet(100, 0), &mut state)
                .unwrap_err()
                .to_string()
                .contains("重复")
        );
        assert!(validate_ts(&packet(100, 2), &mut state).is_err());
        let mut discontinuity = packet(100, 1);
        discontinuity[3] = 0x31;
        discontinuity[4] = 1;
        discontinuity[5] = 0x80;
        assert!(validate_ts(&discontinuity, &mut state).is_err());
        validate_ts(&discontinuity, &mut [None; 8192]).unwrap();
        let mut nulls = packet(8191, 0);
        nulls.extend(packet(8191, 12));
        validate_ts(&nulls, &mut state).unwrap();
    }
    #[test]
    fn ts_adaptation_optional_fields_are_bounded_and_pcr_is_validated() {
        validate_adaptation(&[0x10, 0, 0, 0, 0, 0x7e, 0, 0xff]).unwrap();
        for bytes in [
            &[0x10, 0, 0][..],
            &[0x10, 0, 0, 0, 0, 0, 0][..],
            &[0x10, 0, 0, 0, 0, 0x7f, 0xff][..],
            &[4][..],
            &[2, 2, 0][..],
            &[1, 2, 0][..],
            &[0, 0][..],
        ] {
            assert!(validate_adaptation(bytes).is_err());
        }
        validate_adaptation(&[3, 2, 0x55, 0x66, 1, 0xff, 0xff]).unwrap();
    }
    #[tokio::test]
    async fn udp_open_waits_for_real_packets_and_body_preserves_original_ts() {
        let (body, sender, endpoint) = send_first("udp", CancellationToken::new()).await;
        let mut stream = body.into_data_stream();
        assert_eq!(stream.next().await.unwrap().unwrap(), packet(256, 15));
        let mut second = packet(256, 0);
        second.extend(packet(100, 9));
        sender.send_to(&second, endpoint).await.unwrap();
        assert_eq!(stream.next().await.unwrap().unwrap(), second);
        drop(stream);
        wait_released(endpoint).await;
    }
    #[tokio::test]
    async fn rtp_pt33_strips_headers_wraps_sequences_and_transmits_nothing() {
        let (body, sender, endpoint) = send_first("rtp", CancellationToken::new()).await;
        let mut stream = body.into_data_stream();
        assert_eq!(stream.next().await.unwrap().unwrap(), packet(256, 15));
        sender
            .send_to(&rtp(0, 0x12345678, &packet(256, 0)), endpoint)
            .await
            .unwrap();
        assert_eq!(stream.next().await.unwrap().unwrap(), packet(256, 0));
        let mut bytes = [0; 32];
        assert!(
            timeout(Duration::from_millis(30), sender.recv_from(&mut bytes))
                .await
                .is_err()
        );
        drop(stream);
        wait_released(endpoint).await;
    }
    #[tokio::test]
    async fn rtp_gaps_duplicates_reordering_and_ssrc_changes_end_body_with_error() {
        for (sequence, ssrc) in [
            (1, 0x12345678),
            (65535, 0x12345678),
            (65534, 0x12345678),
            (0, 0x99999999),
        ] {
            let (body, sender, endpoint) = send_first("rtp", CancellationToken::new()).await;
            let mut stream = body.into_data_stream();
            stream.next().await.unwrap().unwrap();
            sender
                .send_to(&rtp(sequence, ssrc, &packet(256, 0)), endpoint)
                .await
                .unwrap();
            assert!(stream.next().await.unwrap().is_err());
            wait_released(endpoint).await;
            drop(stream);
        }
    }
    #[tokio::test]
    async fn raw_udp_detects_ts_gaps_and_does_not_merge_multiple_senders() {
        for changed_sender in [false, true] {
            let (body, sender, endpoint) = send_first("udp", CancellationToken::new()).await;
            let mut stream = body.into_data_stream();
            stream.next().await.unwrap().unwrap();
            let other = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            if changed_sender {
                other.send_to(&packet(256, 0), endpoint).await.unwrap();
            } else {
                sender.send_to(&packet(256, 2), endpoint).await.unwrap();
            }
            assert!(stream.next().await.unwrap().is_err());
            drop(stream);
            wait_released(endpoint).await;
        }
    }
    #[tokio::test]
    async fn first_datagram_must_be_valid_and_failures_release_the_port() {
        for protocol in ["udp", "rtp"] {
            let endpoint = endpoint();
            let address = format!("{protocol}://{endpoint}");
            let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let future = open(&address, CancellationToken::new());
            tokio::pin!(future);
            assert!(poll!(future.as_mut()).is_pending());
            sender.send_to(b"not media", endpoint).await.unwrap();
            assert!(future.await.is_err());
            wait_released(endpoint).await;
        }
    }
    #[tokio::test]
    async fn opening_and_idle_deadlines_are_finite_and_cleanup_is_deterministic() {
        let endpoint = endpoint();
        let address = format!("udp://{endpoint}");
        assert!(
            open_with_timing(
                &address,
                CancellationToken::new(),
                Duration::from_millis(30),
                Duration::from_secs(1)
            )
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("首批")
        );
        wait_released(endpoint).await;
        let mut receiver = receiver("udp", endpoint, CancellationToken::new());
        receiver.idle = Duration::from_millis(30);
        let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        sender.send_to(&packet(256, 0), endpoint).await.unwrap();
        let first = receiver.receive().await.unwrap();
        let mut stream = receiver.into_body(first).into_data_stream();
        stream.next().await.unwrap().unwrap();
        assert!(
            stream
                .next()
                .await
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("超时")
        );
        wait_released(endpoint).await;
        drop(stream);
    }
    #[tokio::test]
    async fn cancellation_before_first_packet_closes_even_an_unpolled_open_future() {
        let endpoint = endpoint();
        let address = format!("udp://{endpoint}");
        let cancel = CancellationToken::new();
        let future = open(&address, cancel.clone());
        tokio::pin!(future);
        assert!(poll!(future.as_mut()).is_pending());
        cancel.cancel();
        wait_released(endpoint).await;
        assert!(future.await.err().unwrap().to_string().contains("取消"));
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(open(&address, cancel).await.is_err());
        wait_released(endpoint).await;
    }
    #[tokio::test]
    async fn cancellation_releases_unpolled_body_and_unpolled_pending_body_read() {
        for pending_read in [false, true] {
            let cancel = CancellationToken::new();
            let (body, _sender, endpoint) = send_first("udp", cancel.clone()).await;
            let mut stream = body.into_data_stream();
            if pending_read {
                stream.next().await.unwrap().unwrap();
                let future = stream.next();
                tokio::pin!(future);
                assert!(poll!(future.as_mut()).is_pending());
                cancel.cancel();
                wait_released(endpoint).await;
            } else {
                cancel.cancel();
                wait_released(endpoint).await;
            }
            // Keep the Body alive until another socket independently binds its port.
            drop(stream);
        }
    }
    #[tokio::test]
    async fn body_drop_releases_port_immediately_and_watcher_does_not_retain_owner() {
        let endpoint = endpoint();
        let mut receiver = receiver("udp", endpoint, CancellationToken::new());
        let observer = Arc::downgrade(&receiver.owner);
        let watcher = receiver.watch.abort_handle();
        let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        sender.send_to(&packet(256, 0), endpoint).await.unwrap();
        let first = receiver.receive().await.unwrap();
        let body = receiver.into_body(first);
        drop(body);
        let replacement = std::net::UdpSocket::bind(endpoint).expect("Body Drop retained port");
        drop(replacement);
        for _ in 0..64 {
            if watcher.is_finished() && observer.upgrade().is_none() {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("Body Drop retained cancellation task or owner");
    }
    #[tokio::test]
    async fn receiving_has_no_background_read_or_application_packet_queue() {
        let endpoint = endpoint();
        let mut receiver = receiver("udp", endpoint, CancellationToken::new());
        let owner = receiver.owner.clone();
        let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        sender.send_to(&packet(256, 0), endpoint).await.unwrap();
        let first = receiver.receive().await.unwrap();
        assert_eq!(first.len(), 188);
        let body = receiver.into_body(first);
        sender.send_to(&packet(256, 1), endpoint).await.unwrap();
        sleep(Duration::from_millis(30)).await;
        assert_eq!(owner.received.load(Ordering::SeqCst), 1);
        let mut stream = body.into_data_stream();
        stream.next().await.unwrap().unwrap();
        assert_eq!(owner.received.load(Ordering::SeqCst), 1);
        assert_eq!(stream.next().await.unwrap().unwrap(), packet(256, 1));
        assert_eq!(owner.received.load(Ordering::SeqCst), 2);
        assert_eq!(std::mem::size_of::<[Option<u8>; 8192]>(), 16 * 1024);
        assert_eq!(MAX_DATAGRAM, 65536);
        drop(stream);
        assert!(owner.socket.lock().unwrap().is_none());
    }
    #[tokio::test]
    async fn official_wildcard_receive_form_binds_and_receives_local_ts() {
        let endpoint = endpoint();
        let address = format!("udp://@:{}", endpoint.port());
        let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let future = open(&address, CancellationToken::new());
        tokio::pin!(future);
        assert!(poll!(future.as_mut()).is_pending());
        sender.send_to(&packet(256, 0), endpoint).await.unwrap();
        let body = future.await.unwrap();
        let mut stream = body.into_data_stream();
        assert_eq!(stream.next().await.unwrap().unwrap(), packet(256, 0));
        drop(stream);
        wait_released(endpoint).await;
    }
}
