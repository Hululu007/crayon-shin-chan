// Protocol facts only; this is an independent Rust implementation.
// https://github.com/bzw1204/squirrel/blob/b4e0c11891cdb0bed555a2d5ea00d22e532cc6d9/pkg/spider/参考/AppGet.java
// AES-CBC/PKCS7 and configuration aliases are corroborated by the exact AppGet class:
// https://github.com/gcd888/kele/blob/71adbe4d48b20933fab94bcf510553419f389502/src/ysc/diy/摸鱼儿/readable_sources/com/github/catvod/spider/AppGet.java
use super::*;
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_ITEMS: usize = 20_000;

pub(super) fn config(site: &Value) -> Result<Value> {
    if site["ext"].is_object() {
        if site["ext"].to_string().len() > 64 * 1024 {
            bail!("AppGet ext 超过大小上限");
        }
        return Ok(site["ext"].clone());
    }
    let raw = s(site, "ext");
    if raw.len() > 64 * 1024 {
        bail!("AppGet ext 超过大小上限");
    }
    let raw = raw.trim();
    if raw.starts_with("http://") || raw.starts_with("https://") {
        let mut fields = raw.split('|');
        let address = fields.next().unwrap_or_default().trim();
        let key = fields.next().unwrap_or_default().trim();
        if address.is_empty() || key.is_empty() || fields.next().is_some() {
            bail!("AppGet pipe ext 需要且仅支持 地址|密钥 两个字段");
        }
        return Ok(json!({"url":address,"dataKey":key}));
    }
    let value: Value = serde_json::from_str(raw).context("AppGet ext 需要 JSON 对象")?;
    if !value.is_object() {
        bail!("AppGet ext 需要 JSON 对象");
    }
    Ok(value)
}
fn configured(ext: &Value, keys: &[&str]) -> String {
    keys.iter()
        .map(|key| s(ext, key))
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

pub(super) struct AppGet {
    root: Mutex<Option<Url>>,
    discovery: Option<(Url, bool)>,
    key: Vec<u8>,
    iv: Vec<u8>,
    device: String,
    version: String,
    ua: String,
    token: String,
}
impl AppGet {
    pub fn new(site: &Value) -> Result<Self> {
        let ext = config(site)?;
        // The host/key/get_type Python implementation is a different protocol;
        // aliases here come from the Java AppGet reference above.
        for field in ["get_type", "path", "user_name", "password"] {
            if !ext[field].is_null() && !s(&ext, field).is_empty() {
                bail!("AppGet 当前原生协议不支持该配置分支");
            }
        }
        if !s(&ext, "api").is_empty() && s(&ext, "api") != "1" {
            bail!("AppGet 当前原生协议仅支持 getappapi.index 分支");
        }
        if !s(&ext, "init").is_empty()
            && !["V119", "v119", "initV119"].contains(&s(&ext, "init").as_str())
        {
            bail!("AppGet 当前原生协议仅支持 initV119");
        }
        if !s(&ext, "search").is_empty() && s(&ext, "search") != "searchList" {
            bail!("AppGet 当前原生协议不支持自定义搜索协议");
        }
        let key = configured(&ext, &["dataKey", "datakey", "key"]).into_bytes();
        let mut iv = configured(&ext, &["dataIv", "dataiv", "iv"]).into_bytes();
        if iv.is_empty() {
            iv = key.clone();
        }
        if ![16, 24, 32].contains(&key.len()) {
            bail!("AppGet AES 密钥长度必须为 16、24 或 32 字节");
        }
        if iv.len() != 16 {
            bail!("AppGet AES IV 长度必须为 16 字节");
        }
        let override_base = s(&site["native"], "baseUrl");
        let raw = if override_base.is_empty() {
            configured(&ext, &["url", "host"])
        } else {
            override_base
        };
        let pool = Url::parse(&raw)
            .ok()
            .filter(|address| address.path().ends_with(".txt"));
        let (root, discovery) = if let Some(address) = pool {
            validate_url(&address)?;
            (None, Some((address, false)))
        } else if raw.is_empty() {
            let address =
                Url::parse(&s(&ext, "site")).context("AppGet 缺少 url 或有效 site 发布地址")?;
            validate_url(&address)?;
            (None, Some((address, true)))
        } else {
            (Some(Self::root_url(&raw)?), None)
        };
        let ua = s(&ext, "ua");
        Ok(Self {
            root: Mutex::new(root),
            discovery,
            key,
            iv,
            device: configured(&ext, &["deviceId", "deviceid"]),
            version: s(&ext, "version"),
            ua: if ua.is_empty() {
                "okhttp/3.14.9".to_owned()
            } else {
                ua
            },
            token: s(&ext, "token"),
        })
    }
    fn root_url(raw: &str) -> Result<Url> {
        let mut url = Url::parse(raw).context("AppGet 源地址格式无效")?;
        validate_url(&url)?;
        if url.query().is_some() {
            bail!("AppGet 源根地址不能带查询参数");
        }
        if !url.path().ends_with('/') {
            url.set_path(&format!("{}/", url.path()));
        }
        Ok(url)
    }
    async fn base(&self, request: &mut Request<'_>) -> Result<Url> {
        let mut root = self.root.lock().await;
        if let Some(root) = root.as_ref() {
            return Ok(root.clone());
        }
        let (discovery, probe) = self.discovery.clone().context("AppGet 没有发布地址")?;
        let inherited = std::mem::replace(&mut request.headers, json!({}));
        let discovered = async {
            let body = request
                .text(discovery, &json!({"User-Agent":self.ua}))
                .await?;
            let candidates = body
                .lines()
                .map(str::trim)
                .filter(|line| line.starts_with("http://") || line.starts_with("https://"))
                .collect::<Vec<_>>();
            if candidates.len() > 32 {
                bail!("AppGet 发布地址候选超过预算");
            }
            for candidate in candidates {
                let address = Self::root_url(candidate)?;
                if !probe
                    || request
                        .probe_head(address.clone(), &json!({"User-Agent":self.ua}))
                        .await?
                {
                    return Ok(address);
                }
            }
            bail!("AppGet 发布页没有可用源端点")
        }
        .await;
        request.headers = inherited;
        let address = discovered?;
        *root = Some(address.clone());
        Ok(address)
    }
    fn encrypt(&self, plain: &str) -> Result<String> {
        let bytes = match self.key.len() {
            16 => cbc::Encryptor::<aes::Aes128>::new_from_slices(&self.key, &self.iv)
                .expect("validated sizes")
                .encrypt_padded_vec_mut::<Pkcs7>(plain.as_bytes()),
            24 => cbc::Encryptor::<aes::Aes192>::new_from_slices(&self.key, &self.iv)
                .expect("validated sizes")
                .encrypt_padded_vec_mut::<Pkcs7>(plain.as_bytes()),
            32 => cbc::Encryptor::<aes::Aes256>::new_from_slices(&self.key, &self.iv)
                .expect("validated sizes")
                .encrypt_padded_vec_mut::<Pkcs7>(plain.as_bytes()),
            _ => bail!("AppGet AES 密钥长度无效"),
        };
        Ok(STANDARD.encode(bytes))
    }
    fn decrypt(&self, encoded: &str) -> Result<String> {
        let bytes = STANDARD
            .decode(encoded)
            .context("AppGet AES 密文不是 Base64")?;
        if bytes.is_empty() || !bytes.len().is_multiple_of(16) {
            bail!("AppGet AES 密文长度无效");
        }
        let plain = match self.key.len() {
            16 => cbc::Decryptor::<aes::Aes128>::new_from_slices(&self.key, &self.iv)
                .expect("validated sizes")
                .decrypt_padded_vec_mut::<Pkcs7>(&bytes),
            24 => cbc::Decryptor::<aes::Aes192>::new_from_slices(&self.key, &self.iv)
                .expect("validated sizes")
                .decrypt_padded_vec_mut::<Pkcs7>(&bytes),
            32 => cbc::Decryptor::<aes::Aes256>::new_from_slices(&self.key, &self.iv)
                .expect("validated sizes")
                .decrypt_padded_vec_mut::<Pkcs7>(&bytes),
            _ => bail!("AppGet AES 密钥长度无效"),
        }
        .map_err(|_| anyhow::anyhow!("AppGet AES 解密或填充校验失败"))?;
        String::from_utf8(plain).context("AppGet AES 明文不是 UTF-8")
    }
    fn headers(&self) -> Result<Value> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("系统时间早于 Unix epoch")?
            .as_secs()
            .to_string();
        let mut headers = json!({"User-Agent":self.ua,"app-user-device-id":self.device,"app-version-code":self.version,"app-api-verify-time":now,"app-ui-mode":"light"});
        if !self.token.is_empty() {
            headers["app-user-token"] = json!(self.token);
        }
        headers["app-api-verify-sign"] = json!(self.encrypt(&now)?);
        Ok(headers)
    }
    fn decode_envelope(&self, envelope: Value) -> Result<Value> {
        let encoded = envelope["data"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("AppGet 接口缺少加密 data")?;
        let plain = self.decrypt(encoded)?;
        serde_json::from_str(&plain).context("AppGet 解密响应不是合法 JSON")
    }
    async fn api(
        &self,
        base: &Url,
        endpoint: &str,
        query: Option<usize>,
        body: &Value,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let mut url = base.join(&format!("api.php/getappapi.index/{endpoint}"))?;
        if let Some(page) = query {
            url.query_pairs_mut().append_pair("page", &page.to_string());
        }
        let (bytes, _) = request
            .send_bytes(
                url,
                &self.headers()?,
                reqwest::Method::POST,
                // OkHttp 3.14.9's BridgeInterceptor uses RequestBody.contentType(),
                // overriding the Java call site's explicit form header on JSON APIs.
                Some((serde_json::to_vec(body)?, "application/json; charset=utf-8")),
                MAX_RESPONSE_BYTES,
            )
            .await?;
        let envelope = serde_json::from_slice(&bytes).context("AppGet 接口未返回合法 JSON")?;
        self.decode_envelope(envelope)
    }
    fn list(data: &Value, field: &str) -> Result<Vec<Value>> {
        let items = data[field].as_array().context("AppGet 响应缺少视频列表")?;
        if items.len() > MAX_ITEMS {
            bail!("AppGet 视频列表超过预算");
        }
        items.iter().map(|row|{
            let id=s(row,"vod_id");let name=s(row,"vod_name");
            if id.is_empty()||name.is_empty(){bail!("AppGet 视频条目缺少 ID 或标题");}
            Ok(json!({"vod_id":id,"vod_name":name,"vod_pic":s(row,"vod_pic"),"vod_remarks":s(row,"vod_remarks")}))
        }).collect()
    }
    async fn home(
        &self,
        base: &Url,
        method: &str,
        params: &Value,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let data = self
            .api(base, "initV119", None, &json!({}), request)
            .await?;
        let list = Self::list(&data, "recommend_list")?;
        let mut out = json!({"list":list});
        if method == "homeVideo" {
            return Ok(out);
        }
        let types = data["type_list"]
            .as_array()
            .context("AppGet 首页缺少分类")?;
        if types.len() > 512 {
            bail!("AppGet 分类超过预算");
        }
        let mut classes = Vec::new();
        let mut filters = serde_json::Map::new();
        for item in types {
            let id = s(item, "type_id");
            let name = s(item, "type_name");
            if name.contains("正版QQ群") || ["伦理", "福利", "小影院"].contains(&name.as_str())
            {
                continue;
            }
            if id.is_empty() || name.is_empty() {
                bail!("AppGet 分类缺少标识或名称");
            }
            classes.push(json!({"type_id":id,"type_name":name}));
            if params["filter"] == false {
                continue;
            }
            let mut options = Vec::new();
            if let Some(groups) = item["filter_type_list"].as_array() {
                for group in groups {
                    let key = s(group, "name");
                    let (key, name) = match key.as_str() {
                        "class" => ("class", "类型"),
                        "area" => ("area", "地区"),
                        "lang" => ("lang", "语言"),
                        "year" => ("year", "年份"),
                        "sort" => ("by", "排序"),
                        _ => continue,
                    };
                    let values = group["list"].as_array().context("AppGet 筛选项缺少列表")?;
                    if values.len() > 4096 {
                        bail!("AppGet 筛选值超过预算");
                    }
                    let values = values
                        .iter()
                        .map(|v| {
                            let v = text(v);
                            json!({"n":v,"v":v})
                        })
                        .collect::<Vec<_>>();
                    options.push(json!({"key":key,"name":name,"value":values}));
                }
            }
            filters.insert(id, json!(options));
        }
        if classes.is_empty() {
            bail!("AppGet 首页没有可用分类");
        }
        out["class"] = json!(classes);
        if params["filter"] != false {
            out["filters"] = Value::Object(filters);
        }
        Ok(out)
    }
    async fn detail(&self, base: &Url, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        let data = self
            .api(base, "vodDetail", None, &json!({"vod_id":id}), request)
            .await?;
        let metadata = data["vod"]
            .as_object()
            .context("AppGet 详情缺少 vod 对象")?;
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
        if s(&Value::Object(vod.clone()), "vod_name").is_empty() {
            bail!("AppGet 详情没有标题");
        }
        vod.insert("vod_id".to_owned(), json!(id));
        let groups = data["vod_play_list"]
            .as_array()
            .context("AppGet 详情缺少播放线路")?;
        if groups.is_empty() || groups.len() > 128 {
            bail!("AppGet 播放线路为空或超过预算");
        }
        let mut names = Vec::new();
        let mut lines = Vec::new();
        let mut count = 0;
        for group in groups {
            let name = s(&group["player_info"], "show");
            if name.is_empty() || name.contains("$$$") {
                bail!("AppGet 播放线路名称无效");
            }
            let urls = group["urls"]
                .as_array()
                .context("AppGet 播放线路缺少剧集")?;
            let mut episodes = Vec::new();
            for item in urls {
                count += 1;
                if count > MAX_ITEMS {
                    bail!("AppGet 剧集超过预算");
                }
                let name = s(item, "name");
                let url = s(item, "url");
                let parser = s(item, "parse_api_url");
                let parser = if parser.starts_with("http://") || parser.starts_with("https://") {
                    parser
                } else {
                    String::new()
                };
                if name.is_empty()
                    || name.contains(['#', '$'])
                    || (url.is_empty() && parser.is_empty())
                {
                    bail!("AppGet 剧集缺少名称或播放地址");
                }
                let payload = json!({"url":url,"parser":parser,"parse_api":s(&group["player_info"],"parse"),"token":s(item,"token")});
                let id = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload)?);
                episodes.push(format!("{name}$appget:{id}"));
            }
            if episodes.is_empty() {
                bail!("AppGet 播放线路没有剧集");
            }
            names.push(name);
            lines.push(episodes.join("#"));
        }
        vod.insert("vod_play_from".to_owned(), json!(names.join("$$$")));
        vod.insert("vod_play_url".to_owned(), json!(lines.join("$$$")));
        Ok(json!({"list":[vod]}))
    }
    fn is_media(raw: &str) -> bool {
        Url::parse(raw).ok().is_some_and(|url| {
            [".m3u8", ".mp4", ".mkv"]
                .iter()
                .any(|ext| url.path().to_ascii_lowercase().ends_with(ext))
        })
    }
    fn play_result(&self, raw: &str) -> Result<Value> {
        Ok(json!({"parse":0,"url":http_media(raw)?,"header":{"User-Agent":self.ua}}))
    }
    async fn parser(&self, base: &Url, raw: &str, request: &mut Request<'_>) -> Result<Value> {
        let url = Url::parse(raw).context("AppGet 解析地址无效")?;
        validate_url(&url)?;
        if Self::is_media(raw) {
            return self.play_result(raw);
        }
        if url.origin() != base.origin() {
            bail!("AppGet 外部解析协议尚未原生实现；拒绝远程解析兜底");
        }
        // No subscription token or app/device headers leave the source API endpoints.
        let inherited = std::mem::replace(&mut request.headers, json!({}));
        let html = request.text(url, &json!({"User-Agent":self.ua})).await;
        request.headers = inherited;
        let html = html?;
        let resolved = if html.trim_start().starts_with('{') {
            let parsed: Value = serde_json::from_str(&html).context("AppGet 解析接口 JSON 无效")?;
            let direct = s(&parsed, "url");
            if direct.is_empty() {
                s(&parsed["data"], "url")
            } else {
                direct
            }
        } else {
            let pattern = regex::Regex::new(r#""url"\s*:\s*("(?:\\.|[^"\\])*")"#)?;
            let matched = pattern
                .captures(&html)
                .context("AppGet 解析页面没有已知 URL 字段")?;
            serde_json::from_str::<String>(&matched[1]).context("AppGet 解析页面 URL 无效")?
        };
        self.play_result(&resolved)
    }
    async fn player(&self, base: &Url, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = s(params, "id");
        if id.is_empty() || id.len() > 64 * 1024 {
            bail!("AppGet 播放标识为空或过长");
        }
        let payload = if let Some(encoded) = id.strip_prefix("appget:") {
            serde_json::from_slice::<Value>(
                &URL_SAFE_NO_PAD
                    .decode(encoded)
                    .context("AppGet 播放标识不是 Base64")?,
            )
            .context("AppGet 播放标识不是 JSON")?
        } else {
            let raw = id.split('|').next().unwrap_or("");
            if raw.starts_with("http://") || raw.starts_with("https://") {
                if Self::is_media(raw) {
                    return self.play_result(raw);
                }
                return self.parser(base, raw, request).await;
            }
            let (prefix, token) = raw
                .rsplit_once("&token=")
                .context("AppGet 旧播放标识缺少 token 字段")?;
            let (parse, url) = prefix
                .strip_prefix("parse_api=")
                .context("AppGet 旧播放标识无效")?
                .rsplit_once("&url=")
                .context("AppGet 旧播放标识缺少 URL")?;
            json!({"url":self.decrypt(url)?,"parse_api":parse,"token":token})
        };
        let url = s(&payload, "url");
        let parser = s(&payload, "parser");
        if !parser.is_empty() {
            return self.parser(base, &parser, request).await;
        }
        if Self::is_media(&url) {
            return self.play_result(&url);
        }
        if url.is_empty() {
            bail!("AppGet 播放标识没有 URL");
        }
        let parse = s(&payload, "parse_api");
        if parse.starts_with("http://") || parse.starts_with("https://") {
            return self
                .parser(base, &format!("{parse}&url={url}"), request)
                .await;
        }
        let form = vec![
            ("parse_api".to_owned(), parse),
            ("url".to_owned(), self.encrypt(&url)?),
            ("token".to_owned(), s(&payload, "token")),
        ];
        let envelope = request
            .post_form(
                base.join("api.php/getappapi.index/vodParse")?,
                &self.headers()?,
                &form,
            )
            .await?;
        let data = self.decode_envelope(envelope)?;
        let parsed = serde_json::from_str::<Value>(
            data["json"]
                .as_str()
                .context("AppGet vodParse 缺少 json 字符串")?,
        )
        .context("AppGet vodParse json 字段无效")?;
        self.play_result(&s(&parsed, "url"))
    }
}
impl SourceAdapter for AppGet {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            if method == "search" && page(params)? != 1 {
                bail!("AppGet 旧版搜索没有已验证的分页协议");
            }
            let base = self.base(request).await?;
            if request.header_origin != base.origin() {
                request.headers = json!({});
            }
            request.header_origin = base.origin();
            match method {
                "home" | "homeVideo" => self.home(&base, method, params, request).await,
                "detail" => self.detail(&base, params, request).await,
                "player" => self.player(&base, params, request).await,
                "category" => {
                    let tid = s(params, "tid");
                    if tid.is_empty() || tid.len() > 256 {
                        bail!("AppGet 分类标识为空或过长");
                    }
                    let page = page(params)?;
                    let mut body = json!({"type_id":tid,"page":page.to_string()});
                    if !params["extend"].is_null() && !params["extend"].is_object() {
                        bail!("AppGet 筛选参数必须为对象");
                    }
                    for key in ["class", "lang", "area", "year", "by"] {
                        let value = s(&params["extend"], key);
                        if !value.is_empty() {
                            body[if key == "by" { "sort" } else { key }] = json!(value);
                        }
                    }
                    let data = self
                        .api(&base, "typeFilterVodList", Some(page), &body, request)
                        .await?;
                    Ok(json!({"list":Self::list(&data,"recommend_list")?}))
                }
                "search" => {
                    let key = s(params, "key");
                    if key.is_empty() || key.len() > 2048 {
                        bail!("搜索词为空或过长");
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
                _ => bail!("AppGet 不支持该能力"),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::{BlockEncrypt, KeyInit};

    #[test]
    fn cbc_pkcs7_matches_independent_rust_block_construction() {
        let source=AppGet::new(&json!({"ext":{"url":"https://fixture.invalid","dataKey":"1234567890abcdef","dataIv":"abcdef1234567890"}})).unwrap();
        let plain = "opaque+raw&url=保留";
        let mut padded = plain.as_bytes().to_vec();
        let padding = 16 - padded.len() % 16;
        padded.extend(std::iter::repeat_n(padding as u8, padding));
        let cipher = aes::Aes128::new_from_slice(&source.key).unwrap();
        let mut previous: [u8; 16] = source.iv.clone().try_into().unwrap();
        let mut independent = Vec::new();
        for chunk in padded.as_chunks::<16>().0 {
            let mut block = aes::Block::from(previous);
            for (byte, input) in block.iter_mut().zip(chunk) {
                *byte ^= input;
            }
            cipher.encrypt_block(&mut block);
            previous.copy_from_slice(&block);
            independent.extend_from_slice(&block);
        }
        let encoded = source.encrypt(plain).unwrap();
        assert_eq!(STANDARD.decode(&encoded).unwrap(), independent);
        assert_eq!(source.decrypt(&encoded).unwrap(), plain);
        for length in [16, 24, 32] {
            let key = "x".repeat(length);
            let source=AppGet::new(&json!({"ext":{"url":"https://fixture.invalid","dataKey":key,"dataIv":"abcdef1234567890"}})).unwrap();
            assert_eq!(
                source.decrypt(&source.encrypt(plain).unwrap()).unwrap(),
                plain
            );
        }
    }

    #[test]
    fn known_nist_block_vector_confirms_aes_primitive() {
        // NIST SP 800-38A F.2.1; fixed public vector, no installed-source material.
        fn hex(raw: &str) -> Vec<u8> {
            raw.as_bytes()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
                .collect()
        }
        let key = hex("2b7e151628aed2a6abf7158809cf4f3c");
        let mut block = aes::Block::from(
            <[u8; 16]>::try_from(hex("6bc1bee22e409f96e93d7e117393172a")).unwrap(),
        );
        for (byte, iv) in block
            .iter_mut()
            .zip(hex("000102030405060708090a0b0c0d0e0f"))
        {
            *byte ^= iv;
        }
        aes::Aes128::new_from_slice(&key)
            .unwrap()
            .encrypt_block(&mut block);
        assert_eq!(&block[..], hex("7649abac8119b246cee98e9b12e9197d"));
    }
}
