// Wire format independently checked against libp2p ARM64 SHA-256
// e186f1a81531e21fd05157174afc66624fd530f27dcf4dcf3281ba1c379c10f8.
use super::*;

const HEADER: usize = 44;
const MAGIC: u32 = 0x4834_2316;
const MAX_PACKET: usize = 1024 * 1024;
const MAX_FIELDS: usize = 32;
const MAX_MIRRORS: usize = 128;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Mirror {
    pub url: Url,
    pub referer: Option<String>,
}

#[derive(Debug, PartialEq)]
pub(super) struct FileInfo {
    pub size: u64,
    pub mirrors: Vec<Mirror>,
    pub metadata: Option<p2p::FileMetadata>,
}

fn crc(body: &[u8]) -> u32 {
    let mut value = u32::MAX;
    let order = [8, 3, 2, 0, 1, 6, 4, 5, 9, 7];
    let samples = (0..(body.len() / 10).min(10)).map(|i| body[10 * i + order[i]]);
    for byte in samples.chain(body.iter().copied()) {
        value ^= u32::from(byte);
        for _ in 0..8 {
            value = if value & 1 == 0 {
                value >> 1
            } else {
                (value >> 1) ^ 0xedb8_8320
            };
        }
    }
    !value
}

fn transform(body: &mut [u8], checksum: u32) {
    let key = ((checksum % 331) + 1) as u8;
    for (index, byte) in body.iter_mut().enumerate() {
        *byte ^= key.wrapping_add(index as u8);
    }
}

fn packet(body: &[u8]) -> Result<Vec<u8>> {
    anyhow::ensure!(
        body.len() <= MAX_PACKET - HEADER,
        "Jianpian P2S 请求超过预算"
    );
    let checksum = crc(body);
    let mut out = vec![0; HEADER];
    out[..4].copy_from_slice(&MAGIC.to_le_bytes());
    out[8..12].copy_from_slice(&(body.len() as u32).to_be_bytes());
    out[12..16].copy_from_slice(&checksum.to_be_bytes());
    out.extend_from_slice(body);
    transform(&mut out[HEADER..], checksum);
    Ok(out)
}

fn query(key: &str) -> Result<Vec<u8>> {
    anyhow::ensure!(
        !key.is_empty() && key.len() <= MAX_FIELD && !key.chars().any(char::is_control),
        "Jianpian P2S 查询标识无效"
    );
    let mut body = vec![1, 0];
    body.extend_from_slice(&(key.len() as u32).to_le_bytes());
    body.extend_from_slice(key.as_bytes());
    body.extend_from_slice(&[0; 9]);
    packet(&body)
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }
    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let end = self
            .offset
            .checked_add(length)
            .context("Jianpian P2S 长度溢出")?;
        let bytes = self
            .bytes
            .get(self.offset..end)
            .context("Jianpian P2S 响应截断")?;
        self.offset = end;
        Ok(bytes)
    }
    fn be32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into()?))
    }
    fn finish(&self) -> Result<()> {
        anyhow::ensure!(
            self.offset == self.bytes.len(),
            "Jianpian P2S 存在多余字段数据"
        );
        Ok(())
    }
}

type Fields<'a> = BTreeMap<u8, (u8, &'a [u8])>;

fn fields(bytes: &[u8]) -> Result<Fields<'_>> {
    let mut cursor = Cursor::new(bytes);
    let count = cursor.be32()? as usize;
    anyhow::ensure!(count <= MAX_FIELDS, "Jianpian P2S 字段数量超过预算");
    let metadata = cursor.take(count * 7)?;
    let mut out = BTreeMap::new();
    for entry in metadata.as_chunks::<7>().0 {
        anyhow::ensure!(
            entry[0].is_ascii_alphanumeric() && entry[1] == b':',
            "Jianpian P2S 字段头无效"
        );
        let length = u32::from_be_bytes(entry[3..7].try_into()?) as usize;
        let value = cursor.take(length)?;
        anyhow::ensure!(
            out.insert(entry[0], (entry[2], value)).is_none(),
            "Jianpian P2S 包含重复字段"
        );
    }
    cursor.finish()?;
    Ok(out)
}

fn field<'a>(fields: &Fields<'a>, name: u8, kind: u8) -> Result<Option<&'a [u8]>> {
    let Some((actual, bytes)) = fields.get(&name) else {
        return Ok(None);
    };
    anyhow::ensure!(*actual == kind, "Jianpian P2S 字段类型无效");
    Ok(Some(bytes))
}

fn string(bytes: &[u8]) -> Result<&str> {
    let mut cursor = Cursor::new(bytes);
    let length = u32::from_le_bytes(cursor.take(4)?.try_into()?) as usize;
    anyhow::ensure!(length <= MAX_FIELD, "Jianpian P2S 字符串超过预算");
    let value =
        std::str::from_utf8(cursor.take(length)?).context("Jianpian P2S 字符串不是 UTF-8")?;
    cursor.finish()?;
    anyhow::ensure!(
        !value.chars().any(char::is_control),
        "Jianpian P2S 字符串含控制字符"
    );
    Ok(value)
}

fn mirrors(bytes: &[u8]) -> Result<Vec<Mirror>> {
    let mut cursor = Cursor::new(bytes);
    let count = cursor.be32()? as usize;
    anyhow::ensure!(count <= MAX_MIRRORS, "Jianpian P2S 镜像数量超过预算");
    let lengths = cursor.take(count * 4)?;
    let mut out = Vec::new();
    for length in lengths.as_chunks::<4>().0 {
        let length = u32::from_be_bytes(*length) as usize;
        let fields = fields(cursor.take(length)?)?;
        let Some(raw) = field(&fields, b'I', 2)? else {
            continue;
        };
        let raw = string(raw)?;
        if raw.trim() != raw || raw.contains('\\') {
            continue;
        }
        let Ok(url) = Url::parse(raw) else { continue };
        if validate_url(&url).is_err()
            || url.fragment().is_some()
            || url.host_str() == Some("crayon-inline.invalid")
        {
            continue;
        }
        let referer = field(&fields, b'R', 2)?
            .map(string)
            .transpose()?
            .filter(|s| !s.is_empty());
        if let Some(referer) = referer {
            anyhow::ensure!(
                referer.trim() == referer && !referer.contains('\\'),
                "Jianpian P2S Referer 无效"
            );
            let checked = Url::parse(referer).context("Jianpian P2S Referer 无效")?;
            validate_url(&checked)?;
            anyhow::ensure!(checked.fragment().is_none(), "Jianpian P2S Referer 无效");
        }
        out.push(Mirror {
            url,
            referer: referer.map(str::to_owned),
        });
    }
    cursor.finish()?;
    Ok(out)
}

fn binary(bytes: &[u8]) -> Result<&[u8]> {
    let mut cursor = Cursor::new(bytes);
    let length = u32::from_le_bytes(cursor.take(4)?.try_into()?) as usize;
    anyhow::ensure!(
        length <= MAX_PACKET - HEADER,
        "Jianpian P2S 二进制字段超过预算"
    );
    let value = cursor.take(length)?;
    cursor.finish()?;
    Ok(value)
}

fn metadata(fields: &Fields<'_>, size: u64) -> Result<Option<p2p::FileMetadata>> {
    let (Some(file_hash), Some(all_hash)) = (field(fields, b'F', 2)?, field(fields, b'H', 2)?)
    else {
        return Ok(None);
    };
    let file_hash = binary(file_hash)?
        .try_into()
        .context("Jianpian P2S FileHash 必须为 16 字节")?;
    Ok(Some(p2p::FileMetadata::new(
        file_hash,
        binary(all_hash)?.to_vec(),
        size,
    )?))
}

fn response(mut bytes: Vec<u8>) -> Result<FileInfo> {
    anyhow::ensure!(
        (HEADER + 4..=MAX_PACKET).contains(&bytes.len()),
        "Jianpian P2S 响应长度无效"
    );
    anyhow::ensure!(
        u32::from_le_bytes(bytes[..4].try_into()?) == MAGIC,
        "Jianpian P2S magic 无效"
    );
    anyhow::ensure!(
        bytes[4..8].iter().all(|byte| *byte == 0)
            && bytes[16..HEADER].iter().all(|byte| *byte == 0),
        "Jianpian P2S header 版本或保留位无效"
    );
    let length = u32::from_be_bytes(bytes[8..12].try_into()?) as usize;
    anyhow::ensure!(
        length == bytes.len() - HEADER,
        "Jianpian P2S framing 长度不匹配"
    );
    let checksum = u32::from_be_bytes(bytes[12..16].try_into()?);
    let body = &mut bytes[HEADER..];
    transform(body, checksum);
    anyhow::ensure!(crc(body) == checksum, "Jianpian P2S CRC 校验失败");
    let mut cursor = Cursor::new(body);
    match cursor.be32()? {
        1 => {}
        2 => bail!("Jianpian P2S 未找到该资源"),
        _ => bail!("Jianpian P2S 返回失败结果"),
    }
    let fields = fields(cursor.take(body.len() - 4)?)?;
    let size = field(&fields, b'Z', 2)?
        .map(|bytes| -> Result<u64> {
            Ok(u64::from_le_bytes(
                bytes.try_into().context("Jianpian P2S 文件大小字段无效")?,
            ))
        })
        .transpose()?
        .context("Jianpian P2S 缺少文件大小")?;
    anyhow::ensure!(size > 0, "Jianpian P2S 文件大小无效");
    let mirrors = field(&fields, b'C', 8)?
        .map(mirrors)
        .transpose()?
        .unwrap_or_default();
    let candidate = metadata(&fields, size);
    let metadata = if mirrors.is_empty() {
        Some(candidate?.context("Jianpian P2S 没有 HTTP 镜像且缺少有效 P2P 元数据")?)
    } else {
        // A usable HTTP mirror does not require P2P hashes. Malformed optional
        // hashes must never enable a peer transport for that HTTP resource.
        candidate.unwrap_or(None)
    };
    Ok(FileInfo {
        size,
        mirrors,
        metadata,
    })
}

pub(super) async fn resolve(
    key: &str,
    endpoints: &[Url],
    request: &mut Request<'_>,
) -> Result<FileInfo> {
    let body = query(key)?;
    let mut last_error = None;
    for endpoint in endpoints {
        anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
        let saved_headers = std::mem::replace(&mut request.headers, json!({}));
        let saved_origin = std::mem::replace(&mut request.header_origin, endpoint.origin());
        let result = request
            .send_bytes(
                endpoint.clone(),
                &json!({"Accept":"application/octet-stream","Accept-Encoding":"identity"}),
                reqwest::Method::POST,
                Some((body.clone(), "application/octet-stream")),
                MAX_PACKET,
            )
            .await;
        request.headers = saved_headers;
        request.header_origin = saved_origin;
        match result.and_then(|(bytes, _)| response(bytes)) {
            Ok(info) => return Ok(info),
            Err(error) => last_error = Some(error),
        }
    }
    anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
    Err(last_error.context("Jianpian P2S 没有可查询端点")?).context("Jianpian P2S 镜像查询失败")
}

#[cfg(test)]
mod tests {
    use super::*;

    type FieldEntry = (u8, u8, Vec<u8>);
    type InvalidPeerCase = (&'static str, Vec<FieldEntry>);

    fn unhex(raw: &str) -> Vec<u8> {
        raw.as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }
    fn text(raw: &str) -> Vec<u8> {
        let mut out = (raw.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(raw.as_bytes());
        out
    }
    fn map(entries: &[FieldEntry]) -> Vec<u8> {
        let mut out = (entries.len() as u32).to_be_bytes().to_vec();
        for (name, kind, value) in entries {
            out.extend_from_slice(&[*name, b':', *kind]);
            out.extend_from_slice(&(value.len() as u32).to_be_bytes());
        }
        for (_, _, value) in entries {
            out.extend_from_slice(value);
        }
        out
    }
    fn info(raw: &str, referer: &str, size: u64) -> Vec<u8> {
        let mirror = map(&[(b'I', 2, text(raw)), (b'R', 2, text(referer))]);
        let mut list = 1_u32.to_be_bytes().to_vec();
        list.extend_from_slice(&(mirror.len() as u32).to_be_bytes());
        list.extend_from_slice(&mirror);
        let mut body = 1_u32.to_be_bytes().to_vec();
        body.extend(map(&[
            (b'C', 8, list),
            (b'Z', 2, size.to_le_bytes().to_vec()),
        ]));
        packet(&body).unwrap()
    }
    fn blob(raw: &[u8]) -> Vec<u8> {
        let mut out = (raw.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(raw);
        out
    }
    fn mirror_list(raw: &str) -> Vec<u8> {
        let mirror = map(&[(b'I', 2, text(raw))]);
        let mut out = 1_u32.to_be_bytes().to_vec();
        out.extend_from_slice(&(mirror.len() as u32).to_be_bytes());
        out.extend(mirror);
        out
    }
    fn peer_fields() -> Vec<FieldEntry> {
        let all_hash = md5::compute(b"independent-fixture-media").0;
        let file_hash = md5::compute(all_hash).0;
        vec![
            (b'F', 2, blob(&file_hash)),
            (b'H', 2, blob(&all_hash)),
            (b'Z', 2, 4096_u64.to_le_bytes().to_vec()),
        ]
    }
    fn response_fields(entries: &[FieldEntry]) -> Result<FileInfo> {
        let mut body = 1_u32.to_be_bytes().to_vec();
        body.extend(map(entries));
        response(packet(&body).unwrap())
    }
    fn invalid_peer_fields() -> Vec<InvalidPeerCase> {
        let valid = peer_fields();
        let mut cases = Vec::new();
        for (name, field) in [("missing F", b'F'), ("missing H", b'H')] {
            let mut entries = valid.clone();
            entries.retain(|entry| entry.0 != field);
            cases.push((name, entries));
        }
        for (name, index, bytes) in [
            ("empty F", 0, blob(&[])),
            ("short F", 0, blob(&[0; 15])),
            ("hex F", 0, blob(b"0123456789abcdef0123456789abcdef")),
            ("empty H", 1, blob(&[])),
            ("short H", 1, blob(&[0; 15])),
            ("wrong FileHash", 0, blob(&[0; 16])),
            ("raw F without LE prefix", 0, vec![0; 16]),
            ("truncated F", 0, 16_u32.to_le_bytes().to_vec()),
            ("truncated H", 1, 16_u32.to_le_bytes().to_vec()),
            ("oversized H", 1, u32::MAX.to_le_bytes().to_vec()),
            (
                "piece count versus size",
                2,
                65_537_u64.to_le_bytes().to_vec(),
            ),
            ("file size budget", 2, u64::MAX.to_le_bytes().to_vec()),
        ] {
            let mut entries = valid.clone();
            entries[index].2 = bytes;
            cases.push((name, entries));
        }
        for (name, index) in [("wrong F kind", 0), ("wrong H kind", 1)] {
            let mut entries = valid.clone();
            entries[index].1 = 8;
            cases.push((name, entries));
        }
        for (name, index) in [("F trailing bytes", 0), ("H trailing bytes", 1)] {
            let mut entries = valid.clone();
            entries[index].2.push(0);
            cases.push((name, entries));
        }
        cases
    }
    #[test]
    fn validated_raw_hashes_allow_peer_metadata_with_or_without_http_mirrors() {
        for mirrors in [
            None,
            Some(0_u32.to_be_bytes().to_vec()),
            Some(mirror_list("ftp://peer.invalid/file")),
            Some(mirror_list("https://mirror.invalid/file")),
        ] {
            let http = mirrors.as_ref().is_some_and(|list| {
                list.windows(b"https://".len())
                    .any(|part| part == b"https://")
            });
            let mut entries = peer_fields();
            if let Some(mirrors) = mirrors {
                entries.push((b'C', 8, mirrors));
            }
            let info = response_fields(&entries).unwrap();
            assert_eq!(info.size, 4096);
            assert_eq!(info.mirrors.len(), usize::from(http));
            assert_eq!(info.metadata.unwrap().size(), 4096);
        }
    }
    #[test]
    fn missing_or_malformed_hashes_cannot_enable_peer_transport() {
        for (name, entries) in invalid_peer_fields() {
            assert!(response_fields(&entries).is_err(), "{name}");
        }
    }
    #[test]
    fn usable_http_mirror_does_not_require_optional_peer_hashes() {
        for (name, mut entries) in invalid_peer_fields() {
            entries.push((b'C', 8, mirror_list("https://mirror.invalid/file")));
            let info =
                response_fields(&entries).unwrap_or_else(|error| panic!("{name}: {error:#}"));
            assert_eq!(info.mirrors.len(), 1, "{name}");
            assert!(info.metadata.is_none(), "{name}");
        }
    }
    #[test]
    fn independent_fixed_query_and_response_vectors_match_sdk_wire_format() {
        let expected = unhex(
            "16233448000000000000002E6CA7FB2100000000000000000000000000000000000000000000000000000000373727393A3B5A494E056F6E242A3C3133352D6723253A2C2226347E3F3C223C337935296E5B5C5D5E5F60616263",
        );
        assert_eq!(query("ftp://fixture.invalid/movie.mp4").unwrap(), expected);
        let bytes = unhex(
            "1623344800000000000000939CD93A5B00000000000000000000000000000000000000000000000000000000ACADAEAEB0B1B2B0F78FBEB7B8B9E0FD86BFBEBFC0D598F9C6C5C6C7C0C9CACBCDCDCECF82D1D2D3D69CECD5D8D9DAFF8EE7DCDFE0E1FEC3E4E5E68F9C9D9A98D6C2C1829983809C86DB9F998E98969298D293907668672D6975321F08090A6378797E7C2A3E3D61717373657D6B3472726B7F7349450D3324252627292B292F292B2927393B393F393B393728393A3B3C3D3E",
        );
        assert_eq!(
            response(bytes).unwrap(),
            FileInfo {
                size: 4096,
                metadata: None,
                mirrors: vec![Mirror {
                    url: Url::parse("https://mirror.invalid/movie.mp4").unwrap(),
                    referer: Some("https://referer.invalid/".to_owned())
                }]
            }
        );
        let key = "ftp://p2p.invalid/影片.mkv?key=a%2Fb+raw&x=1";
        let encoded = query(key).unwrap();
        let checksum = u32::from_be_bytes(encoded[12..16].try_into().unwrap());
        let mut plain = encoded[HEADER..].to_vec();
        transform(&mut plain, checksum);
        assert_eq!(&plain[6..plain.len() - 9], key.as_bytes());
    }
    #[test]
    fn malformed_framing_crc_lengths_fields_and_unsafe_mirrors_fail_closed() {
        let valid = info(
            "https://mirror.invalid/movie.mp4",
            "https://referer.invalid/",
            4096,
        );
        for length in 0..valid.len() {
            assert!(
                response(valid[..length].to_vec()).is_err(),
                "prefix {length}"
            );
        }
        for offset in [0, 4, 8, 12, 16, HEADER] {
            let mut bad = valid.clone();
            bad[offset] ^= 1;
            assert!(response(bad).is_err(), "mutated {offset}");
        }
        for raw in [
            "ftp://peer.invalid/file",
            "file:///private",
            "https://user:password@mirror.invalid/file",
            " https://mirror.invalid/file",
            "https://mirror.invalid/\\private",
            "https://mirror.invalid/file#fragment",
            "https://crayon-inline.invalid/native/opaque/0.mp4",
        ] {
            assert!(response(info(raw, "", 4096)).is_err(), "{raw}");
        }
        assert!(
            response(info(
                "https://mirror.invalid/file",
                "https://user:password@referer.invalid/",
                4096
            ))
            .is_err()
        );
        assert!(response(info("https://mirror.invalid/file", "", 0)).is_err());
        for entries in [
            vec![(b'Z', 2, vec![0; 7])],
            vec![
                (b'C', 2, vec![0; 4]),
                (b'Z', 2, 4096_u64.to_le_bytes().to_vec()),
            ],
            vec![(b'Z', 2, vec![0; 8]), (b'Z', 2, vec![0; 8])],
            vec![
                (b'C', 8, u32::MAX.to_be_bytes().to_vec()),
                (b'Z', 2, 4096_u64.to_le_bytes().to_vec()),
            ],
        ] {
            let mut body = 1_u32.to_be_bytes().to_vec();
            body.extend(map(&entries));
            assert!(response(packet(&body).unwrap()).is_err());
        }
        for result in [0_u32, 2, 3, u32::MAX] {
            assert!(response(packet(&result.to_be_bytes()).unwrap()).is_err());
        }
        assert!(query("").is_err());
        assert!(query("ftp://peer.invalid/\n").is_err());
        assert!(query(&"x".repeat(MAX_FIELD + 1)).is_err());
    }
}
