// Independently translated from the installed exact Jpys DEX in JAR SHA-256:
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha1::{Digest, Sha1};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const DEFAULT_ROOT: &str = "https://www.hkybqufgh.com/";
const SIGN_KEY: &str = "cb808529bae6b6be45ecfab29a4889bc";
const PLAYER_ORIGIN: &str = "https://www.ghw9zwp5.com";
const PLAYER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/117.0.0.0 Safari/537.36";
const MAX_ITEMS: usize = 20_000;
const MAX_FIELD: usize = 8192;
const MAX_TOKEN: usize = 64 * 1024;
const TOKEN: &str = "jpys:";

pub(super) struct Jpys {
    root: Url,
}
impl Jpys {
    pub fn new(site: &Value) -> Result<Self> {
        let ext = match site.get("ext") {
            None | Some(Value::Null) => "",
            Some(Value::String(ext)) => ext.as_str(),
            _ => bail!("Jpys ext 必须为根地址字符串"),
        };
        Ok(Self {
            root: base_url(
                site,
                "baseUrl",
                if ext.is_empty() { DEFAULT_ROOT } else { ext },
            )?,
        })
    }
    fn field_with_limit(value: &Value, key: &str, limit: usize) -> Result<String> {
        let raw = value
            .get(key)
            .with_context(|| format!("Jpys 缺少 {key} 字段"))?;
        let result = match raw {
            Value::String(raw) => raw.clone(),
            value => value.to_string(),
        };
        if result.len() > limit {
            bail!("Jpys 字段 {key} 超过大小上限");
        }
        Ok(result)
    }
    fn field(value: &Value, key: &str) -> Result<String> {
        Self::field_with_limit(value, key, MAX_FIELD)
    }
    fn array<'a>(value: &'a Value, label: &str) -> Result<&'a [Value]> {
        let rows = value
            .as_array()
            .with_context(|| format!("Jpys {label} 必须为数组"))?;
        if rows.len() > MAX_ITEMS {
            bail!("Jpys {label} 数量超过预算");
        }
        Ok(rows)
    }
    fn cards(value: &Value, search: bool) -> Result<Vec<Value>> {
        let mut cards = Vec::new();
        for item in Self::array(value, "影片列表")? {
            if !item.is_object() {
                bail!("Jpys 影片必须为对象");
            }
            if search && Self::field(item, "vodClass")? == "伦理" {
                continue;
            }
            // Init.e is created empty and this installed Init does not populate it.
            // No unrelated desktop setting is substituted for that external global map.
            cards.push(json!({
                "vod_id":Self::field(item,"vodId")?,
                "vod_name":Self::field(item,"vodName")?,
                "vod_pic":Self::field(item,"vodPic")?,
                "vod_remarks":Self::field(item,if search {"vodRemarks"} else {"vodVersion"})?,
            }));
        }
        Ok(cards)
    }
    fn filters() -> Value {
        let mut filters = serde_json::Map::new();
        for (tid, first, last) in [
            ("1", 2027, 2010),
            ("2", 2027, 2014),
            ("3", 2027, 2020),
            ("4", 2027, 2014),
        ] {
            let areas: &[&str] = if tid == "4" {
                &["中国大陆", "美国", "日本", "其他"]
            } else {
                &[
                    "中国大陆",
                    "中国香港",
                    "中国台湾",
                    "美国",
                    "日本",
                    "韩国",
                    "泰国",
                    "印度",
                    "其他",
                ]
            };
            let mut regions = vec![json!({"n":"全部","v":""})];
            regions.extend(areas.iter().map(|area| json!({"n":area,"v":area})));
            let mut years = vec![json!({"n":"全部","v":""})];
            // rfM.d's bundled years already include 2026; c/f.d inserts only missing 2027.
            years.extend(
                (last..=first)
                    .rev()
                    .map(|year| json!({"n":year.to_string(),"v":year.to_string()})),
            );
            if tid == "3" {
                years.push(json!({"n":"更早","v":"更早"}));
            }
            filters.insert(
                tid.to_owned(),
                json!([
                    {"name":"地区","key":"area","value":regions},
                    {"name":"年份","key":"year","value":years},
                ]),
            );
        }
        Value::Object(filters)
    }
    async fn api(
        &self,
        endpoint: &str,
        query: &[(&str, &str)],
        fields: &str,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("系统时间早于 Unix epoch")?
            .as_millis()
            .to_string();
        let canonical = format!("{fields}key={SIGN_KEY}&t={timestamp}");
        let md5 = format!("{:x}", md5::compute(canonical.as_bytes()));
        let sign = format!("{:x}", Sha1::digest(md5.as_bytes()));
        let headers = json!({"sign":sign,"T":timestamp,"Deviceid":"Deviceid"});
        let mut address = self.root.join(endpoint)?;
        if !query.is_empty() {
            address
                .query_pairs_mut()
                .extend_pairs(query.iter().copied());
        }
        // The installed API has exactly these signing headers; source cookies and
        // authorization overrides must not replace or accompany them.
        let original_headers = std::mem::replace(&mut request.headers, json!({}));
        let original_origin = std::mem::replace(&mut request.header_origin, address.origin());
        let response = request.json(address, &headers).await;
        request.headers = original_headers;
        request.header_origin = original_origin;
        response
    }
    async fn home(&self, request: &mut Request<'_>) -> Result<Value> {
        let response = self
            .api("api/mw-movie/anonymous/home/hotSearch", &[], "", request)
            .await?;
        Ok(json!({
            "class":[{"type_id":"1","type_name":"电影"},{"type_id":"2","type_name":"电视剧"},{"type_id":"4","type_name":"动漫"},{"type_id":"3","type_name":"综艺"}],
            "list":Self::cards(&response["data"],false)?,
            "filters":Self::filters(),"parse":0,"jx":0,
        }))
    }
    fn argument(params: &Value, key: &str, max: usize) -> Result<String> {
        let value = params[key]
            .as_str()
            .with_context(|| format!("Jpys {key} 必须为字符串"))?;
        if value.is_empty() || value.len() > max {
            bail!("Jpys {key} 为空或过长");
        }
        Ok(value.to_owned())
    }
    fn page_text(params: &Value) -> Result<String> {
        let value = match params.get("pg").or_else(|| params.get("page")) {
            None => "1".to_owned(),
            Some(Value::String(value)) => value.clone(),
            Some(Value::Number(value)) => value.to_string(),
            _ => bail!("Jpys 分页必须为正整数"),
        };
        if value.len() > 16 || !value.bytes().all(|b| b.is_ascii_digit()) {
            bail!("Jpys 分页必须为正整数");
        }
        let page: usize = value.parse().context("Jpys 分页必须为正整数")?;
        if !(1..=100_000).contains(&page) {
            bail!("Jpys 分页超过允许范围");
        }
        Ok(value)
    }
    fn selection(extend: &Value, key: &str) -> Result<String> {
        let value = match extend.get(key) {
            None | Some(Value::Null) => "",
            Some(Value::String(value)) => value.as_str(),
            _ => bail!("Jpys 筛选 {key} 必须为字符串"),
        };
        if value.len() > MAX_FIELD {
            bail!("Jpys 筛选 {key} 过长");
        }
        Ok(if value == "全部" { "" } else { value }.to_owned())
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let tid = Self::argument(params, "tid", MAX_FIELD)?;
        let pg = Self::page_text(params)?;
        let extend = &params["extend"];
        if !extend.is_null() && !extend.is_object() {
            bail!("Jpys 筛选参数必须为对象");
        }
        let area = Self::selection(extend, "area")?;
        let year = Self::selection(extend, "year")?;
        // The original reads by but neither its URL nor canonical signature uses it.
        Self::selection(extend, "by")?;
        let canonical = format!("area={area}&pageNum={pg}&type1={tid}&year={year}&");
        let response = self
            .api(
                "api/mw-movie/anonymous/video/list",
                &[
                    ("type1", &tid),
                    ("pageNum", &pg),
                    ("area", &area),
                    ("year", &year),
                ],
                &canonical,
                request,
            )
            .await?;
        Ok(json!({"list":Self::cards(&response["data"]["list"],false)?,"parse":0,"jx":0}))
    }
    async fn search(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        if page(params)? != 1 {
            bail!("Jpys 已安装搜索协议没有分页能力");
        }
        let key = Self::argument(params, "key", 2048)?;
        let canonical = format!("keyword={key}&pageNum=1&pageSize=8&");
        let response = self
            .api(
                "api/mw-movie/anonymous/video/searchByWord",
                &[("keyword", &key), ("pageNum", "1"), ("pageSize", "8")],
                &canonical,
                request,
            )
            .await?;
        Ok(json!({"list":Self::cards(&response["data"]["result"]["list"],true)?,"parse":0,"jx":0}))
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let ids = params["ids"].as_array().context("Jpys 详情需要 ids 数组")?;
        if ids.len() != 1 {
            bail!("Jpys 详情每次需要一个 ID");
        }
        let id = ids[0].as_str().context("Jpys 详情 ID 必须为字符串")?;
        if id.is_empty() || id.len() > MAX_FIELD {
            bail!("Jpys 详情 ID 为空或过长");
        }
        let response = self
            .api(
                "api/mw-movie/anonymous/video/detail",
                &[("id", id)],
                &format!("id={id}&"),
                request,
            )
            .await?;
        let data = &response["data"];
        if !data.is_object() {
            bail!("Jpys 详情 data 必须为对象");
        }
        let title = Self::field(data, "vodName")?;
        let content = if data.get("vodBlurb").is_some() {
            Self::field_with_limit(data, "vodBlurb", 1024 * 1024)?
        } else if data.get("vodContent").is_some() {
            Self::field_with_limit(data, "vodContent", 1024 * 1024)?
        } else {
            String::new()
        };
        let mut vod = json!({
            "vod_id":id,"vod_name":title,"vod_pic":Self::field(data,"vodPic")?,
            "vod_remarks":Self::field(data,"vodRemarks")?,"vod_area":Self::field(data,"vodArea")?,
            "vod_year":Self::field(data,"vodYear")?,"type_name":Self::field(data,"vodClass")?,
            "vod_actor":Self::field(data,"vodActor")?,"vod_director":Self::field(data,"vodDirector")?,
            "vod_content":content,
        });
        let mut episodes = Vec::new();
        let mut bytes = 0usize;
        for episode in Self::array(&data["episodeList"], "分集列表")? {
            let name = Self::field(episode, "name")?;
            let nid = Self::field(episode, "nid")?;
            // The legacy id@nid@title@index cannot represent a title containing @.
            // Keep its four values in a bounded opaque native token instead.
            let token = format!(
                "{TOKEN}{}",
                URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!([id, nid, title, name]))?)
            );
            let display = name.replace('#', "＃").replace('$', "＄");
            let entry = format!("{display}${token}");
            bytes = bytes
                .checked_add(entry.len() + 1)
                .context("Jpys 播放列表预算溢出")?;
            if bytes > MAX_RESPONSE_BYTES {
                bail!("Jpys 播放列表超过大小预算");
            }
            episodes.push(entry);
        }
        if !episodes.is_empty() {
            vod["vod_play_from"] = json!("在线播放");
            vod["vod_play_url"] = json!(episodes.join("#"));
        }
        Ok(json!({"list":[vod],"parse":0,"jx":0}))
    }
    fn player_fields(raw: &str) -> Result<[String; 4]> {
        if raw.is_empty() || raw.len() > MAX_TOKEN {
            bail!("Jpys 播放标识为空或过长");
        }
        let mut fields = if let Some(encoded) = raw.strip_prefix(TOKEN) {
            let bytes = URL_SAFE_NO_PAD
                .decode(encoded)
                .context("Jpys 播放标识编码无效")?;
            serde_json::from_slice::<[String; 4]>(&bytes).context("Jpys 播放标识结构无效")?
        } else {
            let mut parts = raw.trim_end_matches('@').split('@');
            let id = parts.next().unwrap_or_default();
            let nid = parts.next().context("Jpys 播放标识缺少 nid")?;
            let title = parts.next().context("Jpys 播放标识缺少作品名")?;
            [
                id.to_owned(),
                nid.to_owned(),
                title.to_owned(),
                parts.next().unwrap_or("1").to_owned(),
            ]
        };
        if fields.iter().any(|value| value.len() > MAX_FIELD)
            || fields[0].is_empty()
            || fields[1].is_empty()
        {
            bail!("Jpys 播放标识字段为空或过长");
        }
        if fields[3].is_empty() {
            fields[3] = "1".to_owned();
        }
        Ok(fields)
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let raw = params["id"].as_str().context("Jpys 播放标识必须为字符串")?;
        let [id, nid, title, index] = Self::player_fields(raw)?;
        let response = self
            .api(
                "api/mw-movie/anonymous/v2/video/episode/url",
                &[("id", &id), ("nid", &nid)],
                &format!("id={id}&nid={nid}&"),
                request,
            )
            .await?;
        let rows = Self::array(&response["data"]["list"], "播放地址列表")?;
        let first = rows.first().context("Jpys 播放地址列表为空")?;
        let url = http_media(&Self::field(first, "url")?)?;
        Ok(json!({
            "url":url,"parse":"0","playUrl":"",
            "header":serde_json::to_string(&json!({"User-Agent":PLAYER_UA,"Origin":PLAYER_ORIGIN,"Referer":PLAYER_ORIGIN}))?,
            "sourceDanmaku":{"kind":"match","title":title,"index":index,"vodUrl":""},
        }))
    }
}
impl SourceAdapter for Jpys {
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
                "search" => self.search(params, request).await,
                "detail" => self.detail(params, request).await,
                "player" => self.player(params, request).await,
                _ => bail!("Jpys 没有 {method} 的已安装协议实现"),
            }
        })
    }
}
