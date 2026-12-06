const CI: &str = include_str!("../../../.github/workflows/ci.yml");
const RELEASE: &str = include_str!("../../../.github/workflows/release.yml");

fn values(prefix: &str) -> Vec<&'static str> {
    workflow_values(CI, prefix)
}

fn workflow_values<'a>(source: &'a str, prefix: &str) -> Vec<&'a str> {
    source
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            line.strip_prefix("- ").unwrap_or(line).strip_prefix(prefix)
        })
        .collect()
}

#[test]
fn release_executes_only_cargo_quality_build_and_explicit_portable_commands() {
    assert_eq!(
        workflow_values(RELEASE, "working-directory: "),
        ["native-rust"]
    );
    assert_eq!(
        workflow_values(RELEASE, "run: "),
        [
            "cargo xtask assets verify",
            "cargo xtask release check",
            "cargo fmt --all -- --check",
            "cargo clippy --locked --workspace --all-targets -- -D warnings",
            "cargo clippy --locked --workspace --all-targets --no-default-features -- -D warnings",
            "cargo test --locked --workspace --all-targets",
            "cargo test --locked --workspace --all-targets --no-default-features",
            "cargo xtask build --release --target x86_64-pc-windows-msvc",
            "cargo xtask release package --exe target/x86_64-pc-windows-msvc/release/crayon-rust.exe --target x86_64-pc-windows-msvc --output target/release-assets",
            "cargo xtask release verify --directory target/release-assets",
        ]
    );
    assert_eq!(
        workflow_values(RELEASE, "uses: "),
        [
            "actions/checkout@v4",
            "dtolnay/rust-toolchain@stable",
            "actions/upload-artifact@v4",
        ]
    );
}

#[test]
fn release_only_uploads_artifacts_without_publication_or_bypassed_checks() {
    assert_eq!(workflow_values(RELEASE, "contents: "), ["read"]);
    assert_eq!(workflow_values(RELEASE, "if-no-files-found: "), ["error"]);
    assert_eq!(workflow_values(RELEASE, "runs-on: "), ["windows-latest"]);
    for line in RELEASE.lines().map(str::trim) {
        let line = line.strip_prefix("- ").unwrap_or(line);
        assert!(
            !["if:", "continue-on-error:", "shell:", "draft:", "secrets:"]
                .iter()
                .any(|prefix| line.starts_with(prefix)),
            "unexpected release behavior: {line}"
        );
    }
    for legacy in [
        "setup-node",
        "setup-java",
        "pnpm",
        "makensis",
        "gh release",
        "contents: write",
        "release-assets/*.exe",
    ] {
        assert!(
            !RELEASE.contains(legacy),
            "legacy/publishing command remains: {legacy}"
        );
    }
    assert!(RELEASE.contains("not an installer or GitHub Release"));
    assert!(RELEASE.lines().any(|line| line == "  workflow_dispatch:"));
    assert!(RELEASE.lines().any(|line| line == "    tags: ['v*']"));
}

#[test]
fn ci_runs_on_pull_requests_main_pushes_and_manual_dispatch() {
    let lines: Vec<_> = CI.lines().collect();
    assert!(lines.contains(&"  pull_request:"));
    assert!(
        lines
            .windows(2)
            .any(|lines| { lines == ["  push:", "    branches: [main]"] })
    );
    assert!(lines.contains(&"  workflow_dispatch:"));
    assert!(
        lines
            .windows(2)
            .any(|lines| { lines == ["permissions:", "  contents: read"] })
    );
}

#[test]
fn ci_uses_the_existing_windows_rust_toolchain_in_the_native_workspace() {
    assert_eq!(values("runs-on: "), ["windows-latest"]);
    assert_eq!(
        values("uses: "),
        ["actions/checkout@v4", "dtolnay/rust-toolchain@stable"]
    );
    assert_eq!(values("components: "), ["rustfmt, clippy"]);
    assert_eq!(values("working-directory: "), ["native-rust"]);
    let lines: Vec<_> = CI.lines().collect();
    assert!(lines.windows(3).any(|lines| {
        lines
            == [
                "    defaults:",
                "      run:",
                "        working-directory: native-rust",
            ]
    }));
}

#[test]
fn ci_executes_all_rust_quality_gates_and_builds_without_packaging() {
    assert_eq!(
        values("run: "),
        [
            "cargo xtask assets verify",
            "cargo fmt --all -- --check",
            "cargo clippy --locked --workspace --all-targets -- -D warnings",
            "cargo clippy --locked --workspace --all-targets --no-default-features -- -D warnings",
            "cargo test --locked --workspace --all-targets",
            "cargo test --locked --workspace --all-targets --no-default-features",
            "cargo xtask build --release",
        ]
    );
}

#[test]
fn ci_quality_gates_cannot_be_conditionally_skipped_or_ignore_failures() {
    for line in CI.lines().map(str::trim) {
        let line = line.strip_prefix("- ").unwrap_or(line);
        assert!(
            ![
                "if:",
                "continue-on-error:",
                "paths:",
                "paths-ignore:",
                "branches-ignore:",
                "shell:",
            ]
            .iter()
            .any(|prefix| line.starts_with(prefix)),
            "CI must run each required Cargo command directly and propagate failures: {line}"
        );
    }
}
