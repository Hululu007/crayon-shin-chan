// Independently translated from the installed exact Kugou DEX, JAR SHA-256:
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use scraper::{Html, Selector};

pub(super) const DEFAULT_ROOT: &str = "http://mobilecdnbj.kugou.com/api/v3/";
const PLAY_ROOT: &str = "https://m.kugou.com/app/i/";
const FALLBACK_ROOT: &str = "https://www.sq0527.cn/";
const AITING_ROOT: &str = "https://catbox.n13.club/";
const MV_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/117.0.0.0 Safari/537.36";
const MAX_ITEMS: usize = 2048;
const MAX_FIELD: usize = 64 * 1024;
const MAX_RESPONSE: usize = 4 * 1024 * 1024;
const AITING_TOKEN: &str = "aiting:";
const REMARKS: &str = "爱音乐爱生活";
const CONTENT: &str = "花语提醒你:如无法播放请使用影视...";

pub(super) struct Kugou {
    root: Url,
    play: Url,
    fallback: Url,
    aiting: Url,
}

fn opt_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(value) => value.clone(),
        value => value.to_string(),
    }
}
fn bounded(value: &str) -> Result<&str> {
    if value.len() > MAX_FIELD
        || value
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        bail!("Kugou 字段超过预算或含无效字符");
    }
    Ok(value)
}
fn field(value: &Value, key: &str) -> Result<String> {
    let value = opt_string(&value[key]);
    bounded(&value)?;
    Ok(value)
}
fn rows<'a>(value: &'a Value, name: &str) -> Result<&'a [Value]> {
    let values = value
        .as_array()
        .with_context(|| format!("Kugou 响应缺少 {name} 数组"))?;
    if values.len() > MAX_ITEMS {
        bail!("Kugou 数组超过项目预算");
    }
    Ok(values)
}
fn component(value: &str, empty: bool) -> Result<&str> {
    if (!empty && value.is_empty())
        || value.len() > 256
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        bail!("Kugou ID 或音乐标识无效");
    }
    Ok(value)
}
fn episode_name(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '$' | '#' | '|') {
                ' '
            } else {
                c
            }
        })
        .collect()
}
fn media(value: &str) -> Result<String> {
    if value.is_empty()
        || value.len() > MAX_FIELD
        || value.trim() != value
        || value.contains('\\')
        || value.chars().any(char::is_control)
    {
        bail!("Kugou 接口没有返回有效媒体地址");
    }
    let mut address = Url::parse(value).context("Kugou 媒体地址无效")?;
    address.set_fragment(None);
    validate_url(&address)?;
    // Signed media URLs are opaque; validation must not reserialize their octets.
    Ok(value.to_owned())
}
fn playlist(groups: &[Vec<String>]) -> Result<String> {
    let size = groups
        .iter()
        .flat_map(|group| group.iter())
        .try_fold(0usize, |size, item| size.checked_add(item.len() + 3))
        .context("Kugou 播放列表超过大小预算")?;
    if size > MAX_RESPONSE {
        bail!("Kugou 播放列表超过大小预算");
    }
    Ok(groups
        .iter()
        .map(|group| group.join("#"))
        .collect::<Vec<_>>()
        .join("$$$"))
}

impl Kugou {
    pub fn new(site: &Value) -> Result<Self> {
        // The installed class has fixed public endpoints and no ext/init parser.
        Ok(Self {
            root: base_url(site, "baseUrl", DEFAULT_ROOT)?,
            play: base_url(site, "playBaseUrl", PLAY_ROOT)?,
            fallback: base_url(site, "fallbackBaseUrl", FALLBACK_ROOT)?,
            aiting: base_url(site, "aitingBaseUrl", AITING_ROOT)?,
        })
    }
    async fn raw(&self, address: Url, request: &mut Request<'_>) -> Result<(Vec<u8>, String)> {
        // All installed HTTP calls pass a null header map. Subscription cookies
        // and authorization must never follow these fixed public APIs or pages.
        let headers = std::mem::replace(&mut request.headers, json!({}));
        let origin = std::mem::replace(&mut request.header_origin, address.origin());
        let result = request
            .send_bytes(
                address,
                &json!({}),
                reqwest::Method::GET,
                None,
                MAX_RESPONSE,
            )
            .await;
        request.headers = headers;
        request.header_origin = origin;
        result
    }
    async fn api(&self, address: Url, request: &mut Request<'_>) -> Result<Value> {
        let (bytes, _) = self.raw(address, request).await?;
        let value: Value = serde_json::from_slice(&bytes).context("Kugou 接口未返回合法 JSON")?;
        if !value.is_object() {
            bail!("Kugou 接口响应必须是对象");
        }
        Ok(value)
    }
    async fn html(&self, address: Url, request: &mut Request<'_>) -> Result<String> {
        let (bytes, content_type) = self.raw(address, request).await?;
        Ok(crate::http::decode(&bytes, &content_type))
    }
    async fn category(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let page = params
            .get("pg")
            .or_else(|| params.get("page"))
            .map(opt_string)
            .unwrap_or_else(|| "1".into());
        if page.len() > 32 {
            bail!("Kugou 分页参数超过预算");
        }
        let tid = params["tid"].as_str().context("Kugou 分类需要字符串 ID")?;
        if tid.len() > 128 {
            bail!("Kugou 分类 ID 超过预算");
        }
        let accepted: &[&str] = match tid {
            "hot" => &["1", "2"],
            "special" => &["3", "5"],
            "global" => &["4", "2"],
            _ => &[],
        };
        // Integer parsing would change the original exact String.equals("1").
        if page != "1" || accepted.is_empty() {
            return Ok(json!({"list":[]}));
        }
        let mut address = self.root.join("rank/list")?;
        address.query_pairs_mut().extend_pairs([
            ("version", "9108"),
            ("plat", "0"),
            ("showtype", "2"),
            ("parentid", "0"),
            ("apiver", "6"),
            ("area_code", "1"),
            ("withsong", "0"),
            ("with_res_tag", "0"),
        ]);
        let value = self.api(address, request).await?;
        let mut cards = Vec::new();
        for item in rows(&value["data"]["info"], "data.info")? {
            if !item.is_object() || !accepted.contains(&field(item, "classify")?.as_str()) {
                continue;
            }
            let id = field(item, "rankid")?;
            let name = field(item, "rankname")?;
            if id.is_empty() || name.is_empty() {
                continue;
            }
            component(&id, false)?;
            cards.push(json!({"vod_id":format!("kugou_{id}"),"vod_name":name,"vod_pic":field(item,"imgurl")?.replace("{size}","400")}));
        }
        Ok(json!({"list":cards}))
    }
    async fn kugou_detail(&self, id: &str, request: &mut Request<'_>) -> Result<Value> {
        let mut address = self.root.join("rank/song")?;
        address.query_pairs_mut().extend_pairs([
            ("version", "9108"),
            ("ranktype", "0"),
            ("plat", "0"),
            ("pagesize", "200"),
            ("area_code", "1"),
            ("page", "1"),
            ("volid", "35050"),
            ("rankid", id),
            ("with_res_tag", "0"),
        ]);
        let value = self.api(address, request).await?;
        let mut mp3 = Vec::new();
        let mut mv = Vec::new();
        for item in rows(&value["data"]["info"], "data.info")? {
            if !item.is_object() {
                continue;
            }
            let name = episode_name(&field(item, "filename")?);
            let mut hash = field(item, "sqhash")?;
            if hash.is_empty() {
                hash = field(item, "hash")?;
            }
            if !hash.is_empty() {
                component(&hash, false)?;
                let album = field(item, "album_id")?;
                let audio = field(item, "album_audio_id")?;
                component(&album, true)?;
                component(&audio, true)?;
                mp3.push(format!("{name}$kugou-mp3_{hash}_{album}_{audio}"));
            }
            let hash = field(item, "mvhash")?;
            if !hash.is_empty() {
                component(&hash, false)?;
                mv.push(format!("{name}$kugou-mv_{hash}"));
            }
        }
        // An absent hash cannot name a playable song, unlike the DEX's empty token.
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":"酷狗音乐","vod_remarks":REMARKS,"vod_content":CONTENT,"vod_play_from":"MP3$$$MV","vod_play_url":playlist(&[mp3,mv])?}]}),
        )
    }
    async fn aiting_detail(&self, id: &str, request: &mut Request<'_>) -> Result<Value> {
        let mut address = self.aiting.join("yy.php")?;
        address
            .query_pairs_mut()
            .append_pair("ac", "videolist")
            .append_pair("ids", id);
        let value = self.api(address, request).await?;
        let item = rows(&value["list"], "list")?
            .first()
            .filter(|item| item.is_object())
            .context("Kugou 爱听详情缺少首条记录")?;
        let raw = field(item, "vod_play_url")?;
        let mut episodes = Vec::new();
        if !raw.is_empty() {
            for episode in raw.split('#') {
                if episodes.len() >= MAX_ITEMS {
                    bail!("Kugou 爱听剧集超过项目预算");
                }
                let (title, address) = episode
                    .split_once('$')
                    .context("Kugou 爱听播放列表格式无效")?;
                let address = media(address)?;
                episodes.push(format!(
                    "{}{}{}{}",
                    episode_name(title),
                    '$',
                    AITING_TOKEN,
                    URL_SAFE_NO_PAD.encode(address.as_bytes())
                ));
            }
        }
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":field(item,"vod_name")?,"vod_remarks":REMARKS,"vod_content":CONTENT,"vod_play_from":"爱音乐:爱生活","vod_play_url":playlist(&[episodes])?}]}),
        )
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let ids = params["ids"]
            .as_array()
            .context("Kugou 详情需要 ids 数组")?;
        if ids.len() != 1 {
            bail!("Kugou 详情每次需要一个 ID");
        }
        let id = ids[0].as_str().context("Kugou 详情 ID 必须为字符串")?;
        if id.len() > 512 {
            bail!("Kugou 详情 ID 超过预算");
        }
        if let Some(id) = id.strip_prefix("kugou_") {
            self.kugou_detail(component(id, false)?, request).await
        } else if let Some(id) = id.strip_prefix("aiting_") {
            self.aiting_detail(component(id, false)?, request).await
        } else {
            bail!("Kugou 详情 ID 类型无效");
        }
    }
    fn fallback_page(&self, raw: &str) -> Result<Url> {
        bounded(raw)?;
        if raw.is_empty() || raw.chars().any(char::is_control) || raw.contains('\\') {
            bail!("Kugou 匹配页面地址无效");
        }
        let address = self.fallback.join(raw).context("Kugou 匹配页面地址无效")?;
        validate_url(&address)?;
        if address.origin() != self.fallback.origin()
            || !address.path().starts_with(self.fallback.path())
        {
            bail!("Kugou 匹配页面越过源站点");
        }
        Ok(address)
    }
    async fn fallback(&self, value: &Value, request: &mut Request<'_>) -> Result<String> {
        let song = field(value, "songName")?;
        let author = field(value, "author_name")?;
        if song.is_empty() || author.is_empty() {
            bail!("Kugou 付费提示缺少歌曲和歌手，无法匹配公开页面");
        }
        let mut address = self.fallback.join("search")?;
        address.query_pairs_mut().append_pair("ac", &song);
        let html = self.html(address, request).await?;
        let href = {
            let document = Html::parse_document(&html);
            let selector = Selector::parse("ul.mul > li > a").expect("constant Kugou selector");
            let mut matched = None;
            for (index, node) in document.select(&selector).enumerate() {
                if index >= MAX_ITEMS {
                    bail!("Kugou 匹配页面链接超过项目预算");
                }
                let text = node.text().collect::<String>();
                bounded(&text)?;
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                if text.contains(&song) && text.contains(&author) {
                    matched = Some(node.value().attr("href").unwrap_or("").to_owned());
                    break;
                }
            }
            matched.context("Kugou 没有匹配歌曲和歌手的公开页面")?
        };
        let html = self.html(self.fallback_page(&href)?, request).await?;
        let address = {
            let document = Html::parse_document(&html);
            let selector = Selector::parse("#btn-download-mp3").expect("constant Kugou selector");
            document
                .select(&selector)
                .find_map(|node| node.value().attr("href"))
                .unwrap_or("")
                .to_owned()
        };
        media(&address)
    }
    async fn song(&self, hash: &str, request: &mut Request<'_>) -> Result<Value> {
        let mut address = self.play.join("getSongInfo.php")?;
        address
            .query_pairs_mut()
            .append_pair("cmd", "playInfo")
            .append_pair("hash", hash);
        let value = self.api(address, request).await?;
        let address = if field(&value, "error")?.contains("要付费") {
            self.fallback(&value, request).await?
        } else {
            let address = field(&value, "url")?;
            if address.is_empty() {
                let backups = rows(&value["backup_url"], "backup_url")?;
                media(&backups.first().map(opt_string).unwrap_or_default())?
            } else {
                media(&address)?
            }
        };
        Ok(json!({"parse":0,"url":address,"header":""}))
    }
    async fn mv(&self, hash: &str, request: &mut Request<'_>) -> Result<Value> {
        let mut address = self.play.join("mv.php")?;
        address.query_pairs_mut().extend_pairs([
            ("cmd", "100"),
            ("hash", hash),
            ("ismp3", "1"),
            ("ext", "mp4"),
        ]);
        let value = self.api(address, request).await?;
        let data = value["mvdata"]
            .as_object()
            .context("Kugou MV 缺少 mvdata")?;
        // The original checks key presence, not whether the sq URL is usable.
        let item = data
            .get("sq")
            .or_else(|| data.get("le"))
            .context("Kugou MV 没有 sq 或 le 清晰度")?;
        let address = media(&field(item, "downurl")?)?;
        Ok(json!({"parse":0,"url":address,"header":json!({"User-Agent":MV_UA}).to_string()}))
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = params["id"].as_str().context("Kugou 播放需要字符串 ID")?;
        if id.len() > 128 * 1024 {
            bail!("Kugou 播放 ID 超过大小预算");
        }
        if let Some(raw) = id.strip_prefix("kugou-mp3_") {
            let mut parts = raw.split('_');
            let hash = component(parts.next().unwrap_or(""), false)?;
            for _ in 0..2 {
                component(parts.next().unwrap_or(""), true)?;
            }
            if parts.next().is_some() {
                bail!("Kugou MP3 播放标识格式无效");
            }
            self.song(hash, request).await
        } else if let Some(hash) = id.strip_prefix("kugou-mv_") {
            self.mv(component(hash, false)?, request).await
        } else {
            let decoded;
            let address = if let Some(encoded) = id.strip_prefix(AITING_TOKEN) {
                decoded = URL_SAFE_NO_PAD
                    .decode(encoded)
                    .context("Kugou 爱听播放编码无效")?;
                std::str::from_utf8(&decoded).context("Kugou 爱听播放地址不是 UTF-8")?
            } else {
                id.strip_prefix("aiting-")
                    .context("Kugou 播放 ID 类型无效")?
            };
            Ok(json!({"parse":0,"url":media(address)?,"header":""}))
        }
    }
}
impl SourceAdapter for Kugou {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" => Ok(
                    json!({"class":[{"type_id":"hot","type_name":"热门榜"},{"type_id":"special","type_name":"特色榜"},{"type_id":"global","type_name":"全球榜"}]}),
                ),
                "category" => self.category(params, request).await,
                "detail" => self.detail(params, request).await,
                "player" => self.player(params, request).await,
                _ => bail!("Kugou 不支持该能力"),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn exhausted_http_budget_sends_nothing_and_restores_the_original_request_headers() {
        let calls = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}/", listener.local_addr().unwrap());
        let app = axum::Router::new().fallback(axum::routing::get({
            let calls = calls.clone();
            move || {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    axum::Json(json!({"data":{"info":[]}}))
                }
            }
        }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let original = json!({"Cookie":"unit-private-cookie","Authorization":"unit-private-auth"});
        let site = json!({"spiderClass":"com.github.catvod.spider.Kugou","header":original,"native":{"baseUrl":root}});
        let cancel = CancellationToken::new();
        let source = Kugou::new(&site).unwrap();
        let mut request = Request::new(&site, 2.0, &cancel).unwrap();
        let origin = request.header_origin.clone();
        request.remaining = 0;
        let error = source
            .category(&json!({"tid":"hot","pg":"1"}), &mut request)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("预算"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(request.headers, original);
        assert_eq!(request.header_origin, origin);
        request.remaining = 1;
        assert_eq!(
            source
                .category(&json!({"tid":"hot","pg":"1"}), &mut request)
                .await
                .unwrap(),
            json!({"list":[]})
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(request.remaining, 0);
        assert_eq!(request.headers, original);
        assert_eq!(request.header_origin, origin);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
    }
}
