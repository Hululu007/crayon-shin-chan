// Independently translated from exact com.github.catvod.spider.JianPian in XYQ.jar.
// SHA-256: ace8cb39979597eaa8121b540994a31d9b78ebe965613d13dad6a3da07003137.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

pub(super) const DEFAULT_ROOT: &str = "https://api2.rinhome.com/";
const UA: &str = "jianpian-android/365";
// Public application protocol constant, not a user or subscription credential.
const PUBLIC_JPAUTH: &str = "n6wrYkef3DDRjHeiQqimMJyoInZ6VNBUnyzDaOGZ4Jfx";
const CODE: &str = "unknown66e77c26fa3b1b31";
const DETAIL_TOKEN: &str = "jianpian-legacy:";
const PLAY_TOKEN: &str = "jianpian-legacy-play:";
const MAX_FIELD: usize = 8192;
const MAX_TOKEN: usize = 64 * 1024;
const MAX_ITEMS: usize = 20_000;
const OFFICIAL_HOSTS: [&str; 16] = [
    "iqiyi.com",
    "v.qq.com",
    "youku.com",
    "le.com",
    "tudou.com",
    "mgtv.com",
    "sohu.com",
    "acfun.cn",
    "bilibili.com",
    "baofeng.com",
    "pptv.com",
    "www.miguvideo.com",
    "www.ixigua.com",
    "vip.1905.com",
    "www.fun.tv",
    "m.fun.tv",
];

pub(super) fn configured_root(site: &Value) -> Result<String> {
    let ext = match site.get("ext") {
        None | Some(Value::Null) => "",
        Some(Value::String(raw)) => raw,
        _ => bail!("JianPian ext 必须为根地址字符串"),
    };
    let override_root = match site["native"].get("baseUrl") {
        None | Some(Value::Null) => "",
        Some(Value::String(raw)) => raw,
        _ => bail!("JianPian baseUrl 必须为字符串"),
    };
    let raw = if !override_root.is_empty() {
        override_root
    } else if !ext.is_empty() {
        ext
    } else {
        DEFAULT_ROOT
    };
    if raw.len() > MAX_FIELD
        || raw.trim() != raw
        || raw.contains('\\')
        || raw.chars().any(char::is_control)
    {
        bail!("JianPian 根地址无效或过长");
    }
    Ok(base_url(&json!({}), "baseUrl", raw)?.to_string())
}

pub(super) struct JianPian {
    root: Url,
    // A private transport instance owns its own xg registrations. The legacy API
    // never impersonates the distinct Jianpian adapter in the shared registry.
    transport: jianpian::Jianpian,
}
impl JianPian {
    pub fn new(site: &Value) -> Result<Self> {
        let root = Url::parse(&configured_root(site)?)?;
        let mut transport = json!({});
        if let Some(value) = site["native"]
            .get("p2sBaseUrl")
            .filter(|value| !value.is_null())
        {
            let raw = value.as_str().context("JianPian p2sBaseUrl 必须为字符串")?;
            if raw.len() > MAX_FIELD
                || raw.trim() != raw
                || raw.contains('\\')
                || raw.chars().any(char::is_control)
            {
                bail!("JianPian P2S 根地址无效");
            }
            transport["native"] = json!({"p2sBaseUrl":raw});
        }
        Ok(Self {
            root,
            transport: jianpian::Jianpian::new(&transport)?,
        })
    }
    async fn api(
        &self,
        path: &str,
        query: &[(&str, &str)],
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let mut address = self.root.join(path)?;
        address
            .query_pairs_mut()
            .extend_pairs(query.iter().copied());
        // This fixed-header DEX protocol does not inherit subscription secrets.
        let saved_headers = std::mem::replace(&mut request.headers, json!({}));
        let saved_origin = std::mem::replace(&mut request.header_origin, self.root.origin());
        let result = request
            .json(address, &json!({"User-Agent":UA,"JPAUTH":PUBLIC_JPAUTH}))
            .await;
        request.headers = saved_headers;
        request.header_origin = saved_origin;
        result
    }
    fn field(value: &Value, key: &str) -> Result<String> {
        let field = match value.get(key) {
            None | Some(Value::Null) => String::new(),
            Some(value @ (Value::String(_) | Value::Number(_))) => text(value),
            _ => bail!("JianPian 字段 {key} 必须为字符串或数字"),
        };
        anyhow::ensure!(field.len() <= MAX_FIELD, "JianPian 字段 {key} 超过大小预算");
        Ok(field)
    }
    fn rows<'a>(value: &'a Value, label: &str) -> Result<&'a [Value]> {
        let rows = value
            .as_array()
            .with_context(|| format!("JianPian {label} 必须为数组"))?;
        anyhow::ensure!(rows.len() <= MAX_ITEMS, "JianPian {label} 超过数量预算");
        Ok(rows)
    }
    fn numeric(raw: &str, label: &str) -> Result<String> {
        anyhow::ensure!(
            !raw.is_empty() && raw.len() <= 16 && raw.bytes().all(|byte| byte.is_ascii_digit()),
            "JianPian {label} 必须为非负整数字符串"
        );
        let number: i32 = raw
            .parse()
            .with_context(|| format!("JianPian {label} 超过整数范围"))?;
        Ok(number.to_string())
    }
    fn picture(raw: &str) -> Result<String> {
        let raw = raw
            .split_once("@Headers=")
            .map_or(raw, |(address, _)| address);
        if raw.is_empty() {
            return Ok(String::new());
        }
        anyhow::ensure!(
            raw.len() <= MAX_FIELD
                && raw.trim() == raw
                && !raw.contains('\\')
                && !raw.chars().any(char::is_control),
            "JianPian 图片地址无效"
        );
        validate_url(&Url::parse(raw).context("JianPian 图片地址无效")?)?;
        Ok(format!(
            "{raw}@Headers={}",
            json!({"User-Agent":"jianpian-version365","Referer":"www.jianpianapp.com"})
        ))
    }
    fn cards(rows: &Value, search: bool, home: bool) -> Result<Vec<Value>> {
        Self::rows(rows, "目录")?
            .iter()
            .map(|row| {
                anyhow::ensure!(row.is_object(), "JianPian 目录项必须为对象");
                let id = Self::numeric(&Self::field(row, "id")?, "目录 ID")?;
                let title = Self::field(row, "title")?;
                let image = Self::field(row, if search { "thumbnail" } else { "path" })?;
                let picture = Self::picture(&image)?;
                let remarks = if search {
                    Self::field(row, "mask")?
                } else {
                    let count = if home {
                        String::new()
                    } else {
                        Self::field(row, "episodes_count")?
                    };
                    if count.is_empty() {
                        Self::field(&row["playlist"], "title")?
                    } else {
                        count
                    }
                };
                let token = format!(
                    "{DETAIL_TOKEN}{}",
                    URL_SAFE_NO_PAD.encode(serde_json::to_vec(&[id, title.clone(), image])?)
                );
                Ok(json!({"vod_id":token,"vod_name":title,"vod_pic":picture,"vod_remarks":remarks}))
            })
            .collect()
    }
    fn home(params: &Value) -> Value {
        let classes = ["全部", "电影", "电视剧", "动漫", "综艺"]
            .into_iter()
            .enumerate()
            .map(|(id, name)| json!({"type_id":id.to_string(),"type_name":name}))
            .collect::<Vec<_>>();
        let mut result = json!({"class":classes});
        if params["filter"].as_bool().unwrap_or(false) {
            result["filters"] = json!({});
        }
        result
    }
    async fn home_video(&self, request: &mut Request<'_>) -> Result<Value> {
        let response = self
            .api(
                "api/tag/hand",
                &[("code", CODE), ("channel", "wandoujia")],
                request,
            )
            .await?;
        let first = Self::rows(&response["data"], "推荐分组")?
            .first()
            .context("JianPian 推荐缺少首个分组")?;
        Ok(json!({"list":Self::cards(&first["video"],false,true)?}))
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let tid = Self::field(params, "tid")?;
        let mut category = Self::numeric(&tid, "分类 ID")?;
        if let Some(extend) = params.get("extend").filter(|value| !value.is_null()) {
            let extend = extend.as_object().context("JianPian extend 必须为对象")?;
            anyhow::ensure!(extend.len() <= 64, "JianPian 筛选项超过数量预算");
            // Only {cateId} occurs in the DEX URL template. Other keys cannot
            // change its fixed area/year/sort/type values.
            if params["filter"].as_bool().unwrap_or(false)
                && let Some(value) = extend.get("cateId")
            {
                let value = value.as_str().context("JianPian cateId 筛选必须为字符串")?;
                if !value.is_empty() {
                    category = Self::numeric(value, "cateId 筛选")?;
                }
            }
        }
        let _ = page(params)?;
        let pg = params
            .get("pg")
            .or_else(|| params.get("page"))
            .map(text)
            .unwrap_or_else(|| "1".into());
        let response = self
            .api(
                "api/crumb/list",
                &[
                    ("area", "0"),
                    ("code", CODE),
                    ("category_id", &category),
                    ("year", "0"),
                    ("limit", "24"),
                    ("channel", "wandoujia"),
                    ("page", &pg),
                    ("sort", "hot"),
                    ("type", "0"),
                ],
                request,
            )
            .await?;
        let cards = Self::cards(&response["data"], false, false)?;
        Ok(
            json!({"page":pg,"pagecount":i32::MAX,"limit":cards.len(),"total":i32::MAX,"list":cards}),
        )
    }
    async fn search(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        anyhow::ensure!(page(params)? == 1, "JianPian 旧版搜索协议仅支持第 1 页");
        let key = Self::field(params, "key")?;
        anyhow::ensure!(!key.trim().is_empty(), "JianPian 搜索词为空");
        let response = self
            .api("api/video/search", &[("page", "1"), ("key", &key)], request)
            .await?;
        Ok(json!({"list":Self::cards(&response["data"],true,false)?}))
    }
    fn detail_fields(params: &Value) -> Result<(String, [String; 3])> {
        let ids = params["ids"]
            .as_array()
            .context("JianPian 详情需要 ids 数组")?;
        anyhow::ensure!(ids.len() == 1, "JianPian 详情每次需要一个 ID");
        let raw = ids[0].as_str().context("JianPian 详情 ID 必须为字符串")?;
        anyhow::ensure!(
            !raw.is_empty() && raw.len() <= MAX_TOKEN,
            "JianPian 详情 ID 为空或过长"
        );
        let mut fields: [String; 3] = if let Some(encoded) = raw.strip_prefix(DETAIL_TOKEN) {
            serde_json::from_slice(
                &URL_SAFE_NO_PAD
                    .decode(encoded)
                    .context("JianPian 详情标识编码无效")?,
            )
            .context("JianPian 详情标识字段无效")?
        } else {
            raw.splitn(3, "$$$")
                .map(str::to_owned)
                .collect::<Vec<_>>()
                .try_into()
                .map_err(|_| anyhow::anyhow!("JianPian 详情标识不属于旧版协议"))?
        };
        anyhow::ensure!(
            fields.iter().all(|field| field.len() <= MAX_FIELD),
            "JianPian 详情字段过长"
        );
        fields[0] = Self::numeric(&fields[0], "详情 ID")?;
        Ok((raw.to_owned(), fields))
    }
    fn episodes(data: &Value, key: &str, minimum: usize, xg: bool) -> Result<Vec<String>> {
        if !data[key].is_array() {
            return Ok(Vec::new());
        }
        let rows = Self::rows(&data[key], "分集")?;
        // The installed DEX enables the online array only at length 2 or above.
        if rows.len() < minimum {
            return Ok(Vec::new());
        }
        let mut episodes = Vec::new();
        for row in rows {
            anyhow::ensure!(row.is_object(), "JianPian 分集项必须为对象");
            let title = Self::field(row, "title")?.replace(['#', '$'], " ");
            let url = Self::field(row, "url")?;
            if url.is_empty() {
                continue;
            }
            let url = if xg { format!("tvbox-xg:{url}") } else { url };
            episodes.push(format!(
                "{title}${PLAY_TOKEN}{}",
                URL_SAFE_NO_PAD.encode(url.as_bytes())
            ));
        }
        Ok(episodes)
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let (raw, [id, title, picture]) = Self::detail_fields(params)?;
        let response = self
            .api(
                "api/node/detail",
                &[("channel", "wandoujia"), ("id", &id)],
                request,
            )
            .await?;
        let data = &response["data"];
        anyhow::ensure!(data.is_object(), "JianPian 详情 data 必须为对象");
        let actors = Self::rows(&data["actors"], "演员")?
            .iter()
            .map(|actor| {
                anyhow::ensure!(actor.is_object(), "JianPian 演员项必须为对象");
                Self::field(actor, "name")
            })
            .collect::<Result<Vec<_>>>()?;
        let download = Self::episodes(data, "m3u8_downlist", 1, true)?;
        let online = Self::episodes(data, "new_m3u8_list", 2, false)?;
        anyhow::ensure!(
            download.len().saturating_add(online.len()) <= MAX_ITEMS,
            "JianPian 分集总数超过预算"
        );
        let mut names = Vec::new();
        let mut lines = Vec::new();
        for (name, episodes) in [("边下边播超清版", download), ("在线点播普清版", online)]
        {
            if !episodes.is_empty() {
                names.push(name);
                lines.push(episodes.join("#"));
            }
        }
        Ok(
            json!({"list":[{"vod_id":raw,"vod_name":title,"vod_pic":Self::picture(&picture)?,"vod_year":Self::field(&data["year"],"title")?,"vod_area":Self::field(&data["area"],"title")?,"vod_actor":format!("[{}]",actors.join(", ")),"vod_content":Self::field(data,"description")?,"type_name":"","vod_remarks":"","vod_director":"","vod_play_from":names.join("$$$"),"vod_play_url":lines.join("$$$")}]}),
        )
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let raw = params["id"]
            .as_str()
            .context("JianPian 播放 ID 必须为字符串")?;
        anyhow::ensure!(
            !raw.is_empty() && raw.len() <= MAX_TOKEN,
            "JianPian 播放 ID 为空或过长"
        );
        let url = if let Some(encoded) = raw.strip_prefix(PLAY_TOKEN) {
            String::from_utf8(
                URL_SAFE_NO_PAD
                    .decode(encoded)
                    .context("JianPian 播放标识编码无效")?,
            )
            .context("JianPian 播放标识不是 UTF-8")?
        } else {
            raw.to_owned()
        };
        anyhow::ensure!(
            !url.is_empty()
                && url.len() <= MAX_FIELD + 9
                && url.trim() == url
                && !url.contains('\\')
                && !url.chars().any(char::is_control),
            "JianPian 播放地址无效或过长"
        );
        let scheme = url
            .split(':')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        match scheme.as_str() {
            "http" | "https" => {
                let mut checked = Url::parse(&url).context("JianPian HTTP 播放地址无效")?;
                checked.set_fragment(None);
                validate_url(&checked)?;
                let host = checked.host_str().unwrap_or_default().trim_end_matches('.');
                if OFFICIAL_HOSTS.iter().any(|official| {
                    host == *official
                        || host
                            .strip_suffix(*official)
                            .is_some_and(|prefix| prefix.ends_with('.'))
                }) {
                    bail!(
                        "native_protocol: JianPian 官方站解析尚未迁移（旧版 parse=1/jx=1）；不会使用通用远程解析兜底"
                    );
                }
                Ok(json!({"parse":0,"playUrl":"","url":url}))
            }
            "ftp" | "xg" | "tvbox-xg" => {
                self.transport
                    .call("player", &json!({"id":url}), request)
                    .await
            }
            "rtmp" | "rtsp" | "udp" | "rtp" => Ok(json!({"parse":0,"playUrl":"","url":url})),
            _ => bail!("JianPian 播放地址协议未支持或不安全"),
        }
    }
}
impl SourceAdapter for JianPian {
    fn open_jianpian<'a>(
        &'a self,
        target: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<JianpianReader>> {
        self.transport.open_jianpian(target, request)
    }
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" => Ok(Self::home(params)),
                "homeVideo" => self.home_video(request).await,
                "category" => self.category(params, request).await,
                "search" => self.search(params, request).await,
                "detail" => self.detail(params, request).await,
                "player" => self.player(params, request).await,
                "media" => self.transport.call("media", params, request).await,
                _ => bail!("JianPian 没有 {method} 的已安装协议实现"),
            }
        })
    }
}
