// Independently translated from the installed exact Hxq DEX.
// Cached artifact SHA-256: e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
use super::*;
use std::collections::HashSet;
mod catalogue;
mod constants;
mod crypto;
mod detail;
mod hls;
mod playback;
pub(super) use hls::transform_hls;
pub(super) const DEFAULT_ROOT: &str = constants::API_ROOT;
const MAX_ITEMS: usize = 20_000;
const MAX_FIELD: usize = 8192;
const MAX_CACHES: usize = 64;

#[derive(Clone)]
struct Vod {
    id: String,
    name: String,
    pic: String,
    remarks: String,
    updated: i64,
    fans: i32,
    rank: i32,
}
impl Vod {
    fn dto(&self) -> Value {
        json!({"vod_id":self.id,"vod_name":self.name,"vod_pic":self.pic,"vod_remarks":self.remarks})
    }
}
struct Episode {
    id: String,
    serial: i32,
    title: String,
    blocked: bool,
}
struct Config {
    refer: String,
    auth_token: String,
    auth_uid: String,
    use_proxy: bool,
    split_parts: bool,
    sq: String,
}
struct State {
    config: Config,
    identity: crypto::Identity,
    carriers: Vec<String>,
    catalogue: HashMap<String, Vec<Vod>>,
    playback: HashMap<String, Vec<String>>,
    ranks: Option<Vec<(i32, String)>>,
}
pub(super) struct Hxq {
    root: Url,
    state: Mutex<State>,
}
struct Session<'a, 'r> {
    root: &'a Url,
    state: &'a mut State,
    request: &'a mut Request<'r>,
}
impl Hxq {
    pub fn new(site: &Value) -> Result<Self> {
        let raw = &site["ext"];
        if raw.to_string().len() > 64 * 1024 {
            bail!("Hxq ext 超过大小预算");
        }
        let ext = if raw.is_object() {
            raw.clone()
        } else if let Some(raw) = raw.as_str().filter(|s| s.trim_start().starts_with('{')) {
            serde_json::from_str(raw).context("Hxq ext 不是合法 JSON")?
        } else if raw.is_null() || raw.is_string() {
            json!({})
        } else {
            bail!("Hxq ext 必须为对象或字符串")
        };
        if !ext.is_object() {
            bail!("Hxq ext 必须为 JSON 对象");
        }
        for field in [
            "uid",
            "said",
            "refer",
            "rpc",
            "auth-token",
            "auth_token",
            "auth-uid",
            "auth_uid",
            "carrier",
        ] {
            if let Some(value) = ext.get(field).filter(|v| !v.is_null()) {
                checked(
                    value
                        .as_str()
                        .with_context(|| format!("Hxq 配置字段 {field} 必须为字符串"))?,
                )?;
            }
        }
        let uid = field(&ext, "uid")?;
        let said = field(&ext, "said")?;
        let identity = crypto::Identity::new(&uid, &said)?;
        let mut carriers = Vec::new();
        let custom = field(&ext, "carrier")?;
        if !custom.is_empty() {
            carriers.push(custom);
        }
        for id in constants::CARRIERS {
            if !carriers.iter().any(|s| s == id) {
                carriers.push(id.to_owned());
            }
        }
        let refer = field(&ext, "refer")?;
        let sq = field(&ext, "sq")?;
        let config = Config {
            refer: if refer.is_empty() {
                constants::REFER.to_owned()
            } else {
                refer
            },
            auth_token: first(&ext, &["auth-token", "auth_token"])?,
            auth_uid: first(&ext, &["auth-uid", "auth_uid"])?,
            use_proxy: config_bool(&ext, "use_proxy", true)?,
            split_parts: config_bool(&ext, "split_parts", true)?,
            sq: if sq.is_empty() { "10".to_owned() } else { sq },
        };
        Ok(Self {
            root: base_url(site, "baseUrl", DEFAULT_ROOT)?,
            state: Mutex::new(State {
                config,
                identity,
                carriers,
                catalogue: HashMap::new(),
                playback: HashMap::new(),
                ranks: None,
            }),
        })
    }
}
impl State {
    fn cached(&self, key: &str) -> Option<Vec<Vod>> {
        self.catalogue.get(key).cloned()
    }
    fn cache(&mut self, key: String, items: &[Vod]) -> Result<()> {
        limit(items.len())?;
        if self.catalogue.len() >= MAX_CACHES {
            self.catalogue.clear();
        }
        self.catalogue.insert(key, items.to_vec());
        Ok(())
    }
    fn add_carriers(&mut self, episodes: &[Episode]) -> Result<()> {
        let mut ids = episodes
            .iter()
            .filter(|e| !e.blocked && !e.id.is_empty())
            .map(|e| e.id.clone())
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return Ok(());
        }
        ids.extend(self.carriers.iter().cloned());
        let mut seen = HashSet::new();
        ids.retain(|id| seen.insert(id.clone()));
        limit(ids.len())?;
        self.carriers = ids;
        Ok(())
    }
}
impl Session<'_, '_> {
    fn address(&self, path: &str, params: &[(String, String)]) -> Result<Url> {
        let mut url = self
            .root
            .join(path.trim_start_matches('/'))
            .context("Hxq API 地址无效")?;
        if url.origin() != self.root.origin() {
            bail!("Hxq API 地址越过源站点");
        }
        if !params.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(params.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        }
        Ok(url)
    }
    async fn api(
        &mut self,
        path: &str,
        params: &[(String, String)],
        signed: bool,
        decrypt: bool,
    ) -> Result<Value> {
        if signed && !self.state.identity.configured {
            let headers = self
                .state
                .identity
                .headers(&self.state.config.auth_token, &self.state.config.auth_uid)?;
            let address = self.address("/api/common/configs", &[])?;
            self.request
                .json(address, &headers)
                .await
                .context("Hxq 会话初始化失败")?;
            self.state.identity.configured = true;
        }
        let headers = if signed {
            self.state
                .identity
                .headers(&self.state.config.auth_token, &self.state.config.auth_uid)?
        } else {
            crypto::api_headers()
        };
        let address = self.address(path, params)?;
        let result = self
            .request
            .json(address, &headers)
            .await
            .context("Hxq API 请求失败")?;
        if !result.is_object() {
            bail!("Hxq API 响应必须为对象");
        }
        if decrypt {
            crypto::decrypt_response(result, &self.state.identity)
        } else {
            Ok(result)
        }
    }
}
impl SourceAdapter for Hxq {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            let mut state = self.state.lock().await;
            let mut session = Session {
                root: &self.root,
                state: &mut state,
                request,
            };
            match method {
                "home" => session.home().await,
                "homeVideo" => session.home_video().await,
                "category" => session.category(params).await,
                "search" => session.search(params).await,
                "detail" => session.detail(params).await,
                "player" => session.player(params).await,
                _ => bail!("Hxq 不支持此能力"),
            }
        })
    }
}
fn checked(raw: &str) -> Result<&str> {
    if raw.len() > MAX_FIELD || raw.chars().any(char::is_control) {
        bail!("Hxq 字段无效或超过大小预算");
    }
    Ok(raw)
}
fn field(value: &Value, key: &str) -> Result<String> {
    let result = match value.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(_) | Value::Number(_)) => value[key].to_string(),
        Some(_) => bail!("Hxq 字段 {key} 必须为标量"),
    };
    Ok(checked(&result)?.to_owned())
}
fn first(value: &Value, keys: &[&str]) -> Result<String> {
    for key in keys {
        let raw = field(value, key)?;
        if !raw.is_empty() && raw != "null" {
            return Ok(raw);
        }
    }
    Ok(String::new())
}
fn integer(value: &Value, key: &str, default: i64) -> i64 {
    value
        .get(key)
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .unwrap_or(default)
}
fn boolean(value: &Value, key: &str) -> bool {
    value.get(key).is_some_and(|v| {
        v.as_bool()
            .unwrap_or_else(|| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("true")))
    })
}
fn config_bool(value: &Value, key: &str, default: bool) -> Result<bool> {
    let s = field(value, key)?;
    match s.to_ascii_lowercase().as_str() {
        "" => Ok(default),
        "false" | "0" => Ok(false),
        "true" | "1" => Ok(true),
        _ => bail!("Hxq 配置字段 {key} 必须为布尔值或 0/1"),
    }
}
fn array<'a>(value: &'a Value, key: &str) -> Result<&'a [Value]> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(a)) => {
            limit(a.len())?;
            Ok(a)
        }
        _ => bail!("Hxq 字段 {key} 必须为数组"),
    }
}
fn limit(count: usize) -> Result<()> {
    if count > MAX_ITEMS {
        bail!("Hxq 项目数量超过大小预算");
    }
    Ok(())
}
fn pagination(params: &Value) -> usize {
    params
        .get("pg")
        .or_else(|| params.get("page"))
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        })
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(1)
        .clamp(1, 100_000)
}
fn all(raw: &str) -> bool {
    matches!(raw, "" | "-1" | "全部" | "all" | "None")
}
fn clean_label(raw: &str) -> String {
    raw.chars()
        .map(|c| if matches!(c, '$' | '#') { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}
fn page_result(
    items: &[Vod],
    page: usize,
    limit: usize,
    more: bool,
    total: Option<usize>,
) -> Value {
    let pagecount =
        total
            .map(|n| n.div_ceil(limit).max(1))
            .unwrap_or(if more { page + 1 } else { page });
    json!({"list":items.iter().map(Vod::dto).collect::<Vec<_>>(),"page":page,"pagecount":pagecount,"limit":limit,"total":total.unwrap_or(items.len())})
}
fn local_page(items: &[Vod], page: usize, limit: usize) -> Value {
    let start = (page - 1).saturating_mul(limit).min(items.len());
    let end = start.saturating_add(limit).min(items.len());
    page_result(
        &items[start..end],
        page,
        limit,
        end < items.len(),
        Some(items.len()),
    )
}
fn sort_updated(items: &mut [Vod]) {
    items.sort_by_key(|item| std::cmp::Reverse(item.updated));
}
fn merge_items(groups: Vec<Vec<Vod>>) -> Result<Vec<Vod>> {
    let mut positions = HashMap::<String, usize>::new();
    let mut merged = Vec::<Vod>::new();
    for item in groups.into_iter().flatten() {
        if let Some(&at) = positions.get(&item.id) {
            if item.updated > merged[at].updated {
                merged[at] = item;
            }
        } else {
            positions.insert(item.id.clone(), merged.len());
            merged.push(item);
            limit(merged.len())?;
        }
    }
    sort_updated(&mut merged);
    Ok(merged)
}
