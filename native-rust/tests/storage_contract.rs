use crayon_core::storage::{Store, ed2k_servers};
use serde_json::json;

#[test]
fn builtin_playback_has_no_external_defaults_and_preserves_legacy_settings_as_data() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path()).unwrap();
    assert!(store.settings().unwrap().get("externalPlayer").is_none());
    let legacy = json!({"command":"old-player.exe","args":["{url}"],"future":true});
    store
        .save_settings(&json!({"externalPlayer":legacy}))
        .unwrap();
    store
        .save_settings(&json!({"density":"comfortable"}))
        .unwrap();
    let reopened = Store::open(temp.path()).unwrap();
    assert_eq!(reopened.settings().unwrap()["externalPlayer"], legacy);
    assert_eq!(reopened.settings().unwrap()["density"], "comfortable");
}

#[test]
fn existing_json_unknown_fields_and_unicode_are_preserved() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("settings.json"),
        r##"{"accent":"#123456","future":{"名称":"中文路径"}}"##,
    )
    .unwrap();
    let store = Store::open(temp.path()).unwrap();
    let settings = store.settings().unwrap();
    assert_eq!(settings["accent"], "#123456");
    assert_eq!(settings["future"]["名称"], "中文路径");
    assert_eq!(settings["concurrency"], 8);
    assert_eq!(settings["superResolution"], "auto");
    store
        .save_settings(&json!({"ai": {"model": "custom"}}))
        .unwrap();
    assert_eq!(store.settings().unwrap()["ai"]["baseUrl"], "");
}

#[test]
fn super_resolution_modes_round_trip_and_invalid_patches_do_not_replace_settings() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path()).unwrap();
    for mode in ["off", "low", "balanced", "high", "auto"] {
        store
            .save_settings(&json!({"superResolution": mode}))
            .unwrap();
        let reopened = Store::open(temp.path()).unwrap();
        assert_eq!(reopened.settings().unwrap()["superResolution"], mode);
    }
    assert!(
        store
            .save_settings(&json!({"superResolution": "ultra"}))
            .is_err()
    );
    assert!(
        store
            .save_settings(&json!({"superResolution": null}))
            .is_err()
    );
    assert_eq!(store.settings().unwrap()["superResolution"], "auto");
    store
        .write(
            "settings",
            &json!({"superResolution": 42, "accent": "#123456"}),
        )
        .unwrap();
    let restored = store.settings().unwrap();
    assert_eq!(restored["superResolution"], "auto");
    assert_eq!(restored["accent"], "#123456");
}

#[test]
fn corrupt_store_is_reported_and_never_overwritten() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("history.json"), "broken json").unwrap();
    let store = Store::open(temp.path()).unwrap();
    assert!(store.read("history", json!([])).is_err());
    assert!(
        store
            .record_history(json!({"siteKey":"a","vodId":"1"}))
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(temp.path().join("history.json")).unwrap(),
        "broken json"
    );
}

#[test]
fn unknown_duration_keeps_progress_but_another_episode_resets_it() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path()).unwrap();
    let mut entry = json!({"siteKey":"a","siteName":"站点","vodId":"1","name":"庆余年 第二季","lineIndex":0,"epIndex":1,"position":90,"duration":600});
    store.record_history(entry.clone()).unwrap();
    entry["position"] = json!(0);
    entry["duration"] = json!(0);
    store.record_history(entry.clone()).unwrap();
    let history = store.read("history", json!([])).unwrap();
    assert_eq!(history[0]["position"], 90);
    entry["epIndex"] = json!(2);
    store.record_history(entry).unwrap();
    assert_eq!(store.read("history", json!([])).unwrap()[0]["position"], 0);
}

#[test]
fn same_title_is_grouped_across_sites_but_seasons_stay_separate() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path()).unwrap();
    for (site, name) in [
        ("a", "庆余年 第二季"),
        ("b", "庆余年（第二季）"),
        ("c", "庆余年第一季"),
    ] {
        store.record_history(json!({"siteKey":site,"vodId":"1","name":name,"lineIndex":0,"epIndex":0,"position":20,"duration":100})).unwrap();
    }
    let library = store.library().unwrap();
    assert_eq!(library["history"].as_array().unwrap().len(), 2);
    store
        .toggle_favorite(json!({"siteKey":"a","vodId":"1","name":"影片"}))
        .unwrap();
    assert_eq!(
        store.library().unwrap()["favorites"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    store
        .toggle_favorite(json!({"siteKey":"a","vodId":"1"}))
        .unwrap();
    assert!(
        store.library().unwrap()["favorites"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn store_names_cannot_escape_data_directory() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path()).unwrap();
    assert!(store.read("../settings", json!({})).is_err());
    assert!(store.write("../settings", &json!({})).is_err());
}

#[test]
fn ed2k_servers_accept_only_up_to_four_unique_ipv4_endpoints() {
    assert!(ed2k_servers(&json!([])).unwrap().is_empty());
    let value = json!([
        "127.0.0.1:1",
        "1.2.3.4:4661",
        "192.168.1.2:65535",
        "10.0.0.1:4242"
    ]);
    let parsed = ed2k_servers(&value).unwrap();
    assert_eq!(parsed.len(), 4);
    assert_eq!(parsed[0].to_string(), "127.0.0.1:1");
    assert_eq!(parsed[2].port(), 65535);
    for value in [
        json!(null),
        json!({}),
        json!("127.0.0.1:4661"),
        json!([42]),
        json!([""]),
        json!(["localhost:4661"]),
        json!(["[::1]:4661"]),
        json!(["127.0.0.1:0"]),
        json!(["127.0.0.1:65536"]),
        json!(["0.0.0.0:4661"]),
        json!(["224.0.0.1:4661"]),
        json!(["239.255.255.255:4661"]),
        json!(["255.255.255.255:4661"]),
        json!([" 127.0.0.1:4661"]),
        json!(["127.0.0.1:4661 "]),
        json!(["127.0.0.1:\t4661"]),
        json!(["127.0.0.1:4661\n"]),
        json!(["127.0.0.1:4661", "127.0.0.1:4661"]),
        json!([
            "127.0.0.1:1",
            "127.0.0.1:2",
            "127.0.0.1:3",
            "127.0.0.1:4",
            "127.0.0.1:5"
        ]),
    ] {
        assert!(
            ed2k_servers(&value).is_err(),
            "accepted invalid eD2k servers: {value}"
        );
    }
}

#[test]
fn ed2k_settings_default_to_empty_and_survive_save_reopen_and_clear() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path()).unwrap();
    assert_eq!(store.settings().unwrap()["ed2kServers"], json!([]));
    let servers = json!(["127.0.0.1:4661", "10.0.0.1:4242"]);
    store
        .save_settings(&json!({"ed2kServers": servers, "density": "comfortable"}))
        .unwrap();
    let reopened = Store::open(temp.path()).unwrap();
    assert_eq!(reopened.settings().unwrap()["ed2kServers"], servers);
    assert_eq!(reopened.settings().unwrap()["density"], "comfortable");
    assert_eq!(
        ed2k_servers(&reopened.settings().unwrap()["ed2kServers"])
            .unwrap()
            .len(),
        2
    );
    reopened.save_settings(&json!({"ed2kServers": []})).unwrap();
    assert_eq!(
        Store::open(temp.path()).unwrap().settings().unwrap()["ed2kServers"],
        json!([])
    );
}

#[test]
fn rejected_ed2k_patch_preserves_the_entire_file_and_cached_settings() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path()).unwrap();
    store
        .save_settings(&json!({"ed2kServers": ["127.0.0.1:4661"], "accent": "#123456"}))
        .unwrap();
    let before_settings = store.settings().unwrap();
    let path = temp.path().join("settings.json");
    let before_bytes = std::fs::read(&path).unwrap();
    for servers in [
        json!(null),
        json!(["not-a-server"]),
        json!(["0.0.0.0:4661"]),
        json!(["127.0.0.1:4661", "127.0.0.1:4661"]),
    ] {
        assert!(
            store
                .save_settings(&json!({"ed2kServers": servers, "accent": "#ffffff"}))
                .is_err()
        );
        assert_eq!(store.settings().unwrap(), before_settings);
        assert_eq!(std::fs::read(&path).unwrap(), before_bytes);
        assert_eq!(
            Store::open(temp.path()).unwrap().settings().unwrap(),
            before_settings
        );
    }
}

#[test]
fn existing_invalid_ed2k_settings_remain_visible_instead_of_being_filtered() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path()).unwrap();
    let invalid = json!(["bad-node", "127.0.0.1:4661"]);
    store
        .write("settings", &json!({"ed2kServers": invalid}))
        .unwrap();
    assert_eq!(store.settings().unwrap()["ed2kServers"], invalid);
    assert!(ed2k_servers(&store.settings().unwrap()["ed2kServers"]).is_err());
    store
        .save_settings(&json!({"density": "comfortable"}))
        .unwrap();
    let reopened = Store::open(temp.path()).unwrap();
    assert_eq!(reopened.settings().unwrap()["ed2kServers"], invalid);
    assert!(ed2k_servers(&reopened.settings().unwrap()["ed2kServers"]).is_err());
}
