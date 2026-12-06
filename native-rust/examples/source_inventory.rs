use anyhow::{Context, Result, bail};
use crayon_core::{
    config::normalize_site,
    model::{flag, s},
    spider::native_supported,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
};

fn read_json(mut reader: impl Read, limit: u64) -> Result<Value> {
    let mut bytes = Vec::new();
    reader.by_ref().take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        bail!("订阅快照超过读取限制");
    }
    Ok(serde_json::from_slice(&bytes)?)
}

#[derive(Default)]
struct ClassInventory {
    rows: usize,
    explicitly_disabled: usize,
    native: bool,
    ext: BTreeMap<String, Value>,
    jar_references: BTreeSet<String>,
    native_options: BTreeSet<String>,
}

fn fingerprint(value: &Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}

fn value_shape(value: &Value, depth: usize) -> Value {
    let kind = match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    let mut shape = json!({"type":kind});
    if depth >= 8 {
        shape["truncated"] = json!(true);
        return shape;
    }
    match value {
        Value::String(text) => {
            shape["bytes"] = json!(text.len());
            if let Ok(parsed @ (Value::Object(_) | Value::Array(_))) = serde_json::from_str(text) {
                shape["json"] = value_shape(&parsed, depth + 1);
            }
        }
        Value::Object(fields) => {
            let fields_shape: serde_json::Map<String, Value> = fields
                .iter()
                .take(64)
                .map(|(key, value)| {
                    let key = if key.len() <= 80
                        && key
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                    {
                        key.clone()
                    } else {
                        format!("field-sha256-{}", fingerprint(&json!(key)))
                    };
                    (key, value_shape(value, depth + 1))
                })
                .collect();
            shape["fields"] = json!(fields_shape);
            shape["fieldCount"] = json!(fields.len());
            if fields.len() > 64 {
                shape["truncated"] = json!(true);
            }
        }
        Value::Array(items) => {
            shape["length"] = json!(items.len());
            shape["items"] = json!(
                items
                    .iter()
                    .take(16)
                    .map(|item| value_shape(item, depth + 1))
                    .collect::<Vec<_>>()
            );
            if items.len() > 16 {
                shape["truncated"] = json!(true);
            }
        }
        _ => {}
    }
    shape
}

fn inventory(input: &Value) -> Result<Value> {
    let sources = if let Some(sources) = input.as_array() {
        sources.clone()
    } else if input.is_object() && input["sites"].is_array() {
        vec![json!({"raw":input})]
    } else {
        bail!("需要 sources.json 数组或含 sites 数组的配置快照");
    };
    let mut classes: BTreeMap<String, ClassInventory> = BTreeMap::new();
    let mut site_types: BTreeMap<String, usize> = BTreeMap::new();
    let (
        mut missing,
        mut disabled_sources,
        mut raw_rows,
        mut normalized_rows,
        mut native_rows,
        mut unsupported_rows,
    ) = (0, 0, 0, 0, 0, 0);
    for source in &sources {
        if !source.is_object() {
            bail!("sources.json 含非对象条目");
        }
        disabled_sources += usize::from(!flag(&source["enabled"], true));
        if source["raw"].is_null() {
            missing += 1;
            continue;
        }
        let rows = source["raw"]["sites"]
            .as_array()
            .context("已缓存配置缺少 sites 数组；未将其视作空源")?;
        raw_rows += rows.len();
        for row in rows {
            let Some(site) = normalize_site(
                row,
                "inventory",
                "",
                &s(source, "url"),
                &s(&source["raw"], "spider"),
                &json!({"header":{}}),
            ) else {
                continue;
            };
            normalized_rows += 1;
            unsupported_rows += usize::from(!site["unsupported"].is_null());
            *site_types.entry(site["type"].to_string()).or_default() += 1;
            let class = s(&site, "spiderClass");
            if class.is_empty() {
                continue;
            }
            let native = native_supported(&site);
            native_rows += usize::from(native);
            let class = if class.len() <= 240
                && class
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._$".contains(&b))
            {
                class
            } else {
                format!("invalid-class-{}", fingerprint(&json!(class)))
            };
            let stats = classes.entry(class).or_default();
            stats.rows += 1;
            stats.native = native;
            stats.explicitly_disabled += usize::from(row["enabled"] == false);
            stats
                .ext
                .insert(fingerprint(&site["ext"]), value_shape(&site["ext"], 0));
            stats.jar_references.insert(fingerprint(&site["jar"]));
            stats.native_options.insert(fingerprint(&site["native"]));
        }
    }
    let spider_rows: usize = classes.values().map(|stats| stats.rows).sum();
    let unregistered_spider_rows: usize = classes
        .values()
        .filter(|stats| !stats.native)
        .map(|stats| stats.rows)
        .sum();
    let classes: Vec<Value> = classes
        .into_iter()
        .map(|(class, stats)| {
            let ext_profiles: Vec<_> = stats.ext.iter().map(|(sha256, shape)| json!({"sha256":sha256,"shape":shape})).collect();
            json!({
                "class":class,"rows":stats.rows,"rustAdapterRegistered":stats.native,
                "explicitlyDisabledRows":stats.explicitly_disabled,"extVariants":stats.ext.len(),
                "extSha256":stats.ext.keys().collect::<Vec<_>>(),"extProfiles":ext_profiles,
                "jarReferenceVariants":stats.jar_references.len(),"jarReferenceSha256":stats.jar_references,
                "nativeOptionsVariants":stats.native_options.len()
            })
        })
        .collect();
    Ok(json!({
        "sourceEntries":sources.len(),"disabledSourceEntries":disabled_sources,
        "sourcesWithoutCachedConfig":missing,"rawSiteRows":raw_rows,"normalizedSiteRows":normalized_rows,
        "rowsDroppedDuringNormalization":raw_rows-normalized_rows,"unsupportedSiteRows":unsupported_rows,
        "nativeSpiderRows":native_rows,"spiderSiteRows":spider_rows,"unregisteredSpiderRows":unregistered_spider_rows,
        "normalizedTypes":site_types,"spiderClasses":classes,
        "scope":"cached snapshot only; all rows including disabled and duplicates; registered adapter does not prove protocol parity or playback",
        "fingerprints":"SHA-256 of normalized JSON values; jar reference variants are not JAR content hashes"
    }))
}

fn main() -> Result<()> {
    let mut reports = Vec::new();
    for path in std::env::args_os().skip(1) {
        let input = read_json(std::fs::File::open(path)?, 64 * 1024 * 1024)?;
        reports.push(inventory(&input)?);
    }
    if reports.is_empty() {
        bail!(
            "用法：cargo run --no-default-features --example source_inventory -- <sources.json 或配置快照>..."
        );
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({"snapshots":reports}))?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_disabled_and_unmigrated_classes_without_exposing_source_secrets() {
        let report = inventory(&json!([
            {"url":"https://private.invalid/config?token=secret","enabled":true,"raw":{"spider":"https://private.invalid/spider.jar","sites":[
                {"key":"a","api":"csp_SP360","ext":"private-ext-a"},
                {"key":"b","api":"csp_SP360","ext":"private-ext-b","enabled":false},
                {"key":"c","api":"csp_JianPian"},
                {"key":"d","api":"csp_Jianpian"},
                {"key":"unregistered","api":"csp_InventoryUnregisteredFixture"}]}},
            {"enabled":false}
        ])).unwrap();
        assert_eq!(report["sourceEntries"], 2);
        assert_eq!(report["disabledSourceEntries"], 1);
        assert_eq!(report["sourcesWithoutCachedConfig"], 1);
        assert_eq!(report["rawSiteRows"], 5);
        assert_eq!(report["normalizedSiteRows"], 5);
        assert_eq!(report["rowsDroppedDuringNormalization"], 0);
        assert_eq!(report["nativeSpiderRows"], 4);
        assert_eq!(report["unsupportedSiteRows"], 0);
        assert_eq!(report["spiderSiteRows"], 5);
        assert_eq!(report["unregisteredSpiderRows"], 1);
        assert_eq!(report["spiderClasses"].as_array().unwrap().len(), 4);
        let classes = report["spiderClasses"].as_array().unwrap();
        for (name, registered) in [
            ("Jianpian", true),
            ("JianPian", true),
            ("InventoryUnregisteredFixture", false),
        ] {
            let class = format!("com.github.catvod.spider.{name}");
            let row = classes.iter().find(|row| row["class"] == class).unwrap();
            assert_eq!(row["rows"], 1);
            assert_eq!(row["rustAdapterRegistered"], registered);
        }
        let sp360 = classes
            .iter()
            .find(|row| row["class"] == "com.github.catvod.spider.SP360")
            .unwrap();
        assert_eq!(sp360["rows"], 2);
        assert_eq!(sp360["rustAdapterRegistered"], true);
        assert_eq!(sp360["extVariants"], 2);
        assert_eq!(sp360["explicitlyDisabledRows"], 1);
        let text = report.to_string();
        assert!(!text.contains("private"));
        assert!(!text.contains("secret"));
    }

    #[test]
    fn accounts_for_duplicate_and_invalid_rows_instead_of_shrinking_the_denominator() {
        let report = inventory(&json!({"sites":[
            {"key":"same","api":"csp_Ddys"},
            {"key":"same","api":"csp_Ddys"},
            null,{},
            {"key":"js","api":"https://private.invalid/script.js?token=secret"}]}))
        .unwrap();
        assert_eq!(report["rawSiteRows"], 5);
        assert_eq!(report["normalizedSiteRows"], 3);
        assert_eq!(report["rowsDroppedDuringNormalization"], 2);
        assert_eq!(report["unsupportedSiteRows"], 1);
        assert_eq!(report["nativeSpiderRows"], 2);
        assert!(!report.to_string().contains("private"));
    }

    #[test]
    fn invalid_shapes_and_oversize_data_fail_explicitly() {
        assert!(inventory(&json!(42)).is_err());
        assert!(inventory(&json!({"sites":"wrong"})).is_err());
        assert!(inventory(&json!([42])).is_err());
        assert!(read_json(&b"{} "[..], 2).is_err());
        assert_eq!(read_json(&b"{}"[..], 2).unwrap(), json!({}));
    }

    #[test]
    fn reports_ext_field_types_and_lengths_without_values() {
        let report = inventory(&json!({"spider":"https://private.invalid/runtime.jar","sites":[
            {"key":"a","api":"csp_AppGet","ext":"{\"url\":\"https://private.invalid/api\",\"key\":\"secret\",\"api\":2,\"enabled\":true}"},
            {"key":"b","api":"csp_AppGet","ext":{"url":"secret","nested":{"token":"private"}}}
        ]})).unwrap();
        let class = &report["spiderClasses"][0];
        let profiles = class["extProfiles"].as_array().unwrap();
        assert_eq!(profiles.len(), 2);
        assert_eq!(class["jarReferenceSha256"].as_array().unwrap().len(), 1);
        let encoded = profiles
            .iter()
            .find(|p| p["shape"]["json"]["fields"]["api"]["type"] == "number")
            .unwrap();
        assert_eq!(encoded["shape"]["type"], "string");
        assert_eq!(
            encoded["shape"]["json"]["fields"]["key"],
            json!({"type":"string","bytes":6})
        );
        assert_eq!(encoded["shape"]["json"]["fields"]["api"]["type"], "number");
        assert!(!report.to_string().contains("private"));
        assert!(!report.to_string().contains("secret"));
    }
}
