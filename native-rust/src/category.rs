use crate::{
    catalogue::{Catalogue, LoadProgress, fail, interleave, success},
    cms,
    model::{array, number, s},
};
use anyhow::{Context, Result, bail};
use futures_util::{
    FutureExt, StreamExt,
    future::BoxFuture,
    stream::{self, FuturesUnordered},
};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

static SKIP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new("解说|演员|明星|资讯|新闻|预告|花絮|伦理|福利|写真|片花|榜单")
        .expect("constant regex")
});
const ORDER: &[&str] = &[
    "电影",
    "电视剧",
    "动漫",
    "综艺",
    "纪录片",
    "短剧",
    "体育",
    "少儿",
];
const CATEGORY_PROGRESS_INTERVAL: Duration = Duration::from_millis(75);
static BUCKETS: LazyLock<Vec<(&str, Regex)>> = LazyLock::new(|| {
    [
        (
            "电影",
            "电影|影院|^(动作|喜剧|爱情|科幻|恐怖|惊悚|剧情|战争|犯罪|悬疑|冒险|灾难)片?$",
        ),
        ("短剧", "短剧|微剧|竖屏"),
        ("纪录片", "纪录|记录|纪实"),
        ("动漫", "动漫|动画|番剧|漫画|漫剧"),
        ("综艺", "综艺|真人秀|脱口秀"),
        ("体育", "体育|赛事|足球|篮球|台球"),
        ("少儿", "少儿|儿童|亲子|幼教|益智"),
        (
            "电视剧",
            "电视剧|连续剧|电视|剧集|国产剧|美剧|韩剧|日剧|港剧|台剧|泰剧",
        ),
    ]
    .into_iter()
    .map(|(name, pattern)| (name, Regex::new(pattern).expect("constant regex")))
    .collect()
});
type SubRules = HashMap<&'static str, Vec<(&'static str, Regex)>>;
static SUBS: LazyLock<SubRules> = LazyLock::new(|| {
    let rules: &[(&str, &[(&str, &str)])] = &[
        (
            "电影",
            &[
                ("动作", "动作"),
                ("喜剧", "喜剧"),
                ("爱情", "爱情"),
                ("科幻", "科幻"),
                ("恐怖", "恐怖|惊悚"),
                ("剧情", "剧情"),
                ("战争", "战争"),
                ("动画", "动画|动漫"),
            ],
        ),
        (
            "电视剧",
            &[
                ("国产", "国产|大陆"),
                ("香港", "香港|港澳|港剧"),
                ("台湾", "台湾|台剧"),
                ("韩国", "韩国|韩剧"),
                ("日本", "日本|日剧"),
                ("欧美", "欧美|美剧"),
                ("泰国", "泰国|泰剧"),
                ("海外", "海外|其他"),
            ],
        ),
        (
            "动漫",
            &[
                ("国产", "国产|中国"),
                ("日本", "日本|日韩"),
                ("欧美", "欧美"),
                ("港台", "港台"),
                ("海外", "海外"),
                ("动画电影", "电影"),
                ("动画片", "动画片"),
            ],
        ),
        (
            "综艺",
            &[
                ("大陆", "大陆|国产"),
                ("港台", "港台"),
                ("日韩", "日韩"),
                ("欧美", "欧美"),
            ],
        ),
        (
            "体育",
            &[
                ("足球", "足球"),
                ("篮球", "篮球"),
                ("网球", "网球"),
                ("台球", "台球|斯诺克"),
                ("其他", "其他|综合"),
            ],
        ),
        (
            "短剧",
            &[
                ("擦边短剧", "擦边"),
                ("古装仙侠", "古装|仙侠"),
                ("现代都市", "现代|都市"),
                ("穿越年代", "穿越|年代"),
                ("言情总裁", "言情|总裁"),
                ("重生民国", "重生|民国"),
                ("反转爽剧", "反转|爽剧"),
                ("脑洞悬疑", "脑洞|悬疑"),
                ("短剧", "短剧|微剧|竖屏"),
            ],
        ),
        ("纪录片", &[("纪录片", "纪录|记录|纪实")]),
    ];
    rules
        .iter()
        .map(|(bucket, subs)| {
            (
                *bucket,
                subs.iter()
                    .map(|(name, pattern)| (*name, Regex::new(pattern).expect("constant regex")))
                    .collect(),
            )
        })
        .collect()
});

pub fn leaves(classes: &[Value]) -> Vec<Value> {
    let by_id: HashMap<_, _> = classes.iter().map(|v| (s(v, "id"), v)).collect();
    let parents: HashSet<_> = classes
        .iter()
        .filter(|v| v["pid"] != "0")
        .map(|v| s(v, "pid"))
        .collect();
    let mut out = Vec::new();
    for leaf in classes.iter().filter(|v| !parents.contains(&s(v, "id"))) {
        let mut chain = vec![leaf];
        for _ in 0..7 {
            let parent = s(chain.last().expect("chain"), "pid");
            if parent == "0" {
                break;
            }
            if let Some(next) = by_id.get(&parent) {
                chain.push(next);
            } else {
                break;
            }
        }
        if chain.iter().any(|v| SKIP.is_match(&s(v, "name"))) {
            continue;
        }
        let bucket = chain.iter().find_map(|v| {
            BUCKETS
                .iter()
                .find(|(_, pattern)| pattern.is_match(&s(v, "name")))
                .map(|(name, _)| *name)
        });
        let bucket = if s(leaf, "name") == "动画片"
            && chain.iter().any(|v| s(v, "name").contains("电影"))
        {
            Some("电影")
        } else {
            bucket
        };
        let Some(bucket) = bucket else {
            continue;
        };
        let name = s(leaf, "name");
        let rules = SUBS.get(bucket).map(Vec::as_slice).unwrap_or(&[]);
        let found = rules
            .iter()
            .enumerate()
            .find(|(_, (_, pattern))| pattern.is_match(&name));
        let (order, sub) = found
            .map(|(i, (name, _))| (i, *name))
            .unwrap_or((rules.len(), name.as_str()));
        out.push(json!({"id":leaf["id"],"bucket":bucket,"sub":sub,"order":order}));
    }
    out
}

impl Catalogue {
    pub async fn categories(self: &Arc<Self>) -> Result<Vec<Value>> {
        self.categories_with_progress(None).await
    }

    pub async fn categories_with_progress(
        self: &Arc<Self>,
        on_progress: Option<LoadProgress>,
    ) -> Result<Vec<Value>> {
        let revision = self.sources.revision();
        let generation = self.cache.generation();
        if let Some(value) = self.cache.read(&format!("categories:{revision}")) {
            if let Some(callback) = &on_progress {
                callback(value.clone());
            }
            return Ok(array(&value));
        }
        let sites = self.available()?;
        let mut failed = false;
        let mut tasks = stream::iter(sites.into_iter().enumerate().map(
            |(index, site)| async move {
                let classes = self.classes(&site).await;
                (index, site, classes)
            },
        ))
        .buffer_unordered(self.concurrency());
        let mut merged = CategoryMerger::default();
        let mut has_content_progress = false;
        let mut last_progress_at = None;
        while let Some((index, site, classes)) = tasks.next().await {
            let mut changed = false;
            match classes {
                Ok(classes) => changed = merged.add_tree(index, &site, &classes),
                Err(error) => {
                    failed = true;
                    eprintln!("[category] {}：{error:#}", s(&site, "name"));
                }
            }
            if let Some(callback) = &on_progress
                && changed
                && (!has_content_progress
                    || last_progress_at
                        .is_none_or(|last: Instant| last.elapsed() >= CATEGORY_PROGRESS_INTERVAL))
            {
                callback(json!(merged.snapshot()));
                has_content_progress = true;
                last_progress_at = Some(Instant::now());
            }
        }
        let buckets = merged.snapshot();
        self.cache_categories(revision, generation, &buckets, failed);
        if let Some(callback) = &on_progress {
            callback(json!(buckets.clone()));
        }
        Ok(buckets)
    }

    pub async fn browse(self: &Arc<Self>, bucket: &str, sub: &str, page: usize) -> Result<Value> {
        self.browse_with_progress(bucket, sub, page, None).await
    }

    pub async fn browse_with_progress(
        self: &Arc<Self>,
        bucket: &str,
        sub: &str,
        page: usize,
        on_progress: Option<LoadProgress>,
    ) -> Result<Value> {
        let revision = self.sources.revision();
        let generation = self.cache.generation();
        let sites = self.available()?;
        let mut categories = self
            .cache
            .read(&format!("categories:{revision}"))
            .map(|v| array(&v));
        let mut merged = CategoryMerger::default();
        let mut jobs: VecDeque<_> = if let Some(categories) = &categories {
            browse_jobs(categories, &sites, bucket, sub)
                .into_iter()
                .map(|(i, id)| BrowseJob::Page(i, id))
                .collect()
        } else {
            (0..sites.len()).map(BrowseJob::Classes).collect()
        };
        let mut scheduled = HashSet::new();
        let mut pages = HashMap::new();
        let mut failed = false;
        let mut classified = 0;
        let mut pending: FuturesUnordered<BoxFuture<'_, BrowseEvent>> = FuturesUnordered::new();
        loop {
            while pending.len() < self.concurrency() {
                let Some(job) = jobs.pop_front() else {
                    break;
                };
                let sites = &sites;
                pending.push(
                    async move {
                        match job {
                            BrowseJob::Classes(i) => {
                                BrowseEvent::Classes(i, self.classes(&sites[i]).await)
                            }
                            BrowseJob::Page(i, id) => {
                                let result = self.browse_site(&sites[i], &id, page, 30).await;
                                BrowseEvent::Page((i, id), result)
                            }
                        }
                    }
                    .boxed(),
                );
            }
            let Some(event) = pending.next().await else {
                break;
            };
            match event {
                BrowseEvent::Classes(index, result) => {
                    classified += 1;
                    match result {
                        Ok(classes) => {
                            merged.add_tree(index, &sites[index], &classes);
                        }
                        Err(error) => {
                            failed = true;
                            eprintln!("[category] {}：{error:#}", s(&sites[index], "name"));
                        }
                    }
                    let snapshot = merged.snapshot();
                    // 已知分类的内容优先启动，避免再次等待其余站点的目录。
                    for (index, id) in browse_jobs(&snapshot, &sites, bucket, sub)
                        .into_iter()
                        .rev()
                    {
                        if scheduled.insert((index, id.clone())) {
                            jobs.push_front(BrowseJob::Page(index, id));
                        }
                    }
                    if classified == sites.len() {
                        self.cache_categories(revision, generation, &snapshot, failed);
                    }
                    categories = Some(snapshot);
                }
                BrowseEvent::Page(key, result) => {
                    pages.insert(key, result);
                }
            }
            if let Some(callback) = &on_progress
                && !pages.is_empty()
            {
                let order = browse_jobs(
                    categories.as_deref().unwrap_or_default(),
                    &sites,
                    bucket,
                    sub,
                );
                callback(browse_result(&sites, &order, &pages, bucket, sub, page));
            }
        }
        let categories = categories.unwrap_or_default();
        let target = categories
            .iter()
            .find(|v| s(v, "name") == bucket)
            .with_context(|| format!("没有找到「{bucket}」这个分类"))?;
        if !sub.is_empty() && !array(&target["subs"]).iter().any(|v| s(v, "name") == sub) {
            bail!("「{bucket}」下没有「{sub}」这个子分类");
        }
        let order = browse_jobs(&categories, &sites, bucket, sub);
        Ok(browse_result(&sites, &order, &pages, bucket, sub, page))
    }

    fn cache_categories(&self, revision: u64, generation: u64, categories: &[Value], failed: bool) {
        if revision == self.sources.revision() {
            self.cache.insert_if_generation(
                generation,
                format!("categories:{revision}"),
                json!(categories),
                Duration::from_secs(if failed { 60 } else { 600 }),
                512,
            );
        }
    }

    async fn browse_site(
        self: &Arc<Self>,
        site: &Value,
        tid: &str,
        page: usize,
        limit: usize,
    ) -> (Value, usize) {
        let started = Instant::now();
        let spider = !s(site, "spiderClass").is_empty();
        let payload = if spider {
            self.spider
                .call(
                    site,
                    "category",
                    json!({"tid":tid,"pg":page.to_string(),"filter":true,"extend":{}}),
                    120.0,
                    &CancellationToken::new(),
                )
                .await
        } else {
            self.request_cms(site, json!({"ac":"detail","t":tid,"pg":page}), None)
                .await
        };
        let ms = started.elapsed().as_millis() as u64;
        match payload {
            Ok(payload) if cms::is_ok(&payload) => {
                let list = cms::list(&payload, site, limit);
                let reported = number(
                    payload
                        .get("pagecount")
                        .or_else(|| payload.get("pageCount"))
                        .or_else(|| if spider { payload.get("total") } else { None })
                        .unwrap_or(&Value::Null),
                    0.0,
                );
                let depth = if reported > 0.0 && (!spider || reported <= 1000.0) {
                    reported as usize
                } else if list.is_empty() {
                    page
                } else {
                    page + 1
                };
                if list.is_empty() {
                    (fail(site, "这个分类下没有返回内容", ms), depth)
                } else {
                    (success(site, list, ms, "返回"), depth)
                }
            }
            Ok(payload) => (
                fail(site, &format!("接口返回异常：{}", s(&payload, "msg")), ms),
                0,
            ),
            Err(error) => (fail(site, &format!("{error:#}"), ms), 0),
        }
    }
}

#[cfg(test)]
type CategoryTree = Option<(Value, Vec<Value>)>;

pub fn merge_browse_pages(previous: &[Value], current: &[Value]) -> Vec<Value> {
    let mut results = previous.to_vec();
    for mut next in current.iter().cloned() {
        if let Some(old) = results.iter_mut().find(|v| v["siteKey"] == next["siteKey"]) {
            let mut items = array(&old["list"]);
            let mut seen: HashSet<_> = items.iter().map(|v| s(v, "vod_id")).collect();
            items.extend(
                array(&next["list"])
                    .into_iter()
                    .filter(|v| seen.insert(s(v, "vod_id"))),
            );
            next["list"] = json!(items);
            *old = next;
        } else {
            results.push(next);
        }
    }
    results
}

type PageKey = (usize, String);
enum BrowseJob {
    Classes(usize),
    Page(usize, String),
}
enum BrowseEvent {
    Classes(usize, Result<Vec<Value>>),
    Page(PageKey, (Value, usize)),
}

#[derive(Default)]
struct CategoryMerger {
    buckets: Vec<CategoryBucket>,
    bucket_indexes: HashMap<String, usize>,
}

struct CategoryBucket {
    name: String,
    first_seen: (usize, usize),
    sub_indexes: HashMap<String, usize>,
    subs: Vec<CategorySub>,
}

struct CategorySub {
    name: String,
    order: Value,
    first_seen: (usize, usize),
    site_indexes: HashMap<String, usize>,
    sites: Vec<CategorySite>,
}

struct CategorySite {
    index: usize,
    key: Value,
    name: Value,
    type_ids: Vec<Value>,
}

impl CategoryMerger {
    fn add_tree(&mut self, site_index: usize, site: &Value, classes: &[Value]) -> bool {
        let mut changed = false;
        for (leaf_index, leaf) in leaves(classes).into_iter().enumerate() {
            let first_seen = (site_index, leaf_index);
            let bucket_name = s(&leaf, "bucket");
            let bucket_index = *self
                .bucket_indexes
                .entry(bucket_name.clone())
                .or_insert_with(|| {
                    let index = self.buckets.len();
                    self.buckets.push(CategoryBucket {
                        name: bucket_name,
                        first_seen,
                        sub_indexes: HashMap::new(),
                        subs: Vec::new(),
                    });
                    index
                });
            let bucket = &mut self.buckets[bucket_index];
            bucket.first_seen = bucket.first_seen.min(first_seen);

            let sub_name = s(&leaf, "sub");
            let (sub_indexes, subs) = (&mut bucket.sub_indexes, &mut bucket.subs);
            let sub_index = *sub_indexes.entry(sub_name.clone()).or_insert_with(|| {
                let index = subs.len();
                subs.push(CategorySub {
                    name: sub_name,
                    order: leaf["order"].clone(),
                    first_seen,
                    site_indexes: HashMap::new(),
                    sites: Vec::new(),
                });
                index
            });
            let sub = &mut bucket.subs[sub_index];
            sub.first_seen = sub.first_seen.min(first_seen);

            let site_key = s(site, "key");
            let (site_indexes, sites) = (&mut sub.site_indexes, &mut sub.sites);
            let site_entry = *site_indexes.entry(site_key).or_insert_with(|| {
                let index = sites.len();
                sites.push(CategorySite {
                    index: site_index,
                    key: site["key"].clone(),
                    name: site["name"].clone(),
                    type_ids: Vec::new(),
                });
                index
            });
            let type_ids = &mut sub.sites[site_entry].type_ids;
            if !type_ids.contains(&leaf["id"]) {
                type_ids.push(leaf["id"].clone());
                changed = true;
            }
        }
        changed
    }

    fn snapshot(&self) -> Vec<Value> {
        let mut buckets: Vec<_> = self.buckets.iter().collect();
        buckets.sort_by(|left, right| {
            bucket_order(&left.name)
                .cmp(&bucket_order(&right.name))
                .then_with(|| left.first_seen.cmp(&right.first_seen))
        });
        buckets
            .into_iter()
            .map(|bucket| {
                let mut subs: Vec<_> = bucket.subs.iter().collect();
                subs.sort_by(|left, right| {
                    number(&left.order, 0.0)
                        .total_cmp(&number(&right.order, 0.0))
                        .then_with(|| crate::model::compare_cn(&left.name, &right.name))
                        .then_with(|| left.first_seen.cmp(&right.first_seen))
                });
                let subs: Vec<_> = subs
                    .into_iter()
                    .map(|sub| {
                        let mut sites: Vec<_> = sub.sites.iter().collect();
                        sites.sort_by_key(|site| site.index);
                        json!({
                            "name":sub.name,
                            "sites":sites.into_iter().map(|site| json!({
                                "siteKey":site.key,
                                "siteName":site.name,
                                "typeIds":site.type_ids
                            })).collect::<Vec<_>>()
                        })
                    })
                    .collect();
                json!({"name":bucket.name,"subs":subs})
            })
            .collect()
    }
}

fn bucket_order(name: &str) -> usize {
    ORDER
        .iter()
        .position(|known| *known == name)
        .unwrap_or(ORDER.len())
}

#[cfg(test)]
fn merge_categories(trees: &[CategoryTree]) -> Vec<Value> {
    let mut merger = CategoryMerger::default();
    for (index, tree) in trees.iter().enumerate() {
        if let Some((site, classes)) = tree {
            merger.add_tree(index, site, classes);
        }
    }
    merger.snapshot()
}

fn browse_jobs(categories: &[Value], sites: &[Value], bucket: &str, sub: &str) -> Vec<PageKey> {
    let mut jobs = Vec::new();
    let mut seen = HashSet::new();
    if let Some(target) = categories.iter().find(|v| s(v, "name") == bucket) {
        for sub in array(&target["subs"])
            .into_iter()
            .filter(|v| sub.is_empty() || s(v, "name") == sub)
        {
            for entry in array(&sub["sites"]) {
                if let Some(index) = sites.iter().position(|v| v["key"] == entry["siteKey"]) {
                    for id in array(&entry["typeIds"]) {
                        let key = (index, crate::model::text(&id));
                        if seen.insert(key.clone()) {
                            jobs.push(key);
                        }
                    }
                }
            }
        }
    }
    jobs
}

fn browse_result(
    sites: &[Value],
    order: &[PageKey],
    pages: &HashMap<PageKey, (Value, usize)>,
    bucket: &str,
    sub: &str,
    page: usize,
) -> Value {
    let mut per_site: Vec<(Value, Vec<Value>, usize)> = Vec::new();
    for key in order {
        let site = &sites[key.0];
        let index = if let Some(i) = per_site
            .iter()
            .position(|(v, _, _)| v["key"] == site["key"])
        {
            i
        } else {
            per_site.push((site.clone(), Vec::new(), 0));
            per_site.len() - 1
        };
        let Some((result, depth)) = pages.get(key) else {
            continue;
        };
        per_site[index].1.push(result.clone());
        per_site[index].2 = per_site[index].2.max(*depth);
    }
    let mut results = Vec::new();
    let mut page_count = page;
    for (site, parts, depth) in per_site {
        if parts.is_empty() {
            continue;
        }
        let lists: Vec<_> = parts
            .iter()
            .filter(|v| v["ok"] == true)
            .map(|v| array(&v["list"]))
            .collect();
        let list: Vec<_> = interleave(&lists).into_iter().take(30).collect();
        if list.is_empty() {
            results.push(
                parts
                    .iter()
                    .find(|v| v["ok"] == false)
                    .cloned()
                    .unwrap_or_else(|| fail(&site, "这个分类下没有返回内容", 0)),
            );
        } else {
            page_count = page_count.max(depth);
            results.push(success(
                &site,
                list,
                parts
                    .iter()
                    .map(|v| number(&v["ms"], 0.0) as u64)
                    .max()
                    .unwrap_or(0),
                "返回",
            ));
        }
    }
    json!({"page":page,"pageCount":page_count,"bucket":bucket,"sub":sub,"results":results})
}

#[cfg(test)]
mod category_merge_test {
    use super::{Catalogue, CategoryMerger, CategoryTree, LoadProgress, merge_categories};
    use crate::{sources::Sources, storage::Store};
    use serde_json::Value;
    use serde_json::json;
    use std::{
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::Instant,
    };

    fn benchmark_classes(site_index: usize) -> Vec<Value> {
        let groups: &[(&str, &[&str])] = &[
            ("电影", &["动作", "喜剧"]),
            ("电视剧", &["国产", "香港"]),
            ("动漫", &["国产", "日本"]),
            ("综艺", &["大陆", "港台"]),
            ("纪录片", &["纪录片", "历史"]),
            ("短剧", &["古装仙侠", "现代都市"]),
            ("体育", &["足球", "篮球"]),
            ("少儿", &["亲子", "益智"]),
        ];
        let mut classes = Vec::with_capacity(24);
        for (group_index, (bucket, subs)) in groups.iter().enumerate() {
            let parent_id = format!("site-{site_index}-parent-{group_index}");
            classes.push(json!({"id":parent_id,"pid":"0","name":bucket}));
            for (sub_index, sub) in subs.iter().enumerate() {
                classes.push(json!({
                    "id":format!("site-{site_index}-leaf-{group_index}-{sub_index}"),
                    "pid":parent_id,
                    "name":sub
                }));
            }
        }
        classes
    }

    fn benchmark_catalogue(count: usize) -> (tempfile::TempDir, Arc<Catalogue>) {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        let local_sites: Vec<_> = (0..count)
            .map(|index| {
                json!({
                    "key":format!("site-{index:04}"),
                    "name":format!("基准影视源 {index:04}"),
                    "api":format!("https://class-cache-{index}.invalid/api.php"),
                    "type":3,
                    "enabled":true,
                    "searchable":true
                })
            })
            .collect();
        store.write("local-sites", &json!(local_sites)).unwrap();
        let sources = Arc::new(Sources::new(store).unwrap());
        let catalogue = Arc::new(Catalogue::new(sources.clone()));
        let revision = sources.revision();
        for site in sources.sites().unwrap() {
            let site_index = super::s(&site, "key")
                .strip_prefix("site-")
                .unwrap()
                .parse::<usize>()
                .unwrap();
            catalogue.cache.insert(
                format!("classes:{revision}:{site}"),
                json!(benchmark_classes(site_index)),
                std::time::Duration::from_secs(600),
                512,
            );
        }
        (folder, catalogue)
    }

    async fn measure_category_progress(
        count: usize,
        with_progress: bool,
    ) -> (f64, usize, Vec<Value>, Option<f64>) {
        let (_folder, catalogue) = benchmark_catalogue(count);
        let callback_count = Arc::new(AtomicUsize::new(0));
        let final_snapshot = Arc::new(Mutex::new(None));
        let first_progress_ms = Arc::new(Mutex::new(None));
        let call_started = Instant::now();
        let progress: Option<LoadProgress> = with_progress.then(|| {
            let callback_count = callback_count.clone();
            let final_snapshot = final_snapshot.clone();
            let first_progress_ms = first_progress_ms.clone();
            Arc::new(move |snapshot| {
                if callback_count.fetch_add(1, Ordering::Relaxed) == 0 {
                    assert!(!super::array(&snapshot).is_empty());
                    *first_progress_ms.lock().unwrap() =
                        Some(call_started.elapsed().as_secs_f64() * 1000.0);
                }
                *final_snapshot.lock().unwrap() = Some(snapshot);
            }) as LoadProgress
        });

        let started = Instant::now();
        let result = catalogue.categories_with_progress(progress).await.unwrap();
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        let callbacks = callback_count.load(Ordering::Relaxed);
        if with_progress {
            assert_eq!(
                *final_snapshot.lock().unwrap(),
                Some(json!(result)),
                "最后一个完整分类快照必须等于方法返回结果"
            );
        } else {
            assert_eq!(callbacks, 0);
        }
        (
            elapsed_ms,
            callbacks,
            result,
            *first_progress_ms.lock().unwrap(),
        )
    }

    #[tokio::test]
    async fn measure_real_category_progress_snapshots() {
        const REPEATS: usize = 7;
        for count in [32, 100, 300] {
            let warm_without_progress = measure_category_progress(count, false).await;
            let warm_with_progress = measure_category_progress(count, true).await;
            assert_eq!(warm_without_progress.1, 0);
            assert!(warm_with_progress.1 >= 2);
            assert!(warm_with_progress.1 <= count + 1);
            assert!(warm_with_progress.3.is_some());
            assert_eq!(warm_without_progress.2, warm_with_progress.2);

            let mut without_progress = Vec::with_capacity(REPEATS);
            let mut with_progress = Vec::with_capacity(REPEATS);
            let mut progress_callbacks = Vec::with_capacity(REPEATS);
            let mut first_progress = Vec::with_capacity(REPEATS);
            for repeat in 0..REPEATS {
                let (without, with) = if repeat % 2 == 0 {
                    (
                        measure_category_progress(count, false).await,
                        measure_category_progress(count, true).await,
                    )
                } else {
                    let with = measure_category_progress(count, true).await;
                    (measure_category_progress(count, false).await, with)
                };
                assert_eq!(without.1, 0);
                assert!(with.1 >= 2);
                assert!(with.1 <= count + 1);
                assert_eq!(without.2, with.2);
                without_progress.push(without.0);
                with_progress.push(with.0);
                progress_callbacks.push(with.1 as f64);
                first_progress.push(with.3.unwrap());
            }
            without_progress.sort_by(f64::total_cmp);
            with_progress.sort_by(f64::total_cmp);
            progress_callbacks.sort_by(f64::total_cmp);
            first_progress.sort_by(f64::total_cmp);
            println!(
                "[PERF] categories sites={count} classes_per_site=24 repeats={REPEATS} \
                 no_progress_median_ms={:.3} progress_median_ms={:.3} \
                 progress_callbacks_median={:.0} first_progress_median_ms={:.3} results_equal=true",
                without_progress[REPEATS / 2],
                with_progress[REPEATS / 2],
                progress_callbacks[REPEATS / 2],
                first_progress[REPEATS / 2]
            );
        }
    }

    #[test]
    fn category_merge_keeps_order_and_deduplicates_type_ids() {
        let trees: Vec<CategoryTree> = vec![
            Some((
                json!({"key":"site-a","name":"站点甲"}),
                vec![
                    json!({"id":"movie","pid":"0","name":"电影"}),
                    json!({"id":"action","pid":"movie","name":"动作"}),
                    json!({"id":"action","pid":"movie","name":"动作"}),
                    json!({"id":"comedy-a","pid":"movie","name":"喜剧"}),
                    json!({"id":"series","pid":"0","name":"电视剧"}),
                    json!({"id":"domestic-a","pid":"series","name":"国产"}),
                ],
            )),
            Some((
                json!({"key":"site-b","name":"站点乙"}),
                vec![
                    json!({"id":"movie","pid":"0","name":"电影"}),
                    json!({"id":"action-b","pid":"movie","name":"动作"}),
                    json!({"id":"comedy-b","pid":"movie","name":"喜剧"}),
                    json!({"id":"animation","pid":"0","name":"动漫"}),
                    json!({"id":"japan","pid":"animation","name":"日本"}),
                ],
            )),
        ];

        let expected = json!([
            {
                "name":"电影",
                "subs":[
                    {"name":"动作","sites":[
                        {"siteKey":"site-a","siteName":"站点甲","typeIds":["action"]},
                        {"siteKey":"site-b","siteName":"站点乙","typeIds":["action-b"]}
                    ]},
                    {"name":"喜剧","sites":[
                        {"siteKey":"site-a","siteName":"站点甲","typeIds":["comedy-a"]},
                        {"siteKey":"site-b","siteName":"站点乙","typeIds":["comedy-b"]}
                    ]}
                ]
            },
            {
                "name":"电视剧",
                "subs":[
                    {"name":"国产","sites":[
                        {"siteKey":"site-a","siteName":"站点甲","typeIds":["domestic-a"]}
                    ]}
                ]
            },
            {
                "name":"动漫",
                "subs":[
                    {"name":"日本","sites":[
                        {"siteKey":"site-b","siteName":"站点乙","typeIds":["japan"]}
                    ]}
                ]
            }
        ]);
        assert_eq!(json!(merge_categories(&trees)), expected);

        let mut incremental = CategoryMerger::default();
        for index in [1, 0] {
            let (site, classes) = trees[index].as_ref().expect("category tree");
            incremental.add_tree(index, site, classes);
        }
        assert_eq!(json!(incremental.snapshot()), expected);
    }
}
