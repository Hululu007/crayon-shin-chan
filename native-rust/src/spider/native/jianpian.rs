// Independently translated from the exact installed Jianpian DEX in JAR SHA-256
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::{collections::BTreeMap, time::Instant};
mod p2p;
mod xg;
pub(crate) use p2p::P2pReader as JianpianReader;

pub(super) const DEFAULT_DISCOVERY: &str =
    "https://dns.alidns.com/resolve?name=swrdsfeiujo25sw.cc&type=TXT";
const UA: &str = "Mozilla/5.0 (Linux; Android 11; Redmi K30 Pro Zoom Edition Build/RKQ1.200826.002; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/90.0.4430.210 Mobile Safari/537.36;webank/h5face;webank/1.0;netType:NETWORK_WIFI;appVersion:416;packageName:com.jp3.xg3";
const MAX_ITEMS: usize = 20_000;
const MAX_FIELD: usize = 8192;
const MAX_TOKEN: usize = 64 * 1024;
const DETAIL_TOKEN: &str = "jianpian:";
const PLAY_TOKEN: &str = "jianpian-play:";
const MAX_XG_RESOURCES: usize = 128;
const XG_RESOURCE_TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Clone)]
enum XgTransport {
    Http(xg::Mirror),
    P2p(p2p::FileMetadata),
}

#[derive(Clone)]
struct XgResource {
    key: String,
    transport: XgTransport,
    size: u64,
    last_used: Instant,
}
impl XgResource {
    fn media(&self) -> Value {
        match &self.transport {
            XgTransport::Http(mirror) => {
                let mut headers = json!({"Accept-Encoding":"identity"});
                if let Some(referer) = &mirror.referer {
                    headers["Referer"] = json!(referer);
                }
                json!({"url":mirror.url.as_str(),"header":headers,"size":self.size})
            }
            XgTransport::P2p(_) => json!({"jianpianP2p":true,"size":self.size}),
        }
    }
}

fn xg_target(target: &Value) -> Result<String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Target {
        kind: String,
        id: String,
    }
    let target: Target =
        serde_json::from_value(target.clone()).context("Jianpian xg 媒体目标无效")?;
    anyhow::ensure!(
        target.kind == "xg"
            && uuid::Uuid::parse_str(&target.id).is_ok_and(|id| id.to_string() == target.id),
        "Jianpian xg 媒体标识无效"
    );
    Ok(target.id)
}
#[derive(Default)]
struct XgResources {
    entries: HashMap<String, XgResource>,
    by_key: HashMap<String, String>,
}
impl XgResources {
    fn prune(&mut self) {
        self.entries
            .retain(|_, resource| resource.last_used.elapsed() < XG_RESOURCE_TTL);
        let entries = &self.entries;
        self.by_key.retain(|_, id| entries.contains_key(id));
    }
    fn get(&mut self, id: &str) -> Option<XgResource> {
        self.prune();
        let resource = self.entries.get_mut(id)?;
        resource.last_used = Instant::now();
        Some(resource.clone())
    }
    fn insert(&mut self, mut resource: XgResource) -> String {
        self.prune();
        resource.last_used = Instant::now();
        let id = if let Some(id) = self.by_key.get(&resource.key) {
            id.clone()
        } else {
            if self.entries.len() >= MAX_XG_RESOURCES {
                let oldest = self
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_used)
                    .map(|(id, entry)| (id.clone(), entry.key.clone()));
                if let Some((id, key)) = oldest {
                    self.entries.remove(&id);
                    self.by_key.remove(&key);
                }
            }
            let id = uuid::Uuid::new_v4().to_string();
            self.by_key.insert(resource.key.clone(), id.clone());
            id
        };
        self.entries.insert(id.clone(), resource);
        id
    }
    fn refresh(&mut self, id: &str, mut resource: XgResource) -> Result<()> {
        self.prune();
        // A pending lookup cannot revive a context evicted by another playback.
        let registered = self
            .entries
            .get_mut(id)
            .context("Jianpian xg 媒体上下文已失效，请重新解析播放")?;
        anyhow::ensure!(
            registered.key == resource.key,
            "Jianpian xg 媒体上下文不匹配"
        );
        resource.last_used = Instant::now();
        *registered = resource;
        Ok(())
    }
}

pub(super) fn configured_root(site: &Value) -> Result<String> {
    let raw = match site.get("ext") {
        None | Some(Value::Null) => "",
        Some(Value::String(raw)) => raw,
        _ => bail!("Jianpian ext 必须为根地址字符串"),
    };
    if raw.len() > MAX_FIELD {
        bail!("Jianpian 根地址过长");
    }
    if raw.trim().is_empty() {
        Ok(DEFAULT_DISCOVERY.to_owned())
    } else {
        Ok(root_url(raw)?.to_string())
    }
}
fn root_url(raw: &str) -> Result<Url> {
    let raw = raw.trim().trim_end_matches('/');
    if raw.is_empty() || raw.len() > MAX_FIELD {
        bail!("Jianpian 根地址为空或过长");
    }
    let address = if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.to_owned()
    } else {
        format!("https://{raw}")
    };
    let mut url = Url::parse(&address).context("Jianpian 根地址格式无效")?;
    validate_url(&url)?;
    if url.query().is_some() || url.fragment().is_some() {
        bail!("Jianpian 根地址不能带查询参数或片段");
    }
    if !url.path().ends_with('/') {
        url.set_path(&format!("{}/", url.path()));
    }
    Ok(url)
}

#[derive(Clone)]
struct Roots {
    api: Url,
    images: Url,
}
#[derive(Default)]
struct DanmakuCache {
    entries: HashMap<String, (String, String, u128)>,
    order: BTreeMap<u128, String>,
    next: u128,
}
impl DanmakuCache {
    fn insert(&mut self, url: String, title: String, index: String) {
        if let Some((_, _, stamp)) = self.entries.remove(&url) {
            self.order.remove(&stamp);
        }
        self.next += 1;
        self.order.insert(self.next, url.clone());
        self.entries.insert(url, (title, index, self.next));
        // merge/o/a is an access-ordered LinkedHashMap capped at 6000 entries.
        if self.entries.len() > 6000
            && let Some((_, url)) = self.order.pop_first()
        {
            self.entries.remove(&url);
        }
    }
    fn get(&mut self, url: &str) -> Option<(String, String)> {
        let (title, index, stamp) = self.entries.get(url)?.clone();
        self.order.remove(&stamp);
        self.next += 1;
        self.order.insert(self.next, url.to_owned());
        self.entries.get_mut(url)?.2 = self.next;
        Some((title, index))
    }
}

pub(super) struct Jianpian {
    candidate: Option<Url>,
    discovery: Url,
    roots: Mutex<Option<Roots>>,
    danmaku: Mutex<DanmakuCache>,
    p2s: Vec<Url>,
    xg: Mutex<XgResources>,
}
impl Jianpian {
    pub fn new(site: &Value) -> Result<Self> {
        let ext = configured_root(site)?;
        let base = s(&site["native"], "baseUrl");
        let candidate = if !base.is_empty() {
            Some(root_url(&base)?)
        } else if ext == DEFAULT_DISCOVERY {
            None
        } else {
            Some(root_url(&ext)?)
        };
        let discovery = s(&site["native"], "discoveryUrl");
        let discovery = Url::parse(if discovery.is_empty() {
            DEFAULT_DISCOVERY
        } else {
            &discovery
        })
        .context("Jianpian TXT 发现地址无效")?;
        validate_url(&discovery)?;
        let p2s = if s(&site["native"], "p2sBaseUrl").is_empty() {
            [17268, 8089, 17268]
                .into_iter()
                .map(|port| {
                    Url::parse(&format!(
                        "http://jpp2ssdk.jianpianupdate.com:{port}/select?action=link2finfo"
                    ))
                    .map_err(Into::into)
                })
                .collect::<Result<Vec<_>>>()?
        } else {
            vec![
                base_url(
                    site,
                    "p2sBaseUrl",
                    "http://jpp2ssdk.jianpianupdate.com:17268/",
                )?
                .join("select?action=link2finfo")?,
            ]
        };
        Ok(Self {
            candidate,
            discovery,
            roots: Mutex::new(None),
            danmaku: Mutex::new(DanmakuCache::default()),
            p2s,
            xg: Mutex::new(XgResources::default()),
        })
    }
    fn headers() -> Value {
        json!({"User-Agent":UA,"Accept":"application/json, text/plain, */*","X-Requested-With":"com.jp3.xg3"})
    }
    async fn get(address: Url, api: bool, request: &mut Request<'_>) -> Result<String> {
        let saved_headers = std::mem::replace(&mut request.headers, json!({}));
        let saved_origin = std::mem::replace(&mut request.header_origin, address.origin());
        let result = request
            .text(address, &if api { Self::headers() } else { json!({}) })
            .await;
        request.headers = saved_headers;
        request.header_origin = saved_origin;
        result
    }
    async fn probe(root: &Url, request: &mut Request<'_>) -> Result<bool> {
        let result = Self::get(
            root.join("api/v2/settings/resourceDomainConfig")?,
            true,
            request,
        )
        .await;
        if request.cancel.is_cancelled() {
            bail!("请求已取消");
        }
        // A failed endpoint is part of TXT candidate selection, not a successful API call.
        Ok(result.is_ok_and(|body| body.contains("imgDomain")))
    }
    async fn ready(&self, request: &mut Request<'_>) -> Result<Roots> {
        let mut saved = self.roots.lock().await;
        if let Some(roots) = saved.as_ref() {
            return Ok(roots.clone());
        }
        let mut chosen = None;
        if let Some(candidate) = &self.candidate
            && Self::probe(candidate, request).await?
        {
            chosen = Some(candidate.clone());
        }
        if chosen.is_none() {
            let raw = Self::get(self.discovery.clone(), false, request).await?;
            let dns: Value = serde_json::from_str(&raw).context("Jianpian TXT 响应不是 JSON")?;
            let answer = Self::rows(&dns["Answer"], "TXT 应答")?;
            if let Some(first) = answer.first() {
                let data = Self::field(first, "data")?;
                let data = data.strip_prefix('"').unwrap_or(&data);
                let data = data.strip_suffix('"').unwrap_or(data);
                let candidates: Vec<_> = data.split(',').collect();
                if candidates.len() > 32 {
                    bail!("Jianpian TXT 候选超过预算");
                }
                for raw in candidates {
                    if let Ok(candidate) = root_url(raw)
                        && Self::probe(&candidate, request).await?
                    {
                        chosen = Some(candidate);
                        break;
                    }
                }
            }
        }
        let api = chosen.context("Jianpian 没有通过资源配置探测的根地址")?;
        let mut config =
            Self::json_at(api.join("api/v2/settings/resourceDomainConfig")?, request).await?;
        if !config["data"].is_object() {
            config =
                Self::json_at(api.join("api/v2/settings/packageDomainConfig")?, request).await?;
        }
        let images = Self::field(&config["data"], "imgDomain")?;
        let candidates: Vec<_> = images.split(',').collect();
        if candidates.len() > 32 {
            bail!("Jianpian 图片域名数量超过预算");
        }
        let mut images = None;
        for raw in candidates.into_iter().rev() {
            if !raw.trim().is_empty() {
                images = Some(root_url(raw)?);
                break;
            }
        }
        let roots = Roots {
            images: images.unwrap_or_else(|| api.clone()),
            api,
        };
        *saved = Some(roots.clone());
        Ok(roots)
    }
    async fn json_at(address: Url, request: &mut Request<'_>) -> Result<Value> {
        let raw = Self::get(address, true, request).await?;
        serde_json::from_str(&raw).context("Jianpian 接口不是合法 JSON")
    }
    async fn api(
        roots: &Roots,
        endpoint: &str,
        query: &[(&str, &str)],
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let mut address = roots.api.join(endpoint)?;
        if !query.is_empty() {
            address
                .query_pairs_mut()
                .extend_pairs(query.iter().copied());
        }
        Self::json_at(address, request).await
    }
    fn field(value: &Value, key: &str) -> Result<String> {
        let raw = value.get(key).map(text).unwrap_or_default();
        if raw.len() > MAX_FIELD {
            bail!("Jianpian 字段 {key} 超过大小预算");
        }
        Ok(raw)
    }
    fn rows<'a>(value: &'a Value, label: &str) -> Result<&'a [Value]> {
        let rows = value.as_array().map(Vec::as_slice).unwrap_or_default();
        if rows.len() > MAX_ITEMS {
            bail!("Jianpian {label} 数量超过预算");
        }
        Ok(rows)
    }
    fn picture(roots: &Roots, raw: &str) -> String {
        if raw.is_empty()
            || raw.starts_with("http://")
            || raw.starts_with("https://")
            || raw.starts_with("ftp://")
        {
            raw.to_owned()
        } else if raw.starts_with("//") {
            format!("https:{raw}")
        } else {
            format!("{}{}", roots.images, raw.strip_prefix('/').unwrap_or(raw))
        }
    }
    fn cards(roots: &Roots, rows: &Value, category: &str) -> Result<Vec<Value>> {
        let mut cards = Vec::new();
        for row in Self::rows(rows, "影片")? {
            if !row.is_object() {
                bail!("Jianpian 影片必须为对象");
            }
            let id = Self::field(row, "id")?;
            let title = Self::field(row, "title")?;
            let mut picture = Self::field(row, "path")?;
            for key in ["cover_image", "thumbnail"] {
                if picture.is_empty() {
                    picture = Self::field(row, key)?;
                }
            }
            let picture = Self::picture(roots, &picture);
            let mut remarks = Self::field(row, "mask")?;
            if remarks.is_empty() {
                remarks = Self::field(row, "score")?;
            }
            let token = format!(
                "{DETAIL_TOKEN}{}",
                URL_SAFE_NO_PAD.encode(serde_json::to_vec(&[&id, &title, &picture, category])?)
            );
            cards.push(
                json!({"vod_id":token,"vod_name":title,"vod_pic":picture,"vod_remarks":remarks}),
            );
        }
        Ok(cards)
    }
    fn filter_name(key: &str) -> &str {
        match key {
            "area" => "地区",
            "year" => "年份",
            "by" | "sort" => "排序",
            "type" | "category_id" => "类型",
            key => key,
        }
    }
    fn year_options(options: &mut Vec<Value>) {
        let missing: Vec<_> = ["2027", "2026"]
            .into_iter()
            .filter(|year| {
                !options.iter().any(|v| {
                    let name = v["n"].as_str().unwrap_or_default();
                    v["v"] == *year || name == *year || name.starts_with(year)
                })
            })
            .map(|year| json!({"n":year,"v":year}))
            .collect();
        let index = options
            .iter()
            .take_while(|option| {
                let name = option["n"].as_str().unwrap_or_default();
                let value = option["v"].as_str().unwrap_or_default();
                value.is_empty()
                    || value == "0"
                    || name.is_empty()
                    || ["全部", "不限", "所有"]
                        .iter()
                        .any(|word| name.contains(word))
            })
            .count();
        options.splice(index..index, missing);
    }
    async fn home(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let roots = self.ready(request).await?;
        let response = Self::api(&roots, "api/term/home_fenlei", &[], request).await?;
        let categories = if response.is_array() {
            &response
        } else {
            &response["data"]
        };
        let mut classes = Vec::new();
        let mut filters = serde_json::Map::new();
        for category in Self::rows(categories, "分类")? {
            let id = Self::field(category, "id")?;
            let name = Self::field(category, "name")?;
            if name == "推荐" {
                continue;
            }
            classes.push(json!({"type_id":id,"type_name":name}));
            if params["filter"].as_bool().unwrap_or(false) && filters.len() < 6 {
                let response = Self::api(
                    &roots,
                    "api/crumb/filterOptions",
                    &[("fcate_pid", &id)],
                    request,
                )
                .await?;
                if !response["data"].is_array() {
                    continue;
                }
                let mut groups = Vec::new();
                for group in Self::rows(&response["data"], "筛选组")? {
                    let key = Self::field(group, "key")?;
                    let key = if key == "sort" { "by" } else { &key };
                    let rows = Self::rows(&group["data"], "筛选项")?;
                    if rows.is_empty() {
                        continue;
                    }
                    let mut options = Vec::new();
                    for row in rows {
                        options
                            .push(json!({"n":Self::field(row,"name")?,"v":Self::field(row,"id")?}));
                    }
                    if key.trim().eq_ignore_ascii_case("year")
                        || Self::filter_name(key).contains("年份")
                        || Self::filter_name(key).contains("年代")
                    {
                        Self::year_options(&mut options);
                    }
                    groups.push(json!({"key":key,"name":Self::filter_name(key),"value":options}));
                }
                filters.insert(id, json!(groups));
            }
        }
        let response = Self::api(&roots, "api/slide/list", &[("pos_id", "88")], request).await?;
        Ok(
            json!({"class":classes,"filters":filters,"list":Self::cards(&roots,&response["data"],"0")?,"parse":0,"jx":0}),
        )
    }
    fn argument(params: &Value, key: &str) -> Result<String> {
        let value = params[key]
            .as_str()
            .with_context(|| format!("Jianpian {key} 必须为字符串"))?;
        if value.is_empty() || value.len() > MAX_FIELD {
            bail!("Jianpian {key} 为空或过长");
        }
        Ok(value.to_owned())
    }
    fn page_text(params: &Value) -> Result<String> {
        let page = params
            .get("pg")
            .or_else(|| params.get("page"))
            .map(text)
            .unwrap_or_else(|| "1".to_owned());
        if page.is_empty() || page.len() > 16 {
            bail!("Jianpian 分页为空或过长");
        }
        Ok(page)
    }
    fn selection(extend: &Value, key: &str) -> Result<String> {
        match extend.get(key) {
            None | Some(Value::Null) => Ok(String::new()),
            Some(Value::String(raw)) if raw.len() <= MAX_FIELD => Ok(raw.clone()),
            _ => bail!("Jianpian 筛选 {key} 必须为有界字符串"),
        }
    }
    async fn search_at(
        roots: &Roots,
        keyword: &str,
        pg: &str,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let response = Self::api(
            roots,
            "api/v2/search/videoV2",
            &[
                ("key", keyword),
                ("category_id", "88"),
                ("page", pg),
                ("pageSize", "20"),
            ],
            request,
        )
        .await?;
        Ok(json!({"list":Self::cards(roots,&response["data"],"0")?,"parse":0,"jx":0}))
    }
    async fn search(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let keyword = Self::argument(params, "key")?;
        let pg = Self::page_text(params)?;
        let roots = self.ready(request).await?;
        Self::search_at(&roots, &keyword, &pg, request).await
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let tid = Self::argument(params, "tid")?;
        let pg = Self::page_text(params)?;
        let extend = &params["extend"];
        if !extend.is_null() && !extend.is_object() {
            bail!("Jianpian 筛选参数必须为对象");
        }
        let roots = self.ready(request).await?;
        if tid.ends_with("/{pg}") {
            // The installed method removes four characters, retaining the slash.
            return Self::search_at(&roots, &tid[..tid.len() - 4], &pg, request).await;
        }
        let response = if tid == "67" {
            let category = Self::selection(extend, "category_id")?;
            Self::api(
                &roots,
                "api/crumb/shortList",
                &[
                    ("fcate_pid", "67"),
                    ("category_id", &category),
                    ("sort", "update"),
                    ("page", &pg),
                ],
                request,
            )
            .await?
        } else {
            let area = Self::selection(extend, "area")?;
            let year = Self::selection(extend, "year")?;
            let kind = Self::selection(extend, "type")?;
            let by = if extend.get("by").is_some_and(|v| !v.is_null()) {
                Self::selection(extend, "by")?
            } else {
                Self::selection(extend, "sort")?
            };
            Self::api(
                &roots,
                "api/crumb/list",
                &[
                    ("fcate_pid", &tid),
                    ("area", &area),
                    ("year", &year),
                    ("type", &kind),
                    ("sort", &by),
                    ("page", &pg),
                    ("category_id", ""),
                ],
                request,
            )
            .await?
        };
        let cards = Self::cards(&roots, &response["data"], &tid)?;
        let page = pg.parse::<i32>().unwrap_or(1);
        let pagecount = if cards.len() >= 15 {
            page.saturating_add(1)
        } else {
            page
        };
        let positive = |n: i32| if n > 0 { n } else { i32::MAX };
        Ok(
            json!({"list":cards,"page":positive(page),"pagecount":positive(pagecount),"limit":15,"total":i32::MAX,"parse":0,"jx":0}),
        )
    }
    fn detail_id(raw: &str) -> Result<[String; 4]> {
        let fields: [String; 4] = if let Some(encoded) = raw.strip_prefix(DETAIL_TOKEN) {
            let bytes = URL_SAFE_NO_PAD
                .decode(encoded)
                .context("Jianpian 详情标识编码无效")?;
            serde_json::from_slice(&bytes).context("Jianpian 详情标识字段无效")?
        } else {
            let fields: Vec<_> = raw.split("$$$").collect();
            [
                fields[0].to_owned(),
                fields.get(1).copied().unwrap_or(fields[0]).to_owned(),
                fields.get(2).copied().unwrap_or_default().to_owned(),
                fields.get(3).copied().unwrap_or("0").to_owned(),
            ]
        };
        if fields[0].is_empty() || fields.iter().any(|field| field.len() > MAX_FIELD) {
            bail!("Jianpian 详情字段为空或超过大小预算");
        }
        Ok(fields)
    }
    fn episode(name: &str, url: &str) -> String {
        let safe_name = name.replace('#', "＃").replace('$', "＄");
        let id = if url.contains(['#', '$']) || url.starts_with(PLAY_TOKEN) {
            format!("{PLAY_TOKEN}{}", URL_SAFE_NO_PAD.encode(url))
        } else {
            url.to_owned()
        };
        format!("{safe_name}${id}")
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let ids = params["ids"]
            .as_array()
            .context("Jianpian 详情需要 ids 数组")?;
        if ids.len() != 1 {
            bail!("Jianpian 详情每次需要一个标识");
        }
        let raw = ids[0].as_str().context("Jianpian 详情标识必须为字符串")?;
        if raw.is_empty() || raw.len() > MAX_TOKEN {
            bail!("Jianpian 详情标识为空或过长");
        }
        let [id, title, picture, category] = Self::detail_id(raw)?;
        let roots = self.ready(request).await?;
        let response = if category == "67" {
            Self::api(&roots, "api/detail", &[("vid", &id)], request).await?
        } else {
            Self::api(&roots, "api/video/detailv2", &[("id", &id)], request).await?
        };
        let data = &response["data"];
        let mut vod = json!({"vod_id":raw,"vod_name":title,"vod_pic":picture,"vod_content":Self::field(data,"description")?});
        let mut lines = Vec::new();
        let mut names = Vec::new();
        let mut mappings = Vec::new();
        let mut count = 0usize;
        if category == "67" {
            let mut episodes = Vec::new();
            for row in Self::rows(&data["playlist"], "短剧分集")? {
                if !row.is_object() {
                    continue;
                }
                let url = Self::field(row, "url")?;
                if url.is_empty() {
                    continue;
                }
                episodes.push(Self::episode(&Self::field(row, "title")?, &url));
                mappings.push((url, title.clone(), episodes.len().to_string()));
            }
            names.push("常规线路".to_owned());
            lines.push(episodes.join("#"));
        } else {
            vod["vod_year"] = json!(Self::field(data, "year")?);
            vod["vod_area"] = json!(Self::field(data, "area")?);
            if data["actors"].is_array() {
                let mut actors = Vec::new();
                for row in Self::rows(&data["actors"], "演员")? {
                    actors.push(Self::field(row, "name")?);
                }
                vod["vod_actor"] = json!(actors.join(" "));
            }
            let mut groups = Self::rows(&data["source_list_source"], "播放线路")?;
            if groups.is_empty() {
                groups = Self::rows(&data["vip_source_list_source"], "VIP播放线路")?;
            }
            for group in groups {
                if !group.is_object() {
                    continue;
                }
                let mut episodes = Vec::new();
                let rows = Self::rows(&group["source_list"], "分集")?;
                count = count
                    .checked_add(rows.len())
                    .context("Jianpian 分集预算溢出")?;
                if count > MAX_ITEMS {
                    bail!("Jianpian 分集总数超过预算");
                }
                for row in rows {
                    if !row.is_object() {
                        continue;
                    }
                    let mut url = Self::field(row, "url")?;
                    if url.is_empty() {
                        continue;
                    }
                    if url.starts_with("ftp") {
                        url = format!("tvbox-xg:{url}");
                    }
                    episodes.push(Self::episode(&Self::field(row, "source_name")?, &url));
                    mappings.push((url, title.clone(), episodes.len().to_string()));
                }
                if !episodes.is_empty() {
                    names.push(Self::field(group, "name")?);
                    lines.push(episodes.join("#"));
                }
            }
        }
        vod["vod_play_from"] = json!(names.join("$$$"));
        vod["vod_play_url"] = json!(lines.join("$$$"));
        if !title.is_empty() {
            let mut cache = self.danmaku.lock().await;
            for (url, title, index) in mappings {
                cache.insert(url, title, index);
            }
        }
        Ok(json!({"list":[vod],"parse":0,"jx":0}))
    }
    async fn xg_resource(&self, key: &str, request: &mut Request<'_>) -> Result<XgResource> {
        let info = xg::resolve(key, &self.p2s, request).await?;
        let transport = match info.mirrors.into_iter().next() {
            Some(mirror) => XgTransport::Http(mirror),
            None => XgTransport::P2p(info.metadata.context("Jianpian P2S 缺少有效 P2P 元数据")?),
        };
        Ok(XgResource {
            key: key.to_owned(),
            transport,
            size: info.size,
            last_used: Instant::now(),
        })
    }
    async fn xg_playback(&self, raw: &str, request: &mut Request<'_>) -> Result<Value> {
        let key = raw.strip_prefix("tvbox-xg:").unwrap_or(raw);
        anyhow::ensure!(
            matches!(
                key.split(':')
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase()
                    .as_str(),
                "ftp" | "xg"
            ),
            "Jianpian xg 包装内必须为原始 FTP 或 xg 标识"
        );
        let resource = self.xg_resource(key, request).await?;
        let id = self.xg.lock().await.insert(resource);
        Ok(json!({"parse":0,"playUrl":"","url":"","jianpianMedia":{"kind":"xg","id":id}}))
    }
    async fn media(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = xg_target(&params["target"])?;
        anyhow::ensure!(
            params["resource"].is_null(),
            "Jianpian xg 媒体不接受 HLS 子资源"
        );
        let force = match params.get("forceRefresh") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(value)) => *value,
            _ => bail!("Jianpian xg 刷新标志必须为布尔值"),
        };
        let mut resource = self
            .xg
            .lock()
            .await
            .get(&id)
            .context("Jianpian xg 媒体上下文已失效，请重新解析播放")?;
        if force {
            resource = self.xg_resource(&resource.key, request).await?;
            self.xg.lock().await.refresh(&id, resource.clone())?;
        }
        Ok(resource.media())
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let raw = params["id"]
            .as_str()
            .context("Jianpian 播放标识必须为字符串")?;
        if raw.is_empty() || raw.len() > MAX_TOKEN {
            bail!("Jianpian 播放标识为空或过长");
        }
        let url = if let Some(encoded) = raw.strip_prefix(PLAY_TOKEN) {
            String::from_utf8(
                URL_SAFE_NO_PAD
                    .decode(encoded)
                    .context("Jianpian 播放标识编码无效")?,
            )
            .context("Jianpian 播放标识不是 UTF-8")?
        } else {
            raw.to_owned()
        };
        if url.is_empty() || url.len() > MAX_FIELD + 9 || url.chars().any(char::is_control) {
            bail!("Jianpian 播放地址为空或超过安全预算");
        }
        let scheme = url
            .split(':')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(
            scheme.as_str(),
            "file" | "javascript" | "vbscript" | "data" | "blob"
        ) {
            bail!("Jianpian 播放地址协议不安全");
        }
        let mut out = if url.starts_with("http://") || url.starts_with("https://") {
            let mut checked = Url::parse(&url).context("Jianpian HTTP 媒体地址无效")?;
            // A fragment is player metadata rather than part of an HTTP request.
            checked.set_fragment(None);
            validate_url(&checked)?;
            json!({"parse":0,"playUrl":"","url":url})
        } else if matches!(scheme.as_str(), "ftp" | "tvbox-xg" | "xg") {
            self.xg_playback(&url, request).await?
        } else {
            // The DEX passes these bytes to the host's external transport. It
            // contains no P2P bootstrap, decoder, proxy, or HTTP substitution.
            json!({"parse":0,"jx":"0","url":url})
        };
        if let Some((title, index)) = self.danmaku.lock().await.get(&url) {
            out["sourceDanmaku"] = json!({"kind":"match","title":title,"index":index,"vodUrl":""});
        }
        Ok(out)
    }
}
impl SourceAdapter for Jianpian {
    fn open_jianpian<'a>(
        &'a self,
        target: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<JianpianReader>> {
        Box::pin(async move {
            let id = xg_target(target)?;
            let resource = self
                .xg
                .lock()
                .await
                .get(&id)
                .context("Jianpian xg 媒体上下文已失效，请重新解析播放")?;
            let XgTransport::P2p(metadata) = resource.transport else {
                bail!("Jianpian HTTP 目标不能作为 P2P 媒体打开");
            };
            JianpianReader::open(metadata, p2p::Config::default(), request.cancel).await
        })
    }

    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" => self.home(params, request).await,
                "category" => self.category(params, request).await,
                "search" => self.search(params, request).await,
                "detail" => self.detail(params, request).await,
                "player" => self.player(params, request).await,
                "media" => self.media(params, request).await,
                _ => bail!("Jianpian 没有 {method} 的已安装协议实现"),
            }
        })
    }
}

#[cfg(test)]
mod xg_resource_tests {
    use super::*;

    fn resource(key: &str) -> XgResource {
        XgResource {
            key: key.to_owned(),
            transport: XgTransport::Http(xg::Mirror {
                url: Url::parse("https://mirror.invalid/file").unwrap(),
                referer: None,
            }),
            size: 4096,
            last_used: Instant::now(),
        }
    }
    fn peer_resource(key: &str) -> XgResource {
        let all_hash = md5::compute(b"fixture-media").0.to_vec();
        XgResource {
            transport: XgTransport::P2p(
                p2p::FileMetadata::new(md5::compute(&all_hash).0, all_hash, 4096).unwrap(),
            ),
            ..resource(key)
        }
    }
    #[test]
    fn peer_media_dto_only_exposes_transport_marker_and_size() {
        let media = peer_resource("ftp://private.invalid/raw-resource").media();
        assert_eq!(media, json!({"jianpianP2p":true,"size":4096}));
        assert_eq!(
            resource("ftp://private.invalid/http-resource").media(),
            json!({
                "url":"https://mirror.invalid/file",
                "header":{"Accept-Encoding":"identity"},
                "size":4096
            })
        );
    }
    #[tokio::test]
    async fn typed_peer_open_requires_registered_peer_id_and_rejects_target_overrides() {
        let site = json!({"api":"csp_Jianpian","ext":"https://fixture.invalid"});
        let adapter = Jianpian::new(&site).unwrap();
        let peer = adapter
            .xg
            .lock()
            .await
            .insert(peer_resource("ftp://peer.invalid/file"));
        let http = adapter
            .xg
            .lock()
            .await
            .insert(resource("ftp://peer.invalid/http"));
        let stopped = CancellationToken::new();
        stopped.cancel();
        let mut request = Request::new(&site, 2.0, &stopped).unwrap();
        for (target, expected) in [
            (
                json!({"kind":"xg","id":uuid::Uuid::new_v4().to_string()}),
                "上下文已失效",
            ),
            (json!({"kind":"xg","id":http}), "HTTP 目标不能作为 P2P"),
            (
                json!({"kind":"xg","id":peer,"url":"https://attacker.invalid/file"}),
                "媒体目标无效",
            ),
            (
                json!({"kind":"xg","id":peer,"tracker":"127.0.0.1:8000"}),
                "媒体目标无效",
            ),
            (
                json!({"kind":"xg","id":peer,"jianpianP2p":true}),
                "媒体目标无效",
            ),
            (json!({"kind":"remote","id":peer}), "媒体标识无效"),
            (
                json!({"kind":"xg","id":"AB197E32-C388-4B91-8A5D-E2C275585179"}),
                "媒体标识无效",
            ),
            (
                json!({"kind":"xg","id":"ftp://peer.invalid/file"}),
                "媒体标识无效",
            ),
        ] {
            let error = adapter
                .open_jianpian(&target, &mut request)
                .await
                .err()
                .expect("target must fail");
            assert!(
                format!("{error:#}").contains(expected),
                "{target}: {error:#}"
            );
        }
        let target = json!({"kind":"xg","id":peer});
        let error = tokio::time::timeout(
            Duration::from_millis(250),
            adapter.open_jianpian(&target, &mut request),
        )
        .await
        .expect("pre-cancelled peer open must return without network work")
        .err()
        .expect("cancelled open must fail");
        assert!(format!("{error:#}").contains("已取消"));
        let other_adapter = Jianpian::new(&site).unwrap();
        let error = other_adapter
            .open_jianpian(&target, &mut request)
            .await
            .err()
            .expect("IDs are adapter-bound");
        assert!(format!("{error:#}").contains("上下文已失效"));
    }
    #[test]
    fn full_xg_cache_evicts_the_least_recently_used_and_accepts_new_playback() {
        let mut cache = XgResources::default();
        let ids = (0..MAX_XG_RESOURCES)
            .map(|index| cache.insert(resource(&format!("ftp://peer.invalid/{index}"))))
            .collect::<Vec<_>>();
        let now = Instant::now();
        for (index, id) in ids.iter().enumerate() {
            cache.entries.get_mut(id).unwrap().last_used =
                now - Duration::from_secs(300 - index as u64);
        }
        assert!(cache.get(&ids[0]).is_some());
        let next = cache.insert(resource("ftp://peer.invalid/next"));
        assert_eq!(cache.entries.len(), MAX_XG_RESOURCES);
        assert_eq!(cache.by_key.len(), MAX_XG_RESOURCES);
        assert!(cache.get(&ids[0]).is_some());
        assert!(cache.get(&ids[1]).is_none());
        assert!(!cache.by_key.contains_key("ftp://peer.invalid/1"));
        assert!(cache.get(&next).is_some());
        let same = cache.insert(resource("ftp://peer.invalid/0"));
        assert_eq!(same, ids[0]);
        assert_eq!(cache.entries.len(), MAX_XG_RESOURCES);
    }
    #[test]
    fn expired_xg_ids_are_removed_from_both_indices_and_cannot_be_refreshed() {
        let mut cache = XgResources::default();
        let expired = cache.insert(resource("ftp://peer.invalid/expired"));
        let live = cache.insert(resource("ftp://peer.invalid/live"));
        cache.entries.get_mut(&expired).unwrap().last_used = Instant::now() - XG_RESOURCE_TTL;
        assert!(cache.get(&expired).is_none());
        assert!(!cache.by_key.contains_key("ftp://peer.invalid/expired"));
        assert!(cache.get(&live).is_some());
        assert!(
            cache
                .refresh(&expired, resource("ftp://peer.invalid/expired"))
                .is_err()
        );
        let renewed = cache.insert(resource("ftp://peer.invalid/expired"));
        assert_ne!(renewed, expired);
        assert_eq!(cache.entries.len(), 2);
    }
    #[test]
    fn refresh_cannot_adopt_another_key_or_resurrect_an_evicted_id() {
        let mut cache = XgResources::default();
        let first = cache.insert(resource("ftp://peer.invalid/first"));
        assert!(
            cache
                .refresh(&first, resource("ftp://peer.invalid/other"))
                .is_err()
        );
        assert_eq!(cache.get(&first).unwrap().key, "ftp://peer.invalid/first");
        for index in 1..MAX_XG_RESOURCES {
            cache.insert(resource(&format!("ftp://peer.invalid/{index}")));
        }
        cache.entries.get_mut(&first).unwrap().last_used = Instant::now() - Duration::from_secs(60);
        cache.insert(resource("ftp://peer.invalid/new"));
        assert!(
            cache
                .refresh(&first, resource("ftp://peer.invalid/first"))
                .is_err()
        );
        assert!(!cache.by_key.contains_key("ftp://peer.invalid/first"));
        assert_eq!(cache.entries.len(), MAX_XG_RESOURCES);
    }
}
