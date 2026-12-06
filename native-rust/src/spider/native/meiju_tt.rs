// Exact com.github.catvod.spider.MeijuTT from XYQ.jar SHA-256
// ace8cb39979597eaa8121b540994a31d9b78ebe965613d13dad6a3da07003137.
// The original download handoff is retained, without claiming native decoding.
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
        "MeijuTT 字段超过预算或包含控制字符"
    );
    Ok(raw)
}
fn address_field(raw: &str) -> Result<&str> {
    field(raw, MAX_FIELD)?;
    anyhow::ensure!(
        !raw.is_empty() && raw.trim() == raw && !raw.contains(char::from(92)),
        "MeijuTT 地址格式无效"
    );
    Ok(raw)
}
pub(super) fn configured_root(site: &Value) -> Result<String> {
    let raw = if let Some(v) = site["native"].get("baseUrl") {
        v.as_str().context("MeijuTT baseUrl 必须为字符串")?
    } else {
        site["ext"]
            .as_str()
            .context("MeijuTT 需要 ext 根地址或 native.baseUrl")?
    };
    address_field(raw)?;
    Ok(base_url(&json!({}), "baseUrl", raw)?.to_string())
}
fn page(params: &Value) -> Result<String> {
    let p = match params.get("pg").or_else(|| params.get("page")) {
        None => "1".into(),
        Some(Value::String(v)) => v.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => bail!("MeijuTT 分页必须为正整数"),
    };
    anyhow::ensure!(
        p.len() <= 6 && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()),
        "MeijuTT 分页无效"
    );
    anyhow::ensure!(
        (1..=100_000).contains(&p.parse::<usize>()?),
        "MeijuTT 分页超过预算"
    );
    Ok(p)
}
fn gb2312_form(raw: &str) -> Result<String> {
    let (bytes, _, errors) = encoding_rs::GBK.encode(raw);
    anyhow::ensure!(!errors, "MeijuTT 搜索词不能无损编码为 GB2312");
    let mut out = String::new();
    for byte in bytes.iter().copied() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'*') {
            out.push(byte as char);
        } else if byte == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    Ok(out)
}
fn playback_address(raw: &str, depth: usize) -> Result<()> {
    field(raw, 16 * 1024)?;
    anyhow::ensure!(
        !raw.is_empty()
            && raw.trim() == raw
            && !raw.contains(char::from(92))
            && !raw.contains(['#', '$']),
        "MeijuTT 播放地址格式无效"
    );
    if raw.starts_with("ed2k:") {
        let p = raw
            .strip_prefix("ed2k://|file|")
            .context("MeijuTT ed2k 不是文件资源")?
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
            "MeijuTT ed2k 文件标识无效"
        );
        return Ok(());
    }
    if let Some(payload) = raw.strip_prefix("thunder://") {
        anyhow::ensure!(depth == 0, "MeijuTT 不允许嵌套下载协议");
        let bytes = STANDARD
            .decode(payload)
            .context("MeijuTT thunder Base64 无效")?;
        let decoded = std::str::from_utf8(&bytes).context("MeijuTT thunder 不是 UTF-8")?;
        let inner = decoded
            .strip_prefix("AA")
            .and_then(|s| s.strip_suffix("ZZ"))
            .context("MeijuTT thunder 缺少 AA/ZZ 封装")?;
        return playback_address(inner, depth + 1);
    }
    let u = Url::parse(raw)?;
    anyhow::ensure!(
        u.username().is_empty() && u.password().is_none() && u.fragment().is_none(),
        "MeijuTT 播放地址包含凭据或片段"
    );
    match u.scheme() {
        "http" | "https" => validate_url(&u)?,
        "magnet" => anyhow::ensure!(
            raw.starts_with("magnet:?") && u.query_pairs().any(|(k, v)| k == "xt" && !v.is_empty()),
            "MeijuTT magnet 缺少资源标识"
        ),
        "tvbox" => anyhow::ensure!(
            u.host_str().is_some() || !u.path().is_empty(),
            "MeijuTT tvbox 标识为空"
        ),
        _ => bail!("MeijuTT 播放协议尚未验证"),
    };
    Ok(())
}
pub(super) struct MeijuTT {
    root: Url,
}
impl MeijuTT {
    pub fn new(site: &Value) -> Result<Self> {
        Ok(Self {
            root: Url::parse(&configured_root(site)?)?,
        })
    }
    fn selector(css: &str) -> Selector {
        Selector::parse(css).expect("constant MeijuTT selector")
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
            "MeijuTT 地址必须在配置源同源路径内"
        );
        Ok(u)
    }
    fn picture(&self, raw: &str) -> Result<String> {
        address_field(raw)?;
        anyhow::ensure!(!raw.contains("@Headers="), "MeijuTT 封面不能注入请求头");
        validate_url(&self.root.join(raw)?)?;
        Ok(format!("{raw}@Headers={}", json!({"User-Agent":UA})))
    }
    async fn fetch(&self, u: Url, r: &mut Request<'_>) -> Result<(String, Html)> {
        let (bytes, _) = r
            .send_bytes(
                u,
                &json!({"User-Agent":UA,"Referer":self.root.as_str()}),
                reqwest::Method::GET,
                None,
                MAX_RESPONSE,
            )
            .await?;
        let (raw, _, errors) = encoding_rs::GBK.decode(&bytes);
        anyhow::ensure!(!errors, "MeijuTT 页面包含无效 GB2312 编码");
        let h = Html::parse_document(&raw);
        anyhow::ensure!(
            h.select(&Self::selector(
                "#challenge-form,#cf-challenge-running,.geetest_panel"
            ))
            .next()
            .is_none(),
            "MeijuTT 返回访问验证页面"
        );
        Ok((raw.into_owned(), h))
    }
    fn home(&self, p: &Value) -> Result<Value> {
        let mut v = json!({"class":[{"type_id":"","type_name":"全部"},{"type_id":"1","type_name":"魔幻科幻"},{"type_id":"2","type_name":"灵异惊悚"},{"type_id":"3","type_name":"都市情感"},{"type_id":"4","type_name":"犯罪历史"},{"type_id":"5","type_name":"选秀综艺"},{"type_id":"6","type_name":"动漫卡通"}]});
        if p.get("filter")
            .map(|v| v.as_bool().context("MeijuTT filter 必须为布尔值"))
            .transpose()?
            .unwrap_or(true)
        {
            v["filters"] = json!({});
        }
        Ok(v)
    }
    fn cards(&self, h: &Html, r: &Request<'_>) -> Result<Vec<Value>> {
        let mut list = Vec::new();
        for item in h.select(&Self::selector("div.list3_cn_box div.cn_box2")) {
            anyhow::ensure!(!r.cancel.is_cancelled(), "请求已取消");
            anyhow::ensure!(list.len() < MAX_ITEMS, "MeijuTT 卡片数量超过预算");
            let name = field(Self::attr(item, "a", "title"), MAX_FIELD)?;
            anyhow::ensure!(!name.is_empty(), "MeijuTT 卡片缺少名称");
            let id = Self::attr(item, "a", "href");
            self.address(id)?;
            let remarks = item
                .select(&Self::selector(".list_20 li"))
                .nth(1)
                .context("MeijuTT 卡片缺少原类第二项备注")?;
            list.push(json!({"vod_id":id,"vod_name":name,"vod_pic":self.picture(Self::attr(item,"img","src"))?,"vod_remarks":Self::node_text(remarks)?}));
        }
        Ok(list)
    }
    async fn category(&self, p: &Value, r: &mut Request<'_>) -> Result<Value> {
        let mut tid = p["tid"].as_str().context("MeijuTT 分类需要字符串 tid")?;
        let pg = page(p)?;
        if p.get("filter")
            .map(|v| v.as_bool().context("MeijuTT filter 必须为布尔值"))
            .transpose()?
            .unwrap_or(true)
            && let Some(extend) = p.get("extend").filter(|v| !v.is_null())
        {
            let map = extend.as_object().context("MeijuTT extend 必须为对象")?;
            anyhow::ensure!(map.len() <= 16, "MeijuTT 筛选数量超过预算");
            for (k, v) in map {
                field(k, 64)?;
                let v = v.as_str().context("MeijuTT 筛选值必须为字符串")?;
                field(v, 128)?;
                if k == "cateId" && !v.is_empty() {
                    tid = v;
                }
            }
        }
        anyhow::ensure!(
            matches!(tid, "" | "1" | "2" | "3" | "4" | "5" | "6"),
            "MeijuTT 分类未在精确源中验证"
        );
        let path = format!("{pg}_{tid}______.html");
        let (_, h) = self.fetch(self.address(&path)?, r).await?;
        let list = self.cards(&h, r)?;
        Ok(json!({"page":pg,"pagecount":i32::MAX,"limit":list.len(),"total":i32::MAX,"list":list}))
    }
    async fn search(&self, p: &Value, r: &mut Request<'_>) -> Result<Value> {
        anyhow::ensure!(page(p)? == "1", "MeijuTT 原类搜索没有已验证分页");
        let key = p["key"].as_str().context("MeijuTT 搜索需要 key")?;
        field(key, 256)?;
        anyhow::ensure!(!key.trim().is_empty(), "MeijuTT 搜索词不能为空");
        let path = format!(
            "sousuo/index.asp?page=1&searchword={}&searchtype=-1",
            gb2312_form(key)?
        );
        let (_, h) = self.fetch(self.address(&path)?, r).await?;
        Ok(json!({"list":self.cards(&h,r)?}))
    }
    async fn detail(&self, p: &Value, r: &mut Request<'_>) -> Result<Value> {
        let ids = p["ids"].as_array().context("MeijuTT 详情需要 ids 数组")?;
        anyhow::ensure!(ids.len() == 1, "MeijuTT 每次详情需要一个 ID");
        let id = ids[0].as_str().context("MeijuTT ID 必须为字符串")?;
        let (raw, h) = self.fetch(self.address(id)?, r).await?;
        let root = h.root_element();
        let name = Self::text(root, "div.info-title>h1")?;
        anyhow::ensure!(!name.is_empty(), "MeijuTT 详情缺少名称");
        let pic = self.picture(Self::attr(root, "div.o_big_img_bg_b>img", "src"))?;
        anyhow::ensure!(
            raw.contains("class=\"down_list"),
            "MeijuTT 详情缺少原类下载列表标识"
        );
        let group_names = root
            .select(&Self::selector("div.from-tabs .downcili-ico,.down-ico"))
            .take(65)
            .map(Self::node_text)
            .collect::<Result<Vec<_>>>()?;
        let groups = root
            .select(&Self::selector("div.down_list"))
            .take(65)
            .collect::<Vec<_>>();
        anyhow::ensure!(
            !groups.is_empty() && groups.len() <= 64 && groups.len() == group_names.len(),
            "MeijuTT 下载组与名称数量不匹配或超过预算"
        );
        let mut names = Vec::new();
        let mut values = Vec::new();
        let mut total = 0;
        for (index, group) in groups.into_iter().enumerate() {
            anyhow::ensure!(!r.cancel.is_cancelled(), "请求已取消");
            let mut episodes = Vec::new();
            for row in group.select(&Self::selector("li")) {
                anyhow::ensure!(total < MAX_ITEMS, "MeijuTT 剧集数量超过预算");
                anyhow::ensure!(!r.cancel.is_cancelled(), "请求已取消");
                let label = Self::text(row, "a")?;
                anyhow::ensure!(
                    !label.is_empty() && !label.contains(['#', '$']),
                    "MeijuTT 剧集名称无效"
                );
                let href = Self::attr(row, "a", "href");
                playback_address(href, 0)?;
                episodes.push(format!("{label}{}{href}", '$'));
                total += 1;
            }
            anyhow::ensure!(!episodes.is_empty(), "MeijuTT 下载组没有剧集");
            let mut label = group_names[index].clone();
            anyhow::ensure!(
                !label.is_empty() && !label.contains("$$$"),
                "MeijuTT 下载组名称无效"
            );
            for previous in &names {
                if previous == &label {
                    label = format!("{label}{}", index + 1);
                }
            }
            field(&label, MAX_FIELD)?;
            names.push(label);
            values.push(episodes.join("#"));
        }
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":name,"vod_pic":pic,"vod_content":"","type_name":"","vod_play_from":names.join("$$$"),"vod_play_url":values.join("$$$")}]}),
        )
    }
    fn player(p: &Value) -> Result<Value> {
        let id = p["id"].as_str().context("MeijuTT 播放需要 id")?;
        playback_address(id, 0)?;
        let direct = id.starts_with("tvbox") || id.starts_with("ed2k");
        let mut v = json!({"url":id,"parse":if direct{0}else{1},"playUrl":""});
        if !direct {
            v["header"] = json!(json!({"User-Agent":UA}).to_string());
        }
        Ok(v)
    }
}
impl SourceAdapter for MeijuTT {
    fn call<'a>(
        &'a self,
        m: &'a str,
        p: &'a Value,
        r: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            anyhow::ensure!(!r.cancel.is_cancelled(), "请求已取消");
            match m {
                "home" => self.home(p),
                "category" => self.category(p, r).await,
                "search" => self.search(p, r).await,
                "detail" => self.detail(p, r).await,
                "player" => Self::player(p),
                _ => bail!("MeijuTT 不支持该方法"),
            }
        })
    }
}
#[cfg(test)]
#[path = "meiju_tt_tests.rs"]
mod tests;
