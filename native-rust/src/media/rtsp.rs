//! Pull-driven RTSP 1.0 / RTP-over-TCP to FLV, without an external media process.
//! Wire formats: RFC 2326 §§10–12, RFC 3550, RFC 6184 §5, RFC 3640 §3.
//! https://www.rfc-editor.org/rfc/rfc2326
//! https://www.rfc-editor.org/rfc/rfc3550
//! https://www.rfc-editor.org/rfc/rfc6184
//! https://www.rfc-editor.org/rfc/rfc3640
//!
//! AVC is limited to non-interleaved, low-delay access units (no B/SP/SI slices).
//! AAC is complete, non-interleaved AAC-LC AUs; no LATM, AU fragmentation or SBR.
//! A single Drop-bound task observes cancellation only; media is never prefetched.
use anyhow::{Result, bail, ensure};
use axum::body::{Body, Bytes};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::stream;
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, Shutdown},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    task::JoinHandle,
    time::{Instant, sleep_until, timeout},
};
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

const MAX_URL: usize = 8192;
const MAX_HEADER: usize = 16 * 1024;
const MAX_BODY: usize = 256 * 1024;
const MAX_NAL: usize = 2 * 1024 * 1024;
const MAX_ACCESS_UNIT: usize = 4 * 1024 * 1024;
const MAX_STARTUP: usize = 8 * 1024 * 1024;
const MAX_QUEUED_PACKETS: usize = 512;
const MAX_FRAMES: usize = 512;
const MAX_CONTROL_RUN: usize = 2048;
const NTP_SCALE: i128 = 1_i128 << 32;

#[derive(Clone, Copy)]
struct Timing {
    opening: Duration,
    idle: Duration,
    keepalive_max: Duration,
    report: Duration,
}
impl Default for Timing {
    fn default() -> Self {
        Self {
            opening: Duration::from_secs(15),
            idle: Duration::from_secs(15),
            keepalive_max: Duration::from_secs(25),
            report: Duration::from_secs(5),
        }
    }
}

struct Credentials {
    username: String,
    password: String,
}
struct Address {
    url: Url,
    host: String,
    port: u16,
    credentials: Option<Credentials>,
}
impl Address {
    fn parse(raw: &str) -> Result<Self> {
        ensure!(
            !raw.is_empty()
                && raw.len() <= MAX_URL
                && !raw.contains('\\')
                && !raw.chars().any(|c| c.is_whitespace() || c.is_control()),
            "RTSP 地址为空、过长或包含控制字符"
        );
        let mut url = Url::parse(raw).map_err(|_| anyhow::anyhow!("RTSP 地址格式无效"))?;
        ensure!(url.scheme() == "rtsp", "仅支持 rtsp://；RTSPS 尚未实现");
        ensure!(url.fragment().is_none(), "RTSP 地址不允许片段");
        let host = match url.host() {
            Some(Host::Domain(value)) => {
                ensure!(
                    !value.parse::<IpAddr>().is_ok_and(|ip| ip.is_multicast()),
                    "RTSP 不支持多播"
                );
                value.to_owned()
            }
            Some(Host::Ipv4(value)) => {
                ensure!(!value.is_multicast(), "RTSP 不支持多播");
                value.to_string()
            }
            Some(Host::Ipv6(value)) => {
                ensure!(!value.is_multicast(), "RTSP 不支持多播");
                value.to_string()
            }
            None => bail!("RTSP 地址缺少主机"),
        };
        let port = url.port().unwrap_or(554);
        ensure!(port != 0, "RTSP 端口无效");
        let authority =
            raw_authority(raw).ok_or_else(|| anyhow::anyhow!("RTSP 地址缺少 authority"))?;
        ensure!(
            authority.bytes().filter(|byte| *byte == b'@').count() <= 1,
            "RTSP userinfo 分隔符有歧义"
        );
        let has_userinfo = authority.contains('@');
        ensure!(
            !has_userinfo || !url.username().is_empty(),
            "RTSP 不允许空用户名 userinfo"
        );
        let credentials = if has_userinfo {
            let username = percent_decode(url.username())?;
            let password = percent_decode(url.password().unwrap_or_default())?;
            ensure!(
                !username.is_empty()
                    && username.len() <= 256
                    && password.len() <= 1024
                    && !username.contains(':')
                    && !username.chars().any(char::is_control)
                    && !password.chars().any(char::is_control),
                "RTSP 凭据格式不受支持"
            );
            Some(Credentials { username, password })
        } else {
            None
        };
        url.set_username("")
            .map_err(|_| anyhow::anyhow!("RTSP 地址无效"))?;
        url.set_password(None)
            .map_err(|_| anyhow::anyhow!("RTSP 地址无效"))?;
        Ok(Self {
            url,
            host,
            port,
            credentials,
        })
    }

    fn resolve(&self, base: &Url, value: &str) -> Result<Url> {
        ensure!(
            !value.is_empty()
                && value.len() <= MAX_URL
                && !value.contains('\\')
                && raw_authority(value).is_none_or(|authority| !authority.contains('@'))
                && !value.chars().any(|c| c.is_whitespace() || c.is_control()),
            "RTSP 控制地址无效"
        );
        let url = base
            .join(value)
            .map_err(|_| anyhow::anyhow!("RTSP 控制地址无效"))?;
        ensure!(
            url.scheme() == "rtsp"
                && url.host() == self.url.host()
                && url.port().unwrap_or(554) == self.port
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
                && url.as_str().len() <= MAX_URL,
            "RTSP 拒绝跨源、含凭据或不受支持的控制地址"
        );
        Ok(url)
    }
}

fn raw_authority(value: &str) -> Option<&str> {
    let rest = if let Some(rest) = value.strip_prefix("//") {
        rest
    } else {
        value.split_once("://")?.1
    };
    Some(rest.split(['/', '?', '#']).next().unwrap_or_default())
}

pub(super) fn validate(address: &str) -> Result<()> {
    Address::parse(address).map(|_| ())
}

fn percent_decode(value: &str) -> Result<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut offset = 0;
    while offset < bytes.len() {
        if bytes[offset] == b'%' {
            ensure!(offset + 2 < bytes.len(), "RTSP 凭据转义无效");
            let high =
                hex(bytes[offset + 1]).ok_or_else(|| anyhow::anyhow!("RTSP 凭据转义无效"))?;
            let low = hex(bytes[offset + 2]).ok_or_else(|| anyhow::anyhow!("RTSP 凭据转义无效"))?;
            decoded.push((high << 4) | low);
            offset += 3;
        } else {
            decoded.push(bytes[offset]);
            offset += 1;
        }
    }
    String::from_utf8(decoded).map_err(|_| anyhow::anyhow!("RTSP 凭据编码不受支持"))
}
fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
fn decimal(value: &str, maximum: u64) -> Result<u64> {
    ensure!(!value.is_empty() && value.len() <= 20, "RTSP 数值字段无效");
    let mut number = 0_u64;
    for byte in value.bytes() {
        ensure!(byte.is_ascii_digit(), "RTSP 数值字段无效");
        number = number
            .checked_mul(10)
            .and_then(|n| n.checked_add(u64::from(byte - b'0')))
            .filter(|n| *n <= maximum)
            .ok_or_else(|| anyhow::anyhow!("RTSP 数值字段越界"))?;
    }
    Ok(number)
}

struct Headers(Vec<(String, String)>);
impl Headers {
    fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
    fn required(&self, name: &str) -> Result<&str> {
        self.get(name)
            .ok_or_else(|| anyhow::anyhow!("RTSP 响应缺少必要头字段"))
    }
}
struct Response {
    status: u16,
    cseq: u32,
    headers: Headers,
    body: Vec<u8>,
}
struct ServerRequest {
    method: String,
    #[cfg(test)]
    uri: String,
    cseq: u32,
    headers: Headers,
}
enum Event {
    Response(Response),
    Request(ServerRequest),
    Packet(u8, Vec<u8>),
}

struct Wire {
    socket: TcpStream,
    buffer: Vec<u8>,
}
impl Wire {
    async fn fill(&mut self, count: usize) -> Result<()> {
        ensure!(count <= MAX_HEADER + MAX_BODY, "RTSP 输入超过限额");
        while self.buffer.len() < count {
            let mut bytes = [0_u8; 8192];
            let read = self
                .socket
                .read(&mut bytes)
                .await
                .map_err(|_| anyhow::anyhow!("RTSP TCP 读取失败"))?;
            ensure!(read != 0, "RTSP 连接已关闭");
            ensure!(
                self.buffer.len() + read <= MAX_HEADER + MAX_BODY + 8192,
                "RTSP 输入超过限额"
            );
            self.buffer.extend_from_slice(&bytes[..read]);
        }
        Ok(())
    }

    async fn next(&mut self) -> Result<Event> {
        self.fill(1).await?;
        if self.buffer[0] == b'$' {
            self.fill(4).await?;
            let length = usize::from(u16::from_be_bytes([self.buffer[2], self.buffer[3]]));
            ensure!(length != 0, "RTSP interleaved 空包");
            self.fill(4 + length).await?;
            let channel = self.buffer[1];
            let payload = self.buffer[4..4 + length].to_vec();
            self.buffer.drain(..4 + length);
            return Ok(Event::Packet(channel, payload));
        }
        let header_end = loop {
            if let Some(end) = self
                .buffer
                .windows(4)
                .position(|bytes| bytes == b"\r\n\r\n")
            {
                ensure!(end + 4 <= MAX_HEADER, "RTSP 头字段超过限额");
                break end + 4;
            }
            ensure!(self.buffer.len() < MAX_HEADER, "RTSP 头字段超过限额");
            self.fill(self.buffer.len() + 1).await?;
        };
        let text = std::str::from_utf8(&self.buffer[..header_end - 4])
            .map_err(|_| anyhow::anyhow!("RTSP 头字段编码无效"))?;
        let (first, headers) = parse_headers(text)?;
        let first = first.to_owned();
        let length = headers
            .get("content-length")
            .map(|value| decimal(value, MAX_BODY as u64))
            .transpose()?
            .unwrap_or(0) as usize;
        self.fill(header_end + length).await?;
        let body = self.buffer[header_end..header_end + length].to_vec();
        self.buffer.drain(..header_end + length);
        let cseq = decimal(headers.required("cseq")?, u32::MAX as u64)? as u32;
        ensure!(cseq != 0, "RTSP CSeq 无效");
        if let Some(status) = first.strip_prefix("RTSP/1.0 ") {
            let code = status.split(' ').next().unwrap_or_default();
            ensure!(code.len() == 3, "RTSP 状态行无效");
            let status = decimal(code, 599)? as u16;
            ensure!((100..=599).contains(&status), "RTSP 状态码无效");
            Ok(Event::Response(Response {
                status,
                cseq,
                headers,
                body,
            }))
        } else {
            let parts: Vec<_> = first.split(' ').collect();
            ensure!(
                parts.len() == 3
                    && parts[2] == "RTSP/1.0"
                    && !parts[0].is_empty()
                    && parts[0]
                        .bytes()
                        .all(|byte| byte.is_ascii_uppercase() || byte == b'_')
                    && !parts[1].is_empty()
                    && parts[1].len() <= MAX_URL,
                "RTSP 请求行无效"
            );
            Ok(Event::Request(ServerRequest {
                method: parts[0].to_owned(),
                #[cfg(test)]
                uri: parts[1].to_owned(),
                cseq,
                headers,
            }))
        }
    }

    async fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.socket
            .write_all(bytes)
            .await
            .map_err(|_| anyhow::anyhow!("RTSP TCP 写入失败"))
    }

    async fn interleaved(&mut self, channel: u8, bytes: &[u8]) -> Result<()> {
        ensure!(
            !bytes.is_empty() && bytes.len() <= u16::MAX as usize,
            "RTCP 输出超过限额"
        );
        let length = (bytes.len() as u16).to_be_bytes();
        let mut packet = Vec::with_capacity(bytes.len() + 4);
        packet.extend_from_slice(&[b'$', channel, length[0], length[1]]);
        packet.extend_from_slice(bytes);
        self.write(&packet).await
    }
}

fn parse_headers(text: &str) -> Result<(&str, Headers)> {
    ensure!(
        text.is_ascii()
            && !text
                .bytes()
                .any(|b| b < 0x20 && b != b'\r' && b != b'\n' && b != b'\t')
            && !text.bytes().any(|b| b == 0x7f),
        "RTSP 头字段包含无效字符"
    );
    let mut lines = text.split("\r\n");
    let first = lines.next().unwrap_or_default();
    ensure!(
        !first.is_empty() && !first.contains(['\r', '\n', '\t']) && first.len() <= MAX_URL + 64,
        "RTSP 起始行无效"
    );
    let mut fields = Vec::new();
    for line in lines {
        ensure!(
            fields.len() < 64 && !line.starts_with([' ', '\t']) && !line.contains(['\r', '\n']),
            "RTSP 头字段无效或过多"
        );
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("RTSP 头字段无效"))?;
        ensure!(
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "RTSP 头字段名无效"
        );
        let name = name.to_ascii_lowercase();
        ensure!(
            !fields.iter().any(|(key, _)| key == &name),
            "RTSP 拒绝重复头字段"
        );
        fields.push((name, value.trim_matches([' ', '\t']).to_owned()));
    }
    Ok((first, Headers(fields)))
}

#[derive(Clone, Copy)]
enum HashAlgorithm {
    Md5,
    Sha256,
}
impl HashAlgorithm {
    fn hash(self, value: &str) -> String {
        match self {
            Self::Md5 => format!("{:x}", md5::compute(value.as_bytes())),
            Self::Sha256 => format!("{:x}", Sha256::digest(value.as_bytes())),
        }
    }
}
enum Auth {
    Basic,
    Digest {
        realm: String,
        nonce: String,
        opaque: Option<String>,
        algorithm: HashAlgorithm,
        algorithm_name: String,
        session: bool,
        qop: bool,
        count: u32,
        cnonce: String,
    },
}
impl Auth {
    fn challenge(value: &str) -> Result<Self> {
        ensure!(value.len() <= 4096, "RTSP 认证挑战过长");
        let (scheme, parameters) = value
            .split_once(' ')
            .ok_or_else(|| anyhow::anyhow!("RTSP 认证挑战无效"))?;
        let parameters = auth_parameters(parameters)?;
        if scheme.eq_ignore_ascii_case("Basic") {
            ensure!(parameters.contains_key("realm"), "RTSP Basic 挑战无效");
            return Ok(Self::Basic);
        }
        ensure!(
            scheme.eq_ignore_ascii_case("Digest"),
            "RTSP 认证方案尚未支持"
        );
        let realm = parameters
            .get("realm")
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("RTSP Digest 挑战无效"))?;
        let nonce = parameters
            .get("nonce")
            .cloned()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("RTSP Digest 挑战无效"))?;
        ensure!(
            parameters
                .get("userhash")
                .is_none_or(|s| s.eq_ignore_ascii_case("false")),
            "RTSP Digest userhash 尚未支持"
        );
        ensure!(
            parameters
                .get("charset")
                .is_none_or(|s| s.eq_ignore_ascii_case("UTF-8")),
            "RTSP 认证字符集尚未支持"
        );
        let algorithm_name = parameters
            .get("algorithm")
            .map(String::as_str)
            .unwrap_or("MD5");
        let (algorithm, session, canonical) = match algorithm_name.to_ascii_lowercase().as_str() {
            "md5" => (HashAlgorithm::Md5, false, "MD5"),
            "md5-sess" => (HashAlgorithm::Md5, true, "MD5-sess"),
            "sha-256" => (HashAlgorithm::Sha256, false, "SHA-256"),
            "sha-256-sess" => (HashAlgorithm::Sha256, true, "SHA-256-sess"),
            _ => bail!("RTSP Digest 算法尚未支持"),
        };
        let qop = if let Some(value) = parameters.get("qop") {
            ensure!(
                value
                    .split(',')
                    .any(|s| s.trim().eq_ignore_ascii_case("auth")),
                "RTSP Digest 仅支持 qop=auth"
            );
            true
        } else {
            false
        };
        let mut random = [0_u8; 16];
        rand::thread_rng().fill_bytes(&mut random);
        let cnonce = random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        Ok(Self::Digest {
            realm,
            nonce,
            opaque: parameters.get("opaque").cloned(),
            algorithm,
            algorithm_name: canonical.to_owned(),
            session,
            qop,
            count: 0,
            cnonce,
        })
    }

    fn authorization(
        &mut self,
        credentials: &Credentials,
        method: &str,
        uri: &str,
    ) -> Result<String> {
        match self {
            Self::Basic => Ok(format!(
                "Basic {}",
                STANDARD.encode(format!("{}:{}", credentials.username, credentials.password))
            )),
            Self::Digest {
                realm,
                nonce,
                opaque,
                algorithm,
                algorithm_name,
                session,
                qop,
                count,
                cnonce,
            } => {
                *count = count
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("RTSP 认证计数耗尽"))?;
                let initial = algorithm.hash(&format!(
                    "{}:{}:{}",
                    credentials.username, realm, credentials.password
                ));
                let ha1 = if *session {
                    algorithm.hash(&format!("{initial}:{nonce}:{cnonce}"))
                } else {
                    initial
                };
                let ha2 = algorithm.hash(&format!("{method}:{uri}"));
                let nc = format!("{count:08x}");
                let response = if *qop {
                    algorithm.hash(&format!("{ha1}:{nonce}:{nc}:{cnonce}:auth:{ha2}"))
                } else {
                    algorithm.hash(&format!("{ha1}:{nonce}:{ha2}"))
                };
                let mut result = format!(
                    "Digest username={}, realm={}, nonce={}, uri={}, response={}, algorithm={}",
                    quoted(&credentials.username),
                    quoted(realm),
                    quoted(nonce),
                    quoted(uri),
                    quoted(&response),
                    algorithm_name,
                );
                if *qop {
                    result.push_str(&format!(", qop=auth, nc={nc}, cnonce={}", quoted(cnonce)));
                } else if *session {
                    result.push_str(&format!(", cnonce={}", quoted(cnonce)));
                }
                if let Some(opaque) = opaque {
                    result.push_str(&format!(", opaque={}", quoted(opaque)));
                }
                ensure!(result.len() <= 8192, "RTSP 认证输出超过限额");
                Ok(result)
            }
        }
    }
}
fn quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}
fn auth_parameters(value: &str) -> Result<HashMap<String, String>> {
    let bytes = value.as_bytes();
    let mut offset = 0;
    let mut fields = HashMap::new();
    while offset < bytes.len() {
        while offset < bytes.len() && matches!(bytes[offset], b' ' | b'\t') {
            offset += 1;
        }
        let start = offset;
        while offset < bytes.len()
            && (bytes[offset].is_ascii_alphanumeric() || bytes[offset] == b'-')
        {
            offset += 1;
        }
        ensure!(
            offset > start && fields.len() < 16,
            "RTSP 认证参数无效或过多"
        );
        let name = value[start..offset].to_ascii_lowercase();
        while offset < bytes.len() && bytes[offset] == b' ' {
            offset += 1;
        }
        ensure!(bytes.get(offset) == Some(&b'='), "RTSP 认证参数无效");
        offset += 1;
        while offset < bytes.len() && bytes[offset] == b' ' {
            offset += 1;
        }
        let mut decoded = String::new();
        if bytes.get(offset) == Some(&b'"') {
            offset += 1;
            loop {
                let byte = *bytes
                    .get(offset)
                    .ok_or_else(|| anyhow::anyhow!("RTSP 认证引号未结束"))?;
                offset += 1;
                if byte == b'"' {
                    break;
                }
                let byte = if byte == b'\\' {
                    let escaped = *bytes
                        .get(offset)
                        .ok_or_else(|| anyhow::anyhow!("RTSP 认证转义无效"))?;
                    offset += 1;
                    escaped
                } else {
                    byte
                };
                ensure!((0x20..0x7f).contains(&byte), "RTSP 认证参数字符无效");
                decoded.push(char::from(byte));
            }
        } else {
            let start = offset;
            while offset < bytes.len() && bytes[offset] != b',' && bytes[offset] != b' ' {
                offset += 1;
            }
            ensure!(
                offset > start
                    && bytes[start..offset]
                        .iter()
                        .all(|b| (0x21..0x7f).contains(b)),
                "RTSP 认证参数无效"
            );
            decoded.push_str(&value[start..offset]);
        }
        ensure!(
            fields.insert(name, decoded).is_none(),
            "RTSP 拒绝重复认证参数"
        );
        while offset < bytes.len() && matches!(bytes[offset], b' ' | b'\t') {
            offset += 1;
        }
        if offset < bytes.len() {
            ensure!(bytes[offset] == b',', "RTSP 认证参数分隔符无效");
            offset += 1;
            ensure!(offset < bytes.len(), "RTSP 认证参数截断");
        }
    }
    Ok(fields)
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Video,
    Audio,
}
struct RtpMap {
    name: String,
    rate: u32,
    channels: u8,
}
struct MediaDescription {
    kind: Kind,
    payloads: Vec<u8>,
    maps: HashMap<u8, RtpMap>,
    formats: HashMap<u8, HashMap<String, String>>,
    control: Option<String>,
    inactive: bool,
}
struct Description {
    aggregate: Url,
    tracks: Vec<Track>,
}

fn parameters(value: &str) -> Result<HashMap<String, String>> {
    let mut result = HashMap::new();
    for entry in value.split(';') {
        let (name, value) = entry
            .trim()
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("SDP fmtp 参数无效"))?;
        let name = name.trim().to_ascii_lowercase();
        ensure!(
            !name.is_empty()
                && result.len() < 32
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "SDP fmtp 参数无效或过多"
        );
        ensure!(
            result.insert(name, value.trim().to_owned()).is_none(),
            "SDP 拒绝重复 fmtp 参数"
        );
    }
    Ok(result)
}
fn parameter_number(
    parameters: &HashMap<String, String>,
    name: &str,
    default: u32,
    maximum: u32,
) -> Result<u32> {
    parameters
        .get(name)
        .map(|s| decimal(s, u64::from(maximum)).map(|n| n as u32))
        .unwrap_or(Ok(default))
}

fn parse_sdp(address: &Address, base: &Url, bytes: &[u8]) -> Result<Description> {
    ensure!(
        !bytes.is_empty() && bytes.len() <= MAX_BODY,
        "SDP 为空或超过限额"
    );
    let text = std::str::from_utf8(bytes).map_err(|_| anyhow::anyhow!("SDP 编码无效"))?;
    ensure!(
        !text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t')),
        "SDP 包含控制字符"
    );
    let mut media: Vec<MediaDescription> = Vec::new();
    let mut aggregate = None;
    let mut version = false;
    let mut line_count = 0;
    for line in text.lines() {
        line_count += 1;
        ensure!(
            line_count <= 2048 && line.len() <= 8192,
            "SDP 行数或行长超过限额"
        );
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        let (name, value) = line
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("SDP 行无效"))?;
        ensure!(name.len() == 1, "SDP 字段无效");
        match name {
            "v" => {
                ensure!(!version && value == "0", "SDP 版本无效");
                version = true;
            }
            "c" => {
                let fields: Vec<_> = value.split_whitespace().collect();
                ensure!(
                    fields.len() == 3 && fields[0] == "IN" && matches!(fields[1], "IP4" | "IP6"),
                    "SDP 连接字段无效"
                );
                ensure!(!fields[2].contains('/'), "RTSP 不支持 SDP 多播");
                if let Ok(ip) = fields[2].parse::<IpAddr>() {
                    ensure!(!ip.is_multicast(), "RTSP 不支持 SDP 多播");
                }
            }
            "m" => {
                ensure!(media.len() < 2, "RTSP 最多支持一条 H.264 和一条 AAC 轨道");
                let fields: Vec<_> = value.split_whitespace().collect();
                ensure!(fields.len() >= 4 && fields.len() <= 20, "SDP 媒体字段无效");
                let kind = match fields[0] {
                    "video" => Kind::Video,
                    "audio" => Kind::Audio,
                    _ => bail!("RTSP 媒体类型尚未支持"),
                };
                ensure!(
                    !media.iter().any(|m| m.kind == kind),
                    "RTSP 不支持重复媒体轨道"
                );
                decimal(fields[1], u16::MAX as u64)?;
                ensure!(
                    fields[2].eq_ignore_ascii_case("RTP/AVP"),
                    "RTSP SDP 仅支持 RTP/AVP"
                );
                let mut payloads = Vec::new();
                for value in &fields[3..] {
                    let payload = decimal(value, 127)? as u8;
                    ensure!(!payloads.contains(&payload), "SDP 重复 payload 类型");
                    payloads.push(payload);
                }
                media.push(MediaDescription {
                    kind,
                    payloads,
                    maps: HashMap::new(),
                    formats: HashMap::new(),
                    control: None,
                    inactive: false,
                });
            }
            "a" => {
                if let Some(value) = value.strip_prefix("control:") {
                    let slot = media
                        .last_mut()
                        .map(|m| &mut m.control)
                        .unwrap_or(&mut aggregate);
                    ensure!(slot.is_none(), "SDP 重复 control 属性");
                    *slot = Some(value.to_owned());
                } else if let Some(value) = value.strip_prefix("rtpmap:") {
                    let current = media
                        .last_mut()
                        .ok_or_else(|| anyhow::anyhow!("SDP rtpmap 不在媒体段内"))?;
                    let (payload, format) = value
                        .split_once(' ')
                        .ok_or_else(|| anyhow::anyhow!("SDP rtpmap 无效"))?;
                    let payload = decimal(payload, 127)? as u8;
                    ensure!(
                        current.payloads.contains(&payload),
                        "SDP rtpmap 引用了未知 payload"
                    );
                    let fields: Vec<_> = format.trim().split('/').collect();
                    ensure!(
                        (2..=3).contains(&fields.len()) && !fields[0].is_empty(),
                        "SDP rtpmap 无效"
                    );
                    let rate = decimal(fields[1], 192_000)? as u32;
                    ensure!(rate != 0, "SDP RTP 时钟无效");
                    let channels = if fields.len() == 3 {
                        decimal(fields[2], 8)? as u8
                    } else {
                        1
                    };
                    ensure!(
                        current
                            .maps
                            .insert(
                                payload,
                                RtpMap {
                                    name: fields[0].to_ascii_uppercase(),
                                    rate,
                                    channels
                                }
                            )
                            .is_none(),
                        "SDP 重复 rtpmap"
                    );
                } else if let Some(value) = value.strip_prefix("fmtp:") {
                    let current = media
                        .last_mut()
                        .ok_or_else(|| anyhow::anyhow!("SDP fmtp 不在媒体段内"))?;
                    let (payload, format) = value
                        .split_once(' ')
                        .ok_or_else(|| anyhow::anyhow!("SDP fmtp 无效"))?;
                    let payload = decimal(payload, 127)? as u8;
                    ensure!(
                        current.payloads.contains(&payload),
                        "SDP fmtp 引用了未知 payload"
                    );
                    ensure!(
                        current
                            .formats
                            .insert(payload, parameters(format)?)
                            .is_none(),
                        "SDP 重复 fmtp"
                    );
                } else if value == "rtcp-mux" {
                    bail!("RTSP rtcp-mux 尚未支持");
                } else if value == "inactive" || value == "recvonly" {
                    if let Some(current) = media.last_mut() {
                        current.inactive = true;
                    } else {
                        bail!("RTSP SDP 未声明可发送媒体");
                    }
                }
            }
            _ => {}
        }
    }
    ensure!(version && !media.is_empty(), "SDP 缺少版本或媒体轨道");
    let aggregate_declared = aggregate.is_some();
    let mut aggregate = match aggregate.as_deref() {
        Some("*") => base.clone(),
        None => address.url.clone(),
        Some(value) => address.resolve(base, value)?,
    };
    let mut tracks = Vec::new();
    for mut description in media {
        ensure!(!description.inactive, "RTSP SDP 轨道不发送媒体");
        let payload = description
            .payloads
            .iter()
            .copied()
            .find(|pt| {
                description
                    .maps
                    .get(pt)
                    .is_some_and(|map| match description.kind {
                        Kind::Video => {
                            map.name == "H264" && map.rate == 90_000 && map.channels == 1
                        }
                        Kind::Audio => {
                            map.name == "MPEG4-GENERIC" && (1..=2).contains(&map.channels)
                        }
                    })
            })
            .ok_or_else(|| anyhow::anyhow!("RTSP 仅支持 H.264/90000 和 MPEG4-GENERIC AAC-LC"))?;
        let map = description.maps.remove(&payload).expect("selected RTP map");
        let format = description.formats.remove(&payload).unwrap_or_default();
        let codec = match description.kind {
            Kind::Video => Codec::H264(H264::from_sdp(&format)?),
            Kind::Audio => Codec::Aac(Aac::from_sdp(&format, &map)?),
        };
        let control = description
            .control
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("SDP 轨道缺少 control 地址"))?;
        ensure!(control != "*", "SDP 媒体 control 不允许通配符");
        let url = address.resolve(base, control)?;
        ensure!(
            !tracks.iter().any(|track: &Track| track.url == url),
            "SDP 重复控制地址"
        );
        let channel = (tracks.len() * 2) as u8;
        tracks.push(Track {
            url,
            kind: description.kind,
            payload,
            rtp_channel: channel,
            rtcp_channel: channel + 1,
            ssrc: None,
            last_sequence: None,
            clock: Clock::new(map.rate),
            codec,
            ended: false,
        });
    }
    if !aggregate_declared {
        ensure!(tracks.len() == 1, "RTSP 非聚合多轨 PLAY 尚未支持");
        aggregate = tracks[0].url.clone();
    }
    Ok(Description { aggregate, tracks })
}

struct Bits<'a> {
    bytes: &'a [u8],
    offset: usize,
    limit: usize,
}
impl<'a> Bits<'a> {
    fn new(bytes: &'a [u8], limit: usize) -> Result<Self> {
        ensure!(limit <= bytes.len() * 8, "媒体位字段截断");
        Ok(Self {
            bytes,
            offset: 0,
            limit,
        })
    }
    fn read(&mut self, length: usize) -> Result<u32> {
        ensure!(
            length <= 32 && length <= self.limit - self.offset,
            "媒体位字段截断或超过限额"
        );
        let mut result = 0;
        for _ in 0..length {
            result = (result << 1)
                | u32::from((self.bytes[self.offset / 8] >> (7 - self.offset % 8)) & 1);
            self.offset += 1;
        }
        Ok(result)
    }
    fn ue(&mut self) -> Result<u32> {
        let mut zeros = 0;
        while self.read(1)? == 0 {
            zeros += 1;
            ensure!(zeros < 31, "H.264 Exp-Golomb 字段超过限额");
        }
        Ok(((1_u32 << zeros) - 1) + self.read(zeros)?)
    }
}
fn rbsp_prefix(nal: &[u8]) -> Result<Vec<u8>> {
    let mut result = Vec::new();
    let mut zeros = 0;
    let mut offset = 1;
    while offset < nal.len() && result.len() < 64 {
        let byte = nal[offset];
        offset += 1;
        if zeros == 2 && byte == 3 {
            ensure!(
                nal.get(offset).is_some_and(|byte| *byte <= 3),
                "H.264 emulation prevention 无效"
            );
            zeros = 0;
            continue;
        }
        result.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
    Ok(result)
}

struct ParameterSet {
    id: u32,
    parent: Option<u32>,
    bytes: Vec<u8>,
}
struct Fragment {
    timestamp: u32,
    header: u8,
    bytes: Vec<u8>,
}
struct H264 {
    packetization: u32,
    sps: Vec<ParameterSet>,
    pps: Vec<ParameterSet>,
    dirty: bool,
    started: bool,
    timestamp: Option<u32>,
    nals: Vec<Vec<u8>>,
    bytes: usize,
    fragment: Option<Fragment>,
}
impl H264 {
    fn from_sdp(format: &HashMap<String, String>) -> Result<Self> {
        let packetization = parameter_number(format, "packetization-mode", 0, 2)?;
        ensure!(packetization <= 1, "H.264 packetization-mode=2 尚未支持");
        for name in [
            "sprop-interleaving-depth",
            "sprop-deint-buf-req",
            "deint-buf-cap",
        ] {
            ensure!(
                parameter_number(format, name, 0, u32::MAX)? == 0,
                "H.264 RTP 交织尚未支持"
            );
        }
        if let Some(profile) = format.get("profile-level-id") {
            ensure!(
                profile.len() == 6 && profile.bytes().all(|b| hex(b).is_some()),
                "H.264 profile-level-id 无效"
            );
        }
        let mut codec = Self {
            packetization,
            sps: Vec::new(),
            pps: Vec::new(),
            dirty: true,
            started: false,
            timestamp: None,
            nals: Vec::new(),
            bytes: 0,
            fragment: None,
        };
        if let Some(sets) = format.get("sprop-parameter-sets") {
            ensure!(sets.len() <= MAX_HEADER, "H.264 SDP 参数集超过限额");
            for (index, encoded) in sets.split(',').enumerate() {
                ensure!(index < 32, "H.264 参数集过多");
                let nal = STANDARD
                    .decode(encoded)
                    .map_err(|_| anyhow::anyhow!("H.264 SDP 参数集编码无效"))?;
                ensure!(
                    matches!(nal.first().map(|b| b & 31), Some(7 | 8)),
                    "H.264 SDP 参数集类型无效"
                );
                codec.parameter(&nal)?;
            }
            ensure!(
                !codec.sps.is_empty() && !codec.pps.is_empty(),
                "H.264 SDP 必须同时包含 SPS/PPS"
            );
            codec.avcc()?;
        }
        Ok(codec)
    }

    fn parameter(&mut self, nal: &[u8]) -> Result<()> {
        ensure!(
            nal.len() >= 2 && nal.len() <= u16::MAX as usize && nal[0] & 0x80 == 0,
            "H.264 参数集无效或过长"
        );
        let rbsp = rbsp_prefix(nal)?;
        let mut bits = Bits::new(&rbsp, rbsp.len() * 8)?;
        let (sets, id, parent) = match nal[0] & 31 {
            7 => {
                bits.read(24)?;
                let id = bits.ue()?;
                ensure!(id <= 31, "H.264 SPS id 越界");
                (&mut self.sps, id, None)
            }
            8 => {
                let id = bits.ue()?;
                let parent = bits.ue()?;
                ensure!(id <= 255 && parent <= 31, "H.264 PPS id 越界");
                (&mut self.pps, id, Some(parent))
            }
            _ => bail!("H.264 参数集类型无效"),
        };
        if let Some(existing) = sets.iter_mut().find(|set| set.id == id) {
            if existing.bytes == nal {
                return Ok(());
            }
            existing.bytes = nal.to_vec();
            existing.parent = parent;
        } else {
            ensure!(sets.len() < 16, "H.264 参数集数量超过限额");
            sets.push(ParameterSet {
                id,
                parent,
                bytes: nal.to_vec(),
            });
        }
        self.dirty = true;
        self.started = false;
        Ok(())
    }

    fn avcc(&self) -> Result<Vec<u8>> {
        let first = self
            .sps
            .first()
            .ok_or_else(|| anyhow::anyhow!("H.264 缺少 SPS"))?;
        ensure!(
            first.bytes.len() >= 4 && !self.pps.is_empty(),
            "H.264 缺少有效 SPS/PPS"
        );
        ensure!(
            self.pps
                .iter()
                .all(|pps| self.sps.iter().any(|sps| Some(sps.id) == pps.parent)),
            "H.264 PPS 引用了未知 SPS"
        );
        let mut bytes = vec![
            1,
            first.bytes[1],
            first.bytes[2],
            first.bytes[3],
            0xff,
            0xe0 | self.sps.len() as u8,
        ];
        for set in &self.sps {
            bytes.extend_from_slice(&(set.bytes.len() as u16).to_be_bytes());
            bytes.extend_from_slice(&set.bytes);
        }
        bytes.push(self.pps.len() as u8);
        for set in &self.pps {
            bytes.extend_from_slice(&(set.bytes.len() as u16).to_be_bytes());
            bytes.extend_from_slice(&set.bytes);
        }
        if matches!(
            first.bytes[1],
            44 | 83 | 86 | 100 | 110 | 118 | 122 | 128 | 134 | 135 | 138 | 139 | 144 | 244
        ) {
            let rbsp = rbsp_prefix(&first.bytes)?;
            let mut bits = Bits::new(&rbsp, rbsp.len() * 8)?;
            bits.read(24)?;
            bits.ue()?;
            let chroma = bits.ue()?;
            ensure!(chroma <= 3, "H.264 chroma_format_idc 无效");
            if chroma == 3 {
                bits.read(1)?;
            }
            let luma_depth = bits.ue()?;
            let chroma_depth = bits.ue()?;
            ensure!(luma_depth <= 6 && chroma_depth <= 6, "H.264 bit depth 无效");
            bytes.extend_from_slice(&[
                0xfc | chroma as u8,
                0xf8 | luma_depth as u8,
                0xf8 | chroma_depth as u8,
                0,
            ]);
        }
        ensure!(bytes.len() <= MAX_ACCESS_UNIT, "H.264 AVCC 超过限额");
        Ok(bytes)
    }

    fn lost(&mut self) {
        self.timestamp = None;
        self.nals.clear();
        self.bytes = 0;
        self.fragment = None;
        self.started = false;
    }

    fn nal(&mut self, nal: &[u8]) -> Result<()> {
        ensure!(
            !nal.is_empty() && nal.len() <= MAX_NAL && nal[0] & 0x80 == 0,
            "H.264 NAL 无效或超过限额"
        );
        match nal[0] & 31 {
            7 | 8 => return self.parameter(nal),
            1 | 5 => {
                let rbsp = rbsp_prefix(nal)?;
                let mut bits = Bits::new(&rbsp, rbsp.len() * 8)?;
                bits.ue()?;
                let slice_type = bits.ue()?;
                ensure!(
                    slice_type <= 9 && matches!(slice_type % 5, 0 | 2),
                    "H.264 B/SP/SI 帧尚未支持；需要低延迟码流"
                );
                ensure!(
                    nal[0] & 31 != 5 || slice_type % 5 == 2,
                    "H.264 IDR slice 类型无效"
                );
            }
            6 | 9 => {}
            10..=12 => return Ok(()),
            _ => bail!("H.264 NAL 扩展类型尚未支持"),
        }
        ensure!(
            self.nals.len() < 256 && self.bytes + nal.len() + 4 <= MAX_ACCESS_UNIT,
            "H.264 访问单元超过限额"
        );
        self.bytes += nal.len() + 4;
        self.nals.push(nal.to_vec());
        Ok(())
    }

    fn packet(&mut self, timestamp: u32, marker: bool, payload: &[u8]) -> Result<Option<Encoded>> {
        ensure!(
            !payload.is_empty() && payload[0] & 0x80 == 0,
            "H.264 RTP payload 无效"
        );
        if let Some(previous) = self.timestamp {
            ensure!(previous == timestamp, "H.264 访问单元缺少 RTP marker");
        } else {
            self.timestamp = Some(timestamp);
        }
        match payload[0] & 31 {
            1..=23 => {
                ensure!(self.fragment.is_none(), "H.264 FU-A 被其他 NAL 中断");
                self.nal(payload)?;
            }
            24 => {
                ensure!(
                    self.packetization == 1 && self.fragment.is_none(),
                    "H.264 STAP-A 不符合协商模式"
                );
                let mut offset = 1;
                let mut count = 0;
                while offset < payload.len() {
                    ensure!(
                        offset + 2 <= payload.len() && count < 256,
                        "H.264 STAP-A 截断或过多"
                    );
                    let length =
                        usize::from(u16::from_be_bytes([payload[offset], payload[offset + 1]]));
                    offset += 2;
                    ensure!(
                        length != 0 && length <= payload.len() - offset,
                        "H.264 STAP-A NAL 长度无效"
                    );
                    self.nal(&payload[offset..offset + length])?;
                    offset += length;
                    count += 1;
                }
                ensure!(count != 0, "H.264 STAP-A 为空");
            }
            28 => {
                ensure!(
                    self.packetization == 1 && payload.len() >= 3,
                    "H.264 FU-A 无效或未协商"
                );
                let fu = payload[1];
                let start = fu & 0x80 != 0;
                let end = fu & 0x40 != 0;
                let header = (payload[0] & 0xe0) | (fu & 31);
                ensure!(
                    fu & 0x20 == 0 && !(start && end) && (1..=23).contains(&(fu & 31)),
                    "H.264 FU-A 头无效"
                );
                if start {
                    ensure!(self.fragment.is_none(), "H.264 FU-A 重复开始");
                    let mut bytes = vec![header];
                    bytes.extend_from_slice(&payload[2..]);
                    self.fragment = Some(Fragment {
                        timestamp,
                        header,
                        bytes,
                    });
                } else {
                    let fragment = self
                        .fragment
                        .as_mut()
                        .ok_or_else(|| anyhow::anyhow!("H.264 FU-A 缺少开始片段"))?;
                    ensure!(
                        fragment.timestamp == timestamp && fragment.header == header,
                        "H.264 FU-A 片段不一致"
                    );
                    ensure!(
                        fragment.bytes.len() + payload.len() - 2 <= MAX_NAL,
                        "H.264 FU-A 超过限额"
                    );
                    fragment.bytes.extend_from_slice(&payload[2..]);
                }
                ensure!(
                    self.fragment
                        .as_ref()
                        .is_some_and(
                            |fragment| fragment.bytes.len() + self.bytes <= MAX_ACCESS_UNIT
                        ),
                    "H.264 访问单元超过限额"
                );
                if end {
                    let fragment = self.fragment.take().expect("validated FU-A");
                    self.nal(&fragment.bytes)?;
                }
            }
            _ => bail!("H.264 RTP packetization 类型尚未支持"),
        }
        if !marker {
            return Ok(None);
        }
        ensure!(self.fragment.is_none(), "H.264 marker 提前结束 FU-A");
        self.timestamp = None;
        let nals = std::mem::take(&mut self.nals);
        self.bytes = 0;
        if !nals.iter().any(|nal| matches!(nal[0] & 31, 1 | 5)) {
            return Ok(None);
        }
        let key = nals.iter().any(|nal| nal[0] & 31 == 5);
        if !self.started && !key {
            return Ok(None);
        }
        if self.sps.is_empty() || self.pps.is_empty() {
            return Ok(None);
        }
        let config = if self.dirty || !self.started {
            Some(self.avcc()?)
        } else {
            None
        };
        self.started = true;
        self.dirty = false;
        let mut payload = vec![if key { 0x17 } else { 0x27 }, 1, 0, 0, 0];
        for nal in nals {
            payload.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            payload.extend_from_slice(&nal);
        }
        Ok(Some(Encoded {
            timestamp,
            payload,
            config,
        }))
    }
}

struct Aac {
    config: Vec<u8>,
    size_length: usize,
    index_length: usize,
    delta_length: usize,
    duration: u32,
    configured: bool,
}
impl Aac {
    fn from_sdp(format: &HashMap<String, String>, map: &RtpMap) -> Result<Self> {
        ensure!(
            format
                .get("mode")
                .is_some_and(|mode| mode.eq_ignore_ascii_case("AAC-hbr")),
            "AAC 仅支持 MPEG4-GENERIC AAC-hbr"
        );
        ensure!(
            parameter_number(format, "streamtype", 5, 255)? == 5,
            "AAC streamtype 无效"
        );
        for name in [
            "ctsdeltalength",
            "dtsdeltalength",
            "randomaccessindication",
            "streamstateindication",
            "auxiliarydatasizelength",
            "maxdisplacement",
            "de-interleavebuffersize",
        ] {
            ensure!(
                parameter_number(format, name, 0, u32::MAX)? == 0,
                "AAC RTP 可选交织或时间字段尚未支持"
            );
        }
        let encoded = format
            .get("config")
            .ok_or_else(|| anyhow::anyhow!("AAC SDP 缺少 AudioSpecificConfig"))?;
        ensure!(
            !encoded.is_empty() && encoded.len() <= 16 && encoded.len() % 2 == 0,
            "AAC AudioSpecificConfig 长度无效"
        );
        let mut config = Vec::new();
        for bytes in encoded.as_bytes().as_chunks::<2>().0 {
            let high =
                hex(bytes[0]).ok_or_else(|| anyhow::anyhow!("AAC AudioSpecificConfig 编码无效"))?;
            let low =
                hex(bytes[1]).ok_or_else(|| anyhow::anyhow!("AAC AudioSpecificConfig 编码无效"))?;
            config.push((high << 4) | low);
        }
        let mut bits = Bits::new(&config, config.len() * 8)?;
        ensure!(bits.read(5)? == 2, "AAC 仅支持 AAC-LC；SBR/PS 尚未支持");
        let index = bits.read(4)? as usize;
        let rate = if index == 15 {
            bits.read(24)?
        } else {
            *[
                96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000,
                11_025, 8_000, 7_350,
            ]
            .get(index)
            .ok_or_else(|| anyhow::anyhow!("AAC 采样率索引无效"))?
        };
        let channels = bits.read(4)?;
        ensure!(
            rate == map.rate && channels == u32::from(map.channels) && (1..=2).contains(&channels),
            "AAC 配置与 RTP 时钟或声道不一致"
        );
        let duration = if bits.read(1)? == 0 { 1024 } else { 960 };
        ensure!(
            bits.read(1)? == 0 && bits.read(1)? == 0,
            "AAC core coder 或扩展尚未支持"
        );
        ensure!(
            bits.limit - bits.offset <= 7,
            "AAC AudioSpecificConfig 扩展尚未支持"
        );
        while bits.offset < bits.limit {
            ensure!(bits.read(1)? == 0, "AAC 配置尾部无效");
        }
        ensure!(
            parameter_number(format, "constantduration", duration, u32::MAX)? == duration,
            "AAC AU duration 与配置不一致"
        );
        let size_length = parameter_number(format, "sizelength", 0, 32)? as usize;
        let index_length = parameter_number(format, "indexlength", 0, 16)? as usize;
        let delta_length = parameter_number(format, "indexdeltalength", 0, 16)? as usize;
        ensure!(size_length != 0, "AAC sizeLength 必须大于零");
        Ok(Self {
            config,
            size_length,
            index_length,
            delta_length,
            duration,
            configured: false,
        })
    }

    fn packet(&mut self, timestamp: u32, marker: bool, payload: &[u8]) -> Result<Vec<Encoded>> {
        ensure!(
            payload.len() >= 2 && marker,
            "AAC 分片 AU 或缺少 marker 尚未支持"
        );
        let header_bits = usize::from(u16::from_be_bytes([payload[0], payload[1]]));
        ensure!(
            header_bits > 0 && header_bits <= 4096,
            "AAC AU headers 长度无效"
        );
        let header_bytes = header_bits.div_ceil(8);
        ensure!(2 + header_bytes <= payload.len(), "AAC AU headers 截断");
        let mut bits = Bits::new(&payload[2..2 + header_bytes], header_bits)?;
        let mut sizes = Vec::new();
        while bits.offset < bits.limit {
            ensure!(sizes.len() < 64, "AAC AU 数量超过限额");
            let size = bits.read(self.size_length)? as usize;
            let index = bits.read(if sizes.is_empty() {
                self.index_length
            } else {
                self.delta_length
            })?;
            ensure!(
                size > 0 && size <= MAX_BODY && index == 0,
                "AAC AU 大小无效或采用不支持的交织"
            );
            sizes.push(size);
        }
        if header_bits % 8 != 0 {
            let padding = 8 - header_bits % 8;
            ensure!(
                payload[1 + header_bytes] & ((1 << padding) - 1) == 0,
                "AAC AU header padding 无效"
            );
        }
        let total: usize = sizes.iter().sum();
        ensure!(
            2 + header_bytes + total == payload.len(),
            "AAC 分片 AU 或尾部数据尚未支持"
        );
        let mut offset = 2 + header_bytes;
        let mut frames = Vec::with_capacity(sizes.len());
        for (index, size) in sizes.into_iter().enumerate() {
            let mut bytes = vec![0xaf, 1];
            bytes.extend_from_slice(&payload[offset..offset + size]);
            offset += size;
            let config = if self.configured {
                None
            } else {
                self.configured = true;
                Some(self.config.clone())
            };
            frames.push(Encoded {
                timestamp: timestamp.wrapping_add(self.duration * index as u32),
                payload: bytes,
                config,
            });
        }
        Ok(frames)
    }
}

enum Codec {
    H264(H264),
    Aac(Aac),
}
struct Encoded {
    timestamp: u32,
    payload: Vec<u8>,
    config: Option<Vec<u8>>,
}
struct Frame {
    track: usize,
    ticks: i64,
    payload: Vec<u8>,
    config: Option<Vec<u8>>,
}
struct SenderClock {
    ntp: u64,
    raw: u32,
    ticks: Option<i64>,
}
struct Clock {
    rate: u32,
    origin: Option<u32>,
    last: u32,
    ticks: i64,
    sender: Option<SenderClock>,
    last_sender: Option<(u64, u32)>,
}
impl Clock {
    fn new(rate: u32) -> Self {
        Self {
            rate,
            origin: None,
            last: 0,
            ticks: 0,
            sender: None,
            last_sender: None,
        }
    }
    fn origin(&mut self, raw: u32) {
        self.origin = Some(raw);
        self.last = raw;
        self.ticks = 0;
        if let Some(sender) = &mut self.sender {
            sender.ticks = Some(i64::from(sender.raw.wrapping_sub(raw) as i32));
        }
    }
    fn extend(&mut self, raw: u32) -> Result<i64> {
        if self.origin.is_none() {
            self.origin(raw);
            return Ok(0);
        }
        let delta = raw.wrapping_sub(self.last) as i32;
        ensure!(delta >= 0, "RTP 时间戳倒退；重排序或 B 帧尚未支持");
        self.ticks = self
            .ticks
            .checked_add(i64::from(delta))
            .ok_or_else(|| anyhow::anyhow!("RTP 时间戳溢出"))?;
        self.last = raw;
        Ok(self.ticks)
    }
    fn sender(&mut self, ntp: u64, raw: u32) -> Result<()> {
        ensure!(ntp != 0, "RTCP Sender Report 缺少 NTP 时间");
        if let Some((previous, _)) = self.last_sender {
            ensure!(ntp >= previous, "RTCP NTP 时钟倒退");
        }
        self.last_sender = Some((ntp, raw));
        if self.sender.is_none() {
            let ticks = self
                .origin
                .map(|_| self.ticks + i64::from(raw.wrapping_sub(self.last) as i32));
            self.sender = Some(SenderClock { ntp, raw, ticks });
        }
        Ok(())
    }
    fn absolute(&self, ticks: i64) -> Result<i128> {
        let sender = self
            .sender
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("RTSP 尚无公共媒体时钟"))?;
        let origin = sender
            .ticks
            .ok_or_else(|| anyhow::anyhow!("RTSP 尚无 RTP 时钟原点"))?;
        Ok(i128::from(sender.ntp) + i128::from(ticks - origin) * NTP_SCALE / i128::from(self.rate))
    }
}

struct Track {
    url: Url,
    kind: Kind,
    payload: u8,
    rtp_channel: u8,
    rtcp_channel: u8,
    ssrc: Option<u32>,
    last_sequence: Option<u16>,
    clock: Clock,
    codec: Codec,
    ended: bool,
}
struct Rtp<'a> {
    sequence: u16,
    timestamp: u32,
    ssrc: u32,
    marker: bool,
    payload: &'a [u8],
}
fn parse_rtp(bytes: &[u8], payload_type: u8) -> Result<Rtp<'_>> {
    ensure!(
        bytes.len() >= 12 && bytes[0] >> 6 == 2 && bytes[1] & 127 == payload_type,
        "RTP 版本、payload 类型或包头无效"
    );
    let mut offset = 12 + usize::from(bytes[0] & 15) * 4;
    ensure!(offset <= bytes.len(), "RTP CSRC 列表截断");
    if bytes[0] & 0x10 != 0 {
        ensure!(offset + 4 <= bytes.len(), "RTP extension 截断");
        let words = usize::from(u16::from_be_bytes([bytes[offset + 2], bytes[offset + 3]]));
        offset += 4 + words * 4;
        ensure!(offset <= bytes.len(), "RTP extension 长度无效");
    }
    let mut end = bytes.len();
    if bytes[0] & 0x20 != 0 {
        let padding = usize::from(*bytes.last().expect("RTP header exists"));
        ensure!(padding != 0 && padding <= end - offset, "RTP padding 无效");
        end -= padding;
    }
    ensure!(offset < end, "RTP payload 为空");
    Ok(Rtp {
        sequence: u16::from_be_bytes([bytes[2], bytes[3]]),
        timestamp: read_u32(&bytes[4..8]),
        ssrc: read_u32(&bytes[8..12]),
        marker: bytes[1] & 0x80 != 0,
        payload: &bytes[offset..end],
    })
}
fn read_u32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes(bytes[..4].try_into().expect("validated four-byte field"))
}

impl Track {
    fn rtp(&mut self, bytes: &[u8]) -> Result<Vec<Encoded>> {
        ensure!(!self.ended, "RTP 在 RTCP BYE 后继续发送");
        let rtp = parse_rtp(bytes, self.payload)?;
        if let Some(ssrc) = self.ssrc {
            ensure!(ssrc == rtp.ssrc, "RTSP 不支持流中途更换 SSRC");
        } else {
            self.ssrc = Some(rtp.ssrc);
        }
        if let Some(last) = self.last_sequence {
            let delta = rtp.sequence.wrapping_sub(last);
            if delta == 0 {
                return Ok(Vec::new());
            }
            ensure!(delta < 0x8000, "RTSP 不支持 RTP 包倒序");
            if delta != 1
                && let Codec::H264(codec) = &mut self.codec
            {
                codec.lost();
            }
        }
        self.last_sequence = Some(rtp.sequence);
        match &mut self.codec {
            Codec::H264(codec) => Ok(codec
                .packet(rtp.timestamp, rtp.marker, rtp.payload)?
                .into_iter()
                .collect()),
            Codec::Aac(codec) => codec.packet(rtp.timestamp, rtp.marker, rtp.payload),
        }
    }

    fn rtcp(&mut self, bytes: &[u8]) -> Result<()> {
        let mut offset = 0;
        let mut packets = 0;
        while offset < bytes.len() {
            ensure!(
                offset + 4 <= bytes.len() && packets < 64,
                "RTCP compound 截断或过多"
            );
            let header = &bytes[offset..offset + 4];
            ensure!(header[0] >> 6 == 2, "RTCP 版本无效");
            let count = usize::from(header[0] & 31);
            let length = (usize::from(u16::from_be_bytes([header[2], header[3]])) + 1) * 4;
            ensure!(
                length >= 4 && length <= bytes.len() - offset,
                "RTCP 长度无效"
            );
            let mut end = offset + length;
            if header[0] & 0x20 != 0 {
                let padding = usize::from(bytes[end - 1]);
                ensure!(
                    end == bytes.len() && padding != 0 && padding <= length - 4,
                    "RTCP padding 无效"
                );
                end -= padding;
            }
            let packet = &bytes[offset..end];
            match header[1] {
                200 => {
                    ensure!(
                        packet.len() == 28 + count * 24,
                        "RTCP Sender Report 长度无效"
                    );
                    let ssrc = read_u32(&packet[4..8]);
                    if let Some(expected) = self.ssrc {
                        ensure!(expected == ssrc, "RTCP Sender Report SSRC 不匹配");
                    } else {
                        self.ssrc = Some(ssrc);
                    }
                    let ntp = (u64::from(read_u32(&packet[8..12])) << 32)
                        | u64::from(read_u32(&packet[12..16]));
                    self.clock.sender(ntp, read_u32(&packet[16..20]))?;
                }
                201 => ensure!(
                    packet.len() == 8 + count * 24,
                    "RTCP Receiver Report 长度无效"
                ),
                202 => validate_sdes(packet, count)?,
                203 => {
                    ensure!(
                        count != 0 && packet.len() >= 4 + count * 4,
                        "RTCP BYE 长度无效"
                    );
                    let base = 4 + count * 4;
                    if packet.len() > base {
                        let reason = usize::from(packet[base]);
                        ensure!(
                            base + 1 + reason <= packet.len()
                                && packet.len() - (base + 1 + reason) <= 3,
                            "RTCP BYE reason 无效"
                        );
                    }
                    if self.ssrc.is_some_and(|ssrc| {
                        packet[4..base]
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .any(|bytes| read_u32(bytes) == ssrc)
                    }) {
                        self.ended = true;
                    }
                }
                204..=206 => ensure!(packet.len() >= 12, "RTCP APP/feedback 长度无效"),
                207 => ensure!(packet.len() >= 8, "RTCP XR 长度无效"),
                _ => bail!("RTCP packet 类型尚未支持"),
            }
            offset += length;
            packets += 1;
        }
        ensure!(packets != 0, "RTCP compound 为空");
        Ok(())
    }
}
fn validate_sdes(packet: &[u8], count: usize) -> Result<()> {
    let mut offset = 4;
    for _ in 0..count {
        ensure!(offset + 4 <= packet.len(), "RTCP SDES SSRC 截断");
        offset += 4;
        loop {
            let kind = *packet
                .get(offset)
                .ok_or_else(|| anyhow::anyhow!("RTCP SDES 缺少结束符"))?;
            offset += 1;
            if kind == 0 {
                while offset % 4 != 0 {
                    ensure!(packet.get(offset) == Some(&0), "RTCP SDES padding 无效");
                    offset += 1;
                }
                break;
            }
            let length = usize::from(
                *packet
                    .get(offset)
                    .ok_or_else(|| anyhow::anyhow!("RTCP SDES item 截断"))?,
            );
            offset += 1;
            ensure!(length <= packet.len() - offset, "RTCP SDES item 长度无效");
            offset += length;
        }
    }
    ensure!(offset == packet.len(), "RTCP SDES 尾部无效");
    Ok(())
}

struct SocketGuard {
    control: Arc<std::net::TcpStream>,
    monitor: Option<JoinHandle<()>>,
}
impl SocketGuard {
    fn bind(socket: TcpStream) -> Result<(Wire, Self)> {
        let socket = socket
            .into_std()
            .map_err(|_| anyhow::anyhow!("RTSP socket 接管失败"))?;
        let control = socket
            .try_clone()
            .map_err(|_| anyhow::anyhow!("RTSP socket 关闭守卫创建失败"))?;
        let socket =
            TcpStream::from_std(socket).map_err(|_| anyhow::anyhow!("RTSP socket 接管失败"))?;
        Ok((
            Wire {
                socket,
                buffer: Vec::new(),
            },
            Self {
                control: Arc::new(control),
                monitor: None,
            },
        ))
    }

    fn watch(&mut self, cancel: CancellationToken) {
        let socket = Arc::clone(&self.control);
        self.monitor = Some(tokio::spawn(async move {
            cancel.cancelled().await;
            let _ = socket.shutdown(Shutdown::Both);
        }));
    }
}
impl Drop for SocketGuard {
    fn drop(&mut self) {
        // shutdown affects every handle immediately, including an unpolled Body.
        let _ = self.control.shutdown(Shutdown::Both);
        if let Some(monitor) = self.monitor.take() {
            monitor.abort();
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ClockMode {
    RtpInfo,
    SenderReports,
}
struct Session {
    wire: Wire,
    guard: SocketGuard,
    address: Address,
    aggregate: Url,
    tracks: Vec<Track>,
    cseq: u32,
    id: Option<String>,
    auth: Option<Auth>,
    pending: VecDeque<(u8, Vec<u8>)>,
    pending_bytes: usize,
    frames: Vec<Frame>,
    frame_bytes: usize,
    mode: ClockMode,
    epoch: Option<i128>,
    header_sent: bool,
    last_timestamp: Option<u32>,
    keepalive_period: Duration,
    next_keepalive: Instant,
    get_parameter: bool,
    next_report: Instant,
    receiver_ssrc: u32,
    timing: Timing,
    cancel: CancellationToken,
}

fn session_header(value: &str) -> Result<(&str, Option<u64>)> {
    let mut fields = value.split(';');
    let id = fields.next().unwrap_or_default().trim();
    ensure!(
        !id.is_empty()
            && id.len() <= 256
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"$-_.+".contains(&byte)),
        "RTSP Session 标识无效"
    );
    let mut timeout = None;
    let mut count = 0;
    for field in fields {
        count += 1;
        ensure!(count <= 8, "RTSP Session 参数过多");
        let (name, value) = field
            .trim()
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("RTSP Session 参数无效"))?;
        if name.eq_ignore_ascii_case("timeout") {
            ensure!(timeout.is_none(), "RTSP Session 重复 timeout");
            let seconds = decimal(value.trim(), 86_400)?;
            ensure!(seconds != 0, "RTSP Session timeout 无效");
            timeout = Some(seconds);
        } else {
            bail!("RTSP Session 扩展参数尚未支持");
        }
    }
    Ok((id, timeout))
}

fn setup_transport(value: &str, rtp: u8, rtcp: u8) -> Result<Option<u32>> {
    ensure!(!value.contains(','), "RTSP SETUP 返回多个 Transport");
    let mut fields = value.split(';');
    ensure!(
        fields
            .next()
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("RTP/AVP/TCP")),
        "RTSP 仅支持 RTP/AVP/TCP interleaved"
    );
    let mut seen = Vec::new();
    let mut unicast = false;
    let mut interleaved = false;
    let mut ssrc = None;
    for field in fields {
        ensure!(seen.len() < 16, "RTSP Transport 参数过多");
        let (name, value) = field
            .trim()
            .split_once('=')
            .map(|(a, b)| (a, Some(b)))
            .unwrap_or((field.trim(), None));
        let name = name.to_ascii_lowercase();
        ensure!(!seen.contains(&name), "RTSP Transport 重复参数");
        seen.push(name.clone());
        match name.as_str() {
            "unicast" => {
                ensure!(value.is_none(), "RTSP unicast 参数无效");
                unicast = true;
            }
            "multicast" | "port" | "client_port" | "server_port" | "destination" => {
                bail!("RTSP 拒绝 UDP 或多播 Transport")
            }
            "interleaved" => {
                let (first, second) = value
                    .and_then(|value| value.split_once('-'))
                    .ok_or_else(|| anyhow::anyhow!("RTSP interleaved 参数无效"))?;
                ensure!(
                    decimal(first, 255)? as u8 == rtp && decimal(second, 255)? as u8 == rtcp,
                    "RTSP interleaved channel 不匹配"
                );
                interleaved = true;
            }
            "ssrc" => {
                let value = value.ok_or_else(|| anyhow::anyhow!("RTSP Transport SSRC 无效"))?;
                ensure!(
                    !value.is_empty()
                        && value.len() <= 8
                        && value.bytes().all(|byte| hex(byte).is_some()),
                    "RTSP Transport SSRC 无效"
                );
                ssrc = Some(
                    u32::from_str_radix(value, 16)
                        .map_err(|_| anyhow::anyhow!("RTSP Transport SSRC 无效"))?,
                );
            }
            "mode" => ensure!(
                value.is_some_and(|value| value.trim_matches('"').eq_ignore_ascii_case("PLAY")),
                "RTSP Transport mode 不是 PLAY"
            ),
            "source" => ensure!(
                value.is_some_and(|value| !value.is_empty()),
                "RTSP Transport source 无效"
            ),
            _ => bail!("RTSP Transport 扩展尚未支持"),
        }
    }
    ensure!(
        unicast && interleaved,
        "RTSP SETUP 未确认 unicast/interleaved"
    );
    Ok(ssrc)
}

impl Session {
    async fn connect(address: Address, cancel: CancellationToken, timing: Timing) -> Result<Self> {
        let socket = TcpStream::connect((address.host.as_str(), address.port))
            .await
            .map_err(|_| anyhow::anyhow!("RTSP TCP 连接失败"))?;
        socket
            .set_nodelay(true)
            .map_err(|_| anyhow::anyhow!("RTSP socket 配置失败"))?;
        let (wire, guard) = SocketGuard::bind(socket)?;
        let aggregate = address.url.clone();
        let now = Instant::now();
        let mut random = [0_u8; 4];
        rand::thread_rng().fill_bytes(&mut random);
        Ok(Self {
            wire,
            guard,
            address,
            aggregate,
            tracks: Vec::new(),
            cseq: 0,
            id: None,
            auth: None,
            pending: VecDeque::new(),
            pending_bytes: 0,
            frames: Vec::new(),
            frame_bytes: 0,
            mode: ClockMode::SenderReports,
            epoch: None,
            header_sent: false,
            last_timestamp: None,
            keepalive_period: timing.keepalive_max,
            next_keepalive: now + timing.keepalive_max,
            get_parameter: true,
            next_report: now + timing.report,
            receiver_ssrc: u32::from_be_bytes(random),
            timing,
            cancel,
        })
    }

    fn queue(&mut self, channel: u8, packet: Vec<u8>) -> Result<()> {
        ensure!(
            self.pending.len() < MAX_QUEUED_PACKETS
                && self.pending_bytes + packet.len() <= MAX_STARTUP,
            "RTSP 控制事务中的媒体缓存超过限额"
        );
        self.pending_bytes += packet.len();
        self.pending.push_back((channel, packet));
        Ok(())
    }

    async fn server_request(&mut self, request: ServerRequest) -> Result<()> {
        if let Some(value) = request.headers.get("session") {
            let (id, _) = session_header(value)?;
            ensure!(
                self.id.as_deref() == Some(id),
                "RTSP 服务端请求 Session 不匹配"
            );
        }
        let status = if matches!(request.method.as_str(), "OPTIONS" | "GET_PARAMETER") {
            "200 OK"
        } else {
            "501 Not Implemented"
        };
        let mut response = format!("RTSP/1.0 {status}\r\nCSeq: {}\r\n", request.cseq);
        if let Some(id) = &self.id {
            response.push_str(&format!("Session: {id}\r\n"));
        }
        response.push_str("Content-Length: 0\r\n\r\n");
        self.wire.write(response.as_bytes()).await
    }

    async fn request(&mut self, method: &str, url: &Url, additional: &str) -> Result<Response> {
        for attempt in 0..2 {
            self.cseq = self
                .cseq
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("RTSP CSeq 耗尽"))?;
            let expected = self.cseq;
            let mut request = format!(
                "{method} {} RTSP/1.0\r\nCSeq: {expected}\r\nUser-Agent: CrayonRust\r\n",
                url.as_str()
            );
            if let Some(id) = &self.id {
                request.push_str(&format!("Session: {id}\r\n"));
            }
            if let (Some(auth), Some(credentials)) = (&mut self.auth, &self.address.credentials) {
                let value = auth.authorization(credentials, method, url.as_str())?;
                request.push_str(&format!("Authorization: {value}\r\n"));
            }
            request.push_str(additional);
            request.push_str("Content-Length: 0\r\n\r\n");
            ensure!(request.len() <= MAX_HEADER + MAX_URL, "RTSP 请求超过限额");
            self.wire.write(request.as_bytes()).await?;
            let mut response = None;
            for _ in 0..MAX_CONTROL_RUN {
                match self.wire.next().await? {
                    Event::Packet(channel, bytes) => self.queue(channel, bytes)?,
                    Event::Request(request) => self.server_request(request).await?,
                    Event::Response(received) => {
                        ensure!(received.cseq == expected, "RTSP 响应 CSeq 不匹配");
                        if let Some(value) = received.headers.get("session") {
                            let (id, _) = session_header(value)?;
                            if let Some(expected) = &self.id {
                                ensure!(id == expected, "RTSP 响应 Session 不匹配");
                            }
                        }
                        ensure!(
                            !received
                                .headers
                                .get("connection")
                                .is_some_and(|value| value.eq_ignore_ascii_case("close")),
                            "RTSP 服务端要求关闭连接"
                        );
                        if received.status < 200 {
                            continue;
                        }
                        response = Some(received);
                        break;
                    }
                }
            }
            let response = response.ok_or_else(|| anyhow::anyhow!("RTSP 控制消息过多"))?;
            if response.status != 401 {
                return Ok(response);
            }
            ensure!(
                attempt == 0 && self.address.credentials.is_some(),
                "RTSP 认证失败或缺少凭据"
            );
            let auth = Auth::challenge(response.headers.required("www-authenticate")?)?;
            ensure!(
                !(matches!(self.auth, Some(Auth::Digest { .. })) && matches!(auth, Auth::Basic)),
                "RTSP 拒绝认证降级"
            );
            self.auth = Some(auth);
        }
        bail!("RTSP 认证失败")
    }

    async fn start(&mut self) -> Result<()> {
        let url = self.address.url.clone();
        let description = self
            .request("DESCRIBE", &url, "Accept: application/sdp\r\n")
            .await?;
        ensure!(description.status == 200, "RTSP DESCRIBE 未成功");
        ensure!(
            description
                .headers
                .required("content-type")?
                .split(';')
                .next()
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/sdp")),
            "RTSP DESCRIBE 未返回 SDP"
        );
        let base = if let Some(value) = description.headers.get("content-base") {
            self.address.resolve(&url, value)?
        } else if let Some(value) = description.headers.get("content-location") {
            self.address.resolve(&url, value)?
        } else {
            url
        };
        let description = parse_sdp(&self.address, &base, &description.body)?;
        self.aggregate = description.aggregate;
        self.tracks = description.tracks;
        for index in 0..self.tracks.len() {
            let track = &self.tracks[index];
            let (rtp, rtcp, url) = (track.rtp_channel, track.rtcp_channel, track.url.clone());
            let response = self
                .request(
                    "SETUP",
                    &url,
                    &format!("Transport: RTP/AVP/TCP;unicast;interleaved={rtp}-{rtcp}\r\n"),
                )
                .await?;
            ensure!(response.status == 200, "RTSP SETUP 未成功");
            let (id, seconds) = session_header(response.headers.required("session")?)?;
            if let Some(expected) = &self.id {
                ensure!(expected == id, "RTSP SETUP Session 不匹配");
            } else {
                self.id = Some(id.to_owned());
            }
            let period = Duration::from_secs(seconds.unwrap_or(60)) / 2;
            self.keepalive_period = self.keepalive_period.min(period);
            self.tracks[index].ssrc =
                setup_transport(response.headers.required("transport")?, rtp, rtcp)?;
        }
        let aggregate = self.aggregate.clone();
        let response = self.request("PLAY", &aggregate, "").await?;
        ensure!(response.status == 200, "RTSP PLAY 未成功");
        self.rtp_info(response.headers.get("rtp-info"))?;
        let now = Instant::now();
        self.next_keepalive = now + self.keepalive_period;
        self.next_report = now + self.timing.report;
        Ok(())
    }

    fn rtp_info(&mut self, value: Option<&str>) -> Result<()> {
        let Some(value) = value else {
            return Ok(());
        };
        let mut entries: Vec<(usize, Option<u32>, Option<u16>)> = Vec::new();
        for entry in value.split(',') {
            ensure!(entries.len() < self.tracks.len(), "RTSP RTP-Info 轨道过多");
            let fields = parameters(entry)?;
            let url = self.address.resolve(
                &self.aggregate,
                fields
                    .get("url")
                    .ok_or_else(|| anyhow::anyhow!("RTSP RTP-Info 缺少 URL"))?,
            )?;
            let index = self
                .tracks
                .iter()
                .position(|track| track.url == url)
                .ok_or_else(|| anyhow::anyhow!("RTSP RTP-Info 引用了未知轨道"))?;
            ensure!(
                !entries.iter().any(|(previous, _, _)| *previous == index),
                "RTSP RTP-Info 重复轨道"
            );
            let raw = fields
                .get("rtptime")
                .map(|value| decimal(value, u32::MAX as u64).map(|value| value as u32))
                .transpose()?;
            let sequence = fields
                .get("seq")
                .map(|value| decimal(value, u16::MAX as u64).map(|value| value as u16))
                .transpose()?;
            entries.push((index, raw, sequence));
        }
        if entries.len() == self.tracks.len() && entries.iter().all(|(_, raw, _)| raw.is_some()) {
            self.mode = ClockMode::RtpInfo;
            for (index, raw, sequence) in entries {
                self.tracks[index]
                    .clock
                    .origin(raw.expect("complete RTP-Info"));
                self.tracks[index].last_sequence =
                    sequence.map(|sequence| sequence.wrapping_sub(1));
            }
        }
        Ok(())
    }

    async fn service_due(&mut self) -> Result<()> {
        let now = Instant::now();
        if now >= self.next_keepalive {
            let aggregate = self.aggregate.clone();
            let method = if self.get_parameter {
                "GET_PARAMETER"
            } else {
                "OPTIONS"
            };
            let mut response = self.request(method, &aggregate, "").await?;
            if self.get_parameter && matches!(response.status, 405 | 451 | 501) {
                self.get_parameter = false;
                response = self.request("OPTIONS", &aggregate, "").await?;
            }
            ensure!(response.status == 200, "RTSP keepalive 失败");
            self.next_keepalive = Instant::now() + self.keepalive_period;
        }
        if now >= self.next_report {
            // An empty RR plus SDES is a valid compound report; it makes no
            // fabricated loss/jitter claims about the TCP transport.
            let mut report = vec![0x80, 201, 0, 1];
            report.extend_from_slice(&self.receiver_ssrc.to_be_bytes());
            let mut sdes = vec![0x81, 202, 0, 0];
            sdes.extend_from_slice(&self.receiver_ssrc.to_be_bytes());
            sdes.extend_from_slice(&[1, 11]);
            sdes.extend_from_slice(b"crayon-rust");
            sdes.push(0);
            while !sdes.len().is_multiple_of(4) {
                sdes.push(0);
            }
            let words = (sdes.len() / 4 - 1) as u16;
            sdes[2..4].copy_from_slice(&words.to_be_bytes());
            report.extend_from_slice(&sdes);
            for track in &self.tracks {
                if !track.ended {
                    self.wire.interleaved(track.rtcp_channel, &report).await?;
                }
            }
            self.next_report = Instant::now() + self.timing.report;
        }
        Ok(())
    }

    fn packet(&mut self, channel: u8, bytes: &[u8]) -> Result<()> {
        let index = self
            .tracks
            .iter()
            .position(|track| track.rtp_channel == channel || track.rtcp_channel == channel)
            .ok_or_else(|| anyhow::anyhow!("RTSP 收到未协商的 interleaved channel"))?;
        if self.tracks[index].rtcp_channel == channel {
            return self.tracks[index].rtcp(bytes);
        }
        let encoded = self.tracks[index].rtp(bytes)?;
        for frame in encoded {
            let ticks = self.tracks[index].clock.extend(frame.timestamp)?;
            let size = frame.payload.len() + frame.config.as_ref().map_or(0, Vec::len);
            ensure!(
                self.frames.len() < MAX_FRAMES && self.frame_bytes + size <= MAX_STARTUP,
                "RTSP 同步或交织媒体缓存超过限额"
            );
            self.frame_bytes += size;
            self.frames.push(Frame {
                track: index,
                ticks,
                payload: frame.payload,
                config: frame.config,
            });
        }
        Ok(())
    }

    fn ready(&mut self) -> Result<Option<Bytes>> {
        if self.frames.is_empty()
            || self.tracks.iter().enumerate().any(|(index, track)| {
                !track.ended && !self.frames.iter().any(|frame| frame.track == index)
            })
        {
            return Ok(None);
        }
        if self.mode == ClockMode::SenderReports {
            if self.tracks.iter().any(|track| {
                !track.ended
                    && track
                        .clock
                        .sender
                        .as_ref()
                        .is_none_or(|sender| sender.ticks.is_none())
            }) {
                return Ok(None);
            }
            if self.epoch.is_none() {
                let times = self
                    .frames
                    .iter()
                    .map(|frame| self.tracks[frame.track].clock.absolute(frame.ticks))
                    .collect::<Result<Vec<_>>>()?;
                let earliest = *times.iter().min().expect("queued media exists");
                let latest = *times.iter().max().expect("queued media exists");
                ensure!(
                    latest - earliest <= 60 * NTP_SCALE,
                    "RTCP 各轨公共时钟偏差超过限额"
                );
                self.epoch = Some(earliest);
            }
        }
        let mut earliest = None;
        for (index, frame) in self.frames.iter().enumerate() {
            let track = &self.tracks[frame.track];
            let millis = match self.mode {
                ClockMode::RtpInfo => i128::from(frame.ticks) * 1000 / i128::from(track.clock.rate),
                ClockMode::SenderReports => {
                    let delta = track.clock.absolute(frame.ticks)?
                        - self.epoch.expect("synchronized epoch");
                    ensure!(delta >= 0, "RTSP 媒体早于公共 NTP 原点");
                    (delta * 1000 + NTP_SCALE / 2) / NTP_SCALE
                }
            };
            ensure!(
                (0..=i128::from(u32::MAX)).contains(&millis),
                "FLV 时间戳越界或媒体早于公共原点"
            );
            let millis = millis as u32;
            if earliest.is_none_or(|(_, previous)| millis < previous) {
                earliest = Some((index, millis));
            }
        }
        let (index, timestamp) = earliest.expect("queued media exists");
        ensure!(
            self.last_timestamp.is_none_or(|last| timestamp >= last),
            "RTSP 交织时间戳倒退"
        );
        let frame = self.frames.remove(index);
        self.frame_bytes -= frame.payload.len() + frame.config.as_ref().map_or(0, Vec::len);
        let kind = self.tracks[frame.track].kind;
        let mut output = Vec::new();
        if !self.header_sent {
            let flags = u8::from(self.tracks.iter().any(|track| track.kind == Kind::Video))
                | (u8::from(self.tracks.iter().any(|track| track.kind == Kind::Audio)) << 2);
            output.extend_from_slice(&[b'F', b'L', b'V', 1, flags, 0, 0, 0, 9, 0, 0, 0, 0]);
            self.header_sent = true;
        }
        if let Some(config) = frame.config {
            let mut payload = match kind {
                Kind::Video => vec![0x17, 0, 0, 0, 0],
                Kind::Audio => vec![0xaf, 0],
            };
            payload.extend_from_slice(&config);
            flv_tag(&mut output, kind, timestamp, &payload)?;
        }
        flv_tag(&mut output, kind, timestamp, &frame.payload)?;
        self.last_timestamp = Some(timestamp);
        Ok(Some(Bytes::from(output)))
    }

    async fn next_chunk(&mut self) -> Result<Option<Bytes>> {
        for _ in 0..MAX_CONTROL_RUN {
            if let Some(bytes) = self.ready()? {
                return Ok(Some(bytes));
            }
            if self.tracks.iter().all(|track| track.ended) {
                return Ok(None);
            }
            self.service_due().await?;
            let event = if let Some((channel, bytes)) = self.pending.pop_front() {
                self.pending_bytes -= bytes.len();
                Event::Packet(channel, bytes)
            } else {
                let deadline = self.next_keepalive.min(self.next_report);
                tokio::select! {
                    biased;
                    _ = self.cancel.cancelled() => bail!("RTSP 已取消"),
                    event = self.wire.next() => event?,
                    _ = sleep_until(deadline) => continue,
                }
            };
            match event {
                Event::Packet(channel, bytes) => self.packet(channel, &bytes)?,
                Event::Request(request) => self.server_request(request).await?,
                Event::Response(_) => bail!("RTSP 收到未请求的控制响应"),
            }
        }
        bail!("RTSP 在首个可输出媒体前发送过多控制或空媒体包")
    }
}

fn flv_tag(output: &mut Vec<u8>, kind: Kind, timestamp: u32, payload: &[u8]) -> Result<()> {
    ensure!(
        !payload.is_empty() && payload.len() <= 0xff_ffff,
        "FLV 标签大小无效"
    );
    let length = (payload.len() as u32).to_be_bytes();
    let stamp = timestamp.to_be_bytes();
    output.push(match kind {
        Kind::Video => 9,
        Kind::Audio => 8,
    });
    output.extend_from_slice(&length[1..]);
    output.extend_from_slice(&[stamp[1], stamp[2], stamp[3], stamp[0], 0, 0, 0]);
    output.extend_from_slice(payload);
    output.extend_from_slice(&(11 + payload.len() as u32).to_be_bytes());
    Ok(())
}

pub(crate) async fn open(address: &str, cancel: CancellationToken) -> Result<Body> {
    open_with_timing(address, cancel, Timing::default()).await
}
async fn open_with_timing(
    address: &str,
    cancel: CancellationToken,
    timing: Timing,
) -> Result<Body> {
    let address = Address::parse(address)?;
    let operation = async {
        let mut session = Session::connect(address, cancel.clone(), timing).await?;
        session.start().await?;
        let initial = session
            .next_chunk()
            .await?
            .ok_or_else(|| anyhow::anyhow!("RTSP 在首个编码媒体帧前结束"))?;
        ensure!(!cancel.is_cancelled(), "RTSP 已取消");
        session.guard.watch(cancel.clone());
        let body = stream::try_unfold(
            (session, Some(initial)),
            |(mut session, mut initial)| async move {
                if session.cancel.is_cancelled() {
                    return Err(std::io::Error::other("RTSP 已取消"));
                }
                if let Some(initial) = initial.take() {
                    return Ok::<_, std::io::Error>(Some((initial, (session, None))));
                }
                let cancel = session.cancel.clone();
                let idle = session.timing.idle;
                let result = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => Err(anyhow::anyhow!("RTSP 已取消")),
                    result = timeout(idle, session.next_chunk()) => result.map_err(|_| anyhow::anyhow!("RTSP 编码媒体读取超时")).and_then(|value| value),
                };
                match result.map_err(|error| std::io::Error::other(error.to_string()))? {
                    Some(bytes) => Ok(Some((bytes, (session, None)))),
                    None => Ok(None),
                }
            },
        );
        Ok(Body::from_stream(body))
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => bail!("RTSP 已取消"),
        result = timeout(timing.opening, operation) => result.map_err(|_| anyhow::anyhow!("RTSP 握手或首个编码媒体帧超时"))?,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use std::future::Future;
    use tokio::{net::TcpListener, sync::oneshot};

    const WAIT: Duration = Duration::from_secs(3);
    const SPS: &[u8] = &[0x67, 0x42, 0, 0x1f, 0xe5, 0x88, 0x68];
    const PPS: &[u8] = &[0x68, 0xce, 6, 0xe2];
    const IDR: &[u8] = &[0x65, 0x88, 0x84];

    fn timing() -> Timing {
        Timing {
            opening: WAIT,
            idle: Duration::from_millis(250),
            keepalive_max: Duration::from_secs(60),
            report: Duration::from_secs(60),
        }
    }

    struct Mock {
        url: String,
        task: Option<JoinHandle<Result<()>>>,
    }
    impl Mock {
        async fn finish(&mut self) {
            let mut task = self.task.take().expect("mock task");
            match timeout(WAIT, &mut task).await {
                Ok(result) => result
                    .expect("mock task did not panic")
                    .expect("mock wire contract"),
                Err(_) => {
                    task.abort();
                    let _ = task.await;
                    panic!("mock task did not finish");
                }
            }
        }
    }
    impl Drop for Mock {
        fn drop(&mut self) {
            if let Some(task) = self.task.take() {
                task.abort();
            }
        }
    }
    async fn mock<F, Fut>(run: F) -> Mock
    where
        F: FnOnce(Wire, String) -> Fut + Send + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("local listener");
        let url = format!(
            "rtsp://127.0.0.1:{}/live",
            listener.local_addr().expect("listener address").port()
        );
        let server_url = url.clone();
        let task = tokio::spawn(async move {
            let (socket, _) = timeout(WAIT, listener.accept())
                .await
                .map_err(|_| anyhow::anyhow!("mock accept timed out"))??;
            run(
                Wire {
                    socket,
                    buffer: Vec::new(),
                },
                server_url,
            )
            .await
        });
        Mock {
            url,
            task: Some(task),
        }
    }

    async fn request(wire: &mut Wire, method: &str, cseq: u32) -> Result<ServerRequest> {
        for _ in 0..16 {
            match timeout(WAIT, wire.next())
                .await
                .map_err(|_| anyhow::anyhow!("mock request timed out"))??
            {
                Event::Request(request) => {
                    ensure!(
                        request.method == method && request.cseq == cseq,
                        "mock method/CSeq mismatch"
                    );
                    return Ok(request);
                }
                Event::Packet(channel, bytes) => ensure!(
                    channel % 2 == 1 && bytes.len() >= 8 && bytes[1] == 201,
                    "mock expected RTCP receiver report"
                ),
                Event::Response(_) => bail!("mock received client response unexpectedly"),
            }
        }
        bail!("mock received too many packets")
    }
    async fn reply(
        wire: &mut Wire,
        request: &ServerRequest,
        status: &str,
        headers: &str,
        body: &[u8],
    ) -> Result<()> {
        let mut bytes = format!(
            "RTSP/1.0 {status}\r\nCSeq: {}\r\n{headers}Content-Length: {}\r\n\r\n",
            request.cseq,
            body.len()
        )
        .into_bytes();
        bytes.extend_from_slice(body);
        wire.write(&bytes).await
    }
    fn sdp(video: bool, audio: bool, parameters: bool) -> String {
        let mut result =
            "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=local contract\r\nt=0 0\r\na=control:*\r\n"
                .to_owned();
        if video {
            result.push_str("m=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=control:track1\r\na=fmtp:96 packetization-mode=1");
            if parameters {
                result.push_str(&format!(
                    ";sprop-parameter-sets={},{}",
                    STANDARD.encode(SPS),
                    STANDARD.encode(PPS)
                ));
            }
            result.push_str("\r\n");
        }
        if audio {
            result.push_str(&format!("m=audio 0 RTP/AVP 97\r\na=rtpmap:97 MPEG4-GENERIC/48000/2\r\na=control:track{}\r\na=fmtp:97 streamtype=5;mode=AAC-hbr;config=1190;sizeLength=13;indexLength=3;indexDeltaLength=3\r\n", if video { 2 } else { 1 }));
        }
        result
    }
    fn info(url: &str, video: bool, audio: bool) -> String {
        let mut entries = Vec::new();
        if video {
            entries.push(format!("url={url}/track1;seq=1;rtptime=90000"));
        }
        if audio {
            entries.push(format!(
                "url={url}/track{};seq=1;rtptime=48000",
                if video { 2 } else { 1 }
            ));
        }
        format!("RTP-Info: {}\r\n", entries.join(","))
    }
    async fn handshake(
        wire: &mut Wire,
        url: &str,
        description: &str,
        rtp_info: &str,
    ) -> Result<()> {
        let describe = request(wire, "DESCRIBE", 1).await?;
        ensure!(
            describe.headers.get("authorization").is_none(),
            "unsolicited authentication"
        );
        reply(
            wire,
            &describe,
            "200 OK",
            &format!("Content-Type: application/sdp\r\nContent-Base: {url}/\r\n"),
            description.as_bytes(),
        )
        .await?;
        let tracks = description
            .lines()
            .filter(|line| line.starts_with("m="))
            .count();
        for index in 0..tracks {
            let setup = request(wire, "SETUP", 2 + index as u32).await?;
            ensure!(
                setup.headers.get("transport")
                    == Some(
                        format!(
                            "RTP/AVP/TCP;unicast;interleaved={}-{}",
                            index * 2,
                            index * 2 + 1
                        )
                        .as_str()
                    ),
                "SETUP transport mismatch"
            );
            if index != 0 {
                ensure!(
                    setup.headers.get("session") == Some("local-session"),
                    "SETUP session missing"
                );
            }
            reply(wire, &setup, "200 OK", &format!("Session: local-session;timeout=60\r\nTransport: RTP/AVP/TCP;unicast;interleaved={}-{}\r\n", index * 2, index * 2 + 1), &[]).await?;
        }
        let play = request(wire, "PLAY", 2 + tracks as u32).await?;
        ensure!(
            play.headers.get("session") == Some("local-session"),
            "PLAY session missing"
        );
        reply(
            wire,
            &play,
            "200 OK",
            &format!("Session: local-session\r\n{rtp_info}"),
            &[],
        )
        .await
    }
    fn rtp(payload: u8, sequence: u16, timestamp: u32, marker: bool, bytes: &[u8]) -> Vec<u8> {
        let mut packet = vec![0x80, payload | if marker { 0x80 } else { 0 }];
        packet.extend_from_slice(&sequence.to_be_bytes());
        packet.extend_from_slice(&timestamp.to_be_bytes());
        packet.extend_from_slice(&1_u32.to_be_bytes());
        packet.extend_from_slice(bytes);
        packet
    }
    fn sr(timestamp: u32, seconds: u32) -> Vec<u8> {
        let mut bytes = vec![0x80, 200, 0, 6];
        for word in [1, seconds, 0, timestamp, 0, 0] {
            bytes.extend_from_slice(&word.to_be_bytes());
        }
        bytes
    }
    async fn closed(wire: &mut Wire) -> Result<()> {
        let mut received = 0;
        let mut bytes = [0_u8; 512];
        loop {
            match timeout(WAIT, wire.socket.read(&mut bytes))
                .await
                .map_err(|_| anyhow::anyhow!("mock EOF timed out"))?
            {
                Ok(0) => return Ok(()),
                Ok(count) => {
                    received += count;
                    ensure!(
                        received < MAX_HEADER,
                        "mock unexpected trailing client traffic"
                    );
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::ConnectionAborted
                            | std::io::ErrorKind::BrokenPipe
                    ) =>
                {
                    return Ok(());
                }
                Err(_) => bail!("mock socket read failed"),
            }
        }
    }
    fn tags(bytes: &[u8], header: bool) -> Vec<(u8, u32, Vec<u8>)> {
        let mut offset = if header {
            assert_eq!(&bytes[..3], b"FLV");
            assert_eq!(&bytes[5..13], &[0, 0, 0, 9, 0, 0, 0, 0]);
            13
        } else {
            0
        };
        let mut tags = Vec::new();
        while offset < bytes.len() {
            assert!(offset + 15 <= bytes.len());
            let kind = bytes[offset];
            let length = (usize::from(bytes[offset + 1]) << 16)
                | (usize::from(bytes[offset + 2]) << 8)
                | usize::from(bytes[offset + 3]);
            let stamp = u32::from_be_bytes([
                bytes[offset + 7],
                bytes[offset + 4],
                bytes[offset + 5],
                bytes[offset + 6],
            ]);
            assert_eq!(&bytes[offset + 8..offset + 11], &[0, 0, 0]);
            let end = offset + 11 + length;
            assert!(end + 4 <= bytes.len());
            assert_eq!(read_u32(&bytes[end..end + 4]), 11 + length as u32);
            tags.push((kind, stamp, bytes[offset + 11..end].to_vec()));
            offset = end + 4;
        }
        tags
    }

    #[test]
    fn rtsp_address_contract_rejects_ambiguous_userinfo_backslash_and_cross_origin() {
        for value in [
            "rtsps://localhost/live",
            "rtsp://@localhost/live",
            "rtsp://:pass@localhost/live",
            "rtsp://u@v@localhost/live",
            "rtsp://localhost\\evil/live",
            "rtsp://localhost/live\\key",
            "rtsp://u:%0d%0a@localhost/live",
            "rtsp://224.0.0.1/live",
        ] {
            assert!(validate(value).is_err(), "{value}");
        }
        let address = Address::parse("rtsp://user:p%40ss@localhost/live?key=private").unwrap();
        assert_eq!(address.credentials.as_ref().unwrap().password, "p@ss");
        assert!(address.url.username().is_empty() && address.url.password().is_none());
        assert!(!address.url.as_str().contains("user"));
        for value in [
            "rtsp://@localhost/live",
            "rtsp://user@localhost/live",
            "//other.invalid/track",
            "rtsp://localhost:555/track",
            "track\\1",
        ] {
            assert!(address.resolve(&address.url, value).is_err());
        }
    }

    #[test]
    fn rtsp_digest_md5_matches_rfc2617_and_rejects_duplicate_or_unsupported_parameters() {
        let mut auth = Auth::challenge("Digest realm=\"testrealm@host.com\", qop=\"auth,auth-int\", nonce=\"dcd98b7102dd2f0e8b11d0f600bfb0c093\", opaque=\"5ccc069c403ebaf9f0171e9517f40e41\"").unwrap();
        if let Auth::Digest { cnonce, .. } = &mut auth {
            *cnonce = "0a4f113b".to_owned();
        }
        let value = auth
            .authorization(
                &Credentials {
                    username: "Mufasa".to_owned(),
                    password: "Circle Of Life".to_owned(),
                },
                "GET",
                "/dir/index.html",
            )
            .unwrap();
        assert!(value.contains("response=\"6629fae49393a05397450978507c4ef1\""));
        assert!(value.contains("nc=00000001"));
        for value in [
            "Digest realm=\"x\",nonce=\"n\",nonce=\"m\"",
            "Digest realm=\"x\",nonce=\"n\",qop=\"auth-int\"",
            "Digest realm=\"x\",nonce=\"n\",algorithm=SHA-512",
            "Basic realm=\"unterminated",
        ] {
            assert!(Auth::challenge(value).is_err());
        }
    }

    #[tokio::test]
    async fn rtsp_wire_h264_stap_a_fu_a_becomes_avcc_and_real_flv_frame() {
        let mut server = mock(|mut wire, url| async move {
            handshake(
                &mut wire,
                &url,
                &sdp(true, false, false),
                &info(&url, true, false),
            )
            .await?;
            let mut stap = vec![0x78];
            for nal in [SPS, PPS] {
                stap.extend_from_slice(&(nal.len() as u16).to_be_bytes());
                stap.extend_from_slice(nal);
            }
            wire.interleaved(0, &rtp(96, 1, 90_000, false, &stap))
                .await?;
            wire.interleaved(0, &rtp(96, 2, 90_000, false, &[0x7c, 0x85, 0x88]))
                .await?;
            wire.interleaved(0, &rtp(96, 3, 90_000, true, &[0x7c, 0x45, 0x84]))
                .await?;
            closed(&mut wire).await
        })
        .await;
        let body = open_with_timing(&server.url, CancellationToken::new(), timing())
            .await
            .unwrap();
        let mut body = body.into_data_stream();
        let first = body.next().await.unwrap().unwrap();
        assert_eq!(first[4], 1);
        let tags = tags(&first, true);
        assert_eq!(tags.len(), 2);
        assert_eq!((tags[0].0, tags[0].1), (9, 0));
        assert_eq!(&tags[0].2[..6], &[0x17, 0, 0, 0, 0, 1]);
        assert_eq!(
            tags[1],
            (9, 0, vec![0x17, 1, 0, 0, 0, 0, 0, 0, 3, 0x65, 0x88, 0x84])
        );
        drop(body);
        server.finish().await;
    }

    #[tokio::test]
    async fn rtsp_wire_aac_multiple_au_headers_preserve_sample_timestamps() {
        let mut server = mock(|mut wire, url| async move {
            handshake(
                &mut wire,
                &url,
                &sdp(false, true, false),
                &info(&url, false, true),
            )
            .await?;
            wire.interleaved(
                0,
                &rtp(
                    97,
                    1,
                    48_000,
                    true,
                    &[0, 32, 0, 24, 0, 16, 11, 22, 33, 44, 55],
                ),
            )
            .await?;
            closed(&mut wire).await
        })
        .await;
        let body = open_with_timing(&server.url, CancellationToken::new(), timing())
            .await
            .unwrap();
        let mut body = body.into_data_stream();
        let first = body.next().await.unwrap().unwrap();
        assert_eq!(first[4], 4);
        let first_tags = tags(&first, true);
        assert_eq!(
            first_tags,
            vec![
                (8, 0, vec![0xaf, 0, 0x11, 0x90]),
                (8, 0, vec![0xaf, 1, 11, 22, 33])
            ]
        );
        let second = body.next().await.unwrap().unwrap();
        assert_eq!(tags(&second, false), vec![(8, 21, vec![0xaf, 1, 44, 55])]);
        drop(body);
        server.finish().await;
    }

    async fn synchronization_contract(sender_reports: bool) {
        let mut server = mock(move |mut wire, url| async move {
            let rtp_info = if sender_reports {
                String::new()
            } else {
                info(&url, true, true)
            };
            handshake(&mut wire, &url, &sdp(true, true, true), &rtp_info).await?;
            if sender_reports {
                wire.interleaved(1, &sr(90_000, 1000)).await?;
                wire.interleaved(3, &sr(48_000, 1000)).await?;
            }
            wire.interleaved(0, &rtp(96, 1, 99_000, true, IDR)).await?;
            wire.interleaved(2, &rtp(97, 1, 48_000, true, &[0, 16, 0, 16, 1, 2]))
                .await?;
            wire.interleaved(2, &rtp(97, 2, 57_600, true, &[0, 16, 0, 16, 3, 4]))
                .await?;
            closed(&mut wire).await
        })
        .await;
        let body = open_with_timing(&server.url, CancellationToken::new(), timing())
            .await
            .unwrap();
        let mut body = body.into_data_stream();
        let audio = body.next().await.unwrap().unwrap();
        assert_eq!(audio[4], 5);
        assert!(
            tags(&audio, true)
                .iter()
                .all(|(kind, stamp, _)| *kind == 8 && *stamp == 0)
        );
        let video = body.next().await.unwrap().unwrap();
        assert!(
            tags(&video, false)
                .iter()
                .all(|(kind, stamp, _)| *kind == 9 && *stamp == 100)
        );
        drop(body);
        server.finish().await;
    }
    #[tokio::test]
    async fn rtsp_rtp_info_keeps_av_offset_and_sorts_network_arrival() {
        synchronization_contract(false).await;
    }
    #[tokio::test]
    async fn rtsp_rtcp_sender_reports_supply_common_av_clock_without_rtp_info() {
        synchronization_contract(true).await;
    }

    #[tokio::test]
    async fn rtsp_successful_handshake_without_real_frame_times_out_and_closes_socket() {
        let mut server = mock(|mut wire, url| async move {
            handshake(
                &mut wire,
                &url,
                &sdp(true, false, true),
                &info(&url, true, false),
            )
            .await?;
            closed(&mut wire).await
        })
        .await;
        let mut short = timing();
        short.opening = Duration::from_millis(120);
        let result = open_with_timing(&server.url, CancellationToken::new(), short).await;
        assert!(matches!(result, Err(ref error) if error.to_string().contains("超时")));
        server.finish().await;
    }

    #[tokio::test]
    async fn rtsp_cancel_during_pending_open_closes_socket() {
        let (sent, received) = oneshot::channel();
        let mut server = mock(move |mut wire, _| async move {
            request(&mut wire, "DESCRIBE", 1).await?;
            let _ = sent.send(());
            closed(&mut wire).await
        })
        .await;
        let url = server.url.clone();
        let cancel = CancellationToken::new();
        let operation_cancel = cancel.clone();
        let operation =
            tokio::spawn(async move { open_with_timing(&url, operation_cancel, timing()).await });
        timeout(WAIT, received).await.unwrap().unwrap();
        cancel.cancel();
        assert!(
            matches!(operation.await.unwrap(), Err(ref error) if error.to_string().contains("取消"))
        );
        server.finish().await;
    }

    async fn playing_server() -> Mock {
        mock(|mut wire, url| async move {
            handshake(
                &mut wire,
                &url,
                &sdp(true, false, true),
                &info(&url, true, false),
            )
            .await?;
            wire.interleaved(0, &rtp(96, 1, 90_000, true, IDR)).await?;
            closed(&mut wire).await
        })
        .await
    }
    #[tokio::test]
    async fn rtsp_cancel_closes_successful_body_even_when_never_polled() {
        let mut server = playing_server().await;
        let cancel = CancellationToken::new();
        let body = open_with_timing(&server.url, cancel.clone(), timing())
            .await
            .unwrap();
        cancel.cancel();
        server.finish().await;
        drop(body);
    }
    #[tokio::test]
    async fn rtsp_body_drop_immediately_closes_socket_without_polling() {
        let mut server = playing_server().await;
        let body = open_with_timing(&server.url, CancellationToken::new(), timing())
            .await
            .unwrap();
        drop(body);
        server.finish().await;
    }
    #[tokio::test]
    async fn rtsp_socket_guard_drop_aborts_its_only_monitor_task() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (mut peer, _) = listener.accept().await.unwrap();
        let (wire, mut guard) = SocketGuard::bind(client).unwrap();
        guard.watch(CancellationToken::new());
        let monitor = guard.monitor.as_ref().unwrap().abort_handle();
        drop(guard);
        let mut byte = [0];
        assert_eq!(
            timeout(WAIT, peer.read(&mut byte)).await.unwrap().unwrap(),
            0
        );
        timeout(WAIT, async {
            while !monitor.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        drop(wire);
    }
    #[tokio::test]
    async fn rtsp_media_idle_timeout_releases_socket() {
        let mut server = playing_server().await;
        let body = open_with_timing(&server.url, CancellationToken::new(), timing())
            .await
            .unwrap();
        let mut body = body.into_data_stream();
        assert!(body.next().await.unwrap().is_ok());
        assert!(
            body.next()
                .await
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("超时")
        );
        server.finish().await;
    }

    #[tokio::test]
    async fn rtsp_keepalive_get_parameter_falls_back_to_session_options() {
        let mut server = mock(|mut wire, url| async move {
            handshake(
                &mut wire,
                &url,
                &sdp(true, false, true),
                &info(&url, true, false),
            )
            .await?;
            wire.interleaved(0, &rtp(96, 1, 90_000, true, IDR)).await?;
            let get = request(&mut wire, "GET_PARAMETER", 4).await?;
            ensure!(
                get.headers.get("session") == Some("local-session"),
                "keepalive Session missing"
            );
            reply(&mut wire, &get, "405 Method Not Allowed", "", &[]).await?;
            let options = request(&mut wire, "OPTIONS", 5).await?;
            ensure!(
                options.headers.get("session") == Some("local-session"),
                "OPTIONS Session missing"
            );
            reply(
                &mut wire,
                &options,
                "200 OK",
                "Session: local-session\r\n",
                &[],
            )
            .await?;
            wire.interleaved(0, &rtp(96, 2, 93_000, true, IDR)).await?;
            closed(&mut wire).await
        })
        .await;
        let mut settings = timing();
        settings.keepalive_max = Duration::from_millis(25);
        let body = open_with_timing(&server.url, CancellationToken::new(), settings)
            .await
            .unwrap();
        let mut body = body.into_data_stream();
        body.next().await.unwrap().unwrap();
        assert_eq!(
            tags(&body.next().await.unwrap().unwrap(), false)
                .last()
                .unwrap()
                .1,
            33
        );
        drop(body);
        server.finish().await;
    }

    #[tokio::test]
    async fn rtsp_rtcp_compound_receiver_report_is_sent_on_negotiated_channel() {
        let mut server = mock(|mut wire, url| async move {
            handshake(
                &mut wire,
                &url,
                &sdp(true, false, true),
                &info(&url, true, false),
            )
            .await?;
            wire.interleaved(0, &rtp(96, 1, 90_000, true, IDR)).await?;
            let event = timeout(WAIT, wire.next()).await??;
            let Event::Packet(channel, report) = event else {
                bail!("expected interleaved RTCP");
            };
            ensure!(
                channel == 1 && report.len() >= 16 && report[1] == 201 && report[9] == 202,
                "invalid RTCP compound receiver report"
            );
            validate_sdes(&report[8..], 1)?;
            wire.interleaved(0, &rtp(96, 2, 93_000, true, IDR)).await?;
            closed(&mut wire).await
        })
        .await;
        let mut settings = timing();
        settings.report = Duration::from_millis(25);
        let body = open_with_timing(&server.url, CancellationToken::new(), settings)
            .await
            .unwrap();
        let mut body = body.into_data_stream();
        body.next().await.unwrap().unwrap();
        assert!(body.next().await.unwrap().is_ok());
        drop(body);
        server.finish().await;
    }

    #[tokio::test]
    async fn rtsp_cseq_and_content_length_reject_ambiguous_wire_without_secret_errors() {
        for fields in [
            "CSeq: 999\r\nContent-Length: 0\r\n",
            "CSeq: 1\r\nContent-Length: 0\r\nContent-Length: 1\r\n",
            "CSeq: 1\r\nContent-Length: 99999999999999999999\r\n",
        ] {
            let mut server = mock(move |mut wire, _| async move {
                request(&mut wire, "DESCRIBE", 1).await?;
                wire.write(format!("RTSP/1.0 200 private-stream-key\r\n{fields}\r\n").as_bytes())
                    .await?;
                closed(&mut wire).await
            })
            .await;
            let raw = server
                .url
                .replacen("rtsp://", "rtsp://user:private-password@", 1)
                + "?key=private-stream-key";
            let result = open_with_timing(&raw, CancellationToken::new(), timing()).await;
            let Err(error) = result else {
                panic!("malformed response accepted");
            };
            let message = error.to_string();
            assert!(
                !message.contains("private-")
                    && !message.contains("rtsp://")
                    && !message.contains("user")
            );
            server.finish().await;
        }
    }

    #[tokio::test]
    async fn rtsp_session_mismatch_is_rejected_before_any_body_is_returned() {
        let mut server = mock(|mut wire, url| async move {
            let describe = request(&mut wire, "DESCRIBE", 1).await?;
            reply(
                &mut wire,
                &describe,
                "200 OK",
                &format!("Content-Type: application/sdp\r\nContent-Base: {url}/\r\n"),
                sdp(true, false, true).as_bytes(),
            )
            .await?;
            let setup = request(&mut wire, "SETUP", 2).await?;
            reply(
                &mut wire,
                &setup,
                "200 OK",
                "Session: local-session\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n",
                &[],
            )
            .await?;
            let play = request(&mut wire, "PLAY", 3).await?;
            reply(
                &mut wire,
                &play,
                "200 OK",
                "Session: other-session\r\n",
                &[],
            )
            .await?;
            closed(&mut wire).await
        })
        .await;
        let result = open_with_timing(&server.url, CancellationToken::new(), timing()).await;
        assert!(matches!(result, Err(ref error) if error.to_string().contains("Session")));
        server.finish().await;
    }

    #[tokio::test]
    async fn rtsp_basic_challenge_retries_and_never_places_credentials_in_request_uri() {
        let mut server = mock(|mut wire, url| async move {
            let first = request(&mut wire, "DESCRIBE", 1).await?;
            ensure!(
                !first.uri.contains('@')
                    && !first.uri.contains("user")
                    && !first.uri.contains("p%40ss"),
                "credentials leaked into RTSP URI"
            );
            ensure!(
                first.headers.get("authorization").is_none(),
                "credentials sent before challenge"
            );
            reply(
                &mut wire,
                &first,
                "401 Unauthorized",
                "WWW-Authenticate: Basic realm=\"local-camera\"\r\n",
                &[],
            )
            .await?;
            let expected = format!("Basic {}", STANDARD.encode("user:p@ss"));
            let describe = request(&mut wire, "DESCRIBE", 2).await?;
            ensure!(
                describe.headers.get("authorization") == Some(expected.as_str()),
                "Basic credentials mismatch"
            );
            reply(
                &mut wire,
                &describe,
                "200 OK",
                &format!("Content-Type: application/sdp\r\nContent-Base: {url}/\r\n"),
                sdp(true, false, true).as_bytes(),
            )
            .await?;
            let setup = request(&mut wire, "SETUP", 3).await?;
            ensure!(
                setup.headers.get("authorization") == Some(expected.as_str()),
                "SETUP authentication missing"
            );
            reply(
                &mut wire,
                &setup,
                "200 OK",
                "Session: local-session\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n",
                &[],
            )
            .await?;
            let play = request(&mut wire, "PLAY", 4).await?;
            ensure!(
                play.headers.get("authorization") == Some(expected.as_str()),
                "PLAY authentication missing"
            );
            reply(
                &mut wire,
                &play,
                "200 OK",
                &format!("Session: local-session\r\n{}", info(&url, true, false)),
                &[],
            )
            .await?;
            wire.interleaved(0, &rtp(96, 1, 90_000, true, IDR)).await?;
            closed(&mut wire).await
        })
        .await;
        let raw = server.url.replacen("rtsp://", "rtsp://user:p%40ss@", 1);
        let body = open_with_timing(&raw, CancellationToken::new(), timing())
            .await
            .unwrap();
        drop(body);
        server.finish().await;
    }

    #[test]
    fn rtsp_payload_validation_rejects_truncation_unsupported_codecs_and_b_frames() {
        let address = Address::parse("rtsp://localhost/live").unwrap();
        let base = Url::parse("rtsp://localhost/live/").unwrap();
        assert!(
            parse_sdp(
                &address,
                &base,
                sdp(true, false, true)
                    .replace("H264/90000", "H265/90000")
                    .as_bytes()
            )
            .is_err()
        );
        assert!(
            parse_sdp(
                &address,
                &base,
                sdp(true, false, true)
                    .replace("packetization-mode=1", "packetization-mode=2")
                    .as_bytes()
            )
            .is_err()
        );
        assert!(setup_transport("RTP/AVP;unicast;client_port=1-2", 0, 1).is_err());
        assert!(setup_transport("RTP/AVP/TCP;multicast;interleaved=0-1", 0, 1).is_err());
        assert!(parse_rtp(&[0; 11], 96).is_err());
        let mut bad_padding = rtp(96, 1, 0, true, &[1]);
        bad_padding[0] |= 0x20;
        bad_padding[12] = 255;
        assert!(parse_rtp(&bad_padding, 96).is_err());
        let format = parameters("packetization-mode=1").unwrap();
        let mut codec = H264::from_sdp(&format).unwrap();
        assert!(codec.packet(0, true, &[0x61, 0xa0]).is_err());
        assert!(
            H264::from_sdp(&format)
                .unwrap()
                .packet(0, true, &[0x78, 0, 10, 0x65])
                .is_err()
        );
        assert!(
            H264::from_sdp(&format)
                .unwrap()
                .packet(0, true, &[0x7c, 0x45, 1])
                .is_err()
        );
        let map = RtpMap {
            name: "MPEG4-GENERIC".to_owned(),
            rate: 48_000,
            channels: 2,
        };
        let mut aac = Aac::from_sdp(
            &parameters("mode=AAC-hbr;config=1190;sizeLength=13;indexLength=3;indexDeltaLength=3")
                .unwrap(),
            &map,
        )
        .unwrap();
        assert!(aac.packet(0, true, &[0, 16, 0, 80, 1]).is_err());
        assert!(aac.packet(0, false, &[0, 16, 0, 8, 1]).is_err());
        let mut clock = Clock::new(90_000);
        clock.origin(u32::MAX - 99);
        assert_eq!(clock.extend(100).unwrap(), 200);
        assert!(clock.extend(99).is_err());
    }
}
