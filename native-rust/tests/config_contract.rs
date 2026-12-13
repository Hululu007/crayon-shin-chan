use axum::{Router, routing::get};
use base64::Engine;
use crayon_core::{
    config::{
        image_tail, load_payload, normalize_site, normalize_url, parse_config, parse_json_text,
    },
    http::Net,
    sources::Sources,
    storage::Store,
};
use serde_json::json;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

// Independently generated with .NET Aes, CBC/PKCS7, UTF-8 on 2026-12-04.
// The original FongMi decoder lowercases the embedded key before zero padding.
// https://github.com/FongMi/TV/blob/e296b5905ddb2ba34914f55c205b8cfb92279bc6/catvod/src/main/java/com/github/catvod/utils/Decoder.java
// key = mixed00000000000; IV = 1700000000000000 (ASCII).
const HEX_TAG_VECTOR: &str = concat!(
    "24234D695865442324",
    "E9EBFAB61EB099B1DACC7A12C2D4C053D2E82AE6D1609EE51B58D8A5602711FB",
    "175D77F0F486A48CB0C6B5AD93CF4340E8E9F49A3987515211C89D4878197359",
    "6B4F60F299BA2576CB7B8671FB885EFA13B71D04141706193570F330EEDE8DD25",
    "2B8C1871FF1D63052953610CA83AE7F2854E4C2DD90DC2DCA4B657497A9122EE",
    "99CFEFE082D55DD40DD30A5DD2397DA",
    "31373030303030303030303030",
);

#[test]
fn exact_legacy_tuxiaobei_alias_preserves_rows_state_and_raw_without_running_scripts() {
    for rule in [
        "./rules/兔小贝.js",
        "./rules/%e5%85%94%e5%b0%8f%e8%b4%9d.js",
    ] {
        let raw = json!({"header":{"Cookie":"private-default"},"sites":[{
            "key":"legacy-rabbit","name":"兔小贝","type":3,
            "api":"./lib/drpy2.min.js","ext":rule,
            "enabled":false,"searchable":false,"quickSearch":true,
            "header":{"Authorization":"private-site","X-Private":"private"}
        }]});
        let parsed = parse_config(
            &raw,
            "s",
            "source",
            "https://source.invalid/config.json",
            20.0,
        );
        assert_eq!(parsed["raw"], raw);
        let rows = parsed["sites"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        let site = &rows[0];
        assert_eq!(site["key"], "legacy-rabbit");
        assert_eq!(site["api"], "https://www.tuxiaobei.com/");
        assert_eq!(site["type"], 3);
        assert_eq!(site["enabled"], false);
        assert_eq!(site["searchable"], false);
        assert_eq!(site["quickSearch"], true);
        assert_eq!(site["header"], json!({}));
        assert_eq!(site["ext"], "");
        assert_eq!(site["jar"], "");
        assert!(site["unsupported"].is_null());
        assert!(crayon_core::websites::supported(site));
    }
}

#[test]
fn similar_script_rows_do_not_gain_a_native_tuxiaobei_alias() {
    for (kind, api, rule) in [
        (4, "./drpy2.min.js", "./兔小贝.js"),
        (3, "./drpy2.js", "./兔小贝.js"),
        (3, "./drpy2.min.js", "./兔小贝副本.js"),
        (3, "./drpy2.min.js", "./兔小贝.JS"),
        (
            3,
            "./drpy2.min.js",
            "./%25E5%2585%2594%25E5%25B0%258F%25E8%25B4%259D.js",
        ),
        (3, "./drpy2.min.js?x=1", "./兔小贝.js"),
        (3, "./drpy2.min.js", "./兔小贝.js?x=1"),
        (3, "./drpy2.min.js#x", "./兔小贝.js"),
        (3, "./drpy2.min.js", "./兔小贝.js#x"),
        (3, "./drpy2.min.js", "https://other.invalid/兔小贝.js"),
        (
            3,
            "https://user:password@source.invalid/drpy2.min.js",
            "./兔小贝.js",
        ),
        (
            3,
            "./drpy2.min.js",
            "https://user:password@source.invalid/兔小贝.js",
        ),
    ] {
        let raw = json!({"sites":[{"key":"keep","type":kind,"api":api,"ext":rule}]});
        let parsed = parse_config(
            &raw,
            "s",
            "source",
            "https://source.invalid/config.json",
            20.0,
        );
        assert_eq!(parsed["raw"], raw);
        let rows = parsed["sites"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_ne!(rows[0]["api"], "https://www.tuxiaobei.com/");
        assert!(rows[0]["unsupported"].is_string(), "{api}, {rule}");
        assert!(!crayon_core::websites::supported(&rows[0]));
    }
}

#[test]
fn unported_spiders_preserve_rows_enabled_state_and_searchability() {
    let raw = json!({"sites":[
        {"key":"pending","api":"csp_UnportedFixture","searchable":true},
        {"key":"pending-disabled","api":"csp_UnportedFixture","enabled":false},
        {"key":"jar","api":"csp_AnotherUnportedFixture","jar":"https://source.invalid/old.jar"}
    ]});
    let parsed = parse_config(
        &raw,
        "s",
        "source",
        "https://source.invalid/config.json",
        20.0,
    );
    let rows = parsed["sites"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(parsed["raw"], raw);
    assert_eq!(rows[0]["enabled"], true);
    assert_eq!(rows[0]["searchable"], true);
    assert!(rows[0]["unsupported"].is_null());
    assert_eq!(rows[1]["enabled"], false);
    assert_eq!(rows[2]["enabled"], true);
    assert_eq!(rows[2]["jar"], "https://source.invalid/old.jar");
}

#[test]
fn bounded_json5_rejects_the_first_excess_container_and_input_byte() {
    let nested = format!("{}0{}", "[".repeat(65), "]".repeat(65));
    let error = parse_json_text(&nested).unwrap_err();
    assert!(format!("{error:#}").contains("嵌套"));
    let oversized = format!("{}{{}}", " ".repeat(8 * 1024 * 1024 - 1));
    let error = parse_json_text(&oversized).unwrap_err();
    assert!(format!("{error:#}").contains("字节"));
}

#[test]
fn bounded_json5_keeps_exact_limits_and_ignores_brackets_in_lexical_text() {
    let nested = format!("{}0{}", "[".repeat(64), "]".repeat(64));
    assert!(parse_json_text(&nested).is_ok());
    let body = "{name:'中文'}";
    let exact = format!("{}{body}", " ".repeat(8 * 1024 * 1024 - body.len()));
    assert_eq!(parse_json_text(&exact).unwrap(), json!({"name":"中文"}));
    assert!(parse_json_text(&(exact + " ")).is_err());
    let input = concat!(
        "/* leading braces [ { ] } */\n",
        "var config = {",
        "one: 'literal [ { } ] and \\\' quote',",
        "two: \"literal ] } and \\\" quote\",",
        "three: 'escaped backslash \\\\ [ ]',",
        "four: 'line continuation \\\n[{}]',",
        "/* block comment \\\" ' [ { */",
        "// line comment [ { \\\n",
        "sites: [],}",
        "; // trailing } ]\n",
    );
    let raw = parse_json_text(input).unwrap();
    assert_eq!(raw["sites"], json!([]));
    assert!(raw["one"].as_str().unwrap().contains("' quote"));
    assert!(raw["two"].as_str().unwrap().contains("\" quote"));
}

#[test]
fn bounded_json5_handles_unicode_comment_terminators_and_rejects_extra_roots() {
    for terminator in ["\n", "\r", "\r\n", "\u{2028}", "\u{2029}"] {
        let input = format!("{{// [{{{terminator}nested:[{{ok:true}}]}}");
        assert_eq!(parse_json_text(&input).unwrap()["nested"][0]["ok"], true);
    }
    for input in ["{} []", "[{}] {}", "{value: [}", "{value: 'unterminated [}"] {
        assert!(parse_json_text(input).is_err(), "accepted {input}");
    }
}

#[test]
fn bounded_json5_stops_before_deserializing_extreme_depth_and_counts_mixed_containers() {
    let extreme = format!("{}0{}", "[".repeat(100_000), "]".repeat(100_000));
    assert!(
        parse_json_text(&extreme)
            .unwrap_err()
            .to_string()
            .contains("嵌套")
    );
    let mut mixed = "0".to_owned();
    for level in 0..64 {
        mixed = if level % 2 == 0 {
            format!("[{mixed}]")
        } else {
            format!("{{value:{mixed}}}")
        };
    }
    assert!(parse_json_text(&mixed).is_ok());
    assert!(parse_json_text(&format!("[{mixed}]")).is_err());
    let literal = "[{}]".repeat(1024);
    assert_eq!(
        parse_json_text(&format!("{{text:'{literal}', /* {literal} */items:[]}}")).unwrap()["text"],
        literal
    );
}

#[tokio::test]
async fn bounded_config_limits_apply_before_trimming_and_to_raw_source_files() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("oversized.json");
    let oversized = format!("{}{{}}", " ".repeat(8 * 1024 * 1024 - 1));
    std::fs::write(&path, oversized).unwrap();
    let error = load_payload(
        &Net::new().unwrap(),
        path.to_str().unwrap(),
        1.0,
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(format!("{error:#}").contains("字节"));
    std::fs::File::create(&path)
        .unwrap()
        .set_len(32 * 1024 * 1024 + 1)
        .unwrap();
    let error = load_payload(
        &Net::new().unwrap(),
        path.to_str().unwrap(),
        1.0,
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(format!("{error:#}").contains("字节"));
}

#[tokio::test]
async fn embedded_key_cipher_decodes_locally_and_preserves_json5_relative_resources() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("encrypted.json");
    let wrapped = format!(
        "\u{feff} \n{}\n{} \n",
        &HEX_TAG_VECTOR[..80],
        &HEX_TAG_VECTOR[80..]
    );
    std::fs::write(&path, wrapped).unwrap();
    let raw = load_payload(
        &Net::new().unwrap(),
        path.to_str().unwrap(),
        1.0,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(raw["name"], "离线配置");
    let parsed = parse_config(
        &raw,
        "s",
        "source",
        "https://host.invalid/sub/index.json",
        20.0,
    );
    assert_eq!(parsed["sites"][0]["api"], "https://host.invalid/api.php");
    assert_eq!(
        parsed["sites"][0]["ext"],
        "https://host.invalid/sub/rule.json"
    );
    assert_eq!(
        parsed["lives"][0]["url"],
        "https://host.invalid/sub/live.txt"
    );
}

#[tokio::test]
async fn malformed_cipher_has_a_local_format_error() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("encrypted.json");
    for body in ["2423abcd", "24236d6978656423240011", "2423gg"] {
        std::fs::write(&path, body).unwrap();
        let error = load_payload(
            &Net::new().unwrap(),
            path.to_str().unwrap(),
            1.0,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("2423"), "{error:#}");
    }
}

#[tokio::test]
async fn http_cipher_uses_one_get_and_never_posts_to_a_decryption_service() {
    let posts = Arc::new(AtomicUsize::new(0));
    let server = Server::new(
        Router::new()
            .route(
                "/source",
                get(|headers: axum::http::HeaderMap| async move {
                    assert_eq!(headers["user-agent"], "okhttp/3.12.0");
                    HEX_TAG_VECTOR.to_ascii_lowercase()
                }),
            )
            .fallback({
                let posts = posts.clone();
                move |method: axum::http::Method| {
                    let posts = posts.clone();
                    async move {
                        if method == axum::http::Method::POST {
                            posts.fetch_add(1, Ordering::SeqCst);
                        }
                        (
                            axum::http::StatusCode::BAD_GATEWAY,
                            "unexpected outbound request",
                        )
                    }
                }
            }),
    )
    .await;
    // All HTTP, including a mistaken remote decryption POST, stays in this fixture.
    let client = reqwest::Client::builder()
        .no_proxy()
        .proxy(reqwest::Proxy::all(&server.address).unwrap())
        .build()
        .unwrap();
    let mut net = Net::new().unwrap();
    net.client = client;
    let raw = load_payload(
        &net,
        &format!("{}/source", server.address),
        1.0,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(raw["name"], "离线配置");
    assert_eq!(posts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn local_image_tail_can_contain_the_same_embedded_key_cipher() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("config.png");
    let mut bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x00IEND\xaeB`\x82".to_vec();
    bytes.extend(
        base64::engine::general_purpose::STANDARD
            .encode(HEX_TAG_VECTOR)
            .as_bytes(),
    );
    std::fs::write(&path, bytes).unwrap();
    let raw = load_payload(
        &Net::new().unwrap(),
        path.to_str().unwrap(),
        1.0,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(raw["name"], "离线配置");
}

#[test]
fn exact_native_spider_classes_work_without_a_jar_and_preserve_endpoint_options() {
    let native = json!({"baseUrl":"http://127.0.0.1:12345/api/","searchBaseUrl":"https://search.invalid/","filterUrl":"https://filters.invalid/filters.json?v=1"});
    let parsed = parse_config(
        &json!({"sites":[
            {"key":"native","api":"csp_SP360","native":native},
            {"key":"disabled","api":"csp_SP360","enabled":false},
            {"key":"unknown","api":"csp_SP360Extra"},
            {"key":"full","api":"com.github.catvod.spider.SP360","type":0}
        ]}),
        "s",
        "source",
        "",
        20.0,
    );
    assert_eq!(parsed["sites"][0]["enabled"], true);
    assert!(parsed["sites"][0]["unsupported"].is_null());
    assert_eq!(parsed["sites"][0]["native"], native);
    assert_eq!(parsed["sites"][1]["enabled"], false);
    assert_eq!(parsed["sites"][2]["enabled"], true);
    assert!(parsed["sites"][2]["unsupported"].is_null());
    assert!(!crayon_core::spider::native_supported(&parsed["sites"][2]));
    assert_eq!(parsed["sites"][3]["enabled"], true);
    assert!(parsed["sites"][3]["unsupported"].is_null());
}

#[test]
fn native_cloud_endpoint_options_survive_normalization_without_bypassing_url_validation() {
    for key in [
        "authBaseUrl",
        "openBaseUrl",
        "userBaseUrl",
        "aliBaseUrl",
        "aliAuthBaseUrl",
        "aliOpenBaseUrl",
        "aliUserBaseUrl",
        "quarkBaseUrl",
        "ucBaseUrl",
        "baiduBaseUrl",
        "baiduPcsBaseUrl",
        "guangyaBaseUrl",
        "guangyaAuthBaseUrl",
        "pan123BaseUrl",
        "pan123WebBaseUrl",
        "overseasBaseUrl",
        "huyaBaseUrl",
        "huyaProfileBaseUrl",
        "huyaCategoryBaseUrl",
        "douyuBaseUrl",
        "douyuMobileBaseUrl",
        "biliBaseUrl",
        "playBaseUrl",
        "fallbackBaseUrl",
        "aitingBaseUrl",
        "discoveryBaseUrl",
        "discoveryUrl",
        "p2sBaseUrl",
    ] {
        for (endpoint, valid) in [
            ("http://127.0.0.1:12345/fixture/", true),
            ("https://service.invalid/api/", true),
            ("https://user:secret@service.invalid/", false),
            ("https://service.invalid/?token=secret", false),
            ("https://service.invalid/#fragment", false),
            ("file:///C:/private", false),
        ] {
            let native = json!({key:endpoint});
            let site = normalize_site(
                &json!({"key":"cloud","api":"csp_Ali","native":native}),
                "s",
                "source",
                "",
                "",
                &json!({}),
            )
            .unwrap();
            if valid {
                assert_eq!(site["native"], native);
                assert!(site["unsupported"].is_null());
            } else {
                assert!(site["native"].is_null());
                assert!(
                    site["unsupported"]
                        .as_str()
                        .is_some_and(|reason| reason.contains("native"))
                );
            }
        }
    }
}

#[test]
fn jianpian_p2s_endpoint_survives_subscription_normalization() {
    let native = json!({"p2sBaseUrl":"http://127.0.0.1:12345/p2s/"});
    let parsed = parse_config(
        &json!({"sites":[{"key":"jianpian","api":"csp_Jianpian","native":native}]}),
        "s",
        "source",
        "",
        20.0,
    );
    let site = &parsed["sites"][0];
    assert_eq!(site["native"], native);
    assert!(site["unsupported"].is_null(), "{site}");
    assert!(crayon_core::spider::native_supported(site));
}

#[test]
fn native_endpoint_options_reject_scripts_unknown_fields_and_credentialed_urls() {
    for native in [
        json!({"script":"fetch('https://bad.invalid')"}),
        json!({"baseUrl":"https://user:password@host.invalid/"}),
        json!({"baseUrl":"https://host.invalid/?key=secret"}),
        json!({"baseUrl":"file:///C:/local"}),
        json!({"searchBaseUrl":12}),
        json!({"filterUrl":"https://host.invalid/filters#fragment"}),
    ] {
        let site = normalize_site(
            &json!({"key":"native","api":"csp_SP360","native":native}),
            "s",
            "source",
            "",
            "",
            &json!({}),
        )
        .unwrap();
        assert!(
            site["unsupported"]
                .as_str()
                .is_some_and(|reason| reason.contains("native"))
        );
        assert!(site["native"].is_null());
    }
}

#[test]
fn manual_sources_preserve_case_sensitive_native_class_names_when_added_and_edited() {
    let folder = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(folder.path()).unwrap());
    let sources = Sources::new(store).unwrap();
    let config = sources.add_local(&json!({"api":"  csp_Config  "})).unwrap();
    assert_eq!(config["api"], "csp_Config");
    assert_eq!(config["spiderClass"], "com.github.catvod.spider.Config");
    assert!(crayon_core::spider::native_supported(&config));
    assert!(sources.add_local(&json!({"api":"csp_Config"})).is_err());
    let updated = sources
        .update_local(
            config["key"].as_str().unwrap(),
            &json!({"api":" com.github.catvod.spider.MiSou "}),
        )
        .unwrap();
    assert_eq!(updated["api"], "com.github.catvod.spider.MiSou");
    assert_eq!(updated["spiderClass"], "com.github.catvod.spider.MiSou");
    assert!(crayon_core::spider::native_supported(&updated));
    let lower = sources.add_local(&json!({"api":"csp_config"})).unwrap();
    assert!(!crayon_core::spider::native_supported(&lower));
    assert_eq!(sources.sites().unwrap().len(), 2);
}

#[test]
fn editing_manual_source_recomputes_derived_support_and_preserves_creation_time() {
    let folder = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(folder.path()).unwrap());
    let sources = Sources::new(store).unwrap();
    let old = sources
        .add_local(&json!({"name":"旧接口","api":"https://a.invalid/spider.py","type":0}))
        .unwrap();
    assert!(old["unsupported"].is_string());
    let next = sources
        .update_local(
            old["key"].as_str().unwrap(),
            &json!({"api":"https://a.invalid/api.php","type":3,"name":"新接口"}),
        )
        .unwrap();
    assert!(next["unsupported"].is_null());
    assert!(next["spiderClass"].is_null());
    assert_eq!(next["searchable"], true);
    assert_eq!(next["createdAt"], old["createdAt"]);
    let renamed = sources
        .update_local(next["key"].as_str().unwrap(), &json!({"name":"改名"}))
        .unwrap();
    assert_eq!(renamed["key"], next["key"]);
}

struct Server {
    address: String,
    task: tokio::task::JoinHandle<()>,
}
impl Server {
    async fn new(router: Router) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self { address, task }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[test]
fn tvbox_types_spider_defaults_and_relative_resources_match_contract() {
    let raw = json!({"spider":"./spider.jar;md5;abc","header":{"Referer":"https://ref.invalid"},"sites":[
        {"key":"json","name":"JSON","type":1,"api":"../api.php?wd={wd}"},
        {"key":"web","name":"网页","type":1,"api":"../search/{wd}","rules":{"list":".item"}},
        {"key":"csp","name":"Spider","type":3,"api":"csp_FishCloud","ext":"./ext.json"},
        {"key":"py","name":"Python","api":"./main.py"}],
        "parses":[{"name":"解析","url":"../parse?url={url}"}],"lives":["./live.txt"]});
    let parsed = parse_config(
        &raw,
        "a",
        "来源",
        "https://host.invalid/sub/index.json",
        20.0,
    );
    assert_eq!(parsed["sites"][0]["type"], 3);
    assert_eq!(
        parsed["sites"][0]["api"],
        "https://host.invalid/api.php?wd={wd}"
    );
    assert_eq!(parsed["sites"][1]["type"], 1);
    assert_eq!(
        parsed["sites"][2]["spiderClass"],
        "com.github.catvod.spider.FishCloud"
    );
    assert_eq!(parsed["sites"][2]["enabled"], true);
    assert_eq!(
        parsed["sites"][2]["jar"],
        "https://host.invalid/sub/spider.jar;md5;abc"
    );
    assert!(
        parsed["sites"][3]["unsupported"]
            .as_str()
            .unwrap()
            .contains("Python")
    );
    assert_eq!(
        parsed["parses"][0]["url"],
        "https://host.invalid/parse?url={url}"
    );
    assert_eq!(
        parsed["lives"][0]["url"],
        "https://host.invalid/sub/live.txt"
    );
    assert!(
        normalize_site(
            &json!({"name":"a","type":"unrecognized","api":"https://host.invalid"}),
            "a",
            "a",
            "",
            "",
            &json!({})
        )
        .unwrap()["unsupported"]
            .is_string()
    );
}

#[test]
fn wrapped_json_comments_chinese_paths_and_image_tails_are_supported() {
    let raw = parse_json_text(
        "prefix {\"url\":\"https://a.invalid/\",/* comment */\"sites\":[],} suffix",
    )
    .unwrap();
    assert_eq!(raw["url"], "https://a.invalid/");
    assert_eq!(
        normalize_url(r"C:\中文路径\配置.json"),
        r"C:\中文路径\配置.json"
    );
    assert_eq!(
        normalize_url("HTTPS://Host.invalid:443/path///#fragment"),
        "https://host.invalid/path"
    );
    let mut bytes = vec![0xff, 0xd8, 0xff, 0xd9];
    bytes.extend(
        base64::engine::general_purpose::STANDARD
            .encode(raw.to_string())
            .as_bytes(),
    );
    assert_eq!(parse_json_text(&image_tail(&bytes).unwrap()).unwrap(), raw);
}

#[test]
fn uppercase_http_and_optional_source_fields_match_desktop_contract() {
    let parsed = parse_config(
        &json!({"sites":[{"name":"CMS","type":0,"api":"HTTP://host.invalid/api.php"}],
            "lives":[{"url":"  ./live.txt  ","epg":123}, {"url":"PrOxY://live"}],
            "parses":[{"url":" ./parse?url={url} "}]}),
        "s",
        "来源",
        "HTTPS://host.invalid/sub/index.json",
        20.0,
    );
    assert_eq!(parsed["sites"][0]["type"], 3);
    assert!(parsed["sites"][0]["unsupported"].is_null());
    assert_eq!(parsed["lives"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["lives"][0]["name"], "直播源");
    assert_eq!(parsed["lives"][0]["type"], 0);
    assert_eq!(parsed["lives"][0]["epg"], "123");
    assert_eq!(
        parsed["lives"][0]["url"],
        "https://host.invalid/sub/live.txt"
    );
    assert_eq!(parsed["parses"][0]["name"], "未命名解析");
    assert_eq!(parsed["parses"][0]["type"].as_f64(), Some(1.0));
    assert_eq!(
        parsed["parses"][0]["url"],
        "https://host.invalid/sub/parse?url={url}"
    );
    assert_eq!(
        crayon_core::html_rules::absolutize("HTTPS://host.invalid/a", "https://base.invalid"),
        "HTTPS://host.invalid/a"
    );
    for (extra, expected) in [
        (json!({"settings":{"timeout":31}}), 31.0),
        (
            json!({"tvboxDesktop":{"timeout":12},"settings":{"timeout":31}}),
            12.0,
        ),
    ] {
        let mut config = extra;
        config["sites"] = json!([{"name":"站点","api":"https://host.invalid/api.php"}]);
        assert_eq!(
            parse_config(&config, "s", "来源", "", 47.0)["sites"][0]["timeout"].as_f64(),
            Some(expected)
        );
    }
    let manual = normalize_site(
        &json!({"name":"手动","api":"https://host.invalid/api.php"}),
        "s",
        "手动",
        "",
        "",
        &json!({}),
    )
    .unwrap();
    assert!(manual["timeout"].is_null());
}

#[tokio::test]
async fn synced_local_support_count_keeps_unmigrated_sites_and_original_flags() {
    let server = Server::new(Router::new().route(
        "/config",
        get(|| async {
            axum::Json(json!({"sites":[
                {"key":"native","api":"csp_SP360","enabled":true,"searchable":false,"quickSearch":true},
                {"key":"pending","api":"csp_PendingFixture","enabled":true,"searchable":true,"quickSearch":false},
                {"key":"disabled-native","api":"csp_SP360","enabled":false,"searchable":false,"quickSearch":true},
                {"key":"cms","type":"cms","api":"https://source.invalid/api.php"},
                {"key":"invalid","type":"cms","api":"javascript:alert(1)"}
            ]}))
        }),
    ))
    .await;
    let folder = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(folder.path()).unwrap());
    let sources = Sources::new(store.clone()).unwrap();
    let source = sources
        .add(&json!({"url":format!("{}/config", server.address)}))
        .unwrap();
    let synced = sources.sync(source["id"].as_str().unwrap()).await.unwrap();
    assert_eq!(synced["siteCount"], 5);
    assert_eq!(synced["usableSiteCount"], 3);
    for loaded in [sources, Sources::new(store).unwrap()] {
        let config = &loaded.configs().unwrap()[0];
        let sites = config["sites"].as_array().unwrap();
        assert_eq!(sites.len(), 5);
        for (key, enabled, searchable, quick_search) in [
            ("native", true, false, true),
            ("pending", true, true, false),
            ("disabled-native", false, false, true),
        ] {
            let site = sites.iter().find(|site| site["key"] == key).unwrap();
            assert_eq!(site["enabled"], enabled);
            assert_eq!(site["searchable"], searchable);
            assert_eq!(site["quickSearch"], quick_search);
            assert!(site["unsupported"].is_null());
        }
        let pending = sites.iter().find(|site| site["key"] == "pending").unwrap();
        assert_eq!(pending["api"], "csp_PendingFixture");
        assert_eq!(
            pending["spiderClass"],
            "com.github.catvod.spider.PendingFixture"
        );
        assert_eq!(loaded.list().unwrap()[0]["usableSiteCount"], 3);
    }
}

#[tokio::test]
async fn syncing_and_reopening_inherit_global_timeout_and_keep_overrides() {
    let server = Server::new(Router::new().route(
        "/config",
        get(|| async {
            axum::Json(json!({"sites":[
                {"key":"inherited","name":"继承","api":"./api.php"},
                {"key":"explicit","name":"自定","api":"./api.php","timeout":9}
            ]}))
        }),
    ))
    .await;
    let folder = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(folder.path()).unwrap());
    store.save_settings(&json!({"timeout":47})).unwrap();
    let sources = Sources::new(store.clone()).unwrap();
    let source = sources
        .add(&json!({"url":format!("{}/config", server.address).replacen("http:", "HTTP:", 1)}))
        .unwrap();
    sources.sync(source["id"].as_str().unwrap()).await.unwrap();
    for loaded in [sources, Sources::new(store).unwrap()] {
        let config = &loaded.configs().unwrap()[0];
        assert_eq!(config["sites"][0]["timeout"].as_f64(), Some(47.0));
        assert_eq!(config["sites"][1]["timeout"].as_f64(), Some(9.0));
    }
}

#[tokio::test]
async fn multirepo_keeps_child_resources_headers_and_home_sections() {
    let server=Server::new(Router::new()
        .route("/index.json",get(||async{axum::Json(json!({"urls":[{"name":"子仓","url":"./child/index.json"},{"name":"坏仓","url":"./missing"}]}))}))
        .route("/child/index.json",get(|headers:axum::http::HeaderMap|async move{
            assert_eq!(headers["user-agent"],"okhttp/3.12.0");
            axum::Json(json!({"sites":[{"key":"child","name":"站点","api":"./api.php"}],"headers":[{"host":"host.invalid","header":{"Referer":"ref"}}],"home":{"sections":[{"title":"首页","site":"child"}]},"flags":["vip"]}))
        }))).await;
    let temp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(temp.path()).unwrap());
    store.save_settings(&json!({"timeout":47})).unwrap();
    let sources = Sources::new(store).unwrap();
    let source = sources
        .add(&json!({"url":format!("{}/index.json",server.address)}))
        .unwrap();
    let result = sources.sync(source["id"].as_str().unwrap()).await.unwrap();
    assert_eq!(result["kind"], "multirepo");
    assert_eq!(result["repos"][1]["ok"], false);
    let configs = sources.configs().unwrap();
    assert_eq!(
        configs[0]["sites"][0]["api"],
        format!("{}/child/api.php", server.address)
    );
    assert_eq!(configs[0]["sites"][0]["sourceName"], "子仓");
    assert_eq!(configs[0]["sites"][0]["timeout"].as_f64(), Some(47.0));
    assert_eq!(configs[0]["flags"][0], "vip");
    assert_eq!(configs[0]["home"]["sections"][0]["site"], "child");
    let reopened = Sources::new(sources.store.clone()).unwrap();
    assert_eq!(
        reopened.sites().unwrap()[0]["api"],
        format!("{}/child/api.php", server.address)
    );
}

#[tokio::test]
async fn multirepo_child_sync_is_bounded_ordered_and_measured() {
    const CHILDREN: usize = 8;
    const DELAY_STEP_MS: u64 = 20;

    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let completed = Arc::new(Mutex::new(Vec::new()));
    let mut router = Router::new().route(
        "/index.json",
        get(|| async {
            axum::Json(json!({
                "urls": (0..CHILDREN)
                    .map(|index| json!({
                        "name": format!("子仓-{index}"),
                        "url": format!("./child-{index}.json")
                    }))
                    .collect::<Vec<_>>()
            }))
        }),
    );
    for index in 0..CHILDREN {
        let active = active.clone();
        let peak = peak.clone();
        let completed = completed.clone();
        let path = format!("/child-{index}.json");
        router = router.route(
            &path,
            get(move || {
                let active = active.clone();
                let peak = peak.clone();
                let completed = completed.clone();
                async move {
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(current, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(
                        DELAY_STEP_MS * (4 - index as u64 % 4),
                    ))
                    .await;
                    completed.lock().unwrap().push(index);
                    active.fetch_sub(1, Ordering::SeqCst);
                    axum::Json(json!({
                        "sites": [{
                            "key": format!("site-{index}"),
                            "name": format!("站点-{index}"),
                            "api": "https://catalogue.invalid/api.php"
                        }]
                    }))
                }
            }),
        );
    }

    let server = Server::new(router).await;
    let folder = tempfile::tempdir().unwrap();
    let sources = Sources::new(Arc::new(Store::open(folder.path()).unwrap())).unwrap();
    let source = sources
        .add(&json!({"url":format!("{}/index.json", server.address)}))
        .unwrap();
    let mut samples_ms = Vec::new();
    let mut last_result = serde_json::Value::Null;

    for round in 0..6 {
        let started = Instant::now();
        last_result = sources.sync(source["id"].as_str().unwrap()).await.unwrap();
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        if round > 0 {
            samples_ms.push(elapsed_ms);
        }
    }

    samples_ms.sort_by(f64::total_cmp);
    let repo_names = last_result["repos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|repo| repo["name"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        repo_names,
        (0..CHILDREN)
            .map(|index| format!("子仓-{index}"))
            .collect::<Vec<_>>()
    );
    assert_ne!(
        &completed.lock().unwrap()[..4],
        &[0, 1, 2, 3],
        "fixture must finish the first four requests out of order"
    );
    let site_keys = last_result["raw"]["sites"]
        .as_array()
        .unwrap()
        .iter()
        .map(|site| site["key"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        site_keys,
        (0..CHILDREN)
            .map(|index| format!("site-{index}"))
            .collect::<Vec<_>>()
    );
    assert_eq!(peak.load(Ordering::SeqCst), 4);
    println!(
        "[PERF AFTER] multi-repo children={CHILDREN} delay_step_ms={DELAY_STEP_MS} max_concurrency={} median_sync_ms={:.2} samples_ms={samples_ms:?}",
        peak.load(Ordering::SeqCst),
        samples_ms[2],
    );
}

#[tokio::test]
async fn sync_coalesces_requests_and_preserves_edits_made_while_loading() {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let server = Server::new(Router::new().route(
        "/source",
        get({
            let started = started.clone();
            let release = release.clone();
            let calls = calls.clone();
            move || {
                let started = started.clone();
                let release = release.clone();
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    started.notify_one();
                    release.notified().await;
                    axum::Json(
                        json!({"sites":[{"key":"a","name":"a","api":"https://a.invalid/api.php"}]}),
                    )
                }
            }
        }),
    ))
    .await;
    let temp = tempfile::tempdir().unwrap();
    let sources = Arc::new(Sources::new(Arc::new(Store::open(temp.path()).unwrap())).unwrap());
    let source = sources
        .add(&json!({"name":"old","url":format!("{}/source",server.address)}))
        .unwrap();
    let id = source["id"].as_str().unwrap().to_owned();
    let first = tokio::spawn({
        let sources = sources.clone();
        let id = id.clone();
        async move { sources.sync(&id).await }
    });
    started.notified().await;
    let second = tokio::spawn({
        let sources = sources.clone();
        let id = id.clone();
        async move { sources.sync(&id).await }
    });
    tokio::task::yield_now().await;
    sources
        .update(&id, &json!({"name":"new","enabled":false}))
        .unwrap();
    release.notify_one();
    let result = first.await.unwrap().unwrap();
    let coalesced = second.await.unwrap().unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(result["enabled"], false);
    assert_eq!(result["name"], "new");
    assert_eq!(coalesced["enabled"], false);
    assert_eq!(coalesced["name"], "new");
    assert_eq!(coalesced["raw"], result["raw"]);
    assert!(sources.sites().unwrap().is_empty());
}

#[test]
fn manual_dedup_and_site_tombstones_do_not_remove_other_rules() {
    let temp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(temp.path()).unwrap());
    store.write("sources",&json!([{"id":"s","name":"配置","url":"https://a.invalid/config.json","enabled":true,"raw":{"sites":[{"key":"a","name":"规则1","api":"https://a.invalid/search","rules":{"list":".a"}},{"key":"b","name":"规则2","api":"https://a.invalid/search","rules":{"list":".b"}}]}}])).unwrap();
    let sources = Sources::new(store).unwrap();
    assert_eq!(sources.sites().unwrap().len(), 2);
    sources.tombstone("siteKeys", "a", true).unwrap();
    assert_eq!(sources.sites().unwrap().len(), 1);
    sources.clear_tombstones().unwrap();
    let local = sources
        .add_local(&json!({"api":"https://a.invalid/search","name":"手动"}))
        .unwrap();
    assert_eq!(sources.sites().unwrap().len(), 1);
    assert_eq!(sources.sites().unwrap()[0]["origin"], "manual");
    sources
        .remove_local(local["key"].as_str().unwrap())
        .unwrap();
    assert_eq!(sources.sites().unwrap().len(), 2);
}

#[tokio::test]
async fn canceled_http_requests_return_promptly() {
    let started = Arc::new(Notify::new());
    let server = Server::new(Router::new().route(
        "/slow",
        get({
            let started = started.clone();
            move || {
                let started = started.clone();
                async move {
                    started.notify_one();
                    tokio::time::sleep(Duration::from_secs(20)).await;
                    "done"
                }
            }
        }),
    ))
    .await;
    let cancel = CancellationToken::new();
    let net = Net::new().unwrap();
    let address = format!("{}/slow", server.address);
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move { net.get(&address, &json!({}), 30.0, &cancel).await }
    });
    started.notified().await;
    let timer = Instant::now();
    cancel.cancel();
    assert!(
        task.await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("取消")
    );
    assert!(timer.elapsed() < Duration::from_secs(1));
}
