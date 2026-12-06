use crayon_core::cms;
use serde_json::json;

#[test]
fn malformed_cms_wrappers_return_errors_without_panicking() {
    for input in [
        "}broken{",
        "错误 } 响应 {",
        "callback() } unexpected {",
        "upstream unavailable",
        "{missing closing brace",
        "missing opening brace}",
        "<html>upstream error</html>",
    ] {
        let parsed = std::panic::catch_unwind(|| cms::parse_payload(input));
        assert!(parsed.is_ok(), "CMS parser panicked for {input:?}");
        assert!(
            parsed.unwrap().is_err(),
            "malformed input was accepted: {input:?}"
        );
    }
}

#[test]
fn valid_jsonp_cms_objects_keep_unicode_and_metadata() {
    let payload = cms::parse_payload(
        r#"callback({"code":1,"page":2,"list":[{"vod_id":"42","vod_name":"中文影片"}]});"#,
    )
    .unwrap();
    assert_eq!(payload["code"], 1);
    assert_eq!(payload["page"], 2);
    assert_eq!(
        payload["list"],
        json!([{"vod_id":"42","vod_name":"中文影片"}])
    );
}
