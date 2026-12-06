mod platforms;

use crate::danmaku::{MAX_ITEMS, parse_bilibili_xml};
use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use regex::Regex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::Read,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;
use url::Url;

const RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const CACHE_BYTES: usize = 12 * 1024 * 1024;
const CACHE_ITEMS: usize = 12;
const COVERAGE: &str = "native:bilibili-xml,360-native-match,iqiyi-native-zlib,tencent-native,mango-native,youku-native,dandan,date-index,proxy-time-repair";
static SEASON: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"第\s*(?:[0-9]+|[一二三四五六七八九十百]+)\s*季").unwrap());
static YEAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[（(]?(?:19|20)[0-9]{2}[）)]?").unwrap());
static PARENTHESES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[（(].*?[）)]").unwrap());
static SEASON_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"第\s*([0-9]+|[一二三四五六七八九十百]+)\s*季").unwrap());
static EPISODE_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)S[0-9]+E(?:P)?([0-9]+)").unwrap());
static EPISODE_FALLBACK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:第\s*)?([0-9]+)").unwrap());

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum SourceDanmakuRequest {
    Bilibili {
        url: String,
    },
    Match {
        title: String,
        index: String,
        #[serde(rename = "vodUrl", default)]
        vod_url: Option<String>,
    },
}
impl SourceDanmakuRequest {
    pub fn from_spider(payload: &Value) -> Result<Option<Self>> {
        if !payload.is_object() {
            bail!("来源弹幕播放结果必须为对象");
        }
        if let Some(value) = payload.get("sourceDanmaku")
            && !value.is_null()
            && value.as_str() != Some("")
        {
            return serde_json::from_value(value.clone())
                .map(Some)
                .context("来源弹幕元数据形状无效");
        }
        match payload.get("danmaku") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(url)) if url.trim().is_empty() => Ok(None),
            Some(Value::String(url)) => Ok(Some(Self::Bilibili { url: url.clone() })),
            Some(_) => bail!("原生 Bilibili 弹幕地址必须为字符串"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceDanmakuResult {
    pub comments: Vec<Value>,
    pub provider: Option<String>,
    pub diagnostics: Vec<String>,
    pub cache_hit: bool,
    pub coverage: String,
}

#[derive(Clone, Debug)]
pub struct SourceDanmakuEndpoints {
    pub bilibili: Url,
    pub dandan: Vec<Url>,
    pub search360: Url,
    pub iqiyi_search: Url,
    pub iqiyi_episodes: Url,
    pub iqiyi_comments: Url,
    pub qq_base: Url,
    pub qq_segments: Url,
    pub mango_info: Url,
    pub mango_comments: Url,
    pub youku_info: Url,
    pub youku_identity: Url,
    pub youku_token: Url,
    pub youku_comments: Url,
}
impl Default for SourceDanmakuEndpoints {
    fn default() -> Self {
        let url = |value: &str| Url::parse(value).unwrap();
        Self {
            bilibili: url("https://api.bilibili.com/x/v1/dm/list.so"),
            dandan: [
                "https://danmu.junce.dpdns.org/",
                "https://vercel.junce.dpdns.org/",
                "https://startling-pothos-0ee7cd.netlify.app/",
            ]
            .map(url)
            .to_vec(),
            search360: url("https://api.so.360kan.com/index"),
            iqiyi_search: url("https://search.video.iqiyi.com/o"),
            iqiyi_episodes: url("https://pcw-api.iqiyi.com/albums/album/avlistinfo"),
            iqiyi_comments: url("https://cmts.iqiyi.com/bullet/"),
            qq_base: url("https://dm.video.qq.com/barrage/base/"),
            qq_segments: url("https://dm.video.qq.com/barrage/segment/"),
            mango_info: url("https://pcweb.api.mgtv.com/video/info"),
            mango_comments: url("https://galaxy.bz.mgtv.com/rdbarrage"),
            youku_info: url("https://openapi.youku.com/v2/videos/show.json"),
            youku_identity: url("https://log.mmstat.com/eg.js"),
            youku_token: url("https://acs.youku.com/h5/mtop.com.youku.aplatform.weakget/1.0/"),
            youku_comments: url("https://acs.youku.com/h5/mopen.youku.danmu.list/1.0/"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SourceDanmakuOptions {
    pub endpoints: SourceDanmakuEndpoints,
    pub timeout: Duration,
    pub max_requests: usize,
    pub max_bytes: usize,
}
impl Default for SourceDanmakuOptions {
    fn default() -> Self {
        Self {
            endpoints: SourceDanmakuEndpoints::default(),
            timeout: Duration::from_secs(20),
            max_requests: 256,
            max_bytes: 32 * 1024 * 1024,
        }
    }
}

struct CacheEntry {
    key: String,
    value: std::result::Result<SourceDanmakuResult, String>,
    expires: Instant,
    bytes: usize,
}
#[derive(Clone)]
pub struct SourceDanmaku {
    client: Client,
    options: SourceDanmakuOptions,
    cache: Arc<Mutex<VecDeque<CacheEntry>>>,
}
struct Budget {
    requests: usize,
    bytes: usize,
    max_requests: usize,
    max_bytes: usize,
    exhausted: bool,
}
struct IqiyiVideo {
    id: String,
    duration: usize,
}
#[derive(Clone, Copy)]
enum NativePlatform {
    Tencent,
    Iqiyi,
    Youku,
    Mango,
    Bilibili,
}
impl NativePlatform {
    fn name(self) -> &'static str {
        match self {
            Self::Tencent => "tencent",
            Self::Iqiyi => "iqiyi",
            Self::Youku => "youku",
            Self::Mango => "mango",
            Self::Bilibili => "bilibili",
        }
    }
}
impl Budget {
    fn check(&self) -> Result<()> {
        if self.exhausted {
            bail!("来源弹幕请求或字节预算已耗尽");
        }
        Ok(())
    }
}
impl SourceDanmaku {
    pub fn new() -> Result<Self> {
        Self::with_options(SourceDanmakuOptions::default())
    }
    pub fn with_options(options: SourceDanmakuOptions) -> Result<Self> {
        if options.timeout.is_zero()
            || options.timeout > Duration::from_secs(60)
            || !(1..=256).contains(&options.max_requests)
            || !(1..=64 * 1024 * 1024).contains(&options.max_bytes)
            || options.endpoints.dandan.len() > 8
        {
            bail!("来源弹幕预算配置无效");
        }
        let endpoints = &options.endpoints;
        for endpoint in [
            &endpoints.bilibili,
            &endpoints.search360,
            &endpoints.iqiyi_search,
            &endpoints.iqiyi_episodes,
            &endpoints.iqiyi_comments,
            &endpoints.qq_base,
            &endpoints.qq_segments,
            &endpoints.mango_info,
            &endpoints.mango_comments,
            &endpoints.youku_info,
            &endpoints.youku_identity,
            &endpoints.youku_token,
            &endpoints.youku_comments,
        ]
        .into_iter()
        .chain(endpoints.dandan.iter())
        {
            Self::validate_url(endpoint)?;
        }
        if endpoints.youku_token.origin() != endpoints.youku_comments.origin() {
            bail!("优酷匿名令牌与评论端点必须同源");
        }
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .user_agent("Mozilla/5.0")
            .connect_timeout(Duration::from_secs(3))
            .build()
            .context("无法创建来源弹幕客户端")?;
        Ok(Self {
            client,
            options,
            cache: Arc::new(Mutex::new(VecDeque::new())),
        })
    }
    fn validate_url(url: &Url) -> Result<()> {
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || url.as_str().len() > 8192
        {
            bail!("来源弹幕地址必须为无凭据的 HTTP(S) 地址");
        }
        Ok(())
    }
    fn bilibili_url(&self, raw: &str) -> Result<Url> {
        let url = Url::parse(raw).context("Bilibili 弹幕地址无效")?;
        Self::validate_url(&url)?;
        let endpoint = &self.options.endpoints.bilibili;
        if url.origin() != endpoint.origin() || url.path() != endpoint.path() {
            bail!("来源弹幕仅接受已实现的原生 Bilibili XML 地址");
        }
        let query = url.query_pairs().collect::<Vec<_>>();
        if query.len() != 1
            || query[0].0 != "oid"
            || query[0].1.is_empty()
            || query[0].1.len() > 20
            || !query[0].1.bytes().all(|c| c.is_ascii_digit())
            || query[0].1.parse::<u64>().ok().is_none_or(|n| n == 0)
        {
            bail!("Bilibili 弹幕地址缺少有效 oid 或含未允许参数");
        }
        Ok(url)
    }
    fn native_platform(url: &Url) -> Result<NativePlatform> {
        Self::validate_url(url)?;
        let host = url.host_str().unwrap_or_default();
        for (domain, platform) in [
            ("qq.com", NativePlatform::Tencent),
            ("iqiyi.com", NativePlatform::Iqiyi),
            ("youku.com", NativePlatform::Youku),
            ("mgtv.com", NativePlatform::Mango),
            ("bilibili.com", NativePlatform::Bilibili),
        ] {
            if host == domain || host.ends_with(&format!(".{domain}")) {
                return Ok(platform);
            }
        }
        bail!("来源弹幕影片地址不属于已识别的原生平台")
    }
    fn episode(index: &str) -> Result<usize> {
        if index.len() > 256 {
            bail!("来源弹幕集数过长");
        }
        let digits = index
            .bytes()
            .filter(u8::is_ascii_digit)
            .map(char::from)
            .collect::<String>();
        let episode = if digits.len() == 8 && (digits.starts_with("19") || digits.starts_with("20"))
        {
            let year = digits[..4].parse::<i64>()?;
            let month = digits[4..6].parse::<i64>()? - 1;
            let day = digits[6..].parse::<i64>()?;
            // Calendar.set in the source is lenient; preserve month/day rollover.
            let date =
                civil_days(year + month.div_euclid(12), month.rem_euclid(12) + 1, 1) + day - 1;
            1 + (date - civil_days(2023, 7, 30)).max(0) as usize / 7
        } else {
            let captures = EPISODE_NUMBER
                .captures(index)
                .or_else(|| EPISODE_FALLBACK.captures(index))
                .context("来源弹幕集数无效")?;
            captures[1].parse::<usize>().context("来源弹幕集数无效")?
        };
        if !(1..=2000).contains(&episode) {
            bail!("来源弹幕集数必须为 1 至 2000");
        }
        Ok(episode)
    }
    fn normalized(title: &str) -> String {
        title
            .chars()
            .filter(|c| {
                !c.is_whitespace()
                    && !c.is_ascii_punctuation()
                    && !"，。·：！？、（）【】《》".contains(*c)
            })
            .flat_map(char::to_lowercase)
            .collect()
    }
    fn variants(title: &str) -> Vec<String> {
        let title = title.trim();
        let no_year = YEAR.replace_all(title, "").trim().to_owned();
        let mut values = Vec::new();
        for value in [
            title.to_owned(),
            no_year,
            SEASON.replace_all(title, "").trim().to_owned(),
            SEASON.replace_all(title, "第1季").trim().to_owned(),
            PARENTHESES.replace_all(title, "").trim().to_owned(),
        ] {
            if !value.is_empty() && !values.contains(&value) {
                values.push(value);
            }
        }
        values
    }
    fn normalized_title(title: &str) -> String {
        SEASON
            .replace_all(title, "")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }
    pub async fn load(
        &self,
        request: SourceDanmakuRequest,
        cancel: CancellationToken,
    ) -> Result<SourceDanmakuResult> {
        if cancel.is_cancelled() {
            bail!("来源弹幕请求已取消");
        }
        let repair_timeline = matches!(&request, SourceDanmakuRequest::Match { .. });
        let key = match &request {
            SourceDanmakuRequest::Bilibili { url } => format!("bili:{}", self.bilibili_url(url)?),
            SourceDanmakuRequest::Match {
                title,
                index,
                vod_url,
            } => {
                if title.trim().is_empty()
                    || title.len() > 4096
                    || title.chars().any(char::is_control)
                {
                    bail!("来源弹幕标题为空、过长或含控制字符");
                }
                if vod_url.as_ref().is_some_and(|url| url.len() > 8192) {
                    bail!("来源弹幕影片地址过长");
                }
                if let Some(raw) = vod_url.as_ref().filter(|url| !url.trim().is_empty())
                    && self.bilibili_url(raw).is_err()
                {
                    let url = Url::parse(raw).context("来源弹幕影片地址无效")?;
                    Self::native_platform(&url)?;
                }
                format!(
                    "match:{}|{}",
                    Self::normalized(title),
                    Self::episode(index)?
                )
            }
        };
        {
            let mut cache = self
                .cache
                .lock()
                .map_err(|_| anyhow::anyhow!("来源弹幕缓存不可用"))?;
            cache.retain(|item| item.expires > Instant::now());
            if let Some(index) = cache.iter().position(|item| item.key == key) {
                let entry = cache.remove(index).unwrap();
                let result = entry.value.clone();
                cache.push_back(entry);
                return result
                    .map(|mut value| {
                        value.cache_hit = true;
                        value
                    })
                    .map_err(anyhow::Error::msg);
            }
        }
        let operation = async {
            let mut budget = Budget {
                requests: 0,
                bytes: 0,
                max_requests: self.options.max_requests,
                max_bytes: self.options.max_bytes,
                exhausted: false,
            };
            self.load_uncached(request, &mut budget).await
        };
        let mut result = tokio::select! { biased;
            _ = cancel.cancelled() => bail!("来源弹幕请求已取消"),
            result = tokio::time::timeout(self.options.timeout, operation) => result.context("来源弹幕总预算超时")?,
        };
        if let Ok(value) = &mut result {
            if repair_timeline && repair_zero_times(&mut value.comments) {
                value
                    .diagnostics
                    .push("proxy:已按原生零时间规则均匀分配弹幕时间".into());
            }
            value.comments.sort_by(|a, b| {
                a["time"]
                    .as_f64()
                    .unwrap_or_default()
                    .total_cmp(&b["time"].as_f64().unwrap_or_default())
            });
        }
        if let Ok(value) = &result {
            self.store_cache(key, Ok(value.clone()))?;
        } else if let Err(error) = &result
            && error.to_string().starts_with("没有匹配到来源弹幕")
        {
            self.store_cache(key, Err(error.to_string()))?;
        }
        result
    }
    fn store_cache(
        &self,
        key: String,
        value: std::result::Result<SourceDanmakuResult, String>,
    ) -> Result<()> {
        let bytes = key.len()
            + match &value {
                Ok(result) => serde_json::to_vec(result)?.len(),
                Err(message) => message.len(),
            };
        if bytes > CACHE_BYTES {
            return Ok(());
        }
        let ttl = if value.is_ok() {
            Duration::from_secs(30 * 60)
        } else {
            Duration::from_secs(30)
        };
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| anyhow::anyhow!("来源弹幕缓存不可用"))?;
        cache.retain(|entry| entry.key != key && entry.expires > Instant::now());
        while cache.len() >= CACHE_ITEMS
            || cache
                .iter()
                .map(|entry| entry.bytes)
                .sum::<usize>()
                .saturating_add(bytes)
                > CACHE_BYTES
        {
            cache.pop_front();
        }
        cache.push_back(CacheEntry {
            key,
            value,
            expires: Instant::now() + ttl,
            bytes,
        });
        Ok(())
    }
    async fn get(&self, url: Url, budget: &mut Budget) -> Result<Vec<u8>> {
        self.get_limited(url, budget, RESPONSE_BYTES).await
    }
    async fn get_limited(&self, url: Url, budget: &mut Budget, limit: usize) -> Result<Vec<u8>> {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::REFERER,
            reqwest::header::HeaderValue::from_static("https://www.iqiyi.com/"),
        );
        Ok(self
            .send_limited(url, budget, limit, headers, None)
            .await?
            .0)
    }
    async fn send_limited(
        &self,
        url: Url,
        budget: &mut Budget,
        limit: usize,
        headers: reqwest::header::HeaderMap,
        body: Option<Vec<u8>>,
    ) -> Result<(Vec<u8>, reqwest::header::HeaderMap)> {
        Self::validate_url(&url)?;
        if budget.requests >= budget.max_requests || budget.bytes >= budget.max_bytes {
            budget.exhausted = true;
        }
        budget.check()?;
        budget.requests += 1;
        let mut request = self
            .client
            .request(
                if body.is_some() {
                    reqwest::Method::POST
                } else {
                    reqwest::Method::GET
                },
                url,
            )
            .headers(headers);
        if let Some(body) = body {
            request = request.body(body);
        }
        let response = request
            .timeout(Duration::from_secs(4))
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("来源弹幕网络请求失败"))?;
        if !response.status().is_success() {
            bail!("来源弹幕 HTTP {}", response.status().as_u16());
        }
        let maximum = limit.min(budget.max_bytes.saturating_sub(budget.bytes));
        if response
            .content_length()
            .is_some_and(|size| size > maximum as u64)
        {
            budget.exhausted = true;
            budget.check()?;
        }
        let response_headers = response.headers().clone();
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| anyhow::anyhow!("来源弹幕响应读取失败"))?;
            if bytes.len().saturating_add(chunk.len()) > maximum {
                budget.exhausted = true;
                budget.check()?;
            }
            budget.bytes += chunk.len();
            bytes.extend_from_slice(&chunk);
        }
        Ok((bytes, response_headers))
    }
    async fn json(&self, url: Url, budget: &mut Budget) -> Result<Value> {
        serde_json::from_slice(&self.get(url, budget).await?).context("来源弹幕响应不是有效 JSON")
    }
    fn comments(bytes: &[u8]) -> Result<Vec<Value>> {
        let text = std::str::from_utf8(bytes).context("来源弹幕 XML 不是 UTF-8")?;
        let document = roxmltree::Document::parse(text).context("来源弹幕 XML 无效")?;
        if !document.descendants().any(|node| node.has_tag_name("d")) {
            return Ok(Vec::new());
        }
        parse_bilibili_xml(bytes)
    }
    fn result(
        comments: Vec<Value>,
        provider: &str,
        diagnostics: Vec<String>,
    ) -> Result<SourceDanmakuResult> {
        if comments.is_empty() || comments.len() > MAX_ITEMS {
            bail!("来源弹幕为空或超过数量上限");
        }
        Ok(SourceDanmakuResult {
            comments,
            provider: Some(provider.into()),
            diagnostics,
            cache_hit: false,
            coverage: COVERAGE.into(),
        })
    }
    fn same_season(requested: &str, candidate: &str) -> bool {
        let season = |title: &str| {
            SEASON_NUMBER
                .captures(title)
                .map(|capture| season_number(&capture[1]))
        };
        match (season(requested), season(candidate)) {
            (None, _) => true,
            (Some(number), None) => number == Some(1),
            (Some(left), Some(right)) => left.is_some() && left == right,
        }
    }
    fn episode_link(rows: &[Value], episode: usize) -> Result<Option<String>> {
        if rows.len() > 2000 {
            bail!("360 弹幕分集数量超过预算");
        }
        let selected = rows
            .iter()
            .find(|row| scalar_text(&row["period_alias"]) == episode.to_string());
        let selected = if let Some(selected) = selected {
            Some(selected)
        } else {
            let mut rows = rows
                .iter()
                .filter(|row| row.is_object())
                .collect::<Vec<_>>();
            rows.sort_by_key(|row| Self::episode(&scalar_text(&row["period_alias"])).unwrap_or(0));
            rows.get(episode.saturating_sub(1).min(rows.len().saturating_sub(1)))
                .copied()
        };
        Ok(selected
            .and_then(|row| row["url"].as_str())
            .filter(|url| !url.is_empty())
            .map(str::to_owned))
    }
    async fn match360(
        &self,
        title: &str,
        episode: usize,
        budget: &mut Budget,
        diagnostics: &mut Vec<String>,
    ) -> Result<Vec<(NativePlatform, Url)>> {
        for variant in Self::variants(title) {
            let mut url = self.options.endpoints.search360.clone();
            url.query_pairs_mut().extend_pairs([
                ("force_v", "1"),
                ("kw", variant.as_str()),
                ("from", ""),
                ("pageno", "1"),
                ("v_ap", "1"),
                ("tab", "all"),
            ]);
            let result = async {
                let response = self.json(url, budget).await?;
                let rows = response["data"]["longData"]["rows"]
                    .as_array()
                    .context("360 弹幕匹配缺少 rows")?;
                if rows.len() > 200 {
                    bail!("360 弹幕匹配数量超过预算");
                }
                let expected = Self::normalized(&variant);
                let mut matched = Vec::new();
                for row in rows {
                    let Some(raw_title) = row["title"].as_str().filter(|title| title.len() <= 8192)
                    else {
                        continue;
                    };
                    let candidate = scraper::Html::parse_fragment(raw_title)
                        .root_element()
                        .text()
                        .collect::<String>();
                    let normalized = Self::normalized(&candidate);
                    if normalized.is_empty()
                        || !(normalized.contains(&expected) || expected.contains(&normalized))
                        || !Self::same_season(title, &candidate)
                    {
                        continue;
                    }
                    for platform in ["qq", "qiyi", "youku", "imgo"] {
                        let Some(rows) = row["playlinks"][platform].as_array() else {
                            continue;
                        };
                        let Some(raw) = Self::episode_link(rows, episode)? else {
                            continue;
                        };
                        let Ok(url) = Url::parse(&raw) else {
                            continue;
                        };
                        if Self::validate_url(&url).is_err() {
                            continue;
                        }
                        let Some(host) = url.host_str() else {
                            continue;
                        };
                        let domain = match platform {
                            "qq" => "qq.com",
                            "qiyi" => "iqiyi.com",
                            "youku" => "youku.com",
                            _ => "mgtv.com",
                        };
                        if host != domain && !host.ends_with(&format!(".{domain}")) {
                            continue;
                        }
                        let native = Self::native_platform(&url)?;
                        diagnostics.push(format!("360:{} 已匹配标题、季数与分集", native.name()));
                        matched.push((native, url));
                    }
                    if !matched.is_empty() {
                        break;
                    }
                }
                Ok(matched)
            }
            .await;
            match result {
                Ok(matched) if !matched.is_empty() => return Ok(matched),
                Ok(_) => {}
                Err(_) => {
                    budget.check()?;
                    diagnostics.push("360:数据请求或匹配格式无效".into());
                }
            }
        }
        Ok(Vec::new())
    }
    async fn native_comments(
        &self,
        platform: NativePlatform,
        url: &Url,
        title: &str,
        episode: usize,
        budget: &mut Budget,
        diagnostics: &mut Vec<String>,
    ) -> Result<Vec<Value>> {
        match platform {
            NativePlatform::Tencent => self.tencent(url, budget).await,
            NativePlatform::Iqiyi => self.iqiyi(title, episode, budget, diagnostics).await,
            NativePlatform::Youku => self.youku(url, budget).await,
            NativePlatform::Mango => self.mango(url, budget).await,
            NativePlatform::Bilibili => {
                let bytes = self.get(self.bilibili_url(url.as_str())?, budget).await?;
                Self::comments(&bytes)
            }
        }
    }
    async fn matched_native(
        &self,
        title: &str,
        episode: usize,
        budget: &mut Budget,
        diagnostics: &mut Vec<String>,
    ) -> Result<Option<(Vec<Value>, &'static str)>> {
        let links = match self.match360(title, episode, budget, diagnostics).await {
            Ok(links) => links,
            Err(_) => {
                budget.check()?;
                diagnostics.push("360:本地匹配未完成".into());
                return Ok(None);
            }
        };
        for (platform, url) in links {
            match self
                .native_comments(platform, &url, title, episode, budget, diagnostics)
                .await
            {
                Ok(items) if !items.is_empty() => return Ok(Some((items, platform.name()))),
                Ok(_) => diagnostics.push(format!("{}:没有匹配到有效原生弹幕", platform.name())),
                Err(_) => {
                    budget.check()?;
                    diagnostics.push(format!("{}:原生请求或评论格式无效", platform.name()));
                }
            }
        }
        Ok(None)
    }
    async fn iqiyi_video(
        &self,
        title: &str,
        episode: usize,
        budget: &mut Budget,
    ) -> Result<Option<IqiyiVideo>> {
        let mut url = self.options.endpoints.iqiyi_search.clone();
        url.query_pairs_mut().extend_pairs([
            ("if", "html5"),
            ("pageNum", "1"),
            ("pos", "1"),
            ("pageSize", "10"),
            ("site", "iqiyi"),
            ("key", title),
        ]);
        let response = self.json(url, budget).await?;
        let rows = response["data"]["docinfos"]
            .as_array()
            .context("爱奇艺弹幕搜索缺少 docinfos")?;
        if rows.len() > 100 {
            bail!("爱奇艺弹幕作品数量超过预算");
        }
        for row in rows {
            let album = &row["albumDocInfo"];
            let channel = album["channel"].as_str().unwrap_or_default();
            let allowed = channel
                .rsplit(',')
                .next()
                .is_some_and(|channel| ["1", "2", "3", "4", "6", "15"].contains(&channel));
            let candidate = album["albumTitle"].as_str().unwrap_or_default();
            if !allowed
                || Self::normalized(title) != Self::normalized(candidate)
                || !Self::same_season(title, candidate)
            {
                continue;
            }
            if let Some(videos) = album["videoinfos"].as_array() {
                if videos.len() > 2000 {
                    bail!("爱奇艺弹幕剧集数量超过预算");
                }
                for video in videos {
                    if scalar_text(&video["itemNumber"]).parse::<usize>().ok() != Some(episode)
                        && !(videos.len() == 1 && channel.ends_with(",1"))
                    {
                        continue;
                    }
                    if let Some(video) = iqiyi_video_fields(video, "timeLength") {
                        return Ok(Some(video));
                    }
                }
            }
            let Ok(id) = scalar_id(&album["albumId"]) else {
                continue;
            };
            let mut url = self.options.endpoints.iqiyi_episodes.clone();
            url.query_pairs_mut().extend_pairs([
                ("aid", id.as_str()),
                ("size", "500"),
                ("page", "1"),
            ]);
            let response = self.json(url, budget).await?;
            let videos = response["data"]["epsodelist"]
                .as_array()
                .context("爱奇艺弹幕专辑缺少 epsodelist")?;
            if videos.len() > 2000 {
                bail!("爱奇艺弹幕专辑数量超过预算");
            }
            for video in videos {
                if scalar_text(&video["order"]).parse::<usize>().ok() == Some(episode)
                    && let Some(video) = iqiyi_video_fields(video, "duration")
                {
                    return Ok(Some(video));
                }
            }
        }
        Ok(None)
    }
    fn iqiyi_xml(bytes: &[u8]) -> Result<Vec<Value>> {
        let raw = std::str::from_utf8(bytes).context("爱奇艺弹幕 XML 不是 UTF-8")?;
        let document = roxmltree::Document::parse(raw).context("爱奇艺弹幕 XML 无效")?;
        let mut comments = Vec::new();
        for node in document
            .descendants()
            .filter(|node| node.has_tag_name("bulletInfo"))
        {
            let field = |name| {
                node.children()
                    .find(|child| child.has_tag_name(name))
                    .and_then(|child| child.text())
                    .unwrap_or_default()
                    .trim()
            };
            let time = field("showTime")
                .parse::<f64>()
                .context("爱奇艺弹幕时间无效")?;
            let color = field("color");
            let color = if color.is_empty() {
                0xFF_FFFF
            } else {
                u32::from_str_radix(color.trim_start_matches('#'), 16)
                    .context("爱奇艺弹幕颜色无效")?
            };
            let text = field("content")
                .chars()
                .filter(|c| !c.is_control())
                .collect::<String>();
            if !time.is_finite() || !(0.0..=14_400.0).contains(&time) || color > 0xFF_FFFF {
                bail!("爱奇艺弹幕字段超出范围");
            }
            if !text.is_empty() {
                comments.push(
                    json!({"time":time,"mode":0,"color":format!("#{color:06X}"),"text":text}),
                );
            }
            if comments.len() > MAX_ITEMS {
                bail!("爱奇艺单段弹幕数量超过预算");
            }
        }
        comments.sort_by(|a, b| {
            a["time"]
                .as_f64()
                .unwrap_or_default()
                .total_cmp(&b["time"].as_f64().unwrap_or_default())
        });
        if comments.len() > 1600 {
            comments = (0..1600)
                .map(|index| comments[index * comments.len() / 1600].clone())
                .collect();
        }
        Ok(comments)
    }
    async fn iqiyi(
        &self,
        title: &str,
        episode: usize,
        budget: &mut Budget,
        diagnostics: &mut Vec<String>,
    ) -> Result<Vec<Value>> {
        let Some(video) = self.iqiyi_video(title, episode, budget).await? else {
            return Ok(Vec::new());
        };
        let id = &video.id;
        let mut comments = Vec::new();
        let mut failed = 0;
        for segment in 1..=video.duration.div_ceil(300) {
            let path = format!(
                "{}/{}/{}_{}.z",
                &id[id.len() - 4..id.len() - 2],
                &id[id.len() - 2..],
                id,
                segment
            );
            let url = self.options.endpoints.iqiyi_comments.join(&path)?;
            let result = async {
                let compressed = self.get_limited(url, budget, 3 * 1024 * 1024).await?;
                let maximum = (12 * 1024 * 1024).min(budget.max_bytes.saturating_sub(budget.bytes));
                let mut bytes = Vec::new();
                flate2::read::ZlibDecoder::new(compressed.as_slice())
                    .take(maximum as u64 + 1)
                    .read_to_end(&mut bytes)
                    .context("爱奇艺弹幕压缩数据无效")?;
                if bytes.len() > maximum {
                    budget.exhausted = true;
                    budget.check()?;
                }
                budget.bytes += bytes.len();
                Self::iqiyi_xml(&bytes)
            }
            .await;
            match result {
                Ok(items) => comments.extend(items),
                Err(_) => {
                    budget.check()?;
                    failed += 1;
                }
            }
        }
        if failed > 0 {
            diagnostics.push(format!("iqiyi:{failed} 个原生弹幕分段请求或数据无效"));
        }
        comments.sort_by(|a, b| {
            a["time"]
                .as_f64()
                .unwrap_or_default()
                .total_cmp(&b["time"].as_f64().unwrap_or_default())
        });
        if comments.len() > 20_000 {
            comments = comments
                .into_iter()
                .step_by(usize::max(
                    1,
                    video.duration.div_ceil(300) * 1600 / 20_000 + 1,
                ))
                .collect();
        }
        Ok(comments)
    }
    async fn dandan(&self, title: &str, episode: usize, budget: &mut Budget) -> Result<Vec<Value>> {
        for base in &self.options.endpoints.dandan {
            for candidate in Self::variants(title) {
                let mut url = base.join("api/v2/search/anime")?;
                url.query_pairs_mut().append_pair("keyword", &candidate);
                let result = async {
                    let search = self.json(url, budget).await?;
                    let animes = search["animes"].as_array().context("弹幕搜索缺少 animes")?;
                    if animes.len() > 100 {
                        bail!("弹幕搜索数量超过预算");
                    }
                    let Some(first) = animes.first() else {
                        return Ok(Vec::new());
                    };
                    let id = scalar_id(&first["animeId"])?;
                    let bangumi = self
                        .json(base.join(&format!("api/v2/bangumi/{id}"))?, budget)
                        .await?;
                    let episodes = bangumi["bangumi"]["episodes"]
                        .as_array()
                        .context("弹幕详情缺少 episodes")?;
                    if episodes.len() > 2000 {
                        bail!("弹幕剧集数量超过预算");
                    }
                    let Some(selected) = episodes.get(episode - 1) else {
                        return Ok(Vec::new());
                    };
                    let id = scalar_id(&selected["episodeId"])?;
                    let mut url = base.join(&format!("api/v2/comment/{id}"))?;
                    url.query_pairs_mut().append_pair("format", "xml");
                    Self::comments(&self.get(url, budget).await?)
                }
                .await;
                if let Ok(comments) = result
                    && !comments.is_empty()
                {
                    return Ok(comments);
                }
                budget.check()?;
            }
        }
        Ok(Vec::new())
    }
    async fn load_uncached(
        &self,
        request: SourceDanmakuRequest,
        budget: &mut Budget,
    ) -> Result<SourceDanmakuResult> {
        match request {
            SourceDanmakuRequest::Bilibili { url } => {
                let bytes = self.get(self.bilibili_url(&url)?, budget).await?;
                Self::result(Self::comments(&bytes)?, "bilibili", Vec::new())
            }
            SourceDanmakuRequest::Match {
                title,
                index,
                vod_url,
            } => {
                let episode = Self::episode(&index)?;
                let normalized = Self::normalized_title(&title);
                let mut diagnostics = Vec::new();
                if let Some(raw) = vod_url.filter(|url| !url.trim().is_empty()) {
                    if let Ok(url) = self.bilibili_url(&raw) {
                        let bytes = self.get(url, budget).await?;
                        return Self::result(Self::comments(&bytes)?, "bilibili", diagnostics);
                    }
                    let url = Url::parse(&raw).context("来源弹幕影片地址无效")?;
                    let platform = Self::native_platform(&url)?;
                    match self
                        .native_comments(platform, &url, &title, episode, budget, &mut diagnostics)
                        .await
                    {
                        Ok(comments) if !comments.is_empty() => {
                            return Self::result(comments, platform.name(), diagnostics);
                        }
                        Ok(_) => {
                            diagnostics.push(format!("{}:给定影片没有原生弹幕", platform.name()))
                        }
                        Err(_) => {
                            budget.check()?;
                            diagnostics.push(format!(
                                "{}:给定影片原生评论请求或数据无效",
                                platform.name()
                            ));
                        }
                    }
                }
                let mut native = self
                    .matched_native(&title, episode, budget, &mut diagnostics)
                    .await?;
                if native
                    .as_ref()
                    .is_none_or(|(comments, _)| comments.len() < 5)
                    && normalized != title
                {
                    let normalized_result = self
                        .matched_native(&normalized, episode, budget, &mut diagnostics)
                        .await?;
                    if normalized_result.is_some() {
                        native = normalized_result;
                    }
                }
                if let Some((comments, provider)) = native {
                    return Self::result(comments, provider, diagnostics);
                }
                let mut comments = self.dandan(&title, episode, budget).await?;
                if comments.len() < 5 && normalized != title {
                    comments = self.dandan(&normalized, episode, budget).await?;
                }
                if !comments.is_empty() {
                    return Self::result(comments, "dandan", diagnostics);
                }
                diagnostics.push("dandan:没有匹配到有效弹幕".into());
                match self.iqiyi(&title, episode, budget, &mut diagnostics).await {
                    Ok(comments) if !comments.is_empty() => {
                        return Self::result(comments, "iqiyi", diagnostics);
                    }
                    Ok(_) => diagnostics.push("iqiyi:没有匹配到有效原生弹幕".into()),
                    Err(_) => {
                        budget.check()?;
                        diagnostics.push("iqiyi:原生请求或评论格式无效".into());
                    }
                }
                bail!("没有匹配到来源弹幕；{}", diagnostics.join("；"))
            }
        }
    }
}
fn civil_days(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * month + 2) / 5 + day - 1;
    era * 146097 + year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year
}
fn repair_zero_times(comments: &mut [Value]) -> bool {
    if comments.len() < 2
        || !comments.iter().all(|item| {
            item["time"]
                .as_f64()
                .is_some_and(|time| time.is_finite() && (0.0..=0.05).contains(&time))
        })
    {
        return false;
    }
    let step = 7200.0 / comments.len() as f64;
    for (index, item) in comments.iter_mut().enumerate() {
        item["time"] = json!(((step * index as f64).min(7200.0) * 10.0).round() / 10.0);
    }
    true
}
fn scalar_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }
}
fn season_number(value: &str) -> Option<usize> {
    if let Ok(number) = value.parse::<usize>() {
        return (number > 0).then_some(number);
    }
    let mut total = 0;
    let mut current = 0;
    for character in value.chars() {
        match character {
            '一' => current = 1,
            '二' => current = 2,
            '三' => current = 3,
            '四' => current = 4,
            '五' => current = 5,
            '六' => current = 6,
            '七' => current = 7,
            '八' => current = 8,
            '九' => current = 9,
            '十' | '百' => {
                total += current.max(1) * if character == '十' { 10 } else { 100 };
                current = 0;
            }
            _ => return None,
        }
    }
    (total + current > 0).then_some(total + current)
}
fn duration_seconds(value: &Value) -> Option<usize> {
    let raw = scalar_text(value);
    let fields = raw.split(':').collect::<Vec<_>>();
    if fields.is_empty() || fields.len() > 3 {
        return None;
    }
    let mut duration = 0usize;
    for field in fields {
        duration = duration
            .checked_mul(60)?
            .checked_add(field.parse::<usize>().ok()?)?;
    }
    (1..=14_400).contains(&duration).then_some(duration)
}
fn iqiyi_video_fields(value: &Value, duration_field: &str) -> Option<IqiyiVideo> {
    let id = scalar_id(&value["tvId"]).ok()?;
    if id.len() < 4 || id.len() > 20 {
        return None;
    }
    Some(IqiyiVideo {
        id,
        duration: duration_seconds(&value[duration_field])?,
    })
}
fn scalar_id(value: &Value) -> Result<String> {
    let id = match value {
        Value::String(id) => id.clone(),
        Value::Number(id) => id.to_string(),
        _ => bail!("弹幕作品或剧集 ID 无效"),
    };
    if id.is_empty()
        || id.len() > 32
        || !id.bytes().all(|c| c.is_ascii_digit())
        || id.parse::<u64>().ok().is_none_or(|id| id == 0)
    {
        bail!("弹幕作品或剧集 ID 无效");
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_episode_dates_preserve_calendar_anchor_rollover_and_episode_captures() {
        for (raw, expected) in [
            ("2023-07-29", 1),
            ("2023-07-30", 1),
            ("2023-08-05", 1),
            ("2023-08-06", 2),
            ("2024-02-29", 31),
            ("S12E03", 3),
            ("s02ep02", 2),
            ("第 23 集", 23),
        ] {
            assert_eq!(SourceDanmaku::episode(raw).unwrap(), expected, "{raw}");
        }
        assert_eq!(
            SourceDanmaku::episode("20231301").unwrap(),
            SourceDanmaku::episode("20240101").unwrap()
        );
        assert_eq!(
            SourceDanmaku::episode("20230230").unwrap(),
            SourceDanmaku::episode("20230302").unwrap()
        );
        assert!(SourceDanmaku::episode("20991231").is_err());
    }
}
