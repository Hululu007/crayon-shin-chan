use super::*;
use crate::accounts::Provider;
use anyhow::Context as _;
use serde::{Deserialize, Serialize};

const HOST: &str = "crayon-inline.invalid";
const PREFIX: &str = "/native/";
const MAX_SESSIONS: usize = 16;
const MAX_TARGETS: usize = 128;
const MAX_BYTES: usize = 1024 * 1024;
const TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AliTarget {
    kind: String,
    share_id: String,
    file_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    template_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subtitle_index: Option<usize>,
}
impl AliTarget {
    fn parse(value: &Value) -> Result<Self> {
        let target: Self = serde_json::from_value(value.clone()).context("原生媒体目标结构无效")?;
        anyhow::ensure!(
            matches!(
                target.kind.as_str(),
                "preview" | "open" | "share" | "subtitle" | "previewSubtitle"
            ),
            "原生媒体目标类型无效"
        );
        for value in [&target.share_id, &target.file_id] {
            anyhow::ensure!(
                !value.is_empty() && value.len() <= 8192 && !value.chars().any(char::is_control),
                "原生媒体目标标识无效"
            );
        }
        anyhow::ensure!(
            target.template_id.len() <= 8192 && !target.template_id.chars().any(char::is_control),
            "原生媒体清晰度标识无效"
        );
        anyhow::ensure!(
            (target.kind == "preview") != target.template_id.is_empty(),
            "原生媒体清晰度与目标类型不匹配"
        );
        anyhow::ensure!(
            if target.kind == "previewSubtitle" {
                target.subtitle_index.is_some_and(|index| index < 64)
            } else {
                target.subtitle_index.is_none()
            },
            "原生字幕下标与目标类型不匹配"
        );
        Ok(target)
    }
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CloudTarget {
    provider: String,
    kind: String,
    share_id: String,
    file_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    template_id: String,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct PushTarget {
    kind: String,
    id: String,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct JianpianTarget {
    kind: String,
    id: String,
}

#[derive(Clone, Serialize, PartialEq)]
#[serde(untagged)]
enum Target {
    Ali(AliTarget),
    Cloud(CloudTarget),
    Push(PushTarget),
    Jianpian(JianpianTarget),
}
impl Target {
    fn field(payload: &Value) -> Result<&'static str> {
        let fields = ["aliMedia", "nativeMedia", "pushMedia", "jianpianMedia"]
            .into_iter()
            .filter(|field| !payload[*field].is_null())
            .collect::<Vec<_>>();
        anyhow::ensure!(fields.len() == 1, "原生媒体必须有且仅有一个不透明目标");
        Ok(fields[0])
    }
    fn parse(value: &Value, field: &str) -> Result<Self> {
        match field {
            "aliMedia" => Ok(Self::Ali(AliTarget::parse(value)?)),
            "nativeMedia" => {
                let target: CloudTarget =
                    serde_json::from_value(value.clone()).context("原生网盘媒体目标结构无效")?;
                anyhow::ensure!(
                    matches!(
                        target.provider.as_str(),
                        "quark" | "uc" | "baidu" | "guangya" | "pan123"
                    ) && matches!(target.kind.as_str(), "share" | "preview" | "subtitle"),
                    "原生网盘或目标类型无效"
                );
                anyhow::ensure!(
                    target.provider != "pan123" || target.kind == "share",
                    "123 云盘仅接受分享原画目标"
                );
                anyhow::ensure!(
                    !matches!(target.provider.as_str(), "baidu" | "guangya")
                        || target.kind != "preview",
                    "此网盘媒体不能混入其他网盘的转码目标"
                );
                AliTarget::parse(
                    &json!({"kind":target.kind,"shareId":target.share_id,"fileId":target.file_id,"templateId":target.template_id}),
                )?;
                Ok(Self::Cloud(target))
            }
            "pushMedia" => {
                let target: PushTarget =
                    serde_json::from_value(value.clone()).context("本地推送媒体目标结构无效")?;
                anyhow::ensure!(
                    matches!(target.kind.as_str(), "file" | "remote" | "subtitle")
                        && uuid::Uuid::parse_str(&target.id)
                            .is_ok_and(|id| id.to_string() == target.id),
                    "本地推送媒体标识无效"
                );
                Ok(Self::Push(target))
            }
            "jianpianMedia" => {
                let target: JianpianTarget =
                    serde_json::from_value(value.clone()).context("Jianpian 媒体目标结构无效")?;
                anyhow::ensure!(
                    target.kind == "xg"
                        && uuid::Uuid::parse_str(&target.id)
                            .is_ok_and(|id| id.to_string() == target.id),
                    "Jianpian 媒体标识无效"
                );
                Ok(Self::Jianpian(target))
            }
            _ => bail!("原生媒体字段无效"),
        }
    }
    fn kind(&self) -> &str {
        match self {
            Self::Ali(target) => &target.kind,
            Self::Cloud(target) => &target.kind,
            Self::Push(target) => &target.kind,
            Self::Jianpian(target) => &target.kind,
        }
    }
    fn extension(&self) -> &str {
        match self.kind() {
            "preview" => "m3u8",
            "subtitle" | "previewSubtitle" => "vtt",
            _ => "mp4",
        }
    }
    fn is_subtitle(&self) -> bool {
        matches!(self.kind(), "subtitle" | "previewSubtitle")
    }
    fn provider(&self) -> Option<Provider> {
        match self {
            Self::Ali(_) => Some(Provider::Ali),
            Self::Cloud(target) => Some(if target.provider == "quark" {
                Provider::Quark
            } else if target.provider == "baidu" {
                Provider::Baidu
            } else if target.provider == "guangya" {
                Provider::Guangya
            } else if target.provider == "pan123" {
                Provider::Pan123
            } else {
                Provider::Uc
            }),
            Self::Push(_) | Self::Jianpian(_) => None,
        }
    }
}

struct Context {
    site: Value,
    scope: String,
    provider: Option<Provider>,
    targets: Vec<Target>,
}
struct Entry {
    last_used: Instant,
    context: Arc<Context>,
    bytes: usize,
}
#[derive(Default)]
pub(super) struct NativeMediaContexts(Mutex<HashMap<String, Entry>>);

struct Handle {
    token: String,
    context: Arc<Context>,
    index: usize,
}
impl Handle {
    fn target(&self) -> &Target {
        &self.context.targets[self.index]
    }
}

impl NativeMediaContexts {
    pub fn insert(&self, site: &Value, payload: &Value, scope: String) -> Result<Value> {
        anyhow::ensure!(
            matches!(
                s(site, "spiderClass").as_str(),
                "com.github.catvod.spider.Ali"
                    | "com.github.catvod.spider.PanSearch"
                    | "com.github.catvod.spider.WangPan"
                    | "com.github.catvod.spider.Push"
                    | "com.github.catvod.spider.MiSou"
                    | "com.github.catvod.spider.Duopan"
                    | "com.github.catvod.spider.Jianpian"
                    | "com.github.catvod.spider.JianPian"
            ),
            "仅支持 Rust 原生网盘媒体上下文"
        );
        anyhow::ensure!(
            payload["parse"] == 0
                && s(payload, "url").is_empty()
                && payload["dashManifest"].is_null()
                && payload["hlsManifest"].is_null()
                && payload["hlsTransform"].is_null(),
            "原生网盘播放协议无效"
        );
        let field = Target::field(payload)?;
        let provider = Target::parse(&payload[field], field)?.provider();
        anyhow::ensure!(
            (field == "jianpianMedia")
                == matches!(
                    s(site, "spiderClass").as_str(),
                    "com.github.catvod.spider.Jianpian" | "com.github.catvod.spider.JianPian"
                ),
            "Jianpian 媒体仅能来自对应 Rust 适配器"
        );
        anyhow::ensure!(
            provider.is_some() || scope.is_empty(),
            "无账号媒体不能携带账号标识"
        );
        anyhow::ensure!(
            field != "pushMedia" || site["spiderClass"] == "com.github.catvod.spider.Push",
            "本地媒体仅能来自 Rust 推送适配器"
        );
        let headers = hls_manifest::public_headers(&payload["header"])?;
        let id = uuid::Uuid::new_v4().to_string();
        let mut targets = Vec::<Target>::new();
        let mut address = |value: &Value, subtitle: bool| -> Result<String> {
            let target = Target::parse(value, field)?;
            anyhow::ensure!(target.provider() == provider, "原生媒体不能混用不同账号");
            anyhow::ensure!(target.is_subtitle() == subtitle, "原生媒体轨道类型不匹配");
            let index = if let Some(index) = targets.iter().position(|existing| existing == &target)
            {
                index
            } else {
                targets.push(target.clone());
                targets.len() - 1
            };
            anyhow::ensure!(targets.len() <= MAX_TARGETS, "原生媒体轨道数量超过预算");
            Ok(format!(
                "https://{HOST}{PREFIX}{id}/{index}.{}",
                target.extension()
            ))
        };
        let mut output = payload.clone();
        output["url"] = json!(address(&payload[field], false)?);
        output
            .as_object_mut()
            .context("原生播放结果必须为对象")?
            .remove(field);
        output
            .as_object_mut()
            .expect("checked native payload")
            .remove("_accountScope");
        output["header"] = headers.clone();
        if !payload["urls"].is_null() {
            let variants = payload["urls"]
                .as_array()
                .context("原生网盘清晰度必须为数组")?;
            anyhow::ensure!(
                !variants.is_empty() && variants.len() <= 64,
                "原生网盘清晰度数量无效"
            );
            let mut converted = Vec::with_capacity(variants.len());
            for variant in variants {
                anyhow::ensure!(
                    s(variant, "url").is_empty(),
                    "原生网盘清晰度不能混用公开地址"
                );
                anyhow::ensure!(Target::field(variant)? == field, "原生清晰度目标字段不匹配");
                converted.push(json!({"name":variant["name"],"url":address(&variant[field], false)?,"header":headers}));
            }
            output["urls"] = json!(converted);
        }
        if !payload["subtitles"].is_null() {
            let subtitles = payload["subtitles"]
                .as_array()
                .context("原生网盘字幕必须为数组")?;
            anyhow::ensure!(subtitles.len() <= 64, "原生网盘字幕数量超过预算");
            let mut converted = Vec::with_capacity(subtitles.len());
            for subtitle in subtitles {
                let name = subtitle["name"]
                    .as_str()
                    .context("原生字幕名称必须为文本")?;
                let format = subtitle["type"]
                    .as_str()
                    .context("原生字幕格式必须为文本")?;
                anyhow::ensure!(
                    name.len() <= 8192
                        && !name.chars().any(char::is_control)
                        && format.len() <= 128
                        && !format.chars().any(char::is_control),
                    "原生字幕名称或格式无效"
                );
                anyhow::ensure!(
                    s(subtitle, "url").is_empty(),
                    "原生网盘字幕必须使用不透明目标"
                );
                anyhow::ensure!(Target::field(subtitle)? == field, "原生字幕目标字段不匹配");
                converted.push(
                    json!({"label":name,"format":format,"url":address(&subtitle[field], true)?}),
                );
            }
            output["subtitles"] = json!(converted);
        }
        let bytes = serde_json::to_vec(&(site, &targets))?.len();
        anyhow::ensure!(bytes <= MAX_BYTES, "原生媒体上下文超过大小预算");
        let context = Arc::new(Context {
            site: site.clone(),
            scope,
            provider,
            targets,
        });
        let mut entries = self.0.lock().expect("native media context lock");
        entries.retain(|_, entry| entry.last_used.elapsed() < TTL);
        entries.insert(
            id,
            Entry {
                last_used: Instant::now(),
                context,
                bytes,
            },
        );
        while entries.len() > MAX_SESSIONS
            || entries.values().map(|entry| entry.bytes).sum::<usize>() > 8 * MAX_BYTES
        {
            let oldest = entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
                .context("原生媒体上下文为空")?;
            entries.remove(&oldest);
        }
        Ok(output)
    }
    fn parse_token(raw: &str) -> Result<(&str, usize)> {
        let (id, index) = raw.split_once('.').context("原生媒体上下文标识无效")?;
        anyhow::ensure!(
            uuid::Uuid::parse_str(id).is_ok_and(|value| value.to_string() == id),
            "原生媒体上下文标识无效"
        );
        let parsed = index.parse::<usize>().context("原生媒体轨道标识无效")?;
        anyhow::ensure!(
            parsed < MAX_TARGETS && parsed.to_string() == index,
            "原生媒体轨道标识无效"
        );
        Ok((id, parsed))
    }
    pub fn root_token(raw: &str) -> Result<Option<String>> {
        let url = url::Url::parse(raw).context("原生媒体上下文地址无效")?;
        if url.host_str() != Some(HOST) || !url.path().starts_with(PREFIX) {
            return Ok(None);
        }
        anyhow::ensure!(
            url.scheme() == "https"
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "原生媒体上下文地址无效"
        );
        let (id, track) = url
            .path()
            .strip_prefix(PREFIX)
            .and_then(|path| path.split_once('/'))
            .context("原生媒体上下文路径无效")?;
        let (index, extension) = track.rsplit_once('.').context("原生媒体上下文路径无效")?;
        anyhow::ensure!(
            matches!(extension, "m3u8" | "mp4" | "vtt"),
            "原生媒体上下文扩展名无效"
        );
        let token = format!("{id}.{index}");
        Self::parse_token(&token)?;
        Ok(Some(token))
    }
    fn get(&self, token: &str) -> Result<Option<Handle>> {
        let (id, index) = Self::parse_token(token)?;
        let mut entries = self.0.lock().expect("native media context lock");
        entries.retain(|_, entry| entry.last_used.elapsed() < TTL);
        Ok(entries
            .get_mut(id)
            .filter(|entry| index < entry.context.targets.len())
            .map(|entry| {
                entry.last_used = Instant::now();
                Handle {
                    token: token.to_owned(),
                    context: entry.context.clone(),
                    index,
                }
            }))
    }
}

impl Media {
    pub async fn load_subtitle(
        &self,
        source: &Value,
        cancel: &CancellationToken,
    ) -> Result<crate::subtitle::SubtitleTrack> {
        let object = source.as_object().context("字幕来源必须为对象")?;
        anyhow::ensure!(object.len() == 3, "字幕来源字段无效");
        let address = source["url"].as_str().context("字幕来源缺少地址")?;
        let format = source["format"].as_str().context("字幕来源缺少格式")?;
        let label = source["label"].as_str().context("字幕来源缺少名称")?;
        anyhow::ensure!(
            address.len() <= 8192
                && format.len() <= 128
                && label.len() <= 8192
                && !label.chars().any(char::is_control),
            "字幕来源超过预算或含控制字符"
        );
        let token = NativeMediaContexts::root_token(address)?
            .context("字幕来源必须为 Rust 本地媒体上下文")?;
        let handle = self
            .native_contexts
            .get(&token)?
            .context("字幕媒体上下文已过期，请重新解析播放")?;
        anyhow::ensure!(
            handle.target().is_subtitle() && address.ends_with(".vtt"),
            "媒体目标不是字幕"
        );
        let response = self.native_callback(&handle, None, false, cancel).await?;
        let body = response["body"].as_str().context("原生字幕响应缺少文本")?;
        anyhow::ensure!(
            body.len() <= crate::subtitle::MAX_SUBTITLE_BYTES,
            "字幕超过 4MiB 上限"
        );
        if cancel.is_cancelled() {
            bail!("请求已取消");
        }
        let label = label
            .char_indices()
            .take_while(|(index, ch)| index + ch.len_utf8() <= 128)
            .map(|(_, ch)| ch)
            .collect::<String>();
        crate::subtitle::SubtitleTrack::from_text(
            body,
            format,
            if label.is_empty() { "字幕" } else { &label },
        )
    }
    pub(super) fn native_playback_result(
        &self,
        site: &Value,
        payload: &Value,
        elapsed_ms: u64,
    ) -> Result<Value> {
        let field = Target::field(payload)?;
        let provider = Target::parse(&payload[field], field)?.provider();
        let payload = if let Some(provider) = provider {
            let scope = payload["_accountScope"]
                .as_str()
                .context("原生播放结果缺少原账号标识，请重新解析播放")?;
            crate::spider::AccountScope::from_playback(provider, scope.to_owned())?
                .with_scope(&self.catalogue.spider.store, || {
                    self.native_contexts.insert(site, payload, scope.to_owned())
                })?
        } else {
            anyhow::ensure!(
                payload["_accountScope"].is_null(),
                "本地媒体不能携带账号标识"
            );
            self.native_contexts.insert(site, payload, String::new())?
        };
        let mut result = spider_playback_result(&s(&payload, "url"), &payload, elapsed_ms);
        result["kind"] = json!(if payload["type"] == "m3u8" {
            "hls"
        } else {
            "mp4"
        });
        Ok(result)
    }
    async fn native_callback(
        &self,
        handle: &Handle,
        resource: Option<&str>,
        force: bool,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        let params = json!({"target":handle.target(),"resource":resource,"forceRefresh":force});
        if let Some(provider) = handle.context.provider {
            self.catalogue
                .spider
                .call_scoped(
                    &handle.context.site,
                    params,
                    60.0,
                    cancel,
                    crate::spider::AccountScope::from_playback(
                        provider,
                        handle.context.scope.clone(),
                    )?,
                )
                .await
        } else {
            self.catalogue
                .spider
                .call(&handle.context.site, "media", params, 60.0, cancel)
                .await
        }
    }
}

pub(super) async fn proxy(
    state: &ProxyState,
    address: &str,
    token: &str,
    root: bool,
    method: &axum::http::Method,
    request_headers: &HeaderMap,
) -> Result<Response> {
    let Some(handle) = state.media.native_contexts.get(token)? else {
        return Ok(Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::empty())?);
    };
    anyhow::ensure!(!handle.target().is_subtitle(), "字幕需要经 Rust 转换后使用");
    if root {
        let path = url::Url::parse(address)?;
        anyhow::ensure!(
            path.path()
                .ends_with(&format!(".{}", handle.target().extension())),
            "原生媒体上下文扩展名不匹配"
        );
    } else {
        hls_context::destination(address)?;
    }
    let cancel = CancellationToken::new();
    let guard = cancel.clone().drop_guard();
    let resource = if root { None } else { Some(address) };
    let range = request_headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    for force in [false, true] {
        let payload = state
            .media
            .native_callback(&handle, resource, force, &cancel)
            .await?;
        if !payload["localFile"].is_null() {
            anyhow::ensure!(
                root && matches!(handle.target(), Target::Push(target) if target.kind == "file")
                    && payload["url"].is_null()
                    && payload["hlsManifest"].is_null(),
                "本地文件只能来自已登记的 Rust 推送目标"
            );
            return local_file::response(&payload, method, request_headers).await;
        }
        if !payload["jianpianP2p"].is_null() {
            anyhow::ensure!(
                root && matches!(handle.target(), Target::Jianpian(_))
                    && payload["jianpianP2p"] == true
                    && payload.as_object().is_some_and(|fields| fields.len() == 2),
                "P2P 媒体只能来自已登记的 Jianpian 原生目标"
            );
            return p2p_response(
                state,
                &handle,
                &payload,
                method,
                request_headers,
                cancel,
                guard,
            )
            .await;
        }
        let xg_size = if matches!(handle.target(), Target::Jianpian(_)) {
            anyhow::ensure!(
                payload["hlsManifest"].is_null(),
                "Jianpian 镜像不能返回 HLS 清单"
            );
            Some(
                payload["size"]
                    .as_u64()
                    .filter(|size| *size > 0)
                    .context("Jianpian 镜像缺少有效文件大小")?,
            )
        } else {
            None
        };
        let headers = if xg_size.is_some() {
            xg_headers(&payload["header"])?
        } else {
            hls_manifest::public_headers(&payload["header"])?
        };
        let target = s(&payload, "url");
        hls_context::destination(&target)?;
        if let Some(manifest) = payload.get("hlsManifest").filter(|value| !value.is_null()) {
            let manifest = manifest.as_str().context("原生媒体清单必须为文本")?;
            validate_manifest(manifest)?;
            let body = rewrite_playlist_using(manifest, &target, |destination| {
                format!(
                    "{}&native={}",
                    proxy_url(&state.base, destination),
                    handle.token
                )
            });
            return Ok(Response::builder()
                .header(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")
                .header(header::CONTENT_LENGTH, body.len())
                .header(header::CACHE_CONTROL, "no-store")
                .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                .body(if method == axum::http::Method::HEAD {
                    Body::empty()
                } else {
                    Body::from(body)
                })?);
        }
        let response = state
            .media
            .upstream_scoped(&target, range, Duration::from_secs(120), Some(&headers))
            .await?;
        if matches!(
            response.status(),
            StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED
        ) && !force
        {
            continue;
        }
        let expected_length = xg_size
            .map(|size| xg_response_length(size, response.status(), response.headers(), range))
            .transpose()?
            .flatten();
        let mut out = Response::builder()
            .status(response.status())
            .header(header::CACHE_CONTROL, "no-store")
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .header(
                header::ACCESS_CONTROL_EXPOSE_HEADERS,
                "Content-Length,Content-Range,Accept-Ranges",
            );
        for key in [
            header::CONTENT_TYPE,
            header::CONTENT_LENGTH,
            header::ACCEPT_RANGES,
            header::CONTENT_RANGE,
        ] {
            if let Some(value) = response.headers().get(&key) {
                out = out.header(key, value);
            }
        }
        return Ok(out.body(if method == axum::http::Method::HEAD {
            Body::empty()
        } else if let Some(length) = expected_length {
            xg_body(response, length)
        } else {
            Body::from_stream(response.bytes_stream())
        })?);
    }
    bail!("原生媒体刷新失败")
}

async fn read_p2p(
    session: &mut crate::spider::JianpianStream,
    offset: u64,
    length: usize,
    cancel: &CancellationToken,
) -> Result<Vec<u8>> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => bail!("P2P 媒体请求已取消"),
        _ = session.stopped.cancelled() => bail!("Jianpian 原生实例已销毁"),
        result = session.reader.read_at(offset, length, cancel) => {
            let bytes = result?;
            anyhow::ensure!(bytes.len() == length, "P2P 媒体数据长度与请求范围不符");
            Ok(bytes)
        }
    }
}

async fn p2p_response(
    state: &ProxyState,
    handle: &Handle,
    payload: &Value,
    method: &axum::http::Method,
    headers: &HeaderMap,
    cancel: CancellationToken,
    guard: tokio_util::sync::DropGuard,
) -> Result<Response> {
    let size = payload["size"]
        .as_u64()
        .filter(|size| *size > 0)
        .context("Jianpian P2P 缺少有效文件大小")?;
    let mut out = Response::builder()
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            "Content-Length,Content-Range,Accept-Ranges",
        )
        .header(header::CONTENT_TYPE, "application/octet-stream");
    let range = (method != axum::http::Method::HEAD)
        .then(|| headers.get(header::RANGE))
        .flatten();
    let (start, length) = if let Some(range) = range {
        let Some((start, end)) = range
            .to_str()
            .ok()
            .and_then(|range| local_file::byte_range(range, size))
        else {
            return Ok(out
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                .header(header::CONTENT_LENGTH, 0)
                .body(Body::empty())?);
        };
        out = out
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
        (start, end - start + 1)
    } else {
        (0, size)
    };
    out = out.header(header::CONTENT_LENGTH, length);
    if method == axum::http::Method::HEAD {
        return Ok(out.body(Body::empty())?);
    }
    let target = serde_json::to_value(handle.target())?;
    let mut session = state
        .media
        .catalogue
        .spider
        .open_jianpian(&handle.context.site, &target, &cancel)
        .await?;
    anyhow::ensure!(
        session.reader.size() == size,
        "Jianpian P2P 文件信息已变化，请重新解析播放"
    );
    // Verify a first piece before publishing success headers to the player.
    let first_length = length.min(64 * 1024) as usize;
    let first = read_p2p(&mut session, start, first_length, &cancel).await?;
    let stopped = session.stopped.clone();
    let rest = stream::try_unfold(
        (
            session,
            start + first.len() as u64,
            length - first.len() as u64,
            cancel.clone(),
        ),
        |(mut session, position, remaining, cancel)| async move {
            if remaining == 0 {
                return Ok::<_, anyhow::Error>(None);
            }
            let length = remaining.min(64 * 1024) as usize;
            let bytes = read_p2p(&mut session, position, length, &cancel).await?;
            Ok(Some((
                bytes,
                (
                    session,
                    position + length as u64,
                    remaining - length as u64,
                    cancel,
                ),
            )))
        },
    );
    let bytes = stream::once(async move { Ok(first) }).chain(rest);
    Ok(out.body(p2p_body(bytes, length, cancel, stopped, guard))?)
}

fn p2p_body<S>(
    bytes: S,
    length: u64,
    cancel: CancellationToken,
    stopped: CancellationToken,
    guard: tokio_util::sync::DropGuard,
) -> Body
where
    S: futures_util::Stream<Item = Result<Vec<u8>>> + Send + 'static,
{
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    let producer_cancel = cancel.clone();
    let producer_stopped = stopped.clone();
    tokio::spawn(async move {
        let mut bytes = Box::pin(bytes);
        let result = async {
            let mut remaining = length;
            while remaining > 0 {
                let permit = tokio::select! {
                    biased;
                    _ = producer_cancel.cancelled() => bail!("P2P 媒体请求已取消"),
                    _ = producer_stopped.cancelled() => bail!("Jianpian 原生实例已销毁"),
                    permit = sender.reserve() => permit.context("P2P 媒体消费者已关闭")?,
                };
                let next = tokio::select! {
                    biased;
                    _ = producer_cancel.cancelled() => bail!("P2P 媒体请求已取消"),
                    _ = producer_stopped.cancelled() => bail!("Jianpian 原生实例已销毁"),
                    _ = sender.closed() => bail!("P2P 媒体消费者已关闭"),
                    next = bytes.next() => next.context("P2P 媒体在声明长度之前断流")??,
                };
                anyhow::ensure!(
                    !next.is_empty() && next.len() <= 64 * 1024 && next.len() as u64 <= remaining,
                    "P2P 媒体数据超出声明范围"
                );
                remaining -= next.len() as u64;
                permit.send(Ok(next));
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        // Release the peer even when the consumer leaves a full queue unpolled.
        drop(bytes);
        if let Err(error) = result {
            tokio::select! {
                biased;
                _ = producer_cancel.cancelled() => {},
                _ = producer_stopped.cancelled() => {},
                _ = sender.closed() => {},
                _ = sender.send(Err(error)) => {},
            }
        }
    });
    Body::from_stream(stream::try_unfold(
        (receiver, length, cancel, stopped, guard),
        |(mut bytes, remaining, cancel, stopped, guard)| async move {
            if remaining == 0 {
                return Ok::<_, anyhow::Error>(None);
            }
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => bail!("P2P 媒体请求已取消"),
                _ = stopped.cancelled() => bail!("Jianpian 原生实例已销毁"),
                next = bytes.recv() => next.context("P2P 媒体在声明长度之前断流")??,
            };
            anyhow::ensure!(
                !next.is_empty() && next.len() <= 64 * 1024 && next.len() as u64 <= remaining,
                "P2P 媒体数据超出声明范围"
            );
            let remaining = remaining - next.len() as u64;
            Ok(Some((next, (bytes, remaining, cancel, stopped, guard))))
        },
    ))
}

fn xg_headers(input: &Value) -> Result<Value> {
    let mut input = input
        .as_object()
        .context("Jianpian 镜像请求头必须为对象")?
        .clone();
    let keys = input
        .keys()
        .filter(|key| key.eq_ignore_ascii_case("accept-encoding"))
        .cloned()
        .collect::<Vec<_>>();
    anyhow::ensure!(keys.len() == 1, "Jianpian 镜像需要唯一 identity 编码");
    anyhow::ensure!(
        input.remove(&keys[0]).as_ref().and_then(Value::as_str) == Some("identity"),
        "Jianpian 镜像不能改变媒体字节编码"
    );
    let mut headers = hls_manifest::public_headers(&Value::Object(input))?;
    headers["Accept-Encoding"] = json!("identity");
    Ok(headers)
}

fn xg_response_length(
    size: u64,
    status: StatusCode,
    headers: &HeaderMap,
    range: Option<&str>,
) -> Result<Option<u64>> {
    if !status.is_success() {
        return Ok(None);
    }
    anyhow::ensure!(
        headers.get_all(header::CONTENT_RANGE).iter().count() <= 1
            && headers.get_all(header::CONTENT_ENCODING).iter().count() <= 1,
        "Jianpian 镜像响应头重复"
    );
    if let Some(encoding) = headers.get(header::CONTENT_ENCODING) {
        anyhow::ensure!(encoding == "identity", "Jianpian 镜像不能改变媒体字节编码");
    }
    let number = |raw: &str| -> Result<u64> {
        anyhow::ensure!(
            !raw.is_empty() && raw.bytes().all(|ch| ch.is_ascii_digit()),
            "Jianpian 镜像长度无效"
        );
        raw.parse().context("Jianpian 镜像长度溢出")
    };
    let length = match status {
        StatusCode::OK => {
            anyhow::ensure!(
                !headers.contains_key(header::CONTENT_RANGE),
                "Jianpian 完整镜像不能携带部分范围"
            );
            size
        }
        StatusCode::PARTIAL_CONTENT => {
            let (start, end) = range
                .and_then(|raw| local_file::byte_range(raw, size))
                .context("Jianpian 镜像返回了未请求的部分范围")?;
            let actual = headers
                .get(header::CONTENT_RANGE)
                .context("Jianpian 镜像缺少 Content-Range")?
                .to_str()?;
            let (bounds, total) = actual
                .strip_prefix("bytes ")
                .and_then(|raw| raw.split_once('/'))
                .context("Jianpian 镜像范围格式无效")?;
            let (actual_start, actual_end) = bounds
                .split_once('-')
                .context("Jianpian 镜像范围格式无效")?;
            anyhow::ensure!(
                number(actual_start)? == start
                    && number(actual_end)? == end
                    && number(total)? == size,
                "Jianpian 镜像范围与原文件不一致"
            );
            end - start + 1
        }
        _ => bail!("Jianpian 镜像未返回完整或部分媒体"),
    };
    if let Some(actual) = headers.get(header::CONTENT_LENGTH) {
        anyhow::ensure!(
            number(actual.to_str()?)? == length,
            "Jianpian 镜像大小与原文件不一致"
        );
    }
    Ok(Some(length))
}

fn xg_body(response: reqwest::Response, length: u64) -> Body {
    let body = stream::try_unfold(
        (response.bytes_stream(), length),
        |(mut chunks, remaining)| async move {
            match chunks.next().await {
                Some(chunk) => {
                    let chunk =
                        chunk.map_err(|error| std::io::Error::other(error.without_url()))?;
                    let remaining = remaining
                        .checked_sub(chunk.len() as u64)
                        .ok_or_else(|| std::io::Error::other("Jianpian 镜像超过原文件大小"))?;
                    Ok(Some((chunk, (chunks, remaining))))
                }
                None if remaining == 0 => Ok(None),
                None => Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "Jianpian 镜像未传完原文件范围",
                )),
            }
        },
    );
    Body::from_stream(body)
}

fn validate_manifest(input: &str) -> Result<()> {
    anyhow::ensure!(
        input.len() <= 2 * MAX_BYTES
            && input.lines().count() <= 40_000
            && input.trim_start_matches('﻿').starts_with("#EXTM3U"),
        "原生媒体清单格式无效或超过预算"
    );
    static URI: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"URI="([^"]*)""#).expect("constant HLS URI pattern"));
    for line in input.lines() {
        anyhow::ensure!(
            line.len() <= 16 * 1024
                && !line
                    .chars()
                    .any(|ch| ch.is_control() && ch != char::from(9)),
            "原生媒体清单含无效行"
        );
        let line = line.trim();
        if line.starts_with('#') {
            for capture in URI.captures_iter(line) {
                hls_context::destination(&capture[1])?;
            }
            anyhow::ensure!(
                line.matches("URI=").count() == URI.captures_iter(line).count(),
                "原生媒体 URI 属性无效"
            );
        } else if !line.is_empty() {
            hls_context::destination(line)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::Accounts;

    #[tokio::test]
    async fn p2p_body_preserves_bounded_chunks_and_cancels_after_completion() {
        let cancel = CancellationToken::new();
        let bytes = stream::iter([Ok(vec![1, 2]), Ok(vec![3])]);
        let body = p2p_body(
            bytes,
            3,
            cancel.clone(),
            CancellationToken::new(),
            cancel.clone().drop_guard(),
        );
        assert!(!cancel.is_cancelled());
        let bytes = axum::body::to_bytes(body, 3).await.unwrap();
        assert_eq!(bytes.as_ref(), &[1, 2, 3]);
        assert!(cancel.is_cancelled());
    }

    #[tokio::test]
    async fn p2p_body_rejects_early_eof_oversized_empty_and_failed_chunks() {
        for (bytes, length) in [
            (vec![Ok(vec![1])], 2),
            (vec![Ok(vec![1, 2])], 1),
            (vec![Ok(Vec::new())], 1),
            (vec![Ok(vec![0; 64 * 1024 + 1])], 64 * 1024 + 1),
            (
                vec![Ok(vec![1]), Err(anyhow::anyhow!("fixture failure"))],
                2,
            ),
        ] {
            let cancel = CancellationToken::new();
            let body = p2p_body(
                stream::iter(bytes),
                length,
                cancel.clone(),
                CancellationToken::new(),
                cancel.clone().drop_guard(),
            );
            assert!(axum::body::to_bytes(body, 128 * 1024).await.is_err());
            assert!(cancel.is_cancelled());
        }
    }

    #[tokio::test]
    async fn p2p_body_releases_idle_upstream_on_destroy_without_a_consumer_poll() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        struct Released(Arc<AtomicBool>);
        impl Drop for Released {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        for destroy in [false, true] {
            let released = Arc::new(AtomicBool::new(false));
            let polls = Arc::new(AtomicUsize::new(0));
            let owner = Released(released.clone());
            let observed_polls = polls.clone();
            let source = stream::poll_fn(move |_| {
                let _ = &owner;
                observed_polls.fetch_add(1, Ordering::SeqCst);
                std::task::Poll::Ready(Some(Ok(vec![1])))
            });
            let cancel = CancellationToken::new();
            let stopped = CancellationToken::new();
            let body = p2p_body(
                source,
                3,
                cancel.clone(),
                stopped.clone(),
                cancel.clone().drop_guard(),
            );
            tokio::time::timeout(Duration::from_secs(1), async {
                while polls.load(Ordering::SeqCst) == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("P2P producer did not fill its bounded queue");
            assert_eq!(polls.load(Ordering::SeqCst), 1);
            if destroy {
                stopped.cancel();
            } else {
                cancel.cancel();
            }
            let observed = tokio::time::timeout(Duration::from_secs(1), async {
                while !released.load(Ordering::SeqCst) {
                    tokio::task::yield_now().await;
                }
            })
            .await;
            drop(body);
            assert!(observed.is_ok(), "idle P2P reader survived cancellation");
            assert_eq!(polls.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn p2p_body_drop_and_cancellation_release_an_unpolled_upstream() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Released(Arc<AtomicUsize>);
        impl Drop for Released {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        for mode in ["drop", "cancel", "destroy"] {
            let cancel = CancellationToken::new();
            let stopped = CancellationToken::new();
            let releases = Arc::new(AtomicUsize::new(0));
            let polls = Arc::new(AtomicUsize::new(0));
            let released = Released(releases.clone());
            let observed = polls.clone();
            let source = stream::poll_fn(move |_| {
                let _ = &released;
                observed.fetch_add(1, Ordering::SeqCst);
                std::task::Poll::Pending::<Option<Result<Vec<u8>>>>
            });
            let body = p2p_body(
                source,
                1,
                cancel.clone(),
                stopped.clone(),
                cancel.clone().drop_guard(),
            );
            if mode != "drop" {
                if mode == "cancel" {
                    cancel.cancel();
                } else {
                    stopped.cancel();
                }
                assert!(axum::body::to_bytes(body, 1).await.is_err());
            } else {
                drop(body);
            }
            tokio::time::timeout(Duration::from_secs(1), async {
                while releases.load(Ordering::SeqCst) == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("cancelled P2P producer did not exit");
            assert_eq!(polls.load(Ordering::SeqCst), 0);
            assert_eq!(releases.load(Ordering::SeqCst), 1);
            assert!(cancel.is_cancelled());
        }
    }

    fn site() -> Value {
        json!({"key":"ali","spiderClass":"com.github.catvod.spider.Ali","ext":"private-site-token"})
    }
    fn payload() -> Value {
        let target = json!({"kind":"preview","shareId":"share-private","fileId":"file-private","templateId":"HD"});
        json!({"parse":0,"type":"m3u8","url":"","aliMedia":target,"urls":[{"name":"HD","url":"","aliMedia":target}],"subtitles":[{"name":"中文","type":"text/srt","url":"","aliMedia":{"kind":"subtitle","shareId":"share-private","fileId":"sub-private"}}]})
    }
    #[test]
    fn all_tracks_are_opaque_and_deduplicated_in_one_bounded_session() {
        let cache = NativeMediaContexts::default();
        let converted = cache.insert(&site(), &payload(), "scope".into()).unwrap();
        let serialized = converted.to_string();
        for secret in ["private", "aliMedia", "shareId", "fileId"] {
            assert!(!serialized.contains(secret));
        }
        assert_eq!(converted["url"], converted["urls"][0]["url"]);
        let token = NativeMediaContexts::root_token(&s(&converted, "url"))
            .unwrap()
            .unwrap();
        let handle = cache.get(&token).unwrap().unwrap();
        assert_eq!(handle.context.targets.len(), 2);
        assert_eq!(
            serde_json::to_value(handle.target()).unwrap()["templateId"],
            "HD"
        );
        assert_eq!(cache.0.lock().unwrap().len(), 1);
    }
    #[test]
    fn malformed_targets_mixed_payloads_and_private_headers_fail_closed() {
        let cache = NativeMediaContexts::default();
        for field in ["accessToken", "cookie", "url"] {
            let mut bad = payload();
            bad["aliMedia"][field] = json!("private");
            assert!(cache.insert(&site(), &bad, "scope".into()).is_err());
        }
        for field in ["dashManifest", "hlsManifest", "hlsTransform"] {
            let mut bad = payload();
            bad[field] = json!("private");
            assert!(cache.insert(&site(), &bad, "scope".into()).is_err());
        }
        let mut bad = payload();
        bad["header"] = json!({"Authorization":"private"});
        assert!(cache.insert(&site(), &bad, "scope".into()).is_err());
        assert!(
            cache
                .insert(
                    &json!({"spiderClass":"com.github.catvod.spider.Bili"}),
                    &payload(),
                    "scope".into()
                )
                .is_err()
        );
        assert!(cache.0.lock().unwrap().is_empty());
    }
    #[test]
    fn opaque_session_expiry_and_eviction_do_not_become_external_requests() {
        let cache = NativeMediaContexts::default();
        let output = cache.insert(&site(), &payload(), "scope".into()).unwrap();
        let token = NativeMediaContexts::root_token(&s(&output, "url"))
            .unwrap()
            .unwrap();
        let id = NativeMediaContexts::parse_token(&token)
            .unwrap()
            .0
            .to_owned();
        cache.0.lock().unwrap().get_mut(&id).unwrap().last_used = Instant::now() - TTL;
        assert!(cache.get(&token).unwrap().is_none());
        for _ in 0..=MAX_SESSIONS {
            cache.insert(&site(), &payload(), "scope".into()).unwrap();
        }
        assert_eq!(cache.0.lock().unwrap().len(), MAX_SESSIONS);
        assert!(cache.get("invalid").is_err());
        assert!(
            NativeMediaContexts::root_token(
                "https://user@crayon-inline.invalid/native/invalid/0.mp4"
            )
            .is_err()
        );
    }
    #[test]
    fn callback_playlists_require_absolute_safe_resources_and_bounded_text() {
        validate_manifest("#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"https://cdn.invalid/key?s=1\"\n#EXTINF:1,\nhttps://cdn.invalid/1.ts\n").unwrap();
        for input in [
            "#EXTM3U\nrelative.ts",
            "#EXTM3U\nfile:///private",
            "#EXTM3U\nhttps://crayon-inline.invalid/native/x",
            "#EXTM3U\n#EXT-X-KEY:URI='https://cdn.invalid/key'",
        ] {
            assert!(validate_manifest(input).is_err());
        }
    }

    #[test]
    fn cloud_tracks_keep_provider_scope_and_reject_credentials_or_mixed_contracts() {
        let cache = NativeMediaContexts::default();
        let site = json!({"spiderClass":"com.github.catvod.spider.WangPan"});
        for (name, provider) in [("quark", Provider::Quark), ("uc", Provider::Uc)] {
            let target = json!({"provider":name,"kind":"preview","shareId":"private-share","fileId":"private-file","templateId":"HD"});
            let payload = json!({"parse":0,"url":"","nativeMedia":target,"urls":[{"name":"HD","nativeMedia":target}],"subtitles":[{"name":"中文","type":"srt","nativeMedia":{"provider":name,"kind":"subtitle","shareId":"private-share","fileId":"private-subtitle"}}]});
            let converted = cache.insert(&site, &payload, "scope".into()).unwrap();
            for secret in ["private", "nativeMedia", "shareId", "fileId"] {
                assert!(!converted.to_string().contains(secret));
            }
            let token = NativeMediaContexts::root_token(&s(&converted, "url"))
                .unwrap()
                .unwrap();
            assert!(cache.get(&token).unwrap().unwrap().context.provider == Some(provider));
            for field in ["cookie", "accessToken", "password", "url"] {
                let mut bad = payload.clone();
                bad["nativeMedia"][field] = json!("private");
                assert!(cache.insert(&site, &bad, "scope".into()).is_err());
            }
            let mut bad = payload.clone();
            bad["subtitles"][0]["nativeMedia"]["provider"] =
                json!(if name == "quark" { "uc" } else { "quark" });
            assert!(cache.insert(&site, &bad, "scope".into()).is_err());
            let mut bad = payload.clone();
            bad["aliMedia"] = json!({"kind":"share","shareId":"s","fileId":"f"});
            assert!(cache.insert(&site, &bad, "scope".into()).is_err());
            let mut bad = payload.clone();
            bad["urls"][0]["nativeMedia"]["kind"] = json!("share");
            assert!(cache.insert(&site, &bad, "scope".into()).is_err());
        }
    }

    #[test]
    fn pan123_targets_are_opaque_account_scoped_and_limited_to_share_streams() {
        let cache = NativeMediaContexts::default();
        let site = json!({"spiderClass":"com.github.catvod.spider.WangPan"});
        let payload = json!({"parse":0,"url":"","nativeMedia":{"provider":"pan123","kind":"share","shareId":"private-share","fileId":"123"}});
        let converted = cache
            .insert(&site, &payload, "private-scope".into())
            .unwrap();
        for secret in ["private", "shareId", "fileId", "nativeMedia", "pan123"] {
            assert!(!converted.to_string().contains(secret));
        }
        let token = NativeMediaContexts::root_token(&s(&converted, "url"))
            .unwrap()
            .unwrap();
        let entry = cache.get(&token).unwrap().unwrap();
        assert!(entry.context.provider == Some(Provider::Pan123));
        assert_eq!(entry.context.scope, "private-scope");
        for kind in ["preview", "subtitle", "open"] {
            let mut bad = payload.clone();
            bad["nativeMedia"]["kind"] = json!(kind);
            assert!(cache.insert(&site, &bad, "scope".into()).is_err());
        }
        for field in ["accessToken", "cookie", "password", "url"] {
            let mut bad = payload.clone();
            bad["nativeMedia"][field] = json!("private");
            assert!(cache.insert(&site, &bad, "scope".into()).is_err());
        }
        let mut mixed = payload.clone();
        mixed["subtitles"] = json!([{"name":"foreign","nativeMedia":{"provider":"uc","kind":"subtitle","shareId":"s","fileId":"f"}}]);
        assert!(cache.insert(&site, &mixed, "scope".into()).is_err());
    }

    #[test]
    fn push_targets_are_opaque_canonical_and_limited_to_the_push_adapter() {
        let cache = NativeMediaContexts::default();
        let site = json!({"spiderClass":"com.github.catvod.spider.Push"});
        let id = uuid::Uuid::new_v4().to_string();
        let payload = json!({"parse":0,"url":"","pushMedia":{"kind":"file","id":id},"subtitles":[{"name":"中文","type":"srt","pushMedia":{"kind":"subtitle","id":uuid::Uuid::new_v4().to_string()}}]});
        let converted = cache.insert(&site, &payload, String::new()).unwrap();
        assert!(!converted.to_string().contains(&id));
        let token = NativeMediaContexts::root_token(&s(&converted, "url"))
            .unwrap()
            .unwrap();
        assert!(
            cache
                .get(&token)
                .unwrap()
                .unwrap()
                .context
                .provider
                .is_none()
        );
        for id in [
            "relative.mp4".to_owned(),
            "file:///private.mp4".to_owned(),
            id.to_uppercase(),
        ] {
            let mut bad = payload.clone();
            bad["pushMedia"]["id"] = json!(id);
            assert!(cache.insert(&site, &bad, String::new()).is_err());
        }
        let mut bad = payload.clone();
        bad["pushMedia"]["localFile"] = json!("private.mp4");
        assert!(cache.insert(&site, &bad, String::new()).is_err());
        assert!(
            cache
                .insert(&self::site(), &payload, String::new())
                .is_err()
        );
    }

    #[test]
    fn jianpian_targets_are_opaque_unscoped_and_cannot_impersonate_other_adapters() {
        let cache = NativeMediaContexts::default();
        let site = json!({"spiderClass":"com.github.catvod.spider.Jianpian"});
        let id = uuid::Uuid::new_v4().to_string();
        let payload = json!({"parse":0,"url":"","jianpianMedia":{"kind":"xg","id":id}});
        let converted = cache.insert(&site, &payload, String::new()).unwrap();
        for hidden in [id.as_str(), "jianpianMedia", "_accountScope"] {
            assert!(!converted.to_string().contains(hidden));
        }
        let token = NativeMediaContexts::root_token(&s(&converted, "url"))
            .unwrap()
            .unwrap();
        let handle = cache.get(&token).unwrap().unwrap();
        assert!(handle.context.provider.is_none());
        assert!(handle.context.scope.is_empty());
        assert_eq!(
            serde_json::to_value(handle.target()).unwrap(),
            payload["jianpianMedia"]
        );
        for (key, value) in [
            ("id", json!("ftp://private.invalid/video.mp4")),
            ("id", json!(id.to_uppercase())),
            ("kind", json!("file")),
            ("url", json!("https://private.invalid/video.mp4")),
            ("cookie", json!("private")),
        ] {
            let mut bad = payload.clone();
            bad["jianpianMedia"][key] = value;
            assert!(cache.insert(&site, &bad, String::new()).is_err());
        }
        let mut bad = payload.clone();
        bad["pushMedia"] = json!({"kind":"remote","id":id});
        assert!(cache.insert(&site, &bad, String::new()).is_err());
        assert!(
            cache
                .insert(&self::site(), &payload, String::new())
                .is_err()
        );
        assert!(
            cache
                .insert(&site, &payload, "account-scope".into())
                .is_err()
        );
        assert!(
            cache
                .insert(&site, &self::payload(), String::new())
                .is_err()
        );
    }

    #[test]
    fn jianpian_legacy_context_preserves_its_exact_class_and_rejects_cloud_targets() {
        let cache = NativeMediaContexts::default();
        let site = json!({"spiderClass":"com.github.catvod.spider.JianPian"});
        let id = uuid::Uuid::new_v4().to_string();
        let payload = json!({"parse":0,"url":"","jianpianMedia":{"kind":"xg","id":id}});
        let converted = cache.insert(&site, &payload, String::new()).unwrap();
        let token = NativeMediaContexts::root_token(&s(&converted, "url"))
            .unwrap()
            .unwrap();
        let handle = cache.get(&token).unwrap().unwrap();
        assert_eq!(handle.context.site, site);
        assert!(handle.context.provider.is_none());
        assert!(handle.context.scope.is_empty());
        assert_eq!(
            serde_json::to_value(handle.target()).unwrap(),
            payload["jianpianMedia"]
        );
        assert!(!converted.to_string().contains(&id));
        assert!(
            cache
                .insert(&site, &self::payload(), String::new())
                .is_err()
        );
        assert!(
            cache
                .insert(&self::site(), &payload, String::new())
                .is_err()
        );
        assert!(
            cache
                .insert(&site, &payload, "account-scope".into())
                .is_err()
        );
    }

    #[tokio::test]
    async fn jianpian_open_dispatch_rejects_unregistered_targets_for_both_exact_classes() {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::storage::Store::open(folder.path()).unwrap());
        let spider = crate::spider::Spider::new(store, crate::http::Net::new().unwrap());
        let target = json!({"kind":"xg","id":uuid::Uuid::new_v4().to_string()});
        let cancel = CancellationToken::new();
        for class in [
            "com.github.catvod.spider.Jianpian",
            "com.github.catvod.spider.JianPian",
        ] {
            let site = json!({"key":class,"spiderClass":class,"native":{"baseUrl":"http://127.0.0.1:9/","p2sBaseUrl":"http://127.0.0.1:9/"}});
            spider
                .call(&site, "init", json!({}), 5.0, &cancel)
                .await
                .unwrap();
            let error = match spider.open_jianpian(&site, &target, &cancel).await {
                Ok(_) => panic!("unregistered {class} target must not open"),
                Err(error) => error,
            };
            assert!(
                format!("{error:#}").contains("Jianpian xg 媒体上下文已失效"),
                "{class}: {error:#}"
            );
            spider
                .call(&site, "destroy", json!({}), 5.0, &cancel)
                .await
                .unwrap();
            let error = match spider.open_jianpian(&site, &target, &cancel).await {
                Ok(_) => panic!("destroyed {class} adapter must not open"),
                Err(error) => error,
            };
            assert!(
                format!("{error:#}").contains("Jianpian 原生实例已失效"),
                "{class}: {error:#}"
            );
        }
    }

    #[test]
    fn xg_headers_allow_only_identity_encoding_without_expanding_other_grants() {
        assert_eq!(
            xg_headers(&json!({"accept-encoding":"identity","Referer":"https://mirror.invalid/"}))
                .unwrap(),
            json!({"Accept-Encoding":"identity","Referer":"https://mirror.invalid/"})
        );
        for input in [
            Value::Null,
            json!({}),
            json!({"Accept-Encoding":"gzip"}),
            json!({"Accept-Encoding":1}),
            json!({"Accept-Encoding":"identity","accept-encoding":"identity"}),
            json!({"Accept-Encoding":"identity","Cookie":"private"}),
            json!({"Accept-Encoding":"identity","Authorization":"private"}),
            json!({"Accept-Encoding":"identity","X-Private":"private"}),
        ] {
            assert!(xg_headers(&input).is_err());
        }
        assert!(hls_manifest::public_headers(&json!({"Accept-Encoding":"identity"})).is_err());
    }
    #[test]
    fn xg_mirror_lengths_and_ranges_must_match_original_metadata() {
        for (range, content_range) in [
            ("bytes=2-4", "bytes 2-4/10"),
            ("bytes=7-", "bytes 7-9/10"),
            ("bytes=-3", "bytes 7-9/10"),
        ] {
            let headers = HeaderMap::from_iter([
                (header::CONTENT_RANGE, content_range.parse().unwrap()),
                (header::CONTENT_LENGTH, "3".parse().unwrap()),
            ]);
            assert_eq!(
                xg_response_length(10, StatusCode::PARTIAL_CONTENT, &headers, Some(range)).unwrap(),
                Some(3)
            );
        }
        assert_eq!(
            xg_response_length(10, StatusCode::OK, &HeaderMap::new(), None).unwrap(),
            Some(10)
        );
        assert_eq!(
            xg_response_length(10, StatusCode::NOT_FOUND, &HeaderMap::new(), None).unwrap(),
            None
        );
        for (status, range, pairs) in [
            (StatusCode::OK, None, vec![(header::CONTENT_LENGTH, "9")]),
            (
                StatusCode::OK,
                None,
                vec![(header::CONTENT_RANGE, "bytes 0-9/10")],
            ),
            (
                StatusCode::OK,
                None,
                vec![(header::CONTENT_ENCODING, "gzip")],
            ),
            (StatusCode::NO_CONTENT, None, vec![]),
            (
                StatusCode::PARTIAL_CONTENT,
                None,
                vec![(header::CONTENT_RANGE, "bytes 2-4/10")],
            ),
            (StatusCode::PARTIAL_CONTENT, Some("bytes=2-4"), vec![]),
            (
                StatusCode::PARTIAL_CONTENT,
                Some("bytes=2-4"),
                vec![(header::CONTENT_RANGE, "bytes 2-4/11")],
            ),
            (
                StatusCode::PARTIAL_CONTENT,
                Some("bytes=2-4"),
                vec![(header::CONTENT_RANGE, "bytes 1-3/10")],
            ),
            (
                StatusCode::PARTIAL_CONTENT,
                Some("bytes=2-4"),
                vec![(header::CONTENT_RANGE, "bytes 2-4/*")],
            ),
            (
                StatusCode::PARTIAL_CONTENT,
                Some("bytes=2-4"),
                vec![
                    (header::CONTENT_RANGE, "bytes 2-4/10"),
                    (header::CONTENT_LENGTH, "2"),
                ],
            ),
            (
                StatusCode::PARTIAL_CONTENT,
                Some("bytes=2-4,6-7"),
                vec![(header::CONTENT_RANGE, "bytes 2-4/10")],
            ),
        ] {
            let headers = HeaderMap::from_iter(
                pairs
                    .into_iter()
                    .map(|(key, value)| (key, value.parse().unwrap())),
            );
            assert!(
                xg_response_length(10, status, &headers, range).is_err(),
                "{status} {range:?} {headers:?}"
            );
        }
        let mut repeated = HeaderMap::new();
        repeated.append(header::CONTENT_RANGE, "bytes 2-4/10".parse().unwrap());
        repeated.append(header::CONTENT_RANGE, "bytes 2-4/10".parse().unwrap());
        assert!(
            xg_response_length(
                10,
                StatusCode::PARTIAL_CONTENT,
                &repeated,
                Some("bytes=2-4")
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn anonymous_playback_stays_read_only_and_its_dto_and_callback_cannot_adopt_login() {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::storage::Store::open(folder.path()).unwrap());
        let accounts = Accounts::new(store.clone());
        let sources = Arc::new(crate::sources::Sources::new(store.clone()).unwrap());
        let catalogue = Arc::new(Catalogue::new(sources));
        let media = Media::new(catalogue.clone()).unwrap();
        let cancel = CancellationToken::new();
        let player = catalogue
            .spider
            .call(
                &site(),
                "player",
                json!({"id":"share+file","flag":"阿里原画"}),
                5.0,
                &cancel,
            )
            .await
            .unwrap();
        let visible = media.native_playback_result(&site(), &player, 0).unwrap();
        assert_eq!(store.read("cloud-accounts", json!({})).unwrap(), json!({}));
        assert!(!visible.to_string().contains("_accountScope"));
        let token = NativeMediaContexts::root_token(&s(&visible, "url"))
            .unwrap()
            .unwrap();
        let handle = media.native_contexts.get(&token).unwrap().unwrap();
        accounts
            .set_primary(Provider::Ali, "later-account")
            .unwrap();
        let before = store.read("cloud-accounts", json!({})).unwrap();
        assert!(
            media
                .native_playback_result(&site(), &player, 0)
                .unwrap_err()
                .to_string()
                .contains("账号已清除或切换")
        );
        assert_eq!(media.native_contexts.0.lock().unwrap().len(), 1);
        assert!(
            media
                .native_callback(&handle, None, false, &cancel)
                .await
                .unwrap_err()
                .to_string()
                .contains("账号已清除或切换")
        );
        assert_eq!(store.read("cloud-accounts", json!({})).unwrap(), before);
    }

    #[tokio::test]
    async fn late_player_result_keeps_its_original_account_when_registration_follows_a_switch() {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::storage::Store::open(folder.path()).unwrap());
        let accounts = Accounts::new(store.clone());
        accounts
            .set_primary(Provider::Ali, "first-account")
            .unwrap();
        let first_scope = accounts.scope(Provider::Ali).unwrap();
        let sources = Arc::new(crate::sources::Sources::new(store.clone()).unwrap());
        let catalogue = Arc::new(Catalogue::new(sources));
        let media = Media::new(catalogue.clone()).unwrap();
        let cancel = CancellationToken::new();
        let player = catalogue
            .spider
            .call(
                &site(),
                "player",
                json!({"id":"share+file","flag":"阿里原画"}),
                5.0,
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(player["_accountScope"], first_scope);
        accounts
            .set_primary(Provider::Ali, "second-account")
            .unwrap();
        let before = store.read("cloud-accounts", json!({})).unwrap();
        let error = media
            .native_playback_result(&site(), &player, 0)
            .unwrap_err();
        assert!(error.to_string().contains("账号已清除或切换"));
        assert!(media.native_contexts.0.lock().unwrap().is_empty());
        assert_eq!(store.read("cloud-accounts", json!({})).unwrap(), before);
        let current = catalogue
            .spider
            .call(
                &site(),
                "player",
                json!({"id":"share+file","flag":"阿里原画"}),
                5.0,
                &cancel,
            )
            .await
            .unwrap();
        let visible = media.native_playback_result(&site(), &current, 0).unwrap();
        assert!(!visible.to_string().contains("_accountScope"));
        assert!(
            !visible
                .to_string()
                .contains(&accounts.scope(Provider::Ali).unwrap())
        );
    }

    #[test]
    fn late_player_result_does_not_recreate_an_account_cleared_before_registration() {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::storage::Store::open(folder.path()).unwrap());
        let accounts = Accounts::new(store.clone());
        accounts
            .set_primary(Provider::Ali, "private-refresh")
            .unwrap();
        let mut player = payload();
        player["_accountScope"] = json!(accounts.scope(Provider::Ali).unwrap());
        accounts.clear(Provider::Ali).unwrap();
        let before = store.read("cloud-accounts", json!({})).unwrap();
        let sources = Arc::new(crate::sources::Sources::new(store.clone()).unwrap());
        let media = Media::new(Arc::new(Catalogue::new(sources))).unwrap();
        assert!(media.native_playback_result(&site(), &player, 0).is_err());
        assert_eq!(store.read("cloud-accounts", json!({})).unwrap(), before);
        assert!(media.native_contexts.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn pan123_late_player_dto_cannot_adopt_a_relisted_file_in_the_replacement_account() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listed = Arc::new(AtomicUsize::new(0));
        let app = axum::Router::new()
            .route(
                "/api/get/server/time",
                axum::routing::get(|| async {
                    axum::Json(json!({"code":0,"data":{"timestamp":1_700_000_000_u64}}))
                }),
            )
            .route(
                "/api/share/get",
                axum::routing::get({
                    let listed = listed.clone();
                    move || {
                        listed.fetch_add(1, Ordering::SeqCst);
                        async {
                            axum::Json(json!({"code":0,"data":{"InfoList":[{
                                "FileId":11,"FileName":"same-file.mkv","Type":0,
                                "Size":1024,"Etag":"fixed-etag","S3KeyFlag":"fixed-flag"
                            }],"Next":-1}}))
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::storage::Store::open(folder.path()).unwrap());
        store.allow_loopback_account_origin(&base).unwrap();
        let accounts = Accounts::new(store.clone());
        let sources = Arc::new(crate::sources::Sources::new(store.clone()).unwrap());
        let catalogue = Arc::new(Catalogue::new(sources));
        let media = Media::new(catalogue.clone()).unwrap();
        let site = json!({"key":"late-pan123","spiderClass":"com.github.catvod.spider.WangPan",
            "native":{"pan123BaseUrl":format!("{base}/api/"),"pan123WebBaseUrl":format!("{base}/")}});
        let cancel = CancellationToken::new();
        let mut players = Vec::new();
        for account in ["first-private-account", "second-private-account"] {
            accounts.set_primary(Provider::Pan123, account).unwrap();
            let detail = catalogue
                .spider
                .call(
                    &site,
                    "detail",
                    json!({"ids":["https://www.123865.com/s/same-share.html"]}),
                    5.0,
                    &cancel,
                )
                .await
                .unwrap();
            let token = detail["list"][0]["vod_play_url"]
                .as_str()
                .unwrap()
                .split_once('$')
                .unwrap()
                .1;
            let player = catalogue
                .spider
                .call(
                    &site,
                    "player",
                    json!({"flag":"123原画","id":token}),
                    5.0,
                    &cancel,
                )
                .await
                .unwrap();
            assert_eq!(
                player["_accountScope"],
                accounts.scope(Provider::Pan123).unwrap()
            );
            players.push(player);
        }
        assert_eq!(listed.load(Ordering::SeqCst), 2);
        assert_eq!(players[0]["nativeMedia"], players[1]["nativeMedia"]);
        assert_ne!(players[0]["_accountScope"], players[1]["_accountScope"]);
        let before = store.read("cloud-accounts", json!({})).unwrap();
        let error = media
            .native_playback_result(&site, &players[0], 0)
            .unwrap_err();
        assert!(error.to_string().contains("账号已清除或切换"));
        assert!(media.native_contexts.0.lock().unwrap().is_empty());
        assert_eq!(store.read("cloud-accounts", json!({})).unwrap(), before);
        let current = media.native_playback_result(&site, &players[1], 0).unwrap();
        assert_eq!(media.native_contexts.0.lock().unwrap().len(), 1);
        for secret in [
            "_accountScope",
            "nativeMedia",
            "same-share",
            "first-private",
            "second-private",
        ] {
            assert!(!current.to_string().contains(secret));
        }
        for player in players {
            assert!(
                !current
                    .to_string()
                    .contains(player["_accountScope"].as_str().unwrap())
            );
        }
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
    }

    #[test]
    fn active_sessions_renew_idle_timeout_and_survive_lru_eviction() {
        let cache = NativeMediaContexts::default();
        let output = cache.insert(&site(), &payload(), "scope".into()).unwrap();
        let token = NativeMediaContexts::root_token(&s(&output, "url"))
            .unwrap()
            .unwrap();
        let id = NativeMediaContexts::parse_token(&token)
            .unwrap()
            .0
            .to_owned();
        let nearly_expired = Instant::now() - TTL + Duration::from_secs(1);
        cache.0.lock().unwrap().get_mut(&id).unwrap().last_used = nearly_expired;
        assert!(cache.get(&token).unwrap().is_some());
        assert!(cache.0.lock().unwrap()[&id].last_used > nearly_expired);
        for _ in 1..MAX_SESSIONS {
            let other = cache.insert(&site(), &payload(), "scope".into()).unwrap();
            let other_token = NativeMediaContexts::root_token(&s(&other, "url"))
                .unwrap()
                .unwrap();
            let other_id = NativeMediaContexts::parse_token(&other_token).unwrap().0;
            cache.0.lock().unwrap().get_mut(other_id).unwrap().last_used =
                Instant::now() - Duration::from_secs(60);
        }
        cache.insert(&site(), &payload(), "scope".into()).unwrap();
        assert!(cache.get(&token).unwrap().is_some());
    }
}
