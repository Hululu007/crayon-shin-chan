use super::*;
use regex::Regex;
use std::sync::LazyLock;

fn media_url(raw: &str) -> Result<String> {
    hls::normalize_media_url(raw, constants::CDN_BASE)
}
fn parse_media(plaintext: &str) -> Result<Option<String>> {
    if plaintext.len() > 2 * 1024 * 1024 {
        bail!("Hxq 播放解析数据超过大小预算");
    }
    if let Ok(object) = serde_json::from_str::<Value>(plaintext)
        && object.is_object()
    {
        let raw = first(&object, &["playUrl", "url", "page", "m3u8"])?;
        if !raw.is_empty() {
            return media_url(raw.trim()).map(Some);
        }
    }
    static ABS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"https?://[^\s"']+/(?:m3u8|video)/[A-Za-z0-9_]+(?:\.m3u8|\.mp4)?(?:\?[^\s"'<>]*)?"#,
        )
        .expect("constant Hxq media pattern")
    });
    static REL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"/m3u8/([A-Za-z0-9_]{20,})(?:\.m3u8)?(?:\?[^\s"'<>]*)?"#)
            .expect("constant Hxq relative media pattern")
    });
    if let Some(found) = ABS.find(plaintext) {
        return media_url(found.as_str()).map(Some);
    }
    if let Some(found) = REL.find(plaintext) {
        return media_url(found.as_str()).map(Some);
    }
    Ok(None)
}
fn hls_url(raw: &str) -> bool {
    let raw = raw.split('?').next().unwrap_or("").to_ascii_lowercase();
    raw.ends_with(".m3u8") || raw.contains("/m3u8/")
}
fn mp4_url(raw: &str) -> bool {
    let raw = raw.split('?').next().unwrap_or("").to_ascii_lowercase();
    raw.ends_with(".mp4") || raw.contains("/video/")
}
fn direct(raw: &str) -> Result<String> {
    checked(raw)?;
    if raw != raw.trim() || raw.contains('\\') {
        bail!("Hxq 媒体地址格式无效");
    }
    let url = Url::parse(raw).context("Hxq 媒体地址格式无效")?;
    validate_url(&url)?;
    if url
        .host_str()
        .is_some_and(|h| h == "crayon-inline.invalid" || h.ends_with(".crayon-inline.invalid"))
    {
        bail!("Hxq 媒体地址不能指向内部资源");
    }
    Ok(raw.to_owned())
}
impl Session<'_, '_> {
    async fn episode_source(&mut self, id: &str) -> Result<(String, String)> {
        let refer = self.state.config.refer.clone();
        let value = self
            .api(
                "/api/series2/episode/detail",
                &[
                    ("pid".to_owned(), id.to_owned()),
                    ("refer".to_owned(), refer),
                ],
                true,
                true,
            )
            .await?;
        let Some(source) = array(&value["playItem"], "sources")?.first() else {
            return Ok((String::new(), String::new()));
        };
        let scid = field(source, "scid")?;
        let encoded = field_large(source, "data")?;
        let smid = if encoded.is_empty() {
            String::new()
        } else {
            let bytes = crypto::decrypt(
                &crypto::decode(&encoded)?,
                &constants::SOURCE_KEY,
                &constants::SOURCE_IV,
            )?;
            let rows: Value =
                serde_json::from_slice(&bytes).context("Hxq 剧集来源解密数据不是 JSON")?;
            let rows = rows.as_array().context("Hxq 剧集来源解密数据必须为数组")?;
            limit(rows.len())?;
            rows.first()
                .map(|v| field(v, "smid"))
                .transpose()?
                .unwrap_or_default()
        };
        Ok((scid, smid))
    }
    async fn resolver(&mut self, pid: &str, scid: &str) -> Result<(i32, Option<Value>)> {
        let params =
            crypto::resolver_parameters(&self.state.identity, pid, scid, &self.state.config.sq)?;
        let address = self.address("/api/series/rslvV4", &params)?;
        let headers = self
            .state
            .identity
            .headers(&self.state.config.auth_token, &self.state.config.auth_uid)?;
        let response = self
            .request
            .text(address, &headers)
            .await
            .context("Hxq 播放解析请求失败")?;
        if response.trim().is_empty() {
            return Ok((-1, None));
        }
        let value: Value = serde_json::from_str(&response).context("Hxq 播放解析响应不是 JSON")?;
        if value.is_null() {
            return Ok((-1, None));
        }
        if !value.is_object() {
            bail!("Hxq 播放解析响应必须为对象");
        }
        let code = integer(&value, "rescode", -1).try_into().unwrap_or(-1);
        Ok((code, Some(value)))
    }
    fn resolved_urls(&self, value: Option<&Value>) -> Result<Vec<String>> {
        let Some(value) = value else {
            return Ok(Vec::new());
        };
        let mut result = Vec::new();
        let mut seen = HashSet::new();
        for row in array(value, "datas")? {
            let data = field_large(row, "data")?;
            if data.is_empty() {
                continue;
            }
            let plaintext = crypto::decrypt_seed(&data, &self.state.identity.hash)?;
            if let Some(media) = parse_media(&plaintext)?
                && seen.insert(media.clone())
            {
                result.push(media);
                limit(result.len())?;
            }
        }
        Ok(result)
    }
    async fn resolve(&mut self, id: &str, quick: bool) -> Result<Vec<String>> {
        if id.is_empty() || id.starts_with("ep_") {
            return Ok(Vec::new());
        }
        let (scid, _smid) = self.episode_source(id).await?;
        if scid.is_empty() {
            return Ok(Vec::new());
        }
        let (code, value) = self.resolver(id, &scid).await?;
        let urls = self.resolved_urls(value.as_ref())?;
        if !urls.is_empty() {
            return Ok(urls);
        }
        if code == 10401 || value.is_none() {
            let mut seen = HashSet::new();
            let alternatives = self
                .state
                .carriers
                .iter()
                .filter(|carrier| {
                    !carrier.is_empty() && carrier.as_str() != id && seen.insert((*carrier).clone())
                })
                .cloned()
                .collect::<Vec<_>>();
            for carrier in alternatives {
                let (code, value) = self.resolver(&carrier, &scid).await?;
                let urls = self.resolved_urls(value.as_ref())?;
                if !urls.is_empty() {
                    return Ok(urls);
                }
                if quick {
                    break;
                }
                if code == 10401 && self.state.identity.refresh()? {
                    let (_, value) = self.resolver(&carrier, &scid).await?;
                    let urls = self.resolved_urls(value.as_ref())?;
                    if !urls.is_empty() {
                        return Ok(urls);
                    }
                }
            }
        }
        if !quick {
            for _ in 0..3 {
                if !self.state.identity.refresh()? {
                    break;
                }
                let (code, value) = self.resolver(id, &scid).await?;
                let urls = self.resolved_urls(value.as_ref())?;
                if !urls.is_empty() {
                    return Ok(urls);
                }
                if code != 10401 {
                    break;
                }
            }
        }
        Ok(Vec::new())
    }
    pub(super) async fn resolve_cached(&mut self, id: &str, quick: bool) -> Result<Vec<String>> {
        if let Some(urls) = self.state.playback.get(id) {
            return Ok(urls.clone());
        }
        let urls = self.resolve(id, quick).await?;
        if !urls.is_empty() {
            if self.state.playback.len() >= 1024 {
                self.state.playback.clear();
            }
            self.state.playback.insert(id.to_owned(), urls.clone());
        }
        Ok(urls)
    }
    fn selected(&self, raw: &str, transform: bool) -> Result<Value> {
        let raw = direct(raw)?;
        let mut result = json!({"parse":0,"url":raw,"header":crypto::media_headers()});
        if transform && self.state.config.use_proxy && hls_url(&raw) {
            result["type"] = json!("m3u8");
            result["hlsTransform"] = json!({"kind":"hxq-v1","cdnBase":constants::CDN_BASE});
        }
        Ok(result)
    }
    pub(super) async fn player(&mut self, params: &Value) -> Result<Value> {
        let raw = params
            .get("id")
            .and_then(Value::as_str)
            .context("Hxq 播放标识必须为字符串")?;
        checked(raw)?;
        let raw = raw.trim();
        if raw.starts_with("http://") || raw.starts_with("https://") {
            return self.selected(raw, false);
        }
        let raw = raw.rsplit('|').next().unwrap_or("").trim();
        let raw = raw.rsplit('$').next().unwrap_or("").trim();
        let (id, part) = if let Some((id, index)) = raw.rsplit_once("~~") {
            (id, Some(index.parse::<i64>().unwrap_or(0).max(0) as usize))
        } else {
            (raw, None)
        };
        if id.is_empty() {
            bail!("Hxq 播放标识为空");
        }
        if id.starts_with("ep_") {
            bail!("Hxq 剧集尚无可解析的真实播放标识");
        }
        let urls = self.resolve_cached(id, false).await?;
        if urls.is_empty() {
            bail!("Hxq 播放解析未返回可用媒体地址");
        }
        if let Some(part) = part {
            return self.selected(&urls[part.min(urls.len() - 1)], true);
        }
        if urls.len() > 1 && urls.iter().all(|s| mp4_url(s)) {
            let mut manifest = String::from(
                "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:600\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n",
            );
            for url in urls {
                manifest.push_str("#EXTINF:600,\n");
                manifest.push_str(&direct(&url)?);
                manifest.push('\n');
                if manifest.len() > 1024 * 1024 {
                    bail!("Hxq 分段清单超过大小预算");
                }
            }
            manifest.push_str("#EXT-X-ENDLIST\n");
            return Ok(
                json!({"parse":0,"type":"m3u8","url":"","hlsManifest":manifest,"header":crypto::media_headers()}),
            );
        }
        self.selected(&urls[0], true)
    }
}
fn field_large(value: &Value, key: &str) -> Result<String> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(raw)) if raw.len() <= 12 * 1024 * 1024 => Ok(raw.clone()),
        _ => bail!("Hxq 加密字段无效或超过大小预算"),
    }
}
