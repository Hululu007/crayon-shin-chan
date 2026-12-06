// Independently translated from the exact cached Yj1211 DEX. JAR SHA-256:
// ace8cb39979597eaa8121b540994a31d9b78ebe965613d13dad6a3da07003137.
// getRealUrl is the source's fixed JustLive room API, not a generic URL parser.
use super::*;

pub(super) const DEFAULT_ROOT: &str = "http://live.yj1211.work/api/live/";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; WOW64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/102.0.5005.134 YaBrowser/22.7.1.755 (beta) Yowser/2.5 Safari/537.36";
const MAX_ITEMS: usize = 2048;
const MAX_FILTERS: usize = 13;
const MAX_ROOM_BYTES: usize = 256;
const MAX_KEY_BYTES: usize = 2048;
const MAX_FIELD_BYTES: usize = 16 * 1024;
const CATEGORIES: [(&str, &str, &str); 6] = [
    ("推荐", "?", "all"),
    ("斗鱼", "ByPlatform?platform=douyu&", "douyu"),
    ("哔哩哔哩", "ByPlatform?platform=bilibili&", "bilibili"),
    ("虎牙", "ByPlatform?platform=huya&", "huya"),
    ("网易CC", "ByPlatform?platform=cc&", "cc"),
    ("抖音", "ByPlatform?platform=douyin&", "douyin"),
];
// detailContent at DEX code offset 678648 loops only i < 5 (PC 001bf-001c1),
// despite building an eleven-element array. Later quality keys are unreachable.
const QUALITIES: [(&str, &str); 5] = [
    ("OD", "原画"),
    ("HD", "超清"),
    ("SD", "高清"),
    ("LD", "清晣"),
    ("FD", "流畅"),
];

pub(super) struct Yj1211 {
    root: Url,
}
fn bounded(raw: &str, max: usize) -> Result<&str> {
    if raw.len() > max || raw.chars().any(char::is_control) {
        bail!("Yj1211 字段超过大小预算或包含控制字符");
    }
    Ok(raw)
}
fn field(row: &Value, key: &str) -> Result<String> {
    let value = match row.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(value @ (Value::String(_) | Value::Number(_) | Value::Bool(_))) => text(value),
        _ => bail!("Yj1211 {key} 需要标量字段"),
    };
    bounded(&value, MAX_FIELD_BYTES)?;
    Ok(value)
}
fn required(row: &Value, key: &str) -> Result<String> {
    let value = field(row, key)?;
    if value.is_empty() {
        bail!("Yj1211 响应缺少 {key}");
    }
    Ok(value)
}
fn platform(raw: &str) -> Result<&str> {
    if matches!(raw, "douyu" | "bilibili" | "huya" | "cc" | "douyin") {
        Ok(raw)
    } else {
        bail!("Yj1211 平台无效");
    }
}
fn room_identifier(raw: &str) -> Result<&str> {
    bounded(raw, MAX_ROOM_BYTES)?;
    if raw.is_empty() || raw.contains('&') {
        bail!("Yj1211 房间 ID 为空或含分隔符");
    }
    Ok(raw)
}
fn room_parts(raw: &str) -> Result<(&str, &str)> {
    let (plat, room) = raw
        .split_once('&')
        .context("Yj1211 ID 需要 platform&roomId")?;
    Ok((platform(plat)?, room_identifier(room)?))
}
fn data_rows(envelope: &Value) -> Result<&[Value]> {
    let rows = envelope["data"]
        .as_array()
        .context("Yj1211 响应缺少 data 数组")?;
    if rows.len() > MAX_ITEMS {
        bail!("Yj1211 条目超过大小预算");
    }
    Ok(rows)
}
fn room_card(row: &Value, search: bool) -> Result<Value> {
    let plat = required(row, if search { "platform" } else { "platForm" })?;
    let room = required(row, "roomId")?;
    let id = format!("{}&{}", platform(&plat)?, room_identifier(&room)?);
    Ok(json!({"vod_id":id,
        "vod_name":required(row,if search{"nickName"}else{"ownerName"})?,
        "vod_pic":field(row,if search{"headPic"}else{"roomPic"})?,
        "vod_remarks":field(row,if search{"cateName"}else{"categoryName"})?}))
}
fn media_url(raw: &str) -> Result<String> {
    bounded(raw, MAX_FIELD_BYTES)?;
    if raw.is_empty() || raw.trim() != raw || raw.contains('\\') {
        bail!("Yj1211 媒体地址为空或含非法字符");
    }
    // The installed parse=1 and UA contract cannot authorize native RTMP/RTSP
    // transports. Keep unsupported schemes explicit rather than claiming playback.
    let address = Url::parse(raw).context("Yj1211 媒体地址无效")?;
    validate_url(&address)?;
    Ok(raw.to_owned())
}

impl Yj1211 {
    pub fn new(site: &Value) -> Result<Self> {
        if let Some(raw) = site["native"].get("baseUrl").filter(|v| !v.is_null()) {
            let raw = raw.as_str().context("Yj1211 baseUrl 需要字符串")?;
            bounded(raw, MAX_FIELD_BYTES)?;
            if raw.trim() != raw || raw.contains('\\') {
                bail!("Yj1211 baseUrl 含非法字符");
            }
        }
        Ok(Self {
            root: base_url(site, "baseUrl", DEFAULT_ROOT)?,
        })
    }
    async fn api(
        &self,
        route: &str,
        query: &[(&str, String)],
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let mut address = self.root.join(route)?;
        address
            .query_pairs_mut()
            .extend_pairs(query.iter().map(|(k, v)| (*k, v.as_str())));
        let inherited = std::mem::replace(&mut request.headers, json!({}));
        let inherited_origin = std::mem::replace(&mut request.header_origin, self.root.origin());
        let result = async {
            let attempts = if matches!(route, "getRoomInfo" | "getRealUrl") {
                1
            } else {
                3
            };
            for attempt in 0..attempts {
                let (bytes, _) = request
                    .send_bytes(
                        address.clone(),
                        &json!({"User-Agent":UA}),
                        reqwest::Method::GET,
                        None,
                        MAX_RESPONSE_BYTES,
                    )
                    .await?;
                if !bytes.is_empty() {
                    let payload: Value =
                        serde_json::from_slice(&bytes).context("Yj1211 接口未返回合法 JSON")?;
                    if !payload.is_object() {
                        bail!("Yj1211 接口需要 JSON 对象");
                    }
                    return Ok(payload);
                }
                if attempt + 1 < attempts {
                    tokio::select! {
                        biased;
                        _ = request.cancel.cancelled() => bail!("请求已取消"),
                        _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                    }
                }
            }
            bail!("Yj1211 接口返回空响应")
        }
        .await;
        request.headers = inherited;
        request.header_origin = inherited_origin;
        result
    }
    async fn home(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let with_filters = match params.get("filter") {
            None => true,
            Some(value) => value.as_bool().context("Yj1211 filter 需要布尔值")?,
        };
        let data = self
            .api(
                "getRecommend",
                &[("page", "1".into()), ("size", "20".into())],
                request,
            )
            .await?;
        let cards = data_rows(&data)?
            .iter()
            .take(10)
            .map(|row| room_card(row, false))
            .collect::<Result<Vec<_>>>()?;
        let data = self.api("getAllAreas", &[], request).await?;
        let groups = data_rows(&data)?;
        if groups.len() > MAX_FILTERS {
            bail!("Yj1211 分区筛选超过大小预算");
        }
        let mut filters = Vec::new();
        for (i, group) in groups.iter().enumerate() {
            let rows = group.as_array().context("Yj1211 分区需要数组")?;
            if rows.is_empty() || rows.len() > MAX_ITEMS {
                bail!("Yj1211 分区为空或超过大小预算");
            }
            let name = required(&rows[0], "typeName")?;
            Self::area_part(&name)?;
            let mut values = vec![json!({"n":"全部","v":format!("{name}=all")})];
            for row in rows.iter().take(20) {
                let area = required(row, "areaName")?;
                Self::area_part(&area)?;
                values.push(json!({"n":area,"v":format!("{name}={area}")}));
            }
            filters.push(json!({"key":format!("typeName{i}"),"name":name,"value":values}));
        }
        let classes = CATEGORIES
            .iter()
            .map(|(name, tid, _)| json!({"type_name":name,"type_id":tid}))
            .collect::<Vec<_>>();
        let mut output = json!({"class":classes,"list":cards});
        if with_filters {
            let mut all = serde_json::Map::new();
            for (_, tid, _) in CATEGORIES {
                all.insert(tid.into(), json!(filters));
            }
            output["filters"] = Value::Object(all);
        }
        Ok(output)
    }
    fn area_part(raw: &str) -> Result<()> {
        bounded(raw, MAX_KEY_BYTES)?;
        if raw.is_empty() || raw.contains('=') {
            bail!("Yj1211 分区字段为空或含分隔符");
        }
        Ok(())
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let tid = params["tid"]
            .as_str()
            .context("Yj1211 分类需要 tid 字符串")?;
        let (_, _, selected_platform) = CATEGORIES
            .iter()
            .find(|(_, value, _)| *value == tid)
            .context("Yj1211 分类 ID 无效")?;
        let pg = page(params)?;
        let mut selected = Vec::new();
        if let Some(extend) = params.get("extend").filter(|v| !v.is_null()) {
            let extend = extend.as_object().context("Yj1211 extend 需要对象")?;
            if extend.len() > MAX_FILTERS {
                bail!("Yj1211 筛选输入超过大小预算");
            }
            for (key, value) in extend {
                let index = key
                    .strip_prefix("typeName")
                    .and_then(|v| v.parse::<usize>().ok())
                    .filter(|i| *i < MAX_FILTERS)
                    .context("Yj1211 筛选 key 无效")?;
                if key != &format!("typeName{index}") {
                    bail!("Yj1211 筛选 key 无效");
                }
                let raw = value.as_str().context("Yj1211 筛选值需要字符串")?;
                bounded(raw, MAX_KEY_BYTES * 2 + 1)?;
                let (kind, area) = raw
                    .split_once('=')
                    .context("Yj1211 筛选值需要 typeName=areaName")?;
                Self::area_part(kind)?;
                Self::area_part(area)?;
                // The installed source uses contains("all"), not equality.
                if !area.contains("all") {
                    selected.push((kind.to_owned(), area.to_owned()));
                }
            }
        }
        let by_area = selected.len() == 1;
        let mut query = vec![("page", pg.to_string())];
        let route = if by_area {
            query.push(("areaType", selected[0].0.clone()));
            query.push(("area", selected[0].1.clone()));
            "getRecommendByAreaAll"
        } else {
            query.push(("size", "20".into()));
            if *selected_platform == "all" {
                "getRecommend"
            } else {
                query.push(("platform", (*selected_platform).into()));
                "getRecommendByPlatform"
            }
        };
        let data = self.api(route, &query, request).await?;
        let mut cards = Vec::new();
        for row in data_rows(&data)? {
            if by_area && *selected_platform != "all" {
                let value = required(row, "platForm")?;
                platform(&value)?;
                if value != *selected_platform {
                    continue;
                }
            }
            cards.push(room_card(row, false)?);
        }
        if cards.is_empty() {
            cards.push(
                json!({"vod_id":111,"vod_name":"此页无符合","vod_pic":"","vod_remarks":"nothing"}),
            );
        }
        // These are installed-source pagination sentinels, not observed totals.
        Ok(json!({"page":pg,"pagecount":if by_area {50}else{i32::MAX},
            "limit":if by_area {1}else{90},"total":i32::MAX,"list":cards}))
    }
    async fn search(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        if page(params)? != 1 {
            bail!("Yj1211 安装版搜索没有分页协议");
        }
        let key = params["key"]
            .as_str()
            .context("Yj1211 搜索需要 key 字符串")?;
        bounded(key, MAX_KEY_BYTES)?;
        if key.is_empty() {
            bail!("Yj1211 搜索词为空");
        }
        let data = self
            .api(
                "search",
                &[
                    ("platform", "all".into()),
                    ("keyWords", key.into()),
                    ("isLive", "0".into()),
                ],
                request,
            )
            .await?;
        let cards = data_rows(&data)?
            .iter()
            .take(20)
            .map(|row| room_card(row, true))
            .collect::<Result<Vec<_>>>()?;
        Ok(json!({"list":cards}))
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        let (plat, room) = room_parts(&id)?;
        let query = [("platform", plat.into()), ("roomId", room.into())];
        let info = self.api("getRoomInfo", &query, request).await?;
        let info = info
            .get("data")
            .filter(|v| v.is_object())
            .context("Yj1211 房间详情缺少 data 对象")?;
        let name = required(info, "roomName")?;
        let pic = field(info, "roomPic")?;
        let owner = required(info, "ownerName")?;
        let canonical = required(info, "roomId")?;
        let category = field(info, "categoryName")?;
        let online = field(info, "online")?;
        let actual_platform = required(info, "platForm")?;
        platform(&actual_platform)?;
        let status = if field(info, "isLive")?.is_empty() {
            "录播"
        } else {
            "正在直播中"
        };
        // The DEX uses the original callback ID for both requests, even when
        // getRoomInfo supplies a different canonical roomId for display.
        let streams = self.api("getRealUrl", &query, request).await?;
        let streams = streams
            .get("data")
            .filter(|v| v.is_object())
            .context("Yj1211 播放详情缺少 data 对象")?;
        let mut episodes = Vec::new();
        for (key, label) in QUALITIES {
            let raw = field(streams, key)?;
            if !raw.is_empty() {
                episodes.push(format!("{label}${}", media_url(&raw)?));
            }
        }
        let urls = if episodes.is_empty() {
            "NoStream$nolink".to_owned()
        } else {
            episodes.join("#")
        };
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":name,"vod_pic":pic,"vod_area":actual_platform,
            "type_name":status,"vod_actor":format!("观看人数:{online}"),
            "vod_director":format!("{owner} RoomID:{canonical}"),"vod_content":category,
            "vod_play_from":"YJ1211","vod_play_url":urls}]}),
        )
    }
    fn player(&self, params: &Value) -> Result<Value> {
        let id = params["id"].as_str().context("Yj1211 播放需要 id 字符串")?;
        Ok(json!({"parse":1,"url":media_url(id)?,"playUrl":"","header":{"User-Agent":UA}}))
    }
}
impl SourceAdapter for Yj1211 {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            if request.cancel.is_cancelled() {
                bail!("请求已取消");
            }
            if !params.is_object() {
                bail!("Yj1211 参数需要对象");
            }
            match method {
                "home" => self.home(params, request).await,
                "category" => self.category(params, request).await,
                "search" => self.search(params, request).await,
                "detail" => self.detail(params, request).await,
                "player" => self.player(params),
                _ => bail!("Yj1211 不支持该能力"),
            }
        })
    }
}

#[cfg(test)]
#[path = "yj1211_tests.rs"]
mod tests;
