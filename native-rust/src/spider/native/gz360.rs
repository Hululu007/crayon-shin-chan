// Independent translation of com.github.catvod.spider.Gz360 from the installed DEX.
// Artifact SHA-256: e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f.
mod crypto;
mod data;

use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use rsa::{RsaPrivateKey, RsaPublicKey};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::MutexGuard;

const MAX_ITEMS: usize = 2048;
const MAX_PARAM: usize = 64 * 1024;
const TOKEN: &str = "gz360:";
const AUTH_TTL: Duration = Duration::from_secs(1200);
const PICTURE_UA: &str = "Dalvik/2.1.0 (Linux; U; Android 13; Crayon Desktop Build/Crayon)";
const SIGN_IN: &str = "App/Authentication/Device/signIn";
const SIGN_UP: &str = "App/Authentication/Device/signUp";
const REFRESH: &str = "App/Authentication/Authenticator/refresh";

#[derive(Default)]
struct Session {
    token: String,
    user_id: String,
    authenticated: Option<Instant>,
    profile_loaded: bool,
    play_ref: String,
}
impl Session {
    fn valid(&self) -> bool {
        !self.token.is_empty() && self.authenticated.is_some_and(|at| at.elapsed() < AUTH_TTL)
    }
}
pub(super) struct Gz360 {
    root: Url,
    public_key: RsaPublicKey,
    response_key: RsaPrivateKey,
    session: Mutex<Session>,
}
fn config(site: &Value) -> Result<Value> {
    let raw = &site["ext"];
    if raw.to_string().len() > MAX_PARAM {
        bail!("Gz360 ext 超过大小预算");
    }
    let value = match raw {
        Value::Null => json!({}),
        Value::String(value) if value.trim().is_empty() => json!({}),
        Value::String(value) => {
            serde_json::from_str(value).context("Gz360 ext 必须是 JSON 对象")?
        }
        Value::Object(_) => raw.clone(),
        _ => bail!("Gz360 ext 必须是 JSON 对象"),
    };
    if !value.is_object() {
        bail!("Gz360 ext 必须是 JSON 对象");
    }
    if value
        .get("sites")
        .is_some_and(|v| !v.is_null() && !v.is_string())
    {
        bail!("Gz360 sites 必须是字符串");
    }
    Ok(value)
}
pub(super) fn configured_root(site: &Value) -> Result<String> {
    let ext = config(site)?;
    let sites = s(&ext, "sites");
    if sites.is_empty() {
        return Ok(data::ROOTS[0].into());
    }
    let candidates = sites.split(',').collect::<Vec<_>>();
    if candidates.len() > 32 {
        bail!("Gz360 sites 超过候选预算");
    }
    for candidate in &candidates {
        let address = Url::parse(candidate.trim()).context("Gz360 sites 地址无效")?;
        validate_url(&address)?;
    }
    // The installed init uses sites[0]; it never probes the unused fallback list.
    Ok(candidates[0].trim().into())
}
fn seconds() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("Gz360 系统时间无效")?
        .as_secs())
}
fn nonempty(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .map(|key| s(value, key))
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}
fn code(value: &Value) -> Option<u16> {
    text(&value["code"]).parse().ok()
}
fn auth_error(value: &Value) -> bool {
    matches!(code(value), Some(401 | 403))
        || value["msg"]
            .as_str()
            .is_some_and(|msg| msg.contains("登录") || msg.contains("token"))
}
fn identifier(value: &str) -> Result<&str> {
    if value.is_empty()
        || value.len() > 256
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        bail!("Gz360 视频 ID 无效");
    }
    Ok(value)
}
fn rows(value: &Value) -> Result<&Vec<Value>> {
    let rows = value["list"]
        .as_array()
        .context("Gz360 响应缺少 list 数组")?;
    if rows.len() > MAX_ITEMS {
        bail!("Gz360 列表超过项目预算");
    }
    if rows.iter().any(|v| !v.is_object()) {
        bail!("Gz360 列表项目必须是对象");
    }
    Ok(rows)
}
fn blocked(tags: &str) -> bool {
    ["伦理", "成人", "三级"].iter().any(|v| tags.contains(v))
}
fn picture(item: &Value, key: &str) -> Result<String> {
    let picture = s(item, key);
    if picture.len() > MAX_PARAM || picture.chars().any(char::is_control) {
        bail!("Gz360 图片地址无效");
    }
    Ok(if picture.is_empty() {
        String::new()
    } else {
        format!("{picture}@User-Agent={PICTURE_UA}")
    })
}
fn video(item: &Value, home: bool) -> Result<Value> {
    let remarks = s(item, "new_continue");
    Ok(
        json!({"vod_id":s(item,"vod_id"),"vod_name":s(item,if home{"c_name"}else{"vod_name"}),"vod_pic":picture(item,if home{"c_pic"}else{"vod_pic"})?,"vod_remarks":if remarks.is_empty(){format!("评分:{}",s(item,if home{"vod_douban_score"}else{"vod_scroe"}))}else{remarks}}),
    )
}
fn play_params(raw: &str) -> Result<Value> {
    if raw.is_empty() || raw.len() > MAX_PARAM || raw.chars().any(char::is_control) {
        bail!("Gz360 播放参数无效或超过预算");
    }
    let mut result = serde_json::Map::new();
    for field in raw.split('&') {
        if result.len() >= 64 {
            bail!("Gz360 播放参数超过项目预算");
        }
        let (key, value) = field.split_once('=').context("Gz360 播放参数缺少等号")?;
        if key.is_empty()
            || key.len() > 128
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            bail!("Gz360 播放参数名称无效");
        }
        let key = if key == "vod_d_id" { "vod_id" } else { key };
        if result.insert(key.into(), json!(value)).is_some() {
            bail!("Gz360 播放参数存在重复字段");
        }
    }
    // Parameter octets are opaque: Java split never URL-decodes percent escapes or plus signs.
    Ok(Value::Object(result))
}
fn media(raw: &str) -> Result<String> {
    if raw.is_empty() || raw.len() > MAX_PARAM || raw.chars().any(char::is_control) {
        bail!("Gz360 未返回有效媒体地址");
    }
    let mut checked = Url::parse(raw).context("Gz360 媒体地址无效")?;
    checked.set_fragment(None);
    validate_url(&checked)?;
    Ok(raw.into())
}
impl Gz360 {
    pub fn new(site: &Value) -> Result<Self> {
        let root = base_url(site, "baseUrl", &configured_root(site)?)?;
        Ok(Self {
            root,
            public_key: crypto::request_public()?,
            response_key: crypto::response_private()?,
            session: Mutex::new(Session {
                play_ref: data::PLAY_REF.into(),
                ..Default::default()
            }),
        })
    }
    fn headers(&self) -> Value {
        json!({"lang":"zh_cn","User-Agent":"okhttp/3.12.0","Content-Type":"application/x-www-form-urlencoded; charset=UTF-8","code":"GZ0313","version":data::VERSION,"packagename":"com.v54f07a912.t4ee50f184.dbb1e7669f20260721","ver":"3.0.4.8","api-ver":"3.0.4.8","referer":self.root.as_str().trim_end_matches('/')})
    }
    async fn raw(
        &self,
        session: &Session,
        path: &str,
        params: &Value,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let fields = crypto::form(params, &session.token, seconds()?, &self.public_key)?;
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(
                fields
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_str())),
            )
            .finish()
            .into_bytes();
        let (bytes, _) = request
            .send_bytes(
                self.root.join(path)?,
                &self.headers(),
                reqwest::Method::POST,
                Some((body, "application/x-www-form-urlencoded; charset=UTF-8")),
                MAX_RESPONSE_BYTES,
            )
            .await?;
        serde_json::from_slice(&bytes).context("Gz360 接口未返回合法 JSON")
    }
    fn accept_auth(&self, session: &mut Session, response: &Value) -> Result<()> {
        if code(response) != Some(200) {
            bail!("Gz360 设备认证失败");
        }
        let value = crypto::response(response, &self.response_key)?;
        let token = value["token"]
            .as_str()
            .filter(|v| !v.is_empty() && v.len() <= 8192 && !v.chars().any(char::is_control))
            .context("Gz360 认证响应缺少有效 token")?;
        let user_id = value["app_user_id"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| value["app_user_id"].as_u64().map(|v| v.to_string()))
            .filter(|v| !v.is_empty() && v.len() <= 256)
            .context("Gz360 认证响应缺少有效用户 ID")?;
        session.token = token.into();
        session.user_id = user_id;
        session.authenticated = Some(Instant::now());
        Ok(())
    }
    async fn authenticate(&self, session: &mut Session, request: &mut Request<'_>) -> Result<()> {
        if session.valid() {
            return Ok(());
        }
        if !session.token.is_empty() {
            let refreshed = self.raw(session, REFRESH, &json!({}), request).await?;
            if code(&refreshed) == Some(200) {
                return self.accept_auth(session, &refreshed);
            }
            session.token.clear();
            session.authenticated = None;
        }
        let mut params = crypto::device_keys(
            seconds()?,
            OsRng.next_u32(),
            &uuid::Uuid::new_v4().to_string(),
        );
        let response = self.raw(session, SIGN_IN, &params, request).await?;
        let response = if code(&response) == Some(403) {
            params["recommend_id"] = json!("");
            self.raw(session, SIGN_UP, &params, request).await?
        } else {
            response
        };
        self.accept_auth(session, &response)
    }
    async fn api(
        &self,
        session: &mut Session,
        path: &str,
        params: &Value,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        self.authenticate(session, request).await?;
        for attempt in 0..=1 {
            let mut params = params.clone();
            // Detail payloads carry the same session as the envelope, including after reauthentication.
            if params.get("token").is_some() {
                params["token"] = json!(session.token);
            }
            if params.get("token_id").is_some() {
                params["token_id"] = json!(session.user_id);
            }
            let response = self.raw(session, path, &params, request).await?;
            if attempt == 0 && auth_error(&response) {
                session.token.clear();
                session.authenticated = None;
                self.authenticate(session, request).await?;
                continue;
            }
            if code(&response) != Some(200) {
                bail!("Gz360 接口返回错误状态");
            }
            return crypto::response(&response, &self.response_key);
        }
        unreachable!("bounded Gz360 API attempts")
    }
    async fn ready<'a>(&'a self, request: &mut Request<'_>) -> Result<MutexGuard<'a, Session>> {
        let mut session = self.session.lock().await;
        self.authenticate(&mut session, request).await?;
        if !session.profile_loaded {
            let profile = self
                .api(
                    &mut session,
                    "App/UserInfo/getUserInfo",
                    &json!({}),
                    request,
                )
                .await?;
            if let Some(value) = profile.get("playRef") {
                let value = value.as_str().context("Gz360 playRef 必须是字符串")?;
                if !value.is_empty() {
                    let address = Url::parse(value).context("Gz360 playRef 地址无效")?;
                    validate_url(&address)?;
                    session.play_ref = address.to_string();
                }
            }
            session.profile_loaded = true;
        }
        Ok(session)
    }
    async fn listing(
        &self,
        method: &str,
        params: &Value,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let (path, payload, query) = match method {
            "homeVideo" => ("App/IndexList/choiceList", json!({"pid":"1"}), None),
            "search" => {
                if page(params)? != 1 {
                    bail!("Gz360 安装版搜索仅支持第 1 页");
                }
                let keyword = nonempty(params, &["wd", "key"]);
                if keyword.is_empty()
                    || keyword.len() > 512
                    || keyword.chars().any(char::is_control)
                {
                    bail!("Gz360 搜索词为空或超过限制");
                }
                (
                    "App/Index/findMoreVod",
                    json!({"keywords":keyword,"order_val":"1"}),
                    Some(keyword.to_lowercase()),
                )
            }
            _ => {
                let pg = page(params)?;
                let tid = nonempty(params, &["tid", "type_id"]);
                if tid.is_empty() || tid.len() > 32 || !tid.bytes().all(|b| b.is_ascii_digit()) {
                    bail!("Gz360 分类 ID 无效");
                }
                let extend = &params["extend"];
                if !extend.is_null() && !extend.is_object() {
                    bail!("Gz360 extend 必须是对象");
                }
                let mut payload = json!({"tid":tid,"page":pg.to_string(),"pageSize":"30"});
                for (key, default) in [("area", "0"), ("year", "0"), ("sort", "d_id"), ("sub", "0")]
                {
                    if extend
                        .get(key)
                        .is_some_and(|v| !v.is_null() && !v.is_string() && !v.is_number())
                    {
                        bail!("Gz360 筛选值必须是字符串或数字");
                    }
                    let value = s(extend, key);
                    if value.len() > 256 || value.chars().any(char::is_control) {
                        bail!("Gz360 筛选值超过限制");
                    }
                    payload[key] = json!(if value.is_empty() { default } else { &value });
                }
                ("App/IndexList/indexList", payload, None)
            }
        };
        let mut session = self.ready(request).await?;
        let response = self.api(&mut session, path, &payload, request).await?;
        let mut result = Vec::new();
        for item in rows(&response)? {
            if method != "homeVideo" && blocked(&s(item, "tags")) {
                continue;
            }
            if let Some(query) = &query {
                let name = s(item, "vod_name").to_lowercase();
                if !name.contains(query)
                    || ["http", ".com", "澳门", "新葡京"]
                        .iter()
                        .any(|v| name.contains(v))
                {
                    continue;
                }
            }
            result.push(video(item, method == "homeVideo")?);
        }
        Ok(json!({"list":result}))
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        identifier(&id)?;
        let mut session = self.ready(request).await?;
        let metadata = json!({"token_id":session.user_id,"vod_id":id,"mobile_time":seconds()?.to_string(),"token":session.token});
        let response = self
            .api(&mut session, "App/IndexPlay/playInfo", &metadata, request)
            .await?;
        let info = response["vodInfo"]
            .as_object()
            .context("Gz360 详情缺少 vodInfo 对象")?;
        let response = self
            .api(
                &mut session,
                "App/Resource/Vurl/show",
                &json!({"vurl_cloud_id":"2","vod_d_id":id}),
                request,
            )
            .await?;
        let mut episodes = Vec::new();
        for (i, item) in rows(&response)?.iter().enumerate() {
            let play = item["play"]
                .as_object()
                .context("Gz360 剧集缺少 play 对象")?;
            let selected = ["3840", "2160", "1080", "720", "480", "360", "240"]
                .iter()
                .find_map(|quality| {
                    play.get(*quality)
                        .and_then(|value| value["param"].as_str())
                        .filter(|v| !v.is_empty())
                        .map(|param| (*quality, param))
                });
            let Some((quality, param)) = selected else {
                continue;
            };
            play_params(param)?;
            let title = item["title"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| (i + 1).to_string());
            if title.len() > 1024 {
                bail!("Gz360 剧集名称超过大小预算");
            }
            let title = title
                .chars()
                .map(|c| {
                    if c.is_control() || matches!(c, '$' | '#' | '|') {
                        ' '
                    } else {
                        c
                    }
                })
                .collect::<String>();
            episodes.push(format!(
                "{} [{}P]{}{}{}",
                title,
                quality,
                '$',
                TOKEN,
                URL_SAFE_NO_PAD.encode(param.as_bytes())
            ));
        }
        if episodes.is_empty() {
            bail!("Gz360 未返回可用剧集参数");
        }
        let info = Value::Object(info.clone());
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":s(&info,"vod_name"),"vod_pic":picture(&info,"vod_pic")?,"vod_remarks":s(&info,"new_continue"),"vod_year":s(&info,"vod_addtime"),"vod_area":s(&info,"vod_area"),"vod_actor":s(&info,"vod_actor"),"vod_director":s(&info,"vod_director"),"vod_content":s(&info,"vod_use_content"),"vod_play_from":"瓜子视频","vod_play_url":episodes.join("#")}]}),
        )
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = params["id"].as_str().context("Gz360 播放需要字符串 ID")?;
        if id.len() > 128 * 1024 {
            bail!("Gz360 播放 ID 超过大小预算");
        }
        let raw = if let Some(encoded) = id.strip_prefix(TOKEN) {
            URL_SAFE_NO_PAD
                .decode(encoded)
                .context("Gz360 播放 ID 编码无效")?
        } else {
            crypto::decode64(id, MAX_PARAM)?
        };
        let raw = std::str::from_utf8(&raw).context("Gz360 播放参数不是 UTF-8")?;
        let payload = play_params(raw)?;
        let mut session = self.ready(request).await?;
        let response = self
            .api(
                &mut session,
                "App/Resource/VurlDetail/showOne",
                &payload,
                request,
            )
            .await?;
        Ok(
            json!({"parse":0,"playUrl":"","url":media(response["url"].as_str().context("Gz360 播放响应缺少 URL")?)?,"header":{"User-Agent":"Lavf/57.83.100","Referer":session.play_ref}}),
        )
    }
}
impl SourceAdapter for Gz360 {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" => {
                    let mut home = json!({"class":[{"type_id":"1","type_name":"电影"},{"type_id":"2","type_name":"剧集"},{"type_id":"3","type_name":"综艺"},{"type_id":"4","type_name":"动漫"},{"type_id":"64","type_name":"短剧"}]});
                    if params["filter"].as_bool().unwrap_or(true) {
                        home["filters"] =
                            serde_json::from_str(data::FILTERS).context("Gz360 内置筛选无效")?;
                    }
                    Ok(home)
                }
                "homeVideo" | "category" | "search" => self.listing(method, params, request).await,
                "detail" => self.detail(params, request).await,
                "player" => self.player(params, request).await,
                _ => bail!("Gz360 不支持该能力"),
            }
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Bytes, http::Uri, routing::any};
    use base64::engine::general_purpose::STANDARD;
    use rsa::Pkcs1v15Encrypt;
    use std::sync::{Arc, Mutex as StdMutex};

    type AuthCalls = Arc<StdMutex<Vec<(String, String)>>>;
    struct AuthFixture {
        site: Value,
        calls: AuthCalls,
        task: tokio::task::JoinHandle<()>,
    }
    impl Drop for AuthFixture {
        fn drop(&mut self) {
            self.task.abort();
        }
    }
    fn auth_envelope(value: Value) -> String {
        let key = b"response-key-123";
        let iv = b"response-iv--123";
        let cipher = crypto::encrypt(key, iv, value.to_string().as_bytes()).unwrap();
        let private = crypto::response_private().unwrap();
        let wrapped = RsaPublicKey::from(&private)
            .encrypt(
                &mut OsRng,
                Pkcs1v15Encrypt,
                json!({"key":std::str::from_utf8(key).unwrap(),"iv":std::str::from_utf8(iv).unwrap()})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap();
        json!({"code":200,"data":{"response_key":cipher.iter().map(|b|format!("{b:02X}")).collect::<String>(),"keys":STANDARD.encode(wrapped)}}).to_string()
    }
    impl AuthFixture {
        async fn new(refresh: String) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let site = json!({"spiderClass":"com.github.catvod.spider.Gz360","ext":{"sites":base},"native":{"baseUrl":base}});
            let calls = AuthCalls::default();
            let signed_in = auth_envelope(json!({"token":"new-device-token","app_user_id":23}));
            let app = Router::new().fallback(any({
                let calls = calls.clone();
                move |uri: Uri, body: Bytes| {
                    let calls = calls.clone();
                    let refresh = refresh.clone();
                    let signed_in = signed_in.clone();
                    async move {
                        let fields = url::form_urlencoded::parse(&body)
                            .into_owned()
                            .collect::<std::collections::HashMap<_, _>>();
                        assert_eq!(fields["token_id"], "");
                        calls
                            .lock()
                            .unwrap()
                            .push((uri.path().to_owned(), fields["token"].clone()));
                        if uri.path() == "/App/Authentication/Authenticator/refresh" {
                            refresh
                        } else {
                            assert_eq!(uri.path(), "/App/Authentication/Device/signIn");
                            signed_in
                        }
                    }
                }
            }));
            let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            Self { site, calls, task }
        }
    }
    fn expired_session() -> Session {
        Session {
            token: "expired-device-token".into(),
            user_id: "old-device-id".into(),
            authenticated: Some(Instant::now() - AUTH_TTL),
            ..Default::default()
        }
    }
    #[tokio::test]
    async fn expired_session_refreshes_once_and_reuses_the_new_session() {
        let fixture = AuthFixture::new(auth_envelope(
            json!({"token":"refreshed-device-token","app_user_id":"refreshed-device-id"}),
        ))
        .await;
        let adapter = Gz360::new(&fixture.site).unwrap();
        let cancel = CancellationToken::new();
        let mut request = Request::new(&fixture.site, 5.0, &cancel).unwrap();
        let mut session = expired_session();
        adapter
            .authenticate(&mut session, &mut request)
            .await
            .unwrap();
        assert_eq!(session.token, "refreshed-device-token");
        assert_eq!(session.user_id, "refreshed-device-id");
        assert!(session.valid());
        adapter
            .authenticate(&mut session, &mut request)
            .await
            .unwrap();
        assert_eq!(
            *fixture.calls.lock().unwrap(),
            vec![(
                "/App/Authentication/Authenticator/refresh".into(),
                "expired-device-token".into()
            )]
        );
    }
    #[tokio::test]
    async fn failed_refresh_attempts_one_device_signin_with_a_cleared_token() {
        let fixture = AuthFixture::new(json!({"code":401}).to_string()).await;
        let adapter = Gz360::new(&fixture.site).unwrap();
        let cancel = CancellationToken::new();
        let mut request = Request::new(&fixture.site, 5.0, &cancel).unwrap();
        let mut session = expired_session();
        adapter
            .authenticate(&mut session, &mut request)
            .await
            .unwrap();
        assert_eq!(session.token, "new-device-token");
        assert_eq!(session.user_id, "23");
        assert_eq!(
            *fixture.calls.lock().unwrap(),
            vec![
                (
                    "/App/Authentication/Authenticator/refresh".into(),
                    "expired-device-token".into()
                ),
                ("/App/Authentication/Device/signIn".into(), String::new())
            ]
        );
    }
    #[tokio::test]
    async fn malformed_refresh_and_exhausted_http_budget_do_not_retry() {
        let fixture =
            AuthFixture::new(auth_envelope(json!({"token":"private-invalid-session"}))).await;
        let adapter = Gz360::new(&fixture.site).unwrap();
        let cancel = CancellationToken::new();
        let mut request = Request::new(&fixture.site, 5.0, &cancel).unwrap();
        let mut session = expired_session();
        let error = format!(
            "{:#}",
            adapter
                .authenticate(&mut session, &mut request)
                .await
                .unwrap_err()
        );
        assert!(!error.contains("private-invalid-session"));
        assert_eq!(fixture.calls.lock().unwrap().len(), 1);
        request.remaining = 0;
        let error = adapter
            .authenticate(&mut session, &mut request)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("HTTP 请求预算"));
        assert_eq!(fixture.calls.lock().unwrap().len(), 1);
    }
    #[test]
    fn session_expiry_and_opaque_parameter_aliases_match_the_installed_protocol() {
        let mut session = Session {
            token: "fixture".into(),
            authenticated: Some(Instant::now()),
            ..Default::default()
        };
        assert!(session.valid());
        session.authenticated = Some(Instant::now() - AUTH_TTL);
        assert!(!session.valid());
        session.authenticated = Some(Instant::now());
        session.token.clear();
        assert!(!session.valid());
        assert_eq!(
            play_params("vod_d_id=1&sig=a%2Fb+keep==&opaque=$5#part").unwrap(),
            json!({"vod_id":"1","sig":"a%2Fb+keep==","opaque":"$5#part"})
        );
        assert!(play_params("vod_d_id=1&vod_id=2").is_err());
    }
}
