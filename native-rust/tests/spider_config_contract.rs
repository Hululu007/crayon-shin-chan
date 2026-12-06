use crayon_core::{
    accounts::{Accounts, Provider},
    http::Net,
    spider::{Spider, native_manifest, native_supported},
    storage::Store,
};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

struct Fixture {
    store: Arc<Store>,
    spider: Spider,
    _folder: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path()).unwrap());
        Self {
            spider: Spider::new(store.clone(), Net::new().unwrap()),
            store,
            _folder: folder,
        }
    }
    fn site(&self) -> Value {
        json!({"key":"config-fixture","spiderClass":"com.github.catvod.spider.Config","ext":"fixture-private-ext","header":{"Cookie":"fixture-private-header"}})
    }
    fn accounts(&self) -> Accounts {
        Accounts::new(self.store.clone())
    }
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.spider
            .call(&self.site(), method, params, 5.0, &CancellationToken::new())
            .await
    }
    async fn action(&self, action: &str) -> anyhow::Result<Value> {
        self.call("action", json!({"action":action})).await
    }
}

#[tokio::test]
async fn config_is_an_exact_native_account_action_adapter_without_live_verification() {
    let f = Fixture::new();
    assert!(native_supported(&f.site()));
    for class in [
        "Config",
        "csp_Config",
        "com.github.catvod.spider.ConfigOther",
    ] {
        assert!(!native_supported(&json!({"spiderClass":class})));
    }
    let manifest = native_manifest(&f.site()).unwrap();
    assert_eq!(manifest["id"], "config");
    assert_eq!(manifest["liveVerified"], false);
    assert_eq!(
        manifest["capabilities"],
        json!([
            "init", "home", "category", "detail", "search", "player", "action", "destroy"
        ])
    );
    assert_eq!(
        f.call("init", json!({})).await.unwrap()["initialized"],
        true
    );
    assert!(f.call("homeVideo", json!({})).await.is_err());
}

#[tokio::test]
async fn config_menu_and_local_status_preserve_known_actions_without_exposing_credentials() {
    let f = Fixture::new();
    f.accounts()
        .set_primary(Provider::Quark, "session=fixture-private-cookie")
        .unwrap();
    let home = f.call("home", json!({})).await.unwrap();
    assert_eq!(
        home["class"],
        json!([{ "type_id":"config", "type_name":"肥猫宝贝" }, { "type_id":"go", "type_name":"状态显示" }])
    );
    let menu = f
        .call("category", json!({"tid":"config","pg":"1"}))
        .await
        .unwrap();
    assert!(
        menu["list"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["actionUnsupported"] != true)
    );
    assert_eq!(
        menu["list"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["vod_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "delQuark",
            "addQuark",
            "delBaidu",
            "addBaidu",
            "delGuangya",
            "addGuangya",
            "delUc",
            "addUc",
            "addPanInput",
            "delBili",
            "addBili"
        ]
    );
    let state = f
        .call("category", json!({"tid":"go","pg":"7"}))
        .await
        .unwrap();
    assert_eq!(state["runtime"], "rust-native");
    assert_eq!(state["externalProcess"], false);
    let statuses = state["accounts"].as_array().unwrap();
    assert_eq!(
        statuses
            .iter()
            .map(|status| status["provider"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["ali", "quark", "uc", "baidu", "guangya", "bili", "pan123"]
    );
    assert!(
        statuses
            .iter()
            .any(|v| v["provider"] == "quark" && v["configured"] == true)
    );
    assert!(
        state["list"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["vod_id"] == "copyquark")
    );
    for result in [home, menu, state] {
        assert!(!result.to_string().contains("fixture-private"));
    }
    assert!(f.call("category", json!({"tid":"unknown"})).await.is_err());
    assert_eq!(
        f.call("search", json!({"key":"anything"})).await.unwrap()["list"],
        json!([])
    );
}

#[tokio::test]
async fn config_add_actions_return_authorization_intents_without_account_mutation() {
    let f = Fixture::new();
    for (action, provider) in [
        ("addAli", "ali"),
        ("addQuark", "quark"),
        ("addUc", "uc"),
        ("addUcTv", "uc"),
        ("addBaidu", "baidu"),
        ("addGuangya", "guangya"),
        ("addBili", "bili"),
    ] {
        let result = f.action(action).await.unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(result["uiAction"]["kind"], "authorizeAccount");
        assert_eq!(result["uiAction"]["provider"], provider);
        assert!(!result.to_string().contains("fixture-private"));
        if action == "addUcTv" {
            assert_eq!(result["uiAction"]["mode"], "tv");
        }
        assert!(
            f.accounts()
                .statuses()
                .unwrap()
                .iter()
                .all(|status| !status.configured)
        );
        let detail = f.call("detail", json!({"ids":[action]})).await.unwrap();
        assert_eq!(detail, result);
    }
    let result = f.action("addPanInput").await.unwrap();
    assert_eq!(result["uiAction"], json!({"kind":"authorizeAccount"}));
    assert_eq!(
        f.call("action", json!({"id":"addAli"})).await.unwrap()["uiAction"]["provider"],
        "ali"
    );
}

#[tokio::test]
async fn config_copy_quark_returns_a_trusted_ui_intent_and_never_returns_the_cookie() {
    let f = Fixture::new();
    for configured in [false, true] {
        if configured {
            f.accounts()
                .set_primary(Provider::Quark, "session=fixture-private-cookie")
                .unwrap();
        }
        let result = f.action("copyquark").await.unwrap();
        assert_eq!(
            result["uiAction"],
            json!({"kind":"copyAccountCredential","provider":"quark"})
        );
        assert!(!result.to_string().contains("fixture-private"));
        assert!(result["cookie"].is_null());
        assert!(result["clipboard"].is_null());
    }
}

#[tokio::test]
async fn config_delete_actions_clear_only_the_requested_account_including_baidu() {
    let f = Fixture::new();
    for provider in Provider::ALL {
        f.accounts()
            .set_primary(provider, "fixture-private-credential")
            .unwrap();
    }
    for (action, provider) in [
        ("delAli", Provider::Ali),
        ("delQuark", Provider::Quark),
        ("delUc", Provider::Uc),
        ("delBili", Provider::Bili),
        ("delGuangya", Provider::Guangya),
        ("delBaidu", Provider::Baidu),
    ] {
        let before = f.store.read("cloud-accounts", json!({})).unwrap();
        let result = f.action(action).await.unwrap();
        assert_eq!(result["cleared"], provider.key());
        assert!(!result.to_string().contains("fixture-private"));
        let after = f.store.read("cloud-accounts", json!({})).unwrap();
        for other in Provider::ALL.into_iter().filter(|other| *other != provider) {
            assert_eq!(after[other.key()], before[other.key()]);
        }
        assert!(
            !f.accounts()
                .statuses()
                .unwrap()
                .iter()
                .find(|s| s.provider == provider)
                .unwrap()
                .configured
        );
    }
    let before = f.store.read("cloud-accounts", json!({})).unwrap();
    assert_eq!(f.action("delBaidu").await.unwrap()["cleared"], "baidu");
    assert_eq!(f.store.read("cloud-accounts", json!({})).unwrap(), before);
}

#[tokio::test]
async fn config_legacy_proxy_actions_report_the_active_rust_runtime_without_launching_a_process() {
    let f = Fixture::new();
    for action in ["startgo", "startso", "noneed"] {
        let result = f.action(action).await.unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(result["runtime"], "rust-native");
        assert_eq!(result["externalProcess"], false);
        assert!(result["uiAction"].is_null());
    }
    assert!(
        f.call("player", json!({"id":"anything","flag":"config"}))
            .await
            .unwrap_err()
            .to_string()
            .contains("请配置参数")
    );
}

#[tokio::test]
async fn config_rejects_malformed_or_remote_action_inputs_without_echoing_them() {
    let f = Fixture::new();
    f.accounts()
        .set_primary(Provider::Ali, "fixture-private-credential")
        .unwrap();
    let before = f.store.read("cloud-accounts", json!({})).unwrap();
    for params in [
        json!({}),
        json!({"action":null}),
        json!({"action":7}),
        json!({"action":""}),
        json!({"action":"unknown-fixture-private"}),
        json!({"action":"addAli\nfixture-private"}),
        json!({"action":"x".repeat(129)}),
        json!({"action":"addAli","id":"delAli"}),
        json!({"action":"addAli","val":"http://127.0.0.1:1/fixture-private"}),
    ] {
        let error = f.call("action", params).await.unwrap_err().to_string();
        assert!(!error.contains("fixture-private"));
    }
    for params in [
        json!({}),
        json!({"ids":[]}),
        json!({"ids":["addAli","delAli"]}),
        json!({"ids":[7]}),
        json!({"ids":["addAli\nfixture-private"]}),
    ] {
        assert!(f.call("detail", params).await.is_err());
    }
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        f.spider
            .call(
                &f.site(),
                "action",
                json!({"action":"delAli"}),
                5.0,
                &cancel
            )
            .await
            .is_err()
    );
    assert_eq!(f.store.read("cloud-accounts", json!({})).unwrap(), before);
}
