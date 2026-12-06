// Translated from installed Duopan in archive SHA-256
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
// Discovery is HTML; detail/player use the shared account-scoped cloud kernel.
use super::*;
use scraper::{ElementRef, Html, Selector};

pub(super) const DEFAULT_ROOT: &str = "http://sd.sduc.site/";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/117.0.0.0 Safari/537.36";
const MAX_FIELD: usize = 8192;
const MAX_ITEMS: usize = 20_000;
const MAX_ROOTS: usize = 16;
const PROVIDERS: [&str; 4] = ["quark", "baidu", "guangya", "uc"];

pub(super) struct Duopan {
    roots: Vec<Url>,
    active: Mutex<usize>,
    cloud: Arc<dyn SourceAdapter>,
}
impl Duopan {
    pub fn new(site: &Value, cloud: Arc<dyn SourceAdapter>) -> Result<Self> {
        let ext = match &site["ext"] {
            Value::String(raw) if raw.starts_with('{') => {
                serde_json::from_str(raw).context("Duopan ext 不是合法JSON")?
            }
            Value::Object(_) => site["ext"].clone(),
            _ => json!({}),
        };
        let mut candidates = vec![DEFAULT_ROOT.to_owned()];
        if let Some(root) = ext.get("site") {
            candidates = vec![root.as_str().context("Duopan site 必须为字符串")?.into()];
        }
        if let Some(roots) = ext.get("site_urls") {
            let roots = roots.as_array().context("Duopan site_urls 必须为数组")?;
            anyhow::ensure!(
                !roots.is_empty() && roots.len() <= MAX_ROOTS,
                "Duopan 候选域名数量超过预算或为空"
            );
            candidates = roots
                .iter()
                .map(|root| {
                    root.as_str()
                        .map(str::to_owned)
                        .context("Duopan 候选域名必须为字符串")
                })
                .collect::<Result<Vec<_>>>()?;
        }
        if let Some(root) = site["native"].get("baseUrl") {
            candidates = vec![root.as_str().context("Duopan baseUrl 必须为字符串")?.into()];
        }
        let roots = candidates
            .iter()
            .map(|raw| {
                checked(raw)?;
                anyhow::ensure!(!raw.is_empty(), "Duopan 根地址不能为空");
                let root = base_url(&json!({"native":{"baseUrl":raw}}), "baseUrl", DEFAULT_ROOT)?;
                anyhow::ensure!(root.fragment().is_none(), "Duopan 根地址不能含片段");
                Ok(root)
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            roots,
            active: Mutex::new(0),
            cloud,
        })
    }
    async fn get(
        &self,
        path: &str,
        detail: bool,
        request: &mut Request<'_>,
    ) -> Result<(Url, String)> {
        checked(path)?;
        anyhow::ensure!(!path.contains('\\'), "Duopan 地址不能含反斜杠");
        let active = *self.active.lock().await;
        let absolute = Url::parse(path).ok();
        if let Some(url) = &absolute {
            validate_url(url)?;
            anyhow::ensure!(
                self.roots.iter().any(|root| root.origin() == url.origin()),
                "Duopan 详情地址超出源站范围"
            );
        }
        let mut attempted = false;
        for offset in 0..self.roots.len() {
            anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
            let index = (active + offset) % self.roots.len();
            let root = &self.roots[index];
            if absolute
                .as_ref()
                .is_some_and(|url| url.origin() != root.origin())
            {
                continue;
            }
            let address = root.join(path).context("Duopan 地址无效")?;
            validate_url(&address)?;
            anyhow::ensure!(
                address.origin() == root.origin()
                    && address.path().starts_with(root.path())
                    && address.query().is_none()
                    && address.fragment().is_none(),
                "Duopan 地址超出源站范围"
            );
            if detail {
                let prefix = root.join("index.php/vod/")?;
                anyhow::ensure!(
                    address.path().starts_with(prefix.path()),
                    "Duopan 详情路径超出协议范围"
                );
            }
            attempted = true;
            let saved = std::mem::replace(&mut request.headers, json!({}));
            let origin = std::mem::replace(&mut request.header_origin, address.origin());
            let response = request
                .text(address, &json!({"User-Agent":UA,"Referer":root.as_str()}))
                .await;
            request.headers = saved;
            request.header_origin = origin;
            if let Ok(response) = response {
                *self.active.lock().await = index;
                return Ok((root.clone(), response));
            }
        }
        anyhow::ensure!(attempted, "Duopan 详情地址没有匹配的源站");
        bail!("Duopan 候选站点在请求预算内均不可用")
    }
    fn cards(html: &str, root: &Url, search: bool) -> Result<Vec<Value>> {
        let page = Html::parse_document(html);
        let selector = select(if search {
            ".module-search-item"
        } else {
            ".module-item"
        });
        let link = select(if search {
            ".video-info-header a"
        } else {
            ".module-item-titlebox > a"
        });
        let image = select(".module-item-pic img");
        let remarks = select(if search {
            ".video-info-header a.video-serial"
        } else {
            ".module-item-text"
        });
        let mut list = Vec::new();
        for node in page.select(&selector) {
            anyhow::ensure!(list.len() < MAX_ITEMS, "Duopan 卡片数量超过预算");
            let anchor = node
                .select(&link)
                .next()
                .context("Duopan 卡片缺少详情链接")?;
            let id = checked(anchor.value().attr("href").unwrap_or_default())?;
            let address = root.join(id).context("Duopan 卡片详情地址无效")?;
            validate_url(&address)?;
            let prefix = root.join("index.php/vod/")?;
            anyhow::ensure!(
                !id.is_empty()
                    && address.origin() == root.origin()
                    && address.path().starts_with(prefix.path())
                    && address.query().is_none()
                    && address.fragment().is_none(),
                "Duopan 卡片详情地址超出协议范围"
            );
            let name = checked(anchor.value().attr("title").unwrap_or_default())?;
            anyhow::ensure!(!name.is_empty(), "Duopan 卡片缺少标题");
            let picture = picture(
                root,
                node.select(&image)
                    .next()
                    .and_then(|img| img.value().attr("data-src"))
                    .unwrap_or_default(),
            )?;
            let remark = node
                .select(&remarks)
                .next()
                .map(element_text)
                .transpose()?
                .unwrap_or_default();
            list.push(json!({"vod_id":address.as_str(),"vod_name":name,"vod_pic":picture,"vod_remarks":remark}));
        }
        Ok(list)
    }
    async fn home(&self, request: &mut Request<'_>) -> Result<Value> {
        let (root, html) = self.get("", false, request).await?;
        let page = Html::parse_document(&html);
        let mut classes = Vec::new();
        for anchor in page.select(&select("ul.grid-items > li > a")) {
            let href = checked(anchor.value().attr("href").unwrap_or_default())?;
            if !href.starts_with("/index.php/vod") {
                continue;
            }
            let id = href
                .chars()
                .filter(char::is_ascii_digit)
                .collect::<String>();
            if id.is_empty() {
                continue;
            }
            anyhow::ensure!(classes.len() < MAX_ITEMS, "Duopan 分类数量超过预算");
            classes.push(json!({"type_id":id,"type_name":checked(anchor.value().attr("title").unwrap_or_default())?}));
        }
        Ok(json!({"class":classes,"filters":filters(),"list":Self::cards(&html,&root,false)?}))
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let extend = match params.get("extend") {
            Some(Value::Object(value)) => Some(value),
            Some(Value::Null) | None => None,
            _ => bail!("Duopan extend 必须为对象"),
        };
        let tid = extend
            .and_then(|value| value.get("cateId"))
            .or_else(|| params.get("tid"))
            .and_then(Value::as_str)
            .context("Duopan 分类需要tid字符串")?;
        anyhow::ensure!(
            !tid.is_empty() && tid.len() <= 32 && tid.bytes().all(|byte| byte.is_ascii_digit()),
            "Duopan 分类ID无效"
        );
        let mut path = format!("index.php/vod/show/id/{tid}/page/{}", page(params)?);
        for key in ["class", "area", "lang", "year", "by"] {
            if let Some(value) = extend.and_then(|value| value.get(key)) {
                let value = checked(
                    value
                        .as_str()
                        .with_context(|| format!("Duopan {key} 必须为字符串"))?,
                )?;
                anyhow::ensure!(
                    !matches!(value, "." | ".."),
                    "Duopan 筛选值不能是路径跳转片段"
                );
                path.push('/');
                path.push_str(key);
                path.push('/');
                path.push_str(&segment(value));
            }
        }
        path.push_str(".html");
        let (root, html) = self.get(&path, false, request).await?;
        Ok(json!({"list":Self::cards(&html,&root,false)?}))
    }
    async fn search(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        anyhow::ensure!(page(params)? == 1, "Duopan 已安装搜索协议固定为第1页");
        let key = checked(params["key"].as_str().context("Duopan 搜索需要key字符串")?)?;
        let path = format!(
            "index.php/vod/search/wd/{}.html",
            url::form_urlencoded::byte_serialize(key.as_bytes()).collect::<String>()
        );
        let (root, html) = self.get(&path, false, request).await?;
        Ok(json!({"list":Self::cards(&html,&root,true)?}))
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = params["ids"]
            .as_array()
            .filter(|ids| ids.len() == 1)
            .and_then(|ids| ids[0].as_str())
            .context("Duopan 详情需要一个字符串ID")?;
        checked(id)?;
        anyhow::ensure!(!id.is_empty(), "Duopan 详情ID不能为空");
        let (root, html) = self.get(id, true, request).await?;
        let (mut vod, shares) = detail_data(&html, &root, id)?;
        let mut flags = Vec::new();
        let mut lines = Vec::new();
        let mut total_bytes = 0usize;
        for link in shares {
            anyhow::ensure!(!request.cancel.is_cancelled(), "请求已取消");
            let detail = self
                .cloud
                .call("detail", &json!({"ids":[link]}), request)
                .await?;
            let rows = detail["list"]
                .as_array()
                .context("Duopan 网盘详情list必须为数组")?;
            anyhow::ensure!(rows.len() <= MAX_ITEMS, "Duopan 网盘详情超过预算");
            for row in rows {
                let from = row["vod_play_from"]
                    .as_str()
                    .context("Duopan 网盘详情缺少线路名称")?;
                let urls = row["vod_play_url"]
                    .as_str()
                    .context("Duopan 网盘详情缺少剧集列表")?;
                let froms = from.split("$$$").collect::<Vec<_>>();
                let playlists = urls.split("$$$").collect::<Vec<_>>();
                anyhow::ensure!(
                    !from.is_empty() && froms.len() == playlists.len(),
                    "Duopan 网盘线路和剧集数量不匹配"
                );
                for (from, playlist) in froms.into_iter().zip(playlists) {
                    anyhow::ensure!(
                        !from.is_empty()
                            && !playlist.is_empty()
                            && from.len() <= MAX_FIELD
                            && playlist.len() <= MAX_RESPONSE_BYTES,
                        "Duopan 网盘线路为空或超过预算"
                    );
                    anyhow::ensure!(flags.len() < 128, "Duopan 合并网盘线路超过预算");
                    total_bytes = total_bytes
                        .saturating_add(from.len())
                        .saturating_add(playlist.len())
                        .saturating_add(6);
                    anyhow::ensure!(
                        total_bytes <= MAX_RESPONSE_BYTES,
                        "Duopan 合并播放列表超过大小预算"
                    );
                    flags.push(from.to_owned());
                    lines.push(playlist.to_owned());
                }
            }
        }
        if flags.is_empty() {
            return Ok(json!({"list":[]}));
        }
        vod["vod_play_from"] = json!(flags.join("$$$"));
        vod["vod_play_url"] = json!(lines.join("$$$"));
        Ok(json!({"list":[vod]}))
    }
}
impl SourceAdapter for Duopan {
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
                "player" | "media" => self.cloud.call(method, params, request).await,
                _ => bail!("Duopan 没有{method}的已安装协议实现"),
            }
        })
    }
}
fn checked(raw: &str) -> Result<&str> {
    anyhow::ensure!(
        raw.len() <= MAX_FIELD && !raw.chars().any(char::is_control),
        "Duopan 字段无效或超过预算"
    );
    Ok(raw)
}
fn segment(raw: &str) -> String {
    url::form_urlencoded::byte_serialize(raw.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}
fn select(raw: &str) -> Selector {
    Selector::parse(raw).expect("constant Duopan selector")
}
fn element_text(node: ElementRef<'_>) -> Result<String> {
    let text = node
        .text()
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ");
    checked(&text)?;
    Ok(text)
}
fn selected_text(page: &Html, selector: &str) -> Result<String> {
    page.select(&select(selector))
        .next()
        .map(element_text)
        .transpose()
        .map(Option::unwrap_or_default)
}
fn picture(root: &Url, raw: &str) -> Result<String> {
    checked(raw)?;
    if raw.is_empty() {
        return Ok(String::new());
    }
    let url = root.join(raw).context("Duopan 图片地址无效")?;
    validate_url(&url)?;
    let host = url.host_str().unwrap_or_default();
    Ok(
        if host == "doubanio.com" || host.ends_with(".doubanio.com") {
            format!("{url}@Referer=https://movie.douban.com/@User-Agent={UA}")
        } else {
            url.to_string()
        },
    )
}
fn metadata(page: &Html, label: &str) -> Result<String> {
    for node in page.select(&select(".video-info-item")) {
        // Installed n0() is previousElementSibling(), not the parent element.
        if let Some(previous) = node.prev_siblings().find_map(ElementRef::wrap)
            && element_text(previous)?.contains(label)
        {
            return node
                .select(&select("a"))
                .map(element_text)
                .collect::<Result<Vec<_>>>()
                .map(|parts| parts.join(","));
        }
    }
    Ok(String::new())
}
fn detail_data(html: &str, root: &Url, id: &str) -> Result<(Value, Vec<String>)> {
    let page = Html::parse_document(html);
    let mut groups: [Vec<String>; 4] = std::array::from_fn(|_| Vec::new());
    for (count, node) in page.select(&select(".module-row-text")).enumerate() {
        anyhow::ensure!(count < MAX_ITEMS, "Duopan 分享数量超过预算");
        let raw = checked(node.value().attr("data-clipboard-text").unwrap_or_default())?;
        let target = if let Some(target) = push::share_target(raw)? {
            Some(target)
        } else {
            Url::parse(raw)
                .ok()
                .filter(|url| {
                    url.host_str() == Some("www.guangyapan.com") && url.path().starts_with("/s/")
                })
                .map(|_| ("guangya", raw.to_owned()))
        };
        let Some((provider, link)) = target else {
            continue;
        };
        let Some(index) = PROVIDERS
            .iter()
            .position(|candidate| *candidate == provider)
        else {
            continue;
        };
        let url = Url::parse(&link).context("Duopan 分享地址无效")?;
        validate_url(&url)?;
        if groups[index].len() < 2 {
            groups[index].push(link);
        }
    }
    let pic = page
        .select(&select(".module-item-pic img"))
        .next()
        .and_then(|node| node.value().attr("data-src"))
        .unwrap_or_default();
    let areas = page
        .select(&select(".video-info-header div.tag-link a"))
        .map(element_text)
        .collect::<Result<Vec<_>>>()?
        .join(",");
    checked(&areas)?;
    // The installed DTO assignments swap type/area; retain their semantic fields.
    let vod = json!({"vod_id":id,"vod_name":selected_text(&page,".video-info-header > .page-title")?,"vod_pic":picture(root,pic)?,"type_name":selected_text(&page,".video-info-header a.tag-link")?,"vod_area":areas,"vod_content":selected_text(&page,"p.sqjj_a")?,"vod_director":metadata(&page,"导演")?,"vod_actor":metadata(&page,"主演")?,"vod_year":metadata(&page,"年代")?,"vod_remarks":metadata(&page,"备注")?});
    Ok((vod, groups.into_iter().flatten().collect()))
}
fn filter(key: &str, name: &str, values: Vec<Value>) -> Value {
    json!({"key":key,"name":name,"value":values})
}
fn values(names: &[&str]) -> Vec<Value> {
    std::iter::once(json!({"n":"全部","v":""}))
        .chain(names.iter().map(|name| json!({"n":name,"v":name})))
        .collect()
}
fn categories(items: &[(&str, &str)]) -> Value {
    filter(
        "cateId",
        "类型",
        items
            .iter()
            .map(|(name, id)| json!({"n":name,"v":id}))
            .collect(),
    )
}
fn years(first: u16, last: u16, film: bool) -> Value {
    let mut values = vec![json!({"n":"全部","v":""})];
    for year in (last..=first).rev() {
        values.push(json!({"n":year.to_string(),"v":year.to_string()}));
        if film && year == 2025 {
            values.push(json!({"n":"2025","v":"2025"}));
        }
    }
    filter("year", "年份", values)
}
fn filters() -> Value {
    let by = || {
        filter(
            "by",
            "排序",
            vec![
                json!({"n":"时间","v":"time"}),
                json!({"n":"人气","v":"hits"}),
                json!({"n":"评分","v":"score"}),
            ],
        )
    };
    json!({
        "1":[categories(&[("全部","1"),("科幻片","6"),("爱情片","7"),("战争片","8"),("恐怖片","9"),("高码片","10"),("动画片","11"),("动作片","12")]),filter("class","剧情",values(&["喜剧","爱情","恐怖","动作","科幻","剧情","战争","警匪","犯罪","动画","奇幻","武侠","冒险","枪战","悬疑","惊悚","经典"])),filter("area","地区",values(&["大陆","香港","台湾","美国","法国","英国","日本","韩国","德国","泰国","印度","意大利","西班牙","加拿大","其他"])),years(2026,2010,true),by()],
        "2":[categories(&[("全部","2"),("国产剧","13"),("日韩剧","14"),("欧美剧","15"),("港台剧","16")]),filter("class","剧情",values(&["古装","战争","青春偶像","喜剧","家庭","犯罪","动作","奇幻","剧情","历史","经典","乡村","情景","商战","网剧","其他"])),filter("area","地区",values(&["大陆","香港","台湾","美国","日本","韩国","泰国","英国","新加坡","其他"])),years(2025,2010,false),by()],
        "3":[categories(&[("全部","3"),("日韩","22"),("国产","20"),("欧美","21")]),years(2025,2004,false),by()],
        "4":[filter("area","地区",values(&["大陆","日本","欧美","其他"])),years(2025,2004,false),by()],
        "5":[years(2025,2010,false),by()],
        "26":[categories(&[("全部","26"),("高分电影","29"),("高分剧集","27"),("高分外剧","30"),("国漫之光","28")]),years(2025,2004,false),by()]
    })
}
