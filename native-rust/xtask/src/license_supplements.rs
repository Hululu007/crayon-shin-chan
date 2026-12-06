use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::distribution::{hash_file, ordinary_file, relative};

const DIRECTORY: &str = "licenses/rust-supplements";
const REGISTRY: &str = "registry+https://github.com/rust-lang/crates.io-index";
const MAX_TEXT_BYTES: u64 = 10 * 1024 * 1024;

pub(super) struct Identity<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub license: &'a str,
    pub repository: Option<&'a str>,
    pub source: Option<&'a str>,
    pub crate_root: &'a Path,
}

pub(super) struct Supplement {
    pub manifest: PathBuf,
    pub files: Vec<(String, PathBuf)>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    packages: Vec<Package>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Package {
    name: String,
    version: String,
    license: String,
    repository: Option<String>,
    crate_checksum: String,
    vcs_commit: Option<String>,
    files: Vec<License>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct License {
    path: String,
    sha256: String,
    source: String,
}

#[derive(Deserialize)]
struct RegistryChecksum {
    package: String,
}

#[derive(Deserialize)]
struct Vcs {
    git: Git,
}

#[derive(Deserialize)]
struct Git {
    sha1: String,
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn text(path: &Path) -> Result<Vec<u8>> {
    ordinary_file(path)?;
    ensure!(
        fs::metadata(path)?.len() <= MAX_TEXT_BYTES,
        "supplement text is unexpectedly large"
    );
    let bytes =
        fs::read(path).with_context(|| format!("read supplement text {}", path.display()))?;
    ensure!(
        !bytes.contains(&0)
            && std::str::from_utf8(&bytes).is_ok_and(|text| !text.trim().is_empty()),
        "supplement files must be nonempty UTF-8 text without NUL"
    );
    Ok(bytes)
}

fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("inspect registry provenance path"),
    }
}

fn fixed_source(source: &str) -> Result<()> {
    let tail = source
        .strip_prefix("https://raw.githubusercontent.com/")
        .context("supplement source must be a fixed raw GitHub URL")?;
    ensure!(
        source.bytes().all(|byte| byte.is_ascii_graphic()) && !tail.contains(['%', '?', '#', '@']),
        "supplement source is not a canonical URL"
    );
    relative(tail)?;
    let parts: Vec<_> = tail.split('/').collect();
    ensure!(
        parts.len() >= 4 && hex(parts[2], 40),
        "supplement source must name a full Git commit"
    );
    ensure!(
        parts[..2].iter().all(|part| part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))),
        "invalid supplement source repository"
    );
    Ok(())
}

fn validate_manifest(manifest: &Manifest) -> Result<()> {
    ensure!(
        manifest.schema_version == 1,
        "unsupported license supplement schema"
    );
    let mut identities = BTreeSet::new();
    for package in &manifest.packages {
        let component = format!("{}-{}", package.name, package.version);
        relative(&component)?;
        ensure!(
            !package.name.is_empty()
                && !package.version.is_empty()
                && !component.contains('/')
                && !package.license.trim().is_empty()
                && package
                    .repository
                    .as_deref()
                    .is_none_or(|value| !value.trim().is_empty())
                && hex(&package.crate_checksum, 64)
                && package
                    .vcs_commit
                    .as_deref()
                    .is_none_or(|commit| hex(commit, 40)),
            "invalid license supplement identity"
        );
        ensure!(
            identities.insert((&package.name, &package.version)),
            "duplicate license supplement identity"
        );
        ensure!(
            !package.files.is_empty(),
            "license supplement has no license files"
        );
        let mut paths = BTreeSet::new();
        for file in &package.files {
            relative(&file.path)?;
            ensure!(
                !file.path.eq_ignore_ascii_case("manifest.json")
                    && paths.insert(file.path.to_lowercase())
                    && hex(&file.sha256, 64),
                "invalid or duplicate supplement license file"
            );
            fixed_source(&file.source)?;
        }
    }
    Ok(())
}

fn verify_registry(identity: &Identity<'_>, package: &Package) -> Result<()> {
    ensure!(
        identity.source == Some(REGISTRY),
        "license supplements require a locked crates.io dependency"
    );
    let component = format!("{}-{}", identity.name, identity.version);
    ensure!(
        identity
            .crate_root
            .file_name()
            .and_then(|name| name.to_str())
            == Some(component.as_str()),
        "registry crate directory differs from its package identity"
    );
    let checksum_file = identity.crate_root.join(".cargo-checksum.json");
    if exists(&checksum_file)? {
        let checksum: RegistryChecksum = serde_json::from_slice(&text(&checksum_file)?)
            .context("parse registry package checksum")?;
        ensure!(
            checksum.package == package.crate_checksum,
            "supplement crate checksum mismatch"
        );
    } else {
        // Cargo --locked --offline supplies the package identity/source. Some Cargo
        // caches omit checksum JSON; verify the original registry archive instead.
        let index = identity
            .crate_root
            .parent()
            .context("registry crate has no index directory")?;
        let src = index
            .parent()
            .context("registry crate has no source directory")?;
        ensure!(
            src.file_name().is_some_and(|name| name == "src"),
            "unexpected registry source layout"
        );
        let registry = src
            .parent()
            .context("registry crate has no registry directory")?;
        ensure!(
            registry.file_name().is_some_and(|name| name == "registry"),
            "unexpected registry cache layout"
        );
        let archive = registry
            .join("cache")
            .join(index.file_name().context("registry index has no name")?)
            .join(format!("{component}.crate"));
        ensure!(
            hash_file(&archive)? == package.crate_checksum,
            "supplement registry archive checksum mismatch"
        );
    }
    let vcs_file = identity.crate_root.join(".cargo_vcs_info.json");
    if let Some(commit) = &package.vcs_commit {
        let vcs: Vcs = serde_json::from_slice(&text(&vcs_file)?)
            .context("parse registry package Git provenance")?;
        ensure!(
            vcs.git.sha1 == *commit,
            "supplement crate Git commit mismatch"
        );
    } else {
        ensure!(
            !exists(&vcs_file)?,
            "supplement omits available crate Git provenance"
        );
    }
    Ok(())
}

pub(super) fn resolve(root: &Path, identity: Identity<'_>) -> Result<Supplement> {
    let directory = root.join(DIRECTORY);
    let manifest_path = directory.join("manifest.json");
    let manifest: Manifest = serde_json::from_slice(&text(&manifest_path)?)
        .context("parse license supplement manifest")?;
    validate_manifest(&manifest)?;
    let package = manifest
        .packages
        .iter()
        .find(|package| package.name == identity.name && package.version == identity.version)
        .with_context(|| {
            format!(
                "no pinned license supplement for {} {}",
                identity.name, identity.version
            )
        })?;
    ensure!(
        package.license == identity.license && package.repository.as_deref() == identity.repository,
        "supplement license/repository differs from locked Cargo metadata"
    );
    verify_registry(&identity, package)?;
    let mut files = Vec::new();
    for file in &package.files {
        let source = directory.join(&file.path);
        text(&source)?;
        ensure!(
            hash_file(&source)? == file.sha256,
            "supplement license SHA256 mismatch: {}",
            file.path
        );
        files.push((file.path.clone(), source));
    }
    Ok(Supplement {
        manifest: manifest_path,
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};

    const COMMIT: &str = "1111111111111111111111111111111111111111";

    struct Fixture {
        _temporary: tempfile::TempDir,
        root: PathBuf,
        crate_root: PathBuf,
        manifest: Value,
    }

    impl Fixture {
        fn new() -> Self {
            let temporary = tempfile::tempdir().unwrap();
            let root = temporary.path().canonicalize().unwrap();
            let crate_root = root.join("registry/src/index/example-1.2.3");
            fs::create_dir_all(&crate_root).unwrap();
            fs::write(crate_root.join("Cargo.toml"), "synthetic package").unwrap();
            fs::write(
                crate_root.join(".cargo_vcs_info.json"),
                serde_json::to_vec(&json!({"git": {"sha1": COMMIT}})).unwrap(),
            )
            .unwrap();
            let cache = root.join("registry/cache/index");
            fs::create_dir_all(&cache).unwrap();
            let archive = b"synthetic registry archive";
            fs::write(cache.join("example-1.2.3.crate"), archive).unwrap();
            let license = b"synthetic upstream license";
            let license_path = root.join(DIRECTORY).join("files/example/LICENSE");
            fs::create_dir_all(license_path.parent().unwrap()).unwrap();
            fs::write(license_path, license).unwrap();
            let manifest = json!({"schemaVersion": 1, "packages": [{
                "name": "example", "version": "1.2.3", "license": "MIT",
                "repository": "https://github.com/owner/repo",
                "crateChecksum": format!("{:x}", Sha256::digest(archive)),
                "vcsCommit": COMMIT, "files": [{"path": "files/example/LICENSE",
                    "sha256": format!("{:x}", Sha256::digest(license)),
                    "source": format!("https://raw.githubusercontent.com/owner/repo/{COMMIT}/LICENSE")}]}]});
            Self {
                _temporary: temporary,
                root,
                crate_root,
                manifest,
            }
        }

        fn identity(&self) -> Identity<'_> {
            Identity {
                name: "example",
                version: "1.2.3",
                license: "MIT",
                repository: Some("https://github.com/owner/repo"),
                source: Some(REGISTRY),
                crate_root: &self.crate_root,
            }
        }

        fn resolve(&self) -> Result<Supplement> {
            fs::write(
                self.root.join(DIRECTORY).join("manifest.json"),
                serde_json::to_vec(&self.manifest).unwrap(),
            )
            .unwrap();
            resolve(&self.root, self.identity())
        }
    }

    #[test]
    fn pinned_supplement_accepts_verified_archive_or_registry_checksum() {
        let fixture = Fixture::new();
        let supplement = fixture.resolve().unwrap();
        assert_eq!(supplement.files.len(), 1);
        assert_eq!(supplement.files[0].0, "files/example/LICENSE");
        assert!(supplement.manifest.ends_with("manifest.json"));
        fs::write(
            fixture.crate_root.join(".cargo-checksum.json"),
            serde_json::to_vec(
                &json!({"package": fixture.manifest["packages"][0]["crateChecksum"]}),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(fixture.resolve().is_ok());
    }

    #[test]
    fn standard_license_source_can_use_an_independently_pinned_repository() {
        let mut fixture = Fixture::new();
        fixture.manifest["packages"][0]["files"][0]["source"] = json!(
            "https://raw.githubusercontent.com/spdx/license-list-data/2222222222222222222222222222222222222222/text/MIT.txt"
        );
        assert!(fixture.resolve().is_ok());
    }

    #[test]
    fn unknown_identity_declaration_repository_and_registry_are_rejected() {
        for (field, value) in [
            ("name", "unknown"),
            ("version", "1.2.4"),
            ("license", "BSD-3-Clause"),
            ("repository", "https://github.com/other/repo"),
        ] {
            let mut fixture = Fixture::new();
            fixture.manifest["packages"][0][field] = json!(value);
            assert!(fixture.resolve().is_err(), "accepted changed {field}");
        }
        let fixture = Fixture::new();
        fixture.resolve().unwrap();
        let mut identity = fixture.identity();
        identity.source = Some("git+https://github.com/owner/repo");
        assert!(resolve(&fixture.root, identity).is_err());
    }

    #[test]
    fn checksum_and_commit_mismatches_never_fall_back() {
        let fixture = Fixture::new();
        fs::write(
            fixture.crate_root.join(".cargo-checksum.json"),
            serde_json::to_vec(&json!({"package": "0".repeat(64)})).unwrap(),
        )
        .unwrap();
        assert!(fixture.resolve().is_err());
        let fixture = Fixture::new();
        fs::write(
            fixture
                .root
                .join("registry/cache/index/example-1.2.3.crate"),
            b"tampered archive",
        )
        .unwrap();
        assert!(fixture.resolve().is_err());
        let fixture = Fixture::new();
        fs::write(
            fixture.crate_root.join(".cargo_vcs_info.json"),
            serde_json::to_vec(&json!({"git": {"sha1": "2".repeat(40)}})).unwrap(),
        )
        .unwrap();
        assert!(fixture.resolve().is_err());
    }

    #[test]
    fn unpinned_sources_unsafe_paths_duplicate_and_tampered_text_are_rejected() {
        for path in [
            "../LICENSE",
            "/LICENSE",
            "files/../LICENSE",
            "files\\LICENSE",
            "C:/LICENSE",
            "manifest.json",
            "files/CON",
        ] {
            let mut fixture = Fixture::new();
            fixture.manifest["packages"][0]["files"][0]["path"] = json!(path);
            assert!(fixture.resolve().is_err(), "accepted {path}");
        }
        for source in [
            "https://raw.githubusercontent.com/owner/repo/main/LICENSE".to_owned(),
            format!("https://raw.githubusercontent.com/owner/repo/{COMMIT}/LICENSE?raw=1"),
            format!("https://raw.githubusercontent.com/owner/repo/{COMMIT}/%2e%2e/LICENSE"),
            format!("http://raw.githubusercontent.com/owner/repo/{COMMIT}/LICENSE"),
        ] {
            let mut fixture = Fixture::new();
            fixture.manifest["packages"][0]["files"][0]["source"] = json!(source);
            assert!(fixture.resolve().is_err());
        }
        let fixture = Fixture::new();
        fs::write(
            fixture.root.join(DIRECTORY).join("files/example/LICENSE"),
            b"changed license",
        )
        .unwrap();
        assert!(fixture.resolve().is_err());
        for bytes in [b"bad\0license".as_slice(), &[0xff_u8]] {
            let mut fixture = Fixture::new();
            fs::write(
                fixture.root.join(DIRECTORY).join("files/example/LICENSE"),
                bytes,
            )
            .unwrap();
            fixture.manifest["packages"][0]["files"][0]["sha256"] =
                json!(format!("{:x}", Sha256::digest(bytes)));
            assert!(fixture.resolve().is_err());
        }
        let mut fixture = Fixture::new();
        let duplicate = fixture.manifest["packages"][0].clone();
        fixture.manifest["packages"]
            .as_array_mut()
            .unwrap()
            .push(duplicate);
        assert!(fixture.resolve().is_err());
    }

    #[test]
    fn absent_vcs_and_repository_are_supported_without_inventing_provenance() {
        let mut fixture = Fixture::new();
        fixture.manifest["packages"][0]["vcsCommit"] = Value::Null;
        assert!(fixture.resolve().is_err());
        fs::remove_file(fixture.crate_root.join(".cargo_vcs_info.json")).unwrap();
        fixture.manifest["packages"][0]["repository"] = Value::Null;
        fs::write(
            fixture.root.join(DIRECTORY).join("manifest.json"),
            serde_json::to_vec(&fixture.manifest).unwrap(),
        )
        .unwrap();
        let mut identity = fixture.identity();
        identity.repository = None;
        assert!(resolve(&fixture.root, identity).is_ok());
    }
}
