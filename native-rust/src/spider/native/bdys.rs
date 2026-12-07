// Independently translated from exact Bdys in public XYQ.jar SHA-256:
// ace8cb39979597eaa8121b540994a31d9b78ebe965613d13dad6a3da07003137.
use super::*;
use aes::cipher::{BlockEncrypt, KeyInit};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use flate2::read::GzDecoder;
use scraper::{ElementRef, Html, Selector};
use std::{
    io::Read,
    time::{SystemTime, UNIX_EPOCH},
};

const UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/91.0.4472.114 Safari/537.36";
const SEARCH_UA: &str = "Mozilla/5.0 (Linux; Android 13; V2049A Build/TP1A.220624.014; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/101.0.4951.74 Mobile Safari/537.36";
const LANGUAGE: &str = "zh-CN,zh;q=0.8,zh-TW;q=0.7,zh-HK;q=0.5,en-US;q=0.3,en;q=0.2";
const TOKEN: &str = "bdys:";
const MAX_FIELD: usize = 8192;
const MAX_ITEMS: usize = 20_000;
const MAX_MANIFEST: usize = 1024 * 1024;
const SEGMENT_ROOT: &str = "https://vod.bdys.me/";
const FILTERS: &str = r#"{"0":[{"key":"s","name":"类型","value":[{"n":"全部","v":"all"},{"n":"动作","v":"dongzuo"},{"n":"爱情","v":"aiqing"},{"n":"喜剧","v":"xiju"},{"n":"科幻","v":"kehuan"},{"n":"恐怖","v":"kongbu"},{"n":"战争","v":"zhanzheng"},{"n":"武侠","v":"wuxia"},{"n":"魔幻","v":"mohuan"},{"n":"剧情","v":"juqing"},{"n":"动画","v":"donghua"},{"n":"惊悚","v":"jingsong"},{"n":"3D","v":"3D"},{"n":"灾难","v":"zainan"},{"n":"悬疑","v":"xuanyi"},{"n":"警匪","v":"jingfei"},{"n":"文艺","v":"wenyi"},{"n":"青春","v":"qingchun"},{"n":"冒险","v":"maoxian"},{"n":"犯罪","v":"fanzui"},{"n":"纪录","v":"jilu"},{"n":"古装","v":"guzhuang"},{"n":"奇幻","v":"qihuan"},{"n":"国语","v":"guoyu"},{"n":"综艺","v":"zongyi"},{"n":"历史","v":"lishi"},{"n":"运动","v":"yundong"},{"n":"原创压制","v":"yuanchuang"},{"n":"美剧","v":"meiju"},{"n":"韩剧","v":"hanju"},{"n":"国产电视剧","v":"guoju"},{"n":"日剧","v":"riju"},{"n":"英剧","v":"yingju"},{"n":"德剧","v":"deju"},{"n":"俄剧","v":"eju"},{"n":"巴剧","v":"baju"},{"n":"加剧","v":"jiaju"},{"n":"西剧","v":"anish"},{"n":"意大利剧","v":"yidaliju"},{"n":"泰剧","v":"taiju"},{"n":"港台剧","v":"gangtaiju"},{"n":"法剧","v":"faju"},{"n":"澳剧","v":"aoju"}]},{"key":"area","name":"地区","value":[{"n":"不限","v":""},{"n":"中国大陆","v":"中国大陆"},{"n":"中国香港","v":"中国香港"},{"n":"中国台湾","v":"中国台湾"},{"n":"美国","v":"美国"},{"n":"英国","v":"英国"},{"n":"日本","v":"日本"},{"n":"韩国","v":"韩国"},{"n":"法国","v":"法国"},{"n":"印度","v":"印度"},{"n":"德国","v":"德国"},{"n":"西班牙","v":"西班牙"},{"n":"意大利","v":"意大利"},{"n":"澳大利亚","v":"澳大利亚"},{"n":"比利时","v":"比利时"},{"n":"瑞典","v":"瑞典"},{"n":"荷兰","v":"荷兰"},{"n":"丹麦","v":"丹麦"},{"n":"加拿大","v":"加拿大"},{"n":"俄罗斯","v":"俄罗斯"}]},{"key":"year","name":"年份","value":[{"n":"全部","v":""},{"n":"2023","v":"2023"},{"n":"2022","v":"2022"},{"n":"2021","v":"2021"},{"n":"2020","v":"2020"},{"n":"2019","v":"2019"},{"n":"2018","v":"2018"},{"n":"2017","v":"2017"},{"n":"2016","v":"2016"},{"n":"2015","v":"2015"},{"n":"2014","v":"2014"},{"n":"2013","v":"2013"},{"n":"2012","v":"2012"},{"n":"2011","v":"2011"},{"n":"2010","v":"2010"},{"n":"2009","v":"2009"},{"n":"2008","v":"2008"},{"n":"2007","v":"2007"},{"n":"2006","v":"2006"},{"n":"2005","v":"2005"},{"n":"2004","v":"2004"},{"n":"2003","v":"2003"},{"n":"2002","v":"2002"},{"n":"2001","v":"2001"},{"n":"2000","v":"2000"}]},{"key":"order","name":"排序","value":[{"n":"更新时间","v":"0"},{"n":"豆瓣评分","v":"1"}]}],"1":[{"key":"s","name":"类型","value":[{"n":"全部","v":"all"},{"n":"动作","v":"dongzuo"},{"n":"爱情","v":"aiqing"},{"n":"喜剧","v":"xiju"},{"n":"科幻","v":"kehuan"},{"n":"恐怖","v":"kongbu"},{"n":"战争","v":"zhanzheng"},{"n":"武侠","v":"wuxia"},{"n":"魔幻","v":"mohuan"},{"n":"剧情","v":"juqing"},{"n":"动画","v":"donghua"},{"n":"惊悚","v":"jingsong"},{"n":"3D","v":"3D"},{"n":"灾难","v":"zainan"},{"n":"悬疑","v":"xuanyi"},{"n":"警匪","v":"jingfei"},{"n":"文艺","v":"wenyi"},{"n":"青春","v":"qingchun"},{"n":"冒险","v":"maoxian"},{"n":"犯罪","v":"fanzui"},{"n":"纪录","v":"jilu"},{"n":"古装","v":"guzhuang"},{"n":"奇幻","v":"qihuan"},{"n":"国语","v":"guoyu"},{"n":"综艺","v":"zongyi"},{"n":"历史","v":"lishi"},{"n":"运动","v":"yundong"},{"n":"原创压制","v":"yuanchuang"},{"n":"美剧","v":"meiju"},{"n":"韩剧","v":"hanju"},{"n":"国产电视剧","v":"guoju"},{"n":"日剧","v":"riju"},{"n":"英剧","v":"yingju"},{"n":"德剧","v":"deju"},{"n":"俄剧","v":"eju"},{"n":"巴剧","v":"baju"},{"n":"加剧","v":"jiaju"},{"n":"西剧","v":"anish"},{"n":"意大利剧","v":"yidaliju"},{"n":"泰剧","v":"taiju"},{"n":"港台剧","v":"gangtaiju"},{"n":"法剧","v":"faju"},{"n":"澳剧","v":"aoju"}]},{"key":"area","name":"地区","value":[{"n":"不限","v":""},{"n":"中国大陆","v":"中国大陆"},{"n":"中国香港","v":"中国香港"},{"n":"中国台湾","v":"中国台湾"},{"n":"美国","v":"美国"},{"n":"英国","v":"英国"},{"n":"日本","v":"日本"},{"n":"韩国","v":"韩国"},{"n":"法国","v":"法国"},{"n":"印度","v":"印度"},{"n":"德国","v":"德国"},{"n":"西班牙","v":"西班牙"},{"n":"意大利","v":"意大利"},{"n":"澳大利亚","v":"澳大利亚"},{"n":"比利时","v":"比利时"},{"n":"瑞典","v":"瑞典"},{"n":"荷兰","v":"荷兰"},{"n":"丹麦","v":"丹麦"},{"n":"加拿大","v":"加拿大"},{"n":"俄罗斯","v":"俄罗斯"}]},{"key":"year","name":"年份","value":[{"n":"全部","v":""},{"n":"2023","v":"2023"},{"n":"2022","v":"2022"},{"n":"2021","v":"2021"},{"n":"2020","v":"2020"},{"n":"2019","v":"2019"},{"n":"2018","v":"2018"},{"n":"2017","v":"2017"},{"n":"2016","v":"2016"},{"n":"2015","v":"2015"},{"n":"2014","v":"2014"},{"n":"2013","v":"2013"},{"n":"2012","v":"2012"},{"n":"2011","v":"2011"},{"n":"2010","v":"2010"},{"n":"2009","v":"2009"},{"n":"2008","v":"2008"},{"n":"2007","v":"2007"},{"n":"2006","v":"2006"},{"n":"2005","v":"2005"},{"n":"2004","v":"2004"},{"n":"2003","v":"2003"},{"n":"2002","v":"2002"},{"n":"2001","v":"2001"},{"n":"2000","v":"2000"}]},{"key":"order","name":"排序","value":[{"n":"更新时间","v":"0"},{"n":"豆瓣评分","v":"1"}]}],"a":[{"key":"s","name":"类型","value":[{"n":"全部","v":"all"},{"n":"动作","v":"dongzuo"},{"n":"爱情","v":"aiqing"},{"n":"喜剧","v":"xiju"},{"n":"科幻","v":"kehuan"},{"n":"恐怖","v":"kongbu"},{"n":"战争","v":"zhanzheng"},{"n":"武侠","v":"wuxia"},{"n":"魔幻","v":"mohuan"},{"n":"剧情","v":"juqing"},{"n":"动画","v":"donghua"},{"n":"惊悚","v":"jingsong"},{"n":"3D","v":"3D"},{"n":"灾难","v":"zainan"},{"n":"悬疑","v":"xuanyi"},{"n":"警匪","v":"jingfei"},{"n":"文艺","v":"wenyi"},{"n":"青春","v":"qingchun"},{"n":"冒险","v":"maoxian"},{"n":"犯罪","v":"fanzui"},{"n":"纪录","v":"jilu"},{"n":"古装","v":"guzhuang"},{"n":"奇幻","v":"qihuan"},{"n":"国语","v":"guoyu"},{"n":"综艺","v":"zongyi"},{"n":"历史","v":"lishi"},{"n":"运动","v":"yundong"},{"n":"原创压制","v":"yuanchuang"},{"n":"美剧","v":"meiju"},{"n":"韩剧","v":"hanju"},{"n":"国产电视剧","v":"guoju"},{"n":"日剧","v":"riju"},{"n":"英剧","v":"yingju"},{"n":"德剧","v":"deju"},{"n":"俄剧","v":"eju"},{"n":"巴剧","v":"baju"},{"n":"加剧","v":"jiaju"},{"n":"西剧","v":"anish"},{"n":"意大利剧","v":"yidaliju"},{"n":"泰剧","v":"taiju"},{"n":"港台剧","v":"gangtaiju"},{"n":"法剧","v":"faju"},{"n":"澳剧","v":"aoju"}]},{"key":"area","name":"地区","value":[{"n":"不限","v":""},{"n":"中国大陆","v":"中国大陆"},{"n":"中国香港","v":"中国香港"},{"n":"中国台湾","v":"中国台湾"},{"n":"美国","v":"美国"},{"n":"英国","v":"英国"},{"n":"日本","v":"日本"},{"n":"韩国","v":"韩国"},{"n":"法国","v":"法国"},{"n":"印度","v":"印度"},{"n":"德国","v":"德国"},{"n":"西班牙","v":"西班牙"},{"n":"意大利","v":"意大利"},{"n":"澳大利亚","v":"澳大利亚"},{"n":"比利时","v":"比利时"},{"n":"瑞典","v":"瑞典"},{"n":"荷兰","v":"荷兰"},{"n":"丹麦","v":"丹麦"},{"n":"加拿大","v":"加拿大"},{"n":"俄罗斯","v":"俄罗斯"}]},{"key":"year","name":"年份","value":[{"n":"全部","v":""},{"n":"2023","v":"2023"},{"n":"2022","v":"2022"},{"n":"2021","v":"2021"},{"n":"2020","v":"2020"},{"n":"2019","v":"2019"},{"n":"2018","v":"2018"},{"n":"2017","v":"2017"},{"n":"2016","v":"2016"},{"n":"2015","v":"2015"},{"n":"2014","v":"2014"},{"n":"2013","v":"2013"},{"n":"2012","v":"2012"},{"n":"2011","v":"2011"},{"n":"2010","v":"2010"},{"n":"2009","v":"2009"},{"n":"2008","v":"2008"},{"n":"2007","v":"2007"},{"n":"2006","v":"2006"},{"n":"2005","v":"2005"},{"n":"2004","v":"2004"},{"n":"2003","v":"2003"},{"n":"2002","v":"2002"},{"n":"2001","v":"2001"},{"n":"2000","v":"2000"}]},{"key":"order","name":"排序","value":[{"n":"更新时间","v":"0"},{"n":"豆瓣评分","v":"1"}]}]}"#;

pub(super) fn configured_root(site: &Value) -> Result<String> {
    let override_root = &site["native"]["baseUrl"];
    let ext = &site["ext"];
    let raw = if !override_root.is_null() {
        override_root
            .as_str()
            .context("Bdys baseUrl 必须为字符串")?
    } else {
        ext.as_str()
            .context("Bdys 需要 ext 根地址字符串或 native.baseUrl")?
    };
    if raw.is_empty()
        || raw.len() > MAX_FIELD
        || raw.trim() != raw
        || raw.chars().any(char::is_control)
    {
        bail!("Bdys 未配置有效根地址");
    }
    Ok(base_url(&json!({}), "baseUrl", raw)?.to_string())
}

pub(super) struct Bdys {
    root: Url,
    search_root: Url,
    cookie: Mutex<String>,
    referer: Mutex<String>,
}
impl Bdys {
    pub fn new(site: &Value) -> Result<Self> {
        let root = Url::parse(&configured_root(site)?)?;
        let search_root = base_url(site, "searchBaseUrl", "https://cn.bing.com/")?;
        Ok(Self {
            root,
            search_root,
            cookie: Mutex::new(String::new()),
            referer: Mutex::new(String::new()),
        })
    }
    fn selector(css: &str) -> Selector {
        Selector::parse(css).expect("constant Bdys selector")
    }
    fn field(raw: &str) -> Result<String> {
        if raw.len() > MAX_FIELD || raw.chars().any(char::is_control) {
            bail!("Bdys 字段无效或超过大小预算");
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
    fn text(node: ElementRef<'_>, css: &str) -> Result<String> {
        node.select(&Self::selector(css))
            .next()
            .map(Self::node_text)
            .transpose()
            .map(Option::unwrap_or_default)
    }
    fn document(html: &str) -> Result<Html> {
        let doc = Html::parse_document(html);
        let title = doc
            .select(&Self::selector("title"))
            .next()
            .map(Self::node_text)
            .transpose()?
            .unwrap_or_default()
            .to_ascii_lowercase();
        if title.contains("just a moment")
            || title.contains("access denied")
            || title.contains("验证")
            || doc
                .select(&Self::selector(
                    "#challenge-form, #cf-challenge-running, .geetest_panel",
                ))
                .next()
                .is_some()
        {
            bail!("Bdys 返回访问拦截或人机验证页面");
        }
        Ok(doc)
    }
    fn endpoint(&self, path: &str) -> Result<Url> {
        self.root
            .join(path.trim_start_matches('/'))
            .context("Bdys 接口地址无效")
    }
    fn address(&self, raw: &str) -> Result<Url> {
        Self::field(raw)?;
        if raw.is_empty() || raw.trim() != raw || raw.contains('\\') {
            bail!("Bdys 详情或剧集地址无效");
        }
        let mut url = self.root.join(raw).context("Bdys 详情或剧集地址无效")?;
        validate_url(&url)?;
        if url.origin() != self.root.origin() {
            bail!("Bdys 详情或剧集地址必须同源");
        }
        // Validate the whole input before removing the source's path-session suffix.
        // Ordinary matrix parameters and semicolons in signed queries are identities.
        if let Some((path, session)) = url.path().rsplit_once(";JSESSIONID=")
            && !session.is_empty()
            && !session.contains(['/', ';'])
        {
            let path = path.to_owned();
            url.set_path(&path);
            validate_url(&url)?;
        }
        Ok(url)
    }
    fn media(raw: &str) -> Result<Url> {
        Self::field(raw)?;
        if raw.is_empty() || raw.trim() != raw || raw.contains('\\') {
            bail!("Bdys 媒体地址无效");
        }
        let url = Url::parse(raw).context("Bdys 媒体必须为绝对 HTTP/HTTPS 地址")?;
        validate_url(&url)?;
        Ok(url)
    }
    fn id(url: &Url) -> String {
        match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_owned(),
        }
    }
    fn argument(params: &Value, key: &str, max: usize) -> Result<String> {
        let raw = params[key]
            .as_str()
            .with_context(|| format!("Bdys {key} 必须为字符串"))?;
        if raw.is_empty() || raw.len() > max || raw.chars().any(char::is_control) {
            bail!("Bdys {key} 为空、过长或包含控制字符");
        }
        Ok(raw.to_owned())
    }
    fn page(params: &Value) -> Result<usize> {
        let raw = match params.get("pg").or_else(|| params.get("page")) {
            None => "1".to_owned(),
            Some(Value::String(raw)) => raw.clone(),
            Some(Value::Number(raw)) => raw.to_string(),
            _ => bail!("Bdys 分页必须为正整数"),
        };
        if raw.is_empty() || raw.len() > 6 || !raw.bytes().all(|b| b.is_ascii_digit()) {
            bail!("Bdys 分页必须为正整数");
        }
        let value: usize = raw.parse().context("Bdys 分页无效")?;
        anyhow::ensure!((1..=100_000).contains(&value), "Bdys 分页超过预算");
        Ok(value)
    }
    async fn headers(&self, referer: &str) -> Value {
        let mut headers = json!({"User-Agent":UA,"Accept-Language":LANGUAGE});
        if referer == "bing" {
            headers["Authority"] = json!(self.root.host_str().unwrap_or_default());
        }
        if !referer.is_empty() {
            if referer == "origin" {
                headers["Origin"] = json!(self.root.as_str().trim_end_matches('/'));
            }
            headers["Referer"] = json!(referer);
        }
        let cookie = self.cookie.lock().await.clone();
        if !cookie.is_empty() {
            headers["Cookie"] = json!(cookie);
        }
        headers
    }
    fn media_headers(&self, target: &Url) -> Value {
        json!({"User-Agent":UA,"Authority":target.host_str().unwrap_or_default(),"Origin":self.root.host_str().unwrap_or_default(),"Accept-Language":LANGUAGE})
    }
    async fn fetch(&self, address: Url, request: &mut Request<'_>) -> Result<String> {
        let referer = self.referer.lock().await.clone();
        let result = request.text(address, &self.headers(&referer).await).await?;
        if !request.response_cookies.is_empty() {
            let mut cookie = self.cookie.lock().await;
            let mut pairs: Vec<String> = cookie
                .split("; ")
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .collect();
            for incoming in &request.response_cookies {
                let name = incoming.split('=').next().unwrap_or_default();
                if name.is_empty() || name.chars().any(|c| c.is_control() || c.is_whitespace()) {
                    continue;
                }
                pairs.retain(|old| old.split('=').next() != Some(name));
                pairs.push(incoming.clone());
            }
            anyhow::ensure!(pairs.len() <= 32, "Bdys Cookie 数量超过预算");
            *cookie = pairs.join("; ");
        }
        Ok(result)
    }
    fn pic(&self, raw: &str) -> Result<String> {
        if raw.is_empty() {
            return Ok(String::new());
        }
        Self::field(raw)?;
        let url = self.root.join(raw).context("Bdys 封面地址无效")?;
        validate_url(&url)?;
        Ok(url.to_string())
    }
    fn cards(&self, doc: &Html, home: bool) -> Result<Vec<Value>> {
        let selector = if home { "div.row.row-cards" } else { "html" };
        let scope = doc
            .select(&Self::selector(selector))
            .next()
            .context("Bdys 列表页面结构无效")?;
        let mut cards = Vec::new();
        for node in scope.select(&Self::selector(if home {
            "div.col-4.rows-md-7"
        } else {
            "div.col-lg-8"
        })) {
            anyhow::ensure!(cards.len() < MAX_ITEMS, "Bdys 影片数量超过预算");
            let name = Self::text(node, if home { "h3.card-title" } else { "h3.mb-0" })?;
            anyhow::ensure!(!name.is_empty(), "Bdys 影片缺少标题");
            let href = node
                .select(&Self::selector(if home {
                    "a.d-block.cover"
                } else {
                    "a.d-block"
                }))
                .next()
                .and_then(|n| n.value().attr("href"))
                .context("Bdys 影片缺少详情地址")?;
            let id = self.address(href)?;
            let pic = node
                .select(&Self::selector("img.w-100"))
                .next()
                .and_then(|n| n.value().attr(if home { "data-src" } else { "src" }))
                .unwrap_or_default();
            cards.push(json!({"vod_id":Self::id(&id),"vod_name":name,"vod_pic":self.pic(pic)?,"vod_remarks":Self::text(node,if home {"p.text-muted"} else {"p.mb-0"})?}));
        }
        Ok(cards)
    }
    async fn home(&self, request: &mut Request<'_>) -> Result<Value> {
        self.cookie.lock().await.clear();
        self.fetch(self.endpoint("zzzzz")?, request).await?;
        let html = self.fetch(self.root.clone(), request).await?;
        *self.referer.lock().await = self.root.to_string();
        let list = {
            let doc = Self::document(&html)?;
            self.cards(&doc, true)?
        };
        anyhow::ensure!(!list.is_empty(), "Bdys 首页没有影片，页面结构可能已变化");
        Ok(
            json!({"class":[{"type_id":"a","type_name":"全部"},{"type_id":"0","type_name":"电影"},{"type_id":"1","type_name":"电视剧"}],"filters":serde_json::from_str::<Value>(FILTERS)?,"list":list}),
        )
    }
    fn selection(extend: &Value, key: &str) -> Result<String> {
        match extend.get(key) {
            None | Some(Value::Null) => Ok(String::new()),
            Some(Value::String(value)) => Self::field(value),
            _ => bail!("Bdys 筛选值必须为字符串"),
        }
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let tid = Self::argument(params, "tid", 1)?;
        anyhow::ensure!(matches!(tid.as_str(), "a" | "0" | "1"), "Bdys 分类无效");
        let pg = Self::page(params)?;
        let extend = &params["extend"];
        anyhow::ensure!(
            extend.is_null() || extend.is_object(),
            "Bdys 筛选必须为对象"
        );
        let filters: Value = serde_json::from_str(FILTERS)?;
        let mut chosen = HashMap::new();
        for key in ["s", "area", "year", "order"] {
            let mut value = Self::selection(extend, key)?;
            if value.is_empty() && key == "s" {
                value = "all".into();
            }
            if value.is_empty() && key == "order" {
                value = "0".into();
            }
            let allowed = filters[&tid]
                .as_array()
                .and_then(|groups| groups.iter().find(|group| group["key"] == key))
                .and_then(|group| group["value"].as_array())
                .is_some_and(|rows| rows.iter().any(|row| row["v"] == value));
            anyhow::ensure!(allowed, "Bdys 筛选值不在源声明的范围内");
            chosen.insert(key, value);
        }
        let mut address = self.endpoint(&format!("s/{}/{pg}", chosen["s"]))?;
        let query = {
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            if tid != "a" {
                query.append_pair("type", &tid);
            }
            for key in ["area", "year"] {
                if !chosen[key].is_empty() {
                    query.append_pair(key, &chosen[key]);
                }
            }
            query.append_pair("order", &chosen["order"]);
            query.finish()
        };
        address.set_query(Some(&format!("&{query}")));
        let html = self.fetch(address.clone(), request).await?;
        *self.referer.lock().await = address.to_string();
        let list = {
            let doc = Self::document(&html)?;
            if html.contains("没有找到您想要的结果哦") {
                Vec::new()
            } else {
                let cards = self.cards(&doc, false)?;
                anyhow::ensure!(!cards.is_empty(), "Bdys 列表没有影片或明确空结果标记");
                cards
            }
        };
        Ok(
            json!({"page":pg,"pagecount":if list.len()==24 {pg+1} else {pg},"limit":list.len(),"total":i32::MAX,"list":list}),
        )
    }
    async fn search(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        anyhow::ensure!(Self::page(params)? == 1, "Bdys 已安装搜索协议没有分页能力");
        let key = Self::argument(params, "key", 2048)?;
        let mut address = self.search_root.join("search")?;
        address
            .query_pairs_mut()
            .append_pair(
                "q",
                &format!("{key} site:{}", self.root.host_str().unwrap_or_default()),
            )
            .append_pair("qs", "ds")
            .append_pair("form", "QBRE");
        let headers = json!({"User-Agent":SEARCH_UA,"Referer":"https://cn.bing.com/"});
        let original_headers = std::mem::replace(&mut request.headers, json!({}));
        let original_origin = std::mem::replace(&mut request.header_origin, address.origin());
        let response = request.text(address, &headers).await;
        request.headers = original_headers;
        request.header_origin = original_origin;
        let html = response?;
        let doc = Self::document(&html)?;
        let mut list = Vec::new();
        let mut rows = 0;
        for node in doc.select(&Self::selector("ol#b_results li.b_algo")) {
            rows += 1;
            anyhow::ensure!(rows <= MAX_ITEMS, "Bdys 搜索结果超过数量预算");
            let name = Self::text(node, "h2")?;
            let href = node
                .select(&Self::selector("a"))
                .next()
                .and_then(|n| n.value().attr("href"))
                .context("Bdys 搜索结果缺少地址")?;
            Self::field(href)?;
            let Ok(url) = Url::parse(href) else { continue };
            if url.origin() != self.root.origin()
                || validate_url(&url).is_err()
                || !name.contains(&key)
            {
                continue;
            }
            let lower = url.as_str().to_ascii_lowercase();
            if ["/s/", "play", "performer", "search", "jsessionid"]
                .iter()
                .any(|part| lower.contains(part))
            {
                continue;
            }
            list.push(
                json!({"vod_id":Self::id(&url),"vod_name":name,"vod_pic":"","vod_remarks":""}),
            );
        }
        if rows == 0
            && !html.contains("没有与此相关的结果")
            && !html.contains("b_no")
            && !html.contains("There are no results")
        {
            bail!("Bdys 搜索页面没有结果结构或明确空结果标记");
        }
        Ok(json!({"list":list}))
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let ids = params["ids"].as_array().context("Bdys 详情需要 ids 数组")?;
        anyhow::ensure!(ids.len() == 1, "Bdys 详情每次需要一个 ID");
        let id = ids[0].as_str().context("Bdys 详情 ID 必须为字符串")?;
        let address = self.address(id)?;
        let html = self.fetch(address.clone(), request).await?;
        *self.referer.lock().await = address.to_string();
        let doc = Self::document(&html)?;
        let root = doc.root_element();
        let title = Self::text(root, "h1.d-none.d-md-block")?;
        anyhow::ensure!(!title.is_empty(), "Bdys 详情缺少标题");
        let pic = root
            .select(&Self::selector("div.col-md-auto img"))
            .next()
            .and_then(|n| n.value().attr("src"))
            .unwrap_or_default();
        let mut out = json!({"vod_id":Self::id(&address),"vod_name":title,"vod_pic":self.pic(pic)?,"vod_content":Self::text(root,"div.card.collapse > div.card-body")?,"vod_year":Self::text(root,"span.badge.bg-purple-lt")?.trim_start_matches("更新时间：").split('-').next().unwrap_or_default(),"vod_play_from":"播放列表"});
        if let Some(info) = root.select(&Self::selector("div.col.mb-2")).next() {
            let mut count = 0;
            for p in info.select(&Self::selector("p")) {
                count += 1;
                anyhow::ensure!(count <= MAX_ITEMS, "Bdys 详情元数据超过预算");
                let label = Self::text(p, "strong")?;
                let value = Self::node_text(p)?;
                let links = p
                    .select(&Self::selector("a"))
                    .map(Self::node_text)
                    .collect::<Result<Vec<_>>>()?;
                if label.contains("类型") {
                    out["type_name"] = json!(links.join(","));
                } else if label.contains("地区") {
                    out["vod_area"] = json!(
                        value
                            .split_once('[')
                            .and_then(|(_, s)| s.split_once(']'))
                            .map(|(s, _)| s)
                            .unwrap_or_default()
                    );
                } else if label.contains("豆瓣") {
                    out["vod_remarks"] = json!(format!("豆瓣:{value}"));
                } else if label.contains("导演") {
                    out["vod_director"] = json!(links.first().cloned().unwrap_or_default());
                } else if label.contains("主演") {
                    out["vod_actor"] = json!(links.join(","));
                }
            }
        }
        let mut episodes = Vec::new();
        for a in root.select(&Self::selector("a.btn.btn-square")) {
            anyhow::ensure!(episodes.len() < MAX_ITEMS, "Bdys 剧集数量超过预算");
            let name = Self::node_text(a)?;
            anyhow::ensure!(!name.is_empty(), "Bdys 剧集缺少名称");
            let href = a.value().attr("href").context("Bdys 剧集缺少地址")?;
            let address = self.address(href)?;
            episodes.push(format!(
                "{}{}{}{}",
                name.replace('$', "＄").replace('#', "＃"),
                "$",
                TOKEN,
                URL_SAFE_NO_PAD.encode(address.as_str())
            ));
        }
        anyhow::ensure!(!episodes.is_empty(), "Bdys 详情没有剧集");
        out["vod_play_url"] = json!(episodes.join("#"));
        Ok(json!({"list":[out]}))
    }
    fn timestamp() -> Result<String> {
        Ok(SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("系统时间早于 Unix epoch")?
            .as_millis()
            .to_string())
    }
    fn sign(pid: &str, timestamp: &str) -> Result<String> {
        let message = format!("{pid}-{timestamp}");
        let digest = format!("{:x}", md5::compute(message.as_bytes()));
        let cipher =
            aes::Aes128::new_from_slice(&digest.as_bytes()[..16]).context("Bdys 签名密钥无效")?;
        let padding = 16 - message.len() % 16;
        let mut data = message.into_bytes();
        data.extend(std::iter::repeat_n(padding as u8, padding));
        for block in data.as_chunks_mut::<16>().0 {
            cipher.encrypt_block(block.into());
        }
        Ok(data.iter().map(|byte| format!("{byte:02X}")).collect())
    }
    fn pid(html: &str) -> Result<String> {
        let doc = Self::document(html)?;
        for script in doc.select(&Self::selector("script")) {
            let raw = script.text().collect::<String>();
            if let Some((_, tail)) = raw.split_once("var pid =") {
                let before_time = tail
                    .rsplit_once("var time")
                    .map(|(head, _)| head)
                    .context("Bdys 播放脚本缺少时间字段")?;
                let pid = before_time
                    .trim()
                    .strip_suffix(';')
                    .context("Bdys 播放标识缺少分号")?
                    .trim();
                anyhow::ensure!(
                    !pid.is_empty() && pid.len() <= 20 && pid.bytes().all(|b| b.is_ascii_digit()),
                    "Bdys 播放标识必须为有限数字"
                );
                return Ok(pid.to_owned());
            }
        }
        bail!("Bdys 播放页没有 pid 脚本")
    }
    async fn god(&self, pid: &str, special: bool, request: &mut Request<'_>) -> Result<String> {
        let t = Self::timestamp()?;
        let sg = Self::sign(pid, &t)?;
        let mut address = self.endpoint(&format!("god/{pid}"))?;
        if special {
            address.set_query(Some("type=1"));
        }
        let response = request
            .post_form(
                address,
                &self.headers("origin").await,
                &[
                    ("t".into(), t),
                    ("sg".into(), sg),
                    (
                        "verifyCode".into(),
                        if special { "888" } else { "666" }.into(),
                    ),
                ],
            )
            .await?;
        let raw = response["url"]
            .as_str()
            .context("Bdys 媒体接口没有 URL 字符串")?;
        Self::media(raw)?;
        Ok(raw.to_owned())
    }
    fn candidate(&self, raw: &str, replace_legacy_host: bool) -> Result<Url> {
        let mut address = Self::media(raw)?;
        if replace_legacy_host && address.host_str() == Some("www.bde4.cc") {
            address
                .set_host(self.root.host_str())
                .context("Bdys 旧媒体主机替换失败")?;
            address
                .set_port(self.root.port())
                .map_err(|_| anyhow::anyhow!("Bdys 旧媒体端口替换失败"))?;
        }
        Ok(address)
    }
    fn unpack_hls(bytes: &[u8]) -> Result<String> {
        let compressed = bytes
            .get(3354..)
            .filter(|bytes| !bytes.is_empty())
            .context("Bdys 封装清单短于前缀")?;
        let mut data = Vec::new();
        GzDecoder::new(compressed)
            .take((MAX_MANIFEST + 1) as u64)
            .read_to_end(&mut data)
            .context("Bdys 封装清单不是合法 GZIP")?;
        anyhow::ensure!(data.len() <= MAX_MANIFEST, "Bdys 解压清单超过 1MiB 上限");
        let raw = String::from_utf8(data).context("Bdys 清单不是 UTF-8")?;
        anyhow::ensure!(
            !raw.chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r')),
            "Bdys 清单包含控制字符"
        );
        let lines = raw.lines().collect::<Vec<_>>();
        anyhow::ensure!(
            lines.len() <= 2 * MAX_ITEMS + 32
                && lines.first() == Some(&"#EXTM3U")
                && lines.contains(&"#EXT-X-ENDLIST"),
            "Bdys 仅接受完整 VOD HLS 清单"
        );
        let base = Url::parse(SEGMENT_ROOT)?;
        let mut result = String::from("#EXTM3U\n");
        // ENDLIST makes this a finite VOD; the media contract requires its explicit marker.
        if !lines.contains(&"#EXT-X-PLAYLIST-TYPE:VOD") {
            result.push_str("#EXT-X-PLAYLIST-TYPE:VOD\n");
        }
        let mut segments = 0;
        for line in lines.iter().skip(1).copied() {
            anyhow::ensure!(
                line.len() <= MAX_FIELD && line.trim() == line,
                "Bdys 清单行无效或过长"
            );
            if line.is_empty() {
                continue;
            }
            if line.starts_with('#') {
                let allowed = [
                    "#EXTINF:",
                    "#EXT-X-TARGETDURATION:",
                    "#EXT-X-VERSION:",
                    "#EXT-X-MEDIA-SEQUENCE:",
                ];
                anyhow::ensure!(
                    allowed.iter().any(|prefix| line.starts_with(prefix))
                        || matches!(
                            line,
                            "#EXT-X-PLAYLIST-TYPE:VOD" | "#EXT-X-ENDLIST" | "#EXT-X-DISCONTINUITY"
                        ),
                    "Bdys 封装 HLS 含未支持的加密、变体或其他指令"
                );
                result.push_str(line);
            } else {
                segments += 1;
                anyhow::ensure!(
                    segments <= MAX_ITEMS
                        && line.contains(".ts")
                        && !line.starts_with("//")
                        && !line.contains('\\'),
                    "Bdys HLS 分片类型或数量无效"
                );
                let target = match Url::parse(line) {
                    Ok(target) => {
                        Self::media(target.as_str())?;
                        target
                    }
                    Err(_) => base
                        .join(line.trim_start_matches('/'))
                        .context("Bdys HLS 分片地址无效")?,
                };
                validate_url(&target)?;
                result.push_str(target.as_str());
            }
            result.push('\n');
            anyhow::ensure!(
                result.len() <= MAX_MANIFEST,
                "Bdys 规范化清单超过 1MiB 上限"
            );
        }
        anyhow::ensure!(segments > 0, "Bdys 清单没有分片");
        Ok(result)
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = Self::argument(params, "id", 64 * 1024)?;
        let raw = if let Some(encoded) = id.strip_prefix(TOKEN) {
            String::from_utf8(
                URL_SAFE_NO_PAD
                    .decode(encoded)
                    .context("Bdys 播放标识不是 Base64")?,
            )
            .context("Bdys 播放标识不是 UTF-8")?
        } else {
            id
        };
        let page = self.address(&raw)?;
        let html = self.fetch(page, request).await?;
        let pid = Self::pid(&html)?;
        let t = Self::timestamp()?;
        let mut address = self.endpoint("lines")?;
        address
            .query_pairs_mut()
            .append_pair("t", &t)
            .append_pair("sg", &Self::sign(&pid, &t)?)
            .append_pair("pid", &pid);
        let response = request.json(address, &self.headers("").await).await?;
        let data = response["data"]
            .as_object()
            .context("Bdys lines 没有 data 对象")?;
        if data.get("tos").is_some_and(|value| value == "1") {
            return Ok(
                json!({"parse":0,"playUrl":"","url":self.god(&pid,true,request).await?,"header":{}}),
            );
        }
        let mut candidates = Vec::new();
        for key in ["m3u8", "m3u8_2", "url3"] {
            let Some(value) = data.get(key).filter(|value| !value.is_null()) else {
                continue;
            };
            let value = value.as_str().context("Bdys 媒体候选必须为字符串")?;
            Self::field(value)?;
            if key == "url3" {
                for raw in value.split(',') {
                    anyhow::ensure!(candidates.len() < 128, "Bdys 媒体候选超过预算");
                    candidates.push(self.candidate(raw, true)?);
                }
            } else {
                candidates.push(self.candidate(value, key == "m3u8_2")?);
            }
        }
        if candidates.is_empty() {
            let raw = self.god(&pid, false, request).await?;
            let now = Self::timestamp()?;
            let raw = if raw.contains("rkey") {
                anyhow::ensure!(raw.contains("?rkey"), "Bdys rkey 地址结构无效");
                raw.replace("?rkey", &format!("{now}.mp4?ver=6010&rkey"))
            } else {
                format!(
                    "{}/{now}.mp4",
                    raw.replace("http:", "https:").trim_end_matches('/')
                )
            };
            Self::media(&raw)?;
            return Ok(json!({"parse":0,"playUrl":"","url":raw,"header":{}}));
        }
        // The DEX chooses randomly; a stable first candidate is reproducible and never adds a parser fallback.
        let candidate = candidates.remove(0);
        if candidate.as_str().contains("mp4") {
            return Ok(json!({"parse":0,"playUrl":"","url":candidate.to_string(),"header":{}}));
        }
        let headers = if candidate.origin() == self.root.origin() {
            self.headers("").await
        } else {
            json!({"User-Agent":UA,"Accept-Language":LANGUAGE})
        };
        let old = std::mem::replace(&mut request.headers, json!({}));
        let target = request.redirect_target(candidate, &headers).await;
        request.headers = old;
        let target = target?;
        let headers = self.media_headers(&target);
        let old_headers = std::mem::replace(&mut request.headers, json!({}));
        let old_origin = std::mem::replace(&mut request.header_origin, target.origin());
        let response = request.bytes(target, &headers).await;
        request.headers = old_headers;
        request.header_origin = old_origin;
        let (bytes, _) = response?;
        let playlist = Self::unpack_hls(&bytes)?;
        // Inline HLS grants only the media layer's public header allowlist; source cookies never leave this adapter.
        Ok(
            json!({"parse":0,"type":"m3u8","playUrl":"","hlsManifest":playlist,"header":{"User-Agent":UA}}),
        )
    }
}
impl SourceAdapter for Bdys {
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
                _ => bail!("Bdys 不支持该方法"),
            }
        })
    }
}
