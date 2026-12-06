// Independently translated from the cached exact Alllive DEX (SHA-256
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f).
// The similarly named public ALLLive is a different adapter and is not used.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::{
    collections::HashSet,
    time::{SystemTime, UNIX_EPOCH},
};

const UA: &str =
    "Mozilla/5.0 (Linux; Android 12) AppleWebKit/537.36 Chrome/120 Mobile Safari/537.36";
const MAX_ITEMS: usize = 2048;
const TOKEN: &str = "alllive:";

pub(super) struct Alllive {
    huya: Url,
    huya_profile: Url,
    huya_categories: Url,
    douyu: Url,
    douyu_mobile: Url,
    bili: Url,
    douyu_cookie: String,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Play {
    platform: String,
    room: String,
    name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    rate: String,
}
fn platform(value: &str) -> Result<&str> {
    if matches!(value, "huya" | "douyu" | "bili") {
        Ok(value)
    } else {
        bail!("Alllive 平台无效");
    }
}
fn identifier(value: &str) -> Result<&str> {
    if value.is_empty()
        || value.len() > 256
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'~'))
    {
        bail!("Alllive 房间或分类 ID 无效");
    }
    Ok(value)
}
fn encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}
fn decode(value: &str) -> String {
    url::form_urlencoded::parse(format!("v={value}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}
fn md5(value: &str) -> String {
    format!("{:x}", md5::compute(value.as_bytes()))
}
fn millis() -> Result<u128> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())
}
fn list(value: &Value) -> Result<&[Value]> {
    let rows = value.as_array().context("Alllive 接口缺少列表")?;
    if rows.len() > MAX_ITEMS {
        bail!("Alllive 列表超过项目预算");
    }
    Ok(rows)
}
fn checked_data(payload: &Value) -> Result<&Value> {
    for field in ["code", "error"] {
        if let Some(value) = payload.get(field)
            && !value.is_null()
            && !matches!(text(value).as_str(), "" | "0")
        {
            bail!("Alllive 平台接口返回错误");
        }
    }
    if let Some(value) = payload.get("status")
        && let Ok(status) = text(value).parse::<f64>()
        && status != 0.0
        && status != 200.0
    {
        bail!("Alllive 平台接口返回错误");
    }
    let data = payload.get("data").context("Alllive 接口缺少 data")?;
    if data.is_null() {
        bail!("Alllive 接口 data 为空");
    }
    Ok(data)
}
fn bounded_push<T>(items: &mut Vec<T>, item: T) -> Result<()> {
    if items.len() >= MAX_ITEMS {
        bail!("Alllive 列表或播放线路超过项目预算");
    }
    items.push(item);
    Ok(())
}
fn nonempty(value: &Value, fields: &[&str]) -> String {
    fields
        .iter()
        .map(|key| s(value, key))
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}
fn cookie_value<'a>(cookie: &'a str, name: &str) -> Option<&'a str> {
    cookie
        .split(';')
        .filter_map(|part| part.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, v)| v)
}
fn base(site: &Value, field: &str, default: &str) -> Result<Url> {
    let field = if s(&site["native"], field).is_empty() {
        "baseUrl"
    } else {
        field
    };
    base_url(site, field, default)
}
fn endpoint(base: &Url, path: &str, query: &[(&str, String)]) -> Result<Url> {
    let mut address = base.join(path)?;
    if address.origin() != base.origin() {
        bail!("Alllive 端点越过平台站点");
    }
    if !query.is_empty() {
        address
            .query_pairs_mut()
            .extend_pairs(query.iter().map(|(k, v)| (*k, v.as_str())));
    }
    Ok(address)
}
fn media_headers(platform: &str) -> Value {
    let origin = match platform {
        "huya" => "https://www.huya.com",
        "douyu" => "https://www.douyu.com",
        _ => "https://live.bilibili.com",
    };
    json!({"User-Agent":UA,"Referer":format!("{origin}/"),"Origin":origin})
}
fn media_url(raw: &str) -> Result<String> {
    if crate::media::is_live_transport(raw) {
        crate::media::validate_live_transport(raw)?;
        Ok(raw.to_owned())
    } else {
        http_media(raw)
    }
}
fn card(platform: &str, id: &str, name: &str, pic: &str, remark: &str, folder: bool) -> Value {
    json!({"vod_id":id,"vod_name":name,"vod_pic":pic,"vod_remarks":remark,"vod_tag":if folder{"folder"}else{"video"},"style":if folder{json!({"type":"rect","ratio":1})}else{json!({})},"platform":platform})
}
fn category_card(platform: &str, id: &str, name: &str, pic: &str) -> Value {
    card(
        platform,
        &format!("room|{platform}|{id}"),
        name,
        pic,
        "",
        true,
    )
}
fn room_card(
    platform: &str,
    row: &Value,
    id_keys: &[&str],
    name_keys: &[&str],
    pic_keys: &[&str],
    heat_keys: &[&str],
) -> Option<Value> {
    let id = nonempty(row, id_keys);
    if identifier(&id).is_err() {
        return None;
    }
    let name = nonempty(row, name_keys);
    let name = if name.is_empty() {
        format!("直播间 {id}")
    } else {
        name
    };
    let heat = nonempty(row, heat_keys);
    Some(card(
        platform,
        &format!("play|{platform}|{id}|{}", encode(&name)),
        &name,
        &nonempty(row, pic_keys),
        &format!("🔥{heat}"),
        false,
    ))
}
impl Alllive {
    pub fn new(site: &Value) -> Result<Self> {
        let raw = match &site["ext"] {
            Value::Null => String::new(),
            Value::String(v) => v.clone(),
            Value::Object(_) => site["ext"].to_string(),
            _ => bail!("Alllive ext 必须是字符串或对象"),
        };
        let cookie = if raw.trim_start().starts_with('{') {
            let ext: Value = serde_json::from_str(&raw).context("Alllive ext 不是合法 JSON")?;
            if ext
                .get("douyu_cookie")
                .is_some_and(|v| !v.is_string() && !v.is_null())
            {
                bail!("Alllive 斗鱼 Cookie 必须是字符串");
            }
            s(&ext, "douyu_cookie")
        } else if let Some(value) = raw.strip_prefix("douyu_cookie=") {
            value.to_owned()
        } else if raw.contains("acf_auth=") {
            raw
        } else {
            String::new()
        };
        if cookie.len() > 16 * 1024 || cookie.chars().any(|c| c.is_control()) {
            bail!("Alllive 斗鱼 Cookie 格式无效");
        }
        Ok(Self {
            huya: base(site, "huyaBaseUrl", "https://www.huya.com/")?,
            huya_profile: base(site, "huyaProfileBaseUrl", "https://mp.huya.com/")?,
            huya_categories: base(site, "huyaCategoryBaseUrl", "https://live.cdn.huya.com/")?,
            douyu: base(site, "douyuBaseUrl", "https://www.douyu.com/")?,
            douyu_mobile: base(site, "douyuMobileBaseUrl", "https://m.douyu.com/")?,
            bili: base(site, "biliBaseUrl", "https://api.live.bilibili.com/")?,
            douyu_cookie: cookie,
        })
    }
    async fn fetch(
        &self,
        platform: &str,
        address: Url,
        form: Option<&[(String, String)]>,
        cookie: bool,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let mut headers = media_headers(platform);
        if platform == "huya" {
            headers["Referer"] = json!("https://m.huya.com/");
        }
        if platform == "douyu" && form.is_some() {
            headers["Referer"] = json!(format!(
                "https://www.douyu.com/{}",
                identifier(address.path().rsplit('/').next().unwrap_or_default())?
            ));
        }
        if cookie
            && platform == "douyu"
            && address.origin() == self.douyu.origin()
            && !self.douyu_cookie.is_empty()
        {
            headers["Cookie"] = json!(self.douyu_cookie);
        }
        // Only the platform-specific cookie above is authorized. A site's API
        // credentials must never flow from one live platform into another.
        let saved_headers = std::mem::replace(&mut request.headers, json!({}));
        let saved_origin = std::mem::replace(&mut request.header_origin, address.origin());
        let result = if let Some(form) = form {
            request.post_form(address, &headers, form).await
        } else {
            request.json(address, &headers).await
        };
        request.headers = saved_headers;
        request.header_origin = saved_origin;
        result
    }
    async fn categories(&self, platform: &str, request: &mut Request<'_>) -> Result<Vec<Value>> {
        let mut result = Vec::new();
        let mut seen = HashSet::new();
        match platform {
            "huya" => {
                for buss in ["1", "2", "8"] {
                    let payload = self
                        .fetch(
                            platform,
                            endpoint(
                                &self.huya_categories,
                                "liveconfig/game/bussLive",
                                &[("bussType", buss.into())],
                            )?,
                            None,
                            false,
                            request,
                        )
                        .await?;
                    for row in list(checked_data(&payload)?)? {
                        let id = nonempty(row, &["gid"]);
                        let name = s(row, "gameFullName");
                        if identifier(&id).is_ok() && !name.is_empty() && seen.insert(id.clone()) {
                            bounded_push(
                                &mut result,
                                category_card(
                                    platform,
                                    &id,
                                    &name,
                                    &format!(
                                        "https://huyaimg.msstatic.com/cdnimage/game/{id}-MS.png"
                                    ),
                                ),
                            )?;
                        }
                    }
                }
            }
            "douyu" => {
                let payload = self
                    .fetch(
                        platform,
                        endpoint(&self.douyu_mobile, "api/cate/list", &[])?,
                        None,
                        false,
                        request,
                    )
                    .await?;
                for row in list(&checked_data(&payload)?["cate2Info"])? {
                    let id = nonempty(row, &["cate2Id"]);
                    let short = s(row, "shortName");
                    let name = s(row, "cate2Name");
                    if identifier(&id).is_ok() && !name.is_empty() && seen.insert(id.clone()) {
                        let category = if short.is_empty() {
                            id
                        } else {
                            format!("{short}~{id}")
                        };
                        bounded_push(
                            &mut result,
                            category_card(platform, &category, &name, &s(row, "pic")),
                        )?;
                    }
                }
            }
            _ => {
                let payload = self
                    .fetch(
                        platform,
                        endpoint(&self.bili, "room/v1/Area/getList", &[])?,
                        None,
                        false,
                        request,
                    )
                    .await?;
                for parent in list(checked_data(&payload)?)? {
                    let parent_id = s(parent, "id");
                    identifier(&parent_id)?;
                    for row in list(&parent["list"])? {
                        let id = s(row, "id");
                        let name = s(row, "name");
                        if identifier(&id).is_ok() && !name.is_empty() && seen.insert(id.clone()) {
                            bounded_push(
                                &mut result,
                                category_card(
                                    platform,
                                    &format!("{parent_id}~{id}"),
                                    &name,
                                    &s(row, "pic"),
                                ),
                            )?;
                        }
                    }
                }
            }
        }
        if result.len() > MAX_ITEMS {
            bail!("Alllive 分类超过项目预算");
        }
        if result.is_empty() {
            let fallback: &[(&str, &str)] = match platform {
                "huya" => &[
                    ("1", "英雄联盟"),
                    ("2", "单机热游"),
                    ("2135", "一起看"),
                    ("2336", "王者荣耀"),
                    ("2168", "颜值"),
                    ("1663", "星秀"),
                ],
                "douyu" => &[
                    ("LOL", "英雄联盟"),
                    ("TVgame", "单机热游"),
                    ("wzry", "手游休闲"),
                    ("yz", "颜值"),
                    ("smkj", "科技文化"),
                    ("yqk", "娱乐天地"),
                ],
                _ => &[
                    ("86", "英雄联盟"),
                    ("329", "无畏契约"),
                    ("89", "CS2"),
                    ("260", "lol云顶之弈"),
                    ("92", "DOTA2"),
                    ("91", "炉石传说"),
                    ("666", "永劫无间"),
                    ("80", "吃鸡行动"),
                ],
            };
            result.extend(
                fallback
                    .iter()
                    .map(|(id, name)| category_card(platform, id, name, "")),
            );
        }
        Ok(result)
    }
    async fn rooms(
        &self,
        platform: &str,
        category: &str,
        pg: usize,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        identifier(category)?;
        let mut cards = Vec::new();
        match platform {
            "huya" => {
                let payload = self
                    .fetch(
                        platform,
                        endpoint(
                            &self.huya,
                            "cache.php",
                            &[
                                ("m", "LiveList".into()),
                                ("do", "getLiveListByPage".into()),
                                ("gameId", category.into()),
                                ("tagAll", "0".into()),
                                ("page", pg.to_string()),
                            ],
                        )?,
                        None,
                        false,
                        request,
                    )
                    .await?;
                for row in list(&checked_data(&payload)?["datas"])? {
                    if let Some(card) = room_card(
                        platform,
                        row,
                        &["profileRoom", "roomId"],
                        &["roomName", "nick"],
                        &["screenshot"],
                        &["totalCount"],
                    ) {
                        cards.push(card);
                    }
                }
            }
            "douyu" => {
                let (short, cate) = category.split_once('~').unwrap_or((category, ""));
                if category == "1" || short.eq_ignore_ascii_case("LOL") {
                    let payload = self
                        .fetch(
                            platform,
                            endpoint(
                                &self.douyu,
                                &format!("gapi/rkc/directory/mixListV1/3_32/{pg}"),
                                &[],
                            )?,
                            None,
                            false,
                            request,
                        )
                        .await?;
                    for row in list(&checked_data(&payload)?["rl"])? {
                        if let Some(card) =
                            room_card(platform, row, &["rid"], &["rn"], &["rs1"], &["ol"])
                        {
                            cards.push(card);
                        }
                    }
                }
                if cards.is_empty() {
                    let payload = self
                        .fetch(
                            platform,
                            endpoint(
                                &self.douyu_mobile,
                                "api/room/list",
                                &[("page", pg.to_string()), ("type", short.into())],
                            )?,
                            None,
                            false,
                            request,
                        )
                        .await?;
                    for row in list(&checked_data(&payload)?["list"])? {
                        let actual = nonempty(row, &["cate2Id", "cateId"]);
                        if !cate.is_empty() && !actual.is_empty() && actual != cate {
                            continue;
                        }
                        if let Some(card) = room_card(
                            platform,
                            row,
                            &["rid"],
                            &["roomName"],
                            &["roomSrc"],
                            &["hn"],
                        ) {
                            cards.push(card);
                        }
                    }
                }
            }
            _ => {
                let (parent, area) = category.split_once('~').unwrap_or(("2", category));
                let payload = self
                    .fetch(
                        platform,
                        endpoint(
                            &self.bili,
                            "room/v3/area/getRoomList",
                            &[
                                ("platform", "web".into()),
                                ("parent_area_id", parent.into()),
                                ("area_id", area.into()),
                                ("sort_type", "online".into()),
                                ("page", pg.to_string()),
                                ("page_size", "30".into()),
                            ],
                        )?,
                        None,
                        false,
                        request,
                    )
                    .await?;
                for row in list(&checked_data(&payload)?["list"])? {
                    if let Some(card) = room_card(
                        platform,
                        row,
                        &["roomid"],
                        &["title", "uname"],
                        &["user_cover", "cover"],
                        &["online"],
                    ) {
                        cards.push(card);
                    }
                }
            }
        }
        let mut seen = HashSet::new();
        cards.retain(|card| seen.insert(s(card, "vod_id")));
        Ok(
            json!({"page":pg,"pagecount":if cards.is_empty(){pg}else{pg+1},"limit":cards.len(),"total":cards.len(),"list":cards}),
        )
    }
    async fn douyu_play(&self, room: &str, rate: &str, request: &mut Request<'_>) -> Result<Value> {
        identifier(room)?;
        identifier(rate)?;
        let did = cookie_value(&self.douyu_cookie, "dy_did")
            .or_else(|| cookie_value(&self.douyu_cookie, "acf_did"))
            .filter(|v| !v.is_empty())
            .unwrap_or("10000000000000000000000000001501");
        if did.len() > 256 || did.chars().any(|c| c.is_control()) {
            bail!("Alllive 斗鱼设备标识无效");
        }
        let payload = self
            .fetch(
                "douyu",
                endpoint(
                    &self.douyu,
                    "wgapi/livenc/liveweb/websec/getEncryption",
                    &[("did", did.into())],
                )?,
                None,
                true,
                request,
            )
            .await?;
        let challenge = checked_data(&payload)?;
        let mut rand = s(challenge, "rand_str");
        let key = s(challenge, "key");
        let times = challenge["enc_time"]
            .as_i64()
            .context("Alllive 斗鱼挑战次数无效")?;
        if !(0..=10_000).contains(&times)
            || rand.is_empty()
            || key.is_empty()
            || rand.len() > 4096
            || key.len() > 4096
        {
            bail!("Alllive 斗鱼挑战格式或计算预算无效");
        }
        for _ in 0..times {
            rand = md5(&format!("{rand}{key}"));
        }
        let tt = (millis()? / 1000).to_string();
        let auth = md5(&format!("{rand}{key}{room}{tt}"));
        let form = vec![
            ("v".into(), "22032021".into()),
            ("did".into(), did.into()),
            ("tt".into(), tt),
            ("auth".into(), auth),
            ("enc_data".into(), s(challenge, "enc_data")),
            ("rate".into(), rate.into()),
        ];
        let payload = self
            .fetch(
                "douyu",
                endpoint(&self.douyu, &format!("lapi/live/getH5PlayV1/{room}"), &[])?,
                Some(&form),
                true,
                request,
            )
            .await?;
        Ok(checked_data(&payload)?.clone())
    }
    fn douyu_url(data: &Value) -> Result<String> {
        let root = s(data, "rtmp_url");
        let name = s(data, "rtmp_live");
        if root.is_empty() || name.is_empty() {
            bail!("Alllive 斗鱼直播间未开播或缺少媒体地址");
        }
        media_url(&format!("{}/{name}", root.trim_end_matches('/')))
    }
    async fn plays(
        &self,
        platform: &str,
        room: &str,
        request: &mut Request<'_>,
    ) -> Result<Vec<Play>> {
        identifier(room)?;
        let mut plays = Vec::new();
        match platform {
            "douyu" => {
                let data = self.douyu_play(room, "0", request).await?;
                let url = Self::douyu_url(&data)?;
                if let Some(rates) = data.get("multirates").filter(|v| !v.is_null()) {
                    for (i, row) in list(rates)?.iter().enumerate() {
                        let mut rate = s(row, "rate");
                        if rate == "0" && !s(&data, "rate").is_empty() {
                            rate = s(&data, "rate");
                        }
                        identifier(&rate)?;
                        let name = s(row, "name");
                        bounded_push(
                            &mut plays,
                            Play {
                                platform: platform.into(),
                                room: room.into(),
                                name: if name.is_empty() {
                                    format!("线路{}", i + 1)
                                } else {
                                    name
                                },
                                url: String::new(),
                                rate,
                            },
                        )?;
                    }
                }
                if plays.is_empty() {
                    plays.push(Play {
                        platform: platform.into(),
                        room: room.into(),
                        name: "高清".into(),
                        url,
                        rate: "0".into(),
                    });
                }
            }
            "huya" => {
                let payload = self
                    .fetch(
                        platform,
                        endpoint(
                            &self.huya_profile,
                            "cache.php",
                            &[
                                ("m", "Live".into()),
                                ("do", "profileRoom".into()),
                                ("roomid", room.into()),
                            ],
                        )?,
                        None,
                        false,
                        request,
                    )
                    .await?;
                let data = checked_data(&payload)?;
                if matches!(s(data, "liveStatus").as_str(), "OFF" | "REPLAY") {
                    bail!("Alllive 虎牙直播间未开播");
                }
                let stream = data
                    .get("stream")
                    .filter(|v| v.is_object())
                    .context("Alllive 虎牙缺少直播流")?;
                for format in ["flv", "hls"] {
                    if let Some(lines) = stream[format].get("multiLine").filter(|v| !v.is_null()) {
                        let rates = huya_rates(&stream[format])?;
                        for (line, row) in list(lines)?.iter().enumerate() {
                            let url = s(row, "url");
                            if url.is_empty() {
                                continue;
                            }
                            let cdn = nonempty(row, &["cdnType", "sCdnType"]);
                            for (rate, label) in &rates {
                                let url = ratio(&url, *rate)?;
                                bounded_push(
                                    &mut plays,
                                    Play {
                                        platform: platform.into(),
                                        room: room.into(),
                                        name: format!(
                                            "{label} {format} {}",
                                            if cdn.is_empty() {
                                                format!("线路{}", line + 1)
                                            } else {
                                                cdn.clone()
                                            }
                                        ),
                                        url,
                                        rate: rate.to_string(),
                                    },
                                )?;
                            }
                        }
                    }
                }
                if plays.is_empty() {
                    let entries = list(&stream["baseSteamInfoList"])?;
                    let rates = huya_rates(&stream["hls"])?;
                    for (line, row) in entries.iter().enumerate() {
                        let origin = s(row, "sHlsUrl");
                        let name = s(row, "sStreamName");
                        if origin.is_empty() || name.is_empty() {
                            continue;
                        }
                        let anti = s(row, "sHlsAntiCode");
                        let cdn = nonempty(row, &["sCdnType"]);
                        let signed_rates = if anti.is_empty()
                            && stream["hls"]["rateArray"]
                                .as_array()
                                .is_none_or(Vec::is_empty)
                        {
                            vec![
                                (0, "原画".into()),
                                (2000, "高清".into()),
                                (4000, "超清".into()),
                                (8000, "蓝光".into()),
                            ]
                        } else {
                            rates.clone()
                        };
                        for (rate, label) in signed_rates {
                            let url = if anti.is_empty() {
                                huya_adr(
                                    &origin,
                                    &name,
                                    &nonempty(&data["profileInfo"], &["uid"]),
                                    rate,
                                    millis()?,
                                )?
                            } else {
                                let suffix = nonempty(row, &["sHlsUrlSuffix"]);
                                let suffix = if suffix.is_empty() { "m3u8" } else { &suffix };
                                http_media(&format!(
                                    "{}/{}.{}?{}",
                                    origin.trim_end_matches('/'),
                                    name,
                                    suffix,
                                    anti.trim_start_matches('?')
                                ))
                                .and_then(|url| ratio(&url, rate))?
                            };
                            bounded_push(
                                &mut plays,
                                Play {
                                    platform: platform.into(),
                                    room: room.into(),
                                    name: format!(
                                        "{label} hls {}",
                                        if cdn.is_empty() {
                                            format!("线路{}", line + 1)
                                        } else {
                                            cdn.clone()
                                        }
                                    ),
                                    url,
                                    rate: rate.to_string(),
                                },
                            )?;
                        }
                    }
                }
            }
            _ => {
                let payload = self
                    .fetch(
                        platform,
                        endpoint(
                            &self.bili,
                            "xlive/web-room/v2/index/getRoomPlayInfo",
                            &[
                                ("room_id", room.into()),
                                ("protocol", "1".into()),
                                ("format", "0,1,2".into()),
                                ("codec", "0,1".into()),
                                ("qn", "10000".into()),
                                ("platform", "h5".into()),
                                ("ptype", "8".into()),
                            ],
                        )?,
                        None,
                        false,
                        request,
                    )
                    .await?;
                let data = checked_data(&payload)?;
                if data["live_status"].as_i64() == Some(0) {
                    bail!("Alllive 哔哩直播间未开播");
                }
                for stream in list(&data["playurl_info"]["playurl"]["stream"])? {
                    for format in list(&stream["format"])? {
                        for codec in list(&format["codec"])? {
                            let qn = codec["current_qn"].as_u64().unwrap_or(0);
                            let quality = if qn >= 10000 {
                                "原画"
                            } else if qn >= 400 {
                                "超清"
                            } else if qn >= 250 {
                                "高清"
                            } else {
                                "流畅"
                            };
                            for (i, info) in list(&codec["url_info"])?.iter().enumerate() {
                                let url = http_media(&format!(
                                    "{}{}{}",
                                    s(info, "host"),
                                    s(codec, "base_url"),
                                    s(info, "extra")
                                ))?;
                                bounded_push(
                                    &mut plays,
                                    Play {
                                        platform: platform.into(),
                                        room: room.into(),
                                        name: format!(
                                            "{quality} {} {} 线路{}",
                                            s(format, "format_name"),
                                            s(codec, "codec_name").to_uppercase(),
                                            i + 1
                                        ),
                                        url,
                                        rate: qn.to_string(),
                                    },
                                )?;
                            }
                        }
                    }
                }
            }
        }
        let mut seen = HashSet::new();
        plays.retain(|play| {
            seen.insert(if platform == "douyu" {
                play.rate.clone()
            } else {
                play.url.clone()
            })
        });
        if plays.len() > MAX_ITEMS {
            bail!("Alllive 播放线路超过项目预算");
        }
        if plays.is_empty() {
            bail!("Alllive 直播间未开播或没有可用线路");
        }
        Ok(plays)
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        let parts = id.splitn(4, '|').collect::<Vec<_>>();
        if parts.len() < 3 || parts[0] != "play" {
            bail!("Alllive 主播参数错误");
        }
        let platform = platform(parts[1])?;
        let room = identifier(parts[2])?;
        let title = parts
            .get(3)
            .map(|v| decode(v))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "实时直播".into());
        let plays = self.plays(platform, room, request).await?;
        let mut names = Vec::new();
        let mut urls = Vec::new();
        for play in plays {
            let name = play.name.replace(['$', '#', '|'], " ");
            let token = format!(
                "{TOKEN}{}",
                URL_SAFE_NO_PAD.encode(serde_json::to_vec(&play)?)
            );
            names.push(name.clone());
            urls.push(format!("{name}${token}"));
        }
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":title,"vod_content":format!("主播：{title} · {}",match platform{"huya"=>"虎牙","douyu"=>"斗鱼",_=>"哔哩"}),"vod_play_from":names.join("$$$"),"vod_play_url":urls.join("$$$")}]}),
        )
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = s(params, "id");
        if id.len() > 32 * 1024 {
            bail!("Alllive 播放 ID 过长");
        }
        let (platform, url) = if let Some(raw) = id.strip_prefix(TOKEN) {
            let bytes = URL_SAFE_NO_PAD
                .decode(raw)
                .context("Alllive 播放 ID 编码无效")?;
            let play: Play = serde_json::from_slice(&bytes).context("Alllive 播放 ID 无效")?;
            platform(&play.platform)?;
            identifier(&play.room)?;
            let url = if play.platform == "douyu" {
                Self::douyu_url(
                    &self
                        .douyu_play(
                            &play.room,
                            if play.rate.is_empty() {
                                "0"
                            } else {
                                &play.rate
                            },
                            request,
                        )
                        .await?,
                )?
            } else {
                media_url(&play.url)?
            };
            (play.platform, url)
        } else if crate::http::is_http_url(&id) || crate::media::is_live_transport(&id) {
            let flag = s(params, "flag");
            let platform = if flag.contains("虎牙") || flag.contains("huya") {
                "huya"
            } else if flag.contains("斗鱼") || flag.contains("douyu") {
                "douyu"
            } else {
                "bili"
            };
            (platform.into(), media_url(&id)?)
        } else {
            let parts = id.split('|').collect::<Vec<_>>();
            if parts.len() < 3 || parts[0] != "play" {
                bail!("Alllive 播放 ID 无效");
            }
            let platform = platform(parts[1])?;
            let room = identifier(parts[2])?;
            let url = if platform == "douyu" {
                let rate = parts.get(3).copied().unwrap_or("0");
                Self::douyu_url(&self.douyu_play(room, rate, request).await?)?
            } else {
                let plays = self.plays(platform, room, request).await?;
                let name = parts.get(3).map(|v| decode(v)).unwrap_or_default();
                plays
                    .iter()
                    .find(|p| {
                        !name.is_empty()
                            && (p.name == name || p.name.starts_with(&format!("{name} ")))
                    })
                    .unwrap_or(&plays[0])
                    .url
                    .clone()
            };
            (platform.into(), url)
        };
        let header = if crate::media::is_live_transport(&url) {
            json!({})
        } else {
            media_headers(&platform)
        };
        Ok(json!({"parse":0,"url":url,"header":header,"playUrl":""}))
    }
}
fn huya_rates(value: &Value) -> Result<Vec<(u64, String)>> {
    let Some(rates) = value.get("rateArray").filter(|v| !v.is_null()) else {
        return Ok(vec![(0, "原画".into())]);
    };
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for (i, rate) in list(rates)?.iter().enumerate() {
        let bitrate = rate["iBitRate"]
            .as_u64()
            .or_else(|| s(rate, "iBitRate").parse().ok())
            .context("Alllive 虎牙清晰度无效")?;
        if bitrate > 1_000_000 {
            bail!("Alllive 虎牙码率超过上限");
        }
        if seen.insert(bitrate) {
            let name = s(rate, "sDisplayName");
            result.push((
                bitrate,
                if name.is_empty() {
                    format!("线路{}", i + 1)
                } else {
                    name
                },
            ));
        }
    }
    if result.is_empty() {
        result.push((0, "原画".into()));
    }
    Ok(result)
}
fn ratio(raw: &str, bitrate: u64) -> Result<String> {
    let raw = media_url(raw)?;
    let mut address = Url::parse(&raw)?;
    if address.scheme() == "http" {
        address
            .set_scheme("https")
            .map_err(|_| anyhow::anyhow!("Alllive 虎牙媒体协议无效"))?;
    }
    // Keep signed query octets intact; decoding and re-encoding can invalidate
    // the provider's signature and literal plus signs.
    let query = address.query().unwrap_or("");
    let mut found = false;
    let mut parts = Vec::new();
    for part in query.split('&').filter(|part| !part.is_empty()) {
        if part.split('=').next() == Some("ratio") {
            if !found {
                parts.push(format!("ratio={bitrate}"));
                found = true;
            }
        } else {
            parts.push(part.into());
        }
    }
    if !found {
        parts.push(format!("ratio={bitrate}"));
    }
    address.set_query(Some(&parts.join("&")));
    Ok(address.to_string())
}
fn huya_adr(base: &str, stream: &str, uid: &str, bitrate: u64, now: u128) -> Result<String> {
    identifier(stream)?;
    let uid = if uid.is_empty() { "0" } else { uid };
    identifier(uid)?;
    let mut origin = Url::parse(&http_media(base)?)?;
    origin
        .set_scheme("https")
        .map_err(|_| anyhow::anyhow!("Alllive 虎牙媒体协议无效"))?;
    origin.set_path("/");
    origin.set_query(None);
    let seqid = format!("{uid}{now}");
    let time = format!("{:x}", now / 1000 + 21600);
    let secret = md5(&format!(
        "DWq8BcJ3h6DJt6TY_{uid}_{stream}_{}_{time}",
        md5(&format!("{seqid}|huya_adr|102"))
    ));
    let mut address = origin.join(&format!("src/{stream}.m3u8"))?;
    address.set_query(Some(&format!("wsSecret={secret}&wsTime={time}&ctype=huya_adr&seqid={seqid}&uid={uid}&fs=bgct&ver=1&t=102&ratio={bitrate}")));
    Ok(address.to_string())
}
impl SourceAdapter for Alllive {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" => Ok(
                    json!({"class":[{"type_id":"huya","type_name":"虎牙"},{"type_id":"douyu","type_name":"斗鱼"},{"type_id":"bili","type_name":"哔哩"}]}),
                ),
                "category" => {
                    let tid = nonempty(params, &["tid", "type_id"]);
                    let pg = page(params)?;
                    if let Some(value) = tid.strip_prefix("room|") {
                        let (name, category) =
                            value.split_once('|').context("Alllive 分类 ID 无效")?;
                        self.rooms(platform(name)?, category, pg, request).await
                    } else {
                        let rows = self.categories(platform(&tid)?, request).await?;
                        Ok(
                            json!({"page":1,"pagecount":1,"limit":rows.len(),"total":rows.len(),"list":rows}),
                        )
                    }
                }
                "detail" => self.detail(params, request).await,
                "player" => self.player(params, request).await,
                _ => bail!("Alllive 不支持该能力"),
            }
        })
    }
}
