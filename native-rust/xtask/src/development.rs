use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Debug, Default, PartialEq)]
pub struct Options {
    release: bool,
    target: Option<String>,
    data_dir: Option<PathBuf>,
}

impl Options {
    pub fn parse(arguments: &[&str], run_desktop: bool) -> Result<Self> {
        let mut options = Self::default();
        let mut arguments = arguments.iter().copied();
        while let Some(argument) = arguments.next() {
            match argument {
                "--release" if !options.release => options.release = true,
                "--target" if options.target.is_none() => {
                    options.target = Some(option_value(&mut arguments, argument)?.to_owned());
                }
                "--data-dir" if run_desktop && options.data_dir.is_none() => {
                    options.data_dir = Some(PathBuf::from(option_value(&mut arguments, argument)?));
                }
                _ => bail!("unknown, repeated or unsupported build/run option: {argument}"),
            }
        }
        Ok(options)
    }

    fn cargo_arguments(&self) -> Vec<OsString> {
        let mut arguments: Vec<OsString> = [
            "build",
            "--locked",
            "--package",
            "crayon-rust",
            "--bin",
            "crayon-rust",
            "--message-format=json-render-diagnostics",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        if self.release {
            arguments.push("--release".into());
        }
        if let Some(target) = &self.target {
            arguments.extend([OsString::from("--target"), target.into()]);
        }
        arguments
    }
}

fn option_value<'a>(
    arguments: &mut impl Iterator<Item = &'a str>,
    option: &str,
) -> Result<&'a str> {
    arguments
        .next()
        .filter(|value| !value.is_empty() && !value.starts_with("--"))
        .with_context(|| format!("{option} requires a value"))
}

#[derive(Debug)]
struct Built {
    executable: PathBuf,
    target: String,
}

#[derive(Default)]
struct BuildMessages {
    artifacts: Vec<(String, PathBuf)>,
    targets: BTreeMap<String, String>,
}

impl BuildMessages {
    fn observe(&mut self, line: &str) -> Result<()> {
        let message: Value = serde_json::from_str(line).context("parse Cargo build event")?;
        match message["reason"].as_str() {
            Some("compiler-artifact")
                if message["target"]["name"] == "crayon-rust"
                    && message["target"]["kind"]
                        .as_array()
                        .is_some_and(|kinds| kinds.iter().any(|kind| kind == "bin")) =>
            {
                if let Some(executable) = message["executable"].as_str() {
                    let package = message["package_id"]
                        .as_str()
                        .context("desktop artifact has no package ID")?;
                    self.artifacts
                        .push((package.to_owned(), PathBuf::from(executable)));
                }
            }
            Some("build-script-executed") => {
                if let (Some(package), Some(variables)) =
                    (message["package_id"].as_str(), message["env"].as_array())
                {
                    for variable in variables {
                        if variable[0] == "CRAYON_BUILD_TARGET" {
                            let target = variable[1]
                                .as_str()
                                .filter(|target| !target.is_empty())
                                .context("empty desktop build target")?;
                            self.targets.insert(package.to_owned(), target.to_owned());
                        }
                    }
                }
            }
            Some("compiler-message") => {
                if let Some(rendered) = message["message"]["rendered"].as_str() {
                    eprint!("{rendered}");
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(mut self) -> Result<Built> {
        ensure!(
            self.artifacts.len() == 1,
            "expected one desktop executable from Cargo, received {}",
            self.artifacts.len()
        );
        let (package, executable) = self.artifacts.pop().expect("one artifact");
        let target = self
            .targets
            .remove(&package)
            .context("Cargo did not report the desktop build script's actual target")?;
        Ok(Built { executable, target })
    }
}

fn cargo(root: &Path) -> Command {
    let executable = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(executable);
    command.current_dir(root);
    command
}

fn build(root: &Path, options: &Options) -> Result<Built> {
    let mut child = cargo(root)
        .args(options.cargo_arguments())
        .stdout(Stdio::piped())
        .spawn()
        .context("start Cargo desktop build")?;
    let output = child.stdout.take().expect("piped Cargo output");
    let mut messages = BuildMessages::default();
    let read = (|| -> Result<()> {
        for line in BufReader::new(output).lines() {
            messages.observe(&line.context("read Cargo build output")?)?;
        }
        Ok(())
    })();
    if let Err(error) = read {
        // A malformed event must not leave the compiler running after this task fails.
        let _ = child.kill();
        child.wait().context("reap failed Cargo desktop build")?;
        return Err(error);
    }
    let status = child.wait().context("wait for Cargo desktop build")?;
    ensure!(status.success(), "Cargo desktop build failed: {status}");
    let built = messages.finish()?;
    ensure!(built.executable.is_file(), "Cargo executable is missing");
    Ok(built)
}

fn loader_architecture(target: &str) -> Result<Option<&'static str>> {
    if !target.contains("-windows-gnu") {
        return Ok(None);
    }
    let architecture = match target.split('-').next() {
        Some("x86_64") => "x64",
        Some("i386" | "i486" | "i586" | "i686") => "x86",
        Some("aarch64") => "arm64",
        _ => bail!("unsupported WebView2 architecture: {target}"),
    };
    Ok(Some(architecture))
}

fn copy_verified(source: &Path, destination: &Path) -> Result<()> {
    let expected = Sha256::digest(fs::read(source).context("read resolved WebView2 loader")?);
    fs::copy(source, destination).context("copy WebView2 loader beside the executable")?;
    let copied = Sha256::digest(fs::read(destination).context("read copied WebView2 loader")?);
    ensure!(
        expected == copied,
        "WebView2 loader SHA256 verification failed"
    );
    Ok(())
}

fn prepare_loader(root: &Path, built: &Built) -> Result<()> {
    let Some(architecture) = loader_architecture(&built.target)? else {
        return Ok(());
    };
    let output = cargo(root)
        .args([
            "metadata",
            "--locked",
            "--format-version",
            "1",
            "--filter-platform",
            &built.target,
        ])
        .output()
        .context("read resolved Cargo dependencies")?;
    ensure!(
        output.status.success(),
        "Cargo metadata failed: {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: Value = serde_json::from_slice(&output.stdout).context("parse Cargo metadata")?;
    let packages = metadata["packages"]
        .as_array()
        .context("Cargo metadata has no packages")?;
    let packages: Vec<_> = packages
        .iter()
        .filter(|package| package["name"] == "webview2-com-sys")
        .collect();
    ensure!(
        packages.len() == 1,
        "expected one resolved WebView2 package"
    );
    let manifest = packages[0]["manifest_path"]
        .as_str()
        .context("WebView2 package has no manifest path")?;
    let source = Path::new(manifest)
        .parent()
        .context("WebView2 package has no directory")?
        .join(architecture)
        .join("WebView2Loader.dll");
    let destination = built
        .executable
        .parent()
        .context("desktop executable has no directory")?
        .join("WebView2Loader.dll");
    copy_verified(&source, &destination)?;
    println!("[PASS] WebView2Loader.dll: {}", destination.display());
    Ok(())
}

pub fn build_and_run(root: &Path, options: &Options, run_desktop: bool) -> Result<()> {
    let built = build(root, options)?;
    prepare_loader(root, &built)?;
    println!("[PASS] Desktop executable: {}", built.executable.display());
    if run_desktop {
        let mut command = Command::new(&built.executable);
        if let Some(directory) = &options.data_dir {
            command.arg("--data-dir").arg(directory);
        }
        let status = command.status().context("start desktop executable")?;
        ensure!(status.success(), "desktop exited unsuccessfully: {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn build_and_run_options_keep_target_and_unicode_path_arguments_separate() {
        let options = Options::parse(
            &[
                "--release",
                "--target",
                "x86_64-pc-windows-gnu",
                "--data-dir",
                "隔离 数据",
            ],
            true,
        )
        .unwrap();
        assert!(options.release);
        assert_eq!(options.data_dir, Some(PathBuf::from("隔离 数据")));
        let arguments = options.cargo_arguments();
        assert_eq!(arguments.last().unwrap(), "x86_64-pc-windows-gnu");
        assert!(arguments.iter().any(|argument| argument == "--locked"));
        assert!(!arguments.iter().any(|argument| argument == "--data-dir"));
        assert_eq!(Options::parse(&[], false).unwrap(), Options::default());
    }

    #[test]
    fn invalid_or_duplicate_options_are_rejected_before_starting_cargo() {
        for arguments in [
            vec!["--release", "--release"],
            vec!["--target"],
            vec!["--target", ""],
            vec!["--target", "--release"],
            vec!["--target", "one", "--target", "two"],
            vec!["--data-dir"],
            vec!["--data-dir", "one", "--data-dir", "two"],
            vec!["--unknown"],
        ] {
            assert!(Options::parse(&arguments, true).is_err());
        }
        assert!(Options::parse(&["--data-dir", "data"], false).is_err());
    }

    fn artifact(package: &str, name: &str, kind: &str, path: Value) -> Value {
        json!({"reason":"compiler-artifact","package_id":package,
            "target":{"name":name,"kind":[kind]},"executable":path})
    }

    #[test]
    fn cargo_events_use_the_actual_artifact_path_and_matching_package_target() {
        let mut messages = BuildMessages::default();
        for event in [
            json!({"reason":"build-script-executed","package_id":"dependency",
                "env":[["CRAYON_BUILD_TARGET","wrong-target"]]}),
            artifact("app", "crayon_core", "lib", Value::Null),
            artifact("app", "crayon-rust", "bin", json!("自定义 输出/app.exe")),
            json!({"reason":"build-script-executed","package_id":"app",
                "env":[["CRAYON_BUILD_TARGET","x86_64-pc-windows-gnu"]]}),
            json!({"reason":"build-finished","success":true}),
        ] {
            messages.observe(&event.to_string()).unwrap();
        }
        let built = messages.finish().unwrap();
        assert_eq!(built.executable, PathBuf::from("自定义 输出/app.exe"));
        assert_eq!(built.target, "x86_64-pc-windows-gnu");
    }

    #[test]
    fn cargo_events_reject_missing_or_ambiguous_executables_and_missing_target() {
        assert!(BuildMessages::default().finish().is_err());
        let mut missing_target = BuildMessages::default();
        let event = artifact("app", "crayon-rust", "bin", json!("app.exe")).to_string();
        missing_target.observe(&event).unwrap();
        assert!(missing_target.finish().is_err());
        let mut ambiguous = BuildMessages::default();
        ambiguous.observe(&event).unwrap();
        ambiguous.observe(&event).unwrap();
        assert!(ambiguous.finish().is_err());
        assert!(BuildMessages::default().observe("not json").is_err());
    }

    #[test]
    fn gnu_loader_architecture_follows_the_actual_target() {
        for (target, expected) in [
            ("x86_64-pc-windows-msvc", None),
            ("x86_64-unknown-linux-gnu", None),
            ("x86_64-pc-windows-gnu", Some("x64")),
            ("i686-pc-windows-gnu", Some("x86")),
            ("aarch64-pc-windows-gnullvm", Some("arm64")),
        ] {
            assert_eq!(loader_architecture(target).unwrap(), expected);
        }
        assert!(loader_architecture("riscv64-pc-windows-gnu").is_err());
    }

    #[test]
    fn loader_copy_preserves_exact_bytes_and_reports_missing_source() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.dll");
        let destination = directory.path().join("WebView2Loader.dll");
        assert!(copy_verified(&source, &destination).is_err());
        fs::write(&source, b"pinned loader bytes").unwrap();
        copy_verified(&source, &destination).unwrap();
        assert_eq!(fs::read(destination).unwrap(), b"pinned loader bytes");
    }
}
