// Protocol facts only; this is an independent Rust implementation:
// https://github.com/jinqiusky/TvJar/blob/5c9d314985607edfd60edf60438376506e1eda02/app/src/main/java/com/github/catvod/spider/Ddys.java
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use regex::Regex;
use scraper::{Html, Selector};
use std::{
    collections::{BTreeMap, HashSet},
    sync::LazyLock,
};

static PAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/page/(\d+)/?").expect("constant pagination pattern"));
static COVER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"url\(\s*["']?([^"')]+)["']?\s*\)"#).expect("constant cover pattern")
});

pub(super) struct Ddys {
    base: Url,
    search: Url,
    overseas: Url,
    cookies: Mutex<BTreeMap<String, String>>,
}
impl Ddys {
    pub fn new(site: &Value) -> Result<Self> {
        Ok(Self {
            base: base_url(site, "baseUrl", "https://ddys.tv/")?,
            search: base_url(site, "searchBaseUrl", "https://www.google.com/")?,
            overseas: base_url(site, "overseasBaseUrl", "https://w.ddys.tv/")?,
            cookies: Mutex::new(BTreeMap::new()),
        })
    }
    fn selector(css: &str) -> Selector {
        Selector::parse(css).expect("constant Ddys selector")
    }
    fn text(doc: &Html, css: &str) -> String {
        doc.select(&Self::selector(css))
            .flat_map(|item| item.text())
            .collect::<String>()
            .trim()
            .to_owned()
    }
    fn document(html: &str) -> Result<Html> {
        let doc = Html::parse_document(html);
        let title = Self::text(&doc, "title").to_ascii_lowercase();
        if title.contains("just a moment")
            || title == "loading..."
            || doc
                .select(&Self::selector(
                    "#challenge-form, #cf-challenge-running, .cf-browser-verification",
                ))
                .next()
                .is_some()
        {
            bail!("Ddys 返回验证页面");
        }
        Ok(doc)
    }
    async fn headers(&self) -> Value {
        let cookies = self
            .cookies
            .lock()
            .await
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("; ");
        let mut headers = json!({"User-Agent":DEFAULT_UA,"Referer":self.base.as_str()});
        if !cookies.is_empty() {
            headers["Cookie"] = json!(cookies);
        }
        headers
    }
    async fn fetch(&self, address: Url, request: &mut Request<'_>) -> Result<String> {
        let own = address.origin() == self.base.origin();
        let html = request.text(address, &self.headers().await).await?;
        if own && !request.response_cookies.is_empty() {
            let mut cookies = self.cookies.lock().await;
            for cookie in &request.response_cookies {
                if let Some((key, value)) = cookie.split_once('=')
                    && !key.is_empty()
                    && key
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                {
                    cookies.insert(key.to_owned(), value.to_owned());
                }
            }
            if cookies.len() > 32
                || cookies
                    .iter()
                    .map(|(key, value)| key.len() + value.len() + 2)
                    .sum::<usize>()
                    > 8192
            {
                cookies.clear();
                bail!("Ddys Cookie 超过资源预算");
            }
        }
        Ok(html)
    }
    fn address(&self, path: &str) -> Result<Url> {
        let url = self.base.join(path)?;
        self.ensure_site(&url)?;
        Ok(url)
    }
    fn ensure_site(&self, url: &Url) -> Result<()> {
        validate_url(url)?;
        if url.origin() != self.base.origin()
            || !url.path().starts_with(self.base.path())
            || url.query().is_some()
        {
            bail!("Ddys 地址越过源站点");
        }
        Ok(())
    }
    fn slug(&self, url: &Url) -> Result<String> {
        self.ensure_site(url)?;
        let value = url
            .path()
            .strip_prefix(self.base.path())
            .unwrap_or("")
            .trim_matches('/');
        if value.is_empty()
            || value.len() > 512
            || value
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
            || value.starts_with("category/")
        {
            bail!("Ddys 影片标识无效");
        }
        Ok(value.to_owned())
    }
    fn title(value: &str) -> (String, String) {
        if let Some((name, remarks)) = value.split_once('(') {
            (
                name.trim().to_owned(),
                remarks.trim_end_matches(')').trim().to_owned(),
            )
        } else {
            (value.trim().to_owned(), "全".to_owned())
        }
    }
    fn cards(&self, doc: &Html) -> Result<Vec<Value>> {
        let mut seen = HashSet::new();
        let mut list = Vec::new();
        for item in doc.select(&Self::selector("div.post-box-container")) {
            let anchor = item
                .select(&Self::selector(".post-box-title a[href]"))
                .next()
                .context("Ddys 影片卡片缺少链接")?;
            let url = self.address(anchor.value().attr("href").unwrap_or(""))?;
            let id = self.slug(&url)?;
            if !seen.insert(id.clone()) {
                continue;
            }
            let title = anchor.text().collect::<String>();
            let (name, remarks) = Self::title(&title);
            if name.is_empty() {
                bail!("Ddys 影片卡片没有标题");
            }
            let cover = item
                .select(&Self::selector(".post-box-image"))
                .next()
                .and_then(|node| node.value().attr("style"))
                .and_then(|style| COVER.captures(style))
                .and_then(|capture| self.base.join(&capture[1]).ok())
                .map(|url| url.to_string())
                .unwrap_or_default();
            list.push(json!({"vod_id":id,"vod_name":name,"vod_pic":cover,"vod_remarks":remarks}));
        }
        Ok(list)
    }
    fn classes(&self, doc: &Html, filter: bool) -> Result<Vec<Value>> {
        const NAMES: [&str; 14] = [
            "热映中",
            "欧美剧",
            "日剧",
            "韩剧",
            "华语剧",
            "其他地区",
            "全部",
            "欧美电影",
            "日韩电影",
            "华语电影",
            "新番",
            "动画",
            "纪录片",
            "综艺",
        ];
        let mut seen = HashSet::new();
        let mut classes = Vec::new();
        for anchor in doc.select(&Self::selector("li.menu-item a[href]")) {
            let name = anchor.value().attr("title").unwrap_or("").trim();
            if name.is_empty()
                || (filter && !NAMES.contains(&name))
                || !seen.insert(name.to_owned())
            {
                continue;
            }
            let url = self.address(anchor.value().attr("href").unwrap_or(""))?;
            let Some(id) = url
                .path()
                .strip_prefix(&format!("{}category/", self.base.path()))
                .map(|id| id.trim_matches('/'))
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            classes.push(json!({"type_id":id,"type_name":name}));
        }
        Ok(classes)
    }
    fn page_count(doc: &Html, current: usize) -> usize {
        doc.select(&Self::selector("div.nav-links a[href]"))
            .filter_map(|anchor| PAGE.captures(anchor.value().attr("href")?))
            .filter_map(|cap| cap[1].parse::<usize>().ok())
            .max()
            .unwrap_or(current)
            .max(current)
    }
    fn field(value: &str, start: &str, ends: &[&str]) -> String {
        let Some((_, tail)) = value.split_once(start) else {
            return String::new();
        };
        let end = ends
            .iter()
            .filter_map(|end| tail.find(end))
            .min()
            .unwrap_or(tail.len());
        tail[..end].trim().to_owned()
    }
    fn track_lines(&self, doc: &Html, season: usize) -> Result<(String, String)> {
        let mut inside = Vec::new();
        let mut outside = Vec::new();
        let mut seen = HashSet::new();
        for script in doc.select(&Self::selector(".wp-playlist-script")) {
            let text = script.text().collect::<String>();
            let data: Value =
                serde_json::from_str(text.trim()).context("Ddys 播放列表 JSON 无效")?;
            let tracks = data["tracks"]
                .as_array()
                .context("Ddys 播放列表缺少 tracks")?;
            for track in tracks {
                let required = |field: &str| -> Result<String> {
                    let value = s(track, field);
                    if value.is_empty() || value.len() > 8192 {
                        bail!("Ddys track 缺少或无效 {field}");
                    }
                    Ok(value)
                };
                let name = required("caption")?;
                if name.contains(['$', '#']) {
                    bail!("Ddys 集名包含保留分隔符");
                }
                let id = required("src1")?;
                let path = required("src0")?;
                let key = required("src2")?;
                let sub = required("subsrc")?;
                if !seen.insert(id.clone()) {
                    bail!("Ddys 第{season}季剧集重复");
                }
                let mut domestic = self.address("getvddr/video")?;
                domestic.query_pairs_mut().extend_pairs([
                    ("id", id.as_str()),
                    ("dim", "1080P+"),
                    ("type", "mix"),
                ]);
                let mut overseas = self.overseas.join(&path)?;
                validate_url(&overseas)?;
                if overseas.origin() != self.overseas.origin() || overseas.query().is_some() {
                    bail!("Ddys 海外线路地址越过配置站点");
                }
                overseas.query_pairs_mut().append_pair("ddrkey", &key);
                let subtitle = self.address(&format!("subddr/{sub}"))?;
                if !subtitle
                    .path()
                    .starts_with(&self.base.join("subddr/")?.path().to_owned())
                {
                    bail!("Ddys 字幕路径越界");
                }
                for (list, kind, url) in [
                    (&mut inside, "domestic", domestic),
                    (&mut outside, "overseas", overseas),
                ] {
                    let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(
                        &json!({"kind":kind,"url":url.as_str(),"subtitle":subtitle.as_str()}),
                    )?);
                    list.push(format!("{name}$ddys:{encoded}"));
                }
            }
        }
        if inside.is_empty() {
            bail!("Ddys 第{season}季没有完整的双线路剧集");
        }
        Ok((inside.join("#"), outside.join("#")))
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        let address = self.address(&format!("{id}/"))?;
        self.slug(&address)?;
        let html = self.fetch(address.clone(), request).await?;
        let (mut vod, pages, first) = {
            let doc = Self::document(&html)?;
            let title = Self::text(&doc, "h1.post-title");
            let (name, remarks) = Self::title(&title);
            if name.is_empty() {
                bail!("Ddys 详情缺少标题");
            }
            let abstract_text = Self::text(&doc, "div.abstract");
            let pic = doc
                .select(&Self::selector("div.post img[src]"))
                .next()
                .and_then(|node| node.value().attr("src"))
                .map(|value| self.base.join(value).map(|url| url.to_string()))
                .transpose()?
                .unwrap_or_default();
            let vod = json!({"vod_id":id,"vod_name":name,"vod_remarks":remarks,"vod_pic":pic,"vod_director":Self::field(&abstract_text,"导演:",&["演员:"]),"vod_actor":Self::field(&abstract_text,"演员:",&["类型:"]),"type_name":Self::field(&abstract_text,"类型:",&["制片","地区:","年份:"]),"vod_area":Self::field(&abstract_text,"地区:",&["年份:"]),"vod_year":Self::field(&abstract_text,"年份:",&["简介:"]),"vod_content":Self::field(&abstract_text,"简介:",&[])});
            let mut pages = BTreeMap::new();
            for anchor in doc.select(&Self::selector("a.post-page-numbers[href]")) {
                let value = anchor.text().collect::<String>();
                let number: usize = value.trim().parse().context("Ddys 季号无效")?;
                if number == 0 || number > 100 {
                    bail!("Ddys 季数超过资源预算");
                }
                let target = self.address(anchor.value().attr("href").unwrap_or(""))?;
                let expected = if number == 1 {
                    address.clone()
                } else {
                    self.address(&format!("{id}/{number}/"))?
                };
                if target != expected {
                    bail!("Ddys 分季链接越过影片站点路径");
                }
                if number != 1 {
                    pages.insert(number, target);
                }
            }
            (vod, pages, self.track_lines(&doc, 1)?)
        };
        let mut names = vec!["第1季".to_owned(), "第1季:海外".to_owned()];
        let mut lines = vec![first.0, first.1];
        for (season, address) in pages {
            let html = self.fetch(address, request).await?;
            let pair = {
                let doc = Self::document(&html)?;
                self.track_lines(&doc, season)?
            };
            names.extend([format!("第{season}季"), format!("第{season}季:海外")]);
            lines.extend([pair.0, pair.1]);
        }
        vod["vod_play_from"] = json!(names.join("$$$"));
        vod["vod_play_url"] = json!(lines.join("$$$"));
        Ok(json!({"list":[vod]}))
    }
    async fn search(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        if page(params)? != 1 {
            bail!("Ddys 旧版 Google 搜索没有已验证的分页协议");
        }
        let key = s(params, "key");
        if key.trim().is_empty() || key.len() > 2048 {
            bail!("搜索词为空或过长");
        }
        let mut address = self.search.join("search")?;
        address
            .query_pairs_mut()
            .append_pair("q", &format!("site:ddys.tv {key}"));
        let html = self.fetch(address, request).await?;
        let links = {
            let doc = Self::document(&html)?;
            let mut links = Vec::new();
            let mut seen = HashSet::new();
            for anchor in doc.select(&Self::selector("div.yuRUbf a[href]")) {
                if anchor.select(&Self::selector("h3")).next().is_none() {
                    continue;
                }
                let url = self.address(anchor.value().attr("href").unwrap_or(""))?;
                self.slug(&url)?;
                if seen.insert(url.to_string()) {
                    links.push(url);
                }
                if links.len() > 10 {
                    bail!("Ddys 搜索候选超过资源预算");
                }
            }
            if links.is_empty() {
                let message = Self::text(&doc, "#topstuff");
                if !message.contains("did not match any documents")
                    && !message.contains("找不到和您查询")
                {
                    bail!("Ddys 搜索页面没有已知结果或明确空结果标记");
                }
            }
            links
        };
        let mut list = Vec::new();
        for address in links {
            let html = self.fetch(address.clone(), request).await?;
            let doc = Self::document(&html)?;
            let canonical = doc
                .select(&Self::selector("link[rel=canonical][href]"))
                .next()
                .and_then(|node| node.value().attr("href"))
                .context("Ddys 搜索详情缺少 canonical")?;
            let id = self.slug(&self.address(canonical)?)?;
            let (name, remarks) = Self::title(&Self::text(&doc, "h1.post-title"));
            if name.is_empty() {
                bail!("Ddys 搜索详情没有标题");
            }
            let pic = doc
                .select(&Self::selector("div.post img[src]"))
                .next()
                .and_then(|node| node.value().attr("src"))
                .map(|value| self.base.join(value).map(|url| url.to_string()))
                .transpose()?
                .unwrap_or_default();
            list.push(json!({"vod_id":id,"vod_name":name,"vod_remarks":remarks,"vod_pic":pic}));
        }
        Ok(json!({"list":list}))
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = s(params, "id");
        if id.len() > 32 * 1024 {
            bail!("Ddys 播放标识过长");
        }
        let (kind, url, subtitle) = if let Some(encoded) = id.strip_prefix("ddys:") {
            let data: Value = serde_json::from_slice(
                &URL_SAFE_NO_PAD
                    .decode(encoded)
                    .context("Ddys 播放标识不是 Base64")?,
            )
            .context("Ddys 播放标识不是 JSON")?;
            (s(&data, "kind"), s(&data, "url"), s(&data, "subtitle"))
        } else {
            let (url, subtitle) = id.split_once('|').context("Ddys 播放标识缺少字幕字段")?;
            (
                if Url::parse(url)?
                    .query_pairs()
                    .any(|(key, _)| key == "ddrkey")
                {
                    "overseas"
                } else {
                    "domestic"
                }
                .to_owned(),
                url.to_owned(),
                subtitle.to_owned(),
            )
        };
        let url = Url::parse(&url)?;
        validate_url(&url)?;
        let media = match kind.as_str() {
            "domestic" => {
                if url.origin() != self.base.origin()
                    || url.path() != self.base.join("getvddr/video")?.path()
                {
                    bail!("Ddys 国内线路越过配置站点");
                }
                let data = request.json(url, &self.headers().await).await?;
                http_media(&s(&data, "url"))?
            }
            "overseas" => {
                if url.origin() != self.overseas.origin()
                    || !url.query_pairs().any(|(key, _)| key == "ddrkey")
                {
                    bail!("Ddys 海外线路越过配置站点");
                }
                request
                    .redirect_target(url, &self.headers().await)
                    .await?
                    .to_string()
            }
            _ => bail!("Ddys 播放线路类型无效"),
        };
        let mut out = json!({"parse":0,"url":media,"header":{"User-Agent":DEFAULT_UA,"Referer":self.base.as_str()}});
        let result = async {
            let subtitle = Url::parse(&subtitle)?;
            self.ensure_site(&subtitle)?;
            if !subtitle
                .path()
                .starts_with(self.base.join("subddr/")?.path())
            {
                bail!("Ddys 字幕越过站点路径");
            }
            subtitles::load(subtitle, &self.headers().await, request).await
        }
        .await;
        match result {
            Ok(subtitle) => {
                out["subt"] = json!(subtitle);
                out["subf"] = json!("/vtt/utf-8");
            }
            Err(error) if request.cancel.is_cancelled() => return Err(error),
            Err(error) => {
                out["subt"] = Value::Null;
                out["subtitleError"] = json!(format!("{error:#}"));
            }
        }
        Ok(out)
    }
}
impl SourceAdapter for Ddys {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" | "homeVideo" => {
                    let html = self.fetch(self.base.clone(), request).await?;
                    let doc = Self::document(&html)?;
                    let list = self.cards(&doc)?;
                    if list.is_empty() {
                        bail!("Ddys 首页没有影片，页面结构可能已变化");
                    }
                    let mut out = json!({"list":list});
                    if method == "home" {
                        let classes =
                            self.classes(&doc, params["filter"].as_bool().unwrap_or(false))?;
                        if classes.is_empty() {
                            bail!("Ddys 首页没有分类");
                        }
                        out["class"] = json!(classes);
                    }
                    Ok(out)
                }
                "category" => {
                    let tid = s(params, "tid");
                    if tid.is_empty()
                        || tid.len() > 256
                        || !tid.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'/')
                        })
                        || tid.split('/').any(str::is_empty)
                    {
                        bail!("Ddys 分类标识无效");
                    }
                    let filters = params["extend"]
                        .as_object()
                        .map(|object| {
                            object
                                .values()
                                .map(text)
                                .filter(|value| !value.trim().is_empty())
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    if filters.len() > 1 {
                        bail!("Ddys 分类仅支持一个子分类筛选");
                    }
                    let filter = filters.first().map(String::as_str).unwrap_or("");
                    if !filter.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'/')
                    }) || (!filter.is_empty() && filter.split('/').any(str::is_empty))
                    {
                        bail!("Ddys 子分类筛选无效");
                    }
                    let number = page(params)?;
                    let path = format!(
                        "category/{tid}/{}{}",
                        if filter.is_empty() {
                            String::new()
                        } else {
                            format!("{filter}/")
                        },
                        if number == 1 {
                            String::new()
                        } else {
                            format!("page/{number}/")
                        }
                    );
                    let html = self.fetch(self.address(&path)?, request).await?;
                    let doc = Self::document(&html)?;
                    Ok(
                        json!({"page":number,"pagecount":Self::page_count(&doc,number),"limit":24,"list":self.cards(&doc)?}),
                    )
                }
                "search" => self.search(params, request).await,
                "detail" => self.detail(params, request).await,
                "player" => self.player(params, request).await,
                _ => bail!("Ddys 不支持 {method} 能力"),
            }
        })
    }
}
