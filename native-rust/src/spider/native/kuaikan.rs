// Static translation of com.github.catvod.spider.Kuaikan from public XYQ.jar
// SHA-256 ace8cb39979597eaa8121b540994a31d9b78ebe965613d13dad6a3da07003137.
use super::*;
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use base64::{
    Engine,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig, general_purpose},
};
use rsa::{
    BigUint, Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey,
    pkcs8::{DecodePrivateKey, DecodePublicKey},
    traits::PublicKeyParts,
};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const DEFAULT_ROOT: &str = "http://ctlook.facaishiyi.com/api/v1/";
const APP_ID: &str = "1000300001";
const SALT: &str = "dc431681b806089dac1153fb13960f87";
const BOOT: &str = "bf70a456195ae394184b2e0b1b471cae";
const PLAY_KEY: &[u8; 16] = b"5551e2a82a21a9a1";
const PLAY_IV: &[u8; 16] = b"a586c5236206a2cb";
const MAX_JSON: usize = 4 * 1024 * 1024;
const MAX_ITEMS: usize = 20_000;
const MAX_FIELD: usize = 8192;
const MAX_TOKEN: usize = 64 * 1024;
// These are fixed, publicly distributed wire-protocol constants in that JAR,
// not a user key or an installed account credential.
const REQUEST_PRIVATE_KEY: &str = concat!(
    "MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQDitX/rWP6WWc3h",
    "DzUcfD8Hbw79yCB7rz18GEkjDapjlUVIa3P8FEQFoOchu7N+vdK6HQNsl2Bql4lv",
    "WOYuzRWNbLGQ7mNtMca28iCuPHck0AcJzOs9F6qruPL73eY7Ai7yvzs2IfEdyXSz",
    "HP/yXgEOi5ZEBfsBZEPMJw6vfHJVueuD/lh/LkoJ/gXEKMCM/pkIzGpBPd2TsIg8",
    "ZdvOGMPy+MOnJb1Qfe0y3QQdc5VPVdZFWoWsM9RAenHmE3d1THb+uNZZZcnM1tV7",
    "xYgBbIhgHtXAZnWDWDRBM3xJPR3O9dfBHHt/tbyrZrSwK1IgwFgqfYm/tRbmp4y/",
    "1DhIF6mDAgMBAAECggEAIzDjS2gEFNiZ0a6nouVSb1f47sHq8OgR1jp619seMNkR",
    "6Rzs4xtON8VzO1REl47lsAgi6O9SgxlEtykIiglBqDNQGNw4SNHqM6nAEuvF3sv/",
    "27CYb2JGFuPdq+UVAOHk4b93dH6uS95ipA8DV97psRVP3P1EqkGjGISTjf/2S4IG",
    "10Q0UhP4xxiRS2iCtaIq0fbvnrChqYRlYQYpkkRCCH+Q4FNKquSsqmWyCu5yfeQM",
    "Mek+aT9KgvmCh05UCeqC1x7xPtSneNbpJpLD5zW8CcG7EYFDtIP8b9BPDlud47ZH",
    "5Y4/wyQQFHHLOaniTJVvEJZ7cIoXy2gOhvgcHpNryQKBgQDxNNtXnCfVK0JYNhnU",
    "5WCOX9NeW9Q79HldhTM5/EqsjA5H21j5S7A/duBSRfX7iou1hyXaa2p+J7rxF9sj",
    "NlwHPsKhprskxXaHJ7qU84gSmwORsTQQPmtTsizGwVsM330+Q2ZROaSEfDoUqH9+",
    "KBKs6K+FOldcTOrCZ+ILk8werwKBgQDwnQUrKATzRThVdD6Hcgt/F/SAizDmvtiT",
    "VvRcGkiV3EtB5Rx8zFNJ9GWrqSAArwIxTWgfYCYsvpUjbJW02Mg0Ufj2+YhjT713",
    "O9yViwUq996St9eLwGQO5FDMD8FYi7bRAiZEAeAeIEeveDRsNK15++8VVJVo7b2l",
    "zcapp5k3bQKBgQDSiJNHRhqSet6+xgIIDGoZ+1Qv0TFPX5UrZt8OpsK7FshEOhXQ",
    "Cxt8WZN03HHXK9fEC4GjwwxBrwYB+BOjCYiMHmCd3j0M3HoXgDrgViyYKMuVuDk8",
    "UG83r5ZbqVuCwfO8i/HbxddueEvtyiD2CZ47ZCIHxKOKAe0K4Mex2UBaKwKBgQDi",
    "rEouOelP9Kn5dyVhHENQXBTu9DIBb1FAnO5fxjMTWxFa5qhLuYHNbfxKF24atsRu",
    "BepNhJryFCkT0jvGv2L8Ry0wHiwqwvhO14obJ3ia3iBEQAVDlt+sV9L2KvGOpTB4",
    "/nlmIA4u02I1IBziw02aWYkGo0SOMUo0ZQL+2PEykQKBgAV1uqiJlWuA9uPdFFJP",
    "ZPL2YoOuTWdWfIwIb/UdsbUuTckCgqPIqUPi3HhiVSunOgcO7HWK3GD3j8k4XEbW",
    "G4y+Ik0lLrWzBl728tZe1GENzTf8aapElHlUfFSM4OlrTRBsbMOsQBcJNh7QbyoZ",
    "BHiZZTbRUY6xUR4DGYkCOksF"
);
const RESPONSE_PUBLIC_KEY: &str = concat!(
    "MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQCiYJ5UFjeEgeUi5ynLKhj5EMF0",
    "3sawTyAKoPbfUCSZZQ5QdrHhrINggrYxDtB/TWXoqSF+BJP85F0vq8B6gOqFWhK/",
    "1PIKe2wKlRRuZSOdUzK/3vzRHmR3J3KGrvNzvwARH8gg8xZjbsalc/gBkcVxSxGd",
    "8j8rJ4QhOSFh9F8B2wIDAQAB"
);

#[derive(Default)]
struct Session {
    material: String,
    expires_at: u64,
    analyses: HashMap<String, Vec<Url>>,
}
pub(super) struct Kuaikan {
    root: Url,
    um_id: String,
    request_key: RsaPrivateKey,
    response_key: RsaPublicKey,
    session: Mutex<Session>,
}
impl Kuaikan {
    pub fn new(site: &Value) -> Result<Self> {
        if let Some(raw) = site["native"]["baseUrl"].as_str() {
            strict_url(raw)?;
        } else if !site["native"]["baseUrl"].is_null() {
            bail!("Kuaikan baseUrl 必须为字符串");
        }
        Ok(Self {
            root: base_url(site, "baseUrl", DEFAULT_ROOT)?,
            um_id: digest(&uuid::Uuid::new_v4().to_string()),
            request_key: RsaPrivateKey::from_pkcs8_der(&decode64(REQUEST_PRIVATE_KEY, 4096)?)
                .context("Kuaikan 公开请求协议密钥无效")?,
            response_key: RsaPublicKey::from_public_key_der(&decode64(RESPONSE_PUBLIC_KEY, 1024)?)
                .context("Kuaikan 公开响应协议公钥无效")?,
            session: Mutex::new(Session::default()),
        })
    }
    async fn exchange(
        &self,
        endpoint: Url,
        material: &str,
        inner: Value,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let now = inner["timestamp"].as_u64().context("Kuaikan 缺少时间戳")?;
        let (key, iv) = material_parts(material)?;
        let plain = serde_json::to_vec(&inner)?;
        anyhow::ensure!(plain.len() <= MAX_JSON, "Kuaikan 请求超过大小预算");
        let ticket = self
            .request_key
            .sign(Pkcs1v15Sign::new_unprefixed(), material.as_bytes())?;
        let envelope = json!({
            "body": encrypt(&plain, key, iv),
            "ticket": general_purpose::STANDARD.encode(ticket),
        });
        let headers = json!({
            "appId": APP_ID, "version": "4", "timestamp": now.to_string(),
            "token": digest(&format!("{APP_ID}{SALT}4{now}notice")),
            "User-Agent": "okhttp/5.0.0-alpha.2",
        });
        // Configured analysis endpoints have their own origin; source cookies
        // and authorization never belong to this signed application protocol.
        let body = serde_json::to_vec(&envelope)?;
        let old_headers = std::mem::replace(&mut request.headers, json!({}));
        let old_origin = std::mem::replace(&mut request.header_origin, endpoint.origin());
        let response = request
            .send_bytes(
                endpoint,
                &headers,
                reqwest::Method::POST,
                Some((body, "application/json")),
                MAX_RESPONSE_BYTES,
            )
            .await;
        request.headers = old_headers;
        request.header_origin = old_origin;
        let (bytes, _) = response?;
        let envelope: Value =
            serde_json::from_slice(&bytes).context("Kuaikan 响应外层 JSON 无效")?;
        let ticket = encoded(&envelope, "ticket", 1024)?;
        let material = recover_material(&self.response_key, &ticket)?;
        let (key, iv) = material_parts(&material)?;
        let body = encoded(&envelope, "body", MAX_RESPONSE_BYTES)?;
        parse_json(&decrypt(&body, key, iv)?)
    }
    fn api(&self, path: &str) -> Result<Url> {
        let endpoint = self.root.join(path)?;
        anyhow::ensure!(
            endpoint.origin() == self.root.origin(),
            "Kuaikan API 地址越界"
        );
        validate_url(&endpoint)?;
        Ok(endpoint)
    }
    async fn ready(&self, session: &mut Session, request: &mut Request<'_>) -> Result<()> {
        let now = seconds()?;
        if !session.material.is_empty() && session.expires_at > now {
            return Ok(());
        }
        let login = self
            .exchange(
                self.api("user/login.do")?,
                BOOT,
                json!({
                    "appId": APP_ID, "timestamp": now,
                    "sign": digest(&format!("{BOOT}{APP_ID}{SALT}{now}notice")),
                }),
                request,
            )
            .await?;
        let material = required(&login, "data", 32)?;
        material_parts(&material)?;
        let duration = login["duration"]
            .as_u64()
            .context("Kuaikan 登录有效期无效")?;
        anyhow::ensure!(duration <= 31_536_000, "Kuaikan 登录有效期超过预算");
        let now = seconds()?;
        let config = self
            .exchange(
                self.api("user/config.do")?,
                &material,
                json!({
                    "adv": 0, "appId": APP_ID, "nav": 0, "umId": self.um_id, "timestamp": now,
                    "sign": digest(&format!("{APP_ID}{SALT}00{}{now}notice", self.um_id)),
                }),
                request,
            )
            .await?;
        let mut analyses = HashMap::new();
        for line in array(&config["data"], "newAnalysis")? {
            let id = scalar_required(line, "id")?;
            let mut addresses = Vec::new();
            for item in array(line, "analyses")? {
                let raw = required(item, "url", MAX_FIELD)?;
                let url = strict_url(&raw)?;
                if url.origin() != self.root.origin() {
                    reject_private_endpoint(&url)?;
                }
                addresses.push(url);
            }
            anyhow::ensure!(
                analyses.insert(id, addresses).is_none(),
                "Kuaikan 配置包含重复线路"
            );
        }
        *session = Session {
            material,
            expires_at: now.saturating_add(duration),
            analyses,
        };
        Ok(())
    }
    async fn home(
        &self,
        session: &Session,
        method: &str,
        params: &Value,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let mut result = json!({});
        if method == "home" {
            let now = seconds()?;
            let genres = self
                .exchange(
                    self.api("user/genres.do")?,
                    &session.material,
                    json!({
                        "appId": APP_ID, "timestamp": now, "sign": sign("", now),
                    }),
                    request,
                )
                .await?;
            let mut classes = Vec::new();
            let mut filters = serde_json::Map::new();
            for item in array(&genres, "genres")? {
                let tid = integer(item, "typeId")?;
                classes.push(json!({"type_id": tid.to_string(), "type_name": required(item, "name", MAX_FIELD)?}));
                if params["filter"].as_bool().unwrap_or(true) {
                    let now = seconds()?;
                    let data = self.exchange(self.api("search/category.do")?, &session.material, json!({
                        "appId": APP_ID, "tid": tid, "timestamp": now, "sign": sign(&tid.to_string(), now),
                    }), request).await?;
                    let mut groups = Vec::new();
                    for (key, name, field) in [
                        ("tagId", "类型", "tags"),
                        ("areaId", "地区", "areas"),
                        ("yearId", "年份", "years"),
                    ] {
                        let values = array(&data, field)?.iter().map(|item| {
                            Ok(json!({"n": required(item, "name", MAX_FIELD)?, "v": scalar_required(item, "id")?}))
                        }).collect::<Result<Vec<_>>>()?;
                        groups.push(json!({"key": key, "name": name, "value": values}));
                    }
                    filters.insert(tid.to_string(), Value::Array(groups));
                }
            }
            result["class"] = Value::Array(classes);
            result["filters"] = Value::Object(filters);
        }
        let now = seconds()?;
        let home = self
            .exchange(
                self.api("user/genre/115.do")?,
                &session.material,
                json!({
                    "appId": APP_ID, "id": 115, "timestamp": now, "sign": sign("115", now),
                }),
                request,
            )
            .await?;
        let mut cards = Vec::new();
        for section in array(&home, "subGenres")? {
            if integer(section, "template")? == 1 {
                cards.extend(video_cards(array(section, "video")?, true)?);
                anyhow::ensure!(cards.len() <= MAX_ITEMS, "Kuaikan 推荐条数超过预算");
            }
        }
        result["list"] = Value::Array(cards);
        Ok(result)
    }
    async fn category(
        &self,
        session: &Session,
        params: &Value,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let tid = scalar_required(params, "tid")?;
        let pg = page(params)?;
        let area = filter_integer(params, "areaId")?;
        let tag = filter_integer(params, "tagId")?;
        let year = filter_integer(params, "yearId")?;
        let now = seconds()?;
        let data = self
            .exchange(
                self.api("search/video.do")?,
                &session.material,
                json!({
                    "appId": APP_ID, "typeId": tid, "areaId": area, "tagId": tag, "yearId": year,
                    "page": pg, "pageSize": 18, "timestamp": now,
                    "sign": sign(&format!("{pg}18{tid}{tag}{area}{year}"), now),
                }),
                request,
            )
            .await?;
        let count = data["count"].as_u64().context("Kuaikan 分类总数无效")?;
        // The installed source requests 18 but exposes 20 as its result limit.
        Ok(
            json!({"list": video_cards(array(&data, "results")?, true)?, "page": pg,
            "pagecount": count.div_ceil(20), "limit": 20, "total": count}),
        )
    }
    async fn search(
        &self,
        session: &Session,
        params: &Value,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let keyword = required(params, "key", MAX_FIELD)?;
        let now = seconds()?;
        let data = self.exchange(self.api("search/page.do")?, &session.material, json!({
            "appId": APP_ID, "keyword": keyword, "page": 1, "pageSize": 12, "timestamp": now,
            "sign": sign(&format!("112{keyword}"), now),
        }), request).await?;
        Ok(
            json!({"list": video_cards(array(&data, "results")?, false)?, "page": 1, "pagecount": 1, "limit": 12}),
        )
    }
    async fn detail(
        &self,
        session: &Session,
        params: &Value,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let id = detail_id(params)?;
        let now = seconds()?;
        let data = self
            .exchange(
                self.api(&format!("video/play/{id}.do"))?,
                &session.material,
                json!({
                    "appId": APP_ID, "id": id, "timestamp": now, "sign": sign(&id, now),
                }),
                request,
            )
            .await?;
        let video = data["data"].as_object().context("Kuaikan 详情 data 无效")?;
        let video = Value::Object(video.clone());
        let lines = parse_json(&decrypt(
            &encoded(&video, "newPlayback", MAX_RESPONSE_BYTES)?,
            PLAY_KEY,
            PLAY_IV,
        )?)?;
        let lines = lines.as_array().context("Kuaikan 播放列表必须为数组")?;
        anyhow::ensure!(lines.len() <= MAX_ITEMS, "Kuaikan 线路超过预算");
        let mut names = Vec::new();
        let mut playlists = Vec::new();
        let mut episode_count: usize = 0;
        for line in lines {
            let name = required(line, "name", MAX_FIELD)?;
            let line_id = scalar_required(line, "id")?;
            token_field(&line_id)?;
            let mut episodes = Vec::new();
            for episode in array(line, "episodes")? {
                episode_count += 1;
                anyhow::ensure!(episode_count <= MAX_ITEMS, "Kuaikan 剧集超过预算");
                let title = required(episode, "title", MAX_FIELD)?;
                token_field(&title)?;
                let raw = required(episode, "url", MAX_FIELD)?;
                token_field(&raw)?;
                let token =
                    general_purpose::URL_SAFE.encode(format!("{title}|{id}|{line_id}|{raw}"));
                episodes.push(format!("{}${token}", playlist_label(&title)));
            }
            names.push(playlist_label(&name));
            playlists.push(episodes.join("#"));
        }
        Ok(json!({"list": [{
            "vod_id": scalar_required(&video, "id")?, "vod_name": required(&video, "name", MAX_FIELD)?,
            "vod_pic": scalar(&video, "pic")?, "vod_year": scalar(&video, "year")?,
            "vod_remarks": scalar(&video, "progress")?, "vod_actor": scalar(&video, "actor")?,
            "vod_director": scalar(&video, "director")?, "vod_content": scalar(&video, "content")?.trim(),
            "vod_play_from": names.join("$$$"), "vod_play_url": playlists.join("$$$"),
        }]}))
    }
    async fn player(
        &self,
        session: &Session,
        params: &Value,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let parts = playback_parts(params)?;
        let mut attempted = false;
        let mut last_error = None;
        if let Some(addresses) = session.analyses.get(&parts[2]) {
            for endpoint in addresses {
                let now = seconds()?;
                let response = self.exchange(endpoint.clone(), &session.material, json!({
                    "appId": APP_ID, "id": parts[1], "title": parts[0], "url": parts[3], "timestamp": now,
                    "sign": sign(&format!("{}{}{}", parts[1], parts[0], parts[3]), now),
                }), request).await;
                attempted = true;
                // The source's synchronous HTTP helper catches both execute
                // and callback exceptions, then its analysis loop continues.
                let response = match response {
                    Ok(response) => response,
                    Err(error) => {
                        if request.cancel.is_cancelled() || request.remaining == 0 {
                            return Err(error);
                        }
                        last_error = Some(error);
                        continue;
                    }
                };
                if response["msg"].as_str() == Some("success")
                    && response["code"].as_i64() == Some(0)
                {
                    let url = required(&response, "url", MAX_FIELD)?;
                    strict_url(&url)?;
                    return Ok(play_result(url));
                }
            }
        }
        if is_media(&parts[3]) {
            strict_url(&parts[3])?;
            return Ok(play_result(parts[3].clone()));
        }
        if let Some(error) = last_error {
            return Err(error.context("Kuaikan 配置解析端点均未返回有效结果"));
        }
        bail!(
            "Kuaikan {}，原地址不是已识别的 HTTP 媒体直链",
            if attempted {
                "配置解析端点均未返回成功"
            } else {
                "该线路没有配置解析端点"
            }
        )
    }
}
impl SourceAdapter for Kuaikan {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" | "homeVideo" => {}
                "category" => {
                    scalar_required(params, "tid")?;
                    page(params)?;
                    for key in ["areaId", "tagId", "yearId"] {
                        filter_integer(params, key)?;
                    }
                }
                "search" => {
                    anyhow::ensure!(page(params)? == 1, "Kuaikan 已恢复搜索协议仅支持第一页");
                    required(params, "key", MAX_FIELD)?;
                }
                "detail" => {
                    detail_id(params)?;
                }
                "player" => {
                    playback_parts(params)?;
                }
                _ => bail!("Kuaikan 不支持方法 {method}"),
            }
            let mut session = tokio::select! {
                biased;
                _ = request.cancel.cancelled() => bail!("请求已取消"),
                session = self.session.lock() => session,
            };
            self.ready(&mut session, request).await?;
            match method {
                "home" | "homeVideo" => self.home(&session, method, params, request).await,
                "category" => self.category(&session, params, request).await,
                "search" => self.search(&session, params, request).await,
                "detail" => self.detail(&session, params, request).await,
                "player" => self.player(&session, params, request).await,
                _ => unreachable!(),
            }
        })
    }
}
fn seconds() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
fn digest(raw: &str) -> String {
    format!("{:x}", md5::compute(raw.as_bytes()))
}
fn sign(raw: &str, now: u64) -> String {
    digest(&format!("{APP_ID}{SALT}{raw}{now}notice"))
}
fn material_parts(raw: &str) -> Result<(&[u8], &[u8])> {
    anyhow::ensure!(
        raw.len() == 32 && raw.is_ascii() && !raw.bytes().any(|b| b.is_ascii_control()),
        "Kuaikan AES 材料必须为32字节 ASCII"
    );
    Ok(raw.as_bytes().split_at(16))
}
fn decode64(raw: &str, max: usize) -> Result<Vec<u8>> {
    let max_encoded = max.div_ceil(3).saturating_mul(4);
    // Bound whitespace scanning without increasing the response-size ceiling.
    anyhow::ensure!(
        raw.len() <= max_encoded.saturating_mul(2).min(MAX_RESPONSE_BYTES),
        "Kuaikan Base64 原始内容超过大小预算"
    );
    anyhow::ensure!(
        raw.bytes().filter(|b| !b.is_ascii_whitespace()).count() <= max_encoded,
        "Kuaikan Base64 编码内容超过大小预算"
    );
    let compact: Vec<_> = raw.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let engine = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let bytes = engine.decode(compact).context("Kuaikan Base64 无效")?;
    anyhow::ensure!(bytes.len() <= max, "Kuaikan 解码内容超过大小预算");
    Ok(bytes)
}
fn encrypt(raw: &[u8], key: &[u8], iv: &[u8]) -> String {
    general_purpose::STANDARD.encode(
        cbc::Encryptor::<aes::Aes128>::new_from_slices(key, iv)
            .expect("validated 16-byte AES material")
            .encrypt_padded_vec_mut::<Pkcs7>(raw),
    )
}
fn decrypt(raw: &str, key: &[u8], iv: &[u8]) -> Result<Vec<u8>> {
    let bytes = decode64(raw, MAX_JSON + 16)?;
    anyhow::ensure!(
        !bytes.is_empty() && bytes.len().is_multiple_of(16),
        "Kuaikan AES 密文长度无效"
    );
    let plain = cbc::Decryptor::<aes::Aes128>::new_from_slices(key, iv)
        .map_err(|_| anyhow::anyhow!("Kuaikan AES 材料无效"))?
        .decrypt_padded_vec_mut::<Pkcs7>(&bytes)
        .map_err(|_| anyhow::anyhow!("Kuaikan AES padding 无效"))?;
    anyhow::ensure!(plain.len() <= MAX_JSON, "Kuaikan 明文超过大小预算");
    Ok(plain)
}
fn recover_material(key: &RsaPublicKey, raw: &str) -> Result<String> {
    let bytes = decode64(raw, key.size())?;
    anyhow::ensure!(bytes.len() == key.size(), "Kuaikan RSA ticket 长度无效");
    let ciphertext = BigUint::from_bytes_be(&bytes);
    anyhow::ensure!(&ciphertext < key.n(), "Kuaikan RSA ticket 超出模数");
    let plain = ciphertext.modpow(key.e(), key.n()).to_bytes_be();
    let mut block = vec![
        0;
        key.size()
            .checked_sub(plain.len())
            .context("Kuaikan RSA 长度无效")?
    ];
    block.extend_from_slice(&plain);
    anyhow::ensure!(
        block.starts_with(&[0, 1]),
        "Kuaikan RSA ticket padding 类型无效"
    );
    let separator = block
        .iter()
        .enumerate()
        .skip(2)
        .find(|(_, b)| **b != 0xff)
        .map(|(i, _)| i)
        .context("Kuaikan RSA ticket padding 无效")?;
    anyhow::ensure!(
        separator >= 10 && block[separator] == 0 && block.len() - separator - 1 == 32,
        "Kuaikan RSA ticket padding 或材料长度无效"
    );
    let material =
        String::from_utf8(block[separator + 1..].to_vec()).context("Kuaikan RSA 材料编码无效")?;
    material_parts(&material)?;
    Ok(material)
}
fn parse_json(raw: &[u8]) -> Result<Value> {
    anyhow::ensure!(raw.len() <= MAX_JSON, "Kuaikan JSON 超过大小预算");
    serde_json::from_slice(raw).context("Kuaikan 解密 JSON 无效")
}
fn encoded(value: &Value, key: &str, max: usize) -> Result<String> {
    let raw = value[key]
        .as_str()
        .with_context(|| format!("Kuaikan {key} 必须为字符串"))?;
    anyhow::ensure!(
        !raw.is_empty()
            && raw.len() <= max
            && raw.is_ascii()
            && !raw
                .bytes()
                .any(|b| b.is_ascii_control() && !b.is_ascii_whitespace()),
        "Kuaikan {key} 编码无效或超过大小预算"
    );
    Ok(raw.to_owned())
}
fn required(value: &Value, key: &str, max: usize) -> Result<String> {
    let raw = value[key]
        .as_str()
        .with_context(|| format!("Kuaikan {key} 必须为字符串"))?;
    anyhow::ensure!(
        !raw.is_empty() && raw.len() <= max && !raw.chars().any(char::is_control),
        "Kuaikan {key} 为空、含控制字符或超过大小预算"
    );
    Ok(raw.to_owned())
}
fn scalar(value: &Value, key: &str) -> Result<String> {
    match &value[key] {
        Value::Null => Ok(String::new()),
        Value::String(raw) => {
            anyhow::ensure!(
                raw.len() <= MAX_FIELD
                    && !raw
                        .chars()
                        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')),
                "Kuaikan {key} 超过大小预算或含非法字符"
            );
            Ok(raw.clone())
        }
        Value::Number(n) => Ok(n.to_string()),
        _ => bail!("Kuaikan {key} 字段类型无效"),
    }
}
fn scalar_required(value: &Value, key: &str) -> Result<String> {
    let raw = scalar(value, key)?;
    anyhow::ensure!(
        !raw.is_empty() && !raw.chars().any(char::is_control),
        "Kuaikan {key} 为空或含控制字符"
    );
    Ok(raw)
}
fn integer(value: &Value, key: &str) -> Result<u32> {
    let n = value[key]
        .as_u64()
        .with_context(|| format!("Kuaikan {key} 必须为非负整数"))?;
    n.try_into().context("Kuaikan 整数超过范围")
}
fn filter_integer(params: &Value, key: &str) -> Result<u32> {
    let value = &params["extend"][key];
    if value.is_null() || value.as_str() == Some("") {
        return Ok(0);
    }
    scalar_required(&json!({"value": value}), "value")?
        .parse()
        .context("Kuaikan 筛选值必须为非负整数")
}
fn array<'a>(value: &'a Value, key: &str) -> Result<&'a [Value]> {
    let items = value[key]
        .as_array()
        .with_context(|| format!("Kuaikan {key} 必须为数组"))?;
    anyhow::ensure!(items.len() <= MAX_ITEMS, "Kuaikan {key} 条数超过预算");
    Ok(items)
}
fn video_cards(items: &[Value], progress: bool) -> Result<Vec<Value>> {
    items.iter().map(|item| {
        let mut card = json!({"vod_id": scalar_required(item, "id")?, "vod_name": required(item, "name", MAX_FIELD)?, "vod_pic": scalar(item, "pic")?});
        if progress { card["vod_remarks"] = Value::String(scalar(item, "progress")?); }
        Ok(card)
    }).collect()
}
fn detail_id(params: &Value) -> Result<String> {
    let id = first_id(params)?;
    anyhow::ensure!(
        id.len() <= 256
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
        "Kuaikan 详情 ID 包含非法路径字符"
    );
    Ok(id)
}
fn token_field(raw: &str) -> Result<()> {
    anyhow::ensure!(
        !raw.is_empty()
            && raw.len() <= MAX_FIELD
            && !raw.contains('|')
            && !raw.chars().any(char::is_control),
        "Kuaikan 剧集字段含非法分隔符或超过预算"
    );
    Ok(())
}
fn playback_parts(params: &Value) -> Result<Vec<String>> {
    let raw = required(params, "id", MAX_TOKEN)?;
    let bytes = general_purpose::URL_SAFE
        .decode(raw.as_bytes())
        .or_else(|_| general_purpose::URL_SAFE_NO_PAD.decode(raw.as_bytes()))
        .context("Kuaikan 播放标识 Base64 无效")?;
    let decoded = String::from_utf8(bytes).context("Kuaikan 播放标识编码无效")?;
    let parts = decoded.split('|').map(str::to_owned).collect::<Vec<_>>();
    anyhow::ensure!(parts.len() == 4, "Kuaikan 播放标识必须有四段");
    for part in &parts {
        token_field(part)?;
    }
    // The signed analysis protocol accepts an opaque fourth field, including
    // custom schemes. Only the final playback URL is required to be HTTP(S).
    Ok(parts)
}
fn playlist_label(raw: &str) -> String {
    raw.replace('$', "＄").replace('#', "＃")
}
fn strict_url(raw: &str) -> Result<Url> {
    anyhow::ensure!(
        !raw.is_empty()
            && raw.len() <= MAX_FIELD
            && raw.trim() == raw
            && !raw.contains('\\')
            && !raw.chars().any(char::is_control),
        "Kuaikan URL 含非法字符或超过预算"
    );
    let url = Url::parse(raw).context("Kuaikan URL 无效")?;
    validate_url(&url)?;
    Ok(url)
}
fn reject_private_endpoint(url: &Url) -> Result<()> {
    let safe = match url.host().context("Kuaikan 解析地址没有主机")? {
        url::Host::Ipv4(ip) => {
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_broadcast())
        }
        url::Host::Ipv6(ip) => {
            if let Some(ip) = ip.to_ipv4_mapped() {
                !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified())
            } else {
                !(ip.is_loopback()
                    || ip.is_unspecified()
                    || ip.is_unique_local()
                    || ip.is_unicast_link_local()
                    || ip.is_multicast())
            }
        }
        url::Host::Domain(host) => {
            !(host.eq_ignore_ascii_case("localhost")
                || host.to_ascii_lowercase().ends_with(".localhost"))
        }
    };
    anyhow::ensure!(safe, "Kuaikan 拒绝跨源私网解析端点");
    Ok(())
}
fn is_media(raw: &str) -> bool {
    let raw = raw.to_ascii_lowercase();
    // The JAR lowercases the input but tests its special case with uppercase
    // "Cache"; that unreachable exception never admits a nested page URL.
    if raw.contains("=http") || raw.contains(".html") || raw.contains("?http") {
        return false;
    }
    [
        ".m3u8",
        ".mp4",
        ".flv",
        ".avi",
        ".mkv",
        ".rm",
        ".wmv",
        ".mpg",
        "video/tos",
        ".mp3",
        ".m4a",
        "mime_type=video_mp4",
    ]
    .iter()
    .any(|extension| raw.contains(extension))
}
fn play_result(url: String) -> Value {
    json!({"parse": 0, "header": {}, "playUrl": "", "url": url})
}

#[cfg(test)]
#[path = "kuaikan_tests.rs"]
mod tests;
