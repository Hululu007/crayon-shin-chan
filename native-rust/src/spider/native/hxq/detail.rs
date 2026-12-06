use super::*;
use regex::Regex;
use std::sync::LazyLock;

impl Session<'_, '_> {
    async fn normal(&mut self, id: &str) -> Result<Value> {
        self.api(
            "/api/series2/detail/normal",
            &[("sid".to_owned(), id.to_owned())],
            true,
            true,
        )
        .await
    }
    async fn episodes(&mut self, id: &str, normal: Option<&Value>) -> Result<Vec<Episode>> {
        let mut value = normal.cloned().unwrap_or_else(|| json!({}));
        if array(&value, "playItems")?.is_empty() {
            value = self.normal(id).await?;
        }
        if array(&value, "playItems")?.is_empty() {
            value = self
                .api(
                    "/api/series2/episodes",
                    &[("sid".to_owned(), id.to_owned())],
                    true,
                    true,
                )
                .await?;
        }
        let mut result = Vec::new();
        for (index, row) in array(&value, "playItems")?.iter().enumerate() {
            if !row.is_object() {
                continue;
            }
            let id = first(row, &["pid", "programId", "id"])?;
            if id.is_empty() {
                continue;
            }
            if id.contains(['$', '#', '|']) || id.contains("~~") {
                bail!("Hxq 剧集标识含有播放分隔符");
            }
            let serial = if row.get("serialNo").is_some() {
                integer(row, "serialNo", (index + 1) as i64)
            } else {
                integer(row, "sort", (index + 1) as i64)
            }
            .try_into()
            .unwrap_or((index + 1) as i32);
            let permission = &row["permission"];
            let blocked = permission.is_object()
                && (integer(permission, "allowPlay", 1) == 0
                    || integer(permission, "type", 0) == 101);
            result.push(Episode {
                id,
                serial,
                title: first(row, &["title", "name"])?,
                blocked,
            });
        }
        result.sort_by_key(|e| e.serial);
        Ok(result)
    }
    async fn buckets(&mut self, id: &str) -> Result<(Value, Vec<(String, String)>)> {
        let normal = self.normal(id).await?;
        let mut buckets = Vec::new();
        let mut seen = HashSet::new();
        for row in array(&normal, "buckets")? {
            if !row.is_object() {
                continue;
            }
            let sid = field(row, "sid")?.trim().to_owned();
            if sid.is_empty() || !seen.insert(sid.clone()) {
                continue;
            }
            let title = clean_label(&field(row, "title")?);
            buckets.push((
                sid,
                if title.is_empty() {
                    "正片".to_owned()
                } else {
                    title
                },
            ));
        }
        if buckets.is_empty() {
            buckets.push((id.to_owned(), "正片".to_owned()));
        }
        Ok((normal, buckets))
    }
    async fn episode_line(&mut self, episodes: &[Episode], split: bool) -> Result<String> {
        let mut count = 1;
        if split {
            for episode in episodes.iter().take(2) {
                if episode.id.is_empty() || episode.id.starts_with("ep_") {
                    continue;
                }
                let urls = self.resolve_cached(&episode.id, true).await?;
                if !urls.is_empty() {
                    count = urls.len();
                    break;
                }
            }
        }
        let mut entries = Vec::new();
        for episode in episodes {
            let serial = episode.serial.max(1);
            let title = clean_label(&episode.title);
            if count > 1 && !episode.id.is_empty() && !episode.id.starts_with("ep_") {
                for part in 0..count {
                    let title = if part == 0 && !title.is_empty() {
                        format!(
                            "第{serial}集 {} {}/{count}",
                            title.chars().take(12).collect::<String>(),
                            part + 1
                        )
                    } else {
                        format!("第{serial}集 {}/{count}", part + 1)
                    };
                    entries.push(format!("{}${}~~{part}", clean_label(&title), episode.id));
                    limit(entries.len())?;
                }
            } else {
                let label = if title.is_empty() {
                    format!("第{serial}集")
                } else {
                    format!("第{serial}集 {title}")
                };
                entries.push(format!("{label}${}", episode.id));
                limit(entries.len())?;
            }
        }
        Ok(entries.join("#"))
    }
    pub(super) async fn detail(&mut self, params: &Value) -> Result<Value> {
        let id = first_id(params)?;
        checked(&id)?;
        if id.starts_with("star|") {
            return self.star_detail(&id).await;
        }
        let response = self
            .api(
                "/api/series/detail",
                &[("sid".to_owned(), id.clone())],
                false,
                false,
            )
            .await?;
        let Some(series) = response
            .get("series")
            .filter(|v| v.is_object() && !v.as_object().is_some_and(|o| o.is_empty()))
        else {
            return Ok(json!({"list":[]}));
        };
        let mut identity_series = series.clone();
        identity_series["sid"] = json!(id);
        if first(series, &["name", "title"])?.is_empty() {
            identity_series["name"] = json!(id);
        }
        let item = catalogue::vod(&identity_series)?.context("Hxq 详情缺少有效作品信息")?;
        let content = html_content(series)?;
        let (director, actor, area, content) = metadata(&content);
        let year = publication(series)?;
        let (normal, buckets) = self.buckets(&id).await?;
        let mut groups = Vec::new();
        let mut allowed = Vec::new();
        for (sid, title) in buckets {
            let episodes = self
                .episodes(&sid, if sid == id { Some(&normal) } else { None })
                .await?;
            allowed.extend(
                episodes
                    .iter()
                    .filter(|e| !e.blocked && !e.id.is_empty())
                    .map(|e| e.id.clone()),
            );
            limit(allowed.len())?;
            groups.push((title, episodes));
        }
        if !allowed.is_empty() {
            let mut seen = HashSet::new();
            allowed.extend(self.state.carriers.iter().cloned());
            allowed.retain(|id| seen.insert(id.clone()));
            limit(allowed.len())?;
            self.state.carriers = allowed;
        }
        let mut from = Vec::new();
        let mut lines = Vec::new();
        let mut counts = Vec::new();
        for (title, episodes) in groups {
            if episodes.is_empty() {
                continue;
            }
            let line = self
                .episode_line(&episodes, self.state.config.split_parts)
                .await?;
            if !line.is_empty() {
                counts.push(format!("{title}{}集", episodes.len()));
                from.push(title);
                lines.push(line);
            }
        }
        if from.is_empty() {
            from.push("正片".to_owned());
            let count =
                usize::try_from(integer(series, "count", 0).max(0)).context("Hxq 详情集数无效")?;
            limit(count)?;
            lines.push(if count > 0 {
                (1..=count)
                    .map(|n| format!("第{n}集$ep_{n}"))
                    .collect::<Vec<_>>()
                    .join("#")
            } else {
                format!("{}$", clean_label(&item.name))
            });
        }
        let remarks = if counts.len() > 1 {
            format!("{} · {}", item.remarks, counts.join(" / "))
        } else {
            item.remarks
        };
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":item.name,"vod_pic":item.pic,"vod_remarks":remarks,"vod_year":year,"vod_director":director,"vod_actor":actor,"vod_area":area,"vod_content":content,"vod_play_from":from.join("$$$"),"vod_play_url":lines.join("$$$")}]}),
        )
    }
    async fn star_detail(&mut self, id: &str) -> Result<Value> {
        let mut parts = id.splitn(3, '|');
        parts.next();
        let sid = parts.next().unwrap_or("");
        let mut name = parts.next().unwrap_or("").to_owned();
        if name.is_empty() {
            name = sid.to_owned();
        }
        let value = self.search_api(1, &name, "star").await?;
        let mut picture = String::new();
        let mut fans = String::new();
        for row in array(&value, "starList")? {
            if field(row, "sid")? == sid || field(row, "name")? == name {
                picture = field(row, "thumb")?;
                fans = field(row, "fansCount")?;
                let found = field(row, "name")?;
                if !found.is_empty() && found != "null" {
                    name = found;
                }
                break;
            }
        }
        if picture.is_empty()
            && let Some(first) = array(&value, "starList")?.first()
        {
            picture = field(first, "thumb")?;
        }
        let mut names = Vec::new();
        let mut play = Vec::new();
        for series in array(&value, "seriesList")? {
            if names.len() >= 6 {
                break;
            }
            let sid = field(series, "sid")?;
            let title = field(series, "name")?.trim().to_owned();
            if sid.is_empty() || title.is_empty() {
                continue;
            }
            let episodes = self.episodes(&sid, None).await?;
            if episodes.is_empty() {
                continue;
            }
            let label = clean_label(&title);
            let label = if label.is_empty() { sid.clone() } else { label };
            names.push(label.clone());
            self.state.add_carriers(&episodes)?;
            for episode in episodes {
                let title = clean_label(&episode.title);
                let label = format!(
                    "[{label}]第{}集{}",
                    episode.serial,
                    if title.is_empty() {
                        String::new()
                    } else {
                        format!(" {title}")
                    }
                );
                play.push(format!("{label}${}", episode.id));
                limit(play.len())?;
            }
        }
        let mut remarks = if fans.is_empty() {
            "明星".to_owned()
        } else {
            format!("粉丝 {}", fans.parse::<i32>().unwrap_or(0))
        };
        if !names.is_empty() {
            remarks.push_str(&format!(" · {}部可播", names.len()));
        }
        let content = if play.is_empty() {
            let works = array(&value, "seriesList")?
                .iter()
                .take(15)
                .map(|row| field(row, "name"))
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>();
            play.push("暂无直链，请搜索剧名$".to_owned());
            format!("韩小圈明星 · {name}\n{}", works.join(" / "))
        } else {
            format!("韩小圈明星 · {name}\n作品：{}", names.join("、"))
        };
        Ok(
            json!({"list":[{"vod_id":id,"vod_name":if name.is_empty(){id}else{&name},"vod_pic":picture,"vod_remarks":remarks,"vod_actor":name,"vod_content":content,"vod_play_from":"韩小圈","vod_play_url":play.join("#")}]}),
        )
    }
}
fn html_content(value: &Value) -> Result<String> {
    let raw = ["intro", "shorthand"]
        .iter()
        .filter_map(|key| value.get(key).and_then(Value::as_str))
        .find(|s| !s.is_empty() && *s != "null")
        .unwrap_or("");
    if raw.len() > 256 * 1024 || raw.contains('\0') {
        bail!("Hxq 简介超过大小预算或包含无效字符");
    }
    static SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)<script[^>]*>.*?</script>").expect("constant Hxq script pattern")
    });
    static STYLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)<style[^>]*>.*?</style>").expect("constant Hxq style pattern")
    });
    static BR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)<br\s*/?>").expect("constant Hxq br pattern"));
    static TAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<[^>]+>").expect("constant Hxq tag pattern"));
    static SPACE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\s+\n").expect("constant Hxq whitespace pattern"));
    let content = SCRIPT.replace_all(raw, "");
    let content = STYLE.replace_all(&content, "");
    let content = BR.replace_all(&content, "\n");
    let content = TAG.replace_all(&content, "");
    let content = SPACE.replace_all(&content, "\n");
    Ok(content
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .trim()
        .to_owned())
}
fn metadata(content: &str) -> (String, String, String, String) {
    let (mut director, mut actor, mut area) = (String::new(), String::new(), String::new());
    let mut text = Vec::new();
    for line in content.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(value) = line
            .strip_prefix("导演:")
            .or_else(|| line.strip_prefix("导演："))
        {
            director = value.trim().to_owned();
        } else if let Some(value) = line
            .strip_prefix("主演:")
            .or_else(|| line.strip_prefix("主演："))
        {
            actor = value.trim().to_owned();
        } else if let Some(value) = line
            .strip_prefix("制片国家/地区:")
            .or_else(|| line.strip_prefix("制片国家/地区："))
        {
            area = value.trim().to_owned();
        } else if ![
            "编剧:",
            "编剧：",
            "类型:",
            "类型：",
            "语言:",
            "语言：",
            "集数:",
            "集数：",
            "又名:",
            "又名：",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix))
        {
            text.push(line);
        }
    }
    (director, actor, area, text.join("\n"))
}
fn publication(value: &Value) -> Result<String> {
    let raw = field(value, "publishTime")?;
    if raw.is_empty() {
        return Ok(raw);
    }
    match raw.parse::<i64>() {
        Ok(ms) if ms > 10_000_000_000 => timestamp_date(ms),
        Ok(_) => Ok(raw.chars().take(4).collect()),
        Err(_) => Ok(raw.chars().take(10).collect()),
    }
}
#[cfg(windows)]
pub(super) fn timestamp_date(milliseconds: i64) -> Result<String> {
    #[repr(C)]
    #[derive(Default)]
    struct Fields {
        year: u16,
        month: u16,
        weekday: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FileTimeToSystemTime(file: *const FileTime, system: *mut Fields) -> i32;
        fn SystemTimeToTzSpecificLocalTimeEx(
            zone: *const std::ffi::c_void,
            utc: *const Fields,
            local: *mut Fields,
        ) -> i32;
    }
    if !(0..=253_402_300_799_999).contains(&milliseconds) {
        bail!("Hxq 发布时间超出日期范围");
    }
    let ticks = (milliseconds as u64 + 11_644_473_600_000) * 10_000;
    let file = FileTime {
        low: ticks as u32,
        high: (ticks >> 32) as u32,
    };
    let mut utc = Fields::default();
    let mut local = Fields::default();
    // All pointers address initialized repr(C) storage; the null zone selects the system zone.
    if unsafe { FileTimeToSystemTime(&file, &mut utc) } == 0
        || unsafe { SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, &mut local) } == 0
    {
        bail!("Hxq 系统本地日期转换失败");
    }
    Ok(format!(
        "{:04}-{:02}-{:02}",
        local.year, local.month, local.day
    ))
}
#[cfg(not(windows))]
pub(super) fn timestamp_date(milliseconds: i64) -> Result<String> {
    if !(0..=253_402_300_799_999).contains(&milliseconds) {
        bail!("Hxq 发布时间超出日期范围");
    }
    let z = milliseconds / 86_400_000 + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + i64::from(m <= 2);
    Ok(format!("{y:04}-{m:02}-{d:02}"))
}
