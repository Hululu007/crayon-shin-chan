use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use url::Url;

const HOST: &str = "crayon-inline.invalid";
const PREFIX: &str = "/hls-live/";
const MAX_ENTRIES: usize = 16;
const TTL: Duration = Duration::from_secs(30 * 60);

pub(super) struct HlsContext {
    pub source: String,
    pub transform: Transform,
    pub headers: Value,
}
pub(super) enum Transform {
    Hxq { cdn_base: String },
    Dm84TsPrefix,
}

pub(super) fn authorize(site: &Value, transform: &Value) -> Result<()> {
    ensure!(
        matches!(
            (site["spiderClass"].as_str(), transform["kind"].as_str()),
            (Some("com.github.catvod.spider.Hxq"), Some("hxq-v1"))
                | (
                    Some("com.github.catvod.spider.Dm84"),
                    Some("dm84-ts-prefix-v1")
                )
        ),
        "原生 HLS 转换与源适配器不匹配"
    );
    Ok(())
}

impl Transform {
    pub fn playlist(&self, text: &str, address: &str) -> Result<String> {
        if let Self::Hxq { cdn_base } = self {
            return crate::spider::transform_hxq_hls(text, address, cdn_base);
        }
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        ensure!(
            text.lines().next().map(str::trim) == Some("#EXTM3U")
                && !text
                    .chars()
                    .any(|ch| ch.is_control() && !matches!(ch, '\r' | '\n' | '\t')),
            "Dm84 上游未返回有效 HLS 清单"
        );
        let source = destination(address)?;
        static URI: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r#"URI="([^"]*)""#).expect("constant HLS URI pattern")
        });
        for (index, line) in text.lines().enumerate() {
            ensure!(
                index < 40_000 && line.len() <= 16 * 1024,
                "Dm84 HLS 清单超过行预算"
            );
            let line = line.trim();
            if line.starts_with('#') {
                for capture in URI.captures_iter(line) {
                    ensure!(!capture[1].is_empty(), "Dm84 HLS 资源地址为空");
                    destination(source.join(&capture[1])?.as_str())?;
                }
                ensure!(
                    line.matches("URI=").count() == URI.captures_iter(line).count(),
                    "Dm84 HLS URI 属性无效"
                );
            } else if !line.is_empty() {
                destination(source.join(line)?.as_str())?;
            }
        }
        Ok(text.to_owned())
    }
}
struct Entry {
    last_used: Instant,
    context: Arc<HlsContext>,
}
#[derive(Default)]
pub(super) struct HlsContexts(Mutex<HashMap<String, Entry>>);

pub(super) fn destination(raw: &str) -> Result<Url> {
    ensure!(
        raw.len() <= 8192
            && raw.trim() == raw
            && !raw.contains('\\')
            && !raw.chars().any(char::is_control),
        "HLS 上下文媒体地址无效"
    );
    let url = Url::parse(raw).context("HLS 上下文媒体地址无效")?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.host_str() != Some(HOST)
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "HLS 上下文需要无凭据 HTTP(S) 地址"
    );
    Ok(url)
}

impl HlsContexts {
    pub fn insert(&self, source: &str, transform: &Value, headers: &Value) -> Result<String> {
        destination(source)?;
        let object = transform
            .as_object()
            .context("原生 HLS 转换策略必须为对象")?;
        let transform = match transform["kind"].as_str() {
            Some("hxq-v1") if object.len() == 2 => {
                let raw = transform["cdnBase"]
                    .as_str()
                    .context("原生 HLS 缺少 CDN 根地址")?;
                let cdn = destination(raw)?;
                ensure!(
                    cdn.path() == "/" && cdn.query().is_none(),
                    "原生 HLS CDN 必须为根地址"
                );
                Transform::Hxq {
                    cdn_base: cdn.to_string(),
                }
            }
            Some("dm84-ts-prefix-v1") if object.len() == 1 => Transform::Dm84TsPrefix,
            _ => anyhow::bail!("原生 HLS 转换策略无效"),
        };
        let headers = super::hls_manifest::public_headers(headers)?;
        let id = uuid::Uuid::new_v4().to_string();
        let mut entries = self.0.lock().expect("hls context lock");
        entries.retain(|_, value| value.last_used.elapsed() < TTL);
        entries.insert(
            id.clone(),
            Entry {
                last_used: Instant::now(),
                context: Arc::new(HlsContext {
                    source: source.to_owned(),
                    transform,
                    headers,
                }),
            },
        );
        while entries.len() > MAX_ENTRIES {
            let oldest = entries
                .iter()
                .min_by_key(|(_, value)| value.last_used)
                .map(|(key, _)| key.clone())
                .expect("nonempty contexts");
            entries.remove(&oldest);
        }
        Ok(format!("https://{HOST}{PREFIX}{id}.m3u8"))
    }

    pub fn get(&self, id: &str) -> Result<Option<Arc<HlsContext>>> {
        ensure!(
            uuid::Uuid::parse_str(id).is_ok_and(|value| value.to_string() == id),
            "HLS 上下文标识无效"
        );
        let mut entries = self.0.lock().expect("hls context lock");
        entries.retain(|_, value| value.last_used.elapsed() < TTL);
        Ok(entries.get_mut(id).map(|entry| {
            entry.last_used = Instant::now();
            entry.context.clone()
        }))
    }

    pub fn root_id(address: &str) -> Result<Option<String>> {
        let url = Url::parse(address).context("HLS 上下文地址无效")?;
        if url.host_str() != Some(HOST) || !url.path().starts_with(PREFIX) {
            return Ok(None);
        }
        ensure!(
            url.scheme() == "https"
                && url.port().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none(),
            "HLS 上下文地址无效"
        );
        let id = url
            .path()
            .strip_prefix(PREFIX)
            .and_then(|path| path.strip_suffix(".m3u8"))
            .context("HLS 上下文路径无效")?;
        ensure!(
            uuid::Uuid::parse_str(id).is_ok_and(|value| value.to_string() == id),
            "HLS 上下文标识无效"
        );
        Ok(Some(id.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dm84_policy_is_exact_source_bound_and_validates_hls_resources() {
        let transform = json!({"kind":"dm84-ts-prefix-v1"});
        authorize(
            &json!({"spiderClass":"com.github.catvod.spider.Dm84"}),
            &transform,
        )
        .unwrap();
        for class in [
            "com.github.catvod.spider.Hxq",
            "com.github.catvod.spider.Bili",
            "com.github.catvod.spider.dm84",
            "",
        ] {
            assert!(authorize(&json!({"spiderClass":class}), &transform).is_err());
        }
        let cache = HlsContexts::default();
        let address = cache
            .insert(
                "https://source.invalid/getts?key=private",
                &transform,
                &Value::Null,
            )
            .unwrap();
        let context = cache
            .get(&HlsContexts::root_id(&address).unwrap().unwrap())
            .unwrap()
            .unwrap();
        let valid = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF:6,\npart.ts?sig=a%2Fb+raw\n";
        assert_eq!(
            context.transform.playlist(valid, &context.source).unwrap(),
            valid
        );
        for invalid in [
            "<html>challenge</html>",
            "#EXTM3U\nfile:///private",
            "#EXTM3U\nhttps://user:pass@media.invalid/part.ts",
            "#EXTM3U\n#EXT-X-KEY:URI='key.bin'",
            "#EXTM3U\n#EXT-X-KEY:URI=\"\"",
            "#EXTM3U\n#EXT-X-MAP:URI=\"data:private\"",
        ] {
            assert!(
                context
                    .transform
                    .playlist(invalid, &context.source)
                    .is_err()
            );
        }
        for bad in [
            json!({"kind":"dm84-ts-prefix-v1","cdnBase":"https://cdn.invalid/"}),
            json!({"kind":"dm84-ts-prefix-v1","unknown":1}),
        ] {
            assert!(
                cache
                    .insert("https://source.invalid/getts", &bad, &Value::Null)
                    .is_err()
            );
        }
    }

    #[test]
    fn opaque_contexts_expire_and_evict_without_exposing_source_tokens() {
        let cache = HlsContexts::default();
        let transform = json!({"kind":"hxq-v1","cdnBase":"https://cdn.invalid/"});
        let address = cache
            .insert(
                "https://source.invalid/master.m3u8?sign=private",
                &transform,
                &json!({"Accept":"*/*"}),
            )
            .unwrap();
        assert!(!address.contains("private"));
        let id = HlsContexts::root_id(&address).unwrap().unwrap();
        let context = cache.get(&id).unwrap().unwrap();
        assert_eq!(
            context.source,
            "https://source.invalid/master.m3u8?sign=private"
        );
        assert_eq!(context.headers["Accept"], "*/*");
        cache.0.lock().unwrap().get_mut(&id).unwrap().last_used = Instant::now() - TTL;
        assert!(cache.get(&id).unwrap().is_none());
        let first = cache
            .insert("https://source.invalid/a.m3u8", &transform, &Value::Null)
            .unwrap();
        for _ in 0..MAX_ENTRIES {
            cache
                .insert("https://source.invalid/a.m3u8", &transform, &Value::Null)
                .unwrap();
        }
        assert!(
            cache
                .get(&HlsContexts::root_id(&first).unwrap().unwrap())
                .unwrap()
                .is_none()
        );
        assert_eq!(cache.0.lock().unwrap().len(), MAX_ENTRIES);
    }

    #[test]
    fn malformed_policies_destinations_and_context_addresses_fail_closed() {
        let cache = HlsContexts::default();
        for transform in [
            json!({"kind":"other","cdnBase":"https://cdn.invalid/"}),
            json!({"kind":"hxq-v1","cdnBase":"https://cdn.invalid/","unknown":1}),
            json!({"kind":"hxq-v1","cdnBase":"https://user:secret@cdn.invalid/"}),
            json!({"kind":"hxq-v1","cdnBase":"https://cdn.invalid/path"}),
            json!({"kind":"hxq-v1","cdnBase":"https://crayon-inline.invalid/"}),
        ] {
            assert!(
                cache
                    .insert("https://source.invalid/list.m3u8", &transform, &Value::Null)
                    .is_err()
            );
        }
        let transform = json!({"kind":"hxq-v1","cdnBase":"https://cdn.invalid/"});
        for source in [
            "file:///C:/private",
            "https://crayon-inline.invalid/a",
            "https://source.invalid/list.m3u8#x",
            "https://user:secret@source.invalid/list.m3u8",
        ] {
            assert!(cache.insert(source, &transform, &Value::Null).is_err());
        }
        assert!(
            cache
                .insert(
                    "https://source.invalid/a",
                    &transform,
                    &json!({"Cookie":"secret"})
                )
                .is_err()
        );
        for address in [
            "http://crayon-inline.invalid/hls-live/a.m3u8",
            "https://crayon-inline.invalid/hls-live/a.m3u8",
            "https://user@crayon-inline.invalid/hls-live/a.m3u8",
        ] {
            assert!(HlsContexts::root_id(address).is_err());
        }
        assert!(cache.get("invalid").is_err());
        assert!(
            cache
                .get(&uuid::Uuid::new_v4().to_string())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn active_contexts_renew_idle_timeout_and_survive_lru_eviction() {
        let cache = HlsContexts::default();
        let transform = json!({"kind":"hxq-v1","cdnBase":"https://cdn.invalid/"});
        let address = cache
            .insert("https://source.invalid/live.m3u8", &transform, &Value::Null)
            .unwrap();
        let id = HlsContexts::root_id(&address).unwrap().unwrap();
        let nearly_expired = Instant::now() - TTL + Duration::from_secs(1);
        cache.0.lock().unwrap().get_mut(&id).unwrap().last_used = nearly_expired;
        assert!(cache.get(&id).unwrap().is_some());
        assert!(cache.0.lock().unwrap()[&id].last_used > nearly_expired);
        for _ in 1..MAX_ENTRIES {
            let other = cache
                .insert(
                    "https://source.invalid/other.m3u8",
                    &transform,
                    &Value::Null,
                )
                .unwrap();
            let other_id = HlsContexts::root_id(&other).unwrap().unwrap();
            cache
                .0
                .lock()
                .unwrap()
                .get_mut(&other_id)
                .unwrap()
                .last_used = Instant::now() - Duration::from_secs(60);
        }
        cache
            .insert("https://source.invalid/new.m3u8", &transform, &Value::Null)
            .unwrap();
        assert!(cache.get(&id).unwrap().is_some());
    }
}
