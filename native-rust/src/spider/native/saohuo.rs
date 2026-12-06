// Independently translated from the installed exact SaoHuo DEX, artifact SHA-256:
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use scraper::{ElementRef, Html, Selector};

const DISCOVERY: &str = "http://shapp.us/";
const UA: &str = "Mozilla/5.0 (Linux; Android 9; ALN-AL00 Build/PQ3B.190801.05281406; wv) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/91.0.4472.114 Safari/537.36";
const DESKTOP_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/117.0.0.0 Safari/537.36";
const MAX_ITEMS: usize = 20_000;
const MAX_LINES: usize = 128;
const MAX_FIELD: usize = 8192;
const TOKEN: &str = "saohuo:";

pub(super) fn configured_root(site: &Value) -> Result<String> {
    let ext = s(site, "ext");
    if ext.is_empty() {
        return Ok(DISCOVERY.to_owned());
    }
    let url = Url::parse(&ext).context("SaoHuo ext 根地址无效")?;
    validate_url(&url)?;
    Ok(url.to_string())
}
pub(super) struct SaoHuo {
    root: Mutex<Option<Url>>,
    fallback: Option<Url>,
    discovery: Url,
    cookie: Mutex<String>,
}
impl SaoHuo {
    pub fn new(site: &Value) -> Result<Self> {
        let explicit = s(&site["native"], "baseUrl");
        let root = if explicit.is_empty() {
            None
        } else {
            Some(base_url(site, "baseUrl", DISCOVERY)?)
        };
        let fallback = if s(site, "ext").is_empty() {
            None
        } else {
            Some(Url::parse(&configured_root(site)?)?)
        };
        let discovery = s(&site["native"], "discoveryBaseUrl");
        let discovery = Url::parse(if discovery.is_empty() {
            DISCOVERY
        } else {
            &discovery
        })
        .context("SaoHuo 发现地址无效")?;
        validate_url(&discovery)?;
        Ok(Self {
            root: Mutex::new(root),
            fallback,
            discovery,
            cookie: Mutex::new(String::new()),
        })
    }
    fn selector(css: &str) -> Selector {
        Selector::parse(css).expect("constant SaoHuo selector")
    }
    fn field(raw: &str) -> Result<String> {
        if raw.len() > MAX_FIELD || raw.chars().any(char::is_control) {
            bail!("SaoHuo 字段无效或超过大小预算");
        }
        Ok(raw.to_owned())
    }
    fn node_text(node: ElementRef<'_>) -> Result<String> {
        Self::field(
            &node
                .text()
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        )
    }
    fn text(doc: &Html, selector: &str) -> Result<String> {
        doc.select(&Self::selector(selector))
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
                .select(&Self::selector("#challenge-form, #cf-challenge-running"))
                .next()
                .is_some()
        {
            bail!("SaoHuo 返回人机验证页面");
        }
        Ok(doc)
    }
    fn headers() -> Value {
        json!({"User-Agent":UA,"accept-language":"zh-CN,zh;q=0.9,en-US;q=0.8,en;q=0.7"})
    }
    fn checked_reference(raw: &str) -> Result<()> {
        Self::field(raw)?;
        if raw.is_empty() || raw.starts_with("//") || raw.contains('\\') {
            bail!("SaoHuo 页面地址无效");
        }
        let path = raw.split(['?', '#']).next().unwrap_or_default();
        for part in path.split('/') {
            let encoded = format!("v={part}");
            let decoded = url::form_urlencoded::parse(encoded.as_bytes())
                .next()
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default();
            if matches!(decoded.as_str(), "." | "..") || decoded.contains(['/', '\\']) {
                bail!("SaoHuo 页面路径越界");
            }
        }
        Ok(())
    }
    fn address(root: &Url, raw: &str) -> Result<Url> {
        Self::checked_reference(raw)?;
        let url = if raw.starts_with("http://") || raw.starts_with("https://") {
            Url::parse(raw).context("SaoHuo 页面地址无效")?
        } else {
            root.join(raw.trim_start_matches('/'))
                .context("SaoHuo 页面路径无效")?
        };
        validate_url(&url)?;
        if url.origin() != root.origin() || !url.path().starts_with(root.path()) {
            bail!("SaoHuo 页面不能越过源站点");
        }
        Ok(url)
    }
    async fn isolated_text(
        address: Url,
        headers: &Value,
        request: &mut Request<'_>,
    ) -> Result<String> {
        let original_headers = std::mem::replace(&mut request.headers, json!({}));
        let original_origin = std::mem::replace(&mut request.header_origin, address.origin());
        let result = request.text(address, headers).await;
        request.headers = original_headers;
        request.header_origin = original_origin;
        result
    }
    async fn root(&self, request: &mut Request<'_>) -> Result<Url> {
        let mut root = self.root.lock().await;
        if let Some(root) = root.as_ref() {
            return Ok(root.clone());
        }
        let headers = json!({"User-Agent":DESKTOP_UA});
        let html = Self::isolated_text(self.discovery.clone(), &headers, request).await?;
        let doc = Self::document(&html)?;
        let discovered = doc
            .select(&Self::selector(".content-top a"))
            .next()
            .and_then(|node| node.value().attr("href"))
            .filter(|raw| !raw.is_empty());
        let mut selected = if let Some(raw) = discovered {
            Self::field(raw)?;
            self.discovery
                .join(raw)
                .context("SaoHuo 发现结果不是有效地址")?
        } else {
            self.fallback
                .clone()
                .context("SaoHuo 发现页没有入口且未配置 ext")?
        };
        validate_url(&selected)?;
        if !selected.path().ends_with('/') {
            selected.set_path(&format!("{}/", selected.path()));
        }
        if selected.query().is_some() {
            bail!("SaoHuo 发现的根地址不能包含查询参数");
        }
        *root = Some(selected.clone());
        Ok(selected)
    }
    async fn fetch(
        &self,
        root: &Url,
        address: Url,
        capture: bool,
        request: &mut Request<'_>,
    ) -> Result<String> {
        let mut headers = Self::headers();
        let cookie = self.cookie.lock().await.clone();
        if !cookie.is_empty() {
            headers["Cookie"] = json!(cookie);
        }
        // Source-discovered origins may use their own cookies, but cannot inherit
        // subscription credentials authorized for a different configured origin.
        let original_headers = std::mem::take(&mut request.headers);
        let original_origin = std::mem::replace(&mut request.header_origin, root.origin());
        request.headers = if original_origin == root.origin() {
            original_headers.clone()
        } else {
            json!({})
        };
        let html = request.text(address, &headers).await;
        request.headers = original_headers;
        request.header_origin = original_origin;
        let html = html?;
        if capture {
            let cookie = request
                .response_cookies
                .first()
                .cloned()
                .unwrap_or_default();
            if cookie.len() > 4096 {
                bail!("SaoHuo Cookie 超过大小预算");
            }
            if !cookie.is_empty() {
                *self.cookie.lock().await = cookie;
            }
        }
        Ok(html)
    }
    fn image(root: &Url, raw: &str) -> Result<String> {
        if raw.is_empty() {
            return Ok(String::new());
        }
        Self::field(raw)?;
        let url = if raw.starts_with("//") {
            Url::parse(&format!("{}:{raw}", root.scheme()))?
        } else {
            root.join(raw.trim_start_matches('/'))
                .context("SaoHuo 图片地址无效")?
        };
        validate_url(&url)?;
        Ok(url.to_string())
    }
    fn cards(root: &Url, doc: &Html, limit: usize) -> Result<Vec<Value>> {
        let mut list = Vec::new();
        for (index, node) in doc.select(&Self::selector(".v_list .v_img")).enumerate() {
            if index >= MAX_ITEMS {
                bail!("SaoHuo 影片超过数量预算");
            }
            if index >= limit {
                continue;
            }
            let anchor = node
                .select(&Self::selector("a"))
                .next()
                .context("SaoHuo 影片缺少链接")?;
            let raw = anchor.value().attr("href").context("SaoHuo 影片缺少地址")?;
            let title = Self::field(
                anchor
                    .value()
                    .attr("title")
                    .filter(|title| !title.is_empty())
                    .context("SaoHuo 影片缺少标题")?,
            )?;
            let image = node
                .select(&Self::selector("img"))
                .next()
                .and_then(|node| node.value().attr("data-original"))
                .unwrap_or_default();
            let remarks = node
                .select(&Self::selector(".v_note"))
                .next()
                .map(Self::node_text)
                .transpose()?
                .unwrap_or_default();
            list.push(json!({"vod_id":Self::address(root,raw)?.to_string(),"vod_name":title,"vod_pic":Self::image(root,image)?,"vod_remarks":remarks}));
        }
        Ok(list)
    }
    fn filters() -> Value {
        let group = |rows: &[(&str, &str)]| json!([{"key":"cateId","name":"类型","value":rows.iter().map(|(n,v)|json!({"n":n,"v":v})).collect::<Vec<_>>()}]);
        let movie = group(&[
            ("全部", "1"),
            ("喜剧", "6"),
            ("爱情", "7"),
            ("恐怖", "8"),
            ("动作", "9"),
            ("科幻", "10"),
            ("战争", "11"),
            ("犯罪", "12"),
            ("动画", "13"),
            ("奇幻", "14"),
            ("剧情", "15"),
            ("冒险", "16"),
            ("悬疑", "17"),
            ("惊悚", "18"),
            ("其他", "20"),
        ]);
        let tv = group(&[
            ("全部", "2"),
            ("国产剧", "20"),
            ("TVB", "21"),
            ("韩剧", "22"),
            ("美剧", "23"),
            ("日剧", "24"),
            ("英剧", "25"),
            ("台剧", "26"),
            ("其他", "27"),
        ]);
        let anime = group(&[
            ("全部", "4"),
            ("搞笑", "38"),
            ("恋爱", "39"),
            ("热血", "40"),
            ("格斗", "41"),
            ("美少女", "42"),
            ("魔法", "43"),
            ("机战", "44"),
            ("校园", "45"),
            ("亲子", "46"),
            ("童话", "47"),
            ("冒险", "48"),
            ("真人", "49"),
            ("LOLI", "50"),
            ("其他", "51"),
        ]);
        // Keep the installed key 3 and alias the actual anime category ID 4.
        json!({"1":movie,"2":tv,"3":anime,"4":anime})
    }
    async fn home(&self, request: &mut Request<'_>) -> Result<Value> {
        let root = self.root(request).await?;
        let html = self.fetch(&root, root.clone(), true, request).await?;
        let doc = Self::document(&html)?;
        Ok(
            json!({"class":[{"type_id":"1","type_name":"电影"},{"type_id":"2","type_name":"电视剧"},{"type_id":"20","type_name":"国产剧"},{"type_id":"4","type_name":"动漫"}],"filters":Self::filters(),"list":Self::cards(&root,&doc,6)?}),
        )
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let tid = s(params, "tid");
        if tid.is_empty() || tid.len() > 20 || !tid.bytes().all(|b| b.is_ascii_digit()) {
            bail!("SaoHuo 分类ID无效");
        }
        let page = page(params)?;
        if !params["extend"].is_null() && !params["extend"].is_object() {
            bail!("SaoHuo 筛选需要对象");
        }
        let root = self.root(request).await?;
        let url = Self::address(&root, &format!("/list/{tid}-{page}.html"))?;
        let html = self.fetch(&root, url, false, request).await?;
        let doc = Self::document(&html)?;
        Ok(json!({"list":Self::cards(&root,&doc,MAX_ITEMS)?}))
    }
    async fn search(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        if page(params)? != 1 {
            bail!("SaoHuo 安装版搜索没有分页协议，仅支持第一页");
        }
        let key = s(params, "key");
        Self::field(&key)?;
        if key.trim().is_empty() {
            bail!("SaoHuo 搜索词不能为空");
        }
        let root = self.root(request).await?;
        let mut url = Self::address(&root, "/s----------.html")?;
        url.query_pairs_mut().append_pair("wd", &key);
        let html = self.fetch(&root, url, false, request).await?;
        let doc = Self::document(&html)?;
        Ok(json!({"list":Self::cards(&root,&doc,MAX_ITEMS)?}))
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        Self::checked_reference(&id)?;
        let root = self.root(request).await?;
        let address = Self::address(&root, &id)?;
        let html = self.fetch(&root, address.clone(), false, request).await?;
        let doc = Self::document(&html)?;
        let title = Self::text(&doc, "h1.v_title")?;
        if title.is_empty() {
            bail!("SaoHuo 详情缺少标题");
        }
        let labels = doc
            .select(&Self::selector(".play_from ul.from_list li"))
            .map(Self::node_text)
            .collect::<Result<Vec<_>>>()?;
        let groups = doc
            .select(&Self::selector("#play_link li"))
            .collect::<Vec<_>>();
        if groups.is_empty() || groups.len() != labels.len() || groups.len() > MAX_LINES {
            bail!("SaoHuo 详情播放线路无效或超过预算");
        }
        let mut count = 0;
        let mut lines = Vec::new();
        for group in groups {
            let mut episodes = Vec::new();
            for link in group.select(&Self::selector("a")) {
                count += 1;
                if count > MAX_ITEMS {
                    bail!("SaoHuo 剧集超过数量预算");
                }
                let name = Self::node_text(link)?;
                if name.is_empty() {
                    bail!("SaoHuo 剧集没有名称");
                }
                let href = link.value().attr("href").context("SaoHuo 剧集缺少地址")?;
                let url = Self::address(&root, href)?;
                episodes.push(format!(
                    "{}${TOKEN}{}",
                    name.replace('#', "＃").replace('$', "＄"),
                    URL_SAFE_NO_PAD.encode(url.as_str())
                ));
            }
            if episodes.is_empty() {
                bail!("SaoHuo 详情播放线路没有剧集");
            }
            lines.push(episodes.join("#"));
        }
        let info = Self::text(&doc, ".v_info_box p")?;
        let info = regex::Regex::new(" / 导演:| / 主演:")?
            .split(&info)
            .collect::<Vec<_>>();
        let content = Self::text(&doc, "p.p_txt")?;
        let labels = labels
            .iter()
            .map(|label| label.replace('#', "＃").replace('$', "＄"))
            .collect::<Vec<_>>();
        Ok(
            json!({"list":[{"vod_id":address.to_string(),"vod_name":title,"type_name":info.first().copied().unwrap_or_default(),"vod_director":info.get(1).copied().unwrap_or_default(),"vod_actor":info.get(2).copied().unwrap_or_default(),"vod_content":format!("肥・猫❤提醒您:请勿相信视频广告》》简介：{content}"),"vod_play_from":labels.join("$$$"),"vod_play_url":lines.join("$$$")}]}),
        )
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = s(params, "id");
        if id.is_empty() || id.len() > 64 * 1024 {
            bail!("SaoHuo 播放标识无效或过长");
        }
        let raw = if let Some(encoded) = id.strip_prefix(TOKEN) {
            String::from_utf8(
                URL_SAFE_NO_PAD
                    .decode(encoded)
                    .context("SaoHuo 播放标识不是Base64")?,
            )
            .context("SaoHuo 播放标识不是UTF-8")?
        } else {
            id
        };
        Self::checked_reference(&raw)?;
        let root = self.root(request).await?;
        let page = Self::address(&root, &raw)?;
        let html = self.fetch(&root, page.clone(), false, request).await?;
        let target = {
            let doc = Self::document(&html)?;
            let raw = doc
                .select(&Self::selector("iframe"))
                .next()
                .and_then(|node| node.value().attr("src"))
                .filter(|raw| !raw.is_empty())
                .context("SaoHuo 播放页没有iframe地址")?;
            Self::field(raw)?;
            let target = page.join(raw).context("SaoHuo iframe地址无效")?;
            validate_url(&target)?;
            crate::media::validate_page_destination(root.as_str(), target.as_str())?;
            target
        };
        let mut headers = Self::headers();
        if target.origin() == root.origin() {
            let cookie = self.cookie.lock().await.clone();
            if !cookie.is_empty() {
                headers["Cookie"] = json!(cookie);
            }
        }
        Ok(json!({"parse":1,"url":target.to_string(),"header":headers}))
    }
}
impl SourceAdapter for SaoHuo {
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
                "player" => self.player(params, request).await,
                _ => bail!("SaoHuo 不支持该方法"),
            }
        })
    }
}
