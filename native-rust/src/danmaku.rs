use crate::{model::s, sources::Sources};
use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use roxmltree::Document;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use url::Url;

pub const MAX_XML_BYTES: usize = 20 * 1024 * 1024;
pub const MAX_ITEMS: usize = 50_000;

pub fn parse_bilibili_xml(bytes: &[u8]) -> Result<Vec<Value>> {
    if bytes.len() > MAX_XML_BYTES {
        bail!("弹幕 XML 超过 20 MB 上限");
    }
    let text = std::str::from_utf8(bytes).context("弹幕 XML 不是 UTF-8 文件")?;
    let document = Document::parse(text).context("弹幕 XML 格式无效")?;
    let mut items = Vec::new();
    for node in document.descendants().filter(|node| node.has_tag_name("d")) {
        let fields: Vec<_> = node
            .attribute("p")
            .unwrap_or_default()
            .splitn(5, ',')
            .collect();
        if fields.len() < 4 {
            continue;
        }
        let time = fields[0].parse::<f64>().context("弹幕时间无效")?;
        if !time.is_finite() || time < 0.0 {
            bail!("弹幕时间必须是非负有限数");
        }
        let mode = match fields[1].parse::<u8>().context("弹幕模式无效")? {
            4 => 2,
            5 => 1,
            _ => 0,
        };
        let color = fields[3].parse::<u32>().context("弹幕颜色无效")?;
        if color > 0xFF_FFFF {
            bail!("弹幕颜色超出 RGB 范围");
        }
        let message = node.text().unwrap_or_default().trim();
        if message.is_empty() {
            continue;
        }
        items.push(json!({"text":message,"time":time,"mode":mode,"color":format!("#{color:06X}")}));
        if items.len() > MAX_ITEMS {
            bail!("弹幕超过 50,000 条上限");
        }
    }
    if items.is_empty() {
        bail!("没有找到有效的 Bilibili 弹幕");
    }
    Ok(items)
}

pub fn normalize_remote_comments(value: &Value) -> Result<Vec<Value>> {
    let comments = value
        .get("comments")
        .and_then(Value::as_array)
        .or_else(|| value.as_array())
        .ok_or_else(|| anyhow::anyhow!("弹幕服务返回中没有 comments 数组"))?;
    if comments.len() > MAX_ITEMS {
        bail!("在线弹幕超过 50,000 条上限");
    }
    let mut out = Vec::with_capacity(comments.len().min(MAX_ITEMS));
    for comment in comments {
        let (time, mode, color, text) = if let Some(p) = comment.get("p").and_then(Value::as_str) {
            let fields: Vec<_> = p.splitn(9, ',').collect();
            if fields.len() < 3 {
                continue;
            }
            let time = fields[0].parse::<f64>().context("在线弹幕时间无效")?;
            let mode = match fields[1].parse::<u8>().unwrap_or(1) {
                4 => 2,
                5 => 1,
                _ => 0,
            };
            let color_number = fields[if fields.len() >= 8 { 3 } else { 2 }]
                .parse::<u32>()
                .unwrap_or(0xFF_FFFF);
            (
                time,
                mode,
                format!("#{:06X}", color_number.min(0xFF_FFFF)),
                comment
                    .get("m")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
            )
        } else {
            let native_time = comment
                .get("time")
                .and_then(Value::as_f64)
                .or_else(|| comment.get("timepoint").and_then(Value::as_f64));
            let (time, is_bilibili) = if let Some(time) = native_time {
                (time, false)
            } else if let Some(progress) = comment.get("progress").and_then(Value::as_f64) {
                (progress / 1000.0, true)
            } else {
                continue;
            };
            let raw_mode = comment.get("mode").and_then(Value::as_u64).unwrap_or(0);
            let mode = if is_bilibili {
                match raw_mode {
                    4 => 2,
                    5 => 1,
                    _ => 0,
                }
            } else {
                match raw_mode {
                    1 => 1,
                    2 => 2,
                    _ => 0,
                }
            };
            let color = comment
                .get("color")
                .and_then(Value::as_u64)
                .map(|v| format!("#{:06X}", v.min(0xFF_FFFF)))
                .or_else(|| {
                    let color = comment.get("color")?.as_str()?.strip_prefix('#')?;
                    (color.len() == 6 && color.bytes().all(|c| c.is_ascii_hexdigit()))
                        .then(|| format!("#{}", color.to_ascii_uppercase()))
                })
                .unwrap_or_else(|| "#FFFFFF".into());
            let text = comment
                .get("content")
                .and_then(Value::as_str)
                .or_else(|| comment.get("text").and_then(Value::as_str))
                .unwrap_or_default()
                .trim()
                .to_owned();
            (time, mode, color, text)
        };
        if !time.is_finite() || time < 0.0 || text.is_empty() {
            continue;
        }
        out.push(json!({"text":text,"time":time,"mode":mode,"color":color}));
    }
    if out.is_empty() {
        bail!("服务没有返回有效弹幕");
    }
    Ok(out)
}

#[derive(Clone)]
pub struct DanmakuService {
    sources: Arc<Sources>,
}

impl DanmakuService {
    pub fn new(sources: Arc<Sources>) -> Self {
        Self { sources }
    }
    fn base_url(&self) -> Result<String> {
        let value = self.sources.store.settings()?;
        let base = s(&value["danmaku"], "baseUrl")
            .trim()
            .trim_end_matches('/')
            .to_owned();
        if base.is_empty() {
            bail!("请先在「设置 → 通用 → 弹幕服务」填写兼容弹弹 play 的服务地址");
        }
        if !crate::http::is_http_url(&base) {
            bail!("弹幕服务地址必须使用 HTTP 或 HTTPS");
        }
        Ok(base)
    }
    fn endpoint(&self, path: &[&str]) -> Result<String> {
        let mut url = Url::parse(&self.base_url()?).context("弹幕服务地址无效")?;
        if path
            .iter()
            .any(|segment| segment.is_empty() || matches!(*segment, "." | ".."))
        {
            bail!("弹幕作品或剧集 ID 无效");
        }
        let has_api = url.path().trim_end_matches('/').ends_with("/api/v2");
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| anyhow::anyhow!("弹幕服务地址无效"))?;
            segments.pop_if_empty();
            if !has_api {
                segments.extend(["api", "v2"]);
            }
            segments.extend(path.iter().copied());
        }
        url.set_query(None);
        url.set_fragment(None);
        Ok(url.to_string())
    }
    async fn json(&self, url: String, cancel: &CancellationToken) -> Result<Value> {
        let timeout = self
            .sources
            .store
            .settings()
            .map(|v| crate::model::number(&v["timeout"], 20.0))
            .unwrap_or(20.0)
            .clamp(3.0, 60.0);
        // 在解压后的流上限制大小，避免共享网络层的 200 MB 上限造成额外分配。
        let read = async {
            let response = self
                .sources
                .net
                .client
                .get(&url)
                .header("Accept", "application/json")
                .timeout(std::time::Duration::from_secs_f64(timeout))
                .send()
                .await
                .context("弹幕服务网络请求失败")?;
            if !response.status().is_success() {
                bail!("HTTP {}", response.status().as_u16());
            }
            if response
                .content_length()
                .is_some_and(|size| size > MAX_XML_BYTES as u64)
            {
                bail!("弹幕服务响应超过 20 MB 上限");
            }
            let mut stream = response.bytes_stream();
            let mut bytes = Vec::new();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.context("读取弹幕服务响应失败")?;
                if bytes.len().saturating_add(chunk.len()) > MAX_XML_BYTES {
                    bail!("弹幕服务响应超过 20 MB 上限");
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok::<_, anyhow::Error>(bytes)
        };
        let bytes = tokio::select! { biased; _ = cancel.cancelled() => bail!("请求已取消"), result = read => result? };
        let value: Value = serde_json::from_slice(&bytes).context("弹幕服务返回不是有效 JSON")?;
        if value.get("success").and_then(Value::as_bool) == Some(false) {
            let message = ["errorMessage", "message", "error"]
                .iter()
                .find_map(|key| {
                    value
                        .get(*key)
                        .and_then(Value::as_str)
                        .filter(|text| !text.trim().is_empty())
                })
                .unwrap_or("服务拒绝了请求");
            bail!("弹幕服务返回失败：{message}");
        }
        Ok(value)
    }
    pub async fn search(&self, title: &str, cancel: &CancellationToken) -> Result<Vec<Value>> {
        let mut url = Url::parse(&self.endpoint(&["search", "anime"])?)?;
        url.query_pairs_mut().append_pair("keyword", title.trim());
        let value = self.json(url.to_string(), cancel).await?;
        let list = value
            .get("animes")
            .and_then(Value::as_array)
            .or_else(|| value.as_array())
            .ok_or_else(|| anyhow::anyhow!("弹幕搜索返回中没有 animes 数组"))?;
        Ok(list.iter().take(100).filter_map(|item| {
            let id = item
                .get("animeId")
                .or_else(|| item.get("bangumiId"))
                .or_else(|| item.get("id"))
                .filter(|value| value.is_string() || value.is_number())
                .map(crate::model::text)
                .unwrap_or_default();
            let title = item
                .get("animeTitle")
                .or_else(|| item.get("title"))
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            (!id.is_empty() && !title.is_empty()).then(|| json!({"id":id,"title":title,"image":item["imageUrl"],"episodeCount":item["episodeCount"],"source":item["source"]}))
        }).collect())
    }
    pub async fn episodes(&self, anime_id: &str, cancel: &CancellationToken) -> Result<Vec<Value>> {
        let value = self
            .json(self.endpoint(&["bangumi", anime_id])?, cancel)
            .await?;
        let list = value
            .pointer("/bangumi/episodes")
            .and_then(Value::as_array)
            .or_else(|| value.get("episodes").and_then(Value::as_array))
            .ok_or_else(|| anyhow::anyhow!("弹幕详情返回中没有 episodes 数组"))?;
        Ok(list.iter().take(500).filter_map(|item| {
            let id = item
                .get("episodeId")
                .or_else(|| item.get("commentId"))
                .or_else(|| item.get("id"))
                .filter(|value| value.is_string() || value.is_number())
                .map(crate::model::text)
                .unwrap_or_default();
            let title = item
                .get("episodeTitle")
                .or_else(|| item.get("title"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            (!id.is_empty()).then(|| json!({"id":id,"title":if title.is_empty(){"未知集数".into()}else{title},"url":item["url"]}))
        }).collect())
    }
    pub async fn comments(
        &self,
        episode_id: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<Value>> {
        let mut url = Url::parse(&self.endpoint(&["comment", episode_id])?)?;
        url.query_pairs_mut().append_pair("format", "json");
        normalize_remote_comments(&self.json(url.to_string(), cancel).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_bilibili_xml_and_maps_modes_and_colors() {
        let xml = r#"<i><d p="1.25,1,25,16711680,0,0,hash,1">滚动 &amp; 文本</d><d p="2,4,25,255,0,0,hash,2">底部</d><d p="3,5,25,65280,0,0,hash,3">顶部</d></i>"#;
        let items = parse_bilibili_xml(xml.as_bytes()).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0]["text"], "滚动 & 文本");
        assert_eq!(items[0]["mode"], 0);
        assert_eq!(items[0]["color"], "#FF0000");
        assert_eq!(items[1]["mode"], 2);
        assert_eq!(items[2]["mode"], 1);
    }
    #[test]
    fn rejects_invalid_xml_values() {
        assert!(parse_bilibili_xml(br#"<i><d p="-1,1,25,1,0,0,h,1">bad</d></i>"#).is_err());
        assert!(parse_bilibili_xml(br#"<i><d p="1,1">bad</d></i>"#).is_err());
    }
    #[test]
    fn normalizes_dandanplay_comments() {
        let value = json!({"comments":[{"p":"1.5,1,255,[bili]","m":"hello"},{"progress":2500,"mode":4,"color":65280,"content":"bottom"}]});
        let items = normalize_remote_comments(&value).unwrap();
        assert_eq!(items[0]["time"], 1.5);
        assert_eq!(items[0]["color"], "#0000FF");
        assert_eq!(items[1]["time"], 2.5);
        assert_eq!(items[1]["mode"], 2);
    }
    #[test]
    fn remote_objects_keep_native_modes_separate_from_bilibili_modes() {
        let items = normalize_remote_comments(&json!([
            {"time":1,"mode":0,"text":"roll"},
            {"time":2,"mode":1,"color":"#12abEF","text":"top"},
            {"time":3,"mode":2,"text":"bottom"},
            {"progress":4000,"mode":5,"content":"bili top"},
            {"p":"5,4,25,255,0,0,h,1","m":"bili bottom"}
        ]))
        .unwrap();
        assert_eq!(
            items
                .iter()
                .map(|v| v["mode"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            [0, 1, 2, 1, 2]
        );
        assert_eq!(items[1]["color"], "#12ABEF");
        assert_eq!(items[3]["time"], 4.0);
        assert_eq!(items[4]["color"], "#0000FF");
    }
    #[test]
    fn xml_rejects_nonfinite_color_overflow_and_invalid_encoding() {
        for xml in [
            r#"<i><d p="NaN,1,25,1">bad</d></i>"#,
            r#"<i><d p="1,1,25,16777216">bad</d></i>"#,
            "<i>",
        ] {
            assert!(parse_bilibili_xml(xml.as_bytes()).is_err());
        }
        assert!(parse_bilibili_xml(&[0xff]).is_err());
        assert!(parse_bilibili_xml(&vec![b' '; MAX_XML_BYTES + 1]).is_err());
    }
    #[test]
    fn remote_objects_require_valid_time_and_use_the_selected_time_format() {
        let items = normalize_remote_comments(&json!([
            {"text":"missing time"},
            {"time":null,"text":"null time"},
            {"time":"bad","text":"invalid time"},
            {"time":-1,"text":"negative time"},
            {"time":null,"progress":1500,"mode":5,"content":"top"},
            {"time":null,"timepoint":2,"mode":2,"content":null,"text":"bottom"},
            {"time":0,"mode":0,"text":"zero is valid"},
            {"p":"3,1,255,[bili]","m":true}
        ]))
        .unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0]["time"], 1.5);
        assert_eq!(items[0]["mode"], 1);
        assert_eq!(items[1]["time"], 2.0);
        assert_eq!(items[1]["mode"], 2);
        assert_eq!(items[2]["time"], 0.0);
    }
    #[test]
    fn remote_comments_enforce_the_item_limit_before_normalization() {
        let comments = Value::Array(vec![Value::Null; MAX_ITEMS + 1]);
        let error = normalize_remote_comments(&comments).unwrap_err();
        assert!(error.to_string().contains("50,000"));
    }
}
