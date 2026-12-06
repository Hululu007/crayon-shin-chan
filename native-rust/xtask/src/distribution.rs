use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const EXECUTABLE: &str = "crayon-rust.exe";
const LOADER: &str = "WebView2Loader.dll";
const CHECKSUMS: &str = "FILES.sha256";

#[derive(Debug, PartialEq)]
pub struct Options {
    executable: Option<PathBuf>,
    target: Option<String>,
    output: Option<PathBuf>,
    loader: Option<PathBuf>,
    directory: Option<PathBuf>,
}

impl Options {
    pub fn parse(arguments: &[&str]) -> Result<Self> {
        let mut values = BTreeMap::new();
        let mut arguments = arguments.iter().copied();
        while let Some(option) = arguments.next() {
            ensure!(
                ["--exe", "--target", "--output", "--loader", "--directory"].contains(&option),
                "unknown portable option: {option}"
            );
            let value = arguments
                .next()
                .filter(|value| !value.trim().is_empty() && !value.starts_with("--"))
                .with_context(|| format!("{option} requires a value"))?;
            ensure!(
                values.insert(option, value).is_none(),
                "repeated portable option: {option}"
            );
            if option != "--target" {
                validate_path(Path::new(value))?;
            }
        }
        let options = Self {
            executable: values.get("--exe").map(|value| PathBuf::from(*value)),
            target: values.get("--target").map(|value| (*value).to_owned()),
            output: values.get("--output").map(|value| PathBuf::from(*value)),
            loader: values.get("--loader").map(|value| PathBuf::from(*value)),
            directory: values.get("--directory").map(|value| PathBuf::from(*value)),
        };
        if options.directory.is_some() {
            ensure!(
                values.len() == 1,
                "--directory cannot be combined with package options"
            );
        } else {
            ensure!(
                options.executable.is_some() && options.output.is_some(),
                "package requires --exe, --target and --output"
            );
            let target = options
                .target
                .as_deref()
                .context("package requires --target")?;
            let dynamic = dynamic_loader(target)?;
            ensure!(
                dynamic == options.loader.is_some(),
                "GNU requires --loader; MSVC uses its static loader"
            );
        }
        Ok(options)
    }
}

#[derive(Debug)]
pub struct Summary {
    pub directory: PathBuf,
    pub version: String,
    pub files: usize,
}

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    resolve: Resolve,
}

#[derive(Deserialize)]
struct Package {
    id: String,
    name: String,
    version: String,
    manifest_path: PathBuf,
    license: Option<String>,
    license_file: Option<PathBuf>,
    repository: Option<String>,
    source: Option<String>,
    #[serde(default)]
    authors: Vec<String>,
}

#[derive(Deserialize)]
struct Resolve {
    nodes: Vec<Node>,
}

#[derive(Deserialize)]
struct Node {
    id: String,
    deps: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    pkg: String,
    dep_kinds: Vec<DependencyKind>,
}

#[derive(Deserialize)]
struct DependencyKind {
    kind: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Assets {
    components: Vec<AssetComponent>,
    files: Vec<AssetFile>,
}

#[derive(Deserialize)]
struct AssetComponent {
    name: String,
    version: String,
    license: String,
    source: String,
}

#[derive(Deserialize)]
struct AssetFile {
    path: String,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Version {
    schema_version: u32,
    version: String,
    runtime: String,
    architecture: String,
    target: String,
    executable: String,
    spider: bool,
    embedded_assets: bool,
}

enum Content {
    File(PathBuf),
    Bytes(Vec<u8>),
}

impl Content {
    fn hash(&self) -> Result<String> {
        match self {
            Self::File(path) => hash_file(path),
            Self::Bytes(bytes) => Ok(format!("{:x}", Sha256::digest(bytes))),
        }
    }
}

struct Plan {
    version: Version,
    files: BTreeMap<String, Content>,
    loader: Option<PathBuf>,
}

fn dynamic_loader(target: &str) -> Result<bool> {
    match target {
        "x86_64-pc-windows-gnu" => Ok(true),
        "x86_64-pc-windows-msvc" => Ok(false),
        _ => bail!("portable distribution supports Windows x64 GNU/MSVC only: {target}"),
    }
}

fn validate_path(path: &Path) -> Result<()> {
    ensure!(
        !path.as_os_str().is_empty()
            && !path.to_string_lossy().chars().any(char::is_control)
            && !path
                .components()
                .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
            && (!path.has_root() || path.is_absolute()),
        "paths must be nonempty, normalized, and cannot traverse parents: {}",
        path.display()
    );
    for part in path.components() {
        if let Component::Normal(name) = part {
            let name = name.to_str().context("portable paths must be UTF-8")?;
            let stem = name
                .split('.')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            ensure!(
                !name.contains([':', '\\', '<', '>', '"', '|', '?', '*'])
                    && !name.ends_with(['.', ' '])
                    && !["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
                    && !((stem.starts_with("COM") || stem.starts_with("LPT"))
                        && stem.len() == 4
                        && matches!(stem.as_bytes()[3], b'1'..=b'9')),
                "invalid Windows path component: {name}"
            );
        }
    }
    ensure!(
        path.is_absolute()
            || !path
                .components()
                .any(|part| matches!(part, Component::Prefix(_))),
        "drive-relative paths are not allowed"
    );
    Ok(())
}

pub(super) fn relative(path: &str) -> Result<()> {
    ensure!(
        !path.starts_with('/') && !path.contains('\\'),
        "payload paths must use relative forward slashes"
    );
    ensure!(
        path.split('/')
            .all(|part| !part.is_empty() && part != "." && part != ".."),
        "invalid relative payload path: {path}"
    );
    validate_path(Path::new(path))?;
    ensure!(!Path::new(path).is_absolute(), "absolute payload path");
    Ok(())
}

fn reparse(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn inspect_path(path: &Path) -> Result<()> {
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) => ensure!(
                !reparse(&metadata),
                "symlinks/junctions are not allowed: {}",
                ancestor.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("inspect portable path"),
        }
    }
    Ok(())
}

fn resolve(root: &Path, path: &Path) -> Result<PathBuf> {
    validate_path(path)?;
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        root.join(path)
    };
    inspect_path(&path)?;
    let mut ancestor = path.as_path();
    let mut missing = Vec::new();
    while !ancestor.exists() {
        missing.push(
            ancestor
                .file_name()
                .context("path has no existing ancestor")?
                .to_owned(),
        );
        ancestor = ancestor.parent().context("path has no existing parent")?;
    }
    let mut resolved = ancestor.canonicalize()?;
    for name in missing.into_iter().rev() {
        resolved.push(name);
    }
    Ok(resolved)
}

pub(super) fn ordinary_file(path: &Path) -> Result<()> {
    inspect_path(path)?;
    ensure!(
        fs::symlink_metadata(path)?.is_file(),
        "expected an ordinary file: {}",
        path.display()
    );
    Ok(())
}

fn workspace(root: &Path) -> Result<PathBuf> {
    inspect_path(root)?;
    let root = root
        .canonicalize()
        .context("resolve native Rust workspace")?;
    ensure!(root.is_dir(), "workspace is not a directory");
    ordinary_file(&root.join("Cargo.toml"))?;
    Ok(root)
}

fn metadata(root: &Path, target: &str) -> Result<Metadata> {
    dynamic_loader(target)?;
    let output = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--format-version",
            "1",
            "--filter-platform",
            target,
        ])
        .current_dir(root)
        .output()
        .context("read offline Cargo distribution metadata")?;
    ensure!(
        output.status.success(),
        "Cargo metadata failed: {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).context("parse Cargo distribution metadata")
}

pub(super) fn hash_file(path: &Path) -> Result<String> {
    ordinary_file(path)?;
    let mut file = fs::File::open(path).with_context(|| format!("read {}", path.display()))?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn inspect_pe(path: &Path, dll: bool) -> Result<()> {
    ordinary_file(path)?;
    let mut file = fs::File::open(path)?;
    let mut dos = [0; 64];
    file.read_exact(&mut dos)
        .context("read Windows executable DOS header")?;
    ensure!(
        &dos[..2] == b"MZ",
        "not a Windows PE file: {}",
        path.display()
    );
    let offset = u32::from_le_bytes(dos[60..64].try_into().expect("four bytes")) as u64;
    ensure!(
        offset >= 64 && offset <= file.metadata()?.len().saturating_sub(26),
        "invalid PE header offset"
    );
    file.seek(SeekFrom::Start(offset))?;
    let mut pe = [0; 26];
    file.read_exact(&mut pe)?;
    let flags = u16::from_le_bytes([pe[22], pe[23]]);
    ensure!(
        &pe[..4] == b"PE\0\0" && pe[4..6] == [0x64, 0x86] && pe[24..26] == [0x0b, 0x02],
        "expected a Windows x64 PE32+ image"
    );
    ensure!(
        flags & 2 != 0 && (flags & 0x2000 != 0) == dll,
        "incorrect PE executable/DLL kind"
    );
    Ok(())
}

fn insert(files: &mut BTreeMap<String, Content>, path: String, content: Content) -> Result<()> {
    relative(&path)?;
    ensure!(
        !files
            .keys()
            .any(|existing| existing.eq_ignore_ascii_case(&path)),
        "duplicate portable path: {path}"
    );
    files.insert(path, content);
    Ok(())
}

fn license_name(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    ["LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

fn plan(root: &Path, target: &str, metadata: &Metadata) -> Result<Plan> {
    let dynamic = dynamic_loader(target)?;
    let app_manifest = root.join("Cargo.toml").canonicalize()?;
    let apps: Vec<_> = metadata
        .packages
        .iter()
        .filter(|package| {
            package.name == "crayon-rust"
                && package
                    .manifest_path
                    .canonicalize()
                    .is_ok_and(|path| path == app_manifest)
        })
        .collect();
    ensure!(
        apps.len() == 1,
        "Cargo metadata must identify this native Cargo.toml exactly once"
    );
    let app = apps[0];
    ensure!(
        !app.version.is_empty()
            && app.version.len() <= 128
            && app
                .version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-+".contains(&byte)),
        "invalid Cargo package version"
    );
    let packages: BTreeMap<_, _> = metadata
        .packages
        .iter()
        .map(|package| (package.id.as_str(), package))
        .collect();
    let nodes: BTreeMap<_, _> = metadata
        .resolve
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();
    ensure!(
        packages.len() == metadata.packages.len() && nodes.len() == metadata.resolve.nodes.len(),
        "duplicate Cargo package/node IDs"
    );
    let mut selected = BTreeSet::new();
    let mut pending = vec![app.id.as_str()];
    while let Some(id) = pending.pop() {
        if !selected.insert(id) {
            continue;
        }
        ensure!(
            packages.contains_key(id),
            "resolved package is missing from Cargo metadata"
        );
        for dependency in &nodes
            .get(id)
            .context("resolved package has no dependency node")?
            .deps
        {
            ensure!(
                !dependency.dep_kinds.is_empty(),
                "dependency kinds are missing"
            );
            ensure!(
                dependency
                    .dep_kinds
                    .iter()
                    .all(|kind| matches!(kind.kind.as_deref(), None | Some("dev" | "build"))),
                "unknown Cargo dependency kind"
            );
            if dependency
                .dep_kinds
                .iter()
                .any(|kind| kind.kind.as_deref() != Some("dev"))
            {
                pending.push(dependency.pkg.as_str());
            }
        }
    }
    crate::assets::verify(&root.join("assets"))?;
    let asset_manifest = root.join("assets/manifest.json");
    let assets: Assets = serde_json::from_slice(&fs::read(&asset_manifest)?)?;
    ensure!(
        assets
            .components
            .iter()
            .any(|component| component.name == app.name && component.version == app.version),
        "embedded application asset version differs from Cargo.toml"
    );
    let mut files = BTreeMap::new();
    for asset in &assets.files {
        if asset.path.starts_with("licenses/") {
            insert(
                &mut files,
                asset.path.clone(),
                Content::File(root.join("assets").join(&asset.path)),
            )?;
        }
    }
    for (destination, source) in [
        ("LICENSE", "assets/licenses/crayon-rust/LICENSE"),
        ("icon.ico", "assets/icons/icon.ico"),
        ("ASSETS.json", "assets/manifest.json"),
    ] {
        insert(
            &mut files,
            destination.into(),
            Content::File(root.join(source)),
        )?;
    }
    let mut notices = String::from(
        "Crayon Shin Chan native Rust portable distribution.\nMicrosoft Edge WebView2 Runtime is a separately installed system requirement.\nPlayer scripts, styles and presets are embedded in crayon-rust.exe.\nNo Java, Node, Electron, external player, generic remote parser or user data is bundled.\n\nEmbedded components:\n",
    );
    for component in &assets.components {
        notices.push_str(&format!(
            "{} {} | {} | {}\n",
            component.name, component.version, component.license, component.source
        ));
    }
    notices.push_str("\nRust normal/build dependencies (offline Cargo metadata):\n");
    let mut loader = None;
    let mut supplement_sources = BTreeMap::new();
    for id in selected {
        let package = packages[id];
        if id == app.id {
            continue;
        }
        let crate_root = package
            .manifest_path
            .parent()
            .context("crate manifest has no parent")?
            .canonicalize()
            .context("resolve crate license directory")?;
        ordinary_file(&package.manifest_path)?;
        let component = format!("{}-{}", package.name, package.version);
        relative(&component)?;
        ensure!(!component.contains('/'), "invalid Cargo component name");
        let license = package
            .license
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                package
                    .license_file
                    .as_ref()
                    .map(|_| "see bundled license file")
            })
            .context("Rust dependency has no license declaration")?;
        notices.push_str(&format!(
            "{} {} | {} | {}\n",
            package.name,
            package.version,
            license,
            package
                .repository
                .as_deref()
                .unwrap_or("repository not declared")
        ));
        if !package.authors.is_empty() {
            notices.push_str(&format!("Authors: {}\n", package.authors.join("; ")));
        }
        if package.source.as_deref()
            == Some("registry+https://github.com/rust-lang/crates.io-index")
        {
            notices.push_str(&format!(
                "Source archive: https://static.crates.io/crates/{}/{}-{}.crate\n",
                package.name, package.name, package.version
            ));
        }
        let mut licenses = BTreeSet::new();
        for entry in fs::read_dir(&crate_root)? {
            let entry = entry?;
            if entry.file_type()?.is_file() && license_name(&entry.file_name().to_string_lossy()) {
                licenses.insert(entry.path());
            }
        }
        if let Some(declared) = &package.license_file {
            let declared = resolve(&crate_root, declared)?;
            ensure!(
                declared.starts_with(&crate_root),
                "declared crate license escapes its crate"
            );
            licenses.insert(declared);
        }
        if licenses.is_empty() {
            let supplement = crate::license_supplements::resolve(
                root,
                crate::license_supplements::Identity {
                    name: &package.name,
                    version: &package.version,
                    license,
                    repository: package.repository.as_deref(),
                    source: package.source.as_deref(),
                    crate_root: &crate_root,
                },
            )
            .with_context(|| {
                format!(
                    "Rust dependency {} {} has no local license/notice file or verified supplement",
                    package.name, package.version
                )
            })?;
            supplement_sources.insert("manifest.json".to_owned(), supplement.manifest);
            for (name, source) in supplement.files {
                if let Some(previous) = supplement_sources.insert(name, source.clone()) {
                    ensure!(previous == source, "conflicting supplement license sources");
                }
            }
        }
        for source in licenses {
            ordinary_file(&source)?;
            ensure!(
                fs::metadata(&source)?.len() <= 10 * 1024 * 1024,
                "crate license file is unexpectedly large"
            );
            let bytes = fs::read(&source)?;
            ensure!(
                !bytes.contains(&0) && std::str::from_utf8(&bytes).is_ok(),
                "crate licenses must be UTF-8 text, never runtime binaries"
            );
            let name = source
                .strip_prefix(&crate_root)?
                .to_str()
                .context("license path must be UTF-8")?
                .replace('\\', "/");
            insert(
                &mut files,
                format!("licenses/rust/{component}/{name}"),
                Content::File(source),
            )?;
        }
        if dynamic && package.name == "webview2-com-sys" {
            ensure!(loader.is_none(), "ambiguous locked WebView2 loader");
            loader = Some(crate_root.join("x64").join(LOADER));
        }
    }
    for (name, source) in supplement_sources {
        insert(
            &mut files,
            format!("licenses/rust-supplements/{name}"),
            Content::File(source),
        )?;
    }
    ensure!(
        !dynamic || loader.is_some(),
        "GNU distribution has no resolved WebView2 loader"
    );
    let version = Version {
        schema_version: 1,
        version: app.version.clone(),
        runtime: "rust-webview2".into(),
        architecture: "x64".into(),
        target: target.into(),
        executable: EXECUTABLE.into(),
        spider: false,
        embedded_assets: true,
    };
    insert(
        &mut files,
        "THIRD-PARTY-NOTICES.txt".into(),
        Content::Bytes(notices.into_bytes()),
    )?;
    insert(
        &mut files,
        "version.json".into(),
        Content::Bytes(serde_json::to_vec_pretty(&version)?),
    )?;
    Ok(Plan {
        version,
        files,
        loader,
    })
}

pub fn package(root: &Path, options: &Options) -> Result<Summary> {
    ensure!(
        options.directory.is_none(),
        "package does not accept --directory"
    );
    let root = workspace(root)?;
    let target = options
        .target
        .as_deref()
        .context("package requires --target")?;
    let metadata = metadata(&root, target)?;
    package_with_metadata(&root, options, &metadata)
}

fn package_with_metadata(root: &Path, options: &Options, metadata: &Metadata) -> Result<Summary> {
    let target = options
        .target
        .as_deref()
        .context("package requires --target")?;
    let output = resolve(
        root,
        options
            .output
            .as_deref()
            .context("package requires --output")?,
    )?;
    ensure!(
        output.starts_with(root.join("target")) && output != root.join("target"),
        "portable output must be below native-rust/target"
    );
    if output.exists() {
        ensure!(
            output.is_dir() && fs::read_dir(&output)?.next().is_none(),
            "refusing to overwrite a nonempty portable directory"
        );
    }
    let executable = resolve(
        root,
        options
            .executable
            .as_deref()
            .context("package requires --exe")?,
    )?;
    ensure!(
        executable.starts_with(root.join("target"))
            && executable
                .file_name()
                .is_some_and(|name| name == EXECUTABLE),
        "--exe must identify crayon-rust.exe below native-rust/target"
    );
    inspect_pe(&executable, false)?;
    let mut plan = plan(root, target, metadata)?;
    insert(
        &mut plan.files,
        EXECUTABLE.into(),
        Content::File(executable),
    )?;
    if let Some(expected) = &plan.loader {
        let supplied = resolve(
            root,
            options.loader.as_deref().context("GNU requires --loader")?,
        )?;
        ordinary_file(expected)?;
        ensure!(
            supplied.canonicalize()? == expected.canonicalize()?,
            "--loader must be the matching locked Cargo dependency loader"
        );
        inspect_pe(&supplied, true)?;
        insert(&mut plan.files, LOADER.into(), Content::File(supplied))?;
    } else {
        ensure!(
            options.loader.is_none(),
            "MSVC does not distribute a dynamic loader"
        );
    }
    let mut checksums = String::new();
    for (name, content) in &plan.files {
        checksums.push_str(&format!("{}  {name}\n", content.hash()?));
    }
    // All source validation happens before creating output; failures never remove user paths.
    fs::create_dir_all(&output).context("create empty portable directory")?;
    for (name, content) in &plan.files {
        let destination = output.join(name);
        fs::create_dir_all(destination.parent().context("payload file has no parent")?)?;
        inspect_path(&destination)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&destination)
            .with_context(|| format!("create portable file {name}"))?;
        match content {
            Content::Bytes(bytes) => file.write_all(bytes)?,
            Content::File(source) => {
                ordinary_file(source)?;
                std::io::copy(&mut fs::File::open(source)?, &mut file)?;
            }
        }
        file.sync_all()?;
    }
    let mut manifest = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output.join(CHECKSUMS))?;
    manifest.write_all(checksums.as_bytes())?;
    manifest.sync_all()?;
    verify_with_metadata(root, &output, metadata)
}

fn list_files(
    root: &Path,
    directory: &Path,
    files: &mut BTreeSet<String>,
    directories: &mut BTreeSet<String>,
) -> Result<()> {
    inspect_path(directory)?;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            !reparse(&metadata),
            "portable symlinks/junctions are forbidden"
        );
        let name = path
            .strip_prefix(root)?
            .to_str()
            .context("payload path must be UTF-8")?
            .replace('\\', "/");
        relative(&name)?;
        if metadata.is_dir() {
            directories.insert(name);
            list_files(root, &path, files, directories)?;
        } else {
            ensure!(
                metadata.is_file(),
                "only ordinary payload files are allowed"
            );
            files.insert(name);
        }
    }
    Ok(())
}

pub fn verify(root: &Path, options: &Options) -> Result<Summary> {
    let root = workspace(root)?;
    let directory = resolve(
        &root,
        options
            .directory
            .as_deref()
            .context("verify requires --directory")?,
    )?;
    let version = read_version(&directory)?;
    let metadata = metadata(&root, &version.target)?;
    verify_with_metadata(&root, &directory, &metadata)
}

fn read_version(directory: &Path) -> Result<Version> {
    ordinary_file(&directory.join("version.json"))?;
    serde_json::from_slice(&fs::read(directory.join("version.json"))?)
        .context("parse portable version.json")
}

fn verify_with_metadata(root: &Path, directory: &Path, metadata: &Metadata) -> Result<Summary> {
    inspect_path(directory)?;
    ensure!(
        directory.is_dir(),
        "portable path must be an ordinary directory"
    );
    let version = read_version(directory)?;
    let plan = plan(root, &version.target, metadata)?;
    ensure!(
        version == plan.version,
        "portable version/runtime does not match native Cargo.toml"
    );
    let mut expected: BTreeSet<_> = plan.files.keys().cloned().collect();
    expected.insert(EXECUTABLE.into());
    expected.insert(CHECKSUMS.into());
    inspect_pe(&directory.join(EXECUTABLE), false)?;
    if plan.loader.is_some() {
        expected.insert(LOADER.into());
        inspect_pe(&directory.join(LOADER), true)?;
    }
    let mut actual = BTreeSet::new();
    let mut directories = BTreeSet::new();
    list_files(directory, directory, &mut actual, &mut directories)?;
    ensure!(
        actual == expected,
        "portable directory has missing or unlisted files: {:?}",
        actual.symmetric_difference(&expected).collect::<Vec<_>>()
    );
    let expected_directories: BTreeSet<_> = expected
        .iter()
        .flat_map(|name| {
            let mut parents = Vec::new();
            let mut prefix = String::new();
            for part in name.split('/').take(name.split('/').count() - 1) {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(part);
                parents.push(prefix.clone());
            }
            parents
        })
        .collect();
    ensure!(
        directories == expected_directories,
        "portable directory has unexpected directories (including user data)"
    );
    let mut hashed = BTreeSet::new();
    for line in fs::read_to_string(directory.join(CHECKSUMS))?.lines() {
        let (hash, name) = line.split_once("  ").context("invalid FILES.sha256 line")?;
        relative(name)?;
        ensure!(
            hash.len() == 64
                && hash
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "invalid SHA256 digest"
        );
        ensure!(
            name != CHECKSUMS && expected.contains(name) && hashed.insert(name.to_owned()),
            "unlisted/duplicate checksum path"
        );
        ensure!(
            hash_file(&directory.join(name))? == hash,
            "portable SHA256 mismatch: {name}"
        );
    }
    expected.remove(CHECKSUMS);
    ensure!(
        hashed == expected,
        "portable files are missing from FILES.sha256"
    );
    for (name, source) in &plan.files {
        ensure!(
            hash_file(&directory.join(name))? == source.hash()?,
            "portable support file differs from its verified source: {name}"
        );
    }
    if let Some(loader) = plan.loader {
        ensure!(
            hash_file(&directory.join(LOADER))? == hash_file(&loader)?,
            "portable loader differs from locked Cargo dependency"
        );
    }
    Ok(Summary {
        directory: directory.to_owned(),
        version: version.version,
        files: actual.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Fixture {
        _temporary: tempfile::TempDir,
        root: PathBuf,
        metadata: Metadata,
        options: Options,
    }

    fn pe(dll: bool) -> Vec<u8> {
        let mut bytes = vec![0; 128];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[60..64].copy_from_slice(&64_u32.to_le_bytes());
        bytes[64..68].copy_from_slice(b"PE\0\0");
        bytes[68..70].copy_from_slice(&0x8664_u16.to_le_bytes());
        bytes[86..88].copy_from_slice(&(if dll { 0x2002_u16 } else { 2_u16 }).to_le_bytes());
        bytes[88..90].copy_from_slice(&0x020b_u16.to_le_bytes());
        bytes
    }

    fn fixture(gnu: bool) -> Fixture {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"crayon-rust\"\nversion = \"1.2.3\"\n",
        )
        .unwrap();
        let mut entries = Vec::new();
        for (name, bytes) in [
            ("icons/icon.ico", b"icon".as_slice()),
            (
                "licenses/crayon-rust/LICENSE",
                b"project MIT license".as_slice(),
            ),
            ("vendor/player.js", b"embedded player".as_slice()),
        ] {
            let path = root.join("assets").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
            entries.push(json!({"path": name, "component": "crayon-rust", "bytes": bytes.len(), "sha256": format!("{:x}", Sha256::digest(bytes))}));
        }
        fs::write(root.join("assets/manifest.json"), serde_json::to_vec(&json!({
            "schemaVersion": 1, "components": [{"name": "crayon-rust", "version": "1.2.3", "license": "MIT", "source": "https://example.invalid/native", "licenseFiles": ["licenses/crayon-rust/LICENSE"]}], "files": entries
        })).unwrap()).unwrap();
        let dependency = root.join("target/dependencies/webview2-com-sys");
        fs::create_dir_all(dependency.join("x64")).unwrap();
        fs::write(dependency.join("Cargo.toml"), "dependency manifest").unwrap();
        fs::write(dependency.join("LICENSE-MIT"), b"dependency MIT license").unwrap();
        fs::write(dependency.join("x64").join(LOADER), pe(true)).unwrap();
        fs::create_dir_all(root.join("target/release")).unwrap();
        fs::write(root.join("target/release").join(EXECUTABLE), pe(false)).unwrap();
        let metadata: Metadata = serde_json::from_value(json!({
            "packages": [
                {"id": "app", "name": "crayon-rust", "version": "1.2.3", "manifest_path": root.join("Cargo.toml"), "license": "MIT", "license_file": null, "repository": null},
                {"id": "loader", "name": "webview2-com-sys", "version": "0.38.2", "manifest_path": dependency.join("Cargo.toml"), "license": "MIT", "license_file": null, "repository": "https://example.invalid/loader"}
            ],
            "resolve": {"nodes": [
                {"id": "app", "deps": [{"pkg": "loader", "dep_kinds": [{"kind": null}]}, {"pkg": "unavailable-dev-only", "dep_kinds": [{"kind": "dev"}]}]},
                {"id": "loader", "deps": []}
            ]}
        })).unwrap();
        let target = if gnu {
            "x86_64-pc-windows-gnu"
        } else {
            "x86_64-pc-windows-msvc"
        };
        let mut arguments = vec![
            "--exe",
            "target/release/crayon-rust.exe",
            "--target",
            target,
            "--output",
            "target/portable 合同",
        ];
        if gnu {
            arguments.extend([
                "--loader",
                "target/dependencies/webview2-com-sys/x64/WebView2Loader.dll",
            ]);
        }
        let options = Options::parse(&arguments).unwrap();
        Fixture {
            _temporary: temporary,
            root,
            metadata,
            options,
        }
    }

    fn assemble(fixture: &Fixture) -> Summary {
        package_with_metadata(&fixture.root, &fixture.options, &fixture.metadata).unwrap()
    }

    fn rewrite_checksums(directory: &Path) {
        let mut files = BTreeSet::new();
        list_files(directory, directory, &mut files, &mut BTreeSet::new()).unwrap();
        files.remove(CHECKSUMS);
        let manifest: String = files
            .into_iter()
            .map(|name| format!("{}  {name}\n", hash_file(&directory.join(&name)).unwrap()))
            .collect();
        fs::write(directory.join(CHECKSUMS), manifest).unwrap();
    }

    #[test]
    fn option_contract_rejects_incomplete_duplicate_unsafe_and_mixed_modes() {
        for arguments in [
            vec![],
            vec!["--target"],
            vec!["--directory", ".."],
            vec!["--directory", "data:secret"],
            vec!["--directory", "CON.txt"],
            vec!["--directory", "a", "--directory", "b"],
            vec!["--directory", "a", "--exe", "app.exe"],
            vec!["--unknown", "a"],
        ] {
            assert!(
                Options::parse(&arguments).is_err(),
                "accepted {arguments:?}"
            );
        }
        assert!(Options::parse(&["--directory", "target/portable 合同"]).is_ok());
        assert!(dynamic_loader("x86_64-unknown-linux-gnu").is_err());
        assert!(dynamic_loader("aarch64-pc-windows-msvc").is_err());
    }

    #[test]
    fn assembles_exact_rust_only_payload_for_gnu_and_msvc_and_verifies_it() {
        for gnu in [false, true] {
            let fixture = fixture(gnu);
            let summary = assemble(&fixture);
            assert_eq!(summary.version, "1.2.3");
            assert_eq!(summary.directory.join(LOADER).is_file(), gnu);
            assert!(!summary.directory.join("vendor").exists());
            assert!(!summary.directory.join("spider-host").exists());
            assert!(!summary.directory.join("data").exists());
            assert!(
                summary
                    .directory
                    .join("licenses/rust/webview2-com-sys-0.38.2/LICENSE-MIT")
                    .is_file()
            );
            assert_eq!(
                verify_with_metadata(&fixture.root, &summary.directory, &fixture.metadata)
                    .unwrap()
                    .files,
                summary.files
            );
            let version = read_version(&summary.directory).unwrap();
            assert!(!version.spider && version.embedded_assets);
        }
    }

    #[test]
    fn verified_supplement_manifest_and_license_are_part_of_the_portable_contract() {
        let mut fixture = fixture(false);
        let dependency = fixture
            .root
            .join("registry/src/index/webview2-com-sys-0.38.2");
        fs::create_dir_all(&dependency).unwrap();
        fs::write(dependency.join("Cargo.toml"), "dependency manifest").unwrap();
        let package = fixture
            .metadata
            .packages
            .iter_mut()
            .find(|package| package.name == "webview2-com-sys")
            .unwrap();
        package.manifest_path = dependency.join("Cargo.toml");
        package.source = Some("registry+https://github.com/rust-lang/crates.io-index".into());
        package.authors = vec!["Example upstream author".into()];
        let archive = b"synthetic locked registry archive";
        let cache = fixture.root.join("registry/cache/index");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("webview2-com-sys-0.38.2.crate"), archive).unwrap();
        let supplement = fixture.root.join("licenses/rust-supplements");
        let license = b"supplemented upstream MIT license";
        fs::create_dir_all(supplement.join("files/example")).unwrap();
        fs::write(supplement.join("files/example/LICENSE"), license).unwrap();
        fs::write(
            supplement.join("manifest.json"),
            serde_json::to_vec(&json!({
                "schemaVersion": 1, "packages": [{
                    "name": "webview2-com-sys", "version": "0.38.2", "license": "MIT",
                    "repository": "https://example.invalid/loader", "vcsCommit": null,
                    "crateChecksum": format!("{:x}", Sha256::digest(archive)),
                    "files": [{"path": "files/example/LICENSE",
                        "sha256": format!("{:x}", Sha256::digest(license)),
                        "source": "https://raw.githubusercontent.com/owner/repo/1111111111111111111111111111111111111111/LICENSE"}]
                }]
            })).unwrap(),
        ).unwrap();
        let summary = assemble(&fixture);
        let payload_license = summary
            .directory
            .join("licenses/rust-supplements/files/example/LICENSE");
        assert_eq!(fs::read(&payload_license).unwrap(), license);
        assert!(
            summary
                .directory
                .join("licenses/rust-supplements/manifest.json")
                .is_file()
        );
        let notices =
            fs::read_to_string(summary.directory.join("THIRD-PARTY-NOTICES.txt")).unwrap();
        assert!(notices.contains("Authors: Example upstream author\n"));
        assert!(notices.contains(
            "Source archive: https://static.crates.io/crates/webview2-com-sys/webview2-com-sys-0.38.2.crate\n"
        ));
        fs::write(&payload_license, b"tampered license").unwrap();
        rewrite_checksums(&summary.directory);
        assert!(
            verify_with_metadata(&fixture.root, &summary.directory, &fixture.metadata).is_err()
        );
    }

    #[test]
    fn refuses_nonempty_output_and_outside_target_without_modifying_user_files() {
        let mut fixture = fixture(false);
        let output = fixture.root.join("target/portable 合同");
        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("user.txt"), b"keep me").unwrap();
        assert!(package_with_metadata(&fixture.root, &fixture.options, &fixture.metadata).is_err());
        assert_eq!(fs::read(output.join("user.txt")).unwrap(), b"keep me");
        fixture.options.output = Some(PathBuf::from("user-directory"));
        assert!(package_with_metadata(&fixture.root, &fixture.options, &fixture.metadata).is_err());
        assert!(!fixture.root.join("user-directory").exists());
    }

    #[test]
    fn rejects_modified_missing_and_extra_files_and_even_empty_user_data() {
        let fixture = fixture(false);
        let output = assemble(&fixture).directory;
        let mut bytes = pe(false);
        bytes[127] = 1;
        fs::write(output.join(EXECUTABLE), bytes).unwrap();
        assert!(
            verify_with_metadata(&fixture.root, &output, &fixture.metadata)
                .unwrap_err()
                .to_string()
                .contains("SHA256")
        );
        fs::write(output.join(EXECUTABLE), pe(false)).unwrap();
        fs::write(output.join("java.exe"), b"forbidden runtime").unwrap();
        assert!(verify_with_metadata(&fixture.root, &output, &fixture.metadata).is_err());
        fs::remove_file(output.join("java.exe")).unwrap();
        fs::create_dir(output.join("data")).unwrap();
        assert!(verify_with_metadata(&fixture.root, &output, &fixture.metadata).is_err());
        fs::remove_dir(output.join("data")).unwrap();
        fs::remove_file(output.join("LICENSE")).unwrap();
        assert!(verify_with_metadata(&fixture.root, &output, &fixture.metadata).is_err());
    }

    #[test]
    fn rejects_rehashed_support_file_and_cargo_version_tampering() {
        let fixture = fixture(false);
        let output = assemble(&fixture).directory;
        fs::write(output.join("LICENSE"), b"tampered license").unwrap();
        rewrite_checksums(&output);
        assert!(
            verify_with_metadata(&fixture.root, &output, &fixture.metadata)
                .unwrap_err()
                .to_string()
                .contains("verified source")
        );
        let mut version = read_version(&output).unwrap();
        version.version = "9.9.9".into();
        fs::write(
            output.join("version.json"),
            serde_json::to_vec_pretty(&version).unwrap(),
        )
        .unwrap();
        rewrite_checksums(&output);
        assert!(
            verify_with_metadata(&fixture.root, &output, &fixture.metadata)
                .unwrap_err()
                .to_string()
                .contains("Cargo.toml")
        );
    }

    #[test]
    fn rejects_rehashed_loader_substitution_against_locked_dependency() {
        let fixture = fixture(true);
        let output = assemble(&fixture).directory;
        let mut bytes = pe(true);
        bytes[127] = 1;
        fs::write(output.join(LOADER), bytes).unwrap();
        rewrite_checksums(&output);
        assert!(
            verify_with_metadata(&fixture.root, &output, &fixture.metadata)
                .unwrap_err()
                .to_string()
                .contains("locked Cargo dependency")
        );
    }

    #[test]
    fn rejects_traversal_duplicate_and_unlisted_checksum_rows() {
        let fixture = fixture(false);
        let output = assemble(&fixture).directory;
        let original = fs::read_to_string(output.join(CHECKSUMS)).unwrap();
        for extra in [
            format!("{}  ../outside\n", "0".repeat(64)),
            original.lines().next().unwrap().to_owned() + "\n",
            format!("{}  FILES.sha256\n", "0".repeat(64)),
        ] {
            fs::write(output.join(CHECKSUMS), format!("{original}{extra}")).unwrap();
            assert!(verify_with_metadata(&fixture.root, &output, &fixture.metadata).is_err());
        }
    }

    #[test]
    fn missing_licenses_wrong_pe_and_unlocked_loader_fail_before_output_creation() {
        let mut fixture = fixture(true);
        fixture.options.loader = Some(PathBuf::from("target/release/crayon-rust.exe"));
        assert!(package_with_metadata(&fixture.root, &fixture.options, &fixture.metadata).is_err());
        assert!(!fixture.root.join("target/portable 合同").exists());
        fixture.options.loader = Some(PathBuf::from(
            "target/dependencies/webview2-com-sys/x64/WebView2Loader.dll",
        ));
        fs::remove_file(
            fixture
                .root
                .join("target/dependencies/webview2-com-sys/LICENSE-MIT"),
        )
        .unwrap();
        assert!(package_with_metadata(&fixture.root, &fixture.options, &fixture.metadata).is_err());
        assert!(!fixture.root.join("target/portable 合同").exists());
        let mut bytes = pe(false);
        bytes[68..70].copy_from_slice(&0xaa64_u16.to_le_bytes());
        fs::write(fixture.root.join("target/release").join(EXECUTABLE), bytes).unwrap();
        assert!(inspect_pe(&fixture.root.join("target/release").join(EXECUTABLE), false).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_without_following_them() {
        let fixture = fixture(false);
        let output = assemble(&fixture).directory;
        fs::remove_file(output.join("LICENSE")).unwrap();
        std::os::unix::fs::symlink(
            fixture.root.join("assets/licenses/crayon-rust/LICENSE"),
            output.join("LICENSE"),
        )
        .unwrap();
        assert!(verify_with_metadata(&fixture.root, &output, &fixture.metadata).is_err());
    }
}
