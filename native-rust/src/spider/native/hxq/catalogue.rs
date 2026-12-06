use super::*;

fn categories(stype: &str) -> &'static [(&'static str, &'static str)] {
    match stype {
        "2" => &constants::CATEGORIES_2,
        "3" => &constants::CATEGORIES_3,
        _ => &constants::CATEGORIES_1,
    }
}
fn image(value: &Value) -> Result<String> {
    let nested = first(&value["image"], &["thumb", "poster", "url"])?;
    if !nested.is_empty() {
        Ok(nested)
    } else {
        first(value, &["thumb", "poster", "posterThumb", "pic"])
    }
}
fn remarks(value: &Value) -> Result<String> {
    let mut parts = Vec::new();
    if let Some((_, name)) = constants::CLASSES
        .iter()
        .find(|(id, _)| *id == integer(value, "category", 0).to_string())
    {
        parts.push((*name).to_owned());
    }
    let count = first(value, &["count", "lastSerialNo", "totalEpisode"])?;
    if !count.is_empty() {
        parts.push(format!("{count}集"));
    }
    if value.get("isFinished").is_some() {
        parts.push(
            if boolean(value, "isFinished") {
                "完结"
            } else {
                "更新中"
            }
            .to_owned(),
        );
    }
    let score = first(value, &["score", "rankScore"])?;
    if !score.is_empty() {
        parts.push(score);
    }
    Ok(parts.join(" · "))
}
pub(super) fn vod(value: &Value) -> Result<Option<Vod>> {
    if !value.is_object() {
        return Ok(None);
    }
    let id = first(value, &["sid", "seriesId", "id"])?;
    let name = first(value, &["name", "title"])?;
    if id.is_empty() || name.is_empty() {
        return Ok(None);
    }
    let updated = integer(value, "updateTime", 0);
    let updated = if updated == 0 {
        integer(value, "publishTime", 0)
    } else {
        updated
    };
    Ok(Some(Vod {
        id,
        name,
        pic: image(value)?,
        remarks: remarks(value)?,
        updated,
        fans: 0,
        rank: i32::MAX,
    }))
}
fn star(value: &Value, prefix: bool) -> Result<Option<Vod>> {
    if !value.is_object() {
        return Ok(None);
    }
    let id = if value.get("sid").is_some() {
        field(value, "sid")?
    } else {
        field(value, "id")?
    };
    let name = field(value, "name")?.trim().to_owned();
    if id.is_empty() || name.is_empty() {
        return Ok(None);
    }
    if id.contains(['|', '$', '#']) || name.contains(['|', '$', '#']) {
        bail!("Hxq 明星标识含有播放分隔符");
    }
    let fans = integer(value, "fansCount", 0).try_into().unwrap_or(0);
    let rank = integer(value, "rank", i64::from(i32::MAX))
        .try_into()
        .unwrap_or(i32::MAX);
    let remarks = if fans > 0 {
        format!("粉丝 {fans}")
    } else {
        "明星".to_owned()
    };
    let remarks = if prefix && !remarks.starts_with("明星") {
        format!("明星 · {remarks}")
    } else {
        remarks
    };
    let pic = first(value, &["thumb"])?;
    let pic = if pic.is_empty() { image(value)? } else { pic };
    Ok(Some(Vod {
        id: format!("star|{id}|{name}"),
        name,
        pic,
        remarks,
        updated: 0,
        fans,
        rank,
    }))
}
fn list(value: &Value, key: &str) -> Result<Vec<Vod>> {
    array(value, key)?
        .iter()
        .filter_map(|v| vod(v).transpose())
        .collect()
}
fn stars(value: &Value, prefix: bool) -> Result<Vec<Vod>> {
    array(value, "starList")?
        .iter()
        .filter_map(|v| star(v, prefix).transpose())
        .collect()
}
fn unique(items: Vec<Vod>) -> Vec<Vod> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|v| seen.insert(v.id.clone()))
        .collect()
}
fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}
fn filter_values(items: &[(&str, &str)]) -> Value {
    json!(
        items
            .iter()
            .map(|(n, v)| json!({"n":n,"v":v}))
            .collect::<Vec<_>>()
    )
}
impl Session<'_, '_> {
    async fn rank_ids(&mut self) -> Result<Vec<(i32, String)>> {
        if let Some(cached) = &self.state.ranks {
            return Ok(cached.clone());
        }
        let value = self.api("/api/series/rank", &[], false, false).await?;
        let mut ranks = Vec::new();
        let mut seen = HashSet::new();
        for row in array(&value, "rankings")? {
            if row.get("rid").is_none() {
                continue;
            }
            let id = integer(row, "rid", 0).try_into().unwrap_or(0);
            if !seen.insert(id) {
                continue;
            }
            let static_name = constants::RANKS
                .iter()
                .find(|(n, _)| *n == id)
                .map(|(_, name)| (*name).to_owned());
            let mut title = static_name.unwrap_or(field(row, "title")?.trim().to_owned());
            if title == "年榜" {
                title = format!(
                    "{}年榜",
                    &detail::timestamp_date(crypto::now_millis()? as i64)?[..4]
                );
            }
            if title.is_empty() {
                title = format!("榜{id}");
            }
            ranks.push((id, title));
        }
        if ranks.is_empty() {
            ranks = constants::RANKS
                .iter()
                .take(8)
                .map(|(n, s)| (*n, (*s).to_owned()))
                .collect();
        }
        ranks.sort_by_key(|(id, _)| {
            constants::RANKS
                .iter()
                .position(|(n, _)| n == id)
                .unwrap_or(usize::MAX)
        });
        self.state.ranks = Some(ranks.clone());
        Ok(ranks)
    }
    pub(super) async fn home(&mut self) -> Result<Value> {
        let mut ranked = vec![json!({"n":"全部","v":"-1"})];
        for (id, title) in self.rank_ids().await? {
            ranked.push(json!({"n":title,"v":id.to_string()}));
        }
        let mut filters = json!({"rank":[{"key":"rid","name":"榜单","value":ranked}]});
        let years = [
            ("全部", "-1"),
            ("2026", "2026"),
            ("2025", "2025"),
            ("2024", "2024"),
            ("2023", "2023"),
            ("2022", "2022"),
            ("2021", "2021"),
            ("2020", "2020"),
            ("2015-2019", "2015-2019"),
            ("更早", "1-2014"),
        ];
        for stype in ["1", "2", "3"] {
            filters[stype] = json!([{"key":"cid","name":"类型","value":filter_values(categories(stype))},{"key":"sort","name":"排序","value":filter_values(&[("最新","new"),("最热","hot"),("好评","score")])},{"key":"year","name":"年份","value":filter_values(&years)}]);
        }
        let mut modes = vec![
            json!({"n":"热门明星","v":"hot"}),
            json!({"n":"人气明星","v":"rank"}),
        ];
        modes.extend(
            constants::SURNAMES
                .chars()
                .map(|c| json!({"n":c.to_string(),"v":format!("name:{c}")})),
        );
        filters["star"] = json!([{"key":"smode","name":"筛选","value":modes}]);
        Ok(
            json!({"class":constants::CLASSES.iter().map(|(id,name)|json!({"type_id":id,"type_name":name})).collect::<Vec<_>>(),"filters":filters,"list":[]}),
        )
    }
    pub(super) async fn search_api(
        &mut self,
        page: usize,
        keyword: &str,
        refer: &str,
    ) -> Result<Value> {
        self.api(
            "/api/search/s5",
            &pairs(&[
                ("k", keyword.trim()),
                ("srefer", refer),
                ("type", "0"),
                ("page", &page.to_string()),
            ]),
            true,
            true,
        )
        .await
    }
    pub(super) async fn search(&mut self, params: &Value) -> Result<Value> {
        let keyword = first(params, &["keyword", "wd"])?;
        let keyword = keyword.trim();
        let page = pagination(params);
        if keyword.is_empty() {
            return Ok(page_result(&[], page, 20, false, None));
        }
        let value = self.search_api(page, keyword, "search_input").await?;
        let series = if array(&value, "seriesList")?.is_empty() && value["seriesData"].is_object() {
            &value["seriesData"]
        } else {
            &value
        };
        let mut vods = list(series, "seriesList")?;
        let star = stars(&value, true)?;
        let items = if page == 1 && !star.is_empty() {
            let mut rows = star;
            rows.extend(vods);
            rows
        } else {
            vods.extend(star);
            vods
        };
        let items = unique(items);
        limit(items.len())?;
        Ok(page_result(
            &items,
            page,
            20,
            boolean(&value, "more") || array(series, "seriesList")?.len() >= 15,
            None,
        ))
    }
    async fn category_page(
        &mut self,
        page: usize,
        stype: &str,
        cid: &str,
        sort: &str,
        year: &str,
    ) -> Result<(Vec<Vod>, bool)> {
        let mut query = pairs(&[
            ("stype", stype),
            ("sort", sort),
            ("page", &page.to_string()),
        ]);
        if !all(year) {
            query.push(("year".to_owned(), year.to_owned()));
            if !all(cid) {
                query.push(("cate".to_owned(), cid.to_owned()));
            }
        } else if !all(cid) {
            query.push(("cid".to_owned(), cid.to_owned()));
        }
        let value = self.api("/api/series/cate", &query, false, false).await?;
        Ok((
            list(&value, "seriesList")?,
            array(&value, "seriesList")?.len() >= 12,
        ))
    }
    async fn genre(&mut self, stype: &str, cid: &str, sort: &str, year: &str) -> Result<Vec<Vod>> {
        let key = format!("genre|{stype}|{cid}|{sort}|{year}");
        if let Some(cached) = self.state.cached(&key) {
            return Ok(cached);
        }
        let mut result = Vec::new();
        let mut seen = HashSet::new();
        for page in 1..=60 {
            let (rows, more) = self.category_page(page, stype, cid, sort, year).await?;
            if rows.is_empty() {
                break;
            }
            let before = result.len();
            for row in rows {
                if seen.insert(row.id.clone()) {
                    result.push(row);
                    limit(result.len())?;
                }
            }
            if result.len() == before || !more {
                break;
            }
        }
        if sort == "new" {
            sort_updated(&mut result);
        }
        self.state.cache(key, &result)?;
        Ok(result)
    }
    async fn all_genres(&mut self, stype: &str, sort: &str, year: &str) -> Result<Vec<Vod>> {
        let key = format!("all|{stype}|{sort}|{year}");
        if let Some(cached) = self.state.cached(&key) {
            return Ok(cached);
        }
        let mut groups = Vec::new();
        for (_, cid) in categories(stype).iter().filter(|(_, cid)| !all(cid)) {
            groups.push(self.genre(stype, cid, sort, year).await?);
        }
        let mut result = merge_items(groups)?;
        if result.is_empty() {
            result = self.genre(stype, "-1", sort, year).await?;
            if sort == "new" {
                sort_updated(&mut result);
            }
        }
        self.state.cache(key, &result)?;
        Ok(result)
    }
    async fn rank(&mut self, rid: &str) -> Result<Vec<Vod>> {
        let key = format!("rank|{rid}");
        if let Some(cached) = self.state.cached(&key) {
            return Ok(cached);
        }
        let mut result = Vec::new();
        let mut seen = HashSet::new();
        for page in 1..=20 {
            let value = self
                .api(
                    "/api/series/rank",
                    &pairs(&[("rid", rid), ("page", &page.to_string())]),
                    false,
                    false,
                )
                .await?;
            let rows = list(&value, "seriesList")?;
            let more = boolean(&value, "more") || array(&value, "seriesList")?.len() >= 8;
            if rows.is_empty() {
                break;
            }
            let before = result.len();
            for row in rows {
                if seen.insert(row.id.clone()) {
                    result.push(row);
                    limit(result.len())?;
                }
            }
            if result.len() == before || !more {
                break;
            }
        }
        self.state.cache(key, &result)?;
        Ok(result)
    }
    async fn all_ranks(&mut self) -> Result<Vec<Vod>> {
        let key = "all-ranks";
        if let Some(cached) = self.state.cached(key) {
            return Ok(cached);
        }
        let mut groups = Vec::new();
        for (rid, _) in self.rank_ids().await? {
            groups.push(self.rank(&rid.to_string()).await?);
        }
        let result = merge_items(groups)?;
        self.state.cache(key.to_owned(), &result)?;
        Ok(result)
    }
    async fn updating(&mut self) -> Result<Vec<Vod>> {
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        for stype in ["1", "2", "3"] {
            for page in 1..=3 {
                let value = self
                    .api(
                        "/api/series/cate",
                        &pairs(&[
                            ("stype", stype),
                            ("sort", "new"),
                            ("page", &page.to_string()),
                        ]),
                        false,
                        false,
                    )
                    .await?;
                for row in array(&value, "seriesList")? {
                    if row.get("isFinished").is_some()
                        && !boolean(row, "isFinished")
                        && !field(row, "sid")?.is_empty()
                        && let Some(vod) = vod(row)?
                        && seen.insert(vod.id.clone())
                    {
                        rows.push(vod);
                        limit(rows.len())?;
                    }
                }
                if !boolean(&value, "more") {
                    break;
                }
            }
        }
        sort_updated(&mut rows);
        Ok(rows)
    }
    async fn popular_stars(&mut self, rank: bool) -> Result<Vec<Vod>> {
        let key = if rank { "stars-rank" } else { "stars-hot" };
        if let Some(cached) = self.state.cached(key) {
            return Ok(cached);
        }
        let mut positions = HashMap::<String, usize>::new();
        let mut result = Vec::<Vod>::new();
        for surname in constants::SURNAMES.chars().take(16) {
            let value = self.search_api(1, &surname.to_string(), "star").await?;
            for item in stars(&value, false)? {
                if let Some(&at) = positions.get(&item.id) {
                    if item.fans > result[at].fans {
                        result[at] = item;
                    }
                } else {
                    positions.insert(item.id.clone(), result.len());
                    result.push(item);
                    limit(result.len())?;
                }
            }
        }
        if rank {
            result.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| b.fans.cmp(&a.fans)));
        } else {
            result.sort_by(|a, b| b.fans.cmp(&a.fans).then_with(|| a.rank.cmp(&b.rank)));
        }
        self.state.cache(key.to_owned(), &result)?;
        Ok(result)
    }
    pub(super) async fn category(&mut self, params: &Value) -> Result<Value> {
        let page = pagination(params);
        let tid = first(params, &["tid", "type_id"])?;
        let mut filter = params.get("extend").cloned().unwrap_or_else(|| json!({}));
        if let Some(raw) = filter.as_str() {
            if raw.len() > 64 * 1024 {
                bail!("Hxq 筛选超过大小预算");
            }
            filter = serde_json::from_str(raw).context("Hxq 筛选不是合法 JSON")?;
        }
        if !filter.is_object() {
            bail!("Hxq 筛选必须为对象");
        }
        let mut sort = field(&filter, "sort")?;
        let tid = match tid.as_str() {
            "new" | "新剧速递" => {
                if sort.is_empty() {
                    sort = "new".to_owned();
                }
                "1"
            }
            "variety" | "热播综艺" => {
                if sort.is_empty() {
                    sort = "hot".to_owned();
                }
                "2"
            }
            "c1" | "精选" | "热门推荐" | "jx" => {
                if sort.is_empty() {
                    sort = "hot".to_owned();
                }
                "1"
            }
            "c2" => "2",
            "c3" => "3",
            "追剧不能停" => "updating",
            other => other,
        };
        if tid == "updating" {
            return Ok(local_page(&self.updating().await?, page, 20));
        }
        if tid == "star" {
            let mode = first(&filter, &["smode", "letter"])?;
            let mode = mode.trim();
            let surname = mode.strip_prefix("name:").or_else(|| {
                if mode.chars().count() == 1 && constants::SURNAMES.contains(mode) {
                    Some(mode)
                } else {
                    None
                }
            });
            if let Some(surname) = surname {
                let value = self.search_api(page, surname, "star").await?;
                let rows = stars(&value, false)?;
                return Ok(page_result(
                    &rows,
                    page,
                    20,
                    boolean(&value, "more") || array(&value, "starList")?.len() >= 15,
                    None,
                ));
            }
            let rows = self
                .popular_stars(matches!(mode, "rank" | "人气" | "人气明星"))
                .await?;
            return Ok(local_page(&rows, page, 20));
        }
        if tid == "rank" {
            let rid = field(&filter, "rid")?;
            let rows = if all(rid.trim()) {
                self.all_ranks().await?
            } else {
                self.rank(rid.trim()).await?
            };
            return Ok(local_page(&rows, page, 24));
        }
        if !matches!(tid, "1" | "2" | "3") {
            return Ok(local_page(
                &self.all_genres("1", "new", "-1").await?,
                page,
                24,
            ));
        }
        let cid = first(&filter, &["cid", "cate"])?;
        let year = field(&filter, "year")?;
        let year = if year.trim().is_empty() {
            "-1"
        } else {
            year.trim()
        };
        let sort = if sort.trim().is_empty() {
            "new"
        } else {
            sort.trim()
        };
        let rows = if all(cid.trim()) {
            self.all_genres(tid, sort, year).await?
        } else {
            self.genre(tid, cid.trim(), sort, year).await?
        };
        Ok(local_page(&rows, page, 24))
    }
    pub(super) async fn home_video(&mut self) -> Result<Value> {
        let index = self
            .api(
                "/api/series/index",
                &pairs(&[("offset", "0")]),
                false,
                false,
            )
            .await?;
        let mut sections = vec![("精选", list(&index, "seriesList")?)];
        for (section, stype, sort, pages) in [
            ("热门推荐", "1", "hot", 2),
            ("新剧速递", "1", "new", 2),
            ("热播综艺", "2", "hot", 1),
        ] {
            let mut group = Vec::new();
            for page in 1..=pages {
                group.extend(self.category_page(page, stype, "-1", sort, "-1").await?.0);
            }
            sections.push((section, group));
        }
        let updating = self.updating().await?;
        sections.push(("追剧不能停", updating.into_iter().take(16).collect()));
        let mut seen = HashSet::new();
        let mut output = Vec::new();
        for (section, group) in sections {
            for mut row in group
                .into_iter()
                .filter(|v| seen.insert(v.id.clone()))
                .take(8)
            {
                row.remarks = if row.remarks.is_empty() {
                    section.to_owned()
                } else {
                    format!("{section} · {}", row.remarks)
                };
                output.push(row);
            }
        }
        Ok(json!({"list":output.into_iter().take(48).map(|v|v.dto()).collect::<Vec<_>>()}))
    }
}
