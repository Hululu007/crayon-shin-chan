// Independently implements the exact Bili wire protocol documented by:
// https://github.com/bizhangjie/CatVodSpider/blob/0c9346d49d951557942f4dac476a2959d20832da/app/src/main/java/com/github/catvod/spider/Bili.java
// Only HTTP and data parsing run here; no downloaded code or legacy proxy executes.
use super::*;
use scraper::Html;
use std::time::Instant;

const API: &str = "https://api.bilibili.com/";
const REFERER: &str = "https://www.bilibili.com/";
const MAX_ITEMS: usize = 512;
const MAX_EPISODES: usize = 2048;

pub(super) fn config(site: &Value) -> Result<Value> {
    match &site["ext"] {
        Value::Null => Ok(json!({})),
        Value::Object(_) => Ok(site["ext"].clone()),
        Value::String(raw) if raw.trim().is_empty() => Ok(json!({})),
        Value::String(raw) => {
            let ext: Value = serde_json::from_str(raw).context("Bili ext 必须是 JSON 对象")?;
            if !ext.is_object() {
                bail!("Bili ext 必须是 JSON 对象");
            }
            Ok(ext)
        }
        _ => bail!("Bili ext 必须是 JSON 对象"),
    }
}

pub(super) struct Bili {
    base: Url,
    ext: Value,
    cookie_cache: Mutex<Option<(Instant, String)>>,
}
impl Bili {
    pub fn new(site: &Value) -> Result<Self> {
        let ext = config(site)?;
        for field in ["cookie", "type", "json"] {
            if ext
                .get(field)
                .is_some_and(|v| !v.is_null() && !v.is_string())
            {
                bail!("Bili ext 字段 {field} 必须为字符串");
            }
        }
        Ok(Self {
            base: base_url(site, "baseUrl", API)?,
            ext,
            cookie_cache: Mutex::new(None),
        })
    }
    fn endpoint(&self, path: &str, pairs: &[(&str, String)]) -> Result<Url> {
        let mut address = self.base.join(path)?;
        if address.origin() != self.base.origin() {
            bail!("Bili API 地址越过源站点");
        }
        address
            .query_pairs_mut()
            .extend_pairs(pairs.iter().map(|(k, v)| (*k, v.as_str())));
        Ok(address)
    }
    fn public_headers() -> Value {
        json!({"User-Agent":DEFAULT_UA,"Referer":REFERER})
    }
    async fn headers(&self, request: &mut Request<'_>) -> Result<Value> {
        let mut headers = Self::public_headers();
        let raw = s(&self.ext, "cookie");
        let site_cookie = request.headers.as_object().is_some_and(|values| {
            values.iter().any(|(key, value)| {
                key.eq_ignore_ascii_case("cookie")
                    && value.as_str().is_some_and(|cookie| !cookie.is_empty())
            })
        });
        let remote = crate::http::is_http_url(&raw);
        let saved_cookie = if raw.is_empty() && !site_cookie {
            match request.store {
                Some(store) => s(
                    &crate::accounts::Accounts::new(store.clone())
                        .credentials(crate::accounts::Provider::Bili)?,
                    "cookie",
                ),
                None => String::new(),
            }
        } else {
            String::new()
        };
        let cookie = if !saved_cookie.is_empty() {
            request
                .store
                .context("Bili 本机账号存储不可用")?
                .authorize_account_endpoint(&self.base, &["api.bilibili.com"])?;
            saved_cookie
        } else if remote || (raw.is_empty() && !site_cookie) {
            let mut cached = self.cookie_cache.lock().await;
            if cached
                .as_ref()
                .is_some_and(|(at, _)| at.elapsed() < Duration::from_secs(300))
            {
                cached.as_ref().expect("checked cache").1.clone()
            } else {
                let mut value = if remote {
                    let address = Url::parse(&raw).context("Bili Cookie 资源地址无效")?;
                    validate_url(&address)?;
                    let bytes = request
                        .send_bytes(
                            address,
                            &json!({"User-Agent":DEFAULT_UA}),
                            reqwest::Method::GET,
                            None,
                            16 * 1024,
                        )
                        .await?
                        .0;
                    String::from_utf8(bytes)
                        .context("Bili Cookie 资源不是 UTF-8 文本")?
                        .trim()
                        .to_owned()
                } else {
                    String::new()
                };
                Self::validate_cookie(&value)?;
                if value.is_empty() && !site_cookie {
                    let payload = request
                        .json(
                            self.endpoint("x/frontend/finger/spi", &[])?,
                            &Self::public_headers(),
                        )
                        .await?;
                    let identity = Self::api_data(payload, false)?;
                    let buvid3 = Self::anonymous_id(&identity["b_3"])?;
                    value = format!("buvid3={buvid3}");
                    if !identity["b_4"].is_null() {
                        let buvid4 = Self::anonymous_id(&identity["b_4"])?;
                        value.push_str(&format!("; buvid4={buvid4}"));
                    }
                }
                *cached = Some((Instant::now(), value.clone()));
                value
            }
        } else {
            raw
        };
        Self::validate_cookie(&cookie)?;
        if !cookie.is_empty() {
            headers["Cookie"] = json!(cookie);
        }
        Ok(headers)
    }
    fn anonymous_id(value: &Value) -> Result<&str> {
        let id = value.as_str().context("Bili 匿名身份响应缺少合法标识")?;
        if id.is_empty()
            || id.len() > 512
            || !id
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))
        {
            bail!("Bili 匿名身份标识无效或超过资源预算");
        }
        Ok(id)
    }
    fn validate_cookie(cookie: &str) -> Result<()> {
        if cookie.len() > 16 * 1024
            || cookie.chars().any(|ch| ch.is_control())
            || (!cookie.is_empty() && !cookie.contains('='))
        {
            bail!("Bili Cookie 格式无效或超过资源预算");
        }
        Ok(())
    }
    async fn api(
        &self,
        path: &str,
        pairs: &[(&str, String)],
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let headers = self.headers(request).await?;
        let payload = request.json(self.endpoint(path, pairs)?, &headers).await?;
        Self::api_data(payload, false)
    }
    fn api_data(payload: Value, anonymous_nav: bool) -> Result<Value> {
        let code = text(&payload["code"])
            .parse::<i64>()
            .context("Bili 响应缺少合法业务 code")?;
        if code != 0 && !(anonymous_nav && code == -101 && payload["data"].is_object()) {
            let reason = match code {
                -101 => "需要登录；请配置有效 Cookie，不支持交互登录",
                -104 | -403 | 6002105 | 62002 => {
                    "无权访问；可能需要付费、会员或地区授权，当前不支持绕过"
                }
                -352 | -412 => "触发风控或人机验证，当前不执行验证脚本",
                -404 => "视频不存在或已删除",
                _ => "上游业务请求失败",
            };
            bail!("Bili {reason}（code={code}）");
        }
        if payload.get("data").is_none_or(Value::is_null) {
            bail!("Bili 成功响应缺少 data");
        }
        Ok(payload["data"].clone())
    }
    async fn home(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let raw = s(&self.ext, "json");
        let mut home = if !raw.is_empty() {
            let address = Url::parse(&raw).context("Bili 首页 JSON 地址无效")?;
            validate_url(&address)?;
            request
                .json(address, &json!({"User-Agent":DEFAULT_UA}))
                .await?
        } else {
            let types = s(&self.ext, "type");
            let mut classes = Vec::new();
            let mut filters = serde_json::Map::new();
            for kind in types.split('#').map(str::trim).filter(|v| !v.is_empty()) {
                classes.push(json!({"type_id":kind,"type_name":kind}));
                filters.insert(kind.to_owned(), Self::filters());
            }
            json!({"class":classes,"filters":filters})
        };
        let classes = home["class"]
            .as_array()
            .context("Bili 首页 JSON 缺少 class 数组")?;
        if classes.is_empty() {
            bail!("Bili 未配置首页分类；ext 需要 json 或 type");
        }
        if classes.len() > MAX_ITEMS {
            bail!("Bili 首页分类超过资源预算");
        }
        for class in classes {
            Self::input(&s(class, "type_id"), "首页分类 ID", 1024)?;
            Self::input(&s(class, "type_name"), "首页分类名称", 1024)?;
        }
        if home.get("filters").is_some_and(|v| !v.is_object()) {
            bail!("Bili 首页 filters 必须为对象");
        }
        if params["filter"] == false {
            home.as_object_mut()
                .context("Bili 首页需要对象")?
                .remove("filters");
        }
        Ok(home)
    }
    fn filters() -> Value {
        json!([{"key":"order","name":"排序","value":[{"n":"默认","v":"totalrank"},{"n":"最多点击","v":"click"},{"n":"最新发布","v":"pubdate"},{"n":"最多弹幕","v":"dm"},{"n":"最多收藏","v":"stow"}]},{"key":"duration","name":"时长","value":[{"n":"全部","v":"0"},{"n":"60分钟以上","v":"4"},{"n":"30~60分钟","v":"3"},{"n":"10~30分钟","v":"2"},{"n":"10分钟以下","v":"1"}]}])
    }
    fn input(value: &str, field: &str, limit: usize) -> Result<()> {
        if value.trim().is_empty() || value.len() > limit || value.chars().any(char::is_control) {
            bail!("Bili {field} 为空、无效或超过资源预算");
        }
        Ok(())
    }
    fn positive(value: &str, field: &str) -> Result<u64> {
        if value.is_empty() || value.len() > 20 || !value.bytes().all(|ch| ch.is_ascii_digit()) {
            bail!("Bili {field} 必须是正整数");
        }
        let number = value
            .parse::<u64>()
            .with_context(|| format!("Bili {field} 超过允许范围"))?;
        if number == 0 {
            bail!("Bili {field} 必须是正整数");
        }
        Ok(number)
    }
    fn rows(rows: &Value) -> Result<Vec<Value>> {
        let rows = rows.as_array().context("Bili 列表响应缺少数组")?;
        if rows.len() > MAX_ITEMS {
            bail!("Bili 列表超过资源预算");
        }
        rows.iter().map(|row| {
            let aid = s(row, "aid"); Self::positive(&aid, "视频 aid")?;
            let bvid = s(row, "bvid"); Self::bvid(&bvid)?;
            let title = Html::parse_fragment(&s(row,"title")).root_element().text().collect::<String>();
            Self::input(&title, "视频标题", 8192)?;
            let picture = s(row,"pic");
            let picture = if picture.starts_with("//") { format!("https:{picture}") } else { picture };
            Ok(json!({"vod_id":format!("{bvid}@{aid}"),"vod_name":title,"vod_pic":picture,"vod_remarks":row.get("duration").map(text).filter(|v| !v.is_empty()).unwrap_or_else(|| s(row,"length"))}))
        }).collect()
    }
    fn bvid(value: &str) -> Result<()> {
        if !value.is_empty()
            && (!value.starts_with("BV")
                || value.len() > 32
                || !value.bytes().all(|ch| ch.is_ascii_alphanumeric()))
        {
            bail!("Bili bvid 格式无效");
        }
        Ok(())
    }
    fn count(data: &Value, key: &str, fallback: Option<u64>) -> Result<u64> {
        if data.get(key).is_none_or(Value::is_null) {
            return fallback.with_context(|| format!("Bili 响应缺少 {key} 分页字段"));
        }
        text(&data[key])
            .parse::<u64>()
            .with_context(|| format!("Bili {key} 分页字段无效"))
    }
    async fn nav(&self, request: &mut Request<'_>) -> Result<Value> {
        let headers = self.headers(request).await?;
        let payload = request
            .json(self.endpoint("x/web-interface/nav", &[])?, &headers)
            .await?;
        let data = Self::api_data(payload, true)?;
        if data["isLogin"].as_bool().is_none() {
            bail!("Bili nav 响应缺少登录状态");
        }
        Ok(data)
    }
    fn wbi_query(nav: &Value, pg: usize, mid: &str) -> Result<Vec<(&'static str, String)>> {
        let mut key = String::new();
        for field in ["img_url", "sub_url"] {
            let address =
                Url::parse(&s(&nav["wbi_img"], field)).context("Bili nav 缺少有效 WBI 签名密钥")?;
            let name = address
                .path_segments()
                .and_then(|mut values| values.next_back())
                .and_then(|v| v.split('.').next())
                .context("Bili WBI 密钥格式无效")?;
            if name.len() != 32 || !name.bytes().all(|ch| ch.is_ascii_hexdigit()) {
                bail!("Bili WBI 密钥格式无效");
            }
            key.push_str(name);
        }
        const TABLE: [usize; 32] = [
            46, 47, 18, 2, 53, 8, 23, 32, 15, 50, 10, 31, 58, 3, 45, 35, 27, 43, 5, 49, 33, 9, 42,
            19, 29, 28, 14, 39, 12, 38, 41, 13,
        ];
        let mixin = TABLE
            .iter()
            .map(|index| key.as_bytes()[*index] as char)
            .collect::<String>();
        let wts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .context("Bili WBI 签名需要有效系统时间")?
            .as_secs()
            .to_string();
        // Numeric arguments have the same byte encoding in form encoding and WBI's canonical query.
        let mut pairs = vec![
            ("mid", mid.to_owned()),
            ("pn", pg.to_string()),
            ("ps", "30".to_owned()),
            ("wts", wts),
        ];
        let canonical = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs.iter().map(|(k, v)| (*k, v.as_str())))
            .finish();
        pairs.push((
            "w_rid",
            format!("{:x}", md5::compute(format!("{canonical}{mixin}"))),
        ));
        Ok(pairs)
    }
    async fn category(
        &self,
        params: &Value,
        search: bool,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let pg = page(params)?;
        let mut keyword = s(params, if search { "key" } else { "tid" });
        Self::input(
            &keyword,
            if search {
                "搜索关键词"
            } else {
                "分类 ID"
            },
            1024,
        )?;
        if !search && keyword.ends_with("/{pg}") {
            let mid = keyword.strip_suffix("/{pg}").expect("checked suffix");
            Self::positive(mid, "UP主 mid")?;
            let nav = self.nav(request).await?;
            let pairs = Self::wbi_query(&nav, pg, mid)?;
            let data = self.api("x/space/wbi/arc/search", &pairs, request).await?;
            let rows = Self::rows(&data["list"]["vlist"])?;
            let total = Self::count(&data["page"], "count", None)?;
            let limit = Self::count(&data["page"], "ps", Some(30))?;
            if limit == 0 || limit > MAX_ITEMS as u64 {
                bail!("Bili UP主分页大小超过资源预算");
            }
            return Ok(
                json!({"list":rows,"page":pg,"pagecount":total.div_ceil(limit).max(1),"limit":limit,"total":total}),
            );
        }
        let extend = &params["extend"];
        if !extend.is_null() && !extend.is_object() {
            bail!("Bili 分类 extend 必须为对象");
        }
        let order = s(extend, "order");
        let order = if order.is_empty() {
            "totalrank"
        } else {
            &order
        };
        let duration = s(extend, "duration");
        let duration = if duration.is_empty() { "0" } else { &duration };
        if !["totalrank", "click", "pubdate", "dm", "stow", "scores"].contains(&order)
            || !["0", "1", "2", "3", "4"].contains(&duration)
        {
            bail!("Bili 排序或时长筛选值不受支持");
        }
        let suffix = s(extend, "tid");
        if !search && !suffix.is_empty() {
            Self::input(&suffix, "分类筛选关键词", 1024)?;
            keyword = format!("{keyword} {suffix}");
        }
        let data = self
            .api(
                "x/web-interface/search/type",
                &[
                    ("search_type", "video".to_owned()),
                    ("keyword", keyword),
                    ("order", order.to_owned()),
                    ("duration", duration.to_owned()),
                    ("page", pg.to_string()),
                ],
                request,
            )
            .await?;
        let rows = Self::rows(&data["result"])?;
        let total = Self::count(&data, "numResults", None)?;
        let pages = Self::count(&data, "numPages", None)?;
        let limit = Self::count(&data, "pagesize", Some(20))?;
        if limit == 0 || limit > MAX_ITEMS as u64 {
            bail!("Bili 搜索分页大小超过资源预算");
        }
        Ok(json!({"list":rows,"page":pg,"pagecount":pages.max(1),"limit":limit,"total":total}))
    }
    fn flag(value: &Value) -> bool {
        crate::model::flag(value, false)
    }
    fn restrictions(data: &Value) -> Result<()> {
        if ["is_drm", "drm_tech_type", "need_drm"]
            .iter()
            .any(|key| Self::flag(&data[key]))
            || ["drm", "ContentProtection", "contentProtection"]
                .iter()
                .any(|key| {
                    data.get(*key).is_some_and(|value| {
                        !value.is_null() && value != false && value != "" && value != 0
                    })
                })
        {
            bail!("Bili DRM 内容尚不支持；不会绕过许可验证");
        }
        if Self::flag(&data["need_login"]) {
            bail!("Bili 内容需要登录；请配置有效 Cookie，不支持交互登录");
        }
        if [
            "need_vip",
            "is_preview",
            "is_upower_exclusive",
            "is_upower_play",
        ]
        .iter()
        .any(|key| Self::flag(&data[key]))
            || Self::flag(&data["rights"]["pay"])
        {
            bail!("Bili 付费、充电专属或试看内容尚不支持，不能将试看当作完整播放");
        }
        Ok(())
    }
    fn quality_limit(nav: &Value) -> u64 {
        if nav["isLogin"] != true {
            32
        } else if Self::flag(&nav["vipStatus"]) || Self::flag(&nav["vip"]["status"]) {
            127
        } else {
            80
        }
    }
    fn qualities(data: &Value, limit: u64) -> Result<Vec<(u64, String)>> {
        Self::restrictions(data)?;
        let ids = data["accept_quality"]
            .as_array()
            .context("Bili 播放响应缺少清晰度列表")?;
        let labels = data["accept_description"]
            .as_array()
            .context("Bili 播放响应缺少清晰度名称")?;
        if ids.is_empty() || ids.len() > 32 || ids.len() != labels.len() {
            bail!("Bili 清晰度列表无效或超过资源预算");
        }
        let mut result = Vec::new();
        for (id, label) in ids.iter().zip(labels) {
            let id = Self::positive(&text(id), "清晰度")?;
            if id > 127 {
                bail!("Bili 清晰度编号不受支持");
            }
            let label = Self::label(&text(label))?;
            if id <= limit && !result.iter().any(|(seen, _)| *seen == id) {
                result.push((id, label));
            }
        }
        if result.is_empty() {
            bail!("Bili 当前登录或会员权限没有可用清晰度");
        }
        Ok(result)
    }
    fn label(raw: &str) -> Result<String> {
        Self::input(raw, "剧集或清晰度名称", 2048)?;
        Ok(raw
            .replace('#', "＃")
            .replace('$', "＄")
            .replace('+', "＋")
            .replace(':', "："))
    }
    async fn play_data(
        &self,
        aid: &str,
        cid: &str,
        quality: u64,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        self.api(
            "x/player/playurl",
            &[
                ("avid", aid.to_owned()),
                ("cid", cid.to_owned()),
                ("qn", quality.to_string()),
                ("fnval", "4048".to_owned()),
                ("fourk", "1".to_owned()),
            ],
            request,
        )
        .await
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        let (bvid, aid) = id.split_once('@').context("Bili 详情 ID 必须为 bvid@aid")?;
        Self::bvid(bvid)?;
        Self::positive(aid, "视频 aid")?;
        let nav = self.nav(request).await?;
        let data = self
            .api("x/web-interface/view", &[("aid", aid.to_owned())], request)
            .await?;
        Self::restrictions(&data)?;
        if s(&data, "aid") != aid {
            bail!("Bili 详情 aid 与请求不符");
        }
        let returned_bvid = s(&data, "bvid");
        Self::bvid(&returned_bvid)?;
        if !bvid.is_empty() && returned_bvid != bvid {
            bail!("Bili 详情 bvid 与请求不符");
        }
        let cid = s(&data, "cid");
        Self::positive(&cid, "视频 cid")?;
        let title = s(&data, "title");
        Self::input(&title, "详情标题", 8192)?;
        let pages = data["pages"].as_array().context("Bili 详情缺少分 P 列表")?;
        if pages.is_empty() || pages.len() > MAX_EPISODES {
            bail!("Bili 分 P 列表为空或超过资源预算");
        }
        let play = self.play_data(aid, &cid, 127, request).await?;
        let qualities = Self::qualities(&play, Self::quality_limit(&nav))?;
        let qns = qualities
            .iter()
            .map(|(qn, _)| qn.to_string())
            .collect::<Vec<_>>()
            .join(":");
        let labels = qualities
            .iter()
            .map(|(_, label)| label.as_str())
            .collect::<Vec<_>>()
            .join(":");
        let mut seen = std::collections::HashSet::new();
        let mut episodes = Vec::new();
        for part in pages {
            let cid = s(part, "cid");
            Self::positive(&cid, "分 P cid")?;
            if !seen.insert(cid.clone()) {
                bail!("Bili 分 P 列表含重复 cid");
            }
            episodes.push(format!(
                "{}${aid}+{cid}+{qns}+{labels}",
                Self::label(&s(part, "part"))?
            ));
        }
        let mut names = vec!["B站".to_owned()];
        let mut lines = vec![episodes.join("#")];
        let related = self
            .api(
                "x/web-interface/archive/related",
                &[(
                    "bvid",
                    if returned_bvid.is_empty() {
                        bvid.to_owned()
                    } else {
                        returned_bvid
                    },
                )],
                request,
            )
            .await?;
        let related = related.as_array().context("Bili 相关视频缺少数组")?;
        if related.len() > MAX_ITEMS {
            bail!("Bili 相关视频超过资源预算");
        }
        let mut related_episodes = Vec::new();
        for row in related {
            let aid = s(row, "aid");
            Self::positive(&aid, "相关视频 aid")?;
            let cid = s(row, "cid");
            Self::positive(&cid, "相关视频 cid")?;
            related_episodes.push(format!(
                "{}${aid}+{cid}+{qns}+{labels}",
                Self::label(&s(row, "title"))?
            ));
        }
        if !related_episodes.is_empty() {
            names.push("相关".to_owned());
            lines.push(related_episodes.join("#"));
        }
        let picture = s(&data, "pic");
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":title,"vod_pic":if picture.starts_with("//") {format!("https:{picture}")}else{picture},"type_name":data["tname"],"vod_content":data["desc"],"vod_director":data["owner"]["name"],"vod_remarks":format!("{}分钟",Self::count(&data,"duration",Some(0))?/60),"vod_play_from":names.join("$$$"),"vod_play_url":lines.join("$$$")}]}),
        )
    }
    fn media_url(&self, raw: &str) -> Result<String> {
        let raw = http_media(raw)?;
        let address = Url::parse(&raw).context("Bili 媒体地址无效")?;
        let host = address.host_str().context("Bili 媒体地址没有域名")?;
        let trusted = [
            "bilivideo.com",
            "bilivideo.cn",
            "bilivideo.net",
            "akamaized.net",
        ]
        .iter()
        .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")));
        if address.origin() != self.base.origin() && !trusted {
            bail!("Bili 媒体地址不属于已声明的 CDN 域名");
        }
        Ok(raw)
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = s(params, "id");
        Self::input(&id, "播放 ID", 8192)?;
        let fields = id.split('+').collect::<Vec<_>>();
        if fields.len() != 4 {
            bail!("Bili 播放 ID 必须包含 aid、cid 和清晰度信息");
        }
        let aid = fields[0];
        let cid = fields[1];
        Self::positive(aid, "播放 aid")?;
        Self::positive(cid, "播放 cid")?;
        let ids = fields[2].split(':').map(|v| json!(v)).collect::<Vec<_>>();
        let labels = fields[3].split(':').map(|v| json!(v)).collect::<Vec<_>>();
        let nav = self.nav(request).await?;
        let qualities = Self::qualities(
            &json!({"accept_quality":ids,"accept_description":labels}),
            Self::quality_limit(&nav),
        )?;
        let requested = if params.get("quality").is_some() {
            let requested = Self::positive(&s(params, "quality"), "所选清晰度")?;
            if !qualities.iter().any(|(qn, _)| *qn == requested) {
                bail!("Bili 所选清晰度未获当前权限允许");
            }
            requested
        } else {
            qualities
                .iter()
                .map(|(qn, _)| *qn)
                .max()
                .context("Bili 没有可用清晰度")?
        };
        let data = self.play_data(aid, cid, requested, request).await?;
        Self::restrictions(&data)?;
        let actual = Self::count(&data, "quality", None)?;
        if actual == 0
            || actual > requested
            || (params.get("quality").is_some() && actual != requested)
        {
            bail!("Bili 未返回所请求且获授权的清晰度");
        }
        let mut result = json!({"parse":0,"playUrl":"","header":Self::public_headers(),"quality":actual,"danmaku":format!("{API}x/v1/dm/list.so?oid={cid}")});
        if data["dash"].is_object() {
            result["url"] = json!("");
            result["type"] = json!("mpd");
            result["dashManifest"] = json!(self.dash_manifest(&data["dash"], actual)?);
        } else {
            let urls = data["durl"]
                .as_array()
                .context("Bili 播放响应既无 DASH 也无 durl")?;
            if urls.is_empty() {
                bail!("Bili durl 播放列表为空");
            }
            if urls.len() > 1 {
                let playlist = crate::media::flv_segments::Playlist::from_bili(&data, |raw| {
                    self.media_url(raw)
                })?;
                result["url"] = json!("");
                result["type"] = json!("flv");
                result["flvSegments"] = serde_json::to_value(playlist)?;
            } else {
                result["url"] = json!(self.media_url(&s(&urls[0], "url"))?);
            }
        }
        Ok(result)
    }
    fn xml(raw: &str) -> String {
        raw.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace("'", "&apos;")
    }
    fn alias(data: &Value, a: &str, b: &str) -> String {
        data.get(a)
            .or_else(|| data.get(b))
            .map(text)
            .unwrap_or_default()
    }
    fn range(raw: &str) -> Result<String> {
        let (a, b) = raw.split_once('-').context("Bili DASH 字节范围格式无效")?;
        let start = a.parse::<u64>().context("Bili DASH 字节范围无效")?;
        let end = b.parse::<u64>().context("Bili DASH 字节范围无效")?;
        if start > end {
            bail!("Bili DASH 字节范围起止颠倒");
        }
        Ok(format!("{start}-{end}"))
    }
    fn representation(&self, media: &Value, kind: &str, index: usize) -> Result<String> {
        Self::restrictions(media)?;
        let mime = Self::alias(media, "mimeType", "mime_type");
        if mime != format!("{kind}/mp4") {
            bail!("Bili DASH 媒体 MIME 类型不受支持");
        }
        let codecs = s(media, "codecs");
        Self::input(&codecs, "DASH codecs", 128)?;
        if !codecs
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b".,-_".contains(&ch))
        {
            bail!("Bili DASH codecs 无效");
        }
        let bandwidth = Self::positive(&s(media, "bandwidth"), "DASH bandwidth")?;
        if bandwidth > 1_000_000_000 {
            bail!("Bili DASH 码率超过资源预算");
        }
        let address = self.media_url(&Self::alias(media, "baseUrl", "base_url"))?;
        let segment = media
            .get("SegmentBase")
            .or_else(|| media.get("segment_base"))
            .context("Bili DASH 缺少 SegmentBase")?;
        let range = Self::range(&Self::alias(segment, "indexRange", "index_range"))?;
        let initialization =
            Self::range(&Self::alias(segment, "Initialization", "initialization"))?;
        let mut extra = String::new();
        if kind == "video" {
            let width = Self::positive(&s(media, "width"), "DASH width")?;
            let height = Self::positive(&s(media, "height"), "DASH height")?;
            if width > 16384 || height > 16384 {
                bail!("Bili DASH 分辨率超过资源预算");
            }
            let frame = Self::alias(media, "frameRate", "frame_rate");
            if frame.is_empty()
                || frame.len() > 32
                || !frame
                    .bytes()
                    .all(|ch| ch.is_ascii_digit() || b"./".contains(&ch))
            {
                bail!("Bili DASH 帧率格式无效");
            }
            let parts = frame.split('/').collect::<Vec<_>>();
            let rate = match parts.as_slice() {
                [value] => value.parse::<f64>().ok(),
                [numerator, denominator] => {
                    match (numerator.parse::<f64>(), denominator.parse::<f64>()) {
                        (Ok(a), Ok(b)) if a > 0.0 && b > 0.0 => Some(a / b),
                        _ => None,
                    }
                }
                _ => None,
            };
            if !rate.is_some_and(|rate| rate.is_finite() && rate > 0.0 && rate <= 1000.0) {
                bail!("Bili DASH 帧率超过允许范围");
            }
            extra = format!(" width=\"{width}\" height=\"{height}\" frameRate=\"{frame}\"");
        }
        Ok(format!(
            "<Representation id=\"{kind}{index}\" bandwidth=\"{bandwidth}\" codecs=\"{}\" mimeType=\"{mime}\" startWithSAP=\"1\"{extra}><BaseURL>{}</BaseURL><SegmentBase indexRange=\"{range}\"><Initialization range=\"{initialization}\"/></SegmentBase></Representation>",
            Self::xml(&codecs),
            Self::xml(&address)
        ))
    }
    fn dash_manifest(&self, dash: &Value, quality: u64) -> Result<String> {
        Self::restrictions(dash)?;
        let duration = dash["duration"]
            .as_f64()
            .context("Bili DASH 缺少 duration")?;
        let buffer = dash
            .get("minBufferTime")
            .or_else(|| dash.get("min_buffer_time"))
            .and_then(Value::as_f64)
            .unwrap_or(1.5);
        if !duration.is_finite()
            || duration <= 0.0
            || duration > 604800.0
            || !buffer.is_finite()
            || buffer <= 0.0
            || buffer > 60.0
        {
            bail!("Bili DASH 时长或缓冲参数超过资源预算");
        }
        let videos = dash["video"].as_array().context("Bili DASH 缺少视频轨")?;
        let audios = dash["audio"]
            .as_array()
            .context("Bili DASH 缺少音频轨，不能把无声视频当作完整播放")?;
        if videos.len().saturating_add(audios.len()) > 64 {
            bail!("Bili DASH 轨道数量超过资源预算");
        }
        if audios.is_empty() {
            bail!("Bili DASH 缺少音频轨，不能把无声视频当作完整播放");
        }
        let mut video = String::new();
        let mut matched = false;
        for (index, row) in videos.iter().enumerate() {
            let qn = Self::positive(&s(row, "id"), "DASH 清晰度")?;
            if qn <= quality {
                video.push_str(&self.representation(row, "video", index)?);
                matched |= qn == quality;
            }
        }
        if !matched {
            bail!("Bili DASH 没有响应清晰度对应的视频轨");
        }
        let mut audio = String::new();
        for (index, row) in audios.iter().enumerate() {
            audio.push_str(&self.representation(row, "audio", index)?);
        }
        let xml = format!(
            "<MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" type=\"static\" mediaPresentationDuration=\"PT{duration}S\" minBufferTime=\"PT{buffer}S\" profiles=\"urn:mpeg:dash:profile:isoff-on-demand:2011\"><Period start=\"PT0S\" duration=\"PT{duration}S\"><AdaptationSet contentType=\"video\">{video}</AdaptationSet><AdaptationSet contentType=\"audio\">{audio}</AdaptationSet></Period></MPD>"
        );
        if xml.len() > 1024 * 1024 {
            bail!("Bili DASH 清单超过资源预算");
        }
        Ok(xml)
    }
}
impl SourceAdapter for Bili {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" => self.home(params, request).await,
                "homeVideo" => {
                    let data = self
                        .api(
                            "x/web-interface/popular",
                            &[("ps", "20".to_owned())],
                            request,
                        )
                        .await?;
                    Ok(json!({"list":Self::rows(&data["list"])?}))
                }
                "category" => self.category(params, false, request).await,
                "search" => self.category(params, true, request).await,
                "detail" => self.detail(params, request).await,
                "player" => self.player(params, request).await,
                _ => bail!("Bili 尚未实现该协议方法"),
            }
        })
    }
}
