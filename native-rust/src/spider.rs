use crate::{
    http::Net,
    model::{merge, s},
    storage::Store,
};
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

mod native;
pub(crate) use native::AccountScope;
pub(crate) use native::JianpianStream;
pub(crate) use native::transform_hxq_hls;
pub use native::{native_manifest, native_supported};

/// In-process Rust adapters. Legacy archives are never loaded or downloaded.
pub struct Spider {
    pub store: Arc<Store>,
    native: native::NativeSpiders,
}

impl Spider {
    pub fn new(store: Arc<Store>, _net: Net) -> Self {
        Self {
            store,
            native: native::NativeSpiders::default(),
        }
    }

    pub async fn ping(&self) -> Result<Value> {
        Ok(self.runtime_status())
    }

    pub async fn stop(&self) -> Result<()> {
        self.native.stop().await;
        Ok(())
    }
    pub(crate) async fn playback_lifetime(
        &self,
        site: &Value,
        generation: &str,
    ) -> Result<CancellationToken> {
        self.native.playback_lifetime(site, generation).await
    }

    pub(crate) async fn open_jianpian(
        &self,
        site: &Value,
        target: &Value,
        cancel: &CancellationToken,
    ) -> Result<JianpianStream> {
        self.native
            .open_jianpian(site, target, cancel, &self.store)
            .await
    }

    pub async fn call(
        &self,
        site: &Value,
        method: &str,
        params: Value,
        timeout: f64,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        if cancel.is_cancelled() {
            bail!("请求已取消");
        }
        if !native_supported(site) {
            let class = s(site, "spiderClass");
            let class = if class.is_empty() {
                "<未配置>"
            } else {
                &class
            };
            bail!(
                "native_protocol: Spider 类 {class} 尚未迁移为 Rust 原生协议；不会下载或执行旧归档"
            );
        }
        self.native
            .call(
                site,
                method,
                &params,
                timeout,
                cancel,
                native::CallContext {
                    store: &self.store,
                    account: None,
                },
            )
            .await
    }
    pub(crate) async fn call_scoped(
        &self,
        site: &Value,
        params: Value,
        timeout: f64,
        cancel: &CancellationToken,
        account: AccountScope,
    ) -> Result<Value> {
        anyhow::ensure!(!cancel.is_cancelled(), "请求已取消");
        anyhow::ensure!(native_supported(site), "媒体上下文需要 Rust 原生 Spider");
        self.native
            .call(
                site,
                "media",
                &params,
                timeout,
                cancel,
                native::CallContext {
                    store: &self.store,
                    account: Some(account),
                },
            )
            .await
    }

    pub fn runtime_status(&self) -> Value {
        json!({
            "runtime":"rust-native", "ready":true, "available":true,
            "externalProcess":false, "legacyArchiveOnly":true, "reason":Value::Null
        })
    }

    pub async fn cache_info(&self, sites: &[Value]) -> Result<Value> {
        let (dir, entries) = self.cache_entries().await?;
        let mut out = Vec::new();
        let mut digests = HashMap::new();
        for site in sites.iter().filter(|v| !s(v, "spiderClass").is_empty()) {
            let key = cache_key(site);
            if !digests.contains_key(&key) {
                let related = entries
                    .iter()
                    .filter(|entry| entry.key == key)
                    .collect::<Vec<_>>();
                let primary = related
                    .iter()
                    .find(|entry| entry.name == format!("{key}.raw.zip"))
                    .or_else(|| {
                        related
                            .iter()
                            .find(|entry| entry.name == format!("{key}.jar"))
                    })
                    .or_else(|| related.first());
                let mut info = json!({
                    "cached":!related.is_empty(),
                    "bytes":related.iter().map(|entry| entry.bytes).sum::<u64>(),
                    "legacyArchiveOnly":true
                });
                if let Some(primary) = primary {
                    self.checked_cache_dir().await?;
                    ensure_regular_file(&primary.path).await?;
                    info["sha256"] = json!(file_sha256(&primary.path).await?);
                }
                digests.insert(key.clone(), info);
            }
            let mut value = json!({"siteKey":site["key"],"siteName":site["name"]});
            merge(&mut value, &digests[&key]);
            out.push(value);
        }
        Ok(json!({
            "dir":dir, "legacyArchiveOnly":true, "files":entries.len(),
            "bytes":entries.iter().map(|entry| entry.bytes).sum::<u64>(), "sites":out
        }))
    }

    /// Only an explicit caller may delete recognized legacy cache artifacts.
    pub async fn clear_cache(&self, sites: &[Value], site_key: Option<&str>) -> Result<Value> {
        let (_, entries) = self.cache_entries().await?;
        let keys: HashSet<String> = sites
            .iter()
            .filter(|site| site_key.is_some_and(|key| s(site, "key") == key))
            .map(cache_key)
            .collect();
        for entry in entries {
            if site_key.is_none() || keys.contains(&entry.key) {
                self.checked_cache_dir().await?;
                ensure_regular_file(&entry.path).await?;
                tokio::fs::remove_file(entry.path)
                    .await
                    .context("清理旧 Spider 缓存失败")?;
            }
        }
        self.cache_info(sites).await
    }

    async fn checked_cache_dir(&self) -> Result<Option<PathBuf>> {
        let dir = self.store.root.join("spider-cache");
        let metadata = match tokio::fs::symlink_metadata(&dir).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("无法检查旧 Spider 缓存目录"),
        };
        if is_link(&metadata) || !metadata.is_dir() {
            bail!("旧 Spider 缓存目录不能是链接或非目录文件");
        }
        let root = tokio::fs::canonicalize(&self.store.root).await?;
        let resolved = tokio::fs::canonicalize(&dir).await?;
        if resolved.parent() != Some(root.as_path()) {
            bail!("旧 Spider 缓存目录越过用户数据边界");
        }
        Ok(Some(dir))
    }

    async fn cache_entries(&self) -> Result<(PathBuf, Vec<CacheEntry>)> {
        let dir = self.store.root.join("spider-cache");
        if self.checked_cache_dir().await?.is_none() {
            return Ok((dir, Vec::new()));
        }
        let mut entries = tokio::fs::read_dir(&dir).await?;
        let mut out = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Some(key) = artifact_key(&name).map(str::to_owned) else {
                continue;
            };
            let metadata = tokio::fs::symlink_metadata(entry.path()).await?;
            if metadata.is_file() && !is_link(&metadata) {
                out.push(CacheEntry {
                    path: entry.path(),
                    name,
                    key,
                    bytes: metadata.len(),
                });
            }
        }
        out.sort_by(|left, right| left.name.cmp(&right.name));
        Ok((dir, out))
    }
}

struct CacheEntry {
    path: PathBuf,
    name: String,
    key: String,
    bytes: u64,
}

fn is_link(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

async fn ensure_regular_file(path: &Path) -> Result<()> {
    let metadata = tokio::fs::symlink_metadata(path).await?;
    if !metadata.is_file() || is_link(&metadata) {
        bail!("旧 Spider 缓存条目不能是链接或非普通文件");
    }
    Ok(())
}

fn artifact_key(name: &str) -> Option<&str> {
    let parts = name.split('.').collect::<Vec<_>>();
    let valid_hash = |value: &str, length: usize| {
        value.len() == length
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    };
    let key = *parts.first()?;
    if !valid_hash(key, 32) {
        return None;
    }
    let valid_uuid =
        |value: &str| uuid::Uuid::parse_str(value).is_ok_and(|id| id.to_string() == value);
    let known = match parts.as_slice() {
        [_, "jar"] | [_, "raw", "zip"] | [_, "ext", "txt"] => true,
        [_, id, "partial", "jar"] | [_, id, "ext", "input"] => valid_uuid(id),
        [_, class, raw, "jar"] => valid_hash(class, 32) && valid_hash(raw, 64),
        [_, class, raw, collision, "jar"] => {
            valid_hash(class, 32) && valid_hash(raw, 64) && valid_hash(collision, 64)
        }
        _ => false,
    };
    known.then_some(key)
}

async fn file_sha256(path: &Path) -> Result<String> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut digest = Sha256::new();
    // Keep the buffer on the heap while this future is suspended.
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

pub fn cache_key(site: &Value) -> String {
    format!(
        "{:x}",
        md5::compute(format!("{}|{}", s(site, "sourceId"), s(site, "jar")))
    )
}

pub fn encode(input: &str) -> String {
    url::form_urlencoded::byte_serialize(input.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}

pub fn make_url(site: &str, flag: &str, id: &str) -> String {
    format!("spider://{}/{}/{}", encode(site), encode(flag), encode(id))
}

pub fn parse_url(input: &str) -> Option<(String, String, String)> {
    let mut parts = input.trim().strip_prefix("spider://")?.splitn(3, '/');
    let decode = |value: &str| -> Option<String> {
        url::form_urlencoded::parse(format!("v={value}").as_bytes())
            .next()
            .map(|(_, value)| value.into_owned())
    };
    Some((
        decode(parts.next()?)?,
        decode(parts.next()?)?,
        decode(parts.next()?)?,
    ))
}

pub fn classify_failure(message: &str) -> &'static str {
    static RULES: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
        [
            (r"\bnative_protocol\b", "native_protocol"),
            (r"(?i)ClassNotFoundException|NoClassDefFoundError|Class not found|Could not find class|Spider JAR 缺少目标类", "missing_class"),
            (r"(?i)not a Spider subclass", "wrong_type"),
            (r"(?i)UnsatisfiedLinkError|loadLibrary|native-lib|\.so\b", "native"),
            (r"(?i)NoSuchMethodError|Stub!|AbstractMethodError|NoSuchFieldError", "android_api"),
            (r"(?i)SSLHandshakeException|SSLException|PKIX|certificate|TLS", "tls"),
            (r"(?i)timeout|timed out|超时", "timeout"),
            (r"解析页|需要继续走解析", "parse_required"),
            (r"(?i)HTTP \d|请求失败|网络|fetch failed", "http"),
            (r"(?i)没有返回|为空|empty", "empty_search"),
        ].into_iter().map(|(pattern, kind)| (Regex::new(pattern).expect("constant regex"), kind)).collect()
    });
    RULES
        .iter()
        .find(|(pattern, _)| pattern.is_match(message))
        .map(|(_, kind)| *kind)
        .unwrap_or("unknown")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashing_future_does_not_inline_the_read_buffer() {
        let request = file_sha256(Path::new("unused-fixture.jar"));
        assert!(std::mem::size_of_val(&request) < 4096);
    }

    #[test]
    fn legacy_artifact_names_require_exact_hash_and_suffix_boundaries() {
        let key = "a".repeat(32);
        for suffix in [".jar", ".raw.zip", ".ext.txt"] {
            assert_eq!(artifact_key(&format!("{key}{suffix}")), Some(key.as_str()));
        }
        let id = uuid::Uuid::new_v4();
        assert_eq!(
            artifact_key(&format!("{key}.{id}.partial.jar")),
            Some(key.as_str())
        );
        assert_eq!(
            artifact_key(&format!("{key}.{id}.ext.input")),
            Some(key.as_str())
        );
        let class = "b".repeat(32);
        let digest = "c".repeat(64);
        let collision = "d".repeat(64);
        for name in [
            format!("{key}.{class}.{digest}.jar"),
            format!("{key}.{class}.{digest}.{collision}.jar"),
        ] {
            assert_eq!(artifact_key(&name), Some(key.as_str()));
        }
        for name in [
            format!("{key}extra.jar"),
            format!("{key}.jar.bak"),
            format!("{key}../outside.jar"),
            format!("{key}.unverified.jar"),
            format!("{key}.{id}.partial.jar.bak"),
            format!("{key}.{class}.{digest}extra.jar"),
            format!("{key}.{class}.{digest}.{}.jar", "D".repeat(64)),
            format!("{}.jar", "A".repeat(32)),
            "notes.txt".into(),
        ] {
            assert_eq!(artifact_key(&name), None, "{name}");
        }
    }
}
