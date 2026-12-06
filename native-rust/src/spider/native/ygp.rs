// Independently translated from the installed exact YGP DEX, JAR SHA-256:
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
// YGP exposes Douban movie metadata and trailers, not full movie streams.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

pub(super) const DEFAULT_ROOT: &str = "https://m.douban.com/rexxar/api/v2/";
const REFERER: &str = "https://m.douban.com/";
const UA: &str = "Mozilla/5.0 (Linux; Android 13; 22021211RC) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/128.0.0.0 Mobile Safari/537.36";
const MAX_ITEMS: usize = 2048;
const MAX_FIELD: usize = 64 * 1024;
const MAX_DECODED: usize = 4 * 1024 * 1024;
const PAGE_SIZE: usize = 20;
const TOKEN: &str = "ygp:";

pub(super) struct Ygp {
    root: Url,
}
fn opt_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(value) => value.clone(),
        value => value.to_string(),
    }
}
fn field(value: &Value, key: &str) -> Result<String> {
    let value = opt_string(&value[key]);
    if value.len() > MAX_FIELD
        || value
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        bail!("YGP 元数据字段超过预算或含无效字符");
    }
    Ok(value)
}
fn rows(value: &Value) -> Result<&[Value]> {
    let Some(rows) = value.as_array() else {
        return Ok(&[]);
    };
    if rows.len() > MAX_ITEMS {
        bail!("YGP 数组超过项目预算");
    }
    Ok(rows)
}
fn picture(raw: String) -> Result<String> {
    if raw.chars().any(char::is_control) {
        bail!("YGP 图片地址无效");
    }
    Ok(if raw.is_empty() || raw.contains("@Referer=") {
        raw
    } else {
        format!("{raw}@Referer={REFERER}")
    })
}
fn media(raw: &str) -> Result<String> {
    if raw.is_empty() || raw.len() > MAX_FIELD || raw.chars().any(char::is_control) {
        bail!("YGP 没有有效预告地址");
    }
    let mut address = Url::parse(raw).context("YGP 预告地址无效")?;
    address.set_fragment(None);
    validate_url(&address)?;
    Ok(raw.to_owned())
}
fn cards(value: &Value) -> Result<Vec<Value>> {
    let mut cards = Vec::new();
    for item in rows(value)? {
        if !item.is_object() {
            continue;
        }
        let id = field(item, "id")?;
        let title = field(item, "title")?;
        if id.is_empty() || title.is_empty() {
            continue;
        }
        let pic = &item["pic"];
        let mut image = field(pic, "large")?;
        if image.is_empty() {
            image = field(pic, "normal")?;
        }
        if image.is_empty() {
            image = field(item, "cover_url")?;
        }
        let year = field(item, "year")?;
        let release = field(item, "release_date")?;
        let mut remarks = if release.is_empty() {
            year.clone()
        } else {
            release.clone()
        };
        if !year.is_empty() && !release.is_empty() && !release.starts_with(&year) {
            remarks = format!("{year} · {release}");
        }
        if !field(&item["trailer"], "video_url")?.is_empty() {
            remarks = if remarks.is_empty() {
                "预告片".into()
            } else {
                format!("{remarks} · 预告片")
            };
        }
        cards.push(
            json!({"vod_id":id,"vod_name":title,"vod_pic":picture(image)?,"vod_remarks":remarks}),
        );
    }
    Ok(cards)
}
fn joined(value: &Value, names: bool) -> Result<String> {
    let mut parts = Vec::new();
    let mut size: usize = 0;
    for item in rows(value)? {
        let value = if names {
            field(item, "name")?
        } else {
            opt_string(item)
        };
        if value.is_empty() {
            continue;
        }
        size = size.saturating_add(value.len()).saturating_add(3);
        if size > MAX_FIELD {
            bail!("YGP 人员或类型字段超过大小预算");
        }
        parts.push(value);
    }
    Ok(parts.join(" / "))
}
fn category_page(params: &Value) -> Result<usize> {
    let raw = params
        .get("pg")
        .or_else(|| params.get("page"))
        .map(opt_string)
        .unwrap_or_else(|| "1".into());
    if raw.len() > 32 {
        bail!("YGP 分页参数超过预算");
    }
    // The installed Integer.parseInt catch and Math.max clamp both choose page one.
    let page = raw.parse::<i32>().unwrap_or(1).max(1) as usize;
    if page > 100_000 {
        bail!("YGP 分页参数超过预算");
    }
    Ok(page)
}
impl Ygp {
    pub fn new(site: &Value) -> Result<Self> {
        Ok(Self {
            root: base_url(site, "baseUrl", DEFAULT_ROOT)?,
        })
    }
    async fn api(&self, address: Url, request: &mut Request<'_>) -> Result<Value> {
        let headers = json!({"User-Agent":UA,"Accept":"application/json, text/plain, */*","Accept-Language":"zh-CN,zh;q=0.9","Referer":REFERER});
        // Installed YGP uses a fixed public map; subscription credentials never
        // belong to either the metadata API or its trailer/image hosts.
        let original_headers = std::mem::replace(&mut request.headers, json!({}));
        let original_origin = std::mem::replace(&mut request.header_origin, address.origin());
        let response = request
            .send_bytes(address, &headers, reqwest::Method::GET, None, MAX_DECODED)
            .await;
        request.headers = original_headers;
        request.header_origin = original_origin;
        let (bytes, _) = response?;
        let value: Value = serde_json::from_slice(&bytes).context("YGP 接口未返回合法 JSON")?;
        if !value.is_object() {
            bail!("YGP 接口响应必须是对象");
        }
        Ok(value)
    }
    fn listing_url(&self, page: usize) -> Result<Url> {
        let mut address = self.root.join("movie/coming_soon")?;
        address
            .query_pairs_mut()
            .append_pair("start", &((page - 1) * PAGE_SIZE).to_string())
            .append_pair("count", &PAGE_SIZE.to_string());
        Ok(address)
    }
    async fn home(&self, request: &mut Request<'_>) -> Result<Value> {
        let value = self.api(self.listing_url(1)?, request).await?;
        Ok(
            json!({"class":[{"type_id":"coming","type_name":"新片预告"}],"list":cards(&value["subjects"])?}),
        )
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let page = category_page(params)?;
        let value = self.api(self.listing_url(page)?, request).await?;
        let list = cards(&value["subjects"])?;
        let total = value["total"]
            .as_u64()
            .or_else(|| value["total"].as_str()?.parse().ok())
            .unwrap_or(list.len() as u64);
        if total > i32::MAX as u64 {
            bail!("YGP 分页总数超过预算");
        }
        let pagecount = total.div_ceil(PAGE_SIZE as u64).max(1);
        Ok(json!({"page":page,"pagecount":pagecount,"limit":PAGE_SIZE,"total":total,"list":list}))
    }
    async fn search(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        if page(params)? != 1 {
            bail!("YGP 安装版搜索仅支持第 1 页");
        }
        let query = ["wd", "key"]
            .iter()
            .map(|key| opt_string(&params[key]))
            .find(|value| !value.is_empty())
            .unwrap_or_default();
        if query.is_empty() || query.len() > 512 || query.chars().any(char::is_control) {
            bail!("YGP 搜索词为空或超过预算");
        }
        let mut address = self.root.join("search")?;
        address
            .query_pairs_mut()
            .append_pair("q", &query)
            .append_pair("type", "movie")
            .append_pair("start", "0")
            .append_pair("count", &PAGE_SIZE.to_string());
        let value = self.api(address, request).await?;
        Ok(json!({"list":cards(&value["subjects"]["items"])?}))
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        if id.len() > 128
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            bail!("YGP 详情 ID 无效");
        }
        let value = self
            .api(self.root.join(&format!("movie/{id}"))?, request)
            .await?;
        let mut image = field(&value["pic"], "large")?;
        if image.is_empty() {
            image = field(&value, "cover_url")?;
        }
        let year = field(&value, "year")?;
        let release = field(&value, "release_date")?;
        let mut episodes = Vec::new();
        for (index, trailer) in rows(&value["trailers"])?.iter().enumerate() {
            if !trailer.is_object() {
                continue;
            }
            let address = field(trailer, "video_url")?;
            if address.is_empty() {
                continue;
            }
            let address = media(&address)?;
            let mut title = field(trailer, "title")?;
            if title.is_empty() {
                title = format!("预告片 {}", index + 1);
            }
            title = title
                .chars()
                .map(|c| {
                    if c.is_control() || matches!(c, '$' | '#' | '|') {
                        ' '
                    } else {
                        c
                    }
                })
                .collect();
            episodes.push(format!(
                "{}{}{}{}",
                title,
                '$',
                TOKEN,
                URL_SAFE_NO_PAD.encode(address.as_bytes())
            ));
        }
        // The DEX's "暂无预告$www" is a placeholder, not a resolvable trailer.
        // Preserve metadata with no playable episode rather than invoking a parser.
        let source = if episodes.is_empty() {
            ""
        } else {
            "豆瓣预告"
        };
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":field(&value,"title")?,"vod_pic":picture(image)?,"type_name":joined(&value["genres"],false)?,"vod_year":year,"vod_area":joined(&value["countries"],false)?,"vod_remarks":if release.is_empty(){year}else{release},"vod_actor":joined(&value["actors"],true)?,"vod_director":joined(&value["directors"],true)?,"vod_content":field(&value,"intro")?,"vod_play_from":source,"vod_play_url":episodes.join("#")}]}),
        )
    }
    fn player(params: &Value) -> Result<Value> {
        let id = params["id"].as_str().context("YGP 播放需要字符串 ID")?;
        if id.len() > 128 * 1024 {
            bail!("YGP 播放 ID 超过大小预算");
        }
        let decoded;
        let address = if let Some(encoded) = id.strip_prefix(TOKEN) {
            decoded = URL_SAFE_NO_PAD
                .decode(encoded)
                .context("YGP 播放 ID 编码无效")?;
            std::str::from_utf8(&decoded).context("YGP 播放地址不是 UTF-8")?
        } else {
            id
        };
        Ok(json!({"parse":0,"url":media(address)?,"header":""}))
    }
}
impl SourceAdapter for Ygp {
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
                "player" => Self::player(params),
                _ => bail!("YGP 不支持该能力"),
            }
        })
    }
}
