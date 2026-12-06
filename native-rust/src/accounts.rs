use crate::{model::now, storage::Store};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::sync::Arc;

pub mod ali_oauth;
#[cfg(feature = "desktop")]
pub mod push_auth;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Ali,
    Quark,
    Uc,
    Baidu,
    Guangya,
    Pan123,
    Bili,
}

impl Provider {
    pub const ALL: [Self; 7] = [
        Self::Ali,
        Self::Quark,
        Self::Uc,
        Self::Baidu,
        Self::Guangya,
        Self::Bili,
        Self::Pan123,
    ];
    pub fn key(self) -> &'static str {
        match self {
            Self::Ali => "ali",
            Self::Quark => "quark",
            Self::Uc => "uc",
            Self::Baidu => "baidu",
            Self::Guangya => "guangya",
            Self::Pan123 => "pan123",
            Self::Bili => "bili",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Ali => "阿里云盘",
            Self::Quark => "夸克网盘",
            Self::Uc => "UC 网盘",
            Self::Baidu => "百度网盘",
            Self::Guangya => "光鸭网盘",
            Self::Pan123 => "123 云盘",
            Self::Bili => "哔哩哔哩",
        }
    }
    pub fn primary_field(self) -> &'static str {
        match self {
            Self::Ali => "refreshToken",
            Self::Guangya | Self::Pan123 => "accessToken",
            _ => "cookie",
        }
    }
    fn fields(self) -> &'static [&'static str] {
        if self == Self::Ali {
            &[
                "refreshToken",
                "accessToken",
                "tokenType",
                "expiresAt",
                "openAccessToken",
                "openRefreshToken",
                "openTokenType",
                "openExpiresAt",
                "defaultDriveId",
                "resourceDriveId",
                "clientId",
                "clientSecret",
                "redirectUri",
            ]
        } else if self == Self::Guangya {
            &[
                "accessToken",
                "refreshToken",
                "tokenType",
                "expiresAt",
                "clientId",
            ]
        } else if self == Self::Pan123 {
            &["accessToken"]
        } else {
            &["cookie"]
        }
    }
}

pub struct AccountStatus {
    pub provider: Provider,
    pub configured: bool,
    pub updated_at: u64,
}

pub struct AliApplication {
    pub client_id: String,
    pub redirect_uri: String,
    pub authorized: bool,
}

#[derive(Clone)]
pub struct Accounts {
    store: Arc<Store>,
}
impl Accounts {
    pub fn new(store: Arc<Store>) -> Self {
        Self { store }
    }
    fn values(&self) -> Result<Value> {
        let value = self.store.read("cloud-accounts", json!({}))?;
        ensure!(value.is_object(), "本地账号数据格式无效，原文件已保留");
        Ok(value)
    }
    pub fn statuses(&self) -> Result<Vec<AccountStatus>> {
        let values = self.values()?;
        Provider::ALL
            .into_iter()
            .map(|provider| {
                let value = &values[provider.key()];
                ensure!(value.is_null() || value.is_object(), "本地账号记录格式无效");
                Ok(AccountStatus {
                    provider,
                    configured: [provider.primary_field(), "accessToken", "openAccessToken"]
                        .iter()
                        .any(|key| value[*key].as_str().is_some_and(|value| !value.is_empty())),
                    updated_at: value["updatedAt"].as_u64().unwrap_or(0),
                })
            })
            .collect()
    }
    pub(crate) fn credentials(&self, provider: Provider) -> Result<Value> {
        let values = self.values()?;
        let value = &values[provider.key()];
        ensure!(value.is_null() || value.is_object(), "本地账号记录格式无效");
        Ok(if value.is_null() {
            json!({})
        } else {
            value.clone()
        })
    }
    pub fn set_primary(&self, provider: Provider, value: &str) -> Result<()> {
        self.set_primary_with_scope(provider, value, None)
    }
    #[cfg(feature = "desktop")]
    pub(crate) fn set_primary_scoped(
        &self,
        provider: Provider,
        value: &str,
        expected_scope: &str,
    ) -> Result<()> {
        self.set_primary_with_scope(provider, value, Some(expected_scope))
    }
    fn set_primary_with_scope(
        &self,
        provider: Provider,
        value: &str,
        expected_scope: Option<&str>,
    ) -> Result<()> {
        ensure!(!value.trim().is_empty(), "账号凭据不能为空");
        let mut patch = if provider == Provider::Guangya {
            guangya_primary(value)?
        } else {
            json!({provider.primary_field():value})
        };
        if provider == Provider::Ali {
            for field in [
                "accessToken",
                "tokenType",
                "openAccessToken",
                "openRefreshToken",
                "openTokenType",
                "defaultDriveId",
                "resourceDriveId",
            ] {
                patch[field] = Value::Null;
            }
            patch["expiresAt"] = Value::Null;
            patch["openExpiresAt"] = Value::Null;
        }
        self.apply(provider, &patch, expected_scope, true)
    }
    pub fn ali_application(&self) -> Result<AliApplication> {
        let credentials = self.credentials(Provider::Ali)?;
        Ok(AliApplication {
            client_id: credentials["clientId"].as_str().unwrap_or("").to_owned(),
            redirect_uri: credentials["redirectUri"].as_str().unwrap_or("").to_owned(),
            authorized: credentials["openAccessToken"]
                .as_str()
                .is_some_and(|token| !token.is_empty()),
        })
    }
    pub fn configure_ali_application(&self, client_id: &str, redirect_uri: &str) -> Result<()> {
        ensure!(
            !client_id.is_empty()
                && client_id.len() <= 256
                && !client_id.chars().any(char::is_whitespace)
                && !client_id.chars().any(char::is_control),
            "请填写你自己的官方应用 clientId"
        );
        ensure!(
            redirect_uri.len() <= 8192
                && !redirect_uri.chars().any(char::is_control)
                && !redirect_uri.contains('\\'),
            "Ali 回调地址无效"
        );
        let redirect = url::Url::parse(redirect_uri).context("Ali 回调地址无效")?;
        ensure!(
            redirect.scheme() == "http"
                && redirect.host_str() == Some("127.0.0.1")
                && redirect.port().is_some_and(|port| port > 0)
                && redirect.username().is_empty()
                && redirect.password().is_none()
                && redirect.query().is_none()
                && redirect.fragment().is_none(),
            "Ali 桌面回调需要应用已登记的 http://127.0.0.1:明确端口/路径"
        );
        let previous = self.ali_application()?;
        if previous.client_id == client_id && previous.redirect_uri == redirect.as_str() {
            return Ok(());
        }
        self.apply(Provider::Ali,&json!({"clientId":client_id,"redirectUri":redirect.as_str(),"openAccessToken":null,"openRefreshToken":null,"openTokenType":null,"openExpiresAt":null}),None,true)
    }
    #[cfg(test)]
    fn update(&self, provider: Provider, patch: &Value) -> Result<()> {
        self.apply(provider, patch, None, false)
    }
    pub(crate) fn scope(&self, provider: Provider) -> Result<String> {
        self.store.update("cloud-accounts", json!({}), |values| {
            let record = values
                .as_object_mut()
                .context("本地账号数据格式无效，原文件已保留")?
                .entry(provider.key())
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .context("本地账号记录格式无效")?;
            let scope = record
                .entry("accountScope")
                .or_insert_with(|| json!(uuid::Uuid::new_v4().to_string()));
            let scope = scope.as_str().context("本地账号标识格式无效")?;
            ensure!(
                uuid::Uuid::parse_str(scope).is_ok_and(|id| id.to_string() == scope),
                "本地账号标识格式无效"
            );
            Ok(scope.to_owned())
        })
    }
    pub(crate) fn update_scoped(
        &self,
        provider: Provider,
        expected_scope: &str,
        patch: &Value,
    ) -> Result<()> {
        self.apply(provider, patch, Some(expected_scope), false)
    }
    pub(crate) fn matches_scope(&self, provider: Provider, expected_scope: &str) -> Result<bool> {
        Ok(self.existing_scope(provider)?.as_deref() == Some(expected_scope))
    }
    /// Publication must share the account write lock so clearing cannot race it.
    /// The operation must not call back into Store or Accounts.
    pub(crate) fn with_scope<T>(
        &self,
        provider: Provider,
        expected_scope: &str,
        operation: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        ensure!(
            uuid::Uuid::parse_str(expected_scope).is_ok_and(|id| id.to_string() == expected_scope),
            "本地账号标识格式无效"
        );
        self.store.inspect("cloud-accounts", json!({}), |values| {
            let root = values
                .as_object()
                .context("本地账号数据格式无效，原文件已保留")?;
            let record = root.get(provider.key());
            ensure!(record.is_none_or(Value::is_object), "本地账号记录格式无效");
            ensure!(
                record
                    .and_then(|record| record.get("accountScope"))
                    .and_then(Value::as_str)
                    == Some(expected_scope),
                "账号已清除或切换，旧请求结果未保存"
            );
            operation()
        })
    }
    pub(crate) fn existing_scope(&self, provider: Provider) -> Result<Option<String>> {
        let credentials = self.credentials(provider)?;
        let Some(value) = credentials.get("accountScope") else {
            return Ok(None);
        };
        let scope = value.as_str().context("本地账号标识格式无效")?;
        ensure!(
            uuid::Uuid::parse_str(scope).is_ok_and(|id| id.to_string() == scope),
            "本地账号标识格式无效"
        );
        Ok(Some(scope.to_owned()))
    }
    fn apply(
        &self,
        provider: Provider,
        patch: &Value,
        expected_scope: Option<&str>,
        rotate_scope: bool,
    ) -> Result<()> {
        let patch = patch.as_object().context("账号更新必须为对象")?;
        for (key, value) in patch {
            ensure!(
                provider.fields().contains(&key.as_str()),
                "账号更新包含未知字段"
            );
            if value.is_null() {
                continue;
            }
            if matches!(key.as_str(), "expiresAt" | "openExpiresAt") {
                ensure!(value.as_u64().is_some(), "账号有效期必须为非负毫秒时间戳");
            } else {
                let text = value.as_str().context("账号字段必须为文本")?;
                ensure!(
                    text.len() <= 64 * 1024 && !text.chars().any(char::is_control),
                    "账号字段过长或含控制字符"
                );
                if key == "redirectUri" && !text.is_empty() {
                    let url = url::Url::parse(text).context("OAuth 回调地址无效")?;
                    ensure!(
                        matches!(url.scheme(), "http" | "https")
                            && url.host_str().is_some()
                            && url.username().is_empty()
                            && url.password().is_none()
                            && url.fragment().is_none(),
                        "OAuth 回调需要无凭据 HTTP(S) 地址"
                    );
                }
            }
        }
        self.store.update("cloud-accounts", json!({}), |values| {
            let root = values
                .as_object_mut()
                .context("本地账号数据格式无效，原文件已保留")?;
            if let Some(scope) = expected_scope {
                ensure!(
                    root.get(provider.key())
                        .and_then(|record| record.get("accountScope"))
                        .and_then(Value::as_str)
                        == Some(scope),
                    "账号已清除或切换，旧请求结果未保存"
                );
            }
            let record = root
                .entry(provider.key())
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .context("本地账号记录格式无效")?;
            if rotate_scope || !record.contains_key("accountScope") {
                record.insert(
                    "accountScope".to_owned(),
                    json!(uuid::Uuid::new_v4().to_string()),
                );
            }
            for (key, value) in patch {
                if value.is_null() {
                    record.remove(key);
                } else {
                    record.insert(key.clone(), value.clone());
                }
            }
            record.insert("updatedAt".to_owned(), json!(now()));
            Ok(())
        })
    }
    pub fn clear(&self, provider: Provider) -> Result<()> {
        self.store.update("cloud-accounts", json!({}), |values| {
            values
                .as_object_mut()
                .context("本地账号数据格式无效，原文件已保留")?
                .remove(provider.key());
            Ok(())
        })
    }
}

fn guangya_primary(value: &str) -> Result<Value> {
    ensure!(value.len() <= 64 * 1024, "光鸭授权内容超过预算");
    let value = value.trim();
    let mut patch = json!({"accessToken":null,"refreshToken":null,"tokenType":"Bearer","expiresAt":null,"clientId":null});
    if !value.starts_with('{') {
        ensure!(
            !value.is_empty() && !value.chars().any(char::is_whitespace),
            "光鸭 Access Token 无效"
        );
        patch["accessToken"] = json!(value);
        return Ok(patch);
    }
    let object: Value =
        serde_json::from_str(value).map_err(|_| anyhow::anyhow!("光鸭 OAuth JSON 格式无效"))?;
    let object = object.as_object().context("光鸭 OAuth JSON 必须为对象")?;
    ensure!(
        object.keys().all(|key| matches!(
            key.as_str(),
            "access_token" | "refresh_token" | "token_type" | "expires_in" | "client_id"
        )),
        "光鸭 OAuth JSON 含未知字段"
    );
    for (input, output) in [
        ("access_token", "accessToken"),
        ("refresh_token", "refreshToken"),
        ("client_id", "clientId"),
    ] {
        if let Some(value) = object.get(input) {
            let value = value.as_str().context("光鸭 OAuth 字段必须为文本")?;
            ensure!(
                !value.is_empty() && !value.chars().any(char::is_whitespace),
                "光鸭 OAuth 字段无效"
            );
            patch[output] = json!(value);
        }
    }
    ensure!(
        patch["accessToken"].is_string(),
        "光鸭 OAuth JSON 缺少 access_token"
    );
    if let Some(token_type) = object.get("token_type") {
        ensure!(
            token_type
                .as_str()
                .is_some_and(|value| value.eq_ignore_ascii_case("Bearer")),
            "光鸭 OAuth token_type 必须为 Bearer"
        );
    }
    if let Some(expires) = object.get("expires_in") {
        let expires = expires
            .as_u64()
            .context("光鸭 OAuth expires_in 必须为非负秒数")?;
        let expires = expires
            .checked_mul(1000)
            .and_then(|expires| now().checked_add(expires))
            .context("光鸭 OAuth 有效期超出范围")?;
        patch["expiresAt"] = json!(expires);
    }
    Ok(patch)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn repository() -> (tempfile::TempDir, Accounts) {
        let folder = tempfile::tempdir().unwrap();
        let accounts = Accounts::new(Arc::new(Store::open(folder.path()).unwrap()));
        (folder, accounts)
    }
    #[test]
    fn pan123_uses_only_access_token_and_rotates_its_own_scope() {
        let (_folder, accounts) = repository();
        accounts
            .set_primary(Provider::Pan123, "first-private")
            .unwrap();
        accounts.set_primary(Provider::Uc, "uc-private").unwrap();
        let first = accounts.scope(Provider::Pan123).unwrap();
        let saved = accounts.credentials(Provider::Pan123).unwrap();
        assert_eq!(saved["accessToken"], "first-private");
        assert!(saved["cookie"].is_null());
        for patch in [json!({"cookie":"wrong"}), json!({"refreshToken":"wrong"})] {
            assert!(accounts.update(Provider::Pan123, &patch).is_err());
        }
        accounts
            .set_primary(Provider::Pan123, "second-private")
            .unwrap();
        assert_ne!(accounts.scope(Provider::Pan123).unwrap(), first);
        assert!(!accounts.matches_scope(Provider::Pan123, &first).unwrap());
        accounts.clear(Provider::Pan123).unwrap();
        assert!(
            !accounts
                .statuses()
                .unwrap()
                .iter()
                .any(|row| row.provider == Provider::Pan123 && row.configured)
        );
        assert_eq!(
            accounts.credentials(Provider::Uc).unwrap()["cookie"],
            "uc-private"
        );
    }

    #[test]
    fn scope_guard_is_read_only_and_never_runs_for_stale_accounts() {
        let (folder, accounts) = repository();
        let scope = accounts.scope(Provider::Quark).unwrap();
        let path = folder.path().join("cloud-accounts.json");
        let before = std::fs::read(&path).unwrap();
        assert_eq!(
            accounts
                .with_scope(Provider::Quark, &scope, || Ok(42))
                .unwrap(),
            42
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let mut invoked = false;
        assert!(
            accounts
                .with_scope(Provider::Uc, &scope, || {
                    invoked = true;
                    Ok(())
                })
                .is_err()
        );
        assert!(!invoked);
        accounts.clear(Provider::Quark).unwrap();
        let cleared = std::fs::read(&path).unwrap();
        assert!(
            accounts
                .with_scope(Provider::Quark, &scope, || {
                    invoked = true;
                    Ok(())
                })
                .is_err()
        );
        assert!(!invoked);
        assert_eq!(std::fs::read(path).unwrap(), cleared);
    }

    #[test]
    fn scope_guard_serializes_publication_with_account_clear() {
        use std::{sync::mpsc, time::Duration};
        let (_folder, accounts) = repository();
        let store = accounts.store.clone();
        let scope = accounts.scope(Provider::Quark).unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (cleared_tx, cleared_rx) = mpsc::channel();
        std::thread::scope(|threads| {
            let guarded = &accounts;
            let expected = &scope;
            let publication = threads.spawn(move || {
                guarded.with_scope(Provider::Quark, expected, || {
                    entered_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    Ok(())
                })
            });
            entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let clearing = threads.spawn(move || {
                let result = Accounts::new(store).clear(Provider::Quark);
                cleared_tx.send(()).unwrap();
                result
            });
            assert!(matches!(
                cleared_rx.recv_timeout(Duration::from_millis(50)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            release_tx.send(()).unwrap();
            publication.join().unwrap().unwrap();
            clearing.join().unwrap().unwrap();
        });
        assert!(!accounts.matches_scope(Provider::Quark, &scope).unwrap());
    }
    #[test]
    fn guangya_primary_uses_oauth_fields_and_rotates_scope_without_stale_tokens() {
        let (_folder, accounts) = repository();
        accounts.set_primary(Provider::Guangya, r#"{"access_token":"first-private","refresh_token":"refresh-private","token_type":"Bearer","expires_in":3600,"client_id":"own-client"}"#).unwrap();
        let first = accounts.scope(Provider::Guangya).unwrap();
        let saved = accounts.credentials(Provider::Guangya).unwrap();
        assert_eq!(saved["accessToken"], "first-private");
        assert_eq!(saved["refreshToken"], "refresh-private");
        assert_eq!(saved["tokenType"], "Bearer");
        assert_eq!(saved["clientId"], "own-client");
        assert!(saved["expiresAt"].as_u64().unwrap() > now());
        assert!(saved["cookie"].is_null());
        accounts
            .set_primary(Provider::Guangya, "second-private")
            .unwrap();
        let saved = accounts.credentials(Provider::Guangya).unwrap();
        assert_eq!(saved["accessToken"], "second-private");
        assert!(saved["refreshToken"].is_null());
        assert!(saved["expiresAt"].is_null());
        assert!(saved["clientId"].is_null());
        assert_ne!(accounts.scope(Provider::Guangya).unwrap(), first);
        for invalid in [
            r#"{"refresh_token":"private"}"#,
            r#"{"access_token":12}"#,
            r#"{"access_token":"private","unknown":true}"#,
            r#"{"access_token":"private","expires_in":-1}"#,
            r#"{"access_token":"private","token_type":"Basic"}"#,
        ] {
            let before = accounts.values().unwrap();
            let error = accounts
                .set_primary(Provider::Guangya, invalid)
                .unwrap_err();
            assert!(!format!("{error:#}").contains("private"));
            assert_eq!(accounts.values().unwrap(), before);
        }
    }

    #[test]
    fn setting_and_clearing_credentials_preserves_other_accounts_and_unknown_data() {
        let (folder, accounts) = repository();
        accounts
            .store
            .write(
                "cloud-accounts",
                &json!({"future":{"keep":true},"ali":{"custom":"keep"}}),
            )
            .unwrap();
        accounts
            .set_primary(Provider::Quark, "session=quark")
            .unwrap();
        accounts.set_primary(Provider::Ali, "ali-refresh").unwrap();
        accounts
            .update(
                Provider::Ali,
                &json!({"accessToken":"ali-access","expiresAt":1234}),
            )
            .unwrap();
        assert_eq!(
            accounts.credentials(Provider::Ali).unwrap()["accessToken"],
            "ali-access"
        );
        accounts
            .set_primary(Provider::Ali, "rotated-refresh")
            .unwrap();
        assert!(accounts.credentials(Provider::Ali).unwrap()["accessToken"].is_null());
        assert_eq!(
            accounts.credentials(Provider::Ali).unwrap()["custom"],
            "keep"
        );
        accounts.clear(Provider::Ali).unwrap();
        let stored = Store::open(folder.path())
            .unwrap()
            .read("cloud-accounts", Value::Null)
            .unwrap();
        assert!(stored["ali"].is_null());
        assert_eq!(stored["quark"]["cookie"], "session=quark");
        assert_eq!(stored["future"]["keep"], true);
        assert_eq!(
            accounts
                .statuses()
                .unwrap()
                .iter()
                .filter(|value| value.configured)
                .count(),
            1
        );
    }
    #[test]
    fn invalid_updates_are_atomic_and_errors_do_not_echo_secret_values() {
        let (_folder, accounts) = repository();
        accounts
            .set_primary(Provider::Bili, "session=original")
            .unwrap();
        let before = accounts.values().unwrap();
        for patch in [
            json!({"cookie":"private\r\nInjected: value"}),
            json!({"cookie":123}),
            json!({"unknown":"private"}),
            json!({"cookie":"x".repeat(65537)}),
        ] {
            let error = accounts.update(Provider::Bili, &patch).unwrap_err();
            assert!(!error.to_string().contains("private"));
            assert_eq!(accounts.values().unwrap(), before);
        }
        assert!(accounts.set_primary(Provider::Bili, "  ").is_err());
        assert!(
            accounts
                .update(Provider::Ali, &json!({"expiresAt":-1}))
                .is_err()
        );
        assert!(
            accounts
                .update(
                    Provider::Ali,
                    &json!({"redirectUri":"https://user:secret@source.invalid/callback"})
                )
                .is_err()
        );
    }
    #[test]
    fn malformed_existing_accounts_are_not_replaced_and_statuses_contain_no_credentials() {
        let (_folder, accounts) = repository();
        accounts
            .store
            .write("cloud-accounts", &json!(["private"]))
            .unwrap();
        assert!(accounts.set_primary(Provider::Bili, "session=new").is_err());
        assert_eq!(
            accounts.store.read("cloud-accounts", Value::Null).unwrap(),
            json!(["private"])
        );
        assert!(accounts.statuses().is_err());
    }
    #[test]
    fn account_scope_survives_token_rotation_but_invalidates_inflight_old_accounts() {
        let (_folder, accounts) = repository();
        accounts
            .set_primary(Provider::Ali, "first-refresh")
            .unwrap();
        let first = accounts.scope(Provider::Ali).unwrap();
        accounts.update_scoped(Provider::Ali, &first, &json!({"refreshToken":"rotated-refresh","openAccessToken":"open-private","openExpiresAt":42})).unwrap();
        assert_eq!(accounts.scope(Provider::Ali).unwrap(), first);
        assert!(
            accounts
                .update(Provider::Ali, &json!({"accountScope":"injected"}))
                .is_err()
        );
        accounts
            .set_primary(Provider::Ali, "second-account")
            .unwrap();
        let second = accounts.scope(Provider::Ali).unwrap();
        assert_ne!(first, second);
        assert!(accounts.credentials(Provider::Ali).unwrap()["openAccessToken"].is_null());
        assert!(
            accounts
                .update_scoped(
                    Provider::Ali,
                    &first,
                    &json!({"accessToken":"stale-private"})
                )
                .is_err()
        );
        accounts.clear(Provider::Ali).unwrap();
        let cleared = accounts.values().unwrap();
        assert!(!accounts.matches_scope(Provider::Ali, &second).unwrap());
        assert_eq!(accounts.values().unwrap(), cleared);
        assert!(
            accounts
                .update_scoped(
                    Provider::Ali,
                    &second,
                    &json!({"accessToken":"stale-private"})
                )
                .is_err()
        );
        assert_eq!(accounts.credentials(Provider::Ali).unwrap(), json!({}));
        assert_ne!(accounts.scope(Provider::Ali).unwrap(), second);
    }

    #[test]
    fn official_application_changes_invalidate_open_tokens_but_preserve_primary_account() {
        let (_folder, accounts) = repository();
        accounts
            .set_primary(Provider::Ali, "primary-private")
            .unwrap();
        accounts
            .configure_ali_application("own-client", "http://127.0.0.1:18421/callback")
            .unwrap();
        let first = accounts.scope(Provider::Ali).unwrap();
        accounts
            .update_scoped(
                Provider::Ali,
                &first,
                &json!({"openAccessToken":"open-private","openRefreshToken":"rotate-private"}),
            )
            .unwrap();
        accounts
            .configure_ali_application("own-client", "http://127.0.0.1:18421/callback")
            .unwrap();
        assert_eq!(accounts.scope(Provider::Ali).unwrap(), first);
        assert!(accounts.ali_application().unwrap().authorized);
        for redirect in [
            "https://127.0.0.1:18421/callback",
            "http://localhost:18421/callback",
            "http://127.0.0.1/callback",
            "http://127.0.0.1:18421/callback?code=private",
            "file:///private",
        ] {
            assert!(
                accounts
                    .configure_ali_application("own-client", redirect)
                    .is_err()
            );
        }
        assert_eq!(accounts.scope(Provider::Ali).unwrap(), first);
        accounts
            .configure_ali_application("replacement-client", "http://127.0.0.1:18421/callback")
            .unwrap();
        assert_ne!(accounts.scope(Provider::Ali).unwrap(), first);
        assert!(!accounts.ali_application().unwrap().authorized);
        let credentials = accounts.credentials(Provider::Ali).unwrap();
        assert_eq!(credentials["refreshToken"], "primary-private");
        assert!(credentials["openRefreshToken"].is_null());
    }
}
