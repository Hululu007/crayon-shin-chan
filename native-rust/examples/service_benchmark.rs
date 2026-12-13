use anyhow::{Context, Result, ensure};
use crayon_core::{
    cache::Cache,
    catalogue::Catalogue,
    dedupe, health,
    model::{array, compare_cn, now, number, s},
    sources::Sources,
    storage::Store,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

fn measure(mut operation: impl FnMut() -> Result<()>) -> Result<Vec<f64>> {
    (0..10)
        .map(|_| {
            let started = Instant::now();
            operation()?;
            Ok(started.elapsed().as_secs_f64() * 1000.0)
        })
        .collect()
}

fn should_merge_progress(received: usize, total: usize, batch_size: usize) -> bool {
    received == 1
        || received == total
        || (received > 1 && (received - 1).is_multiple_of(batch_size))
}

fn progress_merge_points(total: usize, batch_size: usize) -> Vec<usize> {
    (1..=total)
        .filter(|&received| should_merge_progress(received, total, batch_size))
        .collect()
}

fn health_sort_benchmark(count: usize) -> Result<Value> {
    let timestamp = now();
    let sites: Vec<_> = (0..count)
        .map(|index| {
            json!({
                "key":format!("rank-{index}"),
                "spiderClass":if index % 3 == 0 { "spider" } else { "" }
            })
        })
        .collect();
    let mut health_data = json!({});
    for index in 0..count {
        let samples: Vec<_> = (0..20)
            .map(|sample| {
                json!({
                    "ok":(index + sample) % 7 != 0,
                    "ms":(index * 37 + sample * 71) % 3001,
                    "at":timestamp.saturating_sub((index * 900 + sample * 23) as u64)
                })
            })
            .collect();
        health_data[format!("rank-{index}")] = json!({
            "samples":samples,
            "cooldownUntil":0
        });
    }
    let repeated = || {
        let mut sorted = sites.clone();
        sorted.sort_by(|left, right| {
            let left_health = &health_data[s(left, "key")];
            let right_health = &health_data[s(right, "key")];
            health::cooling(left_health)
                .cmp(&health::cooling(right_health))
                .then_with(|| {
                    (!s(left, "spiderClass").is_empty()).cmp(&(!s(right, "spiderClass").is_empty()))
                })
                .then_with(|| {
                    number(&health::summary(right_health)["score"], 0.5)
                        .total_cmp(&number(&health::summary(left_health)["score"], 0.5))
                })
        });
        sorted
            .iter()
            .map(|site| s(site, "key").to_owned())
            .collect::<Vec<_>>()
    };
    let precomputed = || {
        let mut ranked: Vec<_> = sites
            .clone()
            .into_iter()
            .map(|site| {
                let health_record = &health_data[s(&site, "key")];
                let cooling = health::cooling(health_record);
                let spider = !s(&site, "spiderClass").is_empty();
                let score = number(&health::summary(health_record)["score"], 0.5);
                (site, cooling, spider, score)
            })
            .collect();
        ranked.sort_by(|left, right| {
            left.1
                .cmp(&right.1)
                .then_with(|| left.2.cmp(&right.2))
                .then_with(|| right.3.total_cmp(&left.3))
        });
        ranked
            .iter()
            .map(|(site, _, _, _)| s(site, "key").to_owned())
            .collect::<Vec<_>>()
    };
    anyhow::ensure!(
        repeated() == precomputed(),
        "预计算健康分排序改变了站点顺序（{count} 个站点）"
    );
    let repeated_ms = measure(|| {
        std::hint::black_box(repeated());
        Ok(())
    })?;
    let precomputed_ms = measure(|| {
        std::hint::black_box(precomputed());
        Ok(())
    })?;
    Ok(json!({
        "sites":count,
        "repeatedSummaryMs":repeated_ms,
        "precomputedSummaryMs":precomputed_ms
    }))
}

fn progressive_merge_benchmark() -> Result<Value> {
    let per_site: Vec<_> = (0..32)
        .map(|site| {
            json!({
                "ok":true,
                "siteKey":format!("progress-{site}"),
                "siteName":format!("影视源{site}"),
                "ms":0,
                "message":"返回",
                "list":(0..30)
                    .map(|item| json!({
                        "vod_id":format!("{site}-{item}"),
                        "vod_name":format!("影视作品{item}"),
                        "siteKey":format!("progress-{site}"),
                        "type_name":"电影",
                        "vod_year":"2026",
                        "vod_pic":"",
                        "vod_remarks":""
                    }))
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let batch_four_points = progress_merge_points(per_site.len(), 4);
    anyhow::ensure!(
        batch_four_points == [1, 5, 9, 13, 17, 21, 25, 29, 32],
        "首次结果后每四项合并的触发序列发生变化：{batch_four_points:?}"
    );
    let merge_progress = |batch_size: usize| {
        let mut received = Vec::with_capacity(per_site.len());
        let mut latest = Value::Null;
        for (index, result) in per_site.iter().enumerate() {
            received.push(result.clone());
            if should_merge_progress(index + 1, per_site.len(), batch_size) {
                latest = dedupe::merge_results(&received, "影视", true, None);
            }
        }
        latest
    };
    let per_site_output = merge_progress(1);
    let batch_four_output = merge_progress(4);
    anyhow::ensure!(
        per_site_output == batch_four_output && array(&per_site_output["merged"]).len() == 30,
        "合并搜索进度改变了最终聚合结果"
    );
    let per_site_ms = measure(|| {
        std::hint::black_box(merge_progress(1));
        Ok(())
    })?;
    let batch_four_ms = measure(|| {
        std::hint::black_box(merge_progress(4));
        Ok(())
    })?;
    Ok(json!({
        "sites":per_site.len(),
        "itemsPerSite":30,
        "perSiteMergeMs":per_site_ms,
        "firstThenEveryFourMs":batch_four_ms,
        "finalGroups":array(&per_site_output["merged"]).len(),
        "identicalFinalResult":true
    }))
}

fn components(input: &Value, directory: &Path) -> Result<Value> {
    let health_store = Store::open(directory.join("health-profile"))?;
    let health_ms = measure(|| {
        for index in 0..32 {
            health::record(&health_store, &format!("site-{index}"), true, 25)?;
        }
        Ok(())
    })?;
    let health_batched_ms = measure(|| {
        let batch = health::Batch::new(&health_store);
        for index in 0..32 {
            batch.record(&format!("site-{index}"), true, 25)?;
        }
        batch.flush()
    })?;
    let items = array(&input["merge"][0]["list"]);
    let cache = Cache::default();
    let cache_ms = measure(|| {
        for site in 0..32 {
            for item in items.iter().take(100) {
                cache.insert(
                    format!("detail:{site}:{}", item["vod_id"]),
                    item.clone(),
                    Duration::from_secs(120),
                    256,
                );
            }
        }
        Ok(())
    })?;
    let identity_ms = measure(|| {
        std::hint::black_box(items.iter().map(dedupe::key).collect::<Vec<_>>());
        Ok(())
    })?;
    let names: Vec<_> = items.iter().map(|item| s(item, "vod_name")).collect();
    let sort_ms = measure(|| {
        let mut sorted = names.clone();
        sorted.sort_by(|a, b| compare_cn(a, b));
        std::hint::black_box(sorted);
        Ok(())
    })?;
    let health_sort = [32, 100, 300]
        .into_iter()
        .map(health_sort_benchmark)
        .collect::<Result<Vec<_>>>()?;
    let progressive_merge = progressive_merge_benchmark()?;
    Ok(
        json!({"healthRecords32":health_ms,"healthBatched32":health_batched_ms,"cacheInserts3200":cache_ms,"identities1200":identity_ms,"chineseSort1200":sort_ms,"healthSort":health_sort,"progressiveMerge":progressive_merge}),
    )
}

#[tokio::main]
async fn main() -> Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    ensure!(
        arguments.len() == 2,
        "用法：service_benchmark <scenario.json> <独立数据目录>"
    );
    let input: Value = serde_json::from_slice(&std::fs::read(&arguments[0])?)?;
    let store = Arc::new(Store::open(&arguments[1])?);
    ensure!(
        store.read("sources", json!([]))? == json!([]),
        "基准测试必须使用空的独立数据目录"
    );
    store.write("sources", &input["sources"])?;
    store.save_settings(&json!({"concurrency":8,"timeout":5}))?;
    let catalogue = Arc::new(Catalogue::new(Arc::new(Sources::new(store)?)));
    let mut samples = Vec::new();
    for round in 0..10 {
        let started = Instant::now();
        let first = Arc::new(Mutex::new(None));
        let result_first = first.clone();
        let response = catalogue
            .search(
                &format!("fixture-{round}"),
                json!({}),
                Some(Arc::new(move |_, _, _| {
                    result_first
                        .lock()
                        .expect("benchmark first result")
                        .get_or_insert_with(|| started.elapsed().as_secs_f64() * 1000.0);
                })),
            )
            .await?;
        let total = started.elapsed().as_secs_f64() * 1000.0;
        let results = array(&response["results"]);
        ensure!(
            results.len() == input["sites"].as_u64().context("sites 无效")? as usize
                && results.iter().all(|v| v["ok"] == true),
            "搜索结果不完整"
        );
        let mut identity: Vec<_> = results
            .iter()
            .flat_map(|v| array(&v["list"]))
            .map(|v| {
                vec![
                    v["siteKey"].clone(),
                    v["vod_id"].clone(),
                    v["vod_name"].clone(),
                ]
            })
            .collect();
        identity.sort_by_cached_key(|v| serde_json::to_string(v).expect("benchmark identity"));
        ensure!(
            identity.len() == input["items"].as_u64().context("items 无效")? as usize,
            "影片数量不一致"
        );
        let digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&identity)?));
        samples.push(json!({"first":*first.lock().expect("benchmark first result"),"total":total,"digest":digest}));
    }
    let mut merges = Vec::new();
    for known in [false, true] {
        let mut results = input["merge"].clone();
        if known {
            for vod in results[0]["list"].as_array_mut().context("merge 无效")? {
                vod["vod_year"] = json!("2026");
            }
        }
        let mut timings = Vec::new();
        let mut digest = String::new();
        for _ in 0..10 {
            let start = Instant::now();
            let merged = dedupe::merge_results(&array(&results), "", true, None);
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            ensure!(array(&merged["merged"]).len() == 1200, "去重改变了影片数量");
            let identity: Vec<_> = merged["merged"]
                .as_array()
                .context("merged 无效")?
                .iter()
                .map(|v| {
                    json!([
                        v["siteKey"],
                        v["vod_id"],
                        v["vod_name"],
                        v["allSiteKeys"],
                        v["alternatives"]
                    ])
                })
                .collect();
            let current = format!("{:x}", Sha256::digest(serde_json::to_vec(&identity)?));
            ensure!(digest.is_empty() || digest == current, "去重结果不稳定");
            digest = current;
            timings.push(ms);
        }
        merges.push(json!({"knownYear":known,"ms":timings,"digest":digest}));
    }
    let contracts = array(&input["contracts"]);
    for (index, contract) in contracts.iter().enumerate() {
        let actual = dedupe::merge_results(
            &array(&contract["results"]),
            contract["keyword"].as_str().unwrap_or_default(),
            true,
            None,
        );
        ensure!(
            actual == contract["expected"],
            "兼容样本 {index} 的完整去重结果不一致：{actual}"
        );
    }
    let long_titles = array(&input["longTitles"]);
    let expected_long_title_digest = input["longTitleDigest"]
        .as_str()
        .context("longTitleDigest 无效")?;
    let expected_long_title_count = input["longTitleMergedCount"]
        .as_u64()
        .context("longTitleMergedCount 无效")? as usize;
    let long_title_input = json!({"list":long_titles});
    let mut long_title_samples = Vec::new();
    let mut long_title_digest = String::new();
    for _ in 0..10 {
        let start = Instant::now();
        let merged = dedupe::merge_results(std::slice::from_ref(&long_title_input), "", true, None);
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        let mut grouping: Vec<_> = array(&merged["merged"])
            .iter()
            .map(|v| {
                json!([
                    v["siteKey"],
                    v["vod_id"],
                    v["vod_name"],
                    v["allSiteKeys"],
                    array(&v["alternatives"])
                        .iter()
                        .map(|alternative| json!([
                            alternative["siteKey"],
                            alternative["vod_id"],
                            alternative["vod_name"]
                        ]))
                        .collect::<Vec<_>>()
                ])
            })
            .collect();
        grouping.sort_by_cached_key(|v| serde_json::to_string(v).expect("long title grouping"));
        ensure!(
            grouping.len() == expected_long_title_count,
            "长标题去重结果数量与 JS 基线不一致"
        );
        let current = format!("{:x}", Sha256::digest(serde_json::to_vec(&grouping)?));
        ensure!(
            current == expected_long_title_digest,
            "长标题去重结果与 JS 基线不一致"
        );
        ensure!(
            long_title_digest.is_empty() || long_title_digest == current,
            "长标题去重结果不稳定"
        );
        long_title_digest = current;
        long_title_samples.push(ms);
    }
    let profile = components(&input, Path::new(&arguments[1]))?;
    println!(
        "{}",
        json!({"search":samples,"merge":merges,"longTitleMergeMs":long_title_samples,"longTitleDigest":long_title_digest,"contracts":contracts.len(),"components":profile})
    );
    Ok(())
}
