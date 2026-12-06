// Independently translated from the installed exact Douban DEX in JAR SHA-256:
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
// Only homeContent/categoryContent override the crawler defaults; cards are msearch links.
use super::*;

pub(super) const DEFAULT_ROOT: &str = "https://frodo.douban.com/api/v2/";
const HOME_ROOT: &str = "http://api.douban.com/api/v2/";
const API_KEY: &str = "0ac44ae016490db2204ce0a042db2916";
const UA: &str = "Mozilla/5.0 (Windows NT 6.1; WOW64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/53.0.2785.143 Safari/537.36 MicroMessenger/7.0.9.501 NetType/WIFI MiniProgramEnv/Windows WindowsWechat";
const IMAGE_HEADERS: &str = "@Referer=https://api.douban.com/@User-Agent=Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/117.0.0.0 Safari/537.36";
const MAX_ITEMS: usize = 20_000;
const MAX_FIELD: usize = 8192;
const MAX_TAGS: usize = 32 * 1024;

pub(super) struct Douban {
    root: Url,
    home_root: Url,
}
impl Douban {
    pub fn new(site: &Value) -> Result<Self> {
        let root = base_url(site, "baseUrl", DEFAULT_ROOT)?;
        let home_root = if s(&site["native"], "baseUrl").is_empty() {
            Url::parse(HOME_ROOT)?
        } else {
            root.clone()
        };
        Ok(Self { root, home_root })
    }
    fn headers() -> Value {
        json!({"Host":"frodo.douban.com","Connection":"Keep-Alive","Referer":"https://servicewechat.com/wx2f9b06c1de1ccfca/84/page-frame.html","User-Agent":UA})
    }
    async fn api(&self, mut address: Url, request: &mut Request<'_>) -> Result<Value> {
        address.query_pairs_mut().append_pair("apikey", API_KEY);
        // Both installed API origins use this fixed public header map. Source
        // credentials and overrides do not belong to either Douban endpoint.
        let original_headers = std::mem::replace(&mut request.headers, json!({}));
        let original_origin = std::mem::replace(&mut request.header_origin, address.origin());
        let result = request.json(address, &Self::headers()).await;
        request.headers = original_headers;
        request.header_origin = original_origin;
        result
    }
    fn opt_string(value: &Value, key: &str) -> Result<String> {
        let out = match value.get(key) {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(value)) => value.clone(),
            Some(value) => value.to_string(),
        };
        if out.len() > MAX_FIELD {
            bail!("Douban 字段 {key} 超过大小上限");
        }
        Ok(out)
    }
    fn cards(response: &Value, key: &str) -> Result<Vec<Value>> {
        let list = response[key]
            .as_array()
            .context("Douban 响应缺少影片数组")?;
        if list.len() > MAX_ITEMS {
            bail!("Douban 影片超过预算");
        }
        list.iter().map(|item| {
            if !item.is_object() {
                bail!("Douban 影片必须为对象");
            }
            let pic = match item.get("pic").filter(|value| value.is_object()) {
                Some(pic) => format!("{}{IMAGE_HEADERS}", Self::opt_string(pic, "normal")?),
                None => String::new(),
            };
            let remarks = match item.get("rating").filter(|value| value.is_object()) {
                Some(rating) => format!("评分：{}", Self::opt_string(rating, "value")?),
                None => String::new(),
            };
            Ok(json!({"vod_id":format!("msearch:{}",Self::opt_string(item,"id")?),"vod_name":Self::opt_string(item,"title")?,"vod_pic":pic,"vod_remarks":remarks}))
        }).collect()
    }
    fn filters() -> Result<Value> {
        // rfM.d statically decodes the bundled hex with the cyclic EBIzaq key.
        let mut filters: Value = serde_json::from_str(include_str!("douban/filters.json"))
            .context("Douban 内置筛选配置无效")?;
        // The installed result DTO inserts these fixed years before serialization.
        // They are literals in c/f.d, independent of the machine's current date.
        for tid in ["movie", "tv"] {
            let groups = filters[tid].as_array_mut().context("Douban 筛选分组无效")?;
            let years = groups
                .iter_mut()
                .find(|group| group["key"] == "年代")
                .context("Douban 年代分组缺失")?["value"]
                .as_array_mut()
                .context("Douban 年代选项无效")?;
            years.insert(1, json!({"n":"2027","v":"2027"}));
            years.insert(2, json!({"n":"2026","v":"2026"}));
        }
        Ok(filters)
    }
    async fn home(&self, request: &mut Request<'_>) -> Result<Value> {
        let response = self
            .api(
                self.home_root
                    .join("subject_collection/subject_real_time_hotest/items")?,
                request,
            )
            .await?;
        let classes = [
            ("hot_gaia", " 热门电影"),
            ("tv_hot", "热播剧集"),
            ("show_hot", "热播综艺"),
            ("movie", "电影筛选"),
            ("tv", "电视筛选"),
            ("rank_list_movie", "电影榜单"),
            ("rank_list_tv", "电视剧榜单"),
        ]
        .map(|(id, name)| json!({"type_id":id,"type_name":name}));
        // homeContent ignores its filter flag and always emits all filters.
        Ok(
            json!({"class":classes,"list":Self::cards(&response,"subject_collection_items")?,"filters":Self::filters()?,"parse":0,"jx":0}),
        )
    }
    fn extend(params: &Value) -> Result<serde_json::Map<String, Value>> {
        let extend = match params.get("extend") {
            None | Some(Value::Null) => serde_json::Map::new(),
            Some(value) => value
                .as_object()
                .context("Douban extend 必须为对象")?
                .clone(),
        };
        if extend.len() > 64 {
            bail!("Douban 筛选条件超过预算");
        }
        for (key, value) in &extend {
            if key.is_empty() || key.len() > 256 || key.chars().any(char::is_control) {
                bail!("Douban 筛选键无效");
            }
            if value.is_null() {
                continue;
            }
            let value = value.as_str().context("Douban 筛选值必须为字符串")?;
            if value.len() > MAX_FIELD || value.chars().any(char::is_control) {
                bail!("Douban 筛选值过长或包含控制字符");
            }
        }
        Ok(extend)
    }
    fn selection<'a>(
        extend: &'a serde_json::Map<String, Value>,
        key: &str,
        default: &'a str,
    ) -> &'a str {
        extend.get(key).and_then(Value::as_str).unwrap_or(default)
    }
    fn tags(extend: &serde_json::Map<String, Value>) -> Result<String> {
        let mut tags = String::new();
        // The original HashMap has no tag ordering guarantee. Retain every
        // selected value, including empty/null values; only the sort key is skipped.
        for (key, value) in extend {
            if key == "sort" {
                continue;
            }
            tags.push_str(value.as_str().unwrap_or("null"));
            tags.push(',');
            if tags.len() > MAX_TAGS {
                bail!("Douban 标签超过预算");
            }
        }
        // p/e0.q only removes the last character when Java length exceeds one.
        if tags.encode_utf16().count() > 1 {
            tags.pop();
        }
        Ok(tags)
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let tid = params["tid"].as_str().context("Douban 分类需要 tid")?;
        if tid.is_empty() || tid.len() > 256 || tid.chars().any(char::is_control) {
            bail!("Douban 分类 ID 为空或过长");
        }
        let pg = page(params)?;
        let extend = Self::extend(params)?;
        let (mut address, key) = match tid {
            "tv_hot" | "show_hot" | "rank_list_movie" | "rank_list_tv" => {
                let (selector, default) = match tid {
                    "tv_hot" => ("type", "tv_hot"),
                    "show_hot" => ("type", "show_hot"),
                    "rank_list_movie" => ("榜单", "movie_real_time_hotest"),
                    _ => ("榜单", "tv_real_time_hotest"),
                };
                let collection = Self::selection(&extend, selector, default);
                if collection.is_empty()
                    || collection.len() > 128
                    || !collection
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    bail!("Douban 榜单或分类选择无效");
                }
                (
                    self.root
                        .join(&format!("subject_collection/{collection}/items"))?,
                    "subject_collection_items",
                )
            }
            "hot_gaia" => {
                let mut address = self.root.join("movie/hot_gaia")?;
                address
                    .query_pairs_mut()
                    .append_pair("sort", Self::selection(&extend, "sort", "recommend"))
                    .append_pair("area", Self::selection(&extend, "area", "全部"));
                (address, "items")
            }
            _ => {
                let mut address = self.root.join(if tid == "tv" {
                    "tv/recommend"
                } else {
                    "movie/recommend"
                })?;
                address
                    .query_pairs_mut()
                    .append_pair("sort", Self::selection(&extend, "sort", "T"))
                    .append_pair("tags", &Self::tags(&extend)?);
                (address, "items")
            }
        };
        address
            .query_pairs_mut()
            .append_pair("start", &((pg - 1) * 20).to_string())
            .append_pair("count", "20");
        let response = self.api(address, request).await?;
        Ok(
            json!({"list":Self::cards(&response,key)?,"page":pg,"pagecount":i32::MAX,"limit":20,"total":i32::MAX,"parse":0,"jx":0}),
        )
    }
}
impl SourceAdapter for Douban {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" => self.home(request).await,
                "category" => self.category(params, request).await,
                _ => bail!("Douban 没有 {method} 的已安装协议实现"),
            }
        })
    }
}
