// Independent Rust protocol implementations; raw platform data only.
// Protocol references: https://github.com/Tony15246/uosc_danmaku/tree/main/sites
// tencentvideo.lua blob 50c83e3b48c46a214e62b870ac872cb764e2987e
// mgtv.lua blob c8b5fa13bbd8b01894a59c1815c618dae232549b
// youku.lua blob bc67bfcbee852d9bbb50053944e1bedf2f0a31eb
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::header::{CONTENT_TYPE, COOKIE, HeaderMap, HeaderValue, REFERER, SET_COOKIE};
use std::time::{SystemTime, UNIX_EPOCH};

fn identifier(value: &str, minimum: usize, maximum: usize) -> Result<&str> {
    if !(minimum..=maximum).contains(&value.len())
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'='))
    {
        bail!("平台原生影片标识无效");
    }
    Ok(value)
}
fn numeric(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.parse().ok())
}
fn duration(value: &Value) -> Result<f64> {
    let raw = scalar_text(value);
    let mut number = 0.0;
    let fields = raw.split(':').collect::<Vec<_>>();
    if fields.is_empty() || fields.len() > 3 {
        bail!("平台原生时长无效");
    }
    for field in fields {
        number = number * 60.0 + field.parse::<f64>().context("平台原生时长无效")?;
    }
    if !number.is_finite() || !(0.0..=14_400.0).contains(&number) || number == 0.0 {
        bail!("平台原生时长超出预算");
    }
    Ok(number)
}
fn native_comment(time: f64, text: &str, color: Option<&Value>) -> Result<Option<Value>> {
    if !time.is_finite() || !(0.0..=14_400.0).contains(&time) || text.len() > 16 * 1024 {
        bail!("平台原生弹幕字段超出预算");
    }
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let color = match color {
        Some(Value::String(raw)) if raw.starts_with('#') => {
            let raw = &raw[1..];
            if raw.len() != 6 {
                bail!("平台原生弹幕颜色无效");
            }
            u32::from_str_radix(raw, 16).context("平台原生弹幕颜色无效")?
        }
        Some(value) => value
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .or_else(|| value.as_str()?.parse().ok())
            .unwrap_or(0xFF_FFFF),
        None => 0xFF_FFFF,
    };
    if color > 0xFF_FFFF {
        bail!("平台原生弹幕颜色无效");
    }
    Ok(Some(
        json!({"time":time,"mode":0,"color":format!("#{color:06X}"),"text":text}),
    ))
}
fn append(out: &mut Vec<Value>, item: Option<Value>) -> Result<()> {
    if let Some(item) = item {
        out.push(item);
    }
    if out.len() > MAX_ITEMS {
        bail!("平台原生弹幕数量超过预算");
    }
    Ok(())
}
fn cookie(headers: &HeaderMap, name: &str) -> Result<String> {
    for value in headers.get_all(SET_COOKIE) {
        let Ok(value) = value.to_str() else {
            continue;
        };
        let Some((key, value)) = value
            .split(';')
            .next()
            .and_then(|pair| pair.split_once('='))
        else {
            continue;
        };
        if key.trim() == name {
            if value.is_empty()
                || value.len() > 4096
                || !value
                    .bytes()
                    .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b';' | b','))
            {
                bail!("平台匿名会话标识无效");
            }
            return Ok(value.into());
        }
    }
    bail!("平台原生接口没有返回匿名会话标识")
}
fn youku_rows(bytes: &[u8]) -> Result<Vec<Value>> {
    let mut response = match serde_json::from_slice::<Value>(bytes) {
        Ok(value) => value,
        Err(_) => {
            let raw = std::str::from_utf8(bytes)
                .context("优酷原生弹幕不是 UTF-8")?
                .trim();
            let (callback, payload) = raw
                .split_once('(')
                .context("优酷原生弹幕不是 JSON 或 JSONP")?;
            let callback = callback.trim();
            if callback.len() > 128
                || !callback.split('.').all(|part| {
                    let mut bytes = part.bytes();
                    bytes.next().is_some_and(|byte| {
                        byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'$')
                    }) && bytes
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$'))
                })
            {
                bail!("优酷 JSONP 回调标识无效");
            }
            let payload = payload
                .trim_end()
                .strip_suffix(';')
                .unwrap_or(payload)
                .trim_end()
                .strip_suffix(')')
                .context("优酷 JSONP 包装无效")?;
            serde_json::from_str(payload).context("优酷 JSONP 内层数据无效")?
        }
    };
    for _ in 0..4 {
        if response["code"] == -1 || response["code"].as_str() == Some("-1") {
            bail!("优酷原生弹幕返回失败");
        }
        if let Some(rows) = response["data"]["result"]
            .as_array()
            .or_else(|| response["result"].as_array())
        {
            if rows.len() > MAX_ITEMS {
                bail!("优酷原生单段弹幕超过数量预算");
            }
            return Ok(rows.clone());
        }
        let nested = response["data"]
            .as_str()
            .or_else(|| response["data"]["result"].as_str())
            .or_else(|| response["result"].as_str())
            .context("优酷原生弹幕缺少 result 数组")?;
        response = serde_json::from_str(nested).context("优酷弹幕内层 JSON 无效")?;
    }
    bail!("优酷原生弹幕嵌套超过预算")
}
impl SourceDanmaku {
    async fn platform_get(
        &self,
        url: Url,
        referer: &'static str,
        budget: &mut Budget,
    ) -> Result<(Vec<u8>, HeaderMap)> {
        let mut headers = HeaderMap::new();
        headers.insert(REFERER, HeaderValue::from_static(referer));
        self.send_limited(url, budget, RESPONSE_BYTES, headers, None)
            .await
    }
    async fn platform_json(
        &self,
        url: Url,
        referer: &'static str,
        budget: &mut Budget,
    ) -> Result<Value> {
        serde_json::from_slice(&self.platform_get(url, referer, budget).await?.0)
            .context("平台原生接口不是合法 JSON")
    }
    pub(super) async fn tencent(&self, url: &Url, budget: &mut Budget) -> Result<Vec<Value>> {
        let query_id = url
            .query_pairs()
            .find(|(key, _)| key == "vid")
            .map(|(_, value)| value.into_owned());
        let path_id = url
            .path_segments()
            .and_then(|mut parts| parts.next_back())
            .and_then(|part| part.split('.').next())
            .unwrap_or_default();
        let id = identifier(query_id.as_deref().unwrap_or(path_id), 1, 64)?;
        let response = self
            .platform_json(
                self.options.endpoints.qq_base.join(id)?,
                "https://v.qq.com/",
                budget,
            )
            .await?;
        let indices = &response["segment_index"];
        let mut names = match indices {
            Value::Object(values) => values
                .iter()
                .filter_map(|(key, value)| value["segment_name"].as_str().or(Some(key.as_str())))
                .map(str::to_owned)
                .collect::<Vec<_>>(),
            Value::Array(values) => values
                .iter()
                .filter_map(|value| value["segment_name"].as_str())
                .map(str::to_owned)
                .collect(),
            _ => bail!("腾讯原生弹幕缺少 segment_index"),
        };
        if names.len() > 256 {
            bail!("腾讯原生弹幕分段超过预算");
        }
        names.sort();
        names.dedup();
        let mut comments = Vec::new();
        for name in names {
            if name.is_empty()
                || name.len() > 128
                || name.starts_with('/')
                || name.split('/').any(|part| identifier(part, 1, 64).is_err())
            {
                bail!("腾讯原生弹幕分段标识无效");
            }
            let endpoint = self
                .options
                .endpoints
                .qq_segments
                .join(&format!("{id}/{name}"))?;
            let response = self
                .platform_json(endpoint, "https://v.qq.com/", budget)
                .await?;
            let rows = response["barrage_list"]
                .as_array()
                .context("腾讯原生弹幕缺少 barrage_list")?;
            if rows.len() > MAX_ITEMS {
                bail!("腾讯原生弹幕单段超过数量预算");
            }
            for row in rows {
                let Some(time) = numeric(&row["time_offset"]) else {
                    continue;
                };
                let style = if let Some(raw) = row["content_style"].as_str() {
                    serde_json::from_str::<Value>(raw).unwrap_or(Value::Null)
                } else {
                    row["content_style"].clone()
                };
                append(
                    &mut comments,
                    native_comment(
                        time / 1000.0,
                        row["content"].as_str().unwrap_or_default(),
                        style.get("color"),
                    )?,
                )?;
            }
        }
        Ok(comments)
    }
    pub(super) async fn mango(&self, url: &Url, budget: &mut Budget) -> Result<Vec<Value>> {
        let parts = url
            .path_segments()
            .context("芒果影片路径无效")?
            .collect::<Vec<_>>();
        let [_, cid, last] = parts.as_slice() else {
            bail!("芒果影片路径需要 /b/cid/vid.html");
        };
        if parts[0] != "b" {
            bail!("芒果影片路径无效");
        }
        let cid = identifier(cid, 1, 32)?;
        let vid = identifier(last.strip_suffix(".html").unwrap_or(last), 1, 64)?;
        let mut endpoint = self.options.endpoints.mango_info.clone();
        endpoint
            .query_pairs_mut()
            .extend_pairs([("cid", cid), ("vid", vid)]);
        let response = self
            .platform_json(endpoint, "https://www.mgtv.com/", budget)
            .await?;
        if response["code"] != 200 {
            bail!("芒果原生影片信息返回失败");
        }
        let duration = duration(&response["data"]["info"]["time"])?;
        let mut comments = Vec::new();
        for segment in 0..(duration / 60.0).ceil() as usize {
            let time = (segment * 60_000).to_string();
            let mut endpoint = self.options.endpoints.mango_comments.clone();
            endpoint.query_pairs_mut().extend_pairs([
                ("vid", vid),
                ("cid", cid),
                ("time", time.as_str()),
            ]);
            let response = self
                .platform_json(endpoint, "https://www.mgtv.com/", budget)
                .await?;
            let rows = response["data"]["items"]
                .as_array()
                .context("芒果原生弹幕缺少 items")?;
            if rows.len() > MAX_ITEMS {
                bail!("芒果原生单段弹幕超过数量预算");
            }
            for row in rows {
                let Some(time) = numeric(&row["time"]) else {
                    continue;
                };
                append(
                    &mut comments,
                    native_comment(
                        time / 1000.0,
                        row["content"].as_str().unwrap_or_default(),
                        None,
                    )?,
                )?;
            }
        }
        Ok(comments)
    }
    pub(super) async fn youku(&self, url: &Url, budget: &mut Budget) -> Result<Vec<Value>> {
        let vid = url
            .path()
            .rsplit('/')
            .next()
            .and_then(|part| part.strip_prefix("id_"))
            .and_then(|part| part.strip_suffix(".html"))
            .context("优酷影片路径缺少 vid")?;
        let vid = identifier(vid, 1, 128)?;
        let mut endpoint = self.options.endpoints.youku_info.clone();
        endpoint.query_pairs_mut().extend_pairs([
            ("client_id", "53e6cc67237fc59a"),
            ("video_id", vid),
            ("package", "com.huawei.hwvplayer.youku"),
            ("ext", "show"),
        ]);
        let info = self
            .platform_json(endpoint, "https://v.youku.com/", budget)
            .await?;
        let duration = duration(&info["duration"])?;
        let (_, headers) = self
            .platform_get(
                self.options.endpoints.youku_identity.clone(),
                "https://v.youku.com/",
                budget,
            )
            .await?;
        let guid = cookie(&headers, "cna")?;
        let mut endpoint = self.options.endpoints.youku_token.clone();
        endpoint
            .query_pairs_mut()
            .extend_pairs([("jsv", "2.5.1"), ("appKey", "24679788")]);
        let (_, headers) = self
            .platform_get(endpoint, "https://v.youku.com/", budget)
            .await?;
        let token = cookie(&headers, "_m_h5_tk")?;
        let encrypted = cookie(&headers, "_m_h5_tk_enc")?;
        let prefix = token.split('_').next().context("优酷匿名令牌无效")?;
        if prefix.len() != 32 || !prefix.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            bail!("优酷匿名令牌格式无效");
        }
        let mut comments = Vec::new();
        for minute in 0..(duration / 60.0).floor() as usize + 1 {
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("系统时间无效")?
                .as_millis()
                .to_string();
            let mut message = json!({"ctime":timestamp.parse::<u64>()?,"ctype":10004,"cver":"v1.0","guid":guid,"mat":minute,"mcount":1,"pid":0,"sver":"3.1.0","type":1,"vid":vid});
            let encoded = STANDARD.encode(serde_json::to_vec(&message)?);
            message["sign"] = json!(format!(
                "{:x}",
                md5::compute(format!("{encoded}MkmC9SoIw6xCkSKHhJ7b5D2r51kBiREr"))
            ));
            message["msg"] = json!(encoded);
            let data = serde_json::to_string(&message)?;
            let sign = format!(
                "{:x}",
                md5::compute(format!("{prefix}&{timestamp}&24679788&{data}"))
            );
            let mut endpoint = self.options.endpoints.youku_comments.clone();
            endpoint.query_pairs_mut().extend_pairs([
                ("jsv", "2.5.6"),
                ("appKey", "24679788"),
                ("t", timestamp.as_str()),
                ("sign", sign.as_str()),
                ("api", "mopen.youku.danmu.list"),
                ("v", "1.0"),
                ("type", "originaljson"),
                ("dataType", "jsonp"),
                ("timeout", "20000"),
                ("jsonpIncPrefix", "utility"),
            ]);
            let body = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("data", &data)
                .finish()
                .into_bytes();
            let mut headers = HeaderMap::new();
            headers.insert(REFERER, HeaderValue::from_static("https://v.youku.com/"));
            headers.insert(
                CONTENT_TYPE,
                HeaderValue::from_static("application/x-www-form-urlencoded"),
            );
            headers.insert(
                COOKIE,
                HeaderValue::from_str(&format!("_m_h5_tk={token};_m_h5_tk_enc={encrypted};"))
                    .context("优酷匿名 Cookie 无效")?,
            );
            let (bytes, _) = self
                .send_limited(endpoint, budget, RESPONSE_BYTES, headers, Some(body))
                .await?;
            let rows = youku_rows(&bytes)?;
            for row in rows {
                let Some(time) = numeric(&row["playat"]) else {
                    continue;
                };
                let properties = if let Some(raw) = row["propertis"].as_str() {
                    serde_json::from_str::<Value>(raw).context("优酷弹幕 propertis 无效")?
                } else {
                    row["propertis"].clone()
                };
                append(
                    &mut comments,
                    native_comment(
                        time / 1000.0,
                        row["content"].as_str().unwrap_or_default(),
                        properties.get("color"),
                    )?,
                )?;
            }
        }
        Ok(comments)
    }
}
