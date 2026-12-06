// Independently translated from the installed exact Kanqiu DEX, SHA-256:
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
// The original player returns parse=1; a page is never advertised as a direct stream.
use super::*;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD},
};
use scraper::{Html, Selector};

pub(super) const DEFAULT_ROOT: &str = "http://www.88kanqiu.la/";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/117.0.0.0 Safari/537.36";
const COVER: &str = "https://pic.imgdb.cn/item/657673d6c458853aeff94ab9.jpg";
const MAX_ITEMS: usize = 2048;
const MAX_URL: usize = 64 * 1024;
const MAX_DECODED: usize = 4 * 1024 * 1024;
const TOKEN: &str = "kanqiu:";

pub(super) struct Kanqiu {
    root: Url,
}
pub(super) fn configured_root(site: &Value) -> Result<String> {
    match &site["ext"] {
        Value::Null => Ok(DEFAULT_ROOT.into()),
        Value::String(value) if value.trim().is_empty() => Ok(DEFAULT_ROOT.into()),
        Value::String(value) => Ok(value.clone()),
        _ => bail!("Kanqiu ext 必须是 HTTP 站点地址"),
    }
}
fn selector(css: &str) -> Selector {
    Selector::parse(css).expect("constant Kanqiu selector")
}
fn node_text(node: scraper::ElementRef<'_>) -> String {
    node.text()
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
fn category_id(value: &str) -> Result<&str> {
    if value.len() > 32 || !value.bytes().all(|b| b.is_ascii_digit()) {
        bail!("Kanqiu 分类 ID 无效");
    }
    Ok(value)
}
fn play_address(value: &str) -> Result<String> {
    if value.is_empty() || value.len() > MAX_URL || value.chars().any(char::is_control) {
        bail!("Kanqiu 播放地址为空或超过限制");
    }
    let address = if value.starts_with("//") {
        format!("https:{value}")
    } else {
        value.into()
    };
    let mut url = Url::parse(&address).context("Kanqiu 播放地址无效")?;
    // Fragments are part of the installed *** escaping contract. They are
    // returned to the player, never used as authenticated API fetch targets.
    url.set_fragment(None);
    validate_url(&url)?;
    Ok(address)
}
fn filters() -> Value {
    let values = |entries: &[(&str, &str)]| json!([{"key":"cateId","name":"类型","value":entries.iter().map(|(n,v)|json!({"n":n,"v":v})).collect::<Vec<_>>()}]);
    let basketball = values(&[
        ("NBA", "1"),
        ("CBA", "2"),
        ("篮球综合", "4"),
        ("纬来体育", "21"),
    ]);
    let football = values(&[
        ("英超", "8"),
        ("西甲", "9"),
        ("意甲", "10"),
        ("欧冠", "12"),
        ("欧联", "13"),
        ("德甲", "14"),
        ("法甲", "15"),
        ("欧国联", "16"),
        ("足总杯", "27"),
        ("国王杯", "33"),
        ("中超", "7"),
        ("亚冠", "11"),
        ("足球综合", "23"),
        ("欧协联", "28"),
        ("美职联", "26"),
    ]);
    let other = values(&[
        ("网球", "29"),
        ("斯洛克", "30"),
        ("MLB", "38"),
        ("UFC", "32"),
        ("NFL", "25"),
        ("CCTV5", "18"),
    ]);
    // Keep the installed filter keys for saved callers and expose aliases for
    // its actual category IDs so the same choices remain reachable in the UI.
    json!({"1":basketball,"8":football,"29":other,"4":basketball,"23":football,"21":other})
}
impl Kanqiu {
    pub fn new(site: &Value) -> Result<Self> {
        Ok(Self {
            root: base_url(site, "baseUrl", &configured_root(site)?)?,
        })
    }
    fn headers() -> Value {
        json!({"User-Agent":UA})
    }
    fn source_address(&self, value: &str) -> Result<Url> {
        if value.len() > 8192 {
            bail!("Kanqiu 详情地址过长");
        }
        let address = self.root.join(value).context("Kanqiu 详情地址无效")?;
        validate_url(&address)?;
        if address.origin() != self.root.origin() {
            bail!("Kanqiu 详情地址越过源站点");
        }
        Ok(address)
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        if page(params)? != 1 {
            bail!("Kanqiu 安装版分类不提供分页，仅支持第 1 页");
        }
        if params
            .get("extend")
            .is_some_and(|v| !v.is_null() && !v.is_object())
        {
            bail!("Kanqiu extend 必须是对象");
        }
        let tid = params
            .get("tid")
            .or_else(|| params.get("type_id"))
            .context("Kanqiu 分类需要 tid")?;
        if !tid.is_string() && !tid.is_number() {
            bail!("Kanqiu 分类 ID 必须是字符串或数字");
        }
        let tid = text(tid);
        let category = params["extend"]
            .get("cateId")
            .filter(|v| !v.is_null())
            .map(text)
            .unwrap_or(tid);
        category_id(&category)?;
        let address = if category.is_empty() {
            self.root.clone()
        } else {
            self.root.join(&format!("match/{category}/live"))?
        };
        let html = request.text(address, &Self::headers()).await?;
        let document = Html::parse_document(&html);
        if document
            .select(&selector(
                "#challenge-form, #cf-challenge-running, .cf-browser-verification",
            ))
            .next()
            .is_some()
            || document
                .select(&selector("title"))
                .next()
                .map(node_text)
                .is_some_and(|v| v.to_ascii_lowercase().contains("just a moment"))
        {
            bail!("Kanqiu 返回验证页面，不能读取比赛列表");
        }
        let mut rows = Vec::new();
        for entry in document.select(&selector(".list-group-item")) {
            if rows.len() >= MAX_ITEMS {
                bail!("Kanqiu 比赛列表超过项目预算");
            }
            let buttons = entry
                .select(&selector(".btn.btn-primary"))
                .collect::<Vec<_>>();
            let href = buttons
                .first()
                .and_then(|b| b.value().attr("href"))
                .unwrap_or("")
                .replace("play", "source");
            let id = self.source_address(&href)?;
            let name = entry
                .select(&selector(".row.d-none"))
                .map(node_text)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let name = if name.is_empty() {
                node_text(entry)
            } else {
                name
            };
            let pic = entry
                .select(&selector(".col-xs-1"))
                .next()
                .and_then(|n| n.select(&selector("img")).next())
                .and_then(|n| n.value().attr("src"))
                .unwrap_or("");
            let pic = if pic.is_empty() {
                COVER.into()
            } else {
                let pic = self.root.join(pic).context("Kanqiu 图片地址无效")?;
                validate_url(&pic)?;
                pic.to_string()
            };
            let remarks = buttons
                .into_iter()
                .map(node_text)
                .collect::<Vec<_>>()
                .join(" ");
            rows.push(
                json!({"vod_id":id.as_str(),"vod_name":name,"vod_pic":pic,"vod_remarks":remarks}),
            );
        }
        Ok(json!({"page":1,"pagecount":1,"limit":rows.len(),"total":rows.len(),"list":rows}))
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        let address = self.source_address(&id)?;
        if address == self.root {
            bail!("Kanqiu 比赛尚未开始");
        }
        let payload = request.json(address, &Self::headers()).await?;
        let wrapped = payload["data"]
            .as_str()
            .context("Kanqiu 详情缺少编码 data 字符串")?;
        let encoded = wrapped
            .get(
                6..wrapped
                    .len()
                    .checked_sub(2)
                    .context("Kanqiu 编码包装过短")?,
            )
            .context("Kanqiu 编码包装无效")?;
        if encoded.len() > MAX_DECODED * 4 / 3 + 4 {
            bail!("Kanqiu 编码详情超过大小上限");
        }
        let encoded = encoded
            .bytes()
            .filter(|b| !b.is_ascii_whitespace())
            .collect::<Vec<_>>();
        let bytes = STANDARD
            .decode(&encoded)
            .or_else(|_| STANDARD_NO_PAD.decode(&encoded))
            .context("Kanqiu 详情 Base64 无效")?;
        if bytes.len() > MAX_DECODED {
            bail!("Kanqiu 解码详情超过大小上限");
        }
        let decoded: Value =
            serde_json::from_slice(&bytes).context("Kanqiu 解码详情不是合法 JSON")?;
        let links = decoded["links"]
            .as_array()
            .context("Kanqiu 解码详情缺少 links 数组")?;
        if links.len() > MAX_ITEMS {
            bail!("Kanqiu 播放线路超过项目预算");
        }
        let mut episodes = Vec::new();
        for (i, link) in links.iter().enumerate() {
            let url = play_address(link["url"].as_str().context("Kanqiu 线路缺少 URL 字符串")?)?;
            let name = link["name"].as_str().unwrap_or("");
            if name.len() > 1024 {
                bail!("Kanqiu 线路名称超过大小上限");
            }
            let name = name
                .chars()
                .map(|c| {
                    if c.is_control() || matches!(c, '$' | '#' | '|') {
                        ' '
                    } else {
                        c
                    }
                })
                .collect::<String>();
            let name = if name.trim().is_empty() {
                format!("线路{}", i + 1)
            } else {
                name
            };
            episodes.push(format!(
                "{name}${TOKEN}{}",
                URL_SAFE_NO_PAD.encode(url.as_bytes())
            ));
        }
        if episodes.is_empty() {
            bail!("Kanqiu 比赛尚未开始或没有播放线路");
        }
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":"体育直播","vod_play_from":"小米无敌","vod_play_url":episodes.join("#")}]}),
        )
    }
    fn player(params: &Value) -> Result<Value> {
        let id = params["id"].as_str().context("Kanqiu 播放需要字符串 ID")?;
        if id.len() > 128 * 1024 {
            bail!("Kanqiu 播放 ID 过长");
        }
        let url = if let Some(encoded) = id.strip_prefix(TOKEN) {
            let bytes = URL_SAFE_NO_PAD
                .decode(encoded)
                .context("Kanqiu 播放 ID 编码无效")?;
            String::from_utf8(bytes).context("Kanqiu 播放 ID 不是 UTF-8")?
        } else {
            id.replace("***", "#")
        };
        Ok(json!({"parse":1,"url":play_address(&url)?,"header":Self::headers(),"playUrl":""}))
    }
}
impl SourceAdapter for Kanqiu {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" => Ok(
                    json!({"class":[{"type_id":"","type_name":"全部直播"},{"type_id":"4","type_name":"篮球直播"},{"type_id":"23","type_name":"足球直播"},{"type_id":"21","type_name":"其他直播"}],"filters":filters()}),
                ),
                "category" => self.category(params, request).await,
                "detail" => self.detail(params, request).await,
                "player" => Self::player(params),
                _ => bail!("Kanqiu 不支持该能力"),
            }
        })
    }
}
