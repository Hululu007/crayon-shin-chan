use crate::{
    html_rules::{extract, select},
    http::{Net, Request, header_map},
    media_probe::{SAMPLE_LIMIT, identify},
    model::{number, s, text},
    sources::Sources,
};
use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use reqwest::{Client, Method, header::LOCATION, redirect::Policy};
use scraper::{ElementRef, Html};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::OnceLock, time::Duration};
use tokio_util::sync::CancellationToken;
use url::Url;

// Independent implementation of the official site's public HTTP/HTML protocol.
// Fixed protocol reference, not loaded or executed by this adapter:
// https://github.com/2hacc/TVBox/blob/5a11d843b6f8990b7f9b1a0d538d3382a1f8e97e/drpy/%E5%85%94%E5%B0%8F%E8%B4%9D.js
// Git blob SHA-1: 905d9635a528678e87d504c34fcf7fe1fbda7122.
const IOS_UA: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 16_0 like Mac OS X) AppleWebKit/605.1.15 Version/16.0 Mobile/15E148 Safari/604.1";
const PAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_PAGE: usize = 100_000;
const MAX_ITEMS: usize = 200;
const MAX_URL: usize = 8192;
const CLASSES: [(&str, &str); 4] = [("2", "儿歌"), ("3", "故事"), ("4", "国学"), ("25", "启蒙")];

fn root(site: &Value) -> Result<Url> {
    let url = Url::parse(&s(site, "api")).context("兔小贝站点地址无效")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("兔小贝站点必须使用无凭据的 HTTP 或 HTTPS 根地址");
    }
    Ok(url)
}

fn budget(sources: &Sources, site: &Value) -> Result<Duration> {
    Ok(Duration::from_secs_f64(
        number(
            &site["timeout"],
            number(&sources.store.settings()?["timeout"], 20.0),
        )
        .clamp(1.0, 300.0),
    ))
}

fn client() -> Result<Client> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client.clone());
    }
    let client = Client::builder()
        .user_agent(IOS_UA)
        .pool_idle_timeout(Duration::from_secs(90))
        .connect_timeout(Duration::from_secs(15))
        .redirect(Policy::none())
        .build()?;
    let _ = CLIENT.set(client);
    Ok(CLIENT
        .get()
        .expect("Tuxiaobei HTTP client initialized")
        .clone())
}

fn headers(root: &Url) -> Value {
    // This public site never needs subscription or configured-site credentials.
    json!({"User-Agent":IOS_UA,"Referer":root.as_str()})
}

fn http_url(base: &Url, input: &str) -> Result<Url> {
    if input.is_empty() || input.len() > MAX_URL || input.chars().any(char::is_control) {
        bail!("兔小贝 HTTP 地址无效");
    }
    let url = base.join(input).context("兔小贝 HTTP 地址无效")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        bail!("兔小贝 HTTP 地址不能包含凭据或片段");
    }
    Ok(url)
}

fn video_id(input: &str) -> bool {
    !input.is_empty()
        && input.len() <= 20
        && input.bytes().all(|v| v.is_ascii_digit())
        && input.bytes().any(|v| v != b'0')
}

fn play_url(root: &Url, input: &str) -> Result<Url> {
    let url = if video_id(input) {
        root.join(&format!("play/{input}"))?
    } else {
        http_url(root, input).context("兔小贝播放页地址无效")?
    };
    if url.origin() != root.origin()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || !url.path().strip_prefix("/play/").is_some_and(video_id)
    {
        bail!("兔小贝播放页地址无效");
    }
    Ok(url)
}

fn field(value: &Value, name: &str) -> Result<String> {
    match value {
        Value::Null => Ok(String::new()),
        Value::String(value) => Ok(value.clone()),
        Value::Number(value) if value.as_u64().is_some() => Ok(value.to_string()),
        _ => bail!("兔小贝{name}格式无效"),
    }
}

fn page(query: &Value) -> Result<usize> {
    let value = field(&query["pg"], "页码")?;
    if value.is_empty() {
        return Ok(1);
    }
    if !value.bytes().all(|v| v.is_ascii_digit()) {
        bail!("兔小贝页码必须为 1 到 100000 的整数");
    }
    value
        .parse::<usize>()
        .ok()
        .filter(|v| (1..=MAX_PAGE).contains(v))
        .context("兔小贝页码必须为 1 到 100000 的整数")
}

async fn fetch(
    root: &Url,
    address: &Url,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<String> {
    let client = client()?;
    let net = Net::with_clients(client.clone(), client);
    let header = headers(root);
    let mut address = address.clone();
    let mut visited = HashSet::from([address.to_string()]);
    for redirects in 0..=5 {
        let response = net
            .request_limited(
                Request {
                    url: address.as_str(),
                    method: Method::GET,
                    headers: &header,
                    body: None,
                    timeout: timeout.as_secs_f64(),
                    allow_http_error: true,
                },
                cancel,
                PAGE_BYTES,
            )
            .await?;
        if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            if redirects == 5 {
                bail!("兔小贝页面重定向次数过多");
            }
            let location = response
                .headers
                .get(LOCATION)
                .and_then(|v| std::str::from_utf8(v.as_bytes()).ok())
                .context("兔小贝页面重定向缺少有效目标")?;
            let next = http_url(&address, location)?;
            if next.origin() != root.origin() {
                bail!("兔小贝页面重定向必须属于当前站点");
            }
            if !visited.insert(next.to_string()) {
                bail!("兔小贝页面重定向出现循环");
            }
            address = next;
            continue;
        }
        if !(200..300).contains(&response.status) {
            bail!("兔小贝返回 HTTP {}", response.status);
        }
        return Ok(response.text());
    }
    bail!("兔小贝页面重定向次数过多")
}

fn node_text(node: ElementRef<'_>) -> String {
    node.text()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn picture(root: &Url, input: &str) -> String {
    http_url(root, input)
        .map(|v| v.to_string())
        .unwrap_or_default()
}

fn html_list(input: &str, root: &Url, search: bool) -> Result<Vec<Value>> {
    let html = Html::parse_document(input);
    let container = if search {
        ".list-con"
    } else {
        ".pic-list.list-box"
    };
    let containers = select(html.root_element(), container);
    if containers.is_empty() {
        bail!("兔小贝未返回有效结果页面，页面结构可能已变化");
    }
    let mut seen = HashSet::new();
    let mut list = Vec::new();
    let mut items = 0;
    for container in containers {
        for item in select(container, ".items") {
            items += 1;
            if items > MAX_ITEMS {
                bail!("兔小贝结果超过单页 200 条上限");
            }
            let Some(link) = select(item, "a[href]").first().copied() else {
                continue;
            };
            let Some(href) = link.value().attr("href") else {
                continue;
            };
            let Ok(address) = play_url(root, href) else {
                continue;
            };
            let name = extract(item, ".text", root.as_str(), &["Text"]);
            if name.trim().is_empty() || !seen.insert(address.to_string()) {
                continue;
            }
            let image = extract(item, "mip-img&&src", root.as_str(), &["src"]);
            let remarks = extract(
                item,
                if search { ".time" } else { ".all" },
                root.as_str(),
                &["Text"],
            );
            list.push(json!({"vod_id":address.as_str(),"vod_name":name,"vod_pic":picture(root,&image),"vod_remarks":remarks}));
        }
    }
    if items > 0 && list.is_empty() {
        bail!("兔小贝结果没有有效作品，页面结构可能已变化");
    }
    Ok(list)
}

fn category_list(input: &str, root: &Url) -> Result<Vec<Value>> {
    // The official endpoint's empty callback uses anonymous JSON parentheses.
    // Only that fixed envelope is accepted; callback expressions are never evaluated.
    let input = input
        .trim()
        .strip_suffix(';')
        .unwrap_or(input.trim())
        .trim();
    let input = if let Some(inner) = input.strip_prefix('(') {
        inner
            .strip_suffix(')')
            .context("兔小贝分类 JSON 包装无效")?
            .trim()
    } else {
        input
    };
    let payload: Value = serde_json::from_str(input).context("兔小贝分类没有返回有效 JSON")?;
    if text(&payload["status"]) != "0" {
        bail!("兔小贝分类接口返回失败");
    }
    let items = payload["data"]["items"]
        .as_array()
        .context("兔小贝分类响应缺少 data.items 数组")?;
    if items.len() > MAX_ITEMS {
        bail!("兔小贝结果超过单页 200 条上限");
    }
    let mut seen = HashSet::new();
    let list: Vec<_> = items.iter().filter_map(|item| {
        let id = field(&item["video_id"], "视频编号").ok()?;
        if !video_id(&id) { return None; }
        let address = play_url(root, &id).ok()?;
        let name = item["name"].as_str()?.trim();
        if name.is_empty() || !seen.insert(address.to_string()) { return None; }
        Some(json!({"vod_id":address.as_str(),"vod_name":name,"vod_pic":picture(root,&s(item,"image")),"vod_remarks":s(item,"duration_string")}))
    }).collect();
    if !items.is_empty() && list.is_empty() {
        bail!("兔小贝分类响应没有有效作品");
    }
    Ok(list)
}

fn media_source(input: &str, root: &Url) -> Result<Url> {
    let html = Html::parse_document(input);
    let nodes = select(html.root_element(), "#videoWrap[video-src]");
    let raw = nodes
        .first()
        .and_then(|v| v.value().attr("video-src"))
        .context("兔小贝播放页缺少 video-src 媒体属性")?;
    http_url(root, raw).context("兔小贝播放页媒体地址无效")
}

fn detail(input: &str, root: &Url, address: &Url) -> Result<Value> {
    media_source(input, root)?;
    let html = Html::parse_document(input);
    let node = html.root_element();
    let name = select(node, "h1")
        .first()
        .copied()
        .map(node_text)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| extract(node, "title", address.as_str(), &["Text"]));
    if name.is_empty() {
        bail!("兔小贝详情页缺少作品名称");
    }
    let poster = extract(node, "#videoWrap&&poster", address.as_str(), &["poster"]);
    let poster = if poster.is_empty() {
        extract(
            node,
            "meta[property='og:image']&&content",
            address.as_str(),
            &["content"],
        )
    } else {
        poster
    };
    let content = extract(
        node,
        "meta[name='description']&&content",
        address.as_str(),
        &["content"],
    );
    let play = ["播放$", address.as_str()].concat();
    Ok(
        json!({"vod_id":address.as_str(),"vod_name":name,"vod_pic":picture(root,&poster),"vod_content":content,"vod_play_from":"兔小贝","vod_play_url":play}),
    )
}

async fn request_inner(
    root: &Url,
    query: &Value,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<Value> {
    let current = page(query)?;
    if query.get("wd").is_some() {
        let keyword = field(&query["wd"], "关键词")?;
        let keyword = keyword.trim();
        if keyword.chars().count() > 256 || keyword.chars().any(char::is_control) {
            bail!("兔小贝关键词不能超过 256 字或包含控制字符");
        }
        if keyword.is_empty() || current > 1 {
            return Ok(json!({"code":1,"page":current,"pagecount":1,"list":[]}));
        }
        let mut address = root.join("search/index")?;
        address.query_pairs_mut().append_pair("key", keyword);
        let list = html_list(&fetch(root, &address, timeout, cancel).await?, root, true)?;
        return Ok(json!({"code":1,"page":1,"pagecount":1,"list":list}));
    }
    let id = field(&query["ids"], "视频编号")?;
    if !id.is_empty() {
        let address = play_url(root, &id)?;
        let input = fetch(root, &address, timeout, cancel).await?;
        return Ok(json!({"code":1,"list":[detail(&input,root,&address)?]}));
    }
    let class = field(&query["t"], "分类编号")?;
    if !class.is_empty() && !CLASSES.iter().any(|v| v.0 == class) {
        bail!("兔小贝分类编号无效");
    }
    if s(query, "ac") == "list" && class.is_empty() {
        let classes: Vec<_> = CLASSES
            .iter()
            .map(|(id, name)| json!({"type_id":id,"type_name":name,"type_pid":"0"}))
            .collect();
        return Ok(json!({"code":1,"class":classes}));
    }
    if class.is_empty() {
        if current > 1 {
            return Ok(json!({"code":1,"page":current,"pagecount":1,"list":[]}));
        }
        let list = html_list(&fetch(root, root, timeout, cancel).await?, root, false)?;
        return Ok(json!({"code":1,"page":1,"pagecount":1,"list":list}));
    }
    let mut address = root.join("list/mip-data")?;
    address
        .query_pairs_mut()
        .append_pair("typeId", &class)
        .append_pair("page", &current.to_string())
        .append_pair("callback", "");
    let list = category_list(&fetch(root, &address, timeout, cancel).await?, root)?;
    // No total is published: one following page remains discoverable until an empty response.
    let pages = if list.is_empty() {
        current
    } else {
        current.saturating_add(1).min(MAX_PAGE)
    };
    Ok(json!({"code":1,"page":current,"pagecount":pages,"list":list}))
}

pub async fn request(
    sources: &Sources,
    site: &Value,
    query: &Value,
    cancel: &CancellationToken,
) -> Result<Value> {
    if cancel.is_cancelled() {
        bail!("请求已取消");
    }
    let root = root(site)?;
    let budget = budget(sources, site)?;
    tokio::select! {
        biased;
        _ = cancel.cancelled() => bail!("请求已取消"),
        result = tokio::time::timeout(budget, request_inner(&root, query, budget, cancel)) => result.context("兔小贝请求整体超时")?,
    }
}

async fn probe(root: &Url, media: Url, timeout: Duration) -> Result<Value> {
    let client = client()?;
    let mut target = media;
    let mut visited = HashSet::from([target.to_string()]);
    for redirects in 0..=5 {
        let mut header = headers(root);
        header["Range"] = json!(format!("bytes=0-{}", SAMPLE_LIMIT - 1));
        let response = client
            .get(target.clone())
            .headers(header_map(&header)?)
            .timeout(timeout)
            .send()
            .await
            .context("兔小贝媒体探测失败")?;
        if response.status().is_redirection() {
            if redirects == 5 {
                bail!("兔小贝媒体重定向次数过多");
            }
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|v| std::str::from_utf8(v.as_bytes()).ok())
                .context("兔小贝媒体重定向缺少有效目标")?;
            let next = http_url(&target, location)?;
            if !visited.insert(next.to_string()) {
                bail!("兔小贝媒体重定向出现循环");
            }
            target = next;
            continue;
        }
        if !response.status().is_success() {
            bail!("兔小贝媒体返回 HTTP {}", response.status().as_u16());
        }
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::new();
        while bytes.len() < SAMPLE_LIMIT {
            let Some(chunk) = stream.next().await else {
                break;
            };
            let chunk = chunk.context("读取兔小贝媒体探测样本失败")?;
            bytes.extend_from_slice(&chunk[..chunk.len().min(SAMPLE_LIMIT - bytes.len())]);
        }
        let report = identify(target.as_str(), &content_type, &bytes);
        if report["confidence"] != "signature" || report["kind"] == "html" {
            bail!("兔小贝播放地址未返回可识别媒体内容");
        }
        return Ok(json!({"url":target.as_str(),"header":headers(root),"probe":report}));
    }
    bail!("兔小贝媒体重定向次数过多")
}

pub async fn resolve(
    sources: &Sources,
    site: &Value,
    address: &str,
    cancel: &CancellationToken,
) -> Result<Value> {
    if cancel.is_cancelled() {
        bail!("请求已取消");
    }
    let root = root(site)?;
    let page = play_url(&root, address)?;
    let budget = budget(sources, site)?;
    let operation = async {
        let input = fetch(&root, &page, budget, cancel).await?;
        probe(&root, media_source(&input, &root)?, budget).await
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => bail!("请求已取消"),
        result = tokio::time::timeout(budget, operation) => result.context("兔小贝播放解析整体超时")?,
    }
}
