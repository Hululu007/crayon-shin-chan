// Independently translated from the installed exact FirstAid DEX.
// Cached artifact SHA-256: e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use scraper::{ElementRef, Html, Selector};

pub(super) const DEFAULT_ROOT: &str = "https://m.youlai.cn";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/117.0.0.0 Safari/537.36";
const MAX_ITEMS: usize = 20_000;
const MAX_FIELD: usize = 8192;
const MAX_TOKEN: usize = 24 * 1024;
const TOKEN: &str = "firstaid:";
const CLASSES: [&str; 8] = [
    "急救技能",
    "家庭生活",
    "急危重症",
    "常见损伤",
    "动物致伤",
    "海洋急救",
    "中毒急救",
    "意外事故",
];

pub(super) struct FirstAid {
    root: Url,
}
impl FirstAid {
    pub fn new(site: &Value) -> Result<Self> {
        // The installed class has fixed endpoints and no ext/init override.
        Ok(Self {
            root: base_url(site, "baseUrl", DEFAULT_ROOT)?,
        })
    }
    fn headers() -> Value {
        json!({"User-Agent":UA})
    }
    fn selector(css: &str) -> Selector {
        Selector::parse(css).expect("constant FirstAid selector")
    }
    fn field(raw: &str) -> Result<&str> {
        if raw.len() > MAX_FIELD || raw.chars().any(char::is_control) {
            bail!("FirstAid 文本字段无效或超过大小预算");
        }
        Ok(raw)
    }
    fn parameter<'a>(params: &'a Value, key: &str) -> Result<&'a str> {
        let value = params
            .get(key)
            .and_then(Value::as_str)
            .with_context(|| format!("FirstAid 参数 {key} 必须为字符串"))?;
        if Self::field(value)?.is_empty() {
            bail!("FirstAid 参数 {key} 不能为空");
        }
        Ok(value)
    }
    fn node_text(node: ElementRef<'_>) -> Result<String> {
        let value = node
            .text()
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        Ok(Self::field(&value)?.to_owned())
    }
    fn text(doc: &Html, css: &str) -> Result<String> {
        doc.select(&Self::selector(css))
            .next()
            .map(Self::node_text)
            .transpose()
            .map(Option::unwrap_or_default)
    }
    fn document(html: &str) -> Result<Html> {
        let doc = Html::parse_document(html);
        if Self::text(&doc, "title")?
            .to_ascii_lowercase()
            .contains("just a moment")
            || doc
                .select(&Self::selector(
                    "#challenge-form, #cf-challenge-running, .cf-browser-verification",
                ))
                .next()
                .is_some()
        {
            bail!("FirstAid 返回人机验证页面");
        }
        Ok(doc)
    }
    fn attribute(doc: &Html, css: &str, name: &str) -> Result<String> {
        let value = doc
            .select(&Self::selector(css))
            .next()
            .and_then(|node| node.value().attr(name))
            .unwrap_or("");
        Ok(Self::field(value)?.to_owned())
    }
    fn url(&self, raw: &str) -> Result<Url> {
        let raw = Self::field(raw)?;
        if raw.is_empty() || raw.contains('\\') {
            bail!("FirstAid 地址格式无效");
        }
        let url = self.root.join(raw).context("FirstAid 地址格式无效")?;
        validate_url(&url)?;
        Ok(url)
    }
    fn source_url(&self, raw: &str) -> Result<Url> {
        let raw = Self::field(raw)?;
        for component in raw.split(['?', '#']).next().unwrap_or("").split('/') {
            let encoded = format!("v={component}");
            let decoded = url::form_urlencoded::parse(encoded.as_bytes())
                .next()
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default();
            if matches!(decoded.as_str(), "." | "..") || decoded.contains(['/', '\\']) {
                bail!("FirstAid 详情路径不能越过源站点");
            }
        }
        let url = self.url(raw)?;
        if url.origin() != self.root.origin() || !url.path().starts_with(self.root.path()) {
            bail!("FirstAid 详情地址越过源站点");
        }
        Ok(url)
    }
    fn image(&self, raw: &str) -> Result<String> {
        if raw.is_empty() {
            return Ok(String::new());
        }
        // The installed category/search wrappers prepend HTTPS to protocol-relative images.
        let raw = if raw.starts_with("//") {
            format!("https:{raw}")
        } else {
            raw.to_owned()
        };
        Ok(self.url(&raw)?.to_string())
    }
    fn slug(value: &str) -> Result<&str> {
        if value.is_empty()
            || value.len() > 128
            || !value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            bail!("FirstAid 分类路径无效");
        }
        Ok(value)
    }
    fn home() -> Value {
        json!({"class": CLASSES.iter().enumerate().map(|(index,name)| json!({"type_id":format!("jijiu|{index}"),"type_name":name})).collect::<Vec<_>>(),"list":[]})
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let (slug, index) = Self::parameter(params, "tid")?
            .split_once('|')
            .context("FirstAid 分类缺少 section 标识")?;
        let mut slug = Self::slug(slug)?;
        let index = index
            .parse::<usize>()
            .ok()
            .filter(|value| *value < CLASSES.len())
            .context("FirstAid 分类 section 无效")?;
        if !params["extend"].is_null() {
            let extend = params["extend"]
                .as_object()
                .context("FirstAid 筛选参数必须为对象")?;
            if let Some(value) = extend.get("cateId").filter(|value| !value.is_null()) {
                slug = Self::slug(value.as_str().context("FirstAid cateId 必须为字符串")?)?;
            }
        }
        let html = request
            .text(self.root.join(slug)?, &Self::headers())
            .await?;
        let doc = Self::document(&html)?;
        let poster = doc
            .select(&Self::selector(".block100"))
            .nth(index)
            .and_then(|node| node.value().attr("src"))
            .filter(|value| !value.is_empty())
            .context("FirstAid 分类缺少 section 图片")?;
        let poster = self.image(poster)?;
        let section = doc
            .select(&Self::selector(".jj-title-li"))
            .nth(index)
            .context("FirstAid 分类缺少 section 列表")?;
        let mut list = Vec::new();
        for card in section.select(&Self::selector(".list-br3")) {
            if list.len() == MAX_ITEMS {
                bail!("FirstAid 分类数量超过预算");
            }
            let anchor = card
                .select(&Self::selector("a"))
                .next()
                .context("FirstAid 分类卡片缺少链接")?;
            let id = self.source_url(anchor.value().attr("href").unwrap_or(""))?;
            let title = Self::node_text(anchor)?;
            if title.is_empty() {
                bail!("FirstAid 分类卡片缺少标题");
            }
            list.push(json!({"vod_id":id.as_str(),"vod_name":title,"vod_pic":poster}));
        }
        // The installed implementation does not use pg in its request or result.
        Ok(json!({"page":1,"pagecount":1,"limit":0,"total":list.len(),"list":list}))
    }
    async fn search(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let key = Self::parameter(params, "key")?;
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("q", key)
            .finish();
        let mut address = self.root.join("cse/search")?;
        address.set_query(Some(&query));
        let html = request.text(address, &Self::headers()).await?;
        let doc = Self::document(&html)?;
        let mut list = Vec::new();
        for card in doc.select(&Self::selector(".search-video-li.list-br2")) {
            if list.len() == MAX_ITEMS {
                bail!("FirstAid 搜索数量超过预算");
            }
            let href = card
                .select(&Self::selector("a"))
                .next()
                .and_then(|node| node.value().attr("href"))
                .context("FirstAid 搜索卡片缺少链接")?;
            let id = self.source_url(href)?;
            let title = card
                .select(&Self::selector("h5.line-clamp1"))
                .next()
                .map(Self::node_text)
                .transpose()?
                .filter(|value| !value.is_empty())
                .context("FirstAid 搜索卡片缺少标题")?;
            let image = card
                .select(&Self::selector("dt.logo-bg img"))
                .next()
                .and_then(|node| node.value().attr("src"))
                .unwrap_or("");
            list.push(json!({"vod_id":id.as_str(),"vod_name":title,"vod_pic":self.image(image)?}));
        }
        Ok(json!({"list":list}))
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        let address = self.source_url(&id)?;
        let html = request.text(address, &Self::headers()).await?;
        let doc = Self::document(&html)?;
        let title = Self::text(&doc, ".video-title.h1-title")?;
        if title.is_empty() {
            bail!("FirstAid 详情缺少标题");
        }
        let poster = self.image(&Self::attribute(
            &doc,
            ".video-cover.list-flex-in img",
            "src",
        )?)?;
        let doctor = Self::text(&doc, "span.doc-name")?;
        let content = Self::text(&doc, ".img-text-con")?;
        let mut media = Self::attribute(&doc, "#video source", "src")?;
        if media.is_empty() {
            media = Self::attribute(&doc, "#video", "src")?;
        }
        if media.is_empty() {
            bail!("FirstAid 详情缺少视频地址");
        }
        let media = self.url(&media)?;
        let token = format!("{TOKEN}{}", URL_SAFE_NO_PAD.encode(media.as_str()));
        let label = title.replace('$', "＄").replace('#', "＃");
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":title,"vod_pic":poster,"vod_actor":doctor,"vod_area":"中国","vod_content":content,"vod_play_from":"Qile","vod_play_url":format!("{label}{}{}", '$', token)}]}),
        )
    }
    fn player(&self, params: &Value) -> Result<Value> {
        let id = params
            .get("id")
            .and_then(Value::as_str)
            .context("FirstAid 播放标识必须为字符串")?;
        if id.len() > MAX_TOKEN {
            bail!("FirstAid 播放标识超过大小预算");
        }
        let media = if let Some(token) = id.strip_prefix(TOKEN) {
            let bytes = URL_SAFE_NO_PAD
                .decode(token)
                .context("FirstAid 播放标识编码无效")?;
            String::from_utf8(bytes).context("FirstAid 播放标识文本无效")?
        } else {
            id.to_owned()
        };
        Self::field(&media)?;
        let address = Url::parse(&media).context("FirstAid 视频地址无效")?;
        validate_url(&address)?;
        Ok(json!({"parse":0,"url":media,"header":Self::headers()}))
    }
}
impl SourceAdapter for FirstAid {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" => Ok(Self::home()),
                "category" => self.category(params, request).await,
                "search" => self.search(params, request).await,
                "detail" => self.detail(params, request).await,
                "player" => self.player(params),
                _ => bail!("FirstAid 不支持此能力"),
            }
        })
    }
}
