use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use url::Url;

const HOST: &str = "crayon-inline.invalid";
const NAMESPACE: &str = "urn:mpeg:dash:schema:mpd:2011";
const MAX_BYTES: usize = 1024 * 1024;
const MAX_ENTRIES: usize = 16;
const MAX_TOTAL_BYTES: usize = 8 * MAX_BYTES;
const TTL: Duration = Duration::from_secs(30 * 60);

struct Entry {
    inserted: Instant,
    xml: Arc<str>,
}

#[derive(Default)]
pub(super) struct InlineManifests(Mutex<HashMap<String, Entry>>);

impl InlineManifests {
    pub(super) fn insert(&self, xml: &str) -> String {
        self.insert_format(xml, "dash", "mpd")
    }

    pub(super) fn insert_hls(&self, playlist: &str) -> String {
        self.insert_format(playlist, "hls", "m3u8")
    }

    fn insert_format(&self, xml: &str, kind: &str, extension: &str) -> String {
        let address = format!("https://{HOST}/{kind}/{}.{extension}", uuid::Uuid::new_v4());
        let mut entries = self.0.lock().expect("inline manifest lock");
        entries.retain(|_, entry| entry.inserted.elapsed() < TTL);
        entries.insert(
            address.clone(),
            Entry {
                inserted: Instant::now(),
                xml: Arc::from(xml),
            },
        );
        while entries.len() > MAX_ENTRIES
            || entries.values().map(|entry| entry.xml.len()).sum::<usize>() > MAX_TOTAL_BYTES
        {
            let oldest = entries
                .iter()
                .min_by_key(|(_, entry)| entry.inserted)
                .map(|(key, _)| key.clone())
                .expect("nonempty manifests");
            entries.remove(&oldest);
        }
        address
    }

    pub(super) fn get(&self, address: &str) -> Result<Option<Arc<str>>> {
        let url = Url::parse(address).context("原生媒体清单地址无效")?;
        ensure!(
            url.scheme() == "https"
                && url.host_str() == Some(HOST)
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "原生媒体清单地址无效"
        );
        let id = url
            .path()
            .strip_prefix("/dash/")
            .and_then(|path| path.strip_suffix(".mpd"))
            .or_else(|| {
                url.path()
                    .strip_prefix("/hls/")
                    .and_then(|path| path.strip_suffix(".m3u8"))
            })
            .context("原生媒体清单地址无效")?;
        ensure!(uuid::Uuid::parse_str(id).is_ok(), "原生媒体清单标识无效");
        let mut entries = self.0.lock().expect("inline manifest lock");
        entries.retain(|_, entry| entry.inserted.elapsed() < TTL);
        Ok(entries.get(address).map(|entry| entry.xml.clone()))
    }
}

pub(super) fn is_internal(address: &str) -> bool {
    Url::parse(address).is_ok_and(|url| url.host_str() == Some(HOST))
}

pub(super) fn is_hls(address: &str) -> bool {
    Url::parse(address)
        .is_ok_and(|url| url.host_str() == Some(HOST) && url.path().starts_with("/hls/"))
}

fn destination(value: &str) -> Result<Url> {
    ensure!(
        value.len() <= 8192
            && value.trim() == value
            && !value.chars().any(char::is_control)
            && !value.contains('\\'),
        "原生 DASH 媒体地址无效"
    );
    let url = Url::parse(value).context("原生 DASH 媒体地址无效")?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.host_str() != Some(HOST)
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "原生 DASH 仅支持无凭据的 HTTP/HTTPS 媒体"
    );
    Ok(url)
}

pub(super) fn public_headers(input: &Value) -> Result<Value> {
    if input.is_null() {
        return Ok(json!({}));
    }
    let input = input.as_object().context("原生 DASH 请求头格式无效")?;
    let mut headers = json!({});
    let mut names = HashSet::new();
    for (key, value) in input {
        ensure!(names.insert(key.to_ascii_lowercase()), "原生媒体请求头重复");
        let value = value.as_str().context("原生 DASH 请求头必须为文本")?;
        ensure!(
            value.len() <= 4096 && !value.chars().any(char::is_control),
            "原生 DASH 请求头无效"
        );
        match key.to_ascii_lowercase().as_str() {
            "user-agent" => headers["User-Agent"] = json!(value),
            "referer" => {
                destination(value)?;
                headers["Referer"] = json!(value);
            }
            _ => bail!("原生 DASH 清单不能向媒体授予私密或未知请求头"),
        }
    }
    crate::http::header_map(&headers)?;
    Ok(headers)
}

fn range(value: &str) -> bool {
    value.len() <= 41 && value.split_once('-').is_some_and(|(start, end)| {
        !start.is_empty() && !end.is_empty() && start.bytes().all(|v| v.is_ascii_digit()) && end.bytes().all(|v| v.is_ascii_digit()) && matches!((start.parse::<u64>(), end.parse::<u64>()), (Ok(start), Ok(end)) if start <= end)
    })
}

fn duration(value: &str, positive: bool) -> bool {
    value
        .strip_prefix("PT")
        .and_then(|v| v.strip_suffix('S'))
        .and_then(|v| v.parse::<f64>().ok())
        .is_some_and(|v| v.is_finite() && if positive { v > 0.0 } else { v >= 0.0 })
}

pub(super) fn validate(xml: &str) -> Result<Vec<String>> {
    ensure!(xml.len() <= MAX_BYTES, "原生 DASH 清单超过 1MiB 上限");
    let doc = roxmltree::Document::parse(xml).context("原生 DASH 清单 XML 无效")?;
    let root = doc.root_element();
    ensure!(
        root.tag_name().name() == "MPD" && root.attribute("type") == Some("static"),
        "原生 DASH 仅支持静态 MPD"
    );
    let mut destinations = HashSet::new();
    let mut representations = 0;
    for (index, node) in doc.descendants().enumerate() {
        ensure!(
            index < 4096 && node.ancestors().take(13).count() <= 12,
            "原生 DASH 清单结构超限"
        );
        ensure!(!node.is_pi(), "原生 DASH 不支持 XML 处理指令");
        if !node.is_element() {
            continue;
        }
        ensure!(
            node.tag_name().namespace() == Some(NAMESPACE),
            "原生 DASH 命名空间无效"
        );
        let name = node.tag_name().name();
        let (parent, attributes): (&str, &[&str]) = match name {
            "MPD" => (
                "",
                &[
                    "type",
                    "mediaPresentationDuration",
                    "minBufferTime",
                    "profiles",
                ],
            ),
            "Period" => ("MPD", &["start", "duration"]),
            "AdaptationSet" => ("Period", &["contentType"]),
            "Representation" => (
                "AdaptationSet",
                &[
                    "id",
                    "bandwidth",
                    "codecs",
                    "mimeType",
                    "width",
                    "height",
                    "frameRate",
                    "audioSamplingRate",
                    "startWithSAP",
                ],
            ),
            "BaseURL" => ("Representation", &[]),
            "SegmentBase" => ("Representation", &["indexRange"]),
            "Initialization" => ("SegmentBase", &["range"]),
            _ => bail!("原生 DASH 包含不支持的元素"),
        };
        ensure!(
            if parent.is_empty() {
                node == root
            } else {
                node.parent_element()
                    .is_some_and(|v| v.tag_name().name() == parent)
            },
            "原生 DASH 元素层次无效"
        );
        ensure!(
            node.namespaces()
                .all(|ns| ns.name().is_none() && ns.uri() == NAMESPACE),
            "原生 DASH 不支持扩展命名空间"
        );
        for attr in node.attributes() {
            ensure!(
                attr.namespace().is_none()
                    && attributes.contains(&attr.name())
                    && attr.value().len() <= 8192,
                "原生 DASH 包含不支持的属性"
            );
            if ["range", "indexRange"].contains(&attr.name()) {
                ensure!(range(attr.value()), "原生 DASH 字节范围无效");
            }
            if [
                "duration",
                "mediaPresentationDuration",
                "minBufferTime",
                "start",
            ]
            .contains(&attr.name())
            {
                ensure!(
                    duration(attr.value(), attr.name() != "start"),
                    "原生 DASH 时长无效"
                );
            }
        }
        if name == "BaseURL" {
            ensure!(
                !node.children().any(|v| v.is_element()),
                "原生 DASH 媒体地址结构无效"
            );
            let url = destination(node.text().unwrap_or(""))?;
            destinations.insert(url.to_string());
        } else {
            ensure!(
                !node.children().filter(|v| v.is_text()).any(|v| !v
                    .text()
                    .unwrap_or("")
                    .trim()
                    .is_empty()),
                "原生 DASH 清单含无效文本"
            );
        }
        if name == "Representation" {
            representations += 1;
            ensure!(representations <= 64, "原生 DASH 轨道超过 64 条");
            for required in ["BaseURL", "SegmentBase"] {
                ensure!(
                    node.children()
                        .filter(|v| v.is_element() && v.tag_name().name() == required)
                        .count()
                        == 1,
                    "原生 DASH 轨道缺少唯一的媒体地址或索引"
                );
            }
        }
        if name == "SegmentBase" {
            ensure!(
                node.attribute("indexRange").is_some()
                    && node
                        .children()
                        .filter(|v| v.is_element() && v.tag_name().name() == "Initialization")
                        .count()
                        == 1,
                "原生 DASH 轨道初始化索引无效"
            );
        }
        if name == "Initialization" {
            ensure!(
                node.attribute("range").is_some(),
                "原生 DASH 缺少初始化字节范围"
            );
        }
    }
    ensure!(
        representations > 0 && !destinations.is_empty(),
        "原生 DASH 清单没有媒体轨道"
    );
    Ok(destinations.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_expires_and_evicts_without_reusing_an_opaque_address() {
        let cache = InlineManifests::default();
        let first = cache.insert("first");
        let other = cache.insert("other");
        assert_ne!(first, other);
        cache.0.lock().unwrap().get_mut(&first).unwrap().inserted = Instant::now() - TTL;
        assert!(cache.get(&first).unwrap().is_none());
        for _ in 0..MAX_ENTRIES {
            cache.insert("next");
        }
        assert!(cache.get(&other).unwrap().is_none());
        assert_eq!(cache.0.lock().unwrap().len(), MAX_ENTRIES);
        for _ in 0..10 {
            cache.insert(&"x".repeat(MAX_BYTES));
        }
        assert!(
            cache
                .0
                .lock()
                .unwrap()
                .values()
                .map(|entry| entry.xml.len())
                .sum::<usize>()
                <= MAX_TOTAL_BYTES
        );
    }

    #[test]
    fn malformed_internal_addresses_cannot_fall_through_to_network() {
        let cache = InlineManifests::default();
        for url in [
            "http://crayon-inline.invalid/dash/a.mpd",
            "https://user@crayon-inline.invalid/dash/a.mpd",
            "https://crayon-inline.invalid:8443/dash/a.mpd",
            "https://crayon-inline.invalid/dash/a.mpd?token=x",
        ] {
            assert!(is_internal(url));
            assert!(cache.get(url).is_err());
        }
        assert!(!is_internal("https://other.invalid/dash/a.mpd"));
    }

    #[test]
    fn native_hls_address_uses_same_bounded_registry() {
        let cache = InlineManifests::default();
        let address = format!("https://{HOST}/hls/{}.m3u8", uuid::Uuid::new_v4());
        assert!(is_internal(&address));
        assert!(cache.get(&address).unwrap().is_none());
        let dash = cache.insert("dash");
        let hls = cache.insert_hls("hls");
        assert!(is_hls(&hls));
        assert!(!is_hls(&dash));
        assert_eq!(&*cache.get(&hls).unwrap().unwrap(), "hls");
        cache.0.lock().unwrap().get_mut(&hls).unwrap().inserted = Instant::now() - TTL;
        assert!(cache.get(&hls).unwrap().is_none());
        for _ in 0..MAX_ENTRIES {
            cache.insert_hls("next");
        }
        assert!(cache.get(&dash).unwrap().is_none());
        assert_eq!(cache.0.lock().unwrap().len(), MAX_ENTRIES);
        for _ in 0..10 {
            cache.insert_hls(&"x".repeat(MAX_BYTES));
        }
        assert!(
            cache
                .0
                .lock()
                .unwrap()
                .values()
                .map(|entry| entry.xml.len())
                .sum::<usize>()
                <= MAX_TOTAL_BYTES
        );
    }
}
