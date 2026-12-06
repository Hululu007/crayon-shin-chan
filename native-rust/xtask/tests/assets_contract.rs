use std::fs;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[path = "../src/assets.rs"]
mod assets;

fn fixture() -> (tempfile::TempDir, Value) {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("vendor/player")).unwrap();
    fs::create_dir_all(root.path().join("licenses/player")).unwrap();
    fs::write(root.path().join("vendor/player/player.js"), b"player bytes").unwrap();
    fs::write(
        root.path().join("licenses/player/LICENSE"),
        b"license bytes",
    )
    .unwrap();
    let manifest = json!({
        "schemaVersion": 1,
        "components": [{
            "name": "player", "version": "1.2.3", "license": "MIT",
            "source": "https://example.invalid/player/1.2.3",
            "licenseFiles": ["licenses/player/LICENSE"]
        }],
        "files": [
            {"path": "vendor/player/player.js", "component": "player",
             "bytes": 12, "sha256": format!("{:x}", Sha256::digest(b"player bytes"))},
            {"path": "licenses/player/LICENSE", "component": "player",
             "bytes": 13, "sha256": format!("{:x}", Sha256::digest(b"license bytes"))}
        ]
    });
    (root, manifest)
}

fn verify(root: &tempfile::TempDir, manifest: &Value) -> anyhow::Result<usize> {
    fs::write(
        root.path().join("manifest.json"),
        serde_json::to_vec(manifest).unwrap(),
    )
    .unwrap();
    assets::verify(root.path())
}

#[test]
fn verifies_exact_bytes_and_component_licenses() {
    let (root, manifest) = fixture();
    assert_eq!(verify(&root, &manifest).unwrap(), 2);
}

#[test]
fn rejects_modified_missing_and_unlisted_assets() {
    let (root, manifest) = fixture();
    fs::write(root.path().join("vendor/player/player.js"), b"mutant bytes").unwrap();
    assert!(
        verify(&root, &manifest)
            .unwrap_err()
            .to_string()
            .contains("SHA256")
    );
    fs::remove_file(root.path().join("vendor/player/player.js")).unwrap();
    assert!(verify(&root, &manifest).is_err());
    fs::write(root.path().join("vendor/player/player.js"), b"player bytes").unwrap();
    fs::write(root.path().join("vendor/player/extra.js"), b"unlisted").unwrap();
    assert!(
        verify(&root, &manifest)
            .unwrap_err()
            .to_string()
            .contains("unlisted")
    );
}

#[test]
fn rejects_manifest_traversal_duplicate_paths_and_missing_licenses() {
    let (root, mut manifest) = fixture();
    manifest["files"][0]["path"] = json!("../outside.js");
    assert!(verify(&root, &manifest).is_err());
    manifest["files"][0]["path"] = json!("vendor/player/player.js");
    let duplicate = manifest["files"][0].clone();
    manifest["files"].as_array_mut().unwrap().push(duplicate);
    assert!(verify(&root, &manifest).is_err());
    manifest["files"].as_array_mut().unwrap().pop();
    manifest["components"][0]["licenseFiles"] = json!([]);
    assert!(verify(&root, &manifest).is_err());
}

#[test]
fn checked_in_native_assets_pass_without_node_modules() {
    let native_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap();
    assert!(assets::verify(&native_root.join("assets")).unwrap() >= 10);
}
