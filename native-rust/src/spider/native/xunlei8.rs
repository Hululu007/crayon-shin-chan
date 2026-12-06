// Independently translated from exact com.github.catvod.spider.Xunlei8 in XYQ.jar.
// SHA-256: ace8cb39979597eaa8121b540994a31d9b78ebe965613d13dad6a3da07003137.
// The DEX lists download protocols; it contains no torrent/eD2k/Thunder decoder.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use scraper::{ElementRef, Html, Selector};

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/94.0.4606.54 Safari/537.36";
const MAX_RESPONSE: usize = 2 * 1024 * 1024;
const MAX_FIELD: usize = 8192;
const MAX_MEDIA: usize = 16 * 1024;
const MAX_ITEMS: usize = 2048;
const FILTERS: &str = r##"{"tv":[{"name":"类型","value":[{"v":"0","n":"全部"},{"v":"科 幻","n":"科幻"},{"v":"悬疑","n":"悬疑"},{"v":"情色","n":"情 色"},{"v":"恐怖","n":"恐怖"},{"v":"奇幻","n":"奇幻"},{"v":" 喜剧","n":"喜剧"},{"v":"战争","n":"战争"},{"v":"动作","n":" 动作"},{"v":"动画","n":"动画"},{"v":"冒险","n":"冒险"},{"v":"爱情","n":"爱情"},{"v":"武侠","n":"武侠"},{"v":"犯罪","n":"犯罪"},{"v":"惊悚","n":"惊悚"},{"v":"剧情","n":"剧情"},{"v":"纪录片","n":"纪录片"},{"v":"运动","n":"运动"},{"v":"历史","n":"历史"},{"v":"西部","n":"西部"},{"v":"家庭","n":"家庭"},{"v":"音乐","n":"音乐"},{"v":"同性","n":"同性"}],"key":"1"},{"name":"地区","value":[{"v":"0","n":"全部"},{"v":"美国","n":"美国"},{"v":"中国大陆","n":"中国大陆"},{"v":"韩国","n":"韩国"},{"v":"日本","n":"日本"},{"v":"英国","n":"英国"},{"v":"印度","n":"印度"},{"v":"法国","n":"法国"},{"v":"俄罗斯","n":"俄罗斯"},{"v":"加拿大","n":"加拿大"},{"v":"德国","n":"德 "},{"v":"泰国","n":"泰国"},{"v":"西班牙","n":"西班牙"},{"v":"澳大利亚","n":"澳大利亚"},{"v":"意大利","n":"意大利"},{"v":"比利时","n":"比利时"},{"v":"中国台湾","n":"中国台湾"},{"v":"中国香港","n":"中国香港"}],"key":"3"},{"name":"年份","value":[{"v":"0","n":"全部"},{"v":"2023","n":"2023"},{"v":"2022","n":"2022"},{"v":"2021","n":"2021"},{"v":"2020","n":"2020"},{"v":"2019","n":"2019"},{"v":"2018","n":"2018"},{"v":"2017","n":"2017"},{"v":"2016","n":"2016"},{"v":"2015","n":"2015"},{"v":"2014","n":"2014"},{"v":"2013","n":"2013"},{"v":"2012","n":"2012"},{"v":"2011","n":"2011"},{"v":"2010","n":"2010"},{"v":"2009","n":"2009"},{"v":"2008","n":"2008"},{"v":"更早","n":"更早"}],"key":"2"},{"name":"排序","value":[{"v":"date","n":"默认"},{"v":"date","n":"最近更新"},{"v":"hot","n":"精彩热播"},{"v":"rating","n":"高分好评"}],"key":"4"}],"list":[{"name":"类 型","value":[{"v":"0","n":"全部"},{"v":"科幻","n":"科幻"},{"v":"悬疑","n":"悬疑"},{"v":"情色","n":"情色"},{"v":"恐怖","n":"恐怖"},{"v":"奇幻","n":"奇幻"},{"v":"喜剧","n":"喜剧"},{"v":"战争","n":"战争"},{"v":"动作","n":"动作"},{"v":"动画","n":"动画"},{"v":"冒险","n":"冒险"},{"v":"爱情","n":"爱情"},{"v":"武侠","n":"武侠"},{"v":"犯罪","n":"犯罪"},{"v":"惊悚","n":"惊悚"},{"v":"剧情","n":"剧情"},{"v":"纪录片","n":"纪录片"},{"v":"运动","n":"运动"},{"v":"历史","n":"历史"},{"v":"西部","n":"西部"},{"v":"家庭","n":"家庭"},{"v":"音乐","n":"音乐"},{"v":"同性","n":"同性"}],"key":"1"},{"name":"地区","value":[{"v":"0","n":"全部"},{"v":"美国","n":"美国"},{"v":"中国 大陆","n":"中国大陆"},{"v":"韩国","n":"韩国"},{"v":"日本","n":"日本"},{"v":"英国","n":"英国"},{"v":"印度","n":"印度"},{"v":"法国","n":"法国"},{"v":"俄罗斯","n":"俄罗斯"},{"v":"加拿大","n":"加拿大"},{"v":"德国","n":"德国"},{"v":"泰国","n":" 泰国"},{"v":"西班牙","n":"西班牙"},{"v":"澳大利亚","n":"澳大利亚"},{"v":"意大利","n":"意大利"},{"v":"比利时","n":"比利 "},{"v":"中国台湾","n":"中国台湾"},{"v":"中国香港","n":"中国 香港"}],"key":"3"},{"name":"年份","value":[{"v":"0","n":" 全部"},{"v":"2023","n":"2023"},{"v":"2022","n":"2022"},{"v":"2021","n":"2021"},{"v":"2020","n":"2020"},{"v":"2019","n":"2019"},{"v":"2018","n":"2018"},{"v":"2017","n":"2017"},{"v":"2016","n":"2016"},{"v":"2015","n":"2015"},{"v":"2014","n":"2014"},{"v":"2013","n":"2013"},{"v":"2012","n":"2012"},{"v":"2011","n":"2011"},{"v":"2010","n":"2010"},{"v":"2009","n":"2009"},{"v":"2008","n":"2008"},{"v":"更早","n":"更早"}],"key":"2"},{"name":"排序","value":[{"v":"date","n":"默认"},{"v":"date","n":"最近更新"},{"v":"hot","n":"精彩热播"},{"v":"rating","n":"高分好评"}],"key":"4"}]}"##;

pub(super) fn configured_root(site: &Value) -> Result<String> {
    let raw = if let Some(value) = site["native"].get("baseUrl") {
        value.as_str().context("Xunlei8 baseUrl 必须为字符串")?
    } else {
        site["ext"]
            .as_str()
            .context("Xunlei8 需要 ext 根地址或 native.baseUrl")?
    };
    address_field(raw, MAX_FIELD)?;
    // Exact init only stores a nonempty ext; there is no static default host.
    Ok(base_url(&json!({}), "baseUrl", raw)?.to_string())
}
fn field(raw: &str, max: usize) -> Result<&str> {
    anyhow::ensure!(
        raw.len() <= max && !raw.chars().any(char::is_control),
        "Xunlei8 字段超过预算或包含控制字符"
    );
    Ok(raw)
}
fn address_field(raw: &str, max: usize) -> Result<&str> {
    field(raw, max)?;
    anyhow::ensure!(
        !raw.is_empty() && raw.trim() == raw && !raw.contains('\\'),
        "Xunlei8 地址为空或格式无效"
    );
    Ok(raw)
}
fn decode_form(raw: &str) -> Result<String> {
    field(raw, MAX_MEDIA)?;
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                let pair = bytes
                    .get(index + 1..index + 3)
                    .context("Xunlei8 URL 百分号编码不完整")?;
                let digit = |value: u8| (value as char).to_digit(16).map(|value| value as u8);
                let high = digit(pair[0]).context("Xunlei8 URL 百分号编码无效")?;
                let low = digit(pair[1]).context("Xunlei8 URL 百分号编码无效")?;
                decoded.push(high * 16 + low);
                index += 3;
            }
            b'+' => {
                decoded.push(b' ');
                index += 1;
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    let decoded = String::from_utf8(decoded).context("Xunlei8 URL 解码不是 UTF-8")?;
    field(&decoded, MAX_MEDIA)?;
    Ok(decoded)
}
fn playback_address(raw: &str, depth: usize) -> Result<()> {
    address_field(raw, MAX_MEDIA)?;
    anyhow::ensure!(!raw.contains(['#', '$']), "Xunlei8 播放地址包含剧集分隔符");
    let scheme = raw
        .split_once(':')
        .map(|(scheme, _)| scheme)
        .context("Xunlei8 播放地址缺少协议")?;
    match scheme {
        "http" | "https" => {
            let url = Url::parse(raw).context("Xunlei8 HTTP 播放地址无效")?;
            validate_url(&url)?;
        }
        "magnet" => {
            anyhow::ensure!(raw.starts_with("magnet:?"), "Xunlei8 magnet 地址格式无效");
            let url = Url::parse(raw).context("Xunlei8 magnet 地址无效")?;
            anyhow::ensure!(
                url.query_pairs()
                    .any(|(key, value)| key == "xt" && !value.is_empty()),
                "Xunlei8 magnet 缺少资源标识"
            );
            decode_form(raw)?;
        }
        "ed2k" => {
            let file = raw
                .strip_prefix("ed2k://|file|")
                .context("Xunlei8 ed2k 不是文件资源")?;
            let parts = file.split('|').collect::<Vec<_>>();
            anyhow::ensure!(
                parts.len() >= 4
                    && parts.len() <= 32
                    && parts.last() == Some(&"/")
                    && !parts[0].is_empty()
                    && parts[1].parse::<u64>().is_ok()
                    && parts[2].len() == 32
                    && parts[2].bytes().all(|byte| byte.is_ascii_hexdigit()),
                "Xunlei8 ed2k 文件标识无效"
            );
            decode_form(raw)?;
        }
        "thunder" => {
            anyhow::ensure!(depth == 0, "Xunlei8 不允许嵌套下载协议");
            let payload = raw
                .strip_prefix("thunder://")
                .context("Xunlei8 thunder 地址格式无效")?;
            let bytes = STANDARD
                .decode(payload)
                .context("Xunlei8 thunder 不是有效 Base64")?;
            let decoded = std::str::from_utf8(&bytes).context("Xunlei8 thunder 不是 UTF-8")?;
            let inner = decoded
                .strip_prefix("AA")
                .and_then(|value| value.strip_suffix("ZZ"))
                .context("Xunlei8 thunder 缺少 AA/ZZ 封装")?;
            playback_address(inner, depth + 1)?;
        }
        "tvbox" => {
            let url = Url::parse(raw).context("Xunlei8 tvbox 标识无效")?;
            anyhow::ensure!(
                url.username().is_empty()
                    && url.password().is_none()
                    && url.fragment().is_none()
                    && (url.host_str().is_some() || !url.path().is_empty()),
                "Xunlei8 tvbox 标识包含凭据或为空"
            );
        }
        _ => bail!("Xunlei8 播放协议不安全或未在精确源中验证"),
    }
    Ok(())
}
fn page_value(params: &Value) -> Result<String> {
    let raw = match params.get("pg").or_else(|| params.get("page")) {
        None => "1".to_owned(),
        Some(Value::String(raw)) => raw.clone(),
        Some(Value::Number(raw)) => raw.to_string(),
        _ => bail!("Xunlei8 分页必须为正整数"),
    };
    anyhow::ensure!(
        !raw.is_empty() && raw.len() <= 6 && raw.bytes().all(|byte| byte.is_ascii_digit()),
        "Xunlei8 分页必须为正整数"
    );
    let value: usize = raw.parse().context("Xunlei8 分页无效")?;
    anyhow::ensure!((1..=100_000).contains(&value), "Xunlei8 分页超过预算");
    Ok(raw)
}
fn path_segment(raw: &str) -> String {
    let mut result = String::new();
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            result.push(byte as char);
        } else {
            result.push_str(&format!("%{byte:02X}"));
        }
    }
    result
}

pub(super) struct Xunlei8 {
    root: Url,
}
impl Xunlei8 {
    pub fn new(site: &Value) -> Result<Self> {
        Ok(Self {
            root: Url::parse(&configured_root(site)?)?,
        })
    }
    fn selector(css: &str) -> Selector {
        Selector::parse(css).expect("constant Xunlei8 selector")
    }
    fn node_text(node: ElementRef<'_>) -> Result<String> {
        let value = node
            .text()
            .collect::<Vec<_>>()
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        field(&value, MAX_FIELD)?;
        Ok(value)
    }
    fn text(node: ElementRef<'_>, css: &str) -> Result<String> {
        let value = node
            .select(&Self::selector(css))
            .map(Self::node_text)
            .collect::<Result<Vec<_>>>()?
            .join(" ");
        field(&value, MAX_FIELD)?;
        Ok(value)
    }
    fn attribute<'a>(node: ElementRef<'a>, css: &str, attribute: &str) -> &'a str {
        node.select(&Self::selector(css))
            .find_map(|node| node.value().attr(attribute))
            .unwrap_or_default()
    }
    fn address(&self, raw: &str) -> Result<Url> {
        address_field(raw, MAX_FIELD)?;
        let address = self.root.join(raw).context("Xunlei8 详情地址无效")?;
        validate_url(&address)?;
        anyhow::ensure!(
            address.origin() == self.root.origin() && address.path().starts_with(self.root.path()),
            "Xunlei8 详情地址必须在配置源同源路径内"
        );
        Ok(address)
    }
    fn picture(&self, raw: &str) -> Result<String> {
        field(raw, MAX_FIELD)?;
        if !raw.is_empty() {
            address_field(raw, MAX_FIELD)?;
            anyhow::ensure!(!raw.contains("@Headers="), "Xunlei8 图片不能注入额外请求头");
            validate_url(&self.root.join(raw).context("Xunlei8 图片地址无效")?)?;
        }
        Ok(format!("{raw}@Headers={}", json!({"User-Agent":UA})))
    }
    fn document(raw: &str) -> Result<Html> {
        let document = Html::parse_document(raw);
        let title = Self::text(document.root_element(), "title")?.to_ascii_lowercase();
        anyhow::ensure!(
            !title.contains("just a moment")
                && !title.contains("access denied")
                && document
                    .select(&Self::selector(
                        "#challenge-form, #cf-challenge-running, .geetest_panel"
                    ))
                    .next()
                    .is_none(),
            "Xunlei8 返回访问验证页面"
        );
        Ok(document)
    }
    async fn fetch(&self, url: Url, request: &mut Request<'_>) -> Result<Html> {
        let (bytes, _) = request
            .send_bytes(
                url,
                &json!({"User-Agent":UA,"Referer":self.root.as_str()}),
                reqwest::Method::GET,
                None,
                MAX_RESPONSE,
            )
            .await?;
        let raw = std::str::from_utf8(&bytes).context("Xunlei8 页面不是 UTF-8")?;
        Self::document(raw)
    }
    fn home(&self, params: &Value) -> Result<Value> {
        let filter = match params.get("filter") {
            None => true,
            Some(value) => value.as_bool().context("Xunlei8 filter 必须为布尔值")?,
        };
        let mut value = json!({"class":[{"type_id":"list","type_name":"电影"},{"type_id":"tv","type_name":"电视剧"}]});
        if filter {
            value["filters"] = serde_json::from_str(FILTERS).context("Xunlei8 内置筛选数据无效")?;
        }
        Ok(value)
    }
    fn cards(&self, document: &Html, search: bool, request: &Request<'_>) -> Result<Vec<Value>> {
        let mut list = Vec::new();
        for item in document.select(&Self::selector(if search {
            "div.b59a2b64df1"
        } else {
            "div.bc3ba"
        })) {
            anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
            anyhow::ensure!(list.len() < MAX_ITEMS, "Xunlei8 卡片数量超过预算");
            let id = Self::attribute(item, "a", "href");
            self.address(id)?;
            let name = if search {
                Self::text(item, "h2")?
            } else {
                field(Self::attribute(item, "a", "title"), MAX_FIELD)?.to_owned()
            };
            anyhow::ensure!(!name.is_empty(), "Xunlei8 卡片缺少名称");
            let picture = self.picture(Self::attribute(item, "img", "src"))?;
            let remarks = if search {
                String::new()
            } else {
                Self::text(item, ".b9b4a")?
            };
            list.push(json!({"vod_id":id,"vod_name":name,"vod_pic":picture,"vod_remarks":remarks}));
        }
        Ok(list)
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let tid = params["tid"]
            .as_str()
            .context("Xunlei8 分类需要字符串 tid")?;
        anyhow::ensure!(
            matches!(tid, "list" | "tv"),
            "Xunlei8 分类不是精确源提供的 list/tv"
        );
        let page = page_value(params)?;
        let mut parts = [
            tid.to_owned(),
            "0".into(),
            "0".into(),
            "0".into(),
            "date".into(),
            page.clone(),
        ];
        if let Some(extend) = params.get("extend").filter(|value| !value.is_null()) {
            let extend = extend.as_object().context("Xunlei8 extend 必须为对象")?;
            anyhow::ensure!(extend.len() <= 4, "Xunlei8 筛选数量超过预算");
            for (key, value) in extend {
                let index = match key.as_str() {
                    "1" => 1,
                    "2" => 2,
                    "3" => 3,
                    "4" => 4,
                    _ => bail!("Xunlei8 筛选键未验证"),
                };
                let value = value.as_str().context("Xunlei8 筛选值必须为字符串")?;
                field(value, 128)?;
                anyhow::ensure!(
                    value.chars().all(|c| c.is_alphanumeric() || c == ' '),
                    "Xunlei8 筛选值不能改变路径结构"
                );
                parts[index] = value.to_owned();
            }
        }
        let address = self
            .root
            .join(&format!("{}-30.html", path_segment(&parts.join("-"))))?;
        let document = self.fetch(address, request).await?;
        let list = self.cards(&document, false, request)?;
        Ok(
            json!({"page":page,"pagecount":i32::MAX,"limit":list.len(),"total":i32::MAX,"list":list}),
        )
    }
    async fn search(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        anyhow::ensure!(
            page_value(params)?.parse::<usize>()? == 1,
            "Xunlei8 原类搜索没有已验证分页"
        );
        let keyword = params["key"]
            .as_str()
            .context("Xunlei8 搜索需要字符串 key")?;
        field(keyword, 256)?;
        anyhow::ensure!(!keyword.trim().is_empty(), "Xunlei8 搜索词不能为空");
        let address = self
            .root
            .join(&format!("s/{}.html", path_segment(keyword)))?;
        let document = self.fetch(address, request).await?;
        Ok(json!({"list":self.cards(&document,true,request)?}))
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let ids = params["ids"]
            .as_array()
            .context("Xunlei8 详情需要 ids 数组")?;
        anyhow::ensure!(ids.len() == 1, "Xunlei8 每次详情需要一个 ID");
        let id = ids[0].as_str().context("Xunlei8 详情 ID 必须为字符串")?;
        let document = self.fetch(self.address(id)?, request).await?;
        let root = document.root_element();
        let image = root
            .select(&Self::selector("div.ba330 img"))
            .next()
            .context("Xunlei8 详情缺少封面")?;
        let picture = self.picture(image.value().attr("src").unwrap_or_default())?;
        let name = Self::text(root, "div.b586afc9>h1")?;
        anyhow::ensure!(!name.is_empty(), "Xunlei8 详情缺少名称");
        let rows = root
            .select(&Self::selector("div.bf8243b9 li"))
            .take(MAX_ITEMS + 1)
            .collect::<Vec<_>>();
        anyhow::ensure!(rows.len() <= MAX_ITEMS, "Xunlei8 剧集数量超过预算");
        let mut episodes = Vec::new();
        for row in rows.into_iter().rev() {
            anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
            let href = Self::attribute(row, "a", "href");
            // Exact detail skips HTTP pages but retains the download protocol identity.
            if href.is_empty() || href.starts_with("http") {
                continue;
            }
            playback_address(href, 0)?;
            let mut label = Self::text(row, "a")?;
            if href.starts_with("ed2k:") {
                let decoded = decode_form(href)?;
                if let Some(value) = decoded
                    .split_once("|file|")
                    .and_then(|(_, value)| value.split('|').next())
                {
                    label = value.to_owned();
                }
            } else if href.starts_with("magnet:") {
                let decoded = decode_form(href)?;
                if let Some(value) = decoded.split('&').find_map(|part| part.strip_prefix("dn=")) {
                    label = value.to_owned();
                }
            }
            field(&label, MAX_FIELD)?;
            anyhow::ensure!(!label.contains(['#', '$']), "Xunlei8 剧集名称包含分隔符");
            episodes.push(format!("{label}${href}"));
        }
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":name,"vod_pic":picture,"vod_content":"","vod_play_from":"迅雷电影天堂","vod_play_url":episodes.join("#")}]}),
        )
    }
    fn player(params: &Value) -> Result<Value> {
        let id = params["id"].as_str().context("Xunlei8 播放需要字符串 ID")?;
        playback_address(id, 0)?;
        let direct = ["tvbox", "ed2k", "thunder"]
            .iter()
            .any(|prefix| id.starts_with(prefix));
        let mut result = json!({"url":id,"parse":if direct {0}else{1},"playUrl":""});
        if !direct {
            result["header"] = json!(json!({"User-Agent":UA}).to_string());
        }
        // These are the original handoff flags, not a claim that Media can decode them.
        Ok(result)
    }
}
impl SourceAdapter for Xunlei8 {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
            match method {
                "home" => self.home(params),
                "category" => self.category(params, request).await,
                "search" => self.search(params, request).await,
                "detail" => self.detail(params, request).await,
                "player" => Self::player(params),
                _ => bail!("Xunlei8 不支持该方法"),
            }
        })
    }
}

#[cfg(test)]
#[path = "xunlei8_tests.rs"]
mod tests;
