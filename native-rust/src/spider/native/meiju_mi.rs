// Exact com.github.catvod.spider.MeijuMi from XYQ.jar SHA-256
// ace8cb39979597eaa8121b540994a31d9b78ebe965613d13dad6a3da07003137.
// Download protocol identity is preserved; no torrent/eD2k decoding is claimed.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use scraper::{ElementRef, Html, Selector};
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/94.0.4606.54 Safari/537.36";
const MAX_RESPONSE: usize = 2 * 1024 * 1024;
const MAX_FIELD: usize = 8192;
const MAX_ITEMS: usize = 2048;
fn field(raw: &str, max: usize) -> Result<&str> {
    anyhow::ensure!(
        raw.len() <= max && !raw.chars().any(char::is_control),
        "MeijuMi 字段超过预算或包含控制字符"
    );
    Ok(raw)
}
fn address_field(raw: &str) -> Result<&str> {
    field(raw, MAX_FIELD)?;
    anyhow::ensure!(
        !raw.is_empty() && raw.trim() == raw && !raw.contains(char::from(92)),
        "MeijuMi 地址格式无效"
    );
    Ok(raw)
}
pub(super) fn configured_root(site: &Value) -> Result<String> {
    let raw = if let Some(v) = site["native"].get("baseUrl") {
        v.as_str().context("MeijuMi baseUrl 必须为字符串")?
    } else {
        site["ext"]
            .as_str()
            .context("MeijuMi 需要 ext 根地址或 native.baseUrl")?
    };
    address_field(raw)?;
    Ok(base_url(&json!({}), "baseUrl", raw)?.to_string())
}
fn page(p: &Value) -> Result<String> {
    let v = match p.get("pg").or_else(|| p.get("page")) {
        None => "1".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => bail!("MeijuMi 分页必须为正整数"),
    };
    anyhow::ensure!(
        v.len() <= 6 && !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()),
        "MeijuMi 分页无效"
    );
    anyhow::ensure!(
        (1..=100_000).contains(&v.parse::<usize>()?),
        "MeijuMi 分页超过预算"
    );
    Ok(v)
}
fn decode_form(raw: &str) -> Result<String> {
    field(raw, 16 * 1024)?;
    let b = raw.as_bytes();
    let mut v = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let p = b.get(i + 1..i + 3).context("MeijuMi 百分号编码不完整")?;
                let digit = |b: u8| (b as char).to_digit(16).map(|n| n as u8);
                let high = digit(p[0]).context("MeijuMi 百分号编码无效")?;
                let low = digit(p[1]).context("MeijuMi 百分号编码无效")?;
                v.push(high * 16 + low);
                i += 3;
            }
            b'+' => {
                v.push(b' ');
                i += 1;
            }
            byte => {
                v.push(byte);
                i += 1;
            }
        }
    }
    let s = String::from_utf8(v).context("MeijuMi URL 解码不是 UTF-8")?;
    field(&s, 16 * 1024)?;
    Ok(s)
}
fn playback_address(raw: &str, depth: usize) -> Result<()> {
    field(raw, 16 * 1024)?;
    anyhow::ensure!(
        !raw.is_empty()
            && raw.trim() == raw
            && !raw.contains(char::from(92))
            && !raw.contains(['#', '$']),
        "MeijuMi 播放地址格式无效"
    );
    if raw.starts_with("ed2k:") {
        let p = raw
            .strip_prefix("ed2k://|file|")
            .context("MeijuMi ed2k 不是文件资源")?
            .split('|')
            .collect::<Vec<_>>();
        anyhow::ensure!(
            p.len() >= 4
                && p.len() <= 32
                && p.last() == Some(&"/")
                && !p[0].is_empty()
                && p[1].parse::<u64>().is_ok()
                && p[2].len() == 32
                && p[2].bytes().all(|b| b.is_ascii_hexdigit()),
            "MeijuMi ed2k 文件标识无效"
        );
        decode_form(raw)?;
        return Ok(());
    }
    if let Some(payload) = raw.strip_prefix("thunder://") {
        anyhow::ensure!(depth == 0, "MeijuMi 不允许嵌套下载协议");
        let bytes = STANDARD
            .decode(payload)
            .context("MeijuMi thunder Base64 无效")?;
        let decoded = std::str::from_utf8(&bytes).context("MeijuMi thunder 不是 UTF-8")?;
        let inner = decoded
            .strip_prefix("AA")
            .and_then(|s| s.strip_suffix("ZZ"))
            .context("MeijuMi thunder 缺少 AA/ZZ 封装")?;
        return playback_address(inner, depth + 1);
    }
    let u = Url::parse(raw)?;
    anyhow::ensure!(
        u.username().is_empty() && u.password().is_none() && u.fragment().is_none(),
        "MeijuMi 播放地址包含凭据或片段"
    );
    match u.scheme() {
        "http" | "https" => validate_url(&u)?,
        "magnet" => {
            anyhow::ensure!(
                raw.starts_with("magnet:?")
                    && u.query_pairs().any(|(k, v)| k == "xt" && !v.is_empty()),
                "MeijuMi magnet 缺少资源标识"
            );
            decode_form(raw)?;
        }
        "tvbox" => anyhow::ensure!(
            u.host_str().is_some() || !u.path().is_empty(),
            "MeijuMi tvbox 标识为空"
        ),
        _ => bail!("MeijuMi 播放协议尚未验证"),
    };
    Ok(())
}
pub(super) struct MeijuMi {
    root: Url,
}
impl MeijuMi {
    pub fn new(site: &Value) -> Result<Self> {
        Ok(Self {
            root: Url::parse(&configured_root(site)?)?,
        })
    }
    fn selector(css: &str) -> Selector {
        Selector::parse(css).expect("constant MeijuMi selector")
    }
    fn node_text(node: ElementRef<'_>) -> Result<String> {
        let v = node
            .text()
            .collect::<Vec<_>>()
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        field(&v, MAX_FIELD)?;
        Ok(v)
    }
    fn text(node: ElementRef<'_>, css: &str) -> Result<String> {
        let v = node
            .select(&Self::selector(css))
            .map(Self::node_text)
            .collect::<Result<Vec<_>>>()?
            .join(" ");
        field(&v, MAX_FIELD)?;
        Ok(v)
    }
    fn attr<'a>(node: ElementRef<'a>, css: &str, key: &str) -> &'a str {
        node.select(&Self::selector(css))
            .find_map(|n| n.value().attr(key))
            .unwrap_or_default()
    }
    fn address(&self, raw: &str) -> Result<Url> {
        address_field(raw)?;
        let u = self.root.join(raw)?;
        validate_url(&u)?;
        anyhow::ensure!(
            u.origin() == self.root.origin() && u.path().starts_with(self.root.path()),
            "MeijuMi 地址必须在配置源同源路径内"
        );
        Ok(u)
    }
    fn picture(&self, raw: &str) -> Result<String> {
        address_field(raw)?;
        anyhow::ensure!(!raw.contains("@Headers="), "MeijuMi 封面不能注入请求头");
        validate_url(&self.root.join(raw)?)?;
        Ok(format!("{raw}@Headers={}", json!({"User-Agent":UA})))
    }
    async fn fetch(&self, u: Url, r: &mut Request<'_>) -> Result<Html> {
        let (bytes, _) = r
            .send_bytes(
                u,
                &json!({"User-Agent":UA,"Referer":self.root.as_str()}),
                reqwest::Method::GET,
                None,
                MAX_RESPONSE,
            )
            .await?;
        let raw = std::str::from_utf8(&bytes).context("MeijuMi 页面不是 UTF-8")?;
        let h = Html::parse_document(raw);
        anyhow::ensure!(
            h.select(&Self::selector(
                "#challenge-form,#cf-challenge-running,.geetest_panel"
            ))
            .next()
            .is_none(),
            "MeijuMi 返回访问验证页面"
        );
        Ok(h)
    }
    async fn home(&self, p: &Value, r: &mut Request<'_>) -> Result<Value> {
        let filter = p
            .get("filter")
            .map(|v| v.as_bool().context("MeijuMi filter 必须为布尔值"))
            .transpose()?
            .unwrap_or(true);
        let h = self.fetch(self.root.clone(), r).await?;
        let mut list = Vec::new();
        for (index, item) in h.select(&Self::selector("ul.nav-menu a")).enumerate() {
            anyhow::ensure!(index < MAX_ITEMS, "MeijuMi 导航数量超过预算");
            anyhow::ensure!(!r.cancel.is_cancelled(), "请求已取消");
            let name = Self::node_text(item)?;
            if ["更新", "推荐", "首页", "韩剧", "即将"]
                .iter()
                .any(|word| name.contains(word))
            {
                continue;
            }
            anyhow::ensure!(!name.is_empty(), "MeijuMi 导航名称为空");
            let id = item.value().attr("href").context("MeijuMi 导航缺少 href")?;
            self.address(id)?;
            list.push(json!({"type_id":id,"type_name":name}));
        }
        let mut v = json!({"class":list});
        if filter {
            v["filters"] = json!({});
        }
        Ok(v)
    }
    fn cards(&self, h: &Html, search: bool, r: &Request<'_>) -> Result<Vec<Value>> {
        let mut list = Vec::new();
        for item in h.select(&Self::selector(if search {
            "ul.search-page article"
        } else {
            "div#post_list_box article"
        })) {
            anyhow::ensure!(!r.cancel.is_cancelled(), "请求已取消");
            anyhow::ensure!(list.len() < MAX_ITEMS, "MeijuMi 卡片数量超过预算");
            let name = Self::attr(item, "a", "title")
                .replace("迅雷下载", "")
                .trim()
                .to_owned();
            field(&name, MAX_FIELD)?;
            anyhow::ensure!(!name.is_empty(), "MeijuMi 卡片缺少名称");
            let id = Self::attr(item, "a", "href");
            self.address(id)?;
            list.push(json!({"vod_id":id,"vod_name":name,"vod_pic":self.picture(Self::attr(item,"img","src"))?,"vod_remarks":Self::text(item,".gxts")?}));
        }
        Ok(list)
    }
    async fn category(&self, p: &Value, r: &mut Request<'_>) -> Result<Value> {
        let mut tid = p["tid"].as_str().context("MeijuMi 分类需要 tid")?;
        let pg = page(p)?;
        if p.get("filter")
            .map(|v| v.as_bool().context("MeijuMi filter 必须为布尔值"))
            .transpose()?
            .unwrap_or(true)
            && let Some(extend) = p.get("extend").filter(|v| !v.is_null())
        {
            let map = extend.as_object().context("MeijuMi extend 必须为对象")?;
            anyhow::ensure!(map.len() <= 16, "MeijuMi 筛选数量超过预算");
            for (k, v) in map {
                field(k, 64)?;
                let v = v.as_str().context("MeijuMi 筛选值必须为字符串")?;
                field(v, MAX_FIELD)?;
                if k == "cateId" && !v.is_empty() {
                    tid = v;
                }
            }
        }
        let original = self.address(tid)?;
        anyhow::ensure!(
            original.query().is_none(),
            "MeijuMi 分类地址不能包含查询参数"
        );
        let path = if pg == "1" {
            tid.to_owned()
        } else {
            format!("{tid}page/{pg}/")
        };
        let h = self.fetch(self.address(&path)?, r).await?;
        let list = self.cards(&h, false, r)?;
        Ok(json!({"page":pg,"pagecount":i32::MAX,"limit":list.len(),"total":i32::MAX,"list":list}))
    }
    async fn search(&self, p: &Value, r: &mut Request<'_>) -> Result<Value> {
        anyhow::ensure!(page(p)? == "1", "MeijuMi 原类搜索没有已验证分页");
        let key = p["key"].as_str().context("MeijuMi 搜索需要 key")?;
        field(key, 256)?;
        anyhow::ensure!(!key.trim().is_empty(), "MeijuMi 搜索词不能为空");
        let mut u = self.root.clone();
        u.query_pairs_mut().append_pair("s", key);
        let h = self.fetch(u, r).await?;
        Ok(json!({"list":self.cards(&h,true,r)?}))
    }
    async fn detail(&self, p: &Value, r: &mut Request<'_>) -> Result<Value> {
        let ids = p["ids"].as_array().context("MeijuMi 详情需要 ids 数组")?;
        anyhow::ensure!(ids.len() == 1, "MeijuMi 每次详情需要一个 ID");
        let id = ids[0].as_str().context("MeijuMi ID 必须为字符串")?;
        let h = self.fetch(self.address(id)?, r).await?;
        let root = h.root_element();
        let name = Self::text(root, ".entry-title")?
            .replace("迅雷下载", "")
            .trim()
            .to_owned();
        anyhow::ensure!(!name.is_empty(), "MeijuMi 详情缺少名称");
        let pic = self.picture(Self::attr(root, "div.single-content img", "src"))?;
        let mut episodes = Vec::new();
        for node in root.select(&Self::selector(
            "div.single-content a[href^=magnet],a[href^=ed2k]",
        )) {
            anyhow::ensure!(!r.cancel.is_cancelled(), "请求已取消");
            anyhow::ensure!(episodes.len() < MAX_ITEMS, "MeijuMi 剧集数量超过预算");
            let href = node.value().attr("href").context("MeijuMi 剧集缺少地址")?;
            playback_address(href, 0)?;
            let decoded = decode_form(href)?;
            let label = if href.starts_with("ed2k:") {
                decoded
                    .split_once("|file|")
                    .and_then(|(_, v)| v.split('|').next())
                    .map(str::to_owned)
            } else {
                decoded
                    .split('&')
                    .find_map(|part| part.strip_prefix("dn="))
                    .map(str::to_owned)
            }
            .unwrap_or(Self::node_text(node)?);
            field(&label, MAX_FIELD)?;
            anyhow::ensure!(
                !label.is_empty() && !label.contains(['#', '$']),
                "MeijuMi 剧集名称无效"
            );
            episodes.push(format!("{label}{}{href}", '$'));
        }
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":name,"vod_pic":pic,"vod_content":"","vod_play_from":"美剧迷","vod_play_url":episodes.join("#")}]}),
        )
    }
    fn player(p: &Value) -> Result<Value> {
        let id = p["id"].as_str().context("MeijuMi 播放需要 id")?;
        playback_address(id, 0)?;
        let direct = id.starts_with("tvbox") || id.starts_with("ed2k");
        let mut v = json!({"url":id,"parse":if direct{0}else{1},"playUrl":""});
        if !direct {
            v["header"] = json!(json!({"User-Agent":UA}).to_string());
        }
        Ok(v)
    }
}
impl SourceAdapter for MeijuMi {
    fn call<'a>(
        &'a self,
        m: &'a str,
        p: &'a Value,
        r: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            anyhow::ensure!(!r.cancel.is_cancelled(), "请求已取消");
            match m {
                "home" => self.home(p, r).await,
                "category" => self.category(p, r).await,
                "search" => self.search(p, r).await,
                "detail" => self.detail(p, r).await,
                "player" => Self::player(p),
                _ => bail!("MeijuMi 不支持该方法"),
            }
        })
    }
}
#[cfg(test)]
#[path = "meiju_mi_tests.rs"]
mod tests;
