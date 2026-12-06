// Protocol facts only; this is an independent Rust implementation.
// https://github.com/bzw1204/squirrel/blob/b4e0c11891cdb0bed555a2d5ea00d22e532cc6d9/pkg/spider/参考/AppRJ.java
// The installed AppRJ DEX additionally confirms raw URL ext and five-field player tokens.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::time::{SystemTime, UNIX_EPOCH};

const UA: &str = "okhttp-okgo/jeasonlzy";
const SALT: &str = "7gp0bnd2sr85ydii2j32pcypscoc4w6c7g5spl";
const MAX_ITEMS: usize = 20_000;
const MAX_PARSERS: usize = 32;
const MAX_TOKEN_BYTES: usize = 64 * 1024;
const BOUNDARY: &str = "------------------------crayon-apprj-931790b89a7a47c3";
const CONTENT_TYPE: &str =
    "multipart/form-data; boundary=------------------------crayon-apprj-931790b89a7a47c3";

pub(super) struct AppRJ {
    root: Url,
}
impl AppRJ {
    pub fn new(site: &Value) -> Result<Self> {
        let raw = site["ext"]
            .as_str()
            .filter(|raw| !raw.is_empty() && raw.len() <= 8192)
            .context("AppRJ ext 需要原始 HTTP(S) 地址字符串")?;
        let configured = Url::parse(raw).context("AppRJ ext 地址格式无效")?;
        validate_url(&configured)?;
        if configured.query().is_some() {
            bail!("AppRJ ext 根地址不能带查询参数");
        }
        Ok(Self {
            root: base_url(site, "baseUrl", raw)?,
        })
    }
    fn timestamp() -> Result<String> {
        Ok(SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("系统时间早于 Unix epoch")?
            .as_secs()
            .to_string())
    }
    fn sign(timestamp: &str) -> String {
        format!("{:x}", md5::compute(format!("{SALT}{timestamp}")))
    }
    fn field(value: &Value, key: &str) -> Result<String> {
        let value = match value.get(key) {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(value)) => value.clone(),
            Some(Value::Number(value)) => value.to_string(),
            _ => bail!("AppRJ 字段 {key} 必须为字符串或数字"),
        };
        if value.len() > MAX_TOKEN_BYTES {
            bail!("AppRJ 字段 {key} 超过大小上限");
        }
        Ok(value)
    }
    fn required(value: &Value, key: &str, max: usize) -> Result<String> {
        let value = Self::field(value, key)?;
        if value.is_empty() || value.len() > max {
            bail!("AppRJ 字段 {key} 为空或过长");
        }
        Ok(value)
    }
    async fn api(
        &self,
        endpoint: &str,
        fields: &[(&str, String)],
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let timestamp = Self::timestamp()?;
        let mut form = vec![
            ("timestamp", timestamp.clone()),
            ("sign", Self::sign(&timestamp)),
        ];
        form.extend_from_slice(fields);
        let mut body = String::new();
        for (key, value) in form {
            if value.contains(BOUNDARY) {
                bail!("AppRJ 表单值与 multipart 边界冲突");
            }
            body.push_str(&format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{value}\r\n"
            ));
        }
        body.push_str(&format!("--{BOUNDARY}--\r\n"));
        let (bytes, _) = request
            .send_bytes(
                self.root.join(endpoint)?,
                &json!({"User-Agent":UA}),
                reqwest::Method::POST,
                Some((body.into_bytes(), CONTENT_TYPE)),
                MAX_RESPONSE_BYTES,
            )
            .await?;
        let response: Value =
            serde_json::from_slice(&bytes).context("AppRJ 接口未返回合法 JSON")?;
        response
            .get("data")
            .filter(|data| data.is_object())
            .cloned()
            .context("AppRJ 接口缺少 data 对象")
    }
    fn list(data: &Value) -> Result<Vec<Value>> {
        let list = data["list"]
            .as_array()
            .context("AppRJ 接口缺少 list 数组")?;
        if list.len() > MAX_ITEMS {
            bail!("AppRJ 影片超过预算");
        }
        list.iter().map(|item| {
            let id = Self::required(item, "vod_id", 8192)?;
            let name = Self::required(item, "vod_name", 8192)?;
            let mut pic = Self::field(item, "vod_pic")?;
            if pic.is_empty() { pic = Self::field(item, "vod_pic_thumb")?; }
            Ok(json!({"vod_id":id,"vod_name":name,"vod_pic":pic,"vod_remarks":Self::field(item,"vod_remarks")?}))
        }).collect()
    }
    async fn home(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let data = self.api("v3/type/top_type", &[], request).await?;
        let types = data["list"].as_array().context("AppRJ 首页缺少分类数组")?;
        if types.len() > 512 {
            bail!("AppRJ 分类超过预算");
        }
        let mut classes = Vec::new();
        let mut filters = serde_json::Map::new();
        for item in types {
            let id = Self::required(item, "type_id", 256)?;
            let name = Self::required(item, "type_name", 8192)?;
            classes.push(json!({"type_id":id,"type_name":name}));
            if params["filter"] == false {
                continue;
            }
            let mut groups = Vec::new();
            for (field, key, name) in [
                ("extend", "class", "类型"),
                ("area", "area", "地区"),
                ("year", "year", "年份"),
                ("lang", "lang", "语言"),
            ] {
                if item[field].is_null() {
                    continue;
                }
                let values = item[field].as_array().context("AppRJ 筛选值必须为数组")?;
                if values.len() > 4096 {
                    bail!("AppRJ 筛选值超过预算");
                }
                let mut options = Vec::new();
                for value in values {
                    let value = value.as_str().context("AppRJ 筛选值必须为字符串")?;
                    if value.len() > 8192 {
                        bail!("AppRJ 筛选值过长");
                    }
                    // Java String.length counts UTF-16 units, including both emoji surrogates.
                    if value.encode_utf16().count() > 1 {
                        options.push(json!({"n":value,"v":value}));
                    }
                }
                if options.len() > 1 {
                    groups.push(json!({"key":key,"name":name,"value":options}));
                }
            }
            filters.insert(id, json!(groups));
        }
        let mut out = json!({"class":classes,"list":[]});
        if params["filter"] != false {
            out["filters"] = Value::Object(filters);
        }
        Ok(out)
    }
    fn parsers(value: &Value) -> Result<Vec<String>> {
        let parsers = value.as_array().context("AppRJ parse_urls 必须为数组")?;
        if parsers.len() > MAX_PARSERS {
            bail!("AppRJ 解析线路超过预算");
        }
        parsers
            .iter()
            .map(|value| {
                let parser = value.as_str().context("AppRJ 解析地址必须为字符串")?;
                if parser.len() > 8192 {
                    bail!("AppRJ 解析地址过长");
                }
                Ok(parser.to_owned())
            })
            .collect()
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        let data = self
            .api("v3/home/vod_details", &[("vod_id", id.clone())], request)
            .await?;
        let title = Self::required(&data, "vod_name", 8192)?;
        let mut vod = serde_json::Map::new();
        for field in [
            "vod_name",
            "vod_pic",
            "vod_remarks",
            "vod_content",
            "vod_year",
            "vod_actor",
            "vod_director",
            "vod_class",
        ] {
            vod.insert(field.to_owned(), json!(Self::field(&data, field)?));
        }
        if vod["vod_pic"] == "" {
            vod.insert(
                "vod_pic".to_owned(),
                json!(Self::field(&data, "vod_pic_thumb")?),
            );
        }
        vod.insert("vod_id".to_owned(), json!(id));
        let groups = data["vod_play_list"]
            .as_array()
            .context("AppRJ 详情缺少播放线路")?;
        if groups.is_empty() || groups.len() > 128 {
            bail!("AppRJ 播放线路为空或超过预算");
        }
        let mut names = Vec::new();
        let mut lines = Vec::new();
        let mut count = 0;
        for group in groups {
            let name = Self::required(group, "name", 8192)?;
            if name.contains("$$$") {
                bail!("AppRJ 播放线路名称包含分隔符");
            }
            let ua = Self::field(group, "ua")?;
            Self::validate_ua(&ua)?;
            let parsers = Self::parsers(&group["parse_urls"])?;
            let urls = group["urls"].as_array().context("AppRJ 播放线路缺少剧集")?;
            let mut episodes = Vec::new();
            for item in urls {
                count += 1;
                if count > MAX_ITEMS {
                    bail!("AppRJ 剧集超过预算");
                }
                let name = Self::required(item, "name", 8192)?;
                if name.contains(['#', '$']) {
                    bail!("AppRJ 剧集名称包含分隔符");
                }
                let url = Self::required(item, "url", 8192)?;
                let payload = json!({"parsers":parsers,"url":url,"ua":ua,"title":title,"nid":Self::field(item,"nid")?});
                let token = format!(
                    "apprj:{}",
                    URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload)?)
                );
                if token.len() > MAX_TOKEN_BYTES {
                    bail!("AppRJ 播放标识超过大小上限");
                }
                episodes.push(format!("{name}${token}"));
            }
            if episodes.is_empty() {
                bail!("AppRJ 播放线路没有剧集");
            }
            names.push(name);
            lines.push(episodes.join("#"));
        }
        vod.insert("vod_play_from".to_owned(), json!(names.join("$$$")));
        vod.insert("vod_play_url".to_owned(), json!(lines.join("$$$")));
        Ok(json!({"list":[vod]}))
    }
    fn validate_ua(ua: &str) -> Result<()> {
        if ua.len() > 8192 {
            bail!("AppRJ User-Agent 过长");
        }
        header::HeaderValue::from_str(ua).context("AppRJ User-Agent 无效")?;
        Ok(())
    }
    fn is_media(raw: &str) -> bool {
        if http_media(raw).is_err()
            || ["url=http", ".js", ".css", ".html"]
                .iter()
                .any(|excluded| raw.contains(excluded))
        {
            return false;
        }
        // The source regex cannot cross another literal http or a line terminator.
        raw.match_indices("http").any(|(start, _)| {
            let tail = &raw[start + 4..];
            let end = tail.find("http").unwrap_or(tail.len()).min(
                tail.find(['\n', '\r', '\u{85}', '\u{2028}', '\u{2029}'])
                    .unwrap_or(tail.len()),
            );
            let segment = &tail[..end];
            segment.contains("video/to")
                || [".m3u8", ".mp4", ".mkv", ".flv", ".mp3", ".m4a", ".aac"]
                    .iter()
                    .any(|ext| {
                        segment
                            .match_indices(ext)
                            .any(|(position, _)| segment[..position].chars().count() >= 12)
                    })
        })
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = Self::required(params, "id", MAX_TOKEN_BYTES)?;
        let payload = if let Some(encoded) = id.strip_prefix("apprj:") {
            serde_json::from_slice::<Value>(
                &URL_SAFE_NO_PAD
                    .decode(encoded)
                    .context("AppRJ 播放标识不是 Base64")?,
            )
            .context("AppRJ 播放标识不是 JSON")?
        } else {
            let fields = id.split('|').collect::<Vec<_>>();
            if fields.len() != 5 {
                bail!("AppRJ 旧播放标识需要五个字段");
            }
            json!({"parsers":fields[0].split('@').filter(|s|!s.is_empty()).collect::<Vec<_>>(),"url":fields[1],"ua":fields[2],"title":fields[3],"nid":fields[4]})
        };
        let parsers = Self::parsers(&payload["parsers"])?;
        let mut current = Self::required(&payload, "url", 8192)?;
        let mut ua = Self::field(&payload, "ua")?;
        Self::validate_ua(&ua)?;
        for parser in parsers.iter().filter(|parser| !parser.is_empty()) {
            let address = Url::parse(parser).context("AppRJ 解析前缀地址无效")?;
            validate_url(&address)?;
            if address.origin() != self.root.origin() {
                bail!("AppRJ 外部解析协议尚未原生实现；拒绝远程解析兜底");
            }
            let timestamp = Self::timestamp()?;
            // These source-owned prefixes deliberately append the original query bytes verbatim.
            let raw = format!(
                "{parser}{current}&sign={}&timestamp={timestamp}",
                Self::sign(&timestamp)
            );
            let address = Url::parse(&raw).context("AppRJ 解析请求地址无效")?;
            validate_url(&address)?;
            if address.origin() != self.root.origin() {
                bail!("AppRJ 拼接后的解析地址跨域；拒绝远程解析兜底");
            }
            let inherited = std::mem::replace(&mut request.headers, json!({}));
            let response = request
                .json(address, &json!({"User-Agent":UA,"Referer":""}))
                .await;
            request.headers = inherited;
            let response = response?;
            current = Self::required(&response, "url", 8192)?;
            http_media(&current)?;
            if response.get("UA").is_some() {
                ua = Self::field(&response, "UA")?;
                Self::validate_ua(&ua)?;
            }
            if Self::is_media(&current) {
                break;
            }
        }
        let mut out = json!({"parse":0,"url":http_media(&current)?});
        if !ua.is_empty() {
            out["header"] = json!({"User-Agent":ua});
        }
        out["sourceDanmaku"] = json!({
            "kind":"match",
            "title":Self::field(&payload, "title")?,
            "index":Self::field(&payload, "nid")?,
            "vodUrl":""
        });
        Ok(out)
    }
}
impl SourceAdapter for AppRJ {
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
                "home" => self.home(params, request).await,
                "homeVideo" => Ok(json!({"list":[]})),
                "detail" => self.detail(params, request).await,
                "player" => self.player(params, request).await,
                "category" => {
                    let tid = Self::required(params, "tid", 256)?;
                    let page = page(params)?;
                    if !params["extend"].is_null() && !params["extend"].is_object() {
                        bail!("AppRJ 筛选参数必须为对象");
                    }
                    let mut fields = vec![
                        ("type_id", tid),
                        ("limit", "12".to_owned()),
                        ("page", page.to_string()),
                    ];
                    for key in ["area", "class", "lang", "year"] {
                        let value = Self::field(&params["extend"], key)?;
                        if value.len() > 8192 {
                            bail!("AppRJ 筛选参数过长");
                        }
                        if !value.is_empty() {
                            fields.push((key, value));
                        }
                    }
                    let data = self.api("v3/home/type_search", &fields, request).await?;
                    Ok(json!({"page":page,"list":Self::list(&data)?}))
                }
                "search" => {
                    if page(params)? != 1 {
                        bail!("AppRJ 旧版搜索没有已验证的分页协议");
                    }
                    let keyword = Self::required(params, "key", 2048)?;
                    let data = self
                        .api(
                            "v3/home/search",
                            &[
                                ("keyword", keyword),
                                ("limit", "12".to_owned()),
                                ("page", "1".to_owned()),
                            ],
                            request,
                        )
                        .await?;
                    Ok(json!({"list":Self::list(&data)?}))
                }
                _ => bail!("AppRJ 不支持该能力"),
            }
        })
    }
}
