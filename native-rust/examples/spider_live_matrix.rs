//! Native live-source diagnostics; URL resolution never proves media decoding.
use anyhow::{Context, Result, bail, ensure};
use crayon_core::{
    http::Net,
    model::{flag, now, s},
    spider::{Spider, native_supported},
    storage::Store,
};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const ACTIONS: [&str; 5] = ["home", "category", "search", "detail", "player"];
const INPUT_LIMIT: u64 = 8 * 1024 * 1024;
const USAGE: &str = "cargo run --locked --no-default-features --example spider_live_matrix -- [--cases <cases.json>] [--out <directory>] [--keyword <text>] [--timeout <seconds>]";
static ERROR_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)https?://[^\s<>\"']+"#).expect("constant URL redaction pattern")
});

struct Options {
    cases: PathBuf,
    out: PathBuf,
    keyword: Option<String>,
    timeout: Option<f64>,
}

struct Matrix {
    rows: Vec<Value>,
    keyword: String,
    timeout: f64,
    input_sha256: String,
    jar: Value,
}

fn fingerprint(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn error_text(error: &str) -> String {
    ERROR_URL
        .replace_all(error, "[redacted-url]")
        .chars()
        .take(800)
        .collect()
}

fn bounded_input(mut reader: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(INPUT_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= INPUT_LIMIT, "cases JSON 超过 8 MiB");
    Ok(bytes)
}

fn parse_matrix(bytes: &[u8], options: &Options) -> Result<Matrix> {
    let input: Value = serde_json::from_slice(bytes).context("cases JSON 无效")?;
    let rows = input["cases"].as_array().context("cases 必须是数组")?;
    ensure!(!rows.is_empty(), "cases 数组为空");
    let keyword = match (&options.keyword, input.get("keyword")) {
        (Some(keyword), _) => keyword.clone(),
        (None, Some(value)) => value.as_str().context("keyword 必须为字符串")?.to_owned(),
        (None, None) => "庆余年".to_owned(),
    };
    ensure!(
        !keyword.trim().is_empty() && keyword.len() <= 2048,
        "关键词为空或过长"
    );
    let timeout = match (options.timeout, input.get("timeout")) {
        (Some(timeout), _) => timeout,
        (None, Some(value)) => value.as_f64().context("timeout 必须为数字")?,
        (None, None) => 20.0,
    };
    ensure!(
        timeout.is_finite() && (1.0..=300.0).contains(&timeout),
        "timeout 必须为 1 至 300 秒"
    );
    Ok(Matrix {
        rows: rows.clone(),
        keyword,
        timeout,
        input_sha256: fingerprint(bytes),
        jar: input["jar"].clone(),
    })
}

fn pending_record(row: &Value, index: usize) -> Value {
    let actions: serde_json::Map<String, Value> = ACTIONS
        .into_iter()
        .map(|name| {
            (
                name.to_owned(),
                json!({"ok":false,"skipped":true,"reason":"用例尚未执行"}),
            )
        })
        .collect();
    json!({
        "index":index,"key":row["key"],"name":row["name"],
        "className":row.get("className").or_else(||row.get("class")).cloned().unwrap_or(Value::Null),
        "inputSha256":fingerprint(row.to_string().as_bytes()),
        "enabledInInput":row["enabled"],"status":"pending","category":"pending",
        "decodeVerified":false,"actions":actions,"failureStages":[],"playerAttempts":[]
    })
}

fn site_for(row: &Value, index: usize, jar: &Value) -> Result<Value> {
    ensure!(row.is_object(), "case 必须是对象；原行保留在分母中");
    let key = row["key"]
        .as_str()
        .filter(|key| !key.trim().is_empty())
        .context("case 缺少非空 key 字符串")?;
    let class = row
        .get("className")
        .or_else(|| row.get("class"))
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .context("case 缺少非空 className 字符串")?;
    ensure!(key.len() <= 512 && class.len() <= 240, "case 标识过长");
    let mut site = json!({
        "key":format!("matrix-{index}-{key}"),"name":row["name"].as_str().unwrap_or(key),
        "type":3,"api":row["api"].as_str().unwrap_or(""),"spiderClass":class,
        "ext":row.get("ext").cloned().unwrap_or(json!("")),
        "jar":row.get("jar").unwrap_or(jar),
        "searchable":true,"quickSearch":true,"filterable":true,"playerType":1,
        "sourceId":"matrix","sourceName":"matrix","enabled":row.get("enabled").cloned().unwrap_or(json!(true))
    });
    for field in ["native", "header"] {
        if let Some(value) = row.get(field) {
            site[field] = value.clone();
        }
    }
    Ok(site)
}

fn skipped(reason: &str) -> Value {
    json!({"ok":false,"skipped":true,"reason":reason})
}

fn finish_record(record: &mut Value) {
    record["status"] = json!("complete");
    let failures: Vec<_> = record["actions"]
        .as_object()
        .into_iter()
        .flat_map(|actions| actions.iter())
        .filter_map(|(name, action)| {
            (action["ok"] == false && action["skipped"] != true).then_some(name.clone())
        })
        .collect();
    record["failureStages"] = json!(failures);
    record["category"] = json!(classify(record));
}

fn fail_record(record: &mut Value, stage: &str, category: &str, error: &str) {
    record["actions"][stage] = json!({"ok":false,"error":error_text(error),"failureKind":category});
    for name in ACTIONS {
        if record["actions"][name]["skipped"] == true {
            record["actions"][name] = skipped(&format!("{stage} 阶段失败，未执行"));
        }
    }
    finish_record(record);
}

async fn step(
    spider: &Spider,
    site: &Value,
    method: &str,
    params: Value,
    seconds: f64,
    record: &mut Value,
) -> Option<Value> {
    let started = Instant::now();
    let cancel = CancellationToken::new();
    let result = tokio::time::timeout(
        Duration::from_secs_f64(seconds),
        spider.call(site, method, params, seconds, &cancel),
    )
    .await;
    let ms = started.elapsed().as_millis() as u64;
    match result {
        Ok(Ok(value)) if value.is_object() => {
            record["actions"][method] = json!({"ok":true,"ms":ms,"type":"object"});
            Some(value)
        }
        Ok(Ok(_)) => {
            record["actions"][method] = json!({"ok":false,"ms":ms,"failureKind":"invalid_json","error":"返回值不是 JSON 对象"});
            None
        }
        Ok(Err(error)) => {
            record["actions"][method] =
                json!({"ok":false,"ms":ms,"error":error_text(&format!("{error:#}"))});
            None
        }
        Err(_) => {
            cancel.cancel();
            record["actions"][method] = json!({"ok":false,"ms":ms,"failureKind":"timeout","error":"Rust Spider 阶段整体超时"});
            None
        }
    }
}

fn first_item(value: &Value) -> Option<Value> {
    value["list"].as_array()?.first().cloned()
}

fn item_id(value: &Value) -> String {
    let id = s(value, "vod_id");
    if id.is_empty() { s(value, "id") } else { id }
}

fn count_list(record: &mut Value, stage: &str, value: &Value) {
    if let Some(items) = value["list"].as_array() {
        record["actions"][stage]["count"] = json!(items.len());
    } else {
        record["actions"][stage]["ok"] = json!(false);
        record["actions"][stage]["failureKind"] = json!("invalid_json");
        record["actions"][stage]["error"] = json!("响应缺少 list 数组");
    }
}

fn play_candidates(vod: &Value) -> (usize, usize, Vec<(usize, String, String)>) {
    let flags = s(vod, "vod_play_from");
    let groups = s(vod, "vod_play_url");
    let flags: Vec<_> = flags.split("$$$").collect();
    let groups: Vec<_> = groups.split("$$$").collect();
    let lines = flags.iter().filter(|flag| !flag.is_empty()).count();
    let episodes = groups
        .iter()
        .flat_map(|group| group.split("#"))
        .filter(|episode| !episode.is_empty())
        .count();
    let candidates = flags
        .iter()
        .zip(&groups)
        .enumerate()
        .filter_map(|(index, (flag, group))| {
            if flag.is_empty() {
                return None;
            }
            let episode = group.split("#").find(|episode| !episode.is_empty())?;
            let id = episode.rsplit_once("$").map_or(episode, |(_, id)| id);
            (!id.is_empty()).then(|| (index, (*flag).to_owned(), id.to_owned()))
        })
        .take(3)
        .collect();
    (lines, episodes, candidates)
}

fn resolved_player(value: &Value) -> Result<url::Url> {
    ensure!(
        !flag(&value["parse"], false) && !flag(&value["jx"], false),
        "parse_required: 源返回待解析页面；未执行远程通用解析"
    );
    ensure!(
        value["nativeMedia"].is_null()
            && value["aliMedia"].is_null()
            && value["flvSegments"].is_null(),
        "native_media_pending: 返回原生媒体回调，尚未执行媒体传输"
    );
    let address = url::Url::parse(&s(value, "url")).context("播放结果缺少有效 URL")?;
    ensure!(
        matches!(address.scheme(), "http" | "https") && address.host_str().is_some(),
        "播放结果不是 HTTP(S) 媒体地址"
    );
    Ok(address)
}

async fn category_fallback(
    spider: &Spider,
    site: &Value,
    home: Option<&Value>,
    seconds: f64,
    record: &mut Value,
) -> Option<Value> {
    let tid = home
        .and_then(|home| home["class"].as_array())
        .and_then(|classes| {
            classes.iter().find_map(|class| {
                let id = s(class, "type_id");
                let id = if id.is_empty() { s(class, "id") } else { id };
                (!id.is_empty()).then_some(id)
            })
        });
    let Some(tid) = tid else {
        record["actions"]["category"] = skipped("首页没有分类 ID，无法分类回退");
        return None;
    };
    let category = step(
        spider,
        site,
        "category",
        json!({"tid":tid,"pg":1,"filter":true,"extend":{}}),
        seconds,
        record,
    )
    .await?;
    count_list(record, "category", &category);
    first_item(&category)
}

async fn run_actions(
    spider: &Spider,
    site: &Value,
    keyword: &str,
    seconds: f64,
    record: &mut Value,
) {
    let home = step(
        spider,
        site,
        "home",
        json!({"filter":true}),
        seconds,
        record,
    )
    .await;
    if let Some(home) = &home {
        record["actions"]["home"]["classes"] = json!(home["class"].as_array().map_or(0, Vec::len));
        record["actions"]["home"]["list"] = json!(home["list"].as_array().map_or(0, Vec::len));
    }
    let search = step(
        spider,
        site,
        "search",
        json!({"key":keyword,"quick":false,"pg":1}),
        seconds,
        record,
    )
    .await;
    if let Some(search) = &search {
        count_list(record, "search", search);
    }
    let mut picked = search.as_ref().and_then(first_item);
    record["actions"]["category"] = skipped("搜索已返回首项，无需分类回退");
    if picked.is_none() {
        picked = category_fallback(spider, site, home.as_ref(), seconds, record).await;
    }
    let Some(picked) = picked else {
        record["actions"]["detail"] = skipped("搜索和分类没有首项，无法请求详情");
        record["actions"]["player"] = skipped("没有详情，无法请求播放地址");
        return;
    };
    let id = item_id(&picked);
    if id.is_empty() {
        record["actions"]["detail"] =
            json!({"ok":false,"failureKind":"invalid_json","error":"首项缺少影片 ID"});
        record["actions"]["player"] = skipped("首项缺少影片 ID，无法请求播放地址");
        return;
    }
    let detail = step(spider, site, "detail", json!({"ids":[id]}), seconds, record).await;
    let Some(vod) = detail.as_ref().and_then(first_item) else {
        if detail.is_some() {
            record["actions"]["detail"]["ok"] = json!(false);
            record["actions"]["detail"]["error"] = json!("详情没有 list 首项");
        }
        record["actions"]["player"] = skipped("详情失败或为空，无法请求播放地址");
        return;
    };
    let (lines, episodes, candidates) = play_candidates(&vod);
    record["actions"]["detail"]["lines"] = json!(lines);
    record["actions"]["detail"]["episodes"] = json!(episodes);
    record["actions"]["player"] = skipped("详情没有线路或剧集，无法请求播放地址");
    for (line, flag, id) in candidates {
        if let Some(player) = step(
            spider,
            site,
            "player",
            json!({"flag":flag,"id":id}),
            seconds,
            record,
        )
        .await
        {
            match resolved_player(&player) {
                Ok(address) => {
                    record["actions"]["player"]["urlResolved"] = json!(true);
                    record["actions"]["player"]["urlSha256"] =
                        json!(fingerprint(address.as_str().as_bytes()));
                    record["actions"]["player"]["urlScheme"] = json!(address.scheme());
                }
                Err(error) => {
                    record["actions"]["player"]["ok"] = json!(false);
                    record["actions"]["player"]["error"] = json!(error_text(&format!("{error:#}")));
                }
            }
            record["actions"]["player"]["parseRequired"] = json!(flag_value(&player));
            record["actions"]["player"]["decodeVerified"] = json!(false);
        }
        let mut attempt = record["actions"]["player"].clone();
        attempt["lineIndex"] = json!(line);
        record["playerAttempts"]
            .as_array_mut()
            .expect("initialized attempt array")
            .push(attempt);
        if record["actions"]["player"]["ok"] == true {
            break;
        }
    }
}

fn flag_value(player: &Value) -> bool {
    flag(&player["parse"], false) || flag(&player["jx"], false)
}

async fn run_case(row: Value, index: usize, jar: Value, keyword: String, seconds: f64) -> Value {
    let mut record = pending_record(&row, index);
    let site = match site_for(&row, index, &jar) {
        Ok(site) => site,
        Err(error) => {
            fail_record(&mut record, "input", "invalid_case", &format!("{error:#}"));
            return record;
        }
    };
    if !native_supported(&site) {
        fail_record(
            &mut record,
            "adapter",
            "unsupported_native",
            "native_protocol: 精确类名尚未注册 Rust 适配器；原 case 保留，未下载或执行 JAR/DEX",
        );
        return record;
    }
    record["actions"]["adapter"] = json!({"ok":true,"runtime":"rust-native"});
    let folder = match tempfile::Builder::new()
        .prefix("crayon-native-matrix-")
        .tempdir()
    {
        Ok(folder) => folder,
        Err(error) => {
            fail_record(&mut record, "setup", "harness_error", &error.to_string());
            return record;
        }
    };
    let setup =
        Store::open(folder.path()).and_then(|store| Ok(Spider::new(Arc::new(store), Net::new()?)));
    match setup {
        Ok(spider) => {
            if tokio::time::timeout(
                Duration::from_secs_f64(seconds * 8.0 + 5.0),
                run_actions(&spider, &site, &keyword, seconds, &mut record),
            )
            .await
            .is_err()
            {
                record["actions"]["case"] =
                    json!({"ok":false,"failureKind":"timeout","error":"Rust 用例整体超时"});
            }
            match tokio::time::timeout(Duration::from_secs(5), spider.stop()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    record["actions"]["cleanup"] =
                        json!({"ok":false,"error":error_text(&format!("{error:#}"))})
                }
                Err(_) => {
                    record["actions"]["cleanup"] =
                        json!({"ok":false,"failureKind":"timeout","error":"Rust Spider 停止超时"})
                }
            }
        }
        Err(error) => fail_record(&mut record, "setup", "harness_error", &format!("{error:#}")),
    }
    if let Err(error) = folder.close() {
        record["actions"]["cleanup"] = json!({"ok":false,"error":error_text(&error.to_string())});
    }
    finish_record(&mut record);
    record
}

fn classify(record: &Value) -> &str {
    let actions = &record["actions"];
    for stage in ["input", "adapter", "setup", "case"] {
        if actions[stage]["ok"] == false {
            return actions[stage]["failureKind"]
                .as_str()
                .unwrap_or("harness_error");
        }
    }
    if actions["cleanup"]["ok"] == false {
        return "cleanup_error";
    }
    let errors = actions
        .as_object()
        .into_iter()
        .flat_map(|actions| actions.values())
        .filter(|action| action["ok"] == false && action["skipped"] != true)
        .map(|action| s(action, "error"))
        .collect::<Vec<_>>()
        .join(" | ")
        .to_lowercase();
    if errors.contains("timeout") || errors.contains("timed out") || errors.contains("超时") {
        return "timeout";
    }
    if errors.contains("certificate") || errors.contains("tls") || errors.contains("证书") {
        return "tls";
    }
    if actions.as_object().is_some_and(|actions| {
        actions
            .values()
            .any(|action| action["failureKind"] == "invalid_json")
    }) {
        return "invalid_json";
    }
    if actions["search"]["ok"] != true {
        return "search_error";
    }
    if actions["search"]["count"].as_u64().unwrap_or(0) == 0 {
        if actions["category"]["count"].as_u64().unwrap_or(0) == 0 {
            return "empty_search";
        }
        if actions["detail"]["ok"] != true {
            return "detail_error";
        }
        return if actions["player"]["ok"] == true {
            "category_url_resolved"
        } else {
            "search_empty_category_ok"
        };
    }
    if actions["detail"]["ok"] != true {
        return "detail_error";
    }
    if actions["detail"]["lines"].as_u64().unwrap_or(0) == 0 || actions["player"]["skipped"] == true
    {
        return "empty_play_fields";
    }
    if actions["player"]["ok"] != true {
        return if actions["player"]["parseRequired"] == true {
            "parse_required"
        } else {
            "empty_player"
        };
    }
    if actions["home"]["ok"] != true {
        return "home_error";
    }
    "url_resolved"
}

fn report(matrix: &Matrix, results: &[Value]) -> Value {
    let mut summary = BTreeMap::<String, usize>::new();
    for record in results {
        *summary.entry(s(record, "category")).or_default() += 1;
    }
    let completed = results
        .iter()
        .filter(|record| record["status"] == "complete")
        .count();
    json!({
        "schema":"crayon-spider-matrix/2","runtime":"rust-native","generatedAtUnixMs":now(),
        "keyword":matrix.keyword,"casesSha256":matrix.input_sha256,
        "caseCount":matrix.rows.len(),"recordedCaseCount":results.len(),"completedCaseCount":completed,
        "executionComplete":completed==matrix.rows.len(),"timeoutSeconds":matrix.timeout,
        "decodeVerified":false,"summary":summary,"results":results,
        "scope":"All input rows, including disabled, duplicate and invalid rows; exact class names only; no JAR/DEX execution or generic remote parser. URL resolution is not media reachability, decoding or protocol parity."
    })
}

fn markdown_cell(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('|', r"\|")
        .replace(['\r', '\n'], " ")
}

fn status_cell(action: &Value) -> String {
    if action["skipped"] == true {
        return format!("跳过：{}", s(action, "reason"));
    }
    if action["ok"] != true {
        return format!("失败：{}", s(action, "error"));
    }
    if let Some(classes) = action["classes"].as_u64() {
        return format!("{classes} 类");
    }
    if let Some(count) = action["count"].as_u64() {
        return format!("{count} 条 / {} ms", action["ms"]);
    }
    if let Some(lines) = action["lines"].as_u64() {
        return format!("{lines} 线 / {} 集", action["episodes"]);
    }
    if action["urlResolved"] == true {
        return "已解析地址；未验证解码".to_owned();
    }
    "完成".to_owned()
}

fn markdown(report: &Value) -> String {
    let mut output = format!(
        "# Rust Spider 真实源矩阵\n\n- 生成时间：Unix 毫秒 {}\n- 关键词：{}\n- 原始分母：{}；已记录：{}；已完成：{}\n- 汇总：{}\n- 地址解析不代表媒体可达、解码出画或旧协议等价；decodeVerified=false。\n\n| # | key | 精确类名 | 结果 | 失败阶段 | home | category | search | detail | player |\n| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n",
        report["generatedAtUnixMs"],
        markdown_cell(&s(report, "keyword")),
        report["caseCount"],
        report["recordedCaseCount"],
        report["completedCaseCount"],
        markdown_cell(&report["summary"].to_string())
    );
    if let Some(records) = report["results"].as_array() {
        for record in records {
            let mut cells = vec![
                record["index"].to_string(),
                s(record, "key"),
                s(record, "className"),
                s(record, "category"),
                record["failureStages"].to_string(),
            ];
            cells.extend(ACTIONS.map(|name| status_cell(&record["actions"][name])));
            output.push_str(&format!(
                "| {} |\n",
                cells
                    .iter()
                    .map(|cell| markdown_cell(cell))
                    .collect::<Vec<_>>()
                    .join(" | ")
            ));
        }
    }
    output.push_str("\nunsupported_native 保留未迁移精确类；invalid_case 保留无效原行。category_url_resolved 表示搜索为空后的分类回退取得地址；parse_required 表示源要求额外解析且未执行通用解析。playerAttempts 保留最多三条线路各自的结果。报告不包含 ext、请求头或媒体 URL 原文。\n");
    output
}

fn write_report(out: &Path, matrix: &Matrix, results: &[Value]) -> Result<()> {
    std::fs::create_dir_all(out).context("无法创建报告目录")?;
    let value = report(matrix, results);
    std::fs::write(
        out.join("spider-matrix.json"),
        serde_json::to_vec_pretty(&value)?,
    )
    .context("写入 JSON 报告失败")?;
    std::fs::write(out.join("spider-matrix.md"), markdown(&value))
        .context("写入 Markdown 报告失败")?;
    Ok(())
}

fn options() -> Result<Options> {
    let mut options = Options {
        cases: Path::new(env!("CARGO_MANIFEST_DIR")).join("../spider-tests/cases.json"),
        out: std::env::current_dir()?.join("spider-reports"),
        keyword: None,
        timeout: None,
    };
    let mut args = std::env::args_os().skip(1);
    while let Some(name) = args.next() {
        let name = name.to_str().context("选项名必须为 UTF-8")?;
        ensure!(
            ["--cases", "--out", "--keyword", "--timeout"].contains(&name),
            "未知选项 {name}；{USAGE}"
        );
        let value = args
            .next()
            .with_context(|| format!("{name} 缺少参数；{USAGE}"))?;
        match name {
            "--cases" => options.cases = PathBuf::from(value),
            "--out" => options.out = PathBuf::from(value),
            "--keyword" => {
                options.keyword = Some(
                    value
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("关键词必须为 UTF-8"))?,
                )
            }
            "--timeout" => {
                options.timeout = Some(
                    value
                        .to_str()
                        .context("timeout 必须为数字")?
                        .parse()
                        .context("timeout 必须为数字")?,
                )
            }
            _ => unreachable!("checked option"),
        }
    }
    Ok(options)
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = options()?;
    let bytes = bounded_input(std::fs::File::open(&options.cases).context("无法读取 cases 文件")?)?;
    let matrix = parse_matrix(&bytes, &options)?;
    let mut results: Vec<_> = matrix
        .rows
        .iter()
        .enumerate()
        .map(|(index, row)| pending_record(row, index + 1))
        .collect();
    // Checkpoint every original row before the first request, then after each case.
    write_report(&options.out, &matrix, &results)?;
    for (index, row) in matrix.rows.iter().enumerate() {
        let worker = tokio::spawn(run_case(
            row.clone(),
            index + 1,
            matrix.jar.clone(),
            matrix.keyword.clone(),
            matrix.timeout,
        ));
        results[index] = match worker.await {
            Ok(record) => record,
            Err(error) => {
                let mut record = pending_record(row, index + 1);
                fail_record(
                    &mut record,
                    "case",
                    "harness_error",
                    &format!("Rust case task 失败：{error}"),
                );
                record
            }
        };
        write_report(&options.out, &matrix, &results)?;
        println!(
            "[{}/{}] {} -> {}",
            index + 1,
            matrix.rows.len(),
            error_text(&s(&results[index], "className")),
            s(&results[index], "category")
        );
    }
    let final_report = report(&matrix, &results);
    println!("[spider-matrix] {}", final_report["summary"]);
    ensure!(
        final_report["executionComplete"] == true,
        "矩阵没有完成所有原始 case"
    );
    if results.iter().any(|record| {
        record["category"] == "harness_error" || record["category"] == "cleanup_error"
    }) {
        bail!("矩阵执行器或清理失败；全部 case 记录见报告");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_options() -> Options {
        Options {
            cases: PathBuf::new(),
            out: PathBuf::new(),
            keyword: None,
            timeout: None,
        }
    }

    #[test]
    fn original_cases_keep_all_fifteen_rows_and_exact_legacy_spelling() {
        let matrix = parse_matrix(
            include_bytes!("../../spider-tests/cases.json"),
            &test_options(),
        )
        .unwrap();
        assert_eq!(matrix.rows.len(), 15);
        let records: Vec<_> = matrix
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| pending_record(row, index + 1))
            .collect();
        for (row, record) in matrix.rows.iter().zip(&records) {
            assert_eq!(row["key"], record["key"]);
            assert_eq!(row["className"], record["className"]);
        }
        let legacy = matrix
            .rows
            .iter()
            .find(|row| row["key"] == "jianpian")
            .unwrap();
        assert_eq!(legacy["className"], "com.github.catvod.spider.JianPian");
        let site = site_for(legacy, 8, &matrix.jar).unwrap();
        assert_eq!(site["spiderClass"], legacy["className"]);
        assert!(native_supported(&site));
        assert_eq!(
            crayon_core::spider::native_manifest(&site).unwrap()["id"],
            "jianpian-legacy"
        );
        let value = report(&matrix, &records);
        assert_eq!(value["caseCount"], 15);
        assert_eq!(value["recordedCaseCount"], 15);
        assert_eq!(value["completedCaseCount"], 0);
        assert_eq!(value["executionComplete"], false);
    }

    #[tokio::test]
    async fn unsupported_invalid_duplicate_and_disabled_cases_are_not_filtered() {
        let matrix = parse_matrix(br#"{"cases":[{"key":"same","className":"missing","enabled":false},{"key":"same","className":"missing"},null,{},42]}"#,&test_options()).unwrap();
        let mut results = Vec::new();
        for (index, row) in matrix.rows.iter().enumerate() {
            results.push(
                run_case(
                    row.clone(),
                    index + 1,
                    Value::Null,
                    matrix.keyword.clone(),
                    1.0,
                )
                .await,
            );
        }
        let value = report(&matrix, &results);
        assert_eq!(value["caseCount"], 5);
        assert_eq!(value["recordedCaseCount"], 5);
        assert_eq!(value["completedCaseCount"], 5);
        assert_eq!(value["summary"]["unsupported_native"], 2);
        assert_eq!(value["summary"]["invalid_case"], 3);
        assert_eq!(results[0]["enabledInInput"], false);
        for record in results {
            for name in ACTIONS {
                assert!(record["actions"][name].is_object());
            }
            assert_eq!(record["decodeVerified"], false);
            assert!(!record["failureStages"].as_array().unwrap().is_empty());
        }
    }

    #[test]
    fn checkpoint_preserves_every_pending_and_completed_row_on_disk() {
        let matrix = parse_matrix(
            br#"{"cases":[{"key":"one","className":"missing"},null]}"#,
            &test_options(),
        )
        .unwrap();
        let mut results: Vec<_> = matrix
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| pending_record(row, index + 1))
            .collect();
        let folder = tempfile::tempdir().unwrap();
        write_report(folder.path(), &matrix, &results).unwrap();
        let pending: Value = serde_json::from_slice(
            &std::fs::read(folder.path().join("spider-matrix.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(pending["results"].as_array().unwrap().len(), 2);
        assert_eq!(pending["completedCaseCount"], 0);
        fail_record(
            &mut results[0],
            "adapter",
            "unsupported_native",
            "not registered",
        );
        fail_record(&mut results[1], "input", "invalid_case", "not an object");
        write_report(folder.path(), &matrix, &results).unwrap();
        let complete: Value = serde_json::from_slice(
            &std::fs::read(folder.path().join("spider-matrix.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(complete["results"].as_array().unwrap().len(), 2);
        assert_eq!(complete["completedCaseCount"], 2);
        assert_eq!(complete["executionComplete"], true);
        assert_eq!(complete["casesSha256"], pending["casesSha256"]);
        let markdown = std::fs::read_to_string(folder.path().join("spider-matrix.md")).unwrap();
        assert!(markdown.contains("unsupported_native"));
        assert!(markdown.contains("invalid_case"));
        folder.close().unwrap();
    }

    #[test]
    fn episode_pairing_keeps_empty_line_positions_and_attempt_limit() {
        let (lines, episodes, candidates) = play_candidates(
            &json!({"vod_play_from":"a$$$$$$c$$$d$$$e","vod_play_url":"1$id-a$$$1$must-not-shift$$$1$id-c$$$1$id-d$$$1$id-e"}),
        );
        assert_eq!((lines, episodes), (4, 5));
        assert_eq!(
            candidates,
            vec![
                (0, "a".to_owned(), "id-a".to_owned()),
                (2, "c".to_owned(), "id-c".to_owned()),
                (3, "d".to_owned(), "id-d".to_owned())
            ]
        );
    }

    #[test]
    fn address_resolution_rejects_parse_callbacks_and_never_claims_decode() {
        for player in [
            json!({"parse":1,"url":"https://media.invalid/a.m3u8"}),
            json!({"jx":true,"url":"https://media.invalid/a.m3u8"}),
            json!({"parse":0,"nativeMedia":{},"url":"https://media.invalid/a.m3u8"}),
            json!({"parse":0,"url":"javascript:alert(1)"}),
            json!({"parse":0}),
        ] {
            assert!(resolved_player(&player).is_err(), "{player}");
        }
        assert!(
            resolved_player(&json!({"parse":0,"url":"https://media.invalid/a.m3u8?token=private"}))
                .is_ok()
        );
        let mut record = pending_record(&json!({"key":"a","className":"missing"}), 1);
        record["actions"] = json!({"home":{"ok":true},"search":{"ok":true,"count":1},"detail":{"ok":true,"lines":1},"player":{"ok":true,"urlResolved":true}});
        finish_record(&mut record);
        assert_eq!(record["category"], "url_resolved");
        assert_eq!(record["decodeVerified"], false);
    }

    #[test]
    fn redacts_error_urls_and_escapes_markdown_cells() {
        assert_eq!(
            error_text("failed https://private.invalid/?token=secret now"),
            "failed [redacted-url] now"
        );
        assert_eq!(markdown_cell("a|<b>\n"), r"a\|&lt;b&gt; ");
    }

    #[test]
    fn input_errors_and_invalid_timeout_fail_explicitly() {
        for input in [
            b"{}".as_slice(),
            br#"{"cases":[]}"#,
            br#"{"cases":"bad"}"#,
            br#"{"cases":[null],"timeout":0}"#,
            br#"{"cases":[null],"timeout":"bad"}"#,
            br#"{"cases":[null],"keyword":42}"#,
        ] {
            assert!(parse_matrix(input, &test_options()).is_err());
        }
        let bytes = vec![b' '; INPUT_LIMIT as usize + 1];
        assert!(bounded_input(bytes.as_slice()).is_err());
    }

    #[tokio::test]
    async fn meijutt_empty_first_category_still_requests_the_next_category() {
        use axum::{Router, http::Uri, response::Html, routing::get};
        use std::sync::Mutex;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new().fallback(get({
            let calls = calls.clone();
            move |uri: Uri| {
                calls.lock().unwrap().push(uri.to_string());
                async move {
                    Html(match uri.path() {
                        "/sousuo/index.asp" => "<div class='list3_cn_box'></div>",
                        "/1_1______.html" => r#"<div class="list3_cn_box"><div class="cn_box2"><a href="detail.html" title="fixture"><img src="cover.jpg"></a><ul class="list_20"><li>unused</li><li>updated</li></ul></div></div>"#,
                        "/detail.html" => r#"<div class="info-title"><h1>fixture</h1></div><div class="o_big_img_bg_b"><img src="cover.jpg"></div><div class="from-tabs"><span class="downcili-ico">fixture</span></div><div class="down_list"><ul><li><a href="https://media.invalid/episode.mp4">episode1</a></li></ul></div>"#,
                        _ => panic!("unexpected MeijuTT fixture path: {}", uri.path()),
                    })
                }
            }
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let row = json!({"key":"meijutt-fallback","className":"com.github.catvod.spider.MeijuTT","ext":base,"jar":"must-not-download.jar"});
        let record = run_case(row, 1, Value::Null, "fixture".to_owned(), 2.0).await;
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());

        assert_eq!(
            *calls.lock().unwrap(),
            [
                "/sousuo/index.asp?page=1&searchword=fixture&searchtype=-1",
                "/1_1______.html",
                "/detail.html",
            ]
        );
        assert_eq!(record["actions"]["home"]["classes"], 7);
        assert_eq!(record["actions"]["search"]["count"], 0);
        assert_eq!(record["actions"]["category"]["ok"], true);
        assert_eq!(record["actions"]["category"]["count"], 1);
        assert_eq!(record["actions"]["detail"]["ok"], true);
        assert_eq!(record["playerAttempts"].as_array().unwrap().len(), 1);
        assert_eq!(record["decodeVerified"], false);
    }

    #[tokio::test]
    async fn category_fallback_preserves_order_and_same_item_id_alias() {
        use axum::{Router, http::Uri, response::Html, routing::get};
        use std::sync::Mutex;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new().fallback(get({
            let calls = calls.clone();
            move |uri: Uri| {
                calls.lock().unwrap().push(uri.to_string());
                async { Html("<div class='list3_cn_box'></div>") }
            }
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let spider = Spider::new(
            Arc::new(Store::open(folder.path()).unwrap()),
            Net::new().unwrap(),
        );
        let row = json!({"key":"category-alias","className":"com.github.catvod.spider.MeijuTT","ext":base,"jar":"must-not-download.jar"});
        let site = site_for(&row, 1, &Value::Null).unwrap();
        for home in [
            json!({"class":[{"type_id":""},{"type_id":"","id":"2"},{"type_id":"1"}]}),
            json!({"class":[{"type_id":"3","id":"2"},{"type_id":"1"}]}),
        ] {
            let mut record = pending_record(&row, 1);
            let picked = category_fallback(&spider, &site, Some(&home), 2.0, &mut record).await;
            assert!(picked.is_none());
            assert_eq!(record["actions"]["category"]["ok"], true);
            assert_eq!(record["actions"]["category"]["count"], 0);
            assert_eq!(record["decodeVerified"], false);
        }
        spider.stop().await.unwrap();
        drop(spider);
        folder.close().unwrap();
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
        assert_eq!(
            *calls.lock().unwrap(),
            ["/1_2______.html", "/1_3______.html"]
        );
    }

    #[tokio::test]
    async fn category_fallback_with_only_empty_ids_is_honestly_skipped() {
        let folder = tempfile::tempdir().unwrap();
        let spider = Spider::new(
            Arc::new(Store::open(folder.path()).unwrap()),
            Net::new().unwrap(),
        );
        let home = json!({"class":[{"type_id":"","type_name":"all"},{"type_id":"","id":""}]});
        let mut record = pending_record(&json!({"key":"empty-categories"}), 1);
        let picked = category_fallback(&spider, &Value::Null, Some(&home), 2.0, &mut record).await;
        assert!(picked.is_none());
        assert_eq!(
            record["actions"]["category"],
            skipped("首页没有分类 ID，无法分类回退")
        );
        assert_eq!(record["decodeVerified"], false);
        spider.stop().await.unwrap();
        drop(spider);
        folder.close().unwrap();
    }

    #[tokio::test]
    async fn local_native_category_fallback_records_parse_failure_and_every_attempt() {
        use axum::{Router, extract::Query, http::Uri, routing::get};
        use std::collections::HashMap;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let app=Router::new().fallback(get(|uri:Uri,Query(_):Query<HashMap<String,String>>|async move {
            axum::Json(match uri.path() {
                "/index"=>json!({"data":{"longData":{"rows":[]}}}),
                "/v1/filter/list"=>json!({"data":{"total":1,"movies":[{"id":"movie","title":"fixture"}]}}),
                "/v1/detail"=>json!({"data":{"ent_id":"movie","title":"fixture","playlink_sites":["a","b"],"playlinksdetail":{"a":{"default_url":"https://media.invalid/a?token=secret"},"b":{"default_url":"https://media.invalid/b?token=secret"}}}}),
                _=>panic!("unexpected local path: {}",uri.path()),
            })
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let row = json!({"key":"fixture","className":"com.github.catvod.spider.SP360","enabled":false,"native":{"baseUrl":base,"searchBaseUrl":base},"jar":"must-not-download.jar"});
        let record = run_case(row, 1, Value::Null, "fixture".to_owned(), 2.0).await;
        server.abort();
        let stopped = server.await.unwrap_err();
        assert!(stopped.is_cancelled());
        assert_eq!(record["actions"]["search"]["count"], 0);
        assert_eq!(record["actions"]["category"]["count"], 1);
        assert_eq!(record["actions"]["detail"]["lines"], 2);
        assert_eq!(record["playerAttempts"].as_array().unwrap().len(), 2);
        assert_eq!(record["actions"]["player"]["parseRequired"], true);
        assert_eq!(record["failureStages"], json!(["player"]));
        assert_eq!(record["category"], "search_empty_category_ok");
        assert!(!record.to_string().contains("token=secret"));
        assert_eq!(record["decodeVerified"], false);
    }
}
