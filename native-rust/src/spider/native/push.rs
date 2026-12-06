// Push owns detail/player only in the installed archive (SHA-256
// e1558868207ffcae7f2fb9f0cd5c4190176a679034ef08630ff299f03745cf0f).
// Cloud protocols remain in the shared Rust provider; local files never enter
// the renderer as file:// URLs.
use super::*;
use regex::Regex;
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
};
use tokio::io::AsyncReadExt;

const MAX_FIELD: usize = 8192;
const MAX_DIRECTORY_ENTRIES: usize = 4096;
const MAX_SUBTITLES: usize = 64;
const MAX_RESOURCES: usize = 4096;
const COVER: &str = "https://pic.rmb.bdstatic.com/bjh/1d0b02d0f57f0a42201f92caba5107ed.jpeg";
const MAX_SUBTITLE_BYTES: usize = crate::subtitle::MAX_SUBTITLE_BYTES;

#[derive(Clone, PartialEq)]
enum Location {
    File(PathBuf),
    Remote(Url),
}
#[derive(Clone, PartialEq)]
struct Resource {
    kind: &'static str,
    location: Location,
    content_type: &'static str,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    kind: String,
    id: String,
}
pub(super) struct Push {
    cloud: Arc<dyn SourceAdapter>,
    resources: Mutex<HashMap<String, Resource>>,
}
impl Push {
    pub fn new(cloud: Arc<dyn SourceAdapter>) -> Self {
        Self {
            cloud,
            resources: Mutex::new(HashMap::new()),
        }
    }
    async fn register(&self, resource: Resource) -> Result<Value> {
        let mut resources = self.resources.lock().await;
        let id = if let Some((id, _)) = resources.iter().find(|(_, value)| **value == resource) {
            id.clone()
        } else {
            if resources.len() >= MAX_RESOURCES {
                bail!("Push 本实例媒体目标超过预算；请重新初始化");
            }
            let id = uuid::Uuid::new_v4().to_string();
            resources.insert(id.clone(), resource.clone());
            id
        };
        Ok(json!({"kind":resource.kind,"id":id}))
    }
    async fn cloud_call(
        &self,
        method: &str,
        params: &Value,
        provider: Option<&str>,
        request: &mut Request<'_>,
    ) -> Result<Value> {
        let mut params = params.clone();
        let fields = params.as_object_mut().context("Push 参数必须为对象")?;
        if let Some(provider) = provider {
            fields.insert("cloudProvider".into(), json!(provider));
        }
        if method == "player" {
            let id = field(&params, "id")?;
            let mut parts = id.split('+').collect::<Vec<_>>();
            while parts.last() == Some(&"") {
                parts.pop();
            }
            params["legacyParts"] = json!(parts);
        }
        self.cloud.call(method, &params, request).await
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = params["ids"]
            .as_array()
            .filter(|ids| ids.len() == 1)
            .and_then(|ids| ids[0].as_str())
            .context("Push 详情需要一个字符串 ID")?;
        let id = checked(id)?.trim();
        if let Some((provider, link)) = share_target(id)? {
            let mut params = params.clone();
            params["ids"] = json!([link]);
            params["id"] = json!(link);
            return self
                .cloud_call("detail", &params, Some(provider), request)
                .await;
        }
        let name = if id.starts_with("file://") {
            local_path(id)?
                .file_name()
                .and_then(|name| name.to_str())
                .context("Push 本地文件名无效")?
                .to_owned()
        } else {
            id.to_owned()
        };
        let play_id = if id.starts_with("http") {
            id.replace('#', "***")
        } else {
            id.to_owned()
        };
        let episode = format!("播放${play_id}");
        let playlist = [episode.as_str(); 3].join("$$$");
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":name,"vod_tag":"FongMi","vod_pic":COVER,"vod_play_from":"直连$$$嗅探$$$解析","vod_play_url":playlist}]}),
        )
    }
    async fn player(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = field(params, "id")?;
        let id = if id.starts_with("http") {
            id.replace("***", "#")
        } else {
            id.to_owned()
        };
        let flag = params["flag"].as_str().context("Push flag 必须为字符串")?;
        if flag.len() > MAX_FIELD || flag.chars().any(char::is_control) {
            bail!("Push flag 过长或含控制字符");
        }
        match flag {
            "直连" => self.direct(&id, request).await,
            "解析" | "嗅探" => {
                http_url(&id)?;
                Ok(json!({"parse":1,"jx":if flag == "解析" {1} else {0},"url":id}))
            }
            _ => {
                let provider = if id.starts_with("ali-play:") {
                    Some("ali")
                } else if id.starts_with("baidu-play:") {
                    Some("baidu")
                } else if id.starts_with("guangya-play:") {
                    Some("guangya")
                } else if super::pan123::accepts_player(&id) {
                    Some("pan123")
                } else if flag.contains("夸克") {
                    Some("quark")
                } else if flag.contains("UC") {
                    Some("uc")
                } else if flag.contains("B度") {
                    Some("baidu")
                } else if flag.starts_with("GY") {
                    Some("guangya")
                } else if flag.starts_with("123") {
                    Some("pan123")
                } else if id.starts_with("quark-uc-play:") {
                    None
                } else {
                    Some("ali")
                };
                let mut params = params.clone();
                params["id"] = json!(id);
                self.cloud_call("player", &params, provider, request).await
            }
        }
    }
    async fn direct(&self, id: &str, request: &mut Request<'_>) -> Result<Value> {
        let mut result = json!({"parse":0,"jx":0,"url":id,"header":public_request_headers()});
        let subtitles = if id.starts_with("file://") {
            let path = canonical_file(&local_path(id)?).await?;
            result["url"] = json!("");
            result["pushMedia"] = self
                .register(Resource {
                    kind: "file",
                    content_type: media_mime(extension(
                        path.file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or(""),
                    )),
                    location: Location::File(path.clone()),
                })
                .await?;
            self.local_subtitles(&path).await?
        } else {
            http_url(id)?;
            let subtitles = self.remote_subtitles(id, &mut result, request).await?;
            if !subtitles.is_empty() {
                result["url"] = json!("");
                result["type"] = json!(extension(id));
                result["pushMedia"] = self
                    .register(Resource {
                        kind: "remote",
                        location: Location::Remote(http_url(id)?),
                        content_type: media_mime(extension(id)),
                    })
                    .await?;
            }
            subtitles
        };
        result["subtitles"] = json!(subtitles);
        Ok(result)
    }
    async fn local_subtitles(&self, media: &Path) -> Result<Vec<Value>> {
        let parent = media.parent().context("Push 本地文件没有父目录")?;
        let mut entries = tokio::fs::read_dir(parent)
            .await
            .context("Push 无法读取本地字幕目录")?;
        let mut count = 0;
        let mut paths = Vec::new();
        while let Some(entry) = entries
            .next_entry()
            .await
            .context("Push 字幕目录读取失败")?
        {
            count += 1;
            if count > MAX_DIRECTORY_ENTRIES {
                bail!("Push 本地字幕目录超过4096项预算");
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let format = extension(name);
            if subtitle_mime(format).is_none() {
                continue;
            }
            let kind = entry
                .file_type()
                .await
                .context("Push 字幕文件类型读取失败")?;
            if !kind.is_file() || kind.is_symlink() {
                continue;
            }
            let path = canonical_file(&entry.path()).await?;
            if paths.len() >= MAX_SUBTITLES {
                bail!("Push 本地字幕超过64项预算");
            }
            paths.push((name.to_owned(), path));
        }
        paths.sort_by(|a, b| a.0.cmp(&b.0));
        let mut subtitles = Vec::with_capacity(paths.len());
        for (name, path) in paths {
            let format = subtitle_mime(extension(&name)).expect("filtered subtitle extension");
            let target = self
                .register(Resource {
                    kind: "subtitle",
                    location: Location::File(path),
                    content_type: format,
                })
                .await?;
            subtitles.push(json!({"name":stem(&name),"type":format,"url":"","pushMedia":target}));
        }
        Ok(subtitles)
    }
    async fn remote_subtitles(
        &self,
        id: &str,
        result: &mut Value,
        request: &mut Request<'_>,
    ) -> Result<Vec<Value>> {
        let mut subtitles = Vec::new();
        if !id.starts_with("http://") || !matches!(extension(id), "mp4" | "mkv") {
            return Ok(subtitles);
        }
        for format in ["srt", "ass"] {
            let address = http_url(&format!("{}.{format}", stem(id)))?;
            let response = fetch_subtitle(address.clone(), request).await;
            let body = match response {
                Ok((404, _, _)) => continue,
                Ok((200, bytes, content_type)) => decode_subtitle(&bytes, &content_type),
                Ok(_) | Err(_) if request.cancel.is_cancelled() => bail!("请求已取消"),
                Ok(_) | Err(_) => {
                    result["subtitleError"] = json!("Push 同名字幕探测未全部成功");
                    continue;
                }
            };
            let body = match body {
                Ok(body) => body,
                Err(_) => {
                    result["subtitleError"] = json!("Push 同名字幕编码无效");
                    continue;
                }
            };
            if body.encode_utf16().count() < 100 {
                continue;
            }
            let name = address
                .path_segments()
                .and_then(|mut segments| segments.next_back())
                .unwrap_or("字幕")
                .to_owned();
            let content_type = subtitle_mime(format).expect("constant subtitle extension");
            let target = self
                .register(Resource {
                    kind: "subtitle",
                    location: Location::Remote(address),
                    content_type,
                })
                .await?;
            subtitles.push(json!({"name":name,"type":content_type,"url":"","pushMedia":target}));
        }
        Ok(subtitles)
    }
    async fn media(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let target = &params["target"];
        if target.get("id").is_none() || target.get("provider").is_some() {
            return self.cloud_call("media", params, None, request).await;
        }
        let target: Target =
            serde_json::from_value(target.clone()).context("Push 媒体目标结构无效")?;
        if !matches!(target.kind.as_str(), "file" | "remote" | "subtitle")
            || !uuid::Uuid::parse_str(&target.id).is_ok_and(|id| id.to_string() == target.id)
        {
            bail!("Push 媒体目标无效");
        }
        if !params["resource"].is_null()
            || !matches!(
                params.get("forceRefresh"),
                None | Some(Value::Null | Value::Bool(false))
            )
        {
            bail!("Push 本地媒体不接受子资源或强制刷新");
        }
        let resource = self
            .resources
            .lock()
            .await
            .get(&target.id)
            .filter(|resource| resource.kind == target.kind)
            .cloned()
            .context("Push 媒体目标不存在或已失效")?;
        match resource.location {
            Location::File(path) => {
                let canonical = canonical_file(&path).await?;
                if canonical != path {
                    bail!("Push 本地媒体目标已发生变化");
                }
                if target.kind == "file" {
                    return Ok(
                        json!({"localFile":path.to_str().context("Push 本地路径编码无效")?,"contentType":resource.content_type}),
                    );
                }
                let file = tokio::fs::File::open(&path)
                    .await
                    .context("Push 字幕无法读取")?;
                if file
                    .metadata()
                    .await
                    .context("Push 字幕元数据读取失败")?
                    .len()
                    > MAX_SUBTITLE_BYTES as u64
                {
                    bail!("Push 字幕超过4MiB预算");
                }
                let mut bytes = Vec::new();
                file.take(MAX_SUBTITLE_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)
                    .await
                    .context("Push 字幕读取失败")?;
                let body = decode_subtitle(&bytes, "")?;
                Ok(
                    json!({"body":body,"contentType":format!("{}; charset=utf-8",resource.content_type)}),
                )
            }
            Location::Remote(address) => {
                if target.kind == "remote" {
                    return Ok(json!({"url":address.as_str(),"header":public_request_headers()}));
                }
                let (status, bytes, content_type) = fetch_subtitle(address, request).await?;
                if status != 200 {
                    bail!("Push 字幕 HTTP {status}");
                }
                let body = decode_subtitle(&bytes, &content_type)?;
                Ok(
                    json!({"body":body,"contentType":format!("{}; charset=utf-8",resource.content_type)}),
                )
            }
        }
    }
}

fn checked(value: &str) -> Result<&str> {
    if value.trim().is_empty() || value.len() > MAX_FIELD || value.chars().any(char::is_control) {
        bail!("Push 标识为空、过长或含控制字符");
    }
    Ok(value)
}
fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    checked(
        value[key]
            .as_str()
            .with_context(|| format!("Push {key} 必须为字符串"))?,
    )
}
pub(super) fn share_target(raw: &str) -> Result<Option<(&'static str, String)>> {
    if let Ok(url) = Url::parse(raw)
        && matches!(url.scheme(), "http" | "https")
    {
        return share_provider(&url)
            .map(|provider| provider.map(|provider| (provider, raw.into())));
    }
    if raw.starts_with("www.") || raw.starts_with("pan.") || raw.starts_with("drive.uc.cn/") {
        let link = format!("https://{raw}");
        if let Ok(url) = Url::parse(&link) {
            return share_provider(&url).map(|provider| provider.map(|provider| (provider, link)));
        }
    }
    static LINK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"https?://[^\s<>\"']+"#).expect("constant Push share link regex")
    });
    let mut links = Vec::new();
    for link in LINK.find_iter(raw).take(64) {
        let url = http_url(link.as_str())?;
        if let Some(provider) = share_provider(&url)? {
            links.push((provider, link.as_str().to_owned()));
        }
    }
    for provider in ["ali", "quark", "uc", "123", "baidu", "guangya"] {
        if let Some(index) = links.iter().position(|(kind, _)| *kind == provider) {
            return Ok(Some(links.swap_remove(index)));
        }
    }
    Ok(None)
}
fn share_provider(url: &Url) -> Result<Option<&'static str>> {
    if !url.username().is_empty() || url.password().is_some() {
        bail!("Push 地址必须为无凭据的 HTTP(S) 地址");
    }
    if super::pan123::accepts_share(url.as_str()) {
        return Ok(Some("123"));
    }
    if !matches!(url.scheme(), "http" | "https") || !url.path().starts_with("/s/") {
        return Ok(None);
    }
    let provider = match url.host_str().unwrap_or("") {
        "www.aliyundrive.com" | "www.alipan.com" => "ali",
        "pan.quark.cn" => "quark",
        "drive.uc.cn" => "uc",
        "pan.baidu.com" if url.path().starts_with("/s/1") && url.path().len() > 4 => "baidu",
        "guangyapan.com" | "www.guangyapan.com" if url.path().len() > 3 => "guangya",
        _ => return Ok(None),
    };
    http_url(url.as_str())?;
    Ok(Some(provider))
}
fn http_url(raw: &str) -> Result<Url> {
    checked(raw)?;
    let url = Url::parse(raw).context("Push HTTP 地址无效")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("Push 地址必须为无凭据的 HTTP(S) 地址");
    }
    Ok(url)
}
fn local_path(raw: &str) -> Result<PathBuf> {
    checked(raw)?;
    let url = Url::parse(raw).context("Push 本地文件地址无效")?;
    if url.scheme() != "file"
        || url.host_str().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || raw.contains('\\')
    {
        bail!("Push 本地文件不接受网络、设备、查询参数或片段地址");
    }
    let path = url
        .to_file_path()
        .map_err(|()| anyhow::anyhow!("Push 本地路径无效"))?;
    validate_local_path(&path, false)?;
    Ok(path)
}
fn validate_local_path(path: &Path, canonical: bool) -> Result<()> {
    if !path.is_absolute() {
        bail!("Push 本地路径必须为绝对路径");
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        for component in path.components() {
            match component {
                Component::Prefix(prefix) => match prefix.kind() {
                    Prefix::Disk(_) => {}
                    Prefix::VerbatimDisk(_) if canonical => {}
                    _ => bail!("Push 拒绝网络或设备文件路径"),
                },
                Component::Normal(name) => {
                    let name = name.to_str().context("Push 本地路径编码无效")?;
                    let base = name.split('.').next().unwrap_or("").to_ascii_uppercase();
                    if name.contains(':')
                        || name.ends_with([' ', '.'])
                        || matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                        || (base.len() == 4
                            && (base.starts_with("COM") || base.starts_with("LPT"))
                            && matches!(base.as_bytes()[3], b'1'..=b'9'))
                    {
                        bail!("Push 拒绝设备或备用数据流路径");
                    }
                }
                _ => {}
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = canonical;
        if path.starts_with("/dev") || path.starts_with("/proc") || path.starts_with("/sys") {
            bail!("Push 拒绝设备或系统虚拟路径");
        }
    }
    Ok(())
}
async fn canonical_file(path: &Path) -> Result<PathBuf> {
    let metadata = tokio::fs::symlink_metadata(path)
        .await
        .context("Push 本地文件不可访问")?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        bail!("Push 本地目标必须为普通文件");
    }
    let path = tokio::fs::canonicalize(path)
        .await
        .context("Push 无法解析本地文件路径")?;
    validate_local_path(&path, true)?;
    Ok(path)
}
fn extension(raw: &str) -> &str {
    raw.rsplit_once('.').map_or(raw, |(_, extension)| extension)
}
fn stem(raw: &str) -> &str {
    raw.rsplit_once('.').map_or(raw, |(stem, _)| stem)
}
fn subtitle_mime(extension: &str) -> Option<&'static str> {
    match extension {
        "srt" => Some("application/x-subrip"),
        "ass" | "ssa" => Some("text/x-ssa"),
        "vtt" => Some("text/vtt"),
        _ => None,
    }
}
fn media_mime(extension: &str) -> &'static str {
    match extension.to_ascii_lowercase().as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "ts" => "video/mp2t",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        "ogg" => "audio/ogg",
        _ => "application/octet-stream",
    }
}
fn public_request_headers() -> Value {
    json!({"User-Agent":ali::UA,"Accept":"*/*"})
}
async fn fetch_subtitle(address: Url, request: &mut Request<'_>) -> Result<(u16, Vec<u8>, String)> {
    let saved = std::mem::replace(&mut request.headers, json!({}));
    let origin = std::mem::replace(&mut request.header_origin, address.origin());
    let result = request
        .send_bytes_status(
            address,
            &public_request_headers(),
            reqwest::Method::GET,
            None,
            MAX_SUBTITLE_BYTES,
        )
        .await;
    request.headers = saved;
    request.header_origin = origin;
    result
}
fn decode_subtitle(bytes: &[u8], content_type: &str) -> Result<String> {
    if bytes.len() > MAX_SUBTITLE_BYTES {
        bail!("Push 字幕超过4MiB预算");
    }
    let (body, invalid) = if let Some((encoding, _)) = encoding_rs::Encoding::for_bom(bytes) {
        let (body, _, invalid) = encoding.decode(bytes);
        (body.into_owned(), invalid)
    } else if let Some(charset) = content_type.split(';').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        key.eq_ignore_ascii_case("charset").then_some(value)
    }) {
        let encoding =
            encoding_rs::Encoding::for_label(charset.trim_matches(['\"', '\'']).as_bytes())
                .context("Push 字幕声明了不支持的编码")?;
        let (body, _, invalid) = encoding.decode(bytes);
        (body.into_owned(), invalid)
    } else if let Ok(body) = std::str::from_utf8(bytes) {
        (body.to_owned(), false)
    } else {
        let (body, _, invalid) = encoding_rs::GB18030.decode(bytes);
        (body.into_owned(), invalid)
    };
    if invalid || body.contains('\0') {
        bail!("Push 字幕编码无效");
    }
    Ok(body.trim_start_matches('\u{feff}').to_owned())
}
impl SourceAdapter for Push {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "detail" => self.detail(params, request).await,
                "player" => self.player(params, request).await,
                "media" => self.media(params, request).await,
                _ => bail!("Push 没有 {method} 的已安装协议实现"),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RecordingCloud;
    impl SourceAdapter for RecordingCloud {
        fn call<'a>(
            &'a self,
            method: &'a str,
            params: &'a Value,
            _request: &'a mut Request<'_>,
        ) -> BoxFuture<'a, Result<Value>> {
            Box::pin(async move { Ok(json!({"method":method,"params":params})) })
        }
    }

    #[tokio::test]
    async fn cloud_dispatch_preserves_exact_detail_inheritance_and_provider_priority() {
        let push = Push::new(Arc::new(RecordingCloud));
        let cancel = CancellationToken::new();
        let mut request = Request::new(
            &json!({"spiderClass":"com.github.catvod.spider.Ali"}),
            5.0,
            &cancel,
        )
        .unwrap();
        for (link, provider) in [
            ("https://www.alipan.com/s/share/folder/folder", "ali"),
            ("https://www.aliyundrive.com/s/share", "ali"),
            ("https://pan.quark.cn/s/share?pwd=fixture", "quark"),
            ("https://drive.uc.cn/s/share?passcode=fixture", "uc"),
            ("https://pan.baidu.com/s/1share?pwd=fixture", "baidu"),
            ("https://pan.baidu.com/s/1share", "baidu"),
            ("https://www.guangyapan.com/s/share", "guangya"),
            ("https://www.123pan.com/s/share", "123"),
            ("https://123865.com/ps/share.html?pwd=code", "123"),
            ("https://1234.share.123pan.cn/123pan/share", "123"),
        ] {
            let result = push
                .detail(&json!({"ids":[link]}), &mut request)
                .await
                .unwrap();
            assert_eq!(result["method"], "detail");
            assert_eq!(result["params"]["cloudProvider"], provider);
            assert_eq!(result["params"]["ids"], json!([link]));
            assert_eq!(result["params"]["id"], link);
        }
        let message = "分享：https://pan.quark.cn/s/one https://www.alipan.com/s/two";
        let result = push
            .detail(&json!({"ids":[message]}), &mut request)
            .await
            .unwrap();
        assert_eq!(result["params"]["cloudProvider"], "ali");
        assert_eq!(result["params"]["id"], "https://www.alipan.com/s/two");
        for link in [
            "https://www.guangyapan.com.evil.invalid/s/spoof",
            "https://www.alipan.com.evil.invalid/s/spoof",
            "https://pan.baidu.com/s/1",
            "https://pan.baidu.com.evil.invalid/s/1share",
            "https://www.123pan.com.evil.invalid/s/share",
            "https://www.123evil.invalid/s/share",
            "https://abc.share.123pan.cn/s/share",
        ] {
            let result = push
                .detail(&json!({"ids":[link]}), &mut request)
                .await
                .unwrap();
            assert_eq!(result["list"][0]["vod_play_from"], "直连$$$嗅探$$$解析");
            assert!(result["method"].is_null());
        }
    }

    #[test]
    fn public_baidu_shares_require_an_exact_host_valid_path_and_no_credentials() {
        assert_eq!(
            share_target("https://pan.baidu.com/s/1share_id")
                .unwrap()
                .unwrap()
                .0,
            "baidu"
        );
        for raw in [
            "https://pan.baidu.com/s/1",
            "https://pan.baidu.com/s/other",
            "https://pan.baidu.com.evil.invalid/s/1share",
        ] {
            assert!(share_target(raw).unwrap().is_none());
        }
        assert!(share_target("https://user:private@pan.baidu.com/s/1share").is_err());
        assert!(share_target("https://user:private@www.123pan.com/s/share").is_err());
    }

    #[tokio::test]
    async fn cloud_player_preserves_legacy_plus_parts_flags_and_internal_media_targets() {
        let push = Push::new(Arc::new(RecordingCloud));
        let cancel = CancellationToken::new();
        let mut request = Request::new(
            &json!({"spiderClass":"com.github.catvod.spider.Ali"}),
            5.0,
            &cancel,
        )
        .unwrap();
        for (flag, id, provider) in [
            ("夸克原画", "share+token+file+", Some("quark")),
            ("UC转码", "share+token+file", Some("uc")),
            ("B度", "share+pwd+file", Some("baidu")),
            ("GY原画", "guangya-play:fixture", Some("guangya")),
            ("原画", "baidu-play:fixture", Some("baidu")),
            ("123原画", "pan123-play:fixture", Some("pan123")),
            ("夸克原画", "pan123-play:fixture", Some("pan123")),
            ("unknown", "share+file", Some("ali")),
            ("", "share+file", Some("ali")),
            ("夸克", "ali-play:fixture", Some("ali")),
            ("原画", "quark-uc-play:fixture", None),
        ] {
            let result = push
                .player(&json!({"flag":flag,"id":id}), &mut request)
                .await
                .unwrap();
            assert_eq!(result["method"], "player");
            assert_eq!(result["params"]["cloudProvider"], json!(provider));
            assert_eq!(result["params"]["flag"], flag);
            assert_eq!(result["params"]["id"], id);
            let mut expected = id.split('+').collect::<Vec<_>>();
            while expected.last() == Some(&"") {
                expected.pop();
            }
            assert_eq!(result["params"]["legacyParts"], json!(expected));
        }
        let params = json!({"target":{"provider":"quark","kind":"share","shareId":"share","fileId":"file"},"resource":null,"forceRefresh":false});
        let result = push.media(&params, &mut request).await.unwrap();
        assert_eq!(result["params"], params);
        assert_eq!(result["method"], "media");
    }

    #[tokio::test]
    async fn resource_registration_reuses_identity_and_enforces_instance_budget() {
        let push = Push::new(Arc::new(RecordingCloud));
        let resource = |index| Resource {
            kind: "remote",
            location: Location::Remote(
                Url::parse(&format!("https://media.invalid/{index}.mp4")).unwrap(),
            ),
            content_type: "video/mp4",
        };
        let first = push.register(resource(0)).await.unwrap();
        assert_eq!(push.register(resource(0)).await.unwrap(), first);
        for index in 1..MAX_RESOURCES {
            push.register(resource(index)).await.unwrap();
        }
        assert!(
            push.register(resource(MAX_RESOURCES))
                .await
                .unwrap_err()
                .to_string()
                .contains("预算")
        );
        assert_eq!(push.register(resource(0)).await.unwrap(), first);
    }
}
