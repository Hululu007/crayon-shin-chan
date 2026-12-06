use std::{env, path::Path, process::Command};

use anyhow::{Context, Result, bail};

mod assets;
mod development;
mod distribution;
#[cfg(test)]
mod entrypoints;
mod license_supplements;
mod release;
#[cfg(test)]
mod workflows;

const HELP: &str = "Rust development tasks (run from native-rust):
  cargo xtask assets verify                Verify pinned assets, hashes and licenses
  cargo xtask check                        Verify assets, formatting and desktop/core Clippy
  cargo xtask check --no-default-features  Check the core without desktop dependencies
  cargo xtask test                         Run application tests without desktop features
  cargo xtask build [--release] [--target <triple>]
                                           Build the desktop and verify any GNU loader
  cargo xtask run [--release] [--target <triple>] [--data-dir <path>]
                                           Build and run with optional isolated data
  cargo xtask package --exe <path> --target <triple> --output <empty-directory> [--loader <path>]
                                           Assemble a portable Rust-only distribution
  cargo xtask verify --directory <path>     Verify a portable distribution against locked sources
  cargo xtask release check [--version <version>]
                                           Check Cargo, compatibility manifest, assets and tag versions
  cargo xtask release package --exe <path> --target <triple> --output <empty-directory> [--loader <path>] [--version <version>]
                                           Explicitly create a portable ZIP, SHA256 and release notes
  cargo xtask release verify --directory <path> [--version <version>]
                                           Recheck the ZIP, portable files and PE version resources
  cargo test --locked -p xtask             Run this task runner's own contract tests

These tasks never install JavaScript packages, download assets or publish releases.
";

fn cargo(root: &Path, arguments: &[&str]) -> Result<()> {
    let executable = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(executable)
        .args(arguments)
        .current_dir(root)
        .status()
        .context("start Cargo")?;
    if !status.success() {
        bail!("cargo {} failed: {status}", arguments.join(" "));
    }
    Ok(())
}

fn verify_assets(root: &Path) -> Result<()> {
    let count = assets::verify(&root.join("assets"))?;
    println!("[PASS] Native assets: {count} files, SHA256, versions and licenses verified");
    Ok(())
}

fn run() -> Result<()> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .context("locate native Rust workspace")?;
    match arguments.as_slice() {
        [] | ["help"] | ["--help"] | ["-h"] => print!("{HELP}"),
        ["assets", "verify"] => verify_assets(root)?,
        [
            "release",
            command @ ("check" | "package" | "verify"),
            options @ ..,
        ] => {
            verify_assets(root)?;
            release::run(root, command, options)?;
        }
        [command @ ("package" | "verify"), options @ ..] => {
            let options = distribution::Options::parse(options)?;
            verify_assets(root)?;
            let summary = if *command == "package" {
                distribution::package(root, &options)?
            } else {
                distribution::verify(root, &options)?
            };
            println!(
                "[PASS] Portable Rust distribution: v{}, {} files, {}",
                summary.version,
                summary.files,
                summary.directory.display()
            );
        }
        [command @ ("build" | "run"), options @ ..] => {
            let run_desktop = *command == "run";
            let options = development::Options::parse(options, run_desktop)?;
            verify_assets(root)?;
            development::build_and_run(root, &options, run_desktop)?;
        }
        ["check"] | ["check", "--no-default-features"] => {
            verify_assets(root)?;
            cargo(root, &["fmt", "--all", "--", "--check"])?;
            let mut clippy = vec!["clippy", "--locked", "--workspace", "--all-targets"];
            if arguments.len() == 2 {
                clippy.push("--no-default-features");
            }
            clippy.extend(["--", "-D", "warnings"]);
            cargo(root, &clippy)?;
            println!("[PASS] Rust formatting and all-targets Clippy");
        }
        ["test"] => {
            verify_assets(root)?;
            // Windows locks this executable while it runs; the caller tests xtask separately.
            cargo(
                root,
                &[
                    "test",
                    "--locked",
                    "--workspace",
                    "--exclude",
                    "xtask",
                    "--all-targets",
                    "--no-default-features",
                ],
            )?;
            println!("[PASS] Rust application tests (desktop features disabled)");
        }
        _ => bail!("unknown command or option; use cargo xtask --help"),
    }
    Ok(())
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("[FAIL] {error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}
