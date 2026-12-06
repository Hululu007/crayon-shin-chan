use crate::model::{merge, now, number, s};
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    net::SocketAddrV4,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use unicode_normalization::UnicodeNormalization;

pub struct Store {
    pub root: PathBuf,
    cache: Mutex<HashMap<String, Cached>>,
    account_loopback_origins: Mutex<HashSet<String>>,
}

struct Cached {
    value: Value,
    dirty: bool,
}

fn valid_super_resolution(value: &Value) -> bool {
    matches!(
        value.as_str(),
        Some("auto" | "off" | "low" | "balanced" | "high")
    )
}

pub fn ed2k_servers(value: &Value) -> Result<Vec<SocketAddrV4>> {
    let entries = value.as_array().context("eD2k 服务节点必须是数组")?;
    if entries.len() > 4 {
        bail!("eD2k 服务节点最多 4 个");
    }
    let mut seen = HashSet::new();
    let mut servers = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let raw = entry
            .as_str()
            .with_context(|| format!("第 {} 个 eD2k 服务节点必须是字符串", index + 1))?;
        if raw.is_empty() || raw.len() > 21 || raw.chars().any(char::is_whitespace) {
            bail!("第 {} 个 eD2k 服务节点须为无空格的 IPv4:端口", index + 1);
        }
        let server: SocketAddrV4 = raw
            .parse()
            .with_context(|| format!("第 {} 个 eD2k 服务节点须为 IPv4:端口", index + 1))?;
        if server.port() == 0
            || server.ip().is_unspecified()
            || server.ip().is_multicast()
            || server.ip().is_broadcast()
        {
            bail!("第 {} 个 eD2k 服务节点的地址或端口不可用", index + 1);
        }
        if !seen.insert(server) {
            bail!("第 {} 个 eD2k 服务节点重复", index + 1);
        }
        servers.push(server);
    }
    Ok(servers)
}

impl Store {
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        fs::create_dir_all(root.as_ref()).context("无法创建用户数据目录")?;
        Ok(Self {
            root: root.as_ref().to_owned(),
            cache: Mutex::new(HashMap::new()),
            account_loopback_origins: Mutex::new(HashSet::new()),
        })
    }

    /// Grants one local integration origin for this Store instance only.
    pub fn allow_loopback_account_origin(&self, raw: &str) -> Result<()> {
        let address = url::Url::parse(raw).context("账号本机端点无效")?;
        if !Self::account_loopback_endpoint(&address)
            || address.path() != "/"
            || address.query().is_some()
            || raw != raw.trim()
            || raw.chars().any(char::is_control)
        {
            bail!("账号本机许可只接受带显式非默认端口的 HTTP 127.0.0.1 origin");
        }
        self.account_loopback_origins
            .lock()
            .map_err(|_| anyhow::anyhow!("账号端点许可锁异常"))?
            .insert(address.origin().ascii_serialization());
        Ok(())
    }

    fn account_loopback_endpoint(address: &url::Url) -> bool {
        address.scheme() == "http"
            && address.host_str() == Some("127.0.0.1")
            && address.port().is_some_and(|port| port != 0)
            && address.username().is_empty()
            && address.password().is_none()
            && address.fragment().is_none()
    }

    pub(crate) fn authorize_account_endpoint(
        &self,
        address: &url::Url,
        official_hosts: &[&str],
    ) -> Result<()> {
        let plain = address.username().is_empty()
            && address.password().is_none()
            && address.fragment().is_none();
        let official = plain
            && address.scheme() == "https"
            && address.port_or_known_default() == Some(443)
            && address
                .host_str()
                .is_some_and(|host| official_hosts.contains(&host));
        if official {
            return Ok(());
        }
        if Self::account_loopback_endpoint(address)
            && self
                .account_loopback_origins
                .lock()
                .map_err(|_| anyhow::anyhow!("账号端点许可锁异常"))?
                .contains(&address.origin().ascii_serialization())
        {
            return Ok(());
        }
        bail!("本机账号凭据仅允许发送至对应提供方的官方 HTTPS 443 端点");
    }

    fn path(&self, name: &str) -> Result<PathBuf> {
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            bail!("非法数据文件名");
        }
        Ok(self.root.join(format!("{name}.json")))
    }

    fn load(
        &self,
        cache: &mut HashMap<String, Cached>,
        name: &str,
        fallback: Value,
    ) -> Result<Value> {
        let path = self.path(name)?;
        if let Some(value) = cache.get(name) {
            return Ok(value.value.clone());
        }
        let value = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(text.trim_start_matches('\u{feff}'))
                .with_context(|| format!("数据文件 {name}.json 损坏，已保留原文件"))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => fallback,
            Err(e) => return Err(e).with_context(|| format!("无法读取 {name}.json")),
        };
        cache.insert(
            name.to_owned(),
            Cached {
                value: value.clone(),
                dirty: false,
            },
        );
        Ok(value)
    }

    fn persist(
        &self,
        cache: &mut HashMap<String, Cached>,
        name: &str,
        value: &Value,
    ) -> Result<()> {
        let path = self.path(name)?;
        let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| {
            use std::io::Write;
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
            file.write_all(&serde_json::to_vec_pretty(value)?)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, &path)?;
            Ok::<_, anyhow::Error>(())
        })();
        if let Err(error) = result {
            if temporary.exists() {
                fs::remove_file(&temporary).context("写入失败后清理临时文件失败")?;
            }
            return Err(error).with_context(|| format!("无法保存 {name}.json"));
        }
        cache.insert(
            name.to_owned(),
            Cached {
                value: value.clone(),
                dirty: false,
            },
        );
        Ok(())
    }

    pub fn read(&self, name: &str, fallback: Value) -> Result<Value> {
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| anyhow::anyhow!("数据锁异常"))?;
        self.load(&mut cache, name, fallback)
    }

    /// The operation shares the write lock and must not reenter this store.
    pub(crate) fn inspect<T>(
        &self,
        name: &str,
        fallback: Value,
        operation: impl FnOnce(&Value) -> Result<T>,
    ) -> Result<T> {
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| anyhow::anyhow!("数据锁异常"))?;
        let value = self.load(&mut cache, name, fallback)?;
        operation(&value)
    }

    pub fn write(&self, name: &str, value: &Value) -> Result<()> {
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| anyhow::anyhow!("数据锁异常"))?;
        self.load(&mut cache, name, Value::Null)?;
        self.persist(&mut cache, name, value)
    }

    pub fn update<T>(
        &self,
        name: &str,
        fallback: Value,
        change: impl FnOnce(&mut Value) -> Result<T>,
    ) -> Result<T> {
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| anyhow::anyhow!("数据锁异常"))?;
        let mut next = self.load(&mut cache, name, fallback)?;
        let result = change(&mut next)?;
        self.persist(&mut cache, name, &next)?;
        Ok(result)
    }

    pub(crate) fn update_deferred<T>(
        &self,
        name: &str,
        fallback: Value,
        change: impl FnOnce(&mut Value) -> Result<T>,
    ) -> Result<T> {
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| anyhow::anyhow!("数据锁异常"))?;
        let mut next = self.load(&mut cache, name, fallback)?;
        let result = change(&mut next)?;
        cache.insert(
            name.to_owned(),
            Cached {
                value: next,
                dirty: true,
            },
        );
        Ok(result)
    }

    pub(crate) fn flush(&self, name: &str) -> Result<()> {
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| anyhow::anyhow!("数据锁异常"))?;
        if let Some(value) = cache
            .get(name)
            .filter(|entry| entry.dirty)
            .map(|entry| entry.value.clone())
        {
            self.persist(&mut cache, name, &value)?;
        }
        Ok(())
    }

    pub fn settings(&self) -> Result<Value> {
        let mut defaults = json!({"concurrency":8,"timeout":20,"userAgent":crate::http::DEFAULT_UA,"accent":"#2563EB","density":"compact","sidebarCollapsed":false,"filterCommentary":true,"superResolution":"auto","ed2kServers":[],"danmaku":{"enabled":true,"baseUrl":""},"window":{"width":1440,"height":900},"ai":{"apiKey":"","model":"deepseek-flash","baseUrl":""}});
        merge(&mut defaults, &self.read("settings", json!({}))?);
        if !valid_super_resolution(&defaults["superResolution"]) {
            defaults["superResolution"] = json!("auto");
        }
        Ok(defaults)
    }

    pub fn save_settings(&self, patch: &Value) -> Result<Value> {
        if !patch.is_object() {
            bail!("设置必须为对象");
        }
        if let Some(mode) = patch.get("superResolution")
            && !valid_super_resolution(mode)
        {
            bail!("超分档位无效");
        }
        if let Some(servers) = patch.get("ed2kServers") {
            ed2k_servers(servers)?;
        }
        self.update("settings", json!({}), |next| {
            merge(next, patch);
            Ok(())
        })?;
        self.settings()
    }

    pub fn toggle_favorite(&self, mut item: Value) -> Result<bool> {
        validate_item(&item)?;
        self.update("favorites", json!([]), |value| {
            let items = value.as_array_mut().context("收藏数据不是数组")?;
            let key = item_key(&item);
            if let Some(index) = items.iter().position(|item| item_key(item) == key) {
                items.remove(index);
                Ok(false)
            } else {
                item["addedAt"] = json!(now());
                items.push(item);
                Ok(true)
            }
        })
    }

    pub fn record_history(&self, mut item: Value) -> Result<()> {
        validate_item(&item)?;
        if number(&item["position"], 0.0) < 0.0 || number(&item["duration"], 0.0) < 0.0 {
            bail!("播放进度不能为负数");
        }
        self.update("history", json!([]), |value| {
            let items = value.as_array_mut().context("历史数据不是数组")?;
            let key = item_key(&item);
            if let Some(index) = items.iter().position(|entry| item_key(entry) == key) {
                let previous = items.remove(index);
                if previous["lineIndex"] == item["lineIndex"]
                    && previous["epIndex"] == item["epIndex"]
                    && number(&item["duration"], 0.0) <= 0.0
                {
                    item["position"] = previous["position"].clone();
                    item["duration"] = previous["duration"].clone();
                }
            }
            item["updatedAt"] = json!(now());
            items.insert(0, item);
            items.sort_by_key(|entry| std::cmp::Reverse(entry["updatedAt"].as_u64().unwrap_or(0)));
            items.truncate(200);
            Ok(())
        })
    }

    pub fn remove_favorite(&self, key: &str) -> Result<()> {
        self.update("favorites", json!([]), |value| {
            value
                .as_array_mut()
                .context("收藏数据不是数组")?
                .retain(|item| item_key(item) != key);
            Ok(())
        })
    }

    pub fn remove_history(&self, key: &str) -> Result<()> {
        self.update("history", json!([]), |value| {
            value
                .as_array_mut()
                .context("历史数据不是数组")?
                .retain(|item| normalize_history_name(&s(item, "name")) != key);
            Ok(())
        })
    }

    pub fn library(&self) -> Result<Value> {
        let favorites = self.read("favorites", json!([]))?;
        let mut favorites = favorites.as_array().context("收藏数据不是数组")?.clone();
        favorites.sort_by_key(|item| std::cmp::Reverse(item["addedAt"].as_u64().unwrap_or(0)));
        let history = self.read("history", json!([]))?;
        let mut history = history.as_array().context("历史数据不是数组")?.clone();
        history.sort_by_key(|item| std::cmp::Reverse(item["updatedAt"].as_u64().unwrap_or(0)));
        let mut groups = Vec::<Value>::new();
        let mut indices = HashMap::<String, usize>::new();
        for item in history {
            let key = normalize_history_name(&s(&item, "name"));
            if let Some(index) = indices.get(&key) {
                groups[*index]["items"]
                    .as_array_mut()
                    .expect("group items")
                    .push(item);
            } else {
                indices.insert(key.clone(), groups.len());
                groups.push(json!({"key":key,"name":item["name"],"pic":item["pic"],"updatedAt":item["updatedAt"],"items":[item]}));
            }
        }
        Ok(json!({"favorites":favorites,"history":groups}))
    }
}

fn validate_item(item: &Value) -> Result<()> {
    if !item.is_object() || s(item, "siteKey").is_empty() || s(item, "vodId").is_empty() {
        bail!("影片缺少站点或影片标识");
    }
    Ok(())
}

pub fn item_key(item: &Value) -> String {
    format!("{}::{}", s(item, "siteKey"), s(item, "vodId"))
}

pub fn normalize_history_name(name: &str) -> String {
    static PUNCTUATION: OnceLock<Regex> = OnceLock::new();
    let normalized = name.nfkc().collect::<String>().to_lowercase();
    let key = PUNCTUATION
        .get_or_init(|| Regex::new(r"[\s\p{P}\p{S}]").expect("constant regex"))
        .replace_all(&normalized, "")
        .to_string();
    if key.is_empty() {
        name.trim().to_lowercase()
    } else {
        key
    }
}

#[cfg(test)]
mod account_endpoint_tests {
    use super::*;
    use url::Url;

    #[test]
    fn official_account_endpoints_are_exact_and_provider_scoped() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path()).unwrap();
        for host in [
            "api.bilibili.com",
            "drive-pc.quark.cn",
            "pc-api.uc.cn",
            "api.aliyundrive.com",
            "auth.aliyundrive.com",
            "user.aliyundrive.com",
            "openapi.alipan.com",
            "open.aliyundrive.com",
            "www.123865.com",
            "pan.baidu.com",
            "d.pcs.baidu.com",
            "api.guangyapan.com",
            "account.guangyapan.com",
        ] {
            for address in [
                format!("https://{host}/"),
                format!("https://{host}:443/api?key=value"),
            ] {
                store
                    .authorize_account_endpoint(&Url::parse(&address).unwrap(), &[host])
                    .unwrap();
            }
        }
        for address in [
            "https://api.bilibili.com.attacker.invalid/",
            "https://api.bilibili.com:444/",
            "http://api.bilibili.com/",
            "https://user:password@api.bilibili.com/",
            "https://api.bilibili.com/#fragment",
            "https://www.bilibili.com/",
            "https://drive-pc.quark.cn/",
            "http://127.0.0.1:47651/",
        ] {
            assert!(
                store
                    .authorize_account_endpoint(
                        &Url::parse(address).unwrap(),
                        &["api.bilibili.com"]
                    )
                    .is_err(),
                "{address}"
            );
        }
    }

    #[test]
    fn loopback_account_grants_are_explicit_exact_and_not_persisted() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path()).unwrap();
        let trusted = Url::parse("http://127.0.0.1:47651/api?key=value").unwrap();
        assert!(
            store
                .authorize_account_endpoint(&trusted, &["api.bilibili.com"])
                .is_err()
        );
        store
            .allow_loopback_account_origin("http://127.0.0.1:47651")
            .unwrap();
        store
            .authorize_account_endpoint(&trusted, &["api.bilibili.com"])
            .unwrap();
        assert!(
            store
                .authorize_account_endpoint(
                    &Url::parse("http://127.0.0.1:47652/api").unwrap(),
                    &["api.bilibili.com"]
                )
                .is_err()
        );
        for raw in [
            "http://localhost:47651",
            "http://127.0.0.2:47651",
            "http://[::1]:47651",
            "https://127.0.0.1:47651",
            "http://127.0.0.1",
            "http://127.0.0.1:80",
            "http://127.0.0.1:0",
            "http://127.0.0.1:47651/path",
            "http://127.0.0.1:47651/?key=value",
            "http://127.0.0.1:47651/#fragment",
            "http://user:password@127.0.0.1:47651",
            "https://api.bilibili.com",
        ] {
            assert!(store.allow_loopback_account_origin(raw).is_err(), "{raw}");
        }
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
        let reopened = Store::open(folder.path()).unwrap();
        assert!(
            reopened
                .authorize_account_endpoint(&trusted, &["api.bilibili.com"])
                .is_err()
        );
    }
}
