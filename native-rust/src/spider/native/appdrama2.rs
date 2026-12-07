// Independent protocol implementation from the exact AppDrama2 DEX, not AppDrama.
// Artifact SHA-256: e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
// No DEX, Java code, scripts, or remote parser is executed by this adapter.
use super::*;
use aes::cipher::{
    BlockDecrypt, BlockEncrypt, BlockEncryptMut, KeyInit, KeyIvInit, block_padding::Pkcs7,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use rand::{Rng, distributions::Alphanumeric, rngs::OsRng};
use rsa::{Pkcs1v15Encrypt, RsaPublicKey, pkcs8::DecodePublicKey, traits::PublicKeyParts};
use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_ITEMS: usize = 20_000;
const MAX_FIELDS: usize = 100_000;
const TOKEN: &str = "appdrama2:";
const UA: &str = "okhttp/3.12.1";
const COMMON_KEY: &[u8; 16] = b"ed5fdsgucxumegqa";

pub(super) fn config(site: &Value) -> Result<Value> {
    let raw = &site["ext"];
    if raw.to_string().len() > 64 * 1024 {
        bail!("AppDrama2 ext 超过大小上限");
    }
    let value = if raw.is_object() {
        raw.clone()
    } else {
        serde_json::from_str(raw.as_str().context("AppDrama2 ext 必须为 JSON 对象")?)
            .context("AppDrama2 ext 不是合法 JSON")?
    };
    if !value.is_object() {
        bail!("AppDrama2 ext 必须为 JSON 对象");
    }
    Ok(value)
}
struct Session {
    root: Option<Url>,
    public_key: Option<RsaPublicKey>,
}
pub(super) struct AppDrama2 {
    session: Mutex<Session>,
    discovery: Option<Url>,
    configured_key: RsaPublicKey,
    data_key: Vec<u8>,
    data_iv: Vec<u8>,
    common_key: Vec<u8>,
    version: String,
    package: String,
    app_name: String,
    decrypt: bool,
}
impl AppDrama2 {
    pub fn new(site: &Value) -> Result<Self> {
        let ext = config(site)?;
        for field in [
            "host",
            "site",
            "publicKey",
            "dataKey",
            "dataIv",
            "commonKey",
            "version",
            "pkg",
            "appName",
        ] {
            if ext
                .get(field)
                .is_some_and(|v| !v.is_null() && !v.is_string())
            {
                bail!("AppDrama2 配置字段 {field} 必须为字符串");
            }
        }
        let data_key = s(&ext, "dataKey").into_bytes();
        let data_iv = s(&ext, "dataIv").into_bytes();
        for key in [&data_key, &data_iv] {
            if ![16, 24, 32].contains(&key.len()) {
                bail!("AppDrama2 AES 密钥长度必须为 16、24 或 32 字节");
            }
        }
        let configured_key = public_key(&s(&ext, "publicKey"))?;
        let common = s(&ext, "commonKey");
        let common_key = if common.is_empty() {
            COMMON_KEY.to_vec()
        } else {
            common.into_bytes()
        };
        if common_key.len() != 16 {
            bail!("AppDrama2 commonKey 必须为 16 字节");
        }
        let decrypt = match s(&ext, "decrypt").as_str() {
            "" | "1" => true,
            "0" => false,
            _ => bail!("AppDrama2 decrypt 仅支持 0 或 1"),
        };
        let override_base = s(&site["native"], "baseUrl");
        let host = if override_base.is_empty() {
            s(&ext, "host")
        } else {
            override_base.clone()
        };
        let root = if host.is_empty() {
            None
        } else {
            Some(root_url(&host)?)
        };
        let raw_site = s(&ext, "site");
        let discovery = if override_base.is_empty() && !raw_site.is_empty() {
            let url = Url::parse(&raw_site).context("AppDrama2 发布地址无效")?;
            validate_url(&url)?;
            Some(url)
        } else {
            None
        };
        if root.is_none() && discovery.is_none() {
            bail!("AppDrama2 缺少 host 或 site 发布地址");
        }
        Ok(Self {
            session: Mutex::new(Session {
                root,
                public_key: None,
            }),
            discovery,
            configured_key,
            data_key,
            data_iv,
            common_key,
            version: s(&ext, "version"),
            package: s(&ext, "pkg"),
            app_name: s(&ext, "appName"),
            decrypt,
        })
    }
    fn headers(&self, key: &RsaPublicKey, protobuf: bool) -> Result<Value> {
        let now = timestamp()?;
        let random = random(16);
        let uuid = uuid::Uuid::new_v4().simple().to_string().to_uppercase();
        let app_version = self.version.replace('.', "");
        // Desktop protocol identity mirrors the prior desktop host; no hardware ID is read.
        let mut metadata = json!({"country":"CN","vName":self.version,"cpuId":"MT6893Z%2FCZA","young":0,"facturer":"Crayon","pkg":self.package,"uuid":uuid,"resolution":"1080x2272","mac":"02%3A00%3A00%3A00%3A00%3A00","abid":"397","model":"Desktop","plat":"android","udid":uuid,"dpi":"440","net":"1","lang":"zh","brand":"Crayon","density":"2.75","appName":self.app_name,"cpu":"arm64-v8a","chid":"10000","carrier":"%E8%81%94%E9%80%9A","_vOsCode":33,"vOs":"13","v":1,"tenantId":"","vApp":app_version,"device":0,"androidID":"","random_str":random,"timestamp":now});
        metadata["sig"] = json!(rsa_encrypt(key, &format!("{now}{random}{app_version}"))?);
        let sign = STANDARD.encode(ecb(
            format!("{now}{random}").as_bytes(),
            &self.data_iv,
            true,
        )?);
        metadata["sig2"] = json!(&sign[..8]);
        metadata["sig3"] = json!(&sign[8..]);
        let cipher =
            cbc::Encryptor::<aes::Aes128>::new_from_slices(&self.common_key, &self.common_key)
                .expect("validated common key")
                .encrypt_padded_vec_mut::<Pkcs7>(metadata.to_string().as_bytes());
        let encoded = cipher
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        Ok(
            json!({"User-Agent":UA,"Accept":if protobuf{"application/x-protobuf"}else{"application/json"},"Content-Type":if protobuf{"application/x-protobuf"}else{"application/json; charset=utf-8"},"publicParams":json!({"paramsData":encoded}).to_string()}),
        )
    }
    fn bind_request(request: &mut Request<'_>, root: &Url) {
        if request.header_origin != root.origin() {
            // A publication server never authorizes forwarding subscription credentials to a discovered host.
            request.headers = json!({});
            request.header_origin = root.origin();
        }
    }
    async fn ready(&self, request: &mut Request<'_>) -> Result<(Url, RsaPublicKey)> {
        let mut session = self.session.lock().await;
        if let (Some(root), Some(key)) = (&session.root, &session.public_key) {
            Self::bind_request(request, root);
            return Ok((root.clone(), key.clone()));
        }
        if let Some(discovery) = &self.discovery {
            let inherited = std::mem::replace(&mut request.headers, json!({}));
            let response = request
                .text(discovery.clone(), &json!({"User-Agent":UA}))
                .await;
            request.headers = inherited;
            let body = response?;
            let data: Value =
                serde_json::from_str(&body).context("AppDrama2 发布页不是合法 JSON")?;
            let domain = s(&data, "domain");
            if !domain.is_empty() {
                session.root = Some(root_url(&domain)?);
            }
        }
        let root = session
            .root
            .clone()
            .context("AppDrama2 发布页没有有效 domain")?;
        Self::bind_request(request, &root);
        let now = timestamp()?;
        let nonce = random(16);
        let mut body = Vec::new();
        put_varint_field(&mut body, 1, now);
        put_bytes(
            &mut body,
            2,
            rsa_encrypt(&self.configured_key, &format!("{now}{nonce}"))?.as_bytes(),
        );
        put_bytes(&mut body, 3, random(16).as_bytes());
        put_bytes(&mut body, 4, nonce.as_bytes());
        put_bytes(&mut body, 5, random(16).as_bytes());
        let (response, _) = request
            .send_bytes(
                root.join("api/v5/find/app/zone")?,
                &self.headers(&self.configured_key, true)?,
                reqwest::Method::POST,
                Some((body, "application/x-protobuf")),
                MAX_RESPONSE_BYTES,
            )
            .await?;
        let message = Message::parse(payload(&response)?)?;
        let raw = (2..=5)
            .map(|n| message.string(n))
            .collect::<Result<Vec<_>>>()?
            .concat();
        let key = public_key(&raw).context("AppDrama2 zone 未返回有效动态公钥")?;
        session.public_key = Some(key.clone());
        Ok((root, key))
    }
    async fn get_json(
        &self,
        root: &Url,
        key: &RsaPublicKey,
        path: &str,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let body = request
            .text(root.join(path)?, &self.headers(key, false)?)
            .await?;
        serde_json::from_str(&body).context("AppDrama2 JSON 接口响应无效")
    }
    async fn api(
        &self,
        root: &Url,
        key: &RsaPublicKey,
        path: &str,
        params: &[(&str, String)],
        request: &mut Request<'_>,
    ) -> Result<Vec<u8>> {
        let query = params
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        if query.len() > 64 * 1024 {
            bail!("AppDrama2 请求参数超过预算");
        }
        let now = timestamp()?;
        let nonce = random(8);
        let joined = format!(
            "{nonce}{}",
            STANDARD.encode(ecb(
                format!("{query}{now}").as_bytes(),
                &self.data_key,
                true
            )?)
        );
        let split = 20.min(joined.len());
        let mut body = Vec::new();
        put_bytes(&mut body, 1, &joined.as_bytes()[..split]);
        put_bytes(&mut body, 2, &joined.as_bytes()[split..]);
        put_bytes(&mut body, 3, random(20).as_bytes());
        put_varint_field(&mut body, 4, now);
        put_bytes(&mut body, 5, nonce.as_bytes());
        let (body, _) = request
            .send_bytes(
                root.join(path)?,
                &self.headers(key, true)?,
                reqwest::Method::POST,
                Some((body, "application/x-protobuf")),
                MAX_RESPONSE_BYTES,
            )
            .await?;
        Ok(body)
    }
    async fn home(
        &self,
        root: &Url,
        key: &RsaPublicKey,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let data = self
            .get_json(
                root,
                key,
                "api/v3/drama/getCategory?orderBy=type_id",
                request,
            )
            .await?;
        let rows = data["data"]
            .as_array()
            .context("AppDrama2 首页缺少分类数组")?;
        if rows.len() > 512 {
            bail!("AppDrama2 分类超过预算");
        }
        let mut classes = Vec::new();
        let mut filters = serde_json::Map::new();
        for row in rows {
            let id = s(row, "id");
            let name = s(row, "name");
            if id.is_empty() || name == "公告" {
                continue;
            }
            classes.push(json!({"type_id":id,"type_name":name}));
            let raw = s(row, "converUrl");
            let config: Value = if raw.is_empty() {
                json!({})
            } else {
                serde_json::from_str(&raw).context("AppDrama2 分类筛选不是合法 JSON")?
            };
            let config = config.as_object().context("AppDrama2 分类筛选必须为对象")?;
            if config.len() > 64 {
                bail!("AppDrama2 筛选字段超过预算");
            }
            let mut groups = Vec::new();
            for (field, values) in config {
                let raw = text(values);
                let choices = raw
                    .split(',')
                    .filter(|v| !v.is_empty())
                    .map(|v| json!({"n":v,"v":v}))
                    .collect::<Vec<_>>();
                if choices.len() > 512 {
                    bail!("AppDrama2 筛选选项超过预算");
                }
                if !choices.is_empty() {
                    groups.push(json!({"key":field,"name":"","value":choices}));
                }
            }
            if !groups.is_empty() {
                filters.insert(id, json!(groups));
            }
        }
        Ok(json!({"class":classes,"filters":filters,"list":[]}))
    }
    async fn recommendations(
        &self,
        root: &Url,
        key: &RsaPublicKey,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let response = self
            .get_json(root, key, "api/ex/v3/security/tag/list", request)
            .await?;
        let groups: Value = if response["data"].is_array() {
            // Some deployments return a native JSON array even when configured for encryption.
            response["data"].clone()
        } else {
            let raw = response["data"]
                .as_str()
                .context("AppDrama2 推荐缺少 data 字符串")?;
            let plain = if self.decrypt {
                let first = ecb_decode(raw, &self.data_key)?;
                ecb_decode(&first, &self.data_iv)?
            } else {
                raw.to_owned()
            };
            serde_json::from_str(&plain).context("AppDrama2 推荐明文不是合法 JSON")?
        };
        let groups = groups.as_array().context("AppDrama2 推荐不是数组")?;
        if groups.len() > 512 {
            bail!("AppDrama2 推荐分组超过预算");
        }
        let mut list = Vec::new();
        for group in groups {
            let Some(sections) = group["sections"].as_array() else {
                continue;
            };
            if sections.len() > 512 {
                bail!("AppDrama2 推荐区块超过预算");
            }
            for section in sections {
                let Some(rows) = section["vodList"].as_array() else {
                    continue;
                };
                if list.len().saturating_add(rows.len()) > MAX_ITEMS {
                    bail!("AppDrama2 推荐条目超过预算");
                }
                for row in rows {
                    list.push(json!({"vod_id":s(row,"id"),"vod_name":s(row,"name"),"vod_pic":s(&row["coverImage"],"path"),"vod_remarks":s(row,"remark")}));
                }
            }
        }
        validate_list(&list)?;
        Ok(json!({"list":list}))
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        let (root, key) = self.ready(request).await?;
        let response = self
            .api(
                &root,
                &key,
                "api/proto/v5/drama/getDetail",
                &[("id", id.clone())],
                request,
            )
            .await?;
        let data = Message::parse(payload(&response)?)?;
        let mut vod = json!({"vod_id":id,"vod_name":data.string(9)?,"vod_actor":data.string(25)?,"vod_director":data.string(12)?,"vod_area":data.string(1)?,"vod_year":data.string(18)?,"vod_remarks":data.string(26)?,"vod_content":data.string(6)?});
        if s(&vod, "vod_name").is_empty() {
            bail!("AppDrama2 详情缺少标题");
        }
        if let Some(image) = data.bytes(2)? {
            vod["vod_pic"] = json!(Message::parse(image)?.string(1)?);
        }
        let mut lines = Vec::<(String, Vec<String>)>::new();
        let mut line_indices = BTreeMap::<String, usize>::new();
        for raw in data.repeated(29)? {
            let episode = Message::parse(raw)?;
            let path = episode.string(4)?;
            if path.is_empty() {
                bail!("AppDrama2 剧集缺少播放 ID");
            }
            let line = episode.string(10)?;
            let line = if line.is_empty() {
                self.app_name.clone()
            } else {
                line
            };
            let id = if is_media(&path) {
                http_media(&path)?
            } else {
                format!(
                    "{TOKEN}{}",
                    URL_SAFE_NO_PAD.encode(
                        json!({"vodPlayFrom":episode.string(9)?,"playUrl":path}).to_string()
                    )
                )
            };
            let entry = format!("{}{}{}", playlist_name(&episode.string(2)?), '$', id);
            if let Some(&index) = line_indices.get(&line) {
                lines[index].1.push(entry);
            } else {
                line_indices.insert(line.clone(), lines.len());
                lines.push((line, vec![entry]));
            }
        }
        vod["vod_play_from"] = json!(
            lines
                .iter()
                .map(|(name, _)| playlist_name(name))
                .collect::<Vec<_>>()
                .join("$$$")
        );
        vod["vod_play_url"] = json!(
            lines
                .iter()
                .map(|(_, episodes)| episodes.join("#"))
                .collect::<Vec<_>>()
                .join("$$$")
        );
        Ok(json!({"list":[vod]}))
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = s(params, "id");
        if id.len() > 64 * 1024 {
            bail!("AppDrama2 播放 ID 超过预算");
        }
        if is_media(&id) {
            return Ok(json!({"parse":0,"jx":0,"url":http_media(&id)?,"header":{}}));
        }
        let encoded = id
            .strip_prefix(TOKEN)
            .context("AppDrama2 播放 ID 不是原生剧集令牌")?;
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded)
            .context("AppDrama2 剧集令牌编码无效")?;
        let token: Value =
            serde_json::from_slice(&bytes).context("AppDrama2 剧集令牌不是合法 JSON")?;
        let path = s(&token, "playUrl");
        let from = s(&token, "vodPlayFrom");
        if path.is_empty() {
            bail!("AppDrama2 剧集令牌缺少 playUrl");
        }
        let (root, key) = self.ready(request).await?;
        let response = self
            .api(
                &root,
                &key,
                "api/proto/v5/videoUsableUrl",
                &[("vodPlayFrom", from), ("playUrl", path)],
                request,
            )
            .await?;
        let data = Message::parse(payload(&response)?)?;
        let url = data.string(1)?;
        if url.is_empty() {
            bail!("AppDrama2 源站未解析出媒体地址；不使用远程解析器兜底");
        }
        let mut headers = serde_json::Map::new();
        for raw in data.repeated(6)? {
            let row = Message::parse(raw)?;
            let name = row.string(1)?;
            if !name.is_empty() {
                headers.insert(name, json!(row.string(2)?));
            }
        }
        header_map(&Value::Object(headers.clone())).context("AppDrama2 媒体响应头无效")?;
        Ok(json!({"parse":0,"jx":0,"url":http_media(&url)?,"header":headers}))
    }
}
impl SourceAdapter for AppDrama2 {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" | "homeVideo" => {
                    let (root, key) = self.ready(request).await?;
                    if method == "home" {
                        self.home(&root, &key, request).await
                    } else {
                        self.recommendations(&root, &key, request).await
                    }
                }
                "detail" => self.detail(params, request).await,
                "player" => self.player(params, request).await,
                "category" | "search" => {
                    let pg = page(params)?;
                    let (path, query) = if method == "search" {
                        let key = s(params, "key");
                        if key.is_empty() || key.len() > 8192 {
                            bail!("AppDrama2 搜索词为空或过长");
                        }
                        (
                            "api/proto/v5/drama/search",
                            vec![
                                ("searchKeys", key),
                                ("page", pg.to_string()),
                                ("pagesize", "21".to_owned()),
                            ],
                        )
                    } else {
                        let tid = s(params, "tid");
                        if tid.is_empty() || tid.len() > 8192 {
                            bail!("AppDrama2 分类 ID 为空或过长");
                        }
                        let extend = &params["extend"];
                        if !extend.is_null() && !extend.is_object() {
                            bail!("AppDrama2 extend 必须为对象");
                        }
                        let sort = s(extend, "extend_sort");
                        (
                            "api/proto/v5/drama/category",
                            vec![
                                ("pagesize", "21".to_owned()),
                                ("typeId1", tid),
                                ("page", pg.to_string()),
                                (
                                    "vodOrderBy",
                                    if sort.is_empty() {
                                        "最新".to_owned()
                                    } else {
                                        sort
                                    },
                                ),
                                ("vodArea", s(extend, "area")),
                                ("vodLang", s(extend, "lang")),
                                ("vodClass", s(extend, "class")),
                                ("vodYear", s(extend, "year")),
                            ],
                        )
                    };
                    let (root, key) = self.ready(request).await?;
                    let response = self.api(&root, &key, path, &query, request).await?;
                    let list = parse_list(&response)?;
                    let count = list.len();
                    if method == "search" {
                        Ok(json!({"list":list}))
                    } else {
                        Ok(
                            json!({"list":list,"page":pg,"pagecount":if count>=21{pg+1}else{pg},"limit":21,"total":999999}),
                        )
                    }
                }
                _ => bail!("AppDrama2 不支持该方法"),
            }
        })
    }
}
fn timestamp() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("系统时间早于 Unix epoch")?
        .as_millis()
        .try_into()
        .context("系统时间超过协议范围")
}
fn random(length: usize) -> String {
    OsRng
        .sample_iter(&Alphanumeric)
        .take(length)
        .map(char::from)
        .collect()
}
fn root_url(raw: &str) -> Result<Url> {
    let mut url = Url::parse(raw).context("AppDrama2 源端点格式无效")?;
    validate_url(&url)?;
    if url.query().is_some() {
        bail!("AppDrama2 根地址不能带查询参数");
    }
    if !url.path().ends_with('/') {
        url.set_path(&format!("{}/", url.path()));
    }
    Ok(url)
}
fn public_key(raw: &str) -> Result<RsaPublicKey> {
    if raw.len() > 8192 {
        bail!("AppDrama2 RSA 公钥超过预算");
    }
    let compact = raw
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect::<Vec<_>>();
    let der = STANDARD
        .decode(compact)
        .context("AppDrama2 RSA 公钥不是 Base64")?;
    let key =
        RsaPublicKey::from_public_key_der(&der).context("AppDrama2 RSA 公钥不是 X.509 SPKI")?;
    if !(1024..=4096).contains(&key.n().bits()) {
        bail!("AppDrama2 RSA 公钥位数不在 1024–4096 范围");
    }
    Ok(key)
}
fn rsa_encrypt(key: &RsaPublicKey, plain: &str) -> Result<String> {
    Ok(STANDARD.encode(
        key.encrypt(&mut OsRng, Pkcs1v15Encrypt, plain.as_bytes())
            .context("AppDrama2 RSA 加密失败")?,
    ))
}
fn ecb(data: &[u8], key: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    let mut out = data.to_vec();
    if encrypt {
        let pad = 16 - out.len() % 16;
        out.resize(out.len() + pad, pad as u8);
    } else if out.is_empty() || !out.len().is_multiple_of(16) {
        bail!("AppDrama2 AES 密文长度无效");
    }
    macro_rules! crypt {
        ($cipher:ty) => {{
            let cipher = <$cipher>::new_from_slice(key).expect("validated AES key");
            for block in out.as_chunks_mut::<16>().0 {
                let block = aes::Block::from_mut_slice(block);
                if encrypt {
                    cipher.encrypt_block(block);
                } else {
                    cipher.decrypt_block(block);
                }
            }
        }};
    }
    match key.len() {
        16 => crypt!(aes::Aes128),
        24 => crypt!(aes::Aes192),
        32 => crypt!(aes::Aes256),
        _ => bail!("AppDrama2 AES 密钥长度无效"),
    }
    if !encrypt {
        let pad = usize::from(*out.last().context("AppDrama2 AES 明文为空")?);
        if pad == 0
            || pad > 16
            || out[out.len() - pad..]
                .iter()
                .any(|b| usize::from(*b) != pad)
        {
            bail!("AppDrama2 AES 填充校验失败");
        }
        out.truncate(out.len() - pad);
    }
    Ok(out)
}
fn ecb_decode(raw: &str, key: &[u8]) -> Result<String> {
    let compact = raw
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect::<Vec<_>>();
    let bytes = STANDARD
        .decode(compact)
        .context("AppDrama2 AES 密文不是 Base64")?;
    String::from_utf8(ecb(&bytes, key, false)?).context("AppDrama2 AES 明文不是 UTF-8")
}
fn playlist_name(raw: &str) -> String {
    raw.replace('$', "＄").replace('#', "＃")
}
fn is_media(raw: &str) -> bool {
    let path = raw.split('?').next().unwrap_or(raw).to_ascii_lowercase();
    [
        "mp4", "m3u8", "flv", "mkv", "avi", "ts", "mov", "mpd", "m4a", "wmv",
    ]
    .iter()
    .any(|ext| path.ends_with(&format!(".{ext}")))
}
fn validate_list(list: &[Value]) -> Result<()> {
    for row in list {
        if s(row, "vod_id").is_empty() || s(row, "vod_name").is_empty() {
            bail!("AppDrama2 视频条目缺少 ID 或标题");
        }
    }
    Ok(())
}
fn parse_list(response: &[u8]) -> Result<Vec<Value>> {
    let body = Message::parse(payload(response)?)?;
    let mut list = Vec::new();
    for raw in body.repeated(1)? {
        let row = Message::parse(raw)?;
        let image = if let Some(raw) = row.bytes(2)? {
            let image = Message::parse(raw)?;
            let thumb = image.string(2)?;
            if thumb.is_empty() {
                image.string(1)?
            } else {
                thumb
            }
        } else {
            String::new()
        };
        list.push(json!({"vod_id":row.string(3)?,"vod_name":row.string(5)?,"vod_pic":image,"vod_remarks":row.string(13)?,"vod_year":row.string(14)?,"vod_area":row.string(1)?}));
    }
    validate_list(&list)?;
    Ok(list)
}
#[derive(Clone, Copy)]
enum Field<'a> {
    Bytes(&'a [u8]),
    Number(u64),
    Fixed,
}
struct Message<'a> {
    fields: BTreeMap<u32, Vec<Field<'a>>>,
}
impl<'a> Message<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Self> {
        if bytes.len() > MAX_RESPONSE_BYTES {
            bail!("AppDrama2 protobuf 超过大小上限");
        }
        let mut at = 0;
        let mut fields = BTreeMap::<u32, Vec<Field<'a>>>::new();
        let mut count = 0;
        while at < bytes.len() {
            count += 1;
            if count > MAX_FIELDS {
                bail!("AppDrama2 protobuf 字段超过预算");
            }
            let tag = varint(bytes, &mut at)?;
            let number = u32::try_from(tag >> 3).context("AppDrama2 protobuf 字段号溢出")?;
            if number == 0 || number > 0x1fff_ffff {
                bail!("AppDrama2 protobuf 字段号无效");
            }
            let field = match tag & 7 {
                0 => Field::Number(varint(bytes, &mut at)?),
                2 => {
                    let length = usize::try_from(varint(bytes, &mut at)?)
                        .context("AppDrama2 protobuf 长度溢出")?;
                    let end = at
                        .checked_add(length)
                        .filter(|end| *end <= bytes.len())
                        .context("AppDrama2 protobuf 数据被截断")?;
                    let data = &bytes[at..end];
                    at = end;
                    Field::Bytes(data)
                }
                wire @ (1 | 5) => {
                    let length = if wire == 1 { 8 } else { 4 };
                    at = at
                        .checked_add(length)
                        .filter(|end| *end <= bytes.len())
                        .context("AppDrama2 protobuf 固定字段被截断")?;
                    Field::Fixed
                }
                _ => bail!("AppDrama2 protobuf 不支持该 wire type"),
            };
            let entries = fields.entry(number).or_default();
            if entries.len() >= MAX_ITEMS {
                bail!("AppDrama2 protobuf 重复字段超过预算");
            }
            entries.push(field);
        }
        Ok(Self { fields })
    }
    fn bytes(&self, number: u32) -> Result<Option<&'a [u8]>> {
        match self.fields.get(&number).and_then(|f| f.first()) {
            Some(Field::Bytes(raw)) => Ok(Some(raw)),
            Some(_) => bail!("AppDrama2 protobuf 消息字段类型无效"),
            None => Ok(None),
        }
    }
    fn string(&self, number: u32) -> Result<String> {
        match self.fields.get(&number).and_then(|f| f.first()) {
            Some(Field::Bytes(raw)) => Ok(std::str::from_utf8(raw)
                .context("AppDrama2 protobuf 文本不是 UTF-8")?
                .to_owned()),
            Some(Field::Number(n)) => Ok(n.to_string()),
            Some(Field::Fixed) => bail!("AppDrama2 protobuf 文本字段类型无效"),
            None => Ok(String::new()),
        }
    }
    fn repeated(&self, number: u32) -> Result<Vec<&'a [u8]>> {
        self.fields
            .get(&number)
            .into_iter()
            .flatten()
            .map(|field| match field {
                Field::Bytes(raw) => Ok(*raw),
                _ => bail!("AppDrama2 protobuf 重复消息字段类型无效"),
            })
            .collect()
    }
}
fn payload(response: &[u8]) -> Result<&[u8]> {
    let parsed = Message::parse(response)?;
    match parsed.fields.get(&1).and_then(|fields| fields.first()) {
        Some(Field::Number(0 | 200)) | None => {}
        Some(Field::Number(code)) => bail!("AppDrama2 上游协议错误码 {code}"),
        Some(_) => bail!("AppDrama2 protobuf 状态码字段类型无效"),
    }
    parsed
        .bytes(3)?
        .context("AppDrama2 protobuf 响应缺少 field 3 payload")
}
fn varint(bytes: &[u8], at: &mut usize) -> Result<u64> {
    let mut out = 0;
    for shift in (0..70).step_by(7) {
        let byte = *bytes.get(*at).context("AppDrama2 protobuf varint 被截断")?;
        *at += 1;
        if shift == 63 && byte > 1 {
            bail!("AppDrama2 protobuf varint 溢出");
        }
        out |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(out);
        }
    }
    bail!("AppDrama2 protobuf varint 过长")
}
fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 128 {
        out.push((value as u8 & 127) | 128);
        value >>= 7;
    }
    out.push(value as u8);
}
fn put_varint_field(out: &mut Vec<u8>, number: u32, value: u64) {
    put_varint(out, u64::from(number) << 3);
    put_varint(out, value);
}
fn put_bytes(out: &mut Vec<u8>, number: u32, bytes: &[u8]) {
    put_varint(out, (u64::from(number) << 3) | 2);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped(payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, 3, payload);
        out
    }

    #[test]
    fn protobuf_envelopes_distinguish_success_from_upstream_rejection() {
        for code in [0, 200] {
            let mut envelope = Vec::new();
            put_varint_field(&mut envelope, 1, code);
            put_bytes(&mut envelope, 3, b"payload");
            assert_eq!(payload(&envelope).unwrap(), b"payload");
        }
        let mut rejected = Vec::new();
        put_varint_field(&mut rejected, 1, 100002);
        put_bytes(&mut rejected, 2, b"sensitive response");
        put_bytes(&mut rejected, 3, b"not a successful payload");
        assert_eq!(
            payload(&rejected).unwrap_err().to_string(),
            "AppDrama2 上游协议错误码 100002"
        );
        assert!(payload(&[10, 1, b'0', 26, 0]).is_err());
    }

    #[test]
    fn protobuf_repeated_lists_reject_wrong_wire_types() {
        assert!(parse_list(&wrapped(&[8, 1])).is_err());
    }

    #[test]
    fn protobuf_repeated_lists_reject_over_budget_without_truncating() {
        let mut row = Vec::new();
        put_bytes(&mut row, 3, b"id");
        put_bytes(&mut row, 5, b"name");
        let mut list = Vec::new();
        for _ in 0..=MAX_ITEMS {
            put_bytes(&mut list, 1, &row);
        }
        assert!(parse_list(&wrapped(&list)).is_err());
    }

    #[test]
    fn protobuf_nested_image_rejects_wrong_wire_type() {
        let mut row = vec![16, 1];
        put_bytes(&mut row, 3, b"id");
        put_bytes(&mut row, 5, b"name");
        let mut list = Vec::new();
        put_bytes(&mut list, 1, &row);
        assert!(parse_list(&wrapped(&list)).is_err());
    }

    #[test]
    fn aes_ecb_matches_fixed_fips_197_blocks_for_all_supported_key_sizes() {
        let hex = |value: &str| {
            value
                .as_bytes()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
                .collect::<Vec<_>>()
        };
        let plain = hex("00112233445566778899aabbccddeeff");
        for (size, expected) in [
            (16, "69c4e0d86a7b0430d8cdb78070b4c55a"),
            (24, "dda97ca4864cdfe06eaf70a0ec0d7191"),
            (32, "8ea2b7ca516745bfeafc49904b496089"),
        ] {
            let key = (0..size).collect::<Vec<u8>>();
            let encrypted = ecb(&plain, &key, true).unwrap();
            assert_eq!(&encrypted[..16], hex(expected));
            assert_eq!(encrypted.len(), 32);
            assert_eq!(ecb(&encrypted, &key, false).unwrap(), plain);
        }
    }

    #[test]
    fn aes_ecb_rejects_invalid_padding_base64_lengths_and_non_utf8() {
        let key = b"fixture-aes-key!";
        let mut invalid_padding = [0; 16];
        aes::Aes128::new(key.into())
            .encrypt_block(aes::Block::from_mut_slice(&mut invalid_padding));
        assert!(ecb(&invalid_padding, key, false).is_err());
        assert!(ecb(&[], key, false).is_err());
        assert!(ecb(&[0; 15], key, false).is_err());
        assert!(ecb_decode("invalid%base64", key).is_err());
        let invalid_utf8 = STANDARD.encode(ecb(&[0xff], key, true).unwrap());
        assert!(ecb_decode(&invalid_utf8, key).is_err());
        let encoded = STANDARD.encode(ecb(b"whitespace allowed", key, true).unwrap());
        assert_eq!(
            ecb_decode(&format!(" \n{encoded}\r\n"), key).unwrap(),
            "whitespace allowed"
        );
    }

    #[test]
    fn protobuf_rejects_invalid_tags_lengths_varints_and_text() {
        for raw in [
            vec![0],
            vec![0x0b],
            vec![0x1a, 3, 1],
            vec![0x1a, 0x80],
            vec![
                0x0a, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 2,
            ],
        ] {
            assert!(Message::parse(&raw).is_err());
        }
        let text = Message::parse(&[0x0a, 1, 0xff]).unwrap();
        assert!(text.string(1).is_err());
        let unknown_fixed = Message::parse(&[0x15, 1, 2, 3, 4, 0x08, 42]).unwrap();
        assert_eq!(unknown_fixed.string(1).unwrap(), "42");
    }
}
