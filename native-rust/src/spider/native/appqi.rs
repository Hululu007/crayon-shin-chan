// Independent Rust implementation of protocol facts from the installed AppQi DEX.
// Cached artifact SHA-256: e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
// The installed four-field pipe variant differs from the later JSON-ext source:
// https://github.com/bzw1204/squirrel/blob/b4e0c11891cdb0bed555a2d5ea00d22e532cc6d9/pkg/spider/参考/AppQi.java
use super::*;
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};

const MAX_ITEMS: usize = 20_000;
const MAX_ID_BYTES: usize = 64 * 1024;
const MAX_PUBLICATION_BYTES: usize = 64 * 1024;

pub(super) fn config(site: &Value) -> Result<Value> {
    let raw = site["ext"]
        .as_str()
        .context("AppQi 安装版 ext 需要 地址|密钥|可选UA 字符串")?;
    if raw.len() > 64 * 1024 {
        bail!("AppQi ext 超过大小上限");
    }
    let parts = raw.split('|').collect::<Vec<_>>();
    if !(2..=3).contains(&parts.len()) || parts[0].trim().is_empty() {
        bail!("AppQi pipe ext 需要地址、密钥和可选 UA");
    }
    if parts[1].len() != 16 {
        bail!("AppQi AES 密钥长度必须为 16 字节，IV 与密钥相同");
    }
    let address = Url::parse(parts[0].trim()).context("AppQi 源地址格式无效")?;
    validate_url(&address)?;
    let ua = parts
        .get(2)
        .copied()
        .filter(|value| !value.is_empty())
        .unwrap_or("okhttp/3.14.9");
    if ua.len() > 4096 || ua.contains(['\r', '\n']) {
        bail!("AppQi User-Agent 无效或过长");
    }
    Ok(json!({"url":parts[0].trim(),"dataKey":parts[1],"ua":ua}))
}

pub(super) struct AppQi {
    root: Mutex<Option<Url>>,
    discovery: Option<Url>,
    key: [u8; 16],
    ua: String,
}
impl AppQi {
    pub fn new(site: &Value) -> Result<Self> {
        let ext = config(site)?;
        let configured = s(&ext, "url");
        let override_base = s(&site["native"], "baseUrl");
        let (root, discovery) = if !override_base.is_empty() {
            (Some(Self::root_url(&override_base)?), None)
        } else if configured.bytes().filter(|byte| *byte == b'/').count() > 2 {
            (
                None,
                Some(Url::parse(&configured).context("AppQi 发布地址无效")?),
            )
        } else {
            (Some(Self::root_url(&configured)?), None)
        };
        let key = s(&ext, "dataKey")
            .into_bytes()
            .try_into()
            .map_err(|_| anyhow::anyhow!("AppQi AES 密钥长度无效"))?;
        Ok(Self {
            root: Mutex::new(root),
            discovery,
            key,
            ua: s(&ext, "ua"),
        })
    }
    fn root_url(raw: &str) -> Result<Url> {
        let mut address = Url::parse(raw).context("AppQi 源根地址格式无效")?;
        validate_url(&address)?;
        if address.query().is_some() {
            bail!("AppQi 源根地址不能带查询参数");
        }
        if !address.path().ends_with('/') {
            address.set_path(&format!("{}/", address.path()));
        }
        Ok(address)
    }
    async fn base(&self, request: &mut Request<'_>) -> Result<Url> {
        let mut root = self.root.lock().await;
        if let Some(root) = root.as_ref() {
            return Ok(root.clone());
        }
        let discovery = self.discovery.clone().context("AppQi 没有发布地址")?;
        let inherited = std::mem::replace(&mut request.headers, json!({}));
        let discovered = async {
            let (body, _) = request
                .send_bytes(
                    discovery,
                    &json!({"User-Agent":self.ua}),
                    reqwest::Method::GET,
                    None,
                    MAX_PUBLICATION_BYTES,
                )
                .await?;
            let body = std::str::from_utf8(&body).context("AppQi 发布页不是 UTF-8")?;
            let first = body
                .lines()
                .next()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .context("AppQi 发布页首行为空")?;
            Self::root_url(first).context("AppQi 发布页首行不是有效源根地址")
        }
        .await;
        request.headers = inherited;
        let address = discovered?;
        *root = Some(address.clone());
        Ok(address)
    }
    fn encrypt(&self, plain: &str) -> String {
        STANDARD.encode(
            cbc::Encryptor::<aes::Aes128>::new((&self.key).into(), (&self.key).into())
                .encrypt_padded_vec_mut::<Pkcs7>(plain.as_bytes()),
        )
    }
    fn decrypt(&self, encoded: &str) -> Result<String> {
        let bytes = STANDARD
            .decode(encoded)
            .context("AppQi AES 密文不是 Base64")?;
        if bytes.is_empty() || !bytes.len().is_multiple_of(16) {
            bail!("AppQi AES 密文长度无效");
        }
        let plain = cbc::Decryptor::<aes::Aes128>::new((&self.key).into(), (&self.key).into())
            .decrypt_padded_vec_mut::<Pkcs7>(&bytes)
            .map_err(|_| anyhow::anyhow!("AppQi AES 解密或填充校验失败"))?;
        String::from_utf8(plain).context("AppQi AES 明文不是 UTF-8")
    }
    fn decode_envelope(&self, envelope: Value) -> Result<Value> {
        let encoded = envelope["data"]
            .as_str()
            .filter(|value| !value.is_empty())
            .context("AppQi 接口缺少加密 data")?;
        serde_json::from_str(&self.decrypt(encoded)?).context("AppQi 解密响应不是合法 JSON")
    }
    async fn api(
        &self,
        base: &Url,
        endpoint: &str,
        page: Option<usize>,
        body: &Value,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let mut address = base.join(&format!("api.php/qijiappapi.index/{endpoint}"))?;
        if let Some(page) = page {
            address
                .query_pairs_mut()
                .append_pair("page", &page.to_string());
        }
        let (bytes, _) = request
            .send_bytes(
                address,
                &json!({"User-Agent":self.ua}),
                reqwest::Method::POST,
                // The installed merge/m/d raw-string overload creates a JSON RequestBody.
                Some((serde_json::to_vec(body)?, "application/json; charset=utf-8")),
                MAX_RESPONSE_BYTES,
            )
            .await?;
        self.decode_envelope(serde_json::from_slice(&bytes).context("AppQi 接口未返回合法 JSON")?)
    }
    fn list(data: &Value, field: &str) -> Result<Vec<Value>> {
        let items = data[field].as_array().context("AppQi 响应缺少视频列表")?;
        if items.len() > MAX_ITEMS {
            bail!("AppQi 视频列表超过预算");
        }
        items.iter().map(|row|{
            let id=s(row,"vod_id");let name=s(row,"vod_name");
            if id.is_empty()||name.is_empty(){bail!("AppQi 视频条目缺少 ID 或标题");}
            Ok(json!({"vod_id":id,"vod_name":name,"vod_pic":s(row,"vod_pic"),"vod_remarks":s(row,"vod_remarks")}))
        }).collect()
    }
    async fn home(&self, base: &Url, method: &str, request: &mut Request<'_>) -> Result<Value> {
        let data = self
            .api(base, "initV120", None, &json!({}), request)
            .await?;
        let mut out = json!({"list":Self::list(&data,"recommend_list")?});
        if method == "homeVideo" {
            return Ok(out);
        }
        let types = data["type_list"].as_array().context("AppQi 首页缺少分类")?;
        if types.len() > 512 {
            bail!("AppQi 分类超过预算");
        }
        let classes = types
            .iter()
            .map(|row| {
                let id = s(row, "type_id");
                let name = s(row, "type_name");
                if id.is_empty() || name.is_empty() {
                    bail!("AppQi 分类缺少标识或名称");
                }
                Ok(json!({"type_id":id,"type_name":name}))
            })
            .collect::<Result<Vec<_>>>()?;
        if classes.is_empty() {
            bail!("AppQi 首页没有可用分类");
        }
        out["class"] = json!(classes);
        Ok(out)
    }
    async fn detail(&self, base: &Url, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        let data = self
            .api(base, "vodDetail", None, &json!({"vod_id":id}), request)
            .await?;
        let metadata = data["vod"].as_object().context("AppQi 详情缺少 vod 对象")?;
        let mut vod = serde_json::Map::new();
        for field in [
            "vod_name",
            "vod_pic",
            "vod_remarks",
            "vod_content",
            "vod_actor",
            "vod_director",
            "vod_class",
            "vod_year",
            "vod_area",
            "vod_lang",
        ] {
            vod.insert(
                field.to_owned(),
                json!(metadata.get(field).map(text).unwrap_or_default()),
            );
        }
        if vod
            .get("vod_name")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            bail!("AppQi 详情没有标题");
        }
        vod.insert("vod_id".to_owned(), json!(id));
        let groups = data["vod_play_list"]
            .as_array()
            .context("AppQi 详情缺少播放线路")?;
        if groups.is_empty() || groups.len() > 128 {
            bail!("AppQi 播放线路为空或超过预算");
        }
        let mut names = Vec::new();
        let mut lines = Vec::new();
        let mut count = 0;
        for group in groups {
            let original = s(&group["player_info"], "show");
            if original.is_empty() || original.contains("$$$") {
                bail!("AppQi 播放线路名称无效");
            }
            let mut name = original.clone();
            let mut suffix = 1;
            while names.contains(&name) {
                name = format!("{original}+{suffix}");
                suffix += 1;
            }
            let items = group["urls"].as_array().context("AppQi 播放线路缺少剧集")?;
            if items.is_empty() || items.len().saturating_add(count) > MAX_ITEMS {
                bail!("AppQi 剧集为空或超过预算");
            }
            let mut episodes = Vec::new();
            for item in items {
                count += 1;
                let episode = s(item, "name");
                let url = s(item, "url");
                let parser = s(item, "parse_api_url");
                let parser = if parser.starts_with("http://") || parser.starts_with("https://") {
                    parser
                } else {
                    String::new()
                };
                if episode.is_empty()
                    || episode.contains(['#', '$'])
                    || (url.is_empty() && parser.is_empty())
                {
                    bail!("AppQi 剧集缺少名称或播放地址");
                }
                let payload = json!({"url":url,"parser":parser,"parse_api":s(&group["player_info"],"parse"),"token":s(item,"token"),"vod_name":vod["vod_name"],"nid":s(item,"nid")});
                let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload)?);
                if encoded.len() + 6 > MAX_ID_BYTES {
                    bail!("AppQi 播放标识超过大小预算");
                }
                episodes.push(format!("{episode}$appqi:{encoded}"));
            }
            names.push(name);
            lines.push(episodes.join("#"));
        }
        vod.insert("vod_play_from".to_owned(), json!(names.join("$$$")));
        vod.insert("vod_play_url".to_owned(), json!(lines.join("$$$")));
        Ok(json!({"list":[vod]}))
    }
    fn is_media(raw: &str) -> bool {
        Url::parse(raw).ok().is_some_and(|address| {
            [".mp4", ".m3u8", ".mkv"]
                .iter()
                .any(|ext| address.path().to_ascii_lowercase().ends_with(ext))
        })
    }
    fn play_result(&self, raw: &str) -> Result<Value> {
        if raw.is_empty() {
            bail!("AppQi 播放响应缺少媒体 URL");
        }
        Ok(json!({"parse":0,"url":http_media(raw)?,"header":{"User-Agent":self.ua}}))
    }
    async fn parser(&self, base: &Url, raw: &str, request: &mut Request<'_>) -> Result<Value> {
        let address = Url::parse(raw).context("AppQi 解析地址无效")?;
        validate_url(&address)?;
        // The installed player's media branch also applies to parse_api_url.
        if Self::is_media(raw) && !raw.contains("?url=") && !raw.contains("?key=") {
            return self.play_result(raw);
        }
        if address.origin() != base.origin() {
            bail!("AppQi 外部解析协议尚未原生实现；拒绝远程解析兜底");
        }
        let inherited = std::mem::replace(&mut request.headers, json!({}));
        let body = request.text(address, &json!({"User-Agent":self.ua})).await;
        request.headers = inherited;
        let body = body?;
        let resolved = if body.trim_start().starts_with('{') {
            let parsed: Value = serde_json::from_str(&body).context("AppQi 解析接口 JSON 无效")?;
            let direct = s(&parsed, "url");
            if direct.is_empty() {
                s(&parsed["data"], "url")
            } else {
                direct
            }
        } else {
            let pattern = regex::Regex::new(r#""url"\s*:\s*("(?:\\.|[^"\\])*")"#)?;
            let matched = pattern
                .captures(&body)
                .context("AppQi 解析页面没有已知 URL 字段")?;
            serde_json::from_str::<String>(&matched[1]).context("AppQi 解析页面 URL 无效")?
        };
        self.play_result(&resolved)
    }
    async fn player(&self, base: &Url, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = s(params, "id");
        if id.is_empty() || id.len() > MAX_ID_BYTES {
            bail!("AppQi 播放标识为空或过长");
        }
        let payload = if let Some(encoded) = id.strip_prefix("appqi:") {
            serde_json::from_slice::<Value>(
                &URL_SAFE_NO_PAD
                    .decode(encoded)
                    .context("AppQi 播放标识不是 Base64")?,
            )
            .context("AppQi 播放标识不是 JSON")?
        } else {
            let mut fields = id.split('|');
            let raw = fields.next().unwrap_or_default();
            let title = fields.next().unwrap_or_default();
            let index = fields.next().unwrap_or_default();
            if raw.starts_with("http://") || raw.starts_with("https://") {
                json!({"url":raw,"parser":if Self::is_media(raw) { "" } else { raw },"vod_name":title,"nid":index})
            } else {
                let (prefix, token) = raw
                    .rsplit_once("&token=")
                    .context("AppQi 旧播放标识缺少 token 字段")?;
                let (parse, url) = prefix
                    .strip_prefix("parse_api=")
                    .context("AppQi 旧播放标识无效")?
                    .rsplit_once("&url=")
                    .context("AppQi 旧播放标识缺少 URL")?;
                json!({"url":self.decrypt(url)?,"parse_api":parse,"token":token,"vod_name":title,"nid":index})
            }
        };
        if !payload.is_object() {
            bail!("AppQi 播放标识需要对象");
        }
        let mut played = self.resolve_player(base, &payload, request).await?;
        let title = s(&payload, "vod_name");
        if !title.is_empty() {
            played["sourceDanmaku"] =
                json!({"kind":"match","title":title,"index":s(&payload,"nid"),"vodUrl":""});
        }
        Ok(played)
    }
    async fn resolve_player(
        &self,
        base: &Url,
        payload: &Value,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let url = s(payload, "url");
        let parser = s(payload, "parser");
        if !parser.is_empty() {
            return self.parser(base, &parser, request).await;
        }
        if Self::is_media(&url) {
            return self.play_result(&url);
        }
        if url.is_empty() {
            bail!("AppQi 播放标识没有 URL");
        }
        let parse = s(payload, "parse_api");
        if parse.starts_with("http://") || parse.starts_with("https://") {
            // The installed eduAesDecode branch substitutes the decrypted URL
            // before calling the source-owned static JSON endpoint.
            return self
                .parser(base, &format!("{parse}&url={url}"), request)
                .await;
        }
        let form = vec![
            ("parse_api".to_owned(), parse),
            ("url".to_owned(), self.encrypt(&url)),
            ("token".to_owned(), s(payload, "token")),
        ];
        let envelope = request
            .post_form(
                base.join("api.php/qijiappapi.index/vodParse")?,
                &json!({"User-Agent":self.ua}),
                &form,
            )
            .await?;
        let data = self.decode_envelope(envelope)?;
        let parsed: Value = serde_json::from_str(
            data["json"]
                .as_str()
                .context("AppQi vodParse 缺少 json 字符串")?,
        )
        .context("AppQi vodParse json 字段无效")?;
        self.play_result(&s(&parsed, "url"))
    }
}
impl SourceAdapter for AppQi {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            if method == "search" && page(params)? != 1 {
                bail!("AppQi 安装版搜索没有已验证的分页协议");
            }
            let base = self.base(request).await?;
            if request.header_origin != base.origin() {
                request.headers = json!({});
            }
            request.header_origin = base.origin();
            match method {
                "home" | "homeVideo" => self.home(&base, method, request).await,
                "detail" => self.detail(&base, params, request).await,
                "player" => self.player(&base, params, request).await,
                "category" => {
                    let tid = s(params, "tid");
                    if tid.is_empty() || tid.len() > 256 {
                        bail!("AppQi 分类标识为空或过长");
                    }
                    let pg = page(params)?;
                    let data = self
                        .api(
                            &base,
                            "typeFilterVodList",
                            Some(pg),
                            &json!({"type_id":tid}),
                            request,
                        )
                        .await?;
                    Ok(json!({"list":Self::list(&data,"recommend_list")?}))
                }
                "search" => {
                    let key = s(params, "key");
                    if key.is_empty() || key.len() > 2048 {
                        bail!("AppQi 搜索词为空或过长");
                    }
                    let data = self
                        .api(
                            &base,
                            "searchList",
                            None,
                            &json!({"type_id":0,"keywords":key,"page":1}),
                            request,
                        )
                        .await?;
                    Ok(json!({"list":Self::list(&data,"search_list")?}))
                }
                _ => bail!("AppQi 不支持该能力"),
            }
        })
    }
}
