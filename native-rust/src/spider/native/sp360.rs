use super::*;

pub(super) struct Sp360 {
    base: Url,
    search_base: Url,
    skip: Vec<String>,
    filters: Value,
}
impl Sp360 {
    pub fn new(site: &Value) -> Result<Self> {
        let ext = s(site, "ext");
        let parsed: Value = if ext.trim_start().starts_with('{') {
            serde_json::from_str(&ext).context("360 ext JSON 无效")?
        } else {
            json!({})
        };
        let skip = if let Some(items) = parsed["skipSites"].as_array() {
            items.iter().map(text).collect()
        } else {
            ext.split([',', '|', '#'])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        };
        Ok(Self {
            base: base_url(site, "baseUrl", "https://api.web.360kan.com/")?,
            search_base: base_url(site, "searchBaseUrl", "https://api.so.360kan.com/")?,
            skip,
            filters: parsed
                .get("filters")
                .or_else(|| parsed.get("filter"))
                .cloned()
                .unwrap_or_else(|| {
                    // Filter labels and API values are protocol data from the pinned source snapshot.
                    // https://github.com/gzlinz2/TVBox-jar/blob/39482d28784bcef514874394b898fcd132058230/app/src/main/java/com/github/catvod/spider/SP360.java
                    serde_json::from_str(include_str!("sp360_filters.json"))
                        .expect("embedded 360 filter data")
                }),
        })
    }
    fn endpoint(&self, path: &str, pairs: &[(&str, String)]) -> Result<Url> {
        let mut url = self.base.join(path)?;
        url.query_pairs_mut()
            .extend_pairs(pairs.iter().map(|(k, v)| (*k, v.as_str())));
        Ok(url)
    }
    fn home(&self, params: &Value) -> Value {
        let mut result = json!({"class":[{"type_id":"1","type_name":"电影"},{"type_id":"2","type_name":"电视剧"},{"type_id":"3","type_name":"综艺"},{"type_id":"4","type_name":"动漫"}]});
        if params["filter"] != false && self.filters.is_object() {
            result["filters"] = self.filters.clone();
        }
        result
    }
    fn list_item(row: &Value, category: &str, search: bool) -> Result<Value> {
        let id = [if search { "en_id" } else { "id" }, "ent_id"]
            .iter()
            .map(|k| s(row, k))
            .find(|s| !s.is_empty())
            .context("360 条目缺少 ID")?;
        let title = s(row, if search { "titleTxt" } else { "title" });
        if title.is_empty() {
            bail!("360 条目缺少标题");
        }
        let cover = ["cdncover", "cover"]
            .iter()
            .map(|k| s(row, k))
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        let cover = if cover.starts_with("//") {
            format!("https:{cover}")
        } else {
            cover
        };
        Ok(
            json!({"vod_id":format!("{category}_{id}"),"vod_name":title,"vod_pic":cover,"vod_remarks":if search{s(row,"cat_name")}else{s(row,"upinfo")}}),
        )
    }
    async fn detail(&self, id: &str, request: &mut Request<'_>) -> Result<Value> {
        let (category, key) = id.split_once('_').context("360 详情 ID 格式无效")?;
        if !["1", "2", "3", "4"].contains(&category) || key.is_empty() {
            bail!("360 详情 ID 分类无效");
        }
        let base_pairs = vec![("cat", category.to_owned()), ("id", key.to_owned())];
        let payload = request
            .json(
                self.endpoint("v1/detail", &base_pairs)?,
                &json!({"Referer":"https://www.360kan.com/"}),
            )
            .await?;
        let data = payload["data"]
            .as_object()
            .context("360 详情缺少 data 对象")?;
        let data = Value::Object(data.clone());
        let sites = data["playlink_sites"]
            .as_array()
            .context("360 详情缺少播放线路")?;
        let mut lines = Vec::new();
        let mut names = Vec::new();
        for site in sites.iter().map(text).filter(|s| !self.skip.contains(s)) {
            let mut episodes = Vec::new();
            if data.get("allepidetail").is_some() {
                let count = text(&data["allupinfo"][&site])
                    .parse::<usize>()
                    .unwrap_or(0);
                if count > 20_000 {
                    bail!("360 剧集数量超过资源预算");
                }
                let initial = data["allepidetail"][&site]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if count == 0 && initial.is_empty() {
                    bail!("360 线路 {site} 缺少可核对的剧集数量");
                }
                if count > initial.len() {
                    for start in (1..=count).step_by(200) {
                        let mut pairs = base_pairs.clone();
                        pairs.extend([
                            ("site", site.clone()),
                            ("start", start.to_string()),
                            ("end", (start + 199).min(count).to_string()),
                        ]);
                        let page = request
                            .json(self.endpoint("v1/detail", &pairs)?, &json!({}))
                            .await?;
                        let rows = page["data"]["allepidetail"][&site]
                            .as_array()
                            .context("360 剧集分页响应缺少线路")?;
                        episodes.extend(Self::episodes(rows, false)?);
                    }
                    if episodes.len() < count {
                        bail!("360 线路 {site} 剧集不完整：{}/{count}", episodes.len());
                    }
                } else {
                    episodes.extend(Self::episodes(&initial, false)?);
                }
                let mut seen = std::collections::HashSet::new();
                if episodes.iter().any(|episode| {
                    !seen.insert(
                        episode
                            .split_once('$')
                            .map(|(name, _)| name)
                            .unwrap_or(episode),
                    )
                }) {
                    bail!("360 线路 {site} 剧集分页重复");
                }
                if count > 0 && episodes.len() != count {
                    bail!("360 线路 {site} 剧集数量不符：{}/{count}", episodes.len());
                }
            } else if data.get("defaultepisode").is_some() {
                if let Some(years) = data["tag"].as_object() {
                    let mut years = years.keys().collect::<Vec<_>>();
                    years.sort_by(|a, b| b.cmp(a));
                    for year in years {
                        let mut pairs = base_pairs.clone();
                        pairs.extend([("site", site.clone()), ("year", year.clone())]);
                        let page = request
                            .json(self.endpoint("v1/detail", &pairs)?, &json!({}))
                            .await?;
                        episodes.extend(Self::episodes(
                            page["data"]["defaultepisode"]
                                .as_array()
                                .context("360 综艺分年响应无剧集")?,
                            true,
                        )?);
                    }
                } else {
                    let mut pairs = base_pairs.clone();
                    pairs.push(("site", site.clone()));
                    let page = request
                        .json(self.endpoint("v1/detail", &pairs)?, &json!({}))
                        .await?;
                    episodes.extend(Self::episodes(
                        page["data"]["defaultepisode"]
                            .as_array()
                            .context("360 综艺响应无剧集")?,
                        true,
                    )?);
                }
            } else {
                let address = s(&data["playlinksdetail"][&site], "default_url");
                episodes.push(format!("正片${}", http_media(&address)?));
            }
            if episodes.is_empty() {
                bail!("360 线路 {site} 没有可用剧集");
            }
            names.push(site);
            lines.push(episodes.join("#"));
        }
        if lines.is_empty() {
            bail!("360 详情没有可用播放线路");
        }
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":data["title"],"vod_pic":data["cdncover"],"type_name":string_array(&data["moviecategory"]),"vod_year":data["pubdate"],"vod_area":string_array(&data["area"]),"vod_actor":string_array(&data["actor"]),"vod_director":string_array(&data["director"]),"vod_content":data["description"],"vod_play_from":names.join("$$$"),"vod_play_url":lines.join("$$$")}]}),
        )
    }
    fn episodes(rows: &[Value], variety: bool) -> Result<Vec<String>> {
        rows.iter()
            .map(|row| {
                if !variety && s(row, "playlink_num").trim().is_empty() {
                    bail!("360 剧集缺少集号");
                }
                let name = if variety {
                    format!("{} {}", s(row, "period"), s(row, "name"))
                        .trim()
                        .to_owned()
                } else {
                    format!("第{}集", s(row, "playlink_num"))
                };
                if name.contains(['#', '$']) {
                    bail!("剧集名称包含不支持的分隔符");
                }
                Ok(format!("{name}${}", http_media(&s(row, "url"))?))
            })
            .collect()
    }
}
impl SourceAdapter for Sp360 {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        request: &'a mut Request<'_>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match method {
                "home" => Ok(self.home(params)),
                "homeVideo" => {
                    let payload = request
                        .json(
                            self.endpoint("v1/rank", &[("cat", "1".to_owned())])?,
                            &json!({"Referer":"https://www.360kan.com/"}),
                        )
                        .await?;
                    let rows = payload["data"]
                        .as_array()
                        .context("360 热门响应缺少 data 数组")?;
                    let list = rows
                        .iter()
                        .map(|v| {
                            let mut item = v.clone();
                            if let Some(id) = v.get("ent_id") {
                                item["id"] = id.clone();
                            }
                            let category = s(v, "cat");
                            Self::list_item(
                                &item,
                                if category.is_empty() { "1" } else { &category },
                                false,
                            )
                        })
                        .collect::<Result<Vec<_>>>()?;
                    Ok(json!({"list":list}))
                }
                "category" => {
                    let category = s(params, "tid");
                    if !["1", "2", "3", "4"].contains(&category.as_str()) {
                        bail!("360 分类 ID 无效");
                    }
                    let page = page(params)?;
                    let mut pairs = vec![
                        ("catid", category.clone()),
                        ("pageno", page.to_string()),
                        ("size", "35".to_owned()),
                    ];
                    for (input, output) in [
                        ("class", "cat"),
                        ("cat", "cat"),
                        ("year", "year"),
                        ("area", "area"),
                        ("actor", "act"),
                        ("by", "rank"),
                        ("rank", "rank"),
                    ] {
                        if let Some(value) = params["extend"].get(input) {
                            let value = text(value);
                            if !value.is_empty() {
                                if let Some((_, previous)) =
                                    pairs.iter().find(|(key, _)| *key == output)
                                {
                                    if previous != &value {
                                        bail!("360 筛选别名冲突：{output}");
                                    }
                                } else {
                                    pairs.push((output, value));
                                }
                            }
                        }
                    }
                    if !pairs.iter().any(|(k, _)| *k == "rank") {
                        pairs.push(("rank", "ranklatest".to_owned()));
                    }
                    let payload = request
                        .json(
                            self.endpoint("v1/filter/list", &pairs)?,
                            &json!({"Referer":"https://www.360kan.com/"}),
                        )
                        .await?;
                    let rows = payload["data"]["movies"]
                        .as_array()
                        .context("360 分类响应缺少 movies 数组")?;
                    let list = rows
                        .iter()
                        .map(|v| Self::list_item(v, &category, false))
                        .collect::<Result<Vec<_>>>()?;
                    let total = text(&payload["data"]["total"])
                        .parse::<usize>()
                        .context("360 分类响应缺少总条数")?;
                    Ok(
                        json!({"page":page,"pagecount":total.div_ceil(35).max(1),"limit":35,"total":total,"list":list}),
                    )
                }
                "search" => {
                    let keyword = s(params, "key");
                    if keyword.trim().is_empty() || keyword.len() > 2048 {
                        bail!("搜索词为空或过长");
                    }
                    let page = page(params)?;
                    let mut url = self.search_base.join("index")?;
                    url.query_pairs_mut().extend_pairs([
                        ("force_v", "1"),
                        ("kw", keyword.as_str()),
                        ("from", ""),
                        ("pageno", &page.to_string()),
                        ("v_ap", "1"),
                        ("tab", "all"),
                    ]);
                    let payload = request
                        .json(url, &json!({"Referer":"https://so.360kan.com/"}))
                        .await?;
                    let rows = payload["data"]["longData"]["rows"]
                        .as_array()
                        .context("360 搜索响应缺少 rows 数组")?;
                    let list = rows
                        .iter()
                        .map(|v| Self::list_item(v, &s(v, "cat_id"), true))
                        .collect::<Result<Vec<_>>>()?;
                    Ok(json!({"page":page,"list":list}))
                }
                "detail" => self.detail(&first_id(params)?, request).await,
                "player" => Ok(
                    json!({"parse":1,"jx":1,"url":http_media(&s(params,"id"))?,"header":{"User-Agent":DEFAULT_UA}}),
                ),
                _ => bail!("360 不支持 {method} 能力"),
            }
        })
    }
}
