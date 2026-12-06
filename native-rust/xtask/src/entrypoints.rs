use serde_json::Value;

const MANIFEST: &str = include_str!("../../../package.json");
const LAUNCH: &str = include_str!("../../../TVBox.cmd");
const DEV: &str = include_str!("../../../TVBox-dev.cmd");
const BUILT: &str = include_str!("../../../TVBox-built.cmd");

#[test]
fn default_manifest_commands_use_rust_xtask() {
    let manifest: Value = serde_json::from_str(MANIFEST).expect("valid root package manifest");
    let scripts = manifest["scripts"].as_object().expect("package scripts");
    let prefix = "cargo run --locked --manifest-path native-rust/xtask/Cargo.toml --";
    for (name, arguments) in [
        ("dev", "run"),
        ("dev:debug", "run"),
        ("preview", "run --release"),
        ("build", "build --release"),
    ] {
        assert_eq!(
            scripts.get(name).and_then(Value::as_str),
            Some(format!("{prefix} {arguments}").as_str()),
            "{name} must use the native Rust development entrypoint"
        );
    }
    assert!(manifest.get("main").is_none());
    assert!(!scripts.contains_key("postinstall"));
    for name in ["dev:electron", "build:win:electron", "build:win:lite"] {
        assert!(!scripts.contains_key(name), "legacy entrypoint {name}");
    }
    for (name, command) in scripts {
        let command = command.as_str().expect("script command").to_lowercase();
        assert!(!command.contains("electron"), "legacy script {name}");
    }
}

#[test]
fn compatibility_scripts_cannot_start_legacy_toolchains() {
    let manifest: Value = serde_json::from_str(MANIFEST).expect("valid root package manifest");
    for (name, command) in manifest["scripts"].as_object().expect("package scripts") {
        assert!(
            command
                .as_str()
                .expect("script command")
                .starts_with("cargo "),
            "{name} must run the Rust toolchain directly"
        );
    }
    for name in ["package:rust", "build:win"] {
        assert_eq!(
            manifest["scripts"][name],
            "cargo run --locked --manifest-path native-rust/xtask/Cargo.toml -- package"
        );
    }
    assert_eq!(
        manifest["scripts"]["release:check"],
        "cargo run --locked --manifest-path native-rust/xtask/Cargo.toml -- verify"
    );
}

#[test]
fn development_shortcuts_run_rust_without_npm() {
    for content in [LAUNCH, DEV] {
        assert!(content.lines().any(|line| {
            line == "cargo run --locked --manifest-path native-rust/xtask/Cargo.toml -- run %*"
        }));
        assert!(!content.to_lowercase().contains("npm"));
        assert!(!content.to_lowercase().contains("electron"));
        assert!(content.lines().any(|line| line == "exit /b %errorlevel%"));
    }
}

#[test]
fn built_shortcut_only_runs_the_existing_rust_executable() {
    assert!(BUILT.lines().any(|line| {
        line == r#"if not exist "%~dp0native-rust\target\debug\crayon-rust.exe" ("#
    }));
    assert!(
        BUILT
            .lines()
            .any(|line| { line == r#""%~dp0native-rust\target\debug\crayon-rust.exe" %*"# })
    );
    assert!(BUILT.contains("echo [TVBox] Build first: cd native-rust ^&^& cargo xtask build"));
    assert!(BUILT.contains("  exit /b 1"));
    assert!(BUILT.lines().any(|line| line == "exit /b %errorlevel%"));
    assert!(!BUILT.to_lowercase().contains("electron"));
    assert!(!BUILT.to_lowercase().contains("npm"));
    assert!(!BUILT.lines().any(|line| line.starts_with("cargo ")));
}

#[test]
fn command_shortcuts_keep_ascii_and_version_titles() {
    let manifest: Value = serde_json::from_str(MANIFEST).expect("valid root package manifest");
    let version = manifest["version"].as_str().expect("package version");
    for (content, mode) in [
        (LAUNCH, "Development"),
        (DEV, "Development"),
        (BUILT, "Built"),
    ] {
        assert!(content.is_ascii());
        assert!(
            content
                .lines()
                .any(|line| line == format!("title TVBox Rust {version} - {mode}"))
        );
    }
}
