//! Bounded, pull-driven RTMP v3 playback; no external process or script engine.
//! Wire contracts: Adobe RTMP §§5.2–5.4, 7.1, 7.2 and Adobe FLV Annex E.
//! https://veovera.org/docs/legacy/rtmp-v1-0-spec.pdf
//! https://veovera.org/docs/legacy/amf0-file-format-spec.pdf
//! https://veovera.org/docs/legacy/video-file-format-v10-1-spec.pdf
use anyhow::{Result, bail, ensure};
use axum::body::{Body, Bytes};
use futures_util::stream;
use rand::RngCore;
use std::{collections::HashMap, net::Shutdown, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::{Instant, timeout},
};
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

const MAX_MESSAGE: usize = 4 * 1024 * 1024;
const MAX_INCOMPLETE: usize = 8 * 1024 * 1024;
const MAX_CHUNK: usize = 64 * 1024;
const MAX_CHANNELS: usize = 32;
const MAX_STARTUP: usize = 8 * 1024 * 1024;
const MAX_COMMAND: usize = 64 * 1024;
const MAX_AMF_VALUES: usize = 512;
const MAX_AMF_DEPTH: usize = 8;
const MAX_CONTROL_RUN: usize = 1024;
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const IO_TIMEOUT: Duration = Duration::from_secs(15);
const OUT_CHUNK: usize = 128;
const FLV_HEADER: &[u8; 13] = b"FLV\x01\x05\0\0\0\x09\0\0\0\0";

struct Address {
    host: String,
    port: u16,
    app: String,
    stream: String,
    tc_url: String,
}
impl Address {
    fn parse(raw: &str) -> Result<Self> {
        ensure!(
            !raw.is_empty()
                && raw.len() <= 8192
                && !raw
                    .chars()
                    .any(|value| value.is_whitespace() || value.is_control() || value == '\\'),
            "RTMP 地址为空、过长或包含空白、控制字符或反斜杠"
        );
        let url = Url::parse(raw).map_err(|_| anyhow::anyhow!("RTMP 地址格式无效"))?;
        ensure!(
            url.scheme() == "rtmp",
            "当前仅支持明文 rtmp://；RTMPS/RTMPE/RTMPT 尚未实现"
        );
        ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && !raw
                    .split_once("://")
                    .map(|(_, rest)| rest.split('/').next().unwrap_or_default())
                    .unwrap_or_default()
                    .contains('@'),
            "RTMP 用户名密码及 Adobe 挑战认证尚未实现；不转发凭据"
        );
        ensure!(url.fragment().is_none(), "RTMP 地址不允许片段");
        let host = match url.host() {
            Some(Host::Domain(host)) => host.to_owned(),
            Some(Host::Ipv4(host)) => host.to_string(),
            Some(Host::Ipv6(host)) => host.to_string(),
            None => bail!("RTMP 地址缺少主机"),
        };
        let path = url.path().strip_prefix('/').unwrap_or_default();
        let (app, playpath) = path
            .split_once('/')
            .ok_or_else(|| anyhow::anyhow!("RTMP 地址需要应用名和流名"))?;
        ensure!(
            !app.is_empty()
                && !playpath.is_empty()
                && !app.chars().any(char::is_control)
                && !playpath.chars().any(char::is_control),
            "RTMP 应用名或流名无效"
        );
        let mut stream = playpath.to_owned();
        if let Some(query) = url.query() {
            stream.push('?');
            stream.push_str(query);
        }
        let mut tc = url.clone();
        tc.set_path(&format!("/{app}"));
        tc.set_query(None);
        Ok(Self {
            host,
            port: url.port().unwrap_or(1935),
            app: app.to_owned(),
            stream,
            tc_url: tc.to_string(),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Amf {
    Number(f64),
    Boolean(bool),
    String(String),
    Object(Vec<(String, Amf)>),
    Array(Vec<Amf>),
    Null,
}
impl Amf {
    fn string(value: &str) -> Self {
        Self::String(value.to_owned())
    }
    fn text(&self) -> Option<&str> {
        if let Self::String(value) = self {
            Some(value)
        } else {
            None
        }
    }
    fn number(&self) -> Option<f64> {
        if let Self::Number(value) = self {
            Some(*value)
        } else {
            None
        }
    }
    fn field(&self, key: &str) -> Option<&Self> {
        if let Self::Object(fields) = self {
            fields
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value)
        } else {
            None
        }
    }
}
struct AmfReader<'a> {
    bytes: &'a [u8],
    offset: usize,
    values: usize,
}
impl<'a> AmfReader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self
            .offset
            .checked_add(count)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(|| anyhow::anyhow!("RTMP AMF 字段截断"))?;
        let bytes = &self.bytes[self.offset..end];
        self.offset = end;
        Ok(bytes)
    }
    fn u16(&mut self) -> Result<usize> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().expect("two bytes")) as usize)
    }
    fn u32(&mut self) -> Result<usize> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().expect("four bytes")) as usize)
    }
    fn text(&mut self, count: usize) -> Result<String> {
        ensure!(count <= MAX_COMMAND, "RTMP AMF 字符串超过预算");
        Ok(std::str::from_utf8(self.take(count)?)
            .map_err(|_| anyhow::anyhow!("RTMP AMF 字符串不是 UTF-8"))?
            .to_owned())
    }
    fn object(&mut self, depth: usize) -> Result<Amf> {
        let mut fields = Vec::new();
        loop {
            let count = self.u16()?;
            if count == 0 && self.bytes.get(self.offset) == Some(&9) {
                self.offset += 1;
                break;
            }
            let key = self.text(count)?;
            ensure!(
                !fields.iter().any(|(name, _)| name == &key),
                "RTMP AMF 对象包含重复字段"
            );
            fields.push((key, self.value(depth + 1)?));
        }
        Ok(Amf::Object(fields))
    }
    fn value(&mut self, depth: usize) -> Result<Amf> {
        self.values += 1;
        ensure!(
            depth <= MAX_AMF_DEPTH && self.values <= MAX_AMF_VALUES,
            "RTMP AMF 深度或字段数量超过预算"
        );
        Ok(match self.take(1)?[0] {
            0 => {
                let number = f64::from_be_bytes(self.take(8)?.try_into().expect("eight bytes"));
                ensure!(number.is_finite(), "RTMP AMF 数值无效");
                Amf::Number(number)
            }
            1 => Amf::Boolean(self.take(1)?[0] != 0),
            2 => {
                let count = self.u16()?;
                Amf::String(self.text(count)?)
            }
            3 => self.object(depth)?,
            5 | 6 | 13 => Amf::Null,
            8 => {
                let count = self.u32()?;
                ensure!(count <= MAX_AMF_VALUES, "RTMP AMF 数组超过预算");
                self.object(depth)?
            }
            10 => {
                let count = self.u32()?;
                ensure!(count <= MAX_AMF_VALUES, "RTMP AMF 数组超过预算");
                let mut values = Vec::with_capacity(count);
                for _ in 0..count {
                    values.push(self.value(depth + 1)?);
                }
                Amf::Array(values)
            }
            11 => {
                self.take(10)?;
                Amf::Null
            }
            12 | 15 => {
                let count = self.u32()?;
                Amf::String(self.text(count)?)
            }
            _ => bail!("RTMP AMF 引用、类型对象或 AMF3 值尚未支持"),
        })
    }
}
fn read_amf(bytes: &[u8]) -> Result<Vec<Amf>> {
    ensure!(bytes.len() <= MAX_COMMAND, "RTMP 命令或元数据超过预算");
    let mut reader = AmfReader {
        bytes,
        offset: 0,
        values: 0,
    };
    let mut values = Vec::new();
    while reader.offset < bytes.len() {
        values.push(reader.value(0)?);
    }
    Ok(values)
}
fn write_amf(values: &[Amf]) -> Result<Vec<u8>> {
    fn text(out: &mut Vec<u8>, value: &str) -> Result<()> {
        let length =
            u16::try_from(value.len()).map_err(|_| anyhow::anyhow!("RTMP 出站字符串过长"))?;
        out.extend(length.to_be_bytes());
        out.extend(value.as_bytes());
        Ok(())
    }
    fn value(out: &mut Vec<u8>, item: &Amf) -> Result<()> {
        match item {
            Amf::Number(number) => {
                out.push(0);
                out.extend(number.to_be_bytes());
            }
            Amf::Boolean(boolean) => out.extend([1, u8::from(*boolean)]),
            Amf::String(string) => {
                out.push(2);
                text(out, string)?;
            }
            Amf::Object(fields) => {
                out.push(3);
                for (key, item) in fields {
                    text(out, key)?;
                    value(out, item)?;
                }
                out.extend([0, 0, 9]);
            }
            Amf::Null => out.push(5),
            Amf::Array(items) => {
                out.push(10);
                out.extend((items.len() as u32).to_be_bytes());
                for item in items {
                    value(out, item)?;
                }
            }
        }
        ensure!(out.len() <= MAX_COMMAND, "RTMP 出站命令超过预算");
        Ok(())
    }
    let mut out = Vec::new();
    for item in values {
        value(&mut out, item)?;
    }
    Ok(out)
}
fn be24(bytes: &[u8]) -> u32 {
    (u32::from(bytes[0]) << 16) | (u32::from(bytes[1]) << 8) | u32::from(bytes[2])
}
fn push24(out: &mut Vec<u8>, value: u32) {
    out.extend(&value.to_be_bytes()[1..]);
}
fn be32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes(bytes.try_into().expect("four bytes"))
}

#[derive(Clone, Copy, Default)]
struct Header {
    timestamp: u32,
    delta: u32,
    length: usize,
    kind: u8,
    stream_id: u32,
    extended: bool,
}
#[derive(Default)]
struct Channel {
    header: Option<Header>,
    payload: Vec<u8>,
    active: bool,
}
struct Message {
    header: Header,
    payload: Vec<u8>,
}
struct Aggregate {
    header: Header,
    payload: Vec<u8>,
    offset: usize,
    first_timestamp: Option<u32>,
}
struct CancellationWatch {
    socket: Arc<std::net::TcpStream>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for CancellationWatch {
    fn drop(&mut self) {
        // A completed/cancelled connection may already be shut down.
        let _ = self.socket.shutdown(Shutdown::Both);
        self.task.abort();
    }
}
fn watch_cancellation(
    socket: TcpStream,
    cancel: CancellationToken,
) -> Result<(TcpStream, CancellationWatch)> {
    let socket = socket
        .into_std()
        .map_err(|_| anyhow::anyhow!("RTMP 取消监视初始化失败"))?;
    let shutdown = Arc::new(
        socket
            .try_clone()
            .map_err(|_| anyhow::anyhow!("RTMP 取消监视初始化失败"))?,
    );
    let socket =
        TcpStream::from_std(socket).map_err(|_| anyhow::anyhow!("RTMP 取消监视初始化失败"))?;
    let watcher = shutdown.clone();
    let task = tokio::spawn(async move {
        cancel.cancelled().await;
        // This only shuts down transport; reads stay driven by Body polling.
        let _ = watcher.shutdown(Shutdown::Both);
    });
    Ok((
        socket,
        CancellationWatch {
            socket: shutdown,
            task,
        },
    ))
}
struct Session {
    socket: TcpStream,
    cancel: CancellationToken,
    channels: HashMap<u32, Channel>,
    chunk: usize,
    incomplete: usize,
    received: u64,
    acknowledged: u64,
    ack_window: Option<u32>,
    sent: u64,
    peer_acknowledged: u64,
    peer_window: Option<u32>,
    peer_limit: u8,
    stream_id: u32,
    aggregate: Option<Aggregate>,
    video_length: Option<usize>,
    audio_config: bool,
    io_timeout: Duration,
    _cancel_watch: Option<CancellationWatch>,
}
enum Event {
    Command(Vec<Amf>, u32),
    Media(Message),
    End,
    Ignore,
}
impl Session {
    fn new(socket: TcpStream, cancel: CancellationToken, io_timeout: Duration) -> Self {
        Self {
            socket,
            cancel,
            channels: HashMap::new(),
            chunk: 128,
            incomplete: 0,
            received: 0,
            acknowledged: 0,
            ack_window: None,
            sent: 0,
            peer_acknowledged: 0,
            peer_window: None,
            peer_limit: 2,
            stream_id: 0,
            aggregate: None,
            video_length: None,
            audio_config: false,
            io_timeout,
            _cancel_watch: None,
        }
    }
    async fn send(&mut self, csid: u8, stream_id: u32, kind: u8, payload: &[u8]) -> Result<()> {
        ensure!(
            payload.len() <= MAX_COMMAND && (2..64).contains(&csid),
            "RTMP 出站消息超过预算"
        );
        let mut wire = Vec::with_capacity(payload.len() + payload.len().div_ceil(OUT_CHUNK) + 12);
        wire.push(csid);
        wire.extend([0, 0, 0]);
        push24(&mut wire, payload.len() as u32);
        wire.push(kind);
        wire.extend(stream_id.to_le_bytes());
        for (index, chunk) in payload.chunks(OUT_CHUNK).enumerate() {
            if index != 0 {
                wire.push(0xc0 | csid);
            }
            wire.extend(chunk);
        }
        if let Some(window) = self.peer_window {
            ensure!(
                self.sent - self.peer_acknowledged + wire.len() as u64 <= u64::from(window),
                "RTMP 对端带宽窗口不足，不能继续发送控制消息"
            );
        }
        self.socket
            .write_all(&wire)
            .await
            .map_err(|_| anyhow::anyhow!("RTMP 写入连接失败"))?;
        self.sent += wire.len() as u64;
        Ok(())
    }
    async fn command(&mut self, csid: u8, stream_id: u32, values: &[Amf]) -> Result<()> {
        self.send(csid, stream_id, 20, &write_amf(values)?).await
    }
    async fn read(&mut self, bytes: &mut [u8]) -> Result<()> {
        let mut offset = 0;
        while offset < bytes.len() {
            let mut limit = bytes.len() - offset;
            if let Some(window) = self.ack_window {
                limit =
                    limit.min((u64::from(window) - (self.received - self.acknowledged)) as usize);
            }
            ensure!(limit != 0, "RTMP 确认窗口状态无效");
            let count = self
                .socket
                .read(&mut bytes[offset..offset + limit])
                .await
                .map_err(|_| anyhow::anyhow!("RTMP 读取连接失败"))?;
            ensure!(count != 0, "RTMP 连接提前结束或消息截断");
            offset += count;
            self.received += count as u64;
            if let Some(window) = self.ack_window
                && self.received - self.acknowledged >= u64::from(window)
            {
                self.send(2, 0, 3, &(self.received as u32).to_be_bytes())
                    .await?;
                self.acknowledged = self.received;
            }
        }
        Ok(())
    }
    async fn fixed<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut bytes = [0; N];
        self.read(&mut bytes).await?;
        Ok(bytes)
    }
    async fn message(&mut self) -> Result<Message> {
        let mut chunks = 0usize;
        loop {
            chunks += 1;
            if chunks.is_multiple_of(64) {
                tokio::task::yield_now().await;
            }
            let basic = self.fixed::<1>().await?[0];
            let format = basic >> 6;
            let csid = match basic & 63 {
                0 => 64 + u32::from(self.fixed::<1>().await?[0]),
                1 => {
                    let bytes = self.fixed::<2>().await?;
                    64 + u32::from(u16::from_le_bytes(bytes))
                }
                value => u32::from(value),
            };
            ensure!(
                self.channels.contains_key(&csid) || self.channels.len() < MAX_CHANNELS,
                "RTMP chunk stream 数量超过预算"
            );
            let mut channel = self.channels.remove(&csid).unwrap_or_default();
            ensure!(
                !channel.active || format == 3,
                "RTMP 消息尚未完成即被新头覆盖"
            );
            let starting = !channel.active;
            let mut header = channel.header.unwrap_or_default();
            ensure!(
                format == 0 || channel.header.is_some(),
                "RTMP 压缩 chunk 头没有前序状态"
            );
            if format <= 2 {
                let timestamp = be24(&self.fixed::<3>().await?);
                header.extended = timestamp == 0x00ff_ffff;
                if format <= 1 {
                    let bytes = self.fixed::<4>().await?;
                    header.length = be24(&bytes[..3]) as usize;
                    header.kind = bytes[3];
                }
                if format == 0 {
                    header.stream_id = u32::from_le_bytes(self.fixed::<4>().await?);
                }
                let timestamp = if header.extended {
                    be32(&self.fixed::<4>().await?)
                } else {
                    timestamp
                };
                header.delta = timestamp;
                header.timestamp = if format == 0 {
                    timestamp
                } else {
                    header.timestamp.wrapping_add(timestamp)
                };
            } else {
                if header.extended {
                    ensure!(
                        be32(&self.fixed::<4>().await?) == header.delta,
                        "RTMP 延续 chunk 的扩展时间戳不一致"
                    );
                }
                if starting {
                    header.timestamp = header.timestamp.wrapping_add(header.delta);
                }
            }
            if starting {
                ensure!(header.length <= MAX_MESSAGE, "RTMP 消息大小超过预算");
                ensure!(
                    self.incomplete
                        .checked_add(header.length)
                        .is_some_and(|total| total <= MAX_INCOMPLETE),
                    "RTMP 未完成消息总量超过预算"
                );
                self.incomplete += header.length;
                channel.payload = Vec::with_capacity(header.length);
                channel.active = true;
            }
            let count = (header.length - channel.payload.len()).min(self.chunk);
            let old = channel.payload.len();
            channel.payload.resize(old + count, 0);
            self.read(&mut channel.payload[old..]).await?;
            channel.header = Some(header);
            if channel.payload.len() == header.length {
                self.incomplete -= header.length;
                channel.active = false;
                let payload = std::mem::take(&mut channel.payload);
                self.channels.insert(csid, channel);
                return Ok(Message { header, payload });
            }
            self.channels.insert(csid, channel);
        }
    }
    fn aggregate_message(&mut self) -> Result<Option<Message>> {
        let Some(aggregate) = self.aggregate.as_mut() else {
            return Ok(None);
        };
        if aggregate.offset == aggregate.payload.len() {
            self.aggregate = None;
            return Ok(None);
        }
        let rest = &aggregate.payload[aggregate.offset..];
        ensure!(rest.len() >= 15, "RTMP 聚合标签头截断");
        let length = be24(&rest[1..4]) as usize;
        let end = 11usize
            .checked_add(length)
            .filter(|end| end + 4 <= rest.len())
            .ok_or_else(|| anyhow::anyhow!("RTMP 聚合标签截断"))?;
        ensure!(
            matches!(rest[0], 8 | 9 | 18) && be32(&rest[end..end + 4]) as usize == end,
            "RTMP 聚合标签类型或长度无效"
        );
        let timestamp = be24(&rest[4..7]) | (u32::from(rest[7]) << 24);
        let first = *aggregate.first_timestamp.get_or_insert(timestamp);
        // RTMP §7.1.6 makes the outer stream ID override every sub-message ID.
        let header = Header {
            kind: rest[0],
            length,
            timestamp: aggregate
                .header
                .timestamp
                .wrapping_add(timestamp.wrapping_sub(first)),
            ..aggregate.header
        };
        let payload = rest[11..end].to_vec();
        aggregate.offset += end + 4;
        Ok(Some(Message { header, payload }))
    }
    async fn event(&mut self) -> Result<Event> {
        let message = if let Some(message) = self.aggregate_message()? {
            message
        } else {
            self.message().await?
        };
        let header = message.header;
        let bytes = &message.payload;
        if (1..=6).contains(&header.kind) {
            ensure!(header.stream_id == 0, "RTMP 控制消息使用了非零消息流");
        }
        match header.kind {
            1 => {
                ensure!(bytes.len() == 4, "RTMP SetChunkSize 长度无效");
                let chunk = be32(bytes) as usize;
                ensure!(
                    (1..=MAX_CHUNK).contains(&chunk),
                    "RTMP chunk 大小无效或超过预算"
                );
                self.chunk = chunk;
            }
            2 => {
                ensure!(bytes.len() == 4, "RTMP Abort 长度无效");
                if let Some(channel) = self.channels.get_mut(&be32(bytes))
                    && channel.active
                {
                    self.incomplete -= channel.header.expect("active header").length;
                    channel.active = false;
                    channel.payload = Vec::new();
                }
            }
            3 => {
                ensure!(bytes.len() == 4, "RTMP Acknowledgement 长度无效");
                let advance = be32(bytes).wrapping_sub(self.peer_acknowledged as u32) as u64;
                ensure!(
                    advance <= self.sent - self.peer_acknowledged,
                    "RTMP 对端确认了尚未发送的字节"
                );
                self.peer_acknowledged += advance;
            }
            4 => {
                ensure!(bytes.len() >= 2, "RTMP 用户控制事件截断");
                let event = u16::from_be_bytes([bytes[0], bytes[1]]);
                ensure!(
                    bytes.len() == if event == 3 { 10 } else { 6 },
                    "RTMP 用户控制事件长度无效"
                );
                match event {
                    1 if be32(&bytes[2..6]) == self.stream_id && self.stream_id != 0 => {
                        return Ok(Event::End);
                    }
                    6 => {
                        let mut reply = [0; 6];
                        reply[1] = 7;
                        reply[2..].copy_from_slice(&bytes[2..6]);
                        self.send(2, 0, 4, &reply).await?;
                    }
                    0..=4 | 7 => {}
                    _ => bail!("RTMP 用户控制扩展尚未支持"),
                }
            }
            5 => {
                ensure!(bytes.len() == 4, "RTMP 确认窗口长度无效");
                let window = be32(bytes);
                ensure!(window >= 1024, "RTMP 确认窗口过小或无效");
                self.ack_window = Some(window);
                if self.received - self.acknowledged >= u64::from(window) {
                    self.send(2, 0, 3, &(self.received as u32).to_be_bytes())
                        .await?;
                    self.acknowledged = self.received;
                }
            }
            6 => {
                ensure!(bytes.len() == 5 && bytes[4] <= 2, "RTMP 对端带宽字段无效");
                let limit = match bytes[4] {
                    2 if self.peer_limit == 0 => 0,
                    2 => return Ok(Event::Ignore),
                    limit => limit,
                };
                let window = be32(&bytes[..4]);
                ensure!(
                    window >= MAX_COMMAND as u32,
                    "RTMP 对端带宽窗口过小，当前客户端尚未支持该发送调度"
                );
                let updated = Some(if limit == 0 {
                    window
                } else {
                    self.peer_window.map_or(window, |old| old.min(window))
                });
                if updated != self.peer_window {
                    self.peer_window = updated;
                    if let Some(window) = updated {
                        self.send(2, 0, 5, &window.to_be_bytes()).await?;
                    }
                }
                self.peer_limit = limit;
            }
            17 | 20 => {
                let body = if header.kind == 17 {
                    bytes
                        .strip_prefix(&[0])
                        .ok_or_else(|| anyhow::anyhow!("RTMP AMF3 命令编码尚未支持"))?
                } else {
                    bytes
                };
                return Ok(Event::Command(read_amf(body)?, header.stream_id));
            }
            8 | 9 | 18 => return Ok(Event::Media(message)),
            15 => {
                let payload = bytes
                    .strip_prefix(&[0])
                    .ok_or_else(|| anyhow::anyhow!("RTMP AMF3 元数据尚未支持"))?
                    .to_vec();
                return Ok(Event::Media(Message {
                    header: Header {
                        kind: 18,
                        length: payload.len(),
                        ..header
                    },
                    payload,
                }));
            }
            22 => {
                ensure!(self.aggregate.is_none(), "RTMP 嵌套聚合消息无效");
                self.aggregate = Some(Aggregate {
                    header,
                    payload: message.payload,
                    offset: 0,
                    first_timestamp: None,
                });
            }
            _ => bail!("RTMP 消息类型或加密扩展尚未支持"),
        }
        Ok(Event::Ignore)
    }
    async fn result(&mut self, transaction: f64) -> Result<Vec<Amf>> {
        for index in 0..MAX_CONTROL_RUN {
            if index % 32 == 0 {
                tokio::task::yield_now().await;
            }
            match self.event().await? {
                Event::Command(values, 0) => {
                    check_status(&values)?;
                    if values.get(1).and_then(Amf::number) == Some(transaction) {
                        ensure!(
                            values.first().and_then(Amf::text) == Some("_result"),
                            "RTMP 服务器拒绝连接或需要未支持的认证"
                        );
                        return Ok(values);
                    }
                }
                Event::End => bail!("RTMP 服务器在建立播放前结束会话"),
                Event::Media(_) => bail!("RTMP 建立播放前收到媒体消息"),
                _ => {}
            }
        }
        bail!("RTMP 建立会话时的控制消息数量超过预算")
    }
    async fn start(&mut self, address: &Address) -> Result<Vec<u8>> {
        self.command(
            3,
            0,
            &[
                Amf::string("connect"),
                Amf::Number(1.0),
                Amf::Object(vec![
                    ("app".to_owned(), Amf::string(&address.app)),
                    ("tcUrl".to_owned(), Amf::string(&address.tc_url)),
                    ("flashVer".to_owned(), Amf::string("Crayon Rust RTMP")),
                    ("fpad".to_owned(), Amf::Boolean(false)),
                    ("capabilities".to_owned(), Amf::Number(15.0)),
                    ("audioCodecs".to_owned(), Amf::Number(1024.0)),
                    ("videoCodecs".to_owned(), Amf::Number(128.0)),
                    ("videoFunction".to_owned(), Amf::Number(1.0)),
                    ("objectEncoding".to_owned(), Amf::Number(0.0)),
                ]),
            ],
        )
        .await?;
        let connected = self.result(1.0).await?;
        ensure!(
            status_code(&connected) == Some("NetConnection.Connect.Success"),
            "RTMP 连接确认无效或需要未支持的认证"
        );
        ensure!(
            !connected.iter().any(|item| item
                .field("objectEncoding")
                .and_then(Amf::number)
                .is_some_and(|encoding| encoding != 0.0)),
            "RTMP 服务要求 AMF3 对象编码，当前尚未支持"
        );
        self.command(
            3,
            0,
            &[Amf::string("createStream"), Amf::Number(2.0), Amf::Null],
        )
        .await?;
        let created = self.result(2.0).await?;
        let id = created
            .get(3)
            .and_then(Amf::number)
            .ok_or_else(|| anyhow::anyhow!("RTMP createStream 缺少消息流ID"))?;
        ensure!(
            id >= 1.0 && id <= f64::from(u32::MAX) && id.fract() == 0.0,
            "RTMP 消息流ID无效"
        );
        self.stream_id = id as u32;
        let mut buffer = vec![0, 3];
        buffer.extend(self.stream_id.to_be_bytes());
        buffer.extend(1000u32.to_be_bytes());
        self.send(2, 0, 4, &buffer).await?;
        self.command(
            8,
            self.stream_id,
            &[
                Amf::string("play"),
                Amf::Number(0.0),
                Amf::Null,
                Amf::string(&address.stream),
                Amf::Number(-2.0),
                Amf::Number(-1.0),
                Amf::Boolean(true),
            ],
        )
        .await?;
        let mut output = FLV_HEADER.to_vec();
        let mut started = false;
        for index in 0..MAX_CONTROL_RUN {
            if index % 32 == 0 {
                tokio::task::yield_now().await;
            }
            match self.event().await? {
                Event::Command(values, stream_id)
                    if stream_id == 0 || stream_id == self.stream_id =>
                {
                    check_status(&values)?;
                    if stream_id == self.stream_id
                        && status_code(&values) == Some("NetStream.Play.Start")
                    {
                        started = true;
                    }
                    ensure!(
                        stream_id != self.stream_id || !is_play_end(&values),
                        "RTMP 服务器未发送可用音视频帧即结束播放"
                    );
                }
                Event::Media(message) if message.header.stream_id == self.stream_id => {
                    ensure!(started, "RTMP 服务器尚未确认播放即发送媒体");
                    let (tag, frame) = self.media(message)?;
                    ensure!(
                        output.len() + tag.len() <= MAX_STARTUP,
                        "RTMP 首帧前缓冲超过预算"
                    );
                    output.extend(tag);
                    if frame {
                        return Ok(output);
                    }
                }
                Event::End => bail!("RTMP 服务器未发送可用音视频帧即结束播放"),
                _ => {}
            }
        }
        bail!("RTMP 首帧前消息数量超过预算")
    }
    fn media(&mut self, message: Message) -> Result<(Vec<u8>, bool)> {
        let mut bytes = message.payload;
        let frame = match message.header.kind {
            8 => {
                ensure!(
                    bytes.len() >= 3 && bytes[0] >> 4 == 10,
                    "RTMP 音频仅支持传统 AAC，或 AAC 包已截断"
                );
                match bytes[1] {
                    0 => {
                        validate_aac(&bytes[2..])?;
                        self.audio_config = true;
                        false
                    }
                    1 => {
                        ensure!(self.audio_config, "RTMP AAC 帧缺少先行配置");
                        true
                    }
                    _ => bail!("RTMP AAC 包类型无效"),
                }
            }
            9 => {
                ensure!(
                    bytes.len() >= 5 && bytes[0] & 15 == 7 && matches!(bytes[0] >> 4, 1 | 2),
                    "RTMP 视频仅支持传统 AVC，或 AVC 包已截断"
                );
                match bytes[1] {
                    0 => {
                        ensure!(bytes[2..5] == [0, 0, 0], "RTMP AVC 配置的时间偏移无效");
                        self.video_length = Some(validate_avc(&bytes[5..])?);
                        false
                    }
                    1 => {
                        let length = self
                            .video_length
                            .ok_or_else(|| anyhow::anyhow!("RTMP AVC 帧缺少先行配置"))?;
                        validate_nalus(&bytes[5..], length)?
                    }
                    2 => {
                        ensure!(bytes.len() == 5, "RTMP AVC 结束包长度无效");
                        false
                    }
                    _ => bail!("RTMP AVC 包类型无效"),
                }
            }
            18 => {
                let values = read_amf(&bytes)?;
                if values.first().and_then(Amf::text) == Some("@setDataFrame") {
                    let prefix = match bytes.first() {
                        Some(2) => 3 + "@setDataFrame".len(),
                        Some(12 | 15) => 5 + "@setDataFrame".len(),
                        _ => bail!("RTMP 元数据方法编码无效"),
                    };
                    bytes.drain(..prefix);
                    ensure!(
                        values.get(1).and_then(Amf::text) == Some("onMetaData"),
                        "RTMP 元数据方法尚未支持"
                    );
                } else if values.first().and_then(Amf::text) != Some("onMetaData") {
                    return Ok((Vec::new(), false));
                }
                false
            }
            _ => bail!("RTMP 媒体消息类型无效"),
        };
        Ok((
            flv_tag(message.header.kind, message.header.timestamp, &bytes)?,
            frame,
        ))
    }
    async fn next_tag(&mut self) -> Result<Option<Vec<u8>>> {
        for index in 0..MAX_CONTROL_RUN {
            if index % 32 == 0 {
                tokio::task::yield_now().await;
            }
            match self.event().await? {
                Event::Media(message) if message.header.stream_id == self.stream_id => {
                    let (tag, _) = self.media(message)?;
                    if !tag.is_empty() {
                        return Ok(Some(tag));
                    }
                }
                Event::Command(values, stream_id)
                    if stream_id == 0 || stream_id == self.stream_id =>
                {
                    check_status(&values)?;
                    if stream_id == self.stream_id && is_play_end(&values) {
                        return Ok(None);
                    }
                }
                Event::End => return Ok(None),
                _ => {}
            }
        }
        bail!("RTMP 连续非媒体消息数量超过预算")
    }
}
fn status_code(values: &[Amf]) -> Option<&str> {
    values
        .iter()
        .find_map(|value| value.field("code").and_then(Amf::text))
}
fn is_play_end(values: &[Amf]) -> bool {
    matches!(
        status_code(values),
        Some("NetStream.Play.Stop" | "NetStream.Play.Complete" | "NetStream.Play.UnpublishNotify")
    )
}
fn check_status(values: &[Amf]) -> Result<()> {
    ensure!(
        values.first().and_then(Amf::text) != Some("_error")
            && !values
                .iter()
                .any(|item| item.field("level").and_then(Amf::text) == Some("error")),
        "RTMP 服务器拒绝请求、流不存在或需要未支持的认证"
    );
    ensure!(
        !matches!(
            status_code(values),
            Some(
                "NetConnection.Connect.Closed"
                    | "NetConnection.Connect.Rejected"
                    | "NetStream.Play.Failed"
                    | "NetStream.Play.StreamNotFound"
            )
        ),
        "RTMP 会话被拒绝或已关闭"
    );
    Ok(())
}
fn validate_avc(bytes: &[u8]) -> Result<usize> {
    ensure!(
        (7..=MAX_COMMAND).contains(&bytes.len())
            && bytes[0] == 1
            && bytes[4] & 0xfc == 0xfc
            && bytes[5] & 0xe0 == 0xe0,
        "RTMP AVC 配置无效或超过预算"
    );
    let length = usize::from((bytes[4] & 3) + 1);
    ensure!(length != 3, "RTMP AVC NAL 长度字段使用保留值");
    let sps = bytes[5] & 31;
    ensure!(sps != 0, "RTMP AVC 配置缺少 SPS");
    let mut offset = 6;
    for (kind, count) in [(7, usize::from(sps)), (8, 0)] {
        let count = if kind == 8 {
            let count = *bytes
                .get(offset)
                .ok_or_else(|| anyhow::anyhow!("RTMP AVC 配置缺少 PPS"))?;
            offset += 1;
            ensure!(count != 0, "RTMP AVC 配置缺少 PPS");
            usize::from(count)
        } else {
            count
        };
        for _ in 0..count {
            let size = bytes
                .get(offset..offset + 2)
                .ok_or_else(|| anyhow::anyhow!("RTMP AVC 参数集长度截断"))?;
            let size = usize::from(u16::from_be_bytes([size[0], size[1]]));
            offset += 2;
            let data = bytes
                .get(offset..offset + size)
                .filter(|data| !data.is_empty())
                .ok_or_else(|| anyhow::anyhow!("RTMP AVC 参数集截断"))?;
            ensure!(data[0] & 31 == kind, "RTMP AVC 参数集类型无效");
            offset += size;
        }
    }
    Ok(length)
}
fn validate_nalus(bytes: &[u8], length: usize) -> Result<bool> {
    ensure!(!bytes.is_empty(), "RTMP AVC NALU 包为空");
    let mut offset = 0;
    let mut frame = false;
    let mut count = 0;
    while offset < bytes.len() {
        count += 1;
        ensure!(count <= 4096, "RTMP AVC NALU 数量超过预算");
        let size = bytes
            .get(offset..offset + length)
            .ok_or_else(|| anyhow::anyhow!("RTMP AVC NALU 长度截断"))?
            .iter()
            .fold(0usize, |value, byte| (value << 8) | usize::from(*byte));
        offset += length;
        let data = bytes
            .get(offset..offset + size)
            .filter(|data| !data.is_empty())
            .ok_or_else(|| anyhow::anyhow!("RTMP AVC NALU 数据截断"))?;
        ensure!(
            data[0] & 0x80 == 0 && (1..24).contains(&(data[0] & 31)),
            "RTMP AVC NALU 类型无效"
        );
        frame |= (1..=5).contains(&(data[0] & 31));
        offset += size;
    }
    Ok(frame)
}
fn validate_aac(bytes: &[u8]) -> Result<()> {
    ensure!((2..=64).contains(&bytes.len()), "RTMP AAC 配置长度无效");
    let mut offset = 0usize;
    let mut bits = |count: usize| -> Result<u32> {
        ensure!(offset + count <= bytes.len() * 8, "RTMP AAC 配置截断");
        let mut value = 0;
        for _ in 0..count {
            value = (value << 1) | u32::from((bytes[offset / 8] >> (7 - offset % 8)) & 1);
            offset += 1;
        }
        Ok(value)
    };
    let object = bits(5)?;
    ensure!(
        matches!(object, 2 | 5 | 29),
        "RTMP AAC 当前仅支持 LC、HE-AAC 与 HE-AACv2 配置"
    );
    let frequency = bits(4)?;
    if frequency == 15 {
        ensure!((1..=384_000).contains(&bits(24)?), "RTMP AAC 采样率无效");
    } else {
        ensure!(frequency <= 12, "RTMP AAC 采样率索引无效");
    }
    ensure!(
        (1..=7).contains(&bits(4)?),
        "RTMP AAC 显式 PCE 声道配置尚未支持"
    );
    if object == 5 || object == 29 {
        let frequency = bits(4)?;
        if frequency == 15 {
            ensure!(
                (1..=384_000).contains(&bits(24)?),
                "RTMP AAC 扩展采样率无效"
            );
        } else {
            ensure!(frequency <= 12, "RTMP AAC 扩展采样率索引无效");
        }
        ensure!(bits(5)? == 2, "RTMP HE-AAC 核心编码尚未支持");
    }
    bits(1)?;
    let depends = bits(1)?;
    if depends != 0 {
        bits(14)?;
    }
    bits(1)?;
    Ok(())
}
fn flv_tag(kind: u8, timestamp: u32, payload: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        matches!(kind, 8 | 9 | 18) && payload.len() <= MAX_MESSAGE,
        "RTMP FLV 标签类型或长度无效"
    );
    let mut bytes = Vec::with_capacity(payload.len() + 15);
    bytes.push(kind);
    push24(&mut bytes, payload.len() as u32);
    push24(&mut bytes, timestamp);
    bytes.push((timestamp >> 24) as u8);
    bytes.extend([0, 0, 0]);
    bytes.extend(payload);
    bytes.extend((payload.len() as u32 + 11).to_be_bytes());
    Ok(bytes)
}
async fn handshake(socket: &mut TcpStream) -> Result<()> {
    let epoch = Instant::now();
    let mut c1 = [0; 1536];
    rand::thread_rng().fill_bytes(&mut c1[8..]);
    socket
        .write_all(&[3])
        .await
        .map_err(|_| anyhow::anyhow!("RTMP 握手写入失败"))?;
    socket
        .write_all(&c1)
        .await
        .map_err(|_| anyhow::anyhow!("RTMP 握手写入失败"))?;
    let mut server = [0; 1537];
    socket
        .read_exact(&mut server)
        .await
        .map_err(|_| anyhow::anyhow!("RTMP 握手响应截断"))?;
    ensure!(server[0] == 3, "RTMP 服务要求未支持的版本或加密握手");
    ensure!(
        server[5..9] == [0, 0, 0, 0],
        "RTMP 复杂握手或挑战认证尚未支持"
    );
    let mut c2 = [0; 1536];
    c2.copy_from_slice(&server[1..]);
    c2[4..8].copy_from_slice(&(epoch.elapsed().as_millis() as u32).to_be_bytes());
    socket
        .write_all(&c2)
        .await
        .map_err(|_| anyhow::anyhow!("RTMP 握手确认写入失败"))?;
    let mut s2 = [0; 1536];
    socket
        .read_exact(&mut s2)
        .await
        .map_err(|_| anyhow::anyhow!("RTMP 握手确认截断"))?;
    ensure!(
        s2[..4] == c1[..4] && s2[8..] == c1[8..],
        "RTMP 握手回声校验失败"
    );
    Ok(())
}

/// Returns only after play acknowledgement, codec configuration and a coded AV packet.
/// The body owns the socket and cancellation watcher; only reads depend on its pull rate.
/// Cancellation shuts down transport even if the consumer has stopped polling the body.
/// This validates transport/container framing, not codec decode or visible playback.
pub(crate) async fn open(address: &str, cancel: CancellationToken) -> Result<Body> {
    open_with_timeouts(address, cancel, OPEN_TIMEOUT, IO_TIMEOUT).await
}

pub(super) fn validate(address: &str) -> Result<()> {
    Address::parse(address).map(|_| ())
}
async fn open_with_timeouts(
    address: &str,
    cancel: CancellationToken,
    opening: Duration,
    idle: Duration,
) -> Result<Body> {
    let address = Address::parse(address)?;
    let guard = cancel.clone();
    let operation = async {
        let mut socket = TcpStream::connect((address.host.as_str(), address.port))
            .await
            .map_err(|_| anyhow::anyhow!("RTMP TCP 连接失败"))?;
        socket
            .set_nodelay(true)
            .map_err(|_| anyhow::anyhow!("RTMP TCP 选项设置失败"))?;
        handshake(&mut socket).await?;
        let (socket, watcher) = watch_cancellation(socket, cancel.clone())?;
        let mut session = Session::new(socket, cancel, idle);
        session._cancel_watch = Some(watcher);
        let initial = session.start(&address).await?;
        let stream = stream::try_unfold(
            (session, Some(initial)),
            |(mut session, pending)| async move {
                if session.cancel.is_cancelled() {
                    return Err(std::io::Error::other("RTMP 播放已取消"));
                }
                if let Some(pending) = pending {
                    return Ok::<_, std::io::Error>(Some((Bytes::from(pending), (session, None))));
                }
                let guard = session.cancel.clone();
                let idle = session.io_timeout;
                let next = tokio::select! {
                biased;
                _ = guard.cancelled() => Err(anyhow::anyhow!("RTMP 播放已取消")),
                result = timeout(idle, session.next_tag()) => result.map_err(|_| anyhow::anyhow!("RTMP 等待媒体或控制响应超时")).and_then(|result| result),
            }.map_err(|error| std::io::Error::other(error.to_string()))?;
                Ok(next.map(|bytes| (Bytes::from(bytes), (session, None))))
            },
        );
        Ok(Body::from_stream(stream))
    };
    tokio::select! {
        biased;
        _ = guard.cancelled() => bail!("RTMP 建立播放已取消"),
        result = timeout(opening, operation) => result.map_err(|_| anyhow::anyhow!("RTMP 握手、会话建立或首帧等待超时"))?,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use tokio::net::TcpListener;

    // Fixture encoding is intentionally independent of the production encoder.
    fn amf_string(value: &str) -> Vec<u8> {
        let mut bytes = vec![2];
        bytes.extend((value.len() as u16).to_be_bytes());
        bytes.extend(value.as_bytes());
        bytes
    }
    fn amf_number(value: f64) -> Vec<u8> {
        let mut bytes = vec![0];
        bytes.extend(value.to_be_bytes());
        bytes
    }
    fn status(name: &str, code: &str) -> Vec<u8> {
        let mut bytes = amf_string(name);
        bytes.extend(amf_number(if name == "_result" { 1.0 } else { 0.0 }));
        bytes.extend([5, 3, 0, 4, b'c', b'o', b'd', b'e']);
        bytes.extend(amf_string(code));
        bytes.extend([0, 0, 9]);
        bytes
    }
    fn fixture_wire(
        csid: u32,
        kind: u8,
        stream_id: u32,
        timestamp: u32,
        bytes: &[u8],
        chunk: usize,
    ) -> Vec<u8> {
        fn basic(out: &mut Vec<u8>, format: u8, csid: u32) {
            match csid {
                2..=63 => out.push(format << 6 | csid as u8),
                64..=319 => out.extend([format << 6, (csid - 64) as u8]),
                _ => {
                    out.push(format << 6 | 1);
                    out.extend(((csid - 64) as u16).to_le_bytes());
                }
            }
        }
        let mut out = Vec::new();
        basic(&mut out, 0, csid);
        let ts = timestamp.min(0xff_ffff);
        out.extend([(ts >> 16) as u8, (ts >> 8) as u8, ts as u8]);
        let size = bytes.len();
        out.extend([(size >> 16) as u8, (size >> 8) as u8, size as u8, kind]);
        out.extend(stream_id.to_le_bytes());
        if timestamp >= 0xff_ffff {
            out.extend(timestamp.to_be_bytes());
        }
        for (index, part) in bytes.chunks(chunk).enumerate() {
            if index != 0 {
                basic(&mut out, 3, csid);
                if timestamp >= 0xff_ffff {
                    out.extend(timestamp.to_be_bytes());
                }
            }
            out.extend(part);
        }
        out
    }
    async fn fixture_read(socket: &mut TcpStream) -> (u8, u32, Vec<u8>) {
        let mut header = [0; 12];
        socket.read_exact(&mut header).await.unwrap();
        assert_eq!(header[0] >> 6, 0);
        let size =
            usize::from(header[4]) * 65536 + usize::from(header[5]) * 256 + usize::from(header[6]);
        let mut payload = vec![0; size];
        for (index, part) in payload.chunks_mut(128).enumerate() {
            if index != 0 {
                let mut basic = [0];
                socket.read_exact(&mut basic).await.unwrap();
                assert_eq!(basic[0], header[0] | 0xc0);
            }
            socket.read_exact(part).await.unwrap();
        }
        (
            header[7],
            u32::from_le_bytes(header[8..12].try_into().unwrap()),
            payload,
        )
    }
    async fn fixture_command(socket: &mut TcpStream, command: &str) -> (u32, Vec<u8>) {
        for _ in 0..8 {
            let (kind, id, bytes) = fixture_read(socket).await;
            if kind == 20 {
                assert!(
                    bytes.starts_with(&amf_string(command)),
                    "unexpected command"
                );
                return (id, bytes);
            }
            assert!(matches!(kind, 3..=5));
        }
        panic!("client command not received");
    }
    async fn fixture_handshake(socket: &mut TcpStream) {
        let mut client = [0; 1537];
        socket.read_exact(&mut client).await.unwrap();
        assert_eq!(client[0], 3);
        assert_eq!(&client[1..9], &[0; 8]);
        assert!(client[9..].iter().any(|value| *value != 0));
        let mut server = [0x36; 1537];
        server[0] = 3;
        server[1..9].fill(0);
        for part in server.chunks(79) {
            socket.write_all(part).await.unwrap();
        }
        let mut confirm = [0; 1536];
        socket.read_exact(&mut confirm).await.unwrap();
        assert_eq!(&confirm[..4], &server[1..5]);
        assert_eq!(&confirm[8..], &server[9..]);
        socket.write_all(&client[1..]).await.unwrap();
    }
    async fn fixture_start(socket: &mut TcpStream, chunk: usize) -> usize {
        fixture_handshake(socket).await;
        let (_, connect) = fixture_command(socket, "connect").await;
        assert!(connect.windows(3).any(|value| value == b"app"));
        assert!(connect.windows(5).any(|value| value == b"tcUrl"));
        let mut sent = 0;
        if chunk != 128 {
            let wire = fixture_wire(2, 1, 0, 0, &(chunk as u32).to_be_bytes(), 128);
            sent += wire.len();
            socket.write_all(&wire).await.unwrap();
        }
        let wire = fixture_wire(
            3,
            20,
            0,
            0,
            &status("_result", "NetConnection.Connect.Success"),
            chunk,
        );
        sent += wire.len();
        socket.write_all(&wire).await.unwrap();
        fixture_command(socket, "createStream").await;
        let mut created = amf_string("_result");
        created.extend(amf_number(2.0));
        created.push(5);
        created.extend(amf_number(1.0));
        let wire = fixture_wire(3, 20, 0, 0, &created, chunk);
        sent += wire.len();
        socket.write_all(&wire).await.unwrap();
        let (stream_id, play) = fixture_command(socket, "play").await;
        assert_eq!(stream_id, 1);
        assert!(play.windows(15).any(|value| value == b"movie?key=%2F+x"));
        let wire = fixture_wire(
            3,
            20,
            1,
            0,
            &status("onStatus", "NetStream.Play.Start"),
            chunk,
        );
        sent += wire.len();
        socket.write_all(&wire).await.unwrap();
        sent
    }
    const AVC_CONFIG: &[u8] = &[
        0x17, 0, 0, 0, 0, 1, 66, 0, 30, 0xff, 0xe1, 0, 2, 0x67, 0x42, 1, 0, 2, 0x68, 0xce,
    ];
    const AVC_FRAME: &[u8] = &[0x17, 1, 0, 0, 0, 0, 0, 0, 2, 0x65, 0x88];
    async fn fixture_frames(socket: &mut TcpStream, chunk: usize) {
        socket
            .write_all(&fixture_wire(6, 8, 1, 0, &[0xaf, 0, 0x12, 0x10], chunk))
            .await
            .unwrap();
        socket
            .write_all(&fixture_wire(7, 9, 1, 0, AVC_CONFIG, chunk))
            .await
            .unwrap();
        socket
            .write_all(&fixture_wire(7, 9, 1, 40, AVC_FRAME, chunk))
            .await
            .unwrap();
    }
    async fn fixture_session() -> (Session, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap());
        let (client, server) = tokio::join!(client, listener.accept());
        (
            Session::new(
                client.unwrap(),
                CancellationToken::new(),
                Duration::from_secs(1),
            ),
            server.unwrap().0,
        )
    }
    fn message(kind: u8, bytes: &[u8]) -> Message {
        Message {
            header: Header {
                kind,
                length: bytes.len(),
                stream_id: 1,
                ..Header::default()
            },
            payload: bytes.to_vec(),
        }
    }

    #[test]
    fn golden_amf_and_flv_match_external_wire_layout() {
        let golden = [
            2, 0, 1, b'x', 0, 0x3f, 0xf0, 0, 0, 0, 0, 0, 0, 3, 0, 1, b'k', 1, 1, 0, 0, 9,
        ];
        let values = vec![
            Amf::string("x"),
            Amf::Number(1.0),
            Amf::Object(vec![("k".to_owned(), Amf::Boolean(true))]),
        ];
        assert_eq!(write_amf(&values).unwrap(), golden);
        assert_eq!(read_amf(&golden).unwrap(), values);
        assert_eq!(
            flv_tag(8, 0x1234_5678, &[0xaf, 1, 0x55]).unwrap(),
            [
                8, 0, 0, 3, 0x34, 0x56, 0x78, 0x12, 0, 0, 0, 0xaf, 1, 0x55, 0, 0, 0, 14
            ]
        );
    }
    #[test]
    fn addresses_preserve_signed_playpath_and_hide_credentials() {
        assert!(validate("rtmp://host/live/movie?key=%2F+x").is_ok());
        let address = Address::parse("rtmp://[::1]:1940/live/movie?key=%2F+x").unwrap();
        assert_eq!(
            (
                address.host.as_str(),
                address.port,
                address.app.as_str(),
                address.stream.as_str(),
                address.tc_url.as_str()
            ),
            (
                "::1",
                1940,
                "live",
                "movie?key=%2F+x",
                "rtmp://[::1]:1940/live"
            )
        );
        for value in [
            "rtmps://host/live/movie?secret",
            "rtmp://user:secret@host/live/movie",
            "rtmp://@host/live/movie?secret",
            "rtmp://host/live",
            "rtmp://host/live/movie#secret",
            "rtmp://host/live/movie\u{0000}?secret",
            "rtmp://host/live/movie\u{007f}?secret",
            "rtmp://host/live/movie\\secret",
            "rtmp://host/live/movie\t?secret",
        ] {
            let error = Address::parse(value).err().unwrap().to_string();
            assert!(!error.contains("secret"));
        }
    }
    #[test]
    fn amf_budgets_and_malformed_values_fail_closed() {
        assert!(read_amf(&[5; MAX_AMF_VALUES + 1]).is_err());
        let mut nested = vec![];
        for _ in 0..10 {
            nested.extend([10, 0, 0, 0, 1]);
        }
        nested.push(5);
        assert!(read_amf(&nested).is_err());
        assert!(read_amf(&[2, 0, 2, b'x']).is_err());
        assert!(read_amf(&[3, 0, 1, b'x', 5, 0, 1, b'x', 5, 0, 0, 9]).is_err());
        let mut nan = vec![0];
        nan.extend(f64::NAN.to_be_bytes());
        assert!(read_amf(&nan).is_err());
        assert!(read_amf(&vec![5; MAX_COMMAND + 1]).is_err());
    }
    #[tokio::test]
    async fn media_requires_configuration_and_real_coded_packet() {
        let (mut session, _server) = fixture_session().await;
        assert!(session.media(message(9, AVC_FRAME)).is_err());
        assert!(session.media(message(8, &[0xaf, 1, 0x11])).is_err());
        assert!(!session.media(message(9, AVC_CONFIG)).unwrap().1);
        assert!(!session.media(message(8, &[0xaf, 0, 0x12, 0x10])).unwrap().1);
        assert!(session.media(message(9, AVC_FRAME)).unwrap().1);
        assert!(session.media(message(8, &[0xaf, 1, 0x11])).unwrap().1);
        assert!(session.media(message(9, &[0x1c, 1, 0, 0, 0, 1])).is_err());
        assert!(validate_nalus(&[0, 0, 0, 4, 0x65], 4).is_err());
        assert!(validate_aac(&[0, 0]).is_err());
    }
    #[tokio::test]
    async fn fragmented_session_acknowledges_mid_message_pings_and_remuxes_flv() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut sent = fixture_start(&mut socket, 7).await;
            let window = fixture_wire(2, 5, 0, 0, &1024u32.to_be_bytes(), 7);
            sent += window.len();
            socket.write_all(&window).await.unwrap();
            let mut metadata = amf_string("onMetaData");
            metadata.extend(amf_string(&"x".repeat(1600)));
            let wire = fixture_wire(5, 18, 1, 0, &metadata, 7);
            let boundary = 1024 - sent % 1024;
            assert!(boundary < wire.len());
            socket.write_all(&wire[..boundary]).await.unwrap();
            let (kind, _, ack) = fixture_read(&mut socket).await;
            assert_eq!(kind, 3);
            assert_eq!(ack, 1024u32.to_be_bytes());
            socket.write_all(&wire[boundary..]).await.unwrap();
            socket
                .write_all(&fixture_wire(2, 4, 0, 0, &[0, 6, 1, 2, 3, 4], 7))
                .await
                .unwrap();
            loop {
                let (kind, _, bytes) = fixture_read(&mut socket).await;
                if kind == 4 {
                    assert_eq!(bytes, [0, 7, 1, 2, 3, 4]);
                    break;
                }
                assert_eq!(kind, 3);
            }
            fixture_frames(&mut socket, 7).await;
            // An unrelated stream cannot terminate the selected stream.
            socket
                .write_all(&fixture_wire(
                    3,
                    20,
                    99,
                    0,
                    &status("onStatus", "NetStream.Play.Stop"),
                    7,
                ))
                .await
                .unwrap();
            socket
                .write_all(&fixture_wire(7, 9, 1, 80, AVC_FRAME, 7))
                .await
                .unwrap();
            socket
                .write_all(&fixture_wire(2, 4, 0, 0, &[0, 1, 0, 0, 0, 1], 7))
                .await
                .unwrap();
        });
        let body = timeout(
            Duration::from_secs(3),
            open(
                &format!("rtmp://{addr}/live/movie?key=%2F+x"),
                CancellationToken::new(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        let mut stream = body.into_data_stream();
        let first = stream.next().await.unwrap().unwrap();
        assert!(first.starts_with(FLV_HEADER));
        let mut pos = 13;
        let mut kinds = Vec::new();
        while pos < first.len() {
            let size = usize::from(first[pos + 1]) * 65536
                + usize::from(first[pos + 2]) * 256
                + usize::from(first[pos + 3]);
            kinds.push(first[pos]);
            assert_eq!(
                u32::from_be_bytes(first[pos + 11 + size..pos + 15 + size].try_into().unwrap()),
                size as u32 + 11
            );
            pos += 15 + size;
        }
        assert_eq!(kinds, [18, 8, 9, 9]);
        let next = stream.next().await.unwrap().unwrap();
        assert_eq!(&next[11..next.len() - 4], AVC_FRAME);
        assert_eq!(&next[4..7], &[0, 0, 80]);
        assert!(stream.next().await.is_none());
        timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
    }
    #[tokio::test]
    async fn body_drop_closes_socket_without_background_reader() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            fixture_start(&mut socket, 128).await;
            fixture_frames(&mut socket, 128).await;
            let mut byte = [0];
            timeout(Duration::from_secs(2), socket.read(&mut byte))
                .await
                .unwrap()
                .unwrap()
        });
        let body = open(
            &format!("rtmp://{addr}/live/movie?key=%2F+x"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        drop(body);
        assert_eq!(task.await.unwrap(), 0);
    }
    #[tokio::test]
    async fn cancellation_covers_connect_and_pending_initial_body() {
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert!(
            open("rtmp://127.0.0.1:1/live/movie", cancelled)
                .await
                .err()
                .unwrap()
                .to_string()
                .contains("取消")
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            fixture_start(&mut socket, 128).await;
            fixture_frames(&mut socket, 128).await;
            let mut byte = [0];
            socket.read(&mut byte).await.unwrap()
        });
        let cancel = CancellationToken::new();
        let body = open(
            &format!("rtmp://{addr}/live/movie?key=%2F+x"),
            cancel.clone(),
        )
        .await
        .unwrap();
        cancel.cancel();
        let mut stream = body.into_data_stream();
        assert!(stream.next().await.unwrap().is_err());
        drop(stream);
        assert_eq!(
            timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap(),
            0
        );
    }
    #[tokio::test]
    async fn opening_and_idle_reads_have_finite_deadlines() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            socket.read_to_end(&mut bytes).await.unwrap();
        });
        let error = open_with_timeouts(
            &format!("rtmp://{addr}/live/movie"),
            CancellationToken::new(),
            Duration::from_millis(40),
            Duration::from_millis(40),
        )
        .await
        .err()
        .unwrap();
        assert!(error.to_string().contains("超时"));
        task.await.unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            fixture_start(&mut socket, 128).await;
            fixture_frames(&mut socket, 128).await;
            let mut bytes = Vec::new();
            socket.read_to_end(&mut bytes).await.unwrap();
        });
        let body = open_with_timeouts(
            &format!("rtmp://{addr}/live/movie?key=%2F+x"),
            CancellationToken::new(),
            Duration::from_secs(2),
            Duration::from_millis(40),
        )
        .await
        .unwrap();
        let mut stream = body.into_data_stream();
        assert!(stream.next().await.unwrap().is_ok());
        assert!(
            stream
                .next()
                .await
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("超时")
        );
        drop(stream);
        task.await.unwrap();
    }
    #[tokio::test]
    async fn chunk_headers_interleave_compress_and_extend_timestamps() {
        let (mut session, mut server) = fixture_session().await;
        session.chunk = 2;
        let first = fixture_wire(64, 8, 1, 0x0100_0000, &[1, 2, 3, 4], 2);
        let other = fixture_wire(320, 8, 1, 9, &[7], 2);
        let mut wire = first[..19].to_vec();
        wire.extend(other);
        wire.extend(&first[19..]);
        server.write_all(&wire).await.unwrap();
        let message = session.message().await.unwrap();
        assert_eq!(message.payload, [7]);
        let message = session.message().await.unwrap();
        assert_eq!(message.payload, [1, 2, 3, 4]);
        assert_eq!(message.header.timestamp, 0x0100_0000);
        // Seed a separate CSID, then exercise each compressed message header.
        let mut wire = fixture_wire(6, 8, 1, 100, &[0x99], 2);
        wire.extend([0x46, 0, 0, 10, 0, 0, 1, 8, 0xaa]);
        wire.extend([0x86, 0, 0, 5, 0xbb, 0xc6, 0xcc]);
        wire.extend([0x47, 0, 0, 10, 0, 0, 1, 8, 0xdd]);
        server.write_all(&wire).await.unwrap();
        for (timestamp, value) in [(100, 0x99), (110, 0xaa), (115, 0xbb), (120, 0xcc)] {
            let message = session.message().await.unwrap();
            assert_eq!(
                (message.header.timestamp, message.payload),
                (timestamp, vec![value])
            );
        }
        // Compressed headers require an existing CSID history.
        assert!(
            session
                .message()
                .await
                .err()
                .unwrap()
                .to_string()
                .contains("前序")
        );
    }
    #[tokio::test]
    async fn chunk_budgets_abort_and_bad_extended_timestamp_fail_closed() {
        let (mut session, mut server) = fixture_session().await;
        let mut wire = fixture_wire(3, 8, 1, 0, &[], 128);
        let size = (MAX_MESSAGE + 1) as u32;
        wire[4..7].copy_from_slice(&size.to_be_bytes()[1..]);
        server.write_all(&wire).await.unwrap();
        assert!(
            session
                .message()
                .await
                .err()
                .unwrap()
                .to_string()
                .contains("大小")
        );
        let (mut session, mut server) = fixture_session().await;
        session.chunk = 1;
        let mut wire = fixture_wire(3, 8, 1, 0x0100_0000, &[1, 2], 1);
        let end = wire.len();
        wire[end - 5..end - 1].copy_from_slice(&0x0100_0001u32.to_be_bytes());
        server.write_all(&wire).await.unwrap();
        assert!(
            session
                .message()
                .await
                .err()
                .unwrap()
                .to_string()
                .contains("时间戳")
        );
        let (mut session, mut server) = fixture_session().await;
        for csid in 2..=34 {
            server
                .write_all(&fixture_wire(csid, 8, 1, 0, &[], 128))
                .await
                .unwrap();
            if csid < 34 {
                session.message().await.unwrap();
            }
        }
        assert!(
            session
                .message()
                .await
                .err()
                .unwrap()
                .to_string()
                .contains("stream")
        );
        let (mut session, mut server) = fixture_session().await;
        session.chunk = 1;
        let mut wire = Vec::new();
        for csid in 3..=5 {
            let mut head = fixture_wire(csid, 8, 1, 0, &[0], 1);
            head[4..7].copy_from_slice(&(MAX_MESSAGE as u32).to_be_bytes()[1..]);
            wire.extend(head);
        }
        server.write_all(&wire).await.unwrap();
        assert!(
            session
                .message()
                .await
                .err()
                .unwrap()
                .to_string()
                .contains("总量")
        );
        let (mut session, mut server) = fixture_session().await;
        session.chunk = 1;
        let mut first = fixture_wire(3, 8, 1, 0, &[0], 1);
        first[4..7].copy_from_slice(&[0, 0, 4]);
        first.extend(fixture_wire(2, 2, 0, 0, &3u32.to_be_bytes(), 1));
        server.write_all(&first).await.unwrap();
        assert!(matches!(session.event().await.unwrap(), Event::Ignore));
        assert_eq!(session.incomplete, 0);
    }
    #[tokio::test]
    async fn aggregate_checks_lengths_and_maps_relative_timestamps() {
        let (mut session, _server) = fixture_session().await;
        let a = flv_tag(8, 100, &[0xaf, 0, 0x12, 0x10]).unwrap();
        let b = flv_tag(8, 120, &[0xaf, 1, 1]).unwrap();
        let mut payload = a;
        payload.extend(b);
        session.aggregate = Some(Aggregate {
            header: Header {
                timestamp: 500,
                stream_id: 1,
                ..Header::default()
            },
            payload,
            offset: 0,
            first_timestamp: None,
        });
        assert_eq!(
            session
                .aggregate_message()
                .unwrap()
                .unwrap()
                .header
                .timestamp,
            500
        );
        assert_eq!(
            session
                .aggregate_message()
                .unwrap()
                .unwrap()
                .header
                .timestamp,
            520
        );
        assert!(session.aggregate_message().unwrap().is_none());
        session.aggregate = Some(Aggregate {
            header: Header::default(),
            payload: vec![0; 15],
            offset: 0,
            first_timestamp: None,
        });
        assert!(session.aggregate_message().is_err());
    }

    #[tokio::test]
    async fn aggregate_submessage_stream_id_is_overridden_and_flv_stream_id_is_zero() {
        let (mut session, _server) = fixture_session().await;
        session.aggregate = Some(Aggregate {
            header: Header {
                timestamp: 500,
                stream_id: 7,
                ..Header::default()
            },
            payload: vec![
                8, 0, 0, 4, 0, 0, 100, 0, 0x12, 0x34, 0x56, 0xaf, 0, 0x12, 0x10, 0, 0, 0, 15,
            ],
            offset: 0,
            first_timestamp: None,
        });
        let message = session.aggregate_message().unwrap().unwrap();
        assert_eq!(message.header.stream_id, 7);
        assert_eq!(message.header.timestamp, 500);
        let (flv, frame) = session.media(message).unwrap();
        assert!(!frame);
        assert_eq!(&flv[8..11], &[0, 0, 0]);
        assert_eq!(&flv[11..15], &[0xaf, 0, 0x12, 0x10]);
        assert!(session.aggregate_message().unwrap().is_none());
    }

    #[tokio::test]
    async fn unpolled_body_applies_backpressure_to_control_reads() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            fixture_start(&mut socket, 128).await;
            fixture_frames(&mut socket, 128).await;
            socket
                .write_all(&fixture_wire(2, 4, 0, 0, &[0, 6, 1, 2, 3, 4], 128))
                .await
                .unwrap();
            let mut first = [0];
            assert!(
                timeout(Duration::from_millis(40), socket.read(&mut first))
                    .await
                    .is_err()
            );
            ready_tx.send(()).unwrap();
            let (kind, _, bytes) = fixture_read(&mut socket).await;
            assert_eq!((kind, bytes), (4, vec![0, 7, 1, 2, 3, 4]));
            socket
                .write_all(&fixture_wire(2, 4, 0, 0, &[0, 1, 0, 0, 0, 1], 128))
                .await
                .unwrap();
        });
        let body = open(
            &format!("rtmp://{addr}/live/movie?key=%2F+x"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let mut stream = body.into_data_stream();
        assert!(stream.next().await.unwrap().is_ok());
        timeout(Duration::from_secs(2), ready_rx)
            .await
            .unwrap()
            .unwrap();
        assert!(
            timeout(Duration::from_secs(2), stream.next())
                .await
                .unwrap()
                .is_none()
        );
        task.await.unwrap();
    }

    #[tokio::test]
    async fn cancellation_closes_socket_while_body_is_never_polled() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            fixture_start(&mut socket, 128).await;
            fixture_frames(&mut socket, 128).await;
            let mut byte = [0];
            timeout(Duration::from_secs(2), socket.read(&mut byte))
                .await
                .unwrap()
                .unwrap()
        });
        let cancel = CancellationToken::new();
        let body = open(
            &format!("rtmp://{addr}/live/movie?key=%2F+x"),
            cancel.clone(),
        )
        .await
        .unwrap();
        cancel.cancel();
        // Keep the unpolled Body alive until the server independently observes EOF.
        assert_eq!(task.await.unwrap(), 0);
        drop(body);
    }

    #[tokio::test]
    async fn cancellation_watcher_drops_all_socket_references() {
        let (session, _server) = fixture_session().await;
        let (socket, watcher) =
            watch_cancellation(session.socket, CancellationToken::new()).unwrap();
        let observer = Arc::downgrade(&watcher.socket);
        drop(watcher);
        drop(socket);
        for _ in 0..32 {
            if observer.upgrade().is_none() {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("cancellation watcher retained socket after Drop");
    }

    #[tokio::test]
    async fn play_ack_and_sequence_headers_do_not_count_as_first_frame() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            fixture_start(&mut socket, 128).await;
            socket
                .write_all(&fixture_wire(7, 9, 1, 0, AVC_CONFIG, 128))
                .await
                .unwrap();
            socket
                .write_all(&fixture_wire(6, 8, 1, 0, &[0xaf, 0, 0x12, 0x10], 128))
                .await
                .unwrap();
            socket
                .write_all(&fixture_wire(
                    3,
                    20,
                    1,
                    0,
                    &status("onStatus", "NetStream.Play.Stop"),
                    128,
                ))
                .await
                .unwrap();
        });
        let result = open(
            &format!("rtmp://{addr}/live/movie?key=%2F+x"),
            CancellationToken::new(),
        )
        .await;
        let error = result.err().unwrap().to_string();
        assert!(error.contains("未发送可用音视频帧"));
        assert!(!error.contains("%2F+x"));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn authentication_status_and_handshake_fail_without_reflecting_secrets() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            fixture_handshake(&mut socket).await;
            fixture_command(&mut socket, "connect").await;
            let mut reject = status("_error", "NetConnection.Connect.Rejected");
            reject.extend(amf_string("private-stream-key"));
            socket
                .write_all(&fixture_wire(3, 20, 0, 0, &reject, 128))
                .await
                .unwrap();
        });
        let error = open(
            &format!("rtmp://{addr}/live/private-stream-key"),
            CancellationToken::new(),
        )
        .await
        .err()
        .unwrap()
        .to_string();
        assert!(!error.contains("private-stream-key"));
        assert!(error.contains("认证"));
        task.await.unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut hello = [0; 1537];
            socket.read_exact(&mut hello).await.unwrap();
            let mut reply = [0; 1537];
            reply[0] = 3;
            reply[5] = 1;
            socket.write_all(&reply).await.unwrap();
        });
        assert!(
            open(
                &format!("rtmp://{addr}/live/private-stream-key"),
                CancellationToken::new()
            )
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("复杂握手")
        );
        task.await.unwrap();
    }

    #[tokio::test]
    async fn dynamic_bandwidth_after_hard_remains_hard_across_updates() {
        let (mut session, mut server) = fixture_session().await;
        for (window, limit) in [(131072u32, 0), (196608, 2), (262144, 2)] {
            let mut payload = window.to_be_bytes().to_vec();
            payload.push(limit);
            server
                .write_all(&fixture_wire(2, 6, 0, 0, &payload, 128))
                .await
                .unwrap();
            assert!(matches!(session.event().await.unwrap(), Event::Ignore));
            assert_eq!(session.peer_window, Some(window));
            assert_eq!(session.peer_limit, 0);
            assert_eq!(
                timeout(Duration::from_secs(1), fixture_read(&mut server))
                    .await
                    .unwrap(),
                (5, 0, window.to_be_bytes().to_vec())
            );
        }
    }

    #[tokio::test]
    async fn soft_bandwidth_uses_minimum_and_ignores_dynamic_updates() {
        let (mut session, mut server) = fixture_session().await;
        for (window, limit, expected, expected_limit, reply) in [
            (131072u32, 0, 131072u32, 0, true),
            (196608, 1, 131072, 1, false),
            (262144, 2, 131072, 1, false),
            (65536, 1, 65536, 1, true),
            (1, 2, 65536, 1, false),
        ] {
            let mut payload = window.to_be_bytes().to_vec();
            payload.push(limit);
            server
                .write_all(&fixture_wire(2, 6, 0, 0, &payload, 128))
                .await
                .unwrap();
            assert!(matches!(session.event().await.unwrap(), Event::Ignore));
            assert_eq!(session.peer_window, Some(expected));
            assert_eq!(session.peer_limit, expected_limit);
            if reply {
                assert_eq!(
                    timeout(Duration::from_secs(1), fixture_read(&mut server))
                        .await
                        .unwrap(),
                    (5, 0, expected.to_be_bytes().to_vec())
                );
            } else {
                assert!(
                    timeout(Duration::from_millis(40), server.read_u8())
                        .await
                        .is_err()
                );
            }
        }
    }

    #[tokio::test]
    async fn initial_dynamic_bandwidth_ignores_even_small_windows() {
        let (mut session, mut server) = fixture_session().await;
        for window in [131072u32, 1] {
            let mut payload = window.to_be_bytes().to_vec();
            payload.push(2);
            server
                .write_all(&fixture_wire(2, 6, 0, 0, &payload, 128))
                .await
                .unwrap();
            assert!(matches!(session.event().await.unwrap(), Event::Ignore));
            assert_eq!(session.peer_window, None);
            assert_eq!(session.peer_limit, 2);
            assert!(
                timeout(Duration::from_millis(40), server.read_u8())
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn truncated_chunks_and_invalid_control_windows_fail_closed() {
        let (mut session, mut server) = fixture_session().await;
        server.write_all(&[3, 0, 0]).await.unwrap();
        drop(server);
        assert!(
            session
                .message()
                .await
                .err()
                .unwrap()
                .to_string()
                .contains("截断")
        );
        for (kind, payload) in [
            (1, vec![0, 1, 0, 1]),
            (5, vec![0, 0, 0, 1]),
            (6, vec![0, 0, 0, 1, 0]),
            (3, vec![0, 0, 0, 1]),
        ] {
            let (mut session, mut server) = fixture_session().await;
            server
                .write_all(&fixture_wire(2, kind, 0, 0, &payload, 128))
                .await
                .unwrap();
            assert!(session.event().await.is_err());
        }
        let (mut session, mut server) = fixture_session().await;
        server
            .write_all(&fixture_wire(2, 6, 0, 0, &[0, 1, 0, 0, 0], 128))
            .await
            .unwrap();
        assert!(matches!(session.event().await.unwrap(), Event::Ignore));
        assert_eq!(session.peer_window, Some(65536));
        assert_eq!(
            fixture_read(&mut server).await,
            (5, 0, 65536u32.to_be_bytes().to_vec())
        );
    }
}
