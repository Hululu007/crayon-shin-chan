// Protocol reference: https://github.com/bizhangjie/CatVodSpider/blob/0c9346d49d951557942f4dac476a2959d20832da/app/src/main/java/com/github/catvod/spider/Ikanbot.java
// MIT License, Copyright (c) 2024 bizhangjie.
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.

use super::*;
use scraper::{Html, Selector};
use std::collections::HashSet;

pub(super) struct Ikanbot {
    base: Url,
}
impl Ikanbot {
    pub fn new(site: &Value) -> Result<Self> {
        let mut config = site.clone();
        let ext = s(site, "ext");
        if s(&site["native"], "baseUrl").is_empty() && !ext.is_empty() {
            if !crate::http::is_http_url(&ext) {
                bail!("Ikanbot ext 必须为站点 HTTP 地址");
            }
            config["native"] = json!({"baseUrl":ext});
        }
        Ok(Self {
            base: base_url(&config, "baseUrl", "https://www2.ikanbot.com/")?,
        })
    }
    fn address(&self, path: &str) -> Result<Url> {
        let target = self.base.join(path)?;
        validate_url(&target)?;
        if !same_source_origin(&self.base, &target) {
            bail!("Ikanbot 地址越过当前源域名");
        }
        Ok(target)
    }
    fn headers(&self) -> Value {
        json!({"Referer":self.base.as_str(),"User-Agent":DEFAULT_UA})
    }
    fn selector(css: &str) -> Selector {
        Selector::parse(css).expect("constant CSS selector")
    }
    fn document(html: &str) -> Result<Html> {
        let doc = Html::parse_document(html);
        let title = doc
            .select(&Self::selector("title"))
            .next()
            .map(|n| n.text().collect::<String>())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if doc.select(&Self::selector("#challenge-form, #cf-challenge-running, .cf-browser-verification, iframe[src*='challenges.cloudflare.com']")).next().is_some() || title.contains("just a moment") || title.contains("attention required! | cloudflare") {
            bail!("Ikanbot 返回人机验证页面，无法读取影片");
        }
        Ok(doc)
    }
    fn cards(&self, html: &str, css: &str) -> Result<Vec<Value>> {
        let doc = Self::document(html)?;
        let image = Self::selector("img");
        let mut found = HashSet::new();
        let mut items = Vec::new();
        for anchor in doc.select(&Self::selector(css)) {
            let Some(href) = anchor.value().attr("href") else {
                continue;
            };
            let url = self.address(href)?;
            let Some(id) = url.path().strip_prefix("/play/") else {
                continue;
            };
            if id.is_empty() || id.contains('/') || !found.insert(id.to_owned()) {
                continue;
            }
            let Some(img) = anchor.select(&image).next() else {
                continue;
            };
            let name = img.value().attr("alt").unwrap_or("").trim();
            if name.is_empty() {
                continue;
            }
            let pic = img
                .value()
                .attr("data-src")
                .or_else(|| img.value().attr("src"))
                .unwrap_or("");
            let pic = if pic.is_empty() {
                String::new()
            } else {
                let u = self.base.join(pic)?;
                validate_url(&u)?;
                u.to_string()
            };
            items.push(json!({"vod_id":id,"vod_name":name,"vod_pic":pic}));
        }
        Ok(items)
    }
    fn next_page(&self, html: &str, current: &Url) -> Result<Option<Url>> {
        let doc = Self::document(html)?;
        for a in doc.select(&Self::selector("a[rel=next], a.next, .pagination a")) {
            if (a.value().attr("rel") == Some("next")
                || a.value().classes().any(|c| c == "next")
                || a.text().collect::<String>().contains("下一页"))
                && let Some(href) = a.value().attr("href")
            {
                let next = current.join(href)?;
                validate_url(&next)?;
                if !same_source_origin(&self.base, &next) {
                    bail!("Ikanbot 分页越过当前源域名");
                }
                return Ok(Some(next));
            }
        }
        Ok(None)
    }
    fn token(current: &str, encrypted: &str) -> Result<String> {
        if current.len() < 4 || !current.is_ascii() || !encrypted.is_ascii() {
            bail!("Ikanbot 页面 token 参数无效");
        }
        let suffix = &current[current.len() - 4..];
        let mut rest = encrypted;
        let mut result = String::with_capacity(32);
        for digit in suffix.bytes() {
            if !digit.is_ascii_digit() {
                bail!("Ikanbot ID 后缀不是数字");
            }
            let offset = ((digit - b'0') % 3 + 1) as usize;
            let end = offset + 8;
            if rest.len() < end {
                bail!("Ikanbot 页面 token 长度不足");
            }
            result.push_str(&rest[offset..end]);
            rest = &rest[end..];
        }
        Ok(result)
    }
    fn resource_lines(value: &Value) -> Result<Vec<(String, String)>> {
        let decoded = if let Some(text) = value.as_str() {
            serde_json::from_str::<Value>(text).context("Ikanbot resData 不是 JSON")?
        } else {
            value.clone()
        };
        let objects = if let Some(items) = decoded.as_array() {
            items.clone()
        } else if decoded.is_object() {
            vec![decoded]
        } else {
            bail!("Ikanbot resData 类型无效")
        };
        let mut lines = Vec::new();
        for line in objects {
            let flag = s(&line, "flag");
            if flag.is_empty() || flag.contains(['#', '$']) {
                bail!("Ikanbot 线路名称无效");
            }
            let raw = s(&line, "url");
            let mut episodes = Vec::new();
            for entry in raw.split('#').filter(|s| !s.trim().is_empty()) {
                let entry = entry.strip_suffix(&format!("${flag}")).unwrap_or(entry);
                let (name, url) = entry.split_once('$').unwrap_or(("正片", entry));
                if name.trim().is_empty() {
                    bail!("Ikanbot 剧集名称为空");
                }
                episodes.push(format!("{name}${}", http_media(url)?));
            }
            if episodes.is_empty() {
                bail!("Ikanbot 线路没有剧集");
            }
            lines.push((flag, episodes.join("#")));
        }
        Ok(lines)
    }
    async fn detail(&self, params: &Value, request: &mut Request<'_>) -> Result<Value> {
        let id = first_id(params)?;
        if !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        {
            bail!("Ikanbot ID 含不支持字符");
        }
        let html = request
            .text(self.address(&format!("play/{id}"))?, &self.headers())
            .await?;
        let (name, pic, fields, token, mtype) = {
            let doc = Self::document(&html)?;
            let attr = |css: &str, key: &str| {
                doc.select(&Self::selector(css))
                    .next()
                    .and_then(|n| n.value().attr(key))
                    .map(str::to_owned)
                    .unwrap_or_default()
            };
            let name = doc
                .select(&Self::selector("h1"))
                .next()
                .map(|n| n.text().collect::<String>())
                .context("Ikanbot 详情缺少标题")?;
            let fields = doc
                .select(&Self::selector("div.detail > h3"))
                .map(|n| n.text().collect::<String>())
                .collect::<Vec<_>>();
            let token = Self::token(
                &attr("input#current_id", "value"),
                &attr("input#e_token", "value"),
            )?;
            (
                name,
                attr("meta[property='og:image']", "content"),
                fields,
                token,
                attr("input#mtype", "value"),
            )
        };
        let mut url = self.address("api/getResN")?;
        url.query_pairs_mut().extend_pairs([
            ("videoId", id.as_str()),
            ("mtype", mtype.as_str()),
            ("token", token.as_str()),
        ]);
        let payload = request.json(url, &self.headers()).await?;
        let list = payload["data"]["list"]
            .as_array()
            .context("Ikanbot 资源响应缺少 list")?;
        let mut lines = Vec::new();
        for item in list {
            lines.extend(Self::resource_lines(&item["resData"])?);
        }
        if lines.is_empty() {
            bail!("Ikanbot 未返回播放线路");
        }
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":name,"vod_pic":self.base.join(&pic)?.to_string(),"vod_year":fields.get(1),"vod_area":fields.get(2),"vod_actor":fields.get(3),"vod_play_from":lines.iter().map(|(name,_)|name.as_str()).collect::<Vec<_>>().join("$$$"),"vod_play_url":lines.iter().map(|(_,url)|url.as_str()).collect::<Vec<_>>().join("$$$")}]}),
        )
    }
}
impl SourceAdapter for Ikanbot {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" | "homeVideo" => {
                    let html = request
                        .text(self.address("billboard.html")?, &self.headers())
                        .await?;
                    let list = self.cards(&html, "div.item-root a[href]")?;
                    if list.is_empty() {
                        bail!("Ikanbot 首页没有影片，页面结构可能已变化");
                    }
                    let mut out = json!({"list":list});
                    if method == "home" {
                        out["class"] = json!([{"type_id":"/index-movie-热门","type_name":"热门电影"},{"type_id":"/index-tv-热门","type_name":"热门剧集"},{"type_id":"/index-tv-国产剧","type_name":"国产剧"},{"type_id":"/index-tv-韩剧","type_name":"韩剧"}]);
                    }
                    Ok(out)
                }
                "category" => {
                    let tid = s(params, "tid");
                    let page = page(params)?;
                    if !(tid.starts_with("/index-movie-") || tid.starts_with("/index-tv-"))
                        || tid[1..].contains(['/', '?', '#'])
                    {
                        bail!("Ikanbot 分类 ID 无效");
                    }
                    let path = if page == 1 {
                        format!("hot{tid}.html")
                    } else {
                        format!("hot{tid}-p-{page}.html")
                    };
                    let address = self.address(&path)?;
                    let html = request.text(address.clone(), &self.headers()).await?;
                    let list = self.cards(&html, "a.item")?;
                    let more = self.next_page(&html, &address)?.is_some();
                    Ok(
                        json!({"page":page,"pagecount":if more{page+1}else{page},"limit":24,"list":list}),
                    )
                }
                "search" => {
                    let keyword = s(params, "key");
                    if keyword.trim().is_empty() || keyword.len() > 2048 {
                        bail!("搜索词为空或过长");
                    }
                    let target = page(params)?;
                    let mut url = self.address("search")?;
                    url.query_pairs_mut().append_pair("q", &keyword);
                    let mut visited = HashSet::new();
                    for page in 1..=target {
                        if !visited.insert(url.to_string()) {
                            bail!("Ikanbot 搜索分页出现循环");
                        }
                        let html = request.text(url.clone(), &self.headers()).await?;
                        let next = self.next_page(&html, &url)?;
                        if page == target {
                            return Ok(
                                json!({"page":page,"pagecount":if next.is_some(){page+1}else{page},"list":self.cards(&html,"a.cover-link")?}),
                            );
                        }
                        url = next.context("Ikanbot 搜索没有请求的后续页")?;
                    }
                    bail!("Ikanbot 搜索页数无效")
                }
                "detail" => self.detail(params, request).await,
                "player" => Ok(
                    json!({"parse":0,"url":http_media(&s(params,"id"))?,"header":self.headers()}),
                ),
                _ => bail!("Ikanbot 不支持 {method} 能力"),
            }
        })
    }
}
