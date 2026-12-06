// Independent Rust implementation of protocol facts from the installed AppYQK DEX.
// Cached artifact SHA-256: e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{Rng, distributions::Alphanumeric};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const DEFAULT_ROOT: &str = "https://yzy0916.n0z6fkpuk.com/";
const APP_ID: &str = "e6ddefe09e0349739874563459f56c54";
const APP_KEY: &str = "3359de478f8d45638125e446a10ec541";
const MAX_ITEMS: usize = 20_000;
const MAX_LINES: usize = 128;
const MAX_QUALITIES: usize = 64;
const MAX_TOKEN_BYTES: usize = 64 * 1024;
const TOKEN: &str = "appyqk:";

pub(super) struct AppYQK {
    root: Url,
}
impl AppYQK {
    pub fn new(site: &Value) -> Result<Self> {
        // This installed class has fixed endpoints and no ext/init parser.
        Ok(Self {
            root: base_url(site, "baseUrl", DEFAULT_ROOT)?,
        })
    }
    fn headers() -> Value {
        json!({"User-Agent":"Dart/3.1 (dart:io)","Origin":"https://yqk1.app","Referer":"https://yqk1.app/"})
    }
    fn field(value: &Value, key: &str) -> Result<String> {
        let value = match value.get(key) {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(value)) => value.clone(),
            Some(Value::Number(value)) => value.to_string(),
            _ => bail!("AppYQK 字段 {key} 必须为字符串或数字"),
        };
        if value.len() > 8192 {
            bail!("AppYQK 字段 {key} 超过大小上限");
        }
        Ok(value)
    }
    fn required(value: &Value, key: &str) -> Result<String> {
        let value = Self::field(value, key)?;
        if value.is_empty() {
            bail!("AppYQK 字段 {key} 不能为空");
        }
        Ok(value)
    }
    fn array<'a>(value: &'a Value, key: &str, max: usize) -> Result<&'a [Value]> {
        let rows = value[key]
            .as_array()
            .with_context(|| format!("AppYQK 缺少 {key} 数组"))?;
        if rows.len() > max {
            bail!("AppYQK {key} 数量超过预算");
        }
        Ok(rows)
    }
    fn fields() -> Result<Vec<(&'static str, String)>> {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("系统时间早于 Unix epoch")?
            .as_millis();
        let request_id = rand::thread_rng()
            .sample_iter(&Alphanumeric)
            .take(32)
            .map(char::from)
            .collect();
        Ok(vec![
            ("appId", APP_ID.to_owned()),
            ("cus1tom", "aabbcc".to_owned()),
            ("deviceInfo", "Android".to_owned()),
            ("reqDomain", "yqk1.app".to_owned()),
            ("requestId", request_id),
            ("udid", format!("{millis:016x}")),
            ("version", "1.2.7.104".to_owned()),
        ])
    }
    async fn api(
        &self,
        endpoint: &str,
        fields: Vec<(&str, String)>,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let mut canonical = fields
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("&");
        canonical.push_str(&format!("&appKey={APP_KEY}"));
        let sign = format!("{:x}", md5::compute(canonical));
        // serde_json::Map sorts keys without preserve_order; the API signs insertion order.
        let mut pairs = Vec::with_capacity(fields.len() + 1);
        for (key, value) in fields {
            pairs.push(format!(
                "{}:{}",
                serde_json::to_string(key)?,
                serde_json::to_string(&value)?
            ));
        }
        pairs.push(format!("\"sign\":{}", serde_json::to_string(&sign)?));
        let (body, _) = request
            .send_bytes(
                self.root.join(endpoint)?,
                &Self::headers(),
                reqwest::Method::POST,
                Some((
                    format!("{{{}}}", pairs.join(",")).into_bytes(),
                    "application/json; charset=utf-8",
                )),
                MAX_RESPONSE_BYTES,
            )
            .await?;
        let response: Value =
            serde_json::from_slice(&body).context("AppYQK 接口未返回合法 JSON")?;
        response
            .get("data")
            .filter(|value| !value.is_null())
            .cloned()
            .context("AppYQK 接口缺少 data 数据")
    }
    fn list(rows: &[Value]) -> Result<Vec<Value>> {
        if rows.len() > MAX_ITEMS {
            bail!("AppYQK 影片数量超过预算");
        }
        rows.iter()
            .map(|row| {
                Ok(json!({
                    "vod_id":Self::required(row,"vodId")?,"vod_name":Self::required(row,"vodName")?,
                    "vod_pic":Self::field(row,"coverImg")?,"vod_remarks":Self::field(row,"remark")?
                }))
            })
            .collect()
    }
    async fn home(&self, request: &mut Request<'_>) -> Result<Value> {
        let data = self
            .api("v2/api/home/header", Self::fields()?, request)
            .await?;
        let mut classes = Vec::new();
        for row in Self::array(&data, "channeList", 512)? {
            let name = Self::required(row, "channelName")?;
            if matches!(name.as_str(), "短剧" | "体育") {
                continue;
            }
            classes.push(json!({"type_id":Self::required(row,"channelId")?,"type_name":name}));
        }
        Ok(json!({"class":classes,"list":[]}))
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        if page(params)? != 1 {
            bail!("AppYQK 安装版分类没有分页请求协议，仅支持第一页");
        }
        let id = Self::required(params, "tid")?;
        if !params["extend"].is_null() && !params["extend"].is_object() {
            bail!("AppYQK 筛选参数必须为对象");
        }
        let mut fields = Self::fields()?;
        fields.insert(1, ("channelId", id));
        let data = self
            .api("v2/api/channel/topicListView", fields, request)
            .await?;
        let mut list = Vec::new();
        for topic in Self::array(&data, "topicList", MAX_ITEMS)? {
            let rows = Self::array(topic, "vodList", MAX_ITEMS)?;
            if list.len().saturating_add(rows.len()) > MAX_ITEMS {
                bail!("AppYQK 影片数量超过预算");
            }
            list.extend(Self::list(rows)?);
        }
        Ok(json!({"page":1,"pagecount":1,"limit":i32::MAX,"total":list.len(),"list":list}))
    }
    async fn search(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        if page(params)? != 1 {
            bail!("AppYQK 安装版搜索没有分页请求协议，仅支持第一页");
        }
        let keyword = Self::required(params, "key")?;
        let mut fields = Self::fields()?;
        fields.insert(3, ("keyword", keyword));
        fields.insert(4, ("nextCount", "15".to_owned()));
        let data = self.api("v1/api/search/search", fields, request).await?;
        let mut rows = Vec::new();
        for row in Self::array(&data, "items", MAX_ITEMS)? {
            if !Self::field(row, "flags")?.contains("短剧") {
                rows.push(row.clone());
            }
        }
        Ok(json!({"list":Self::list(&rows)?}))
    }
    fn playlist_name(value: &str) -> String {
        value.replace('$', "＄").replace('#', "＃")
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        let mut fields = Self::fields()?;
        fields.push(("vodId", id.clone()));
        let data = self.api("v2/api/vodInfo/index", fields, request).await?;
        let title = Self::required(&data, "vodName")?;
        let mut actors = Vec::new();
        if data.get("actorList").is_some() {
            for actor in Self::array(&data, "actorList", MAX_ITEMS)? {
                actors.push(Self::required(actor, "vodWorkerName")?);
            }
        }
        let mut vod = json!({
            "vod_id":id,"vod_name":title,"vod_area":Self::field(&data,"areaName")?,"vod_year":Self::field(&data,"year")?,
            "vod_pic":Self::field(&data,"coverImg")?,"vod_content":Self::field(&data,"intro")?,
            "vod_remarks":Self::field(&data,"updateRemark")?,"vod_actor":actors.join(" ")
        });
        let players = Self::array(&data, "playerList", MAX_LINES)?;
        if players.is_empty() {
            bail!("AppYQK 详情没有播放线路");
        }
        let mut names = Vec::new();
        let mut lines = Vec::new();
        let mut count = 0usize;
        for player in players {
            let name = Self::required(player, "playerName")?;
            let total = Self::required(player, "totalEpCount")?;
            let episodes = Self::array(player, "epList", MAX_ITEMS)?;
            count = count.saturating_add(episodes.len());
            if episodes.is_empty() || count > MAX_ITEMS {
                bail!("AppYQK 剧集为空或超过预算");
            }
            let mut urls = Vec::new();
            for (index, episode) in episodes.iter().enumerate() {
                let name = Self::required(episode, "epName")?;
                let token=format!("{TOKEN}{}",URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({
                    "epId":Self::required(episode,"epId")?,"title":title,"epName":name,"index":(index+1).to_string()
                }))?));
                if token.len() > MAX_TOKEN_BYTES {
                    bail!("AppYQK 播放标识超过大小上限");
                }
                urls.push(format!("{}{}{}", Self::playlist_name(&name), '$', token));
            }
            names.push(format!("{}共({total})集", Self::playlist_name(&name)));
            lines.push(urls.join("#"));
        }
        vod["vod_play_from"] = json!(names.join("$$$"));
        vod["vod_play_url"] = json!(lines.join("$$$"));
        Ok(json!({"list":[vod]}))
    }
    fn player_token(params: &Value) -> Result<Value> {
        let raw = params["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= MAX_TOKEN_BYTES)
            .context("AppYQK 播放标识为空、类型无效或过长")?;
        let token = if let Some(encoded) = raw.strip_prefix(TOKEN) {
            let bytes = URL_SAFE_NO_PAD
                .decode(encoded)
                .context("AppYQK 播放标识不是 Base64")?;
            serde_json::from_slice::<Value>(&bytes).context("AppYQK 播放标识不是 JSON")?
        } else {
            let fields = raw.split('|').collect::<Vec<_>>();
            if !(3..=4).contains(&fields.len()) {
                bail!("AppYQK 旧播放标识需要三或四个字段");
            }
            json!({"epId":fields[0],"title":fields[1],"epName":fields[2],"index":fields.get(3).copied().unwrap_or(fields[2])})
        };
        for field in ["epId", "title", "epName", "index"] {
            Self::required(&token, field)?;
        }
        Ok(token)
    }
    fn can_play(value: &Value) -> Result<bool> {
        match value.get("canPlay") {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(value)) => Ok(*value),
            Some(Value::String(value)) if value.eq_ignore_ascii_case("true") => Ok(true),
            Some(Value::String(value)) if value.eq_ignore_ascii_case("false") => Ok(false),
            _ => bail!("AppYQK canPlay 必须为布尔值"),
        }
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let token = Self::player_token(params)?;
        let episode = Self::required(&token, "epId")?;
        let mut fields = Self::fields()?;
        fields.push(("vodEpId", episode.clone()));
        let data = self.api("v2/api/vodInfo/epDetail", fields, request).await?;
        let qualities = data.as_array().context("AppYQK 清晰度 data 必须为数组")?;
        if qualities.len() > MAX_QUALITIES {
            bail!("AppYQK 清晰度数量超过预算");
        }
        let mut available = Vec::new();
        for quality in qualities {
            if Self::can_play(quality)? {
                available.push((
                    Self::required(quality, "showName")?,
                    Self::required(quality, "vodResolution")?,
                ));
            }
        }
        if available.is_empty() {
            bail!("AppYQK 没有可播放清晰度");
        }
        let mut urls = Vec::new();
        for (name, resolution) in available {
            let mut fields = Self::fields()?;
            fields.insert(3, ("epId", episode.clone()));
            fields.push(("vodResolution", resolution));
            let data = self.api("v2/api/vodInfo/playUrl", fields, request).await?;
            let url = http_media(&Self::required(&data, "playUrl")?)?;
            // The DEX supplies only these public media headers. Never copy API credentials,
            // cookies, response headers or signatures to any candidate destination.
            urls.push(json!({"name":name,"url":url,"header":Self::headers()}));
        }
        Ok(json!({
            "parse":0,"url":urls[0]["url"],"header":urls[0]["header"],"urls":urls,
            "sourceDanmaku":{"kind":"match","title":Self::required(&token,"title")?,"index":Self::required(&token,"index")?,"vodUrl":""}
        }))
    }
}
impl SourceAdapter for AppYQK {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            if request.header_origin != self.root.origin() {
                request.headers = json!({});
            }
            request.header_origin = self.root.origin();
            match method {
                "home" => self.home(request).await,
                "homeVideo" => Ok(json!({"list":[]})),
                "category" => self.category(params, request).await,
                "search" => self.search(params, request).await,
                "detail" => self.detail(params, request).await,
                "player" => self.player(params, request).await,
                _ => bail!("AppYQK 不支持该能力"),
            }
        })
    }
}
