use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    components: Vec<Component>,
    files: Vec<Asset>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Component {
    name: String,
    version: String,
    license: String,
    source: String,
    license_files: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    path: String,
    component: String,
    bytes: u64,
    sha256: String,
}

fn relative_path(value: &str) -> Result<PathBuf> {
    ensure!(
        value.bytes().all(|byte| byte != 92 && byte != b':')
            && value
                .split('/')
                .all(|part| !part.is_empty() && part != "." && part != ".."),
        "asset paths must be normalized relative paths: {value}"
    );
    Ok(PathBuf::from(value))
}

fn list_files(root: &Path, directory: &Path, files: &mut BTreeSet<String>) -> Result<()> {
    for entry in fs::read_dir(directory).context("read asset directory")? {
        let entry = entry.context("read asset directory entry")?;
        let kind = entry.file_type().context("read asset entry type")?;
        let path = entry.path();
        ensure!(!kind.is_symlink(), "asset symlinks are not allowed");
        if kind.is_dir() {
            list_files(root, &path, files)?;
        } else if kind.is_file() {
            let relative = path
                .strip_prefix(root)?
                .to_str()
                .context("asset paths must be UTF-8")?
                .replace(char::from(92), "/");
            if relative != "manifest.json" {
                files.insert(relative);
            }
        } else {
            bail!("only ordinary asset files and directories are allowed");
        }
    }
    Ok(())
}

pub fn verify(root: &Path) -> Result<usize> {
    let metadata = fs::symlink_metadata(root).context("read native asset root")?;
    ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "native asset root must be an ordinary directory"
    );
    let mut actual_files = BTreeSet::new();
    list_files(root, root, &mut actual_files)?;
    let manifest: Manifest = serde_json::from_slice(
        &fs::read(root.join("manifest.json")).context("read native asset manifest")?,
    )
    .context("parse native asset manifest")?;
    ensure!(
        manifest.schema_version == 1,
        "unsupported asset manifest schema"
    );
    ensure!(
        !manifest.components.is_empty(),
        "no asset components declared"
    );
    ensure!(!manifest.files.is_empty(), "no asset files declared");

    let mut components = BTreeMap::new();
    for component in &manifest.components {
        ensure!(
            [
                &component.name,
                &component.version,
                &component.license,
                &component.source
            ]
            .iter()
            .all(|value| !value.trim().is_empty()),
            "asset component metadata is incomplete"
        );
        ensure!(
            !component.license_files.is_empty(),
            "asset component {} has no license files",
            component.name
        );
        ensure!(
            components
                .insert(component.name.as_str(), component)
                .is_none(),
            "duplicate asset component: {}",
            component.name
        );
    }
    let mut declared_files = BTreeMap::new();
    for asset in &manifest.files {
        let relative = relative_path(&asset.path)?;
        ensure!(asset.path != "manifest.json", "manifest cannot hash itself");
        ensure!(
            components.contains_key(asset.component.as_str()),
            "asset references an unknown component: {}",
            asset.path
        );
        ensure!(
            declared_files.insert(asset.path.as_str(), asset).is_none(),
            "duplicate asset path: {}",
            asset.path
        );
        ensure!(
            asset.sha256.len() == 64 && asset.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid asset SHA256: {}",
            asset.path
        );
        let bytes = fs::read(root.join(relative))
            .with_context(|| format!("read native asset {}", asset.path))?;
        ensure!(
            bytes.len() as u64 == asset.bytes,
            "native asset length mismatch: {}",
            asset.path
        );
        ensure!(
            format!("{:x}", Sha256::digest(&bytes)).eq_ignore_ascii_case(&asset.sha256),
            "native asset SHA256 mismatch: {}",
            asset.path
        );
    }
    for component in &manifest.components {
        for license in &component.license_files {
            relative_path(license)?;
            let asset = declared_files
                .get(license.as_str())
                .with_context(|| format!("untracked component license: {license}"))?;
            ensure!(
                asset.component == component.name,
                "license belongs to another component: {license}"
            );
        }
    }
    let expected_files: BTreeSet<_> = declared_files
        .keys()
        .map(|path| (*path).to_owned())
        .collect();
    ensure!(
        actual_files == expected_files,
        "unlisted or missing native assets: {:?}",
        actual_files
            .symmetric_difference(&expected_files)
            .collect::<Vec<_>>()
    );
    Ok(manifest.files.len())
}
