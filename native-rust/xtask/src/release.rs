use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::distribution;

const PORTABLE: &str = "portable";
const SUMS: &str = "SHA256SUMS-rust.txt";
const NOTES: &str = "RELEASE_NOTES.md";
const EXECUTABLE: &str = "crayon-rust.exe";

#[derive(Debug, PartialEq)]
struct Options<'a> {
    version: Option<&'a str>,
    values: BTreeMap<&'a str, &'a str>,
}

impl<'a> Options<'a> {
    fn parse(command: &str, arguments: &'a [&'a str]) -> Result<Self> {
        let allowed: &[&str] = match command {
            "check" => &["--version"],
            "package" => &["--version", "--exe", "--target", "--output", "--loader"],
            "verify" => &["--version", "--directory"],
            _ => bail!("unknown release command"),
        };
        let mut values = BTreeMap::new();
        let mut arguments = arguments.iter().copied();
        while let Some(option) = arguments.next() {
            ensure!(
                allowed.contains(&option),
                "unknown release option: {option}"
            );
            let value = arguments
                .next()
                .filter(|value| !value.trim().is_empty() && !value.starts_with("--"))
                .with_context(|| format!("{option} requires a value"))?;
            ensure!(
                values.insert(option, value).is_none(),
                "repeated release option: {option}"
            );
        }
        let version = values.remove("--version");
        if let Some(version) = version {
            version_numbers(version)?;
        }
        match command {
            "package" => {
                distribution::Options::parse(&flatten(&values))?;
            }
            "verify" => {
                ensure!(
                    values.contains_key("--directory"),
                    "release verify requires --directory"
                );
                distribution::Options::parse(&flatten(&values))?;
            }
            _ => {}
        }
        Ok(Self { version, values })
    }

    fn path(&self, name: &str) -> Result<&Path> {
        Ok(Path::new(
            self.values
                .get(name)
                .with_context(|| format!("missing {name}"))?,
        ))
    }
}

fn flatten<'a>(values: &BTreeMap<&'a str, &'a str>) -> Vec<&'a str> {
    values
        .iter()
        .flat_map(|(key, value)| [*key, *value])
        .collect()
}

fn version_numbers(version: &str) -> Result<[u16; 4]> {
    let parts: Vec<_> = version.split('.').collect();
    ensure!(
        parts.len() == 3,
        "release version must be MAJOR.MINOR.PATCH"
    );
    let mut numbers = [0; 4];
    for (index, part) in parts.iter().enumerate() {
        ensure!(
            !part.is_empty()
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && (part.len() == 1 || !part.starts_with('0')),
            "release version must contain canonical decimal components"
        );
        numbers[index] = part
            .parse()
            .context("release version component exceeds PE's u16 limit")?;
    }
    Ok(numbers)
}

fn check_versions(expected: &str, compatibility: &str, asset: &str, hints: &[&str]) -> Result<()> {
    version_numbers(expected)?;
    for (label, value) in [("package.json", compatibility), ("asset manifest", asset)] {
        ensure!(
            value == expected,
            "{label} version {value} differs from Cargo version {expected}"
        );
    }
    for hint in hints {
        version_numbers(hint)?;
        ensure!(
            *hint == expected,
            "requested/tag version {hint} differs from Cargo version {expected}"
        );
    }
    Ok(())
}

fn optional_environment(name: &str) -> Result<Option<String>> {
    match env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error).with_context(|| format!("invalid {name} environment value")),
    }
}

fn source_version(root: &Path, requested: Option<&str>) -> Result<String> {
    let output = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
        ])
        .current_dir(root)
        .output()
        .context("read offline Cargo release metadata")?;
    ensure!(
        output.status.success(),
        "Cargo release metadata failed: {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: Value = serde_json::from_slice(&output.stdout)?;
    let manifest = root.join("Cargo.toml").canonicalize()?;
    let packages: Vec<_> = metadata["packages"]
        .as_array()
        .context("Cargo release metadata has no packages")?
        .iter()
        .filter(|package| {
            package["name"] == "crayon-rust"
                && package["manifest_path"].as_str().is_some_and(|path| {
                    Path::new(path)
                        .canonicalize()
                        .is_ok_and(|path| path == manifest)
                })
        })
        .collect();
    ensure!(
        packages.len() == 1,
        "Cargo metadata must identify this app manifest exactly once"
    );
    let version = packages[0]["version"]
        .as_str()
        .context("missing Cargo app version")?;
    let compatibility: Value = serde_json::from_slice(&fs::read(
        root.parent()
            .context("workspace has no repository parent")?
            .join("package.json"),
    )?)?;
    let assets: Value = serde_json::from_slice(&fs::read(root.join("assets/manifest.json"))?)?;
    let apps: Vec<_> = assets["components"]
        .as_array()
        .context("missing asset components")?
        .iter()
        .filter(|component| component["name"] == "crayon-rust")
        .collect();
    ensure!(
        apps.len() == 1,
        "asset manifest must identify the app exactly once"
    );
    let input = optional_environment("RELEASE_VERSION")?.unwrap_or_default();
    let tag = if optional_environment("GITHUB_REF_TYPE")?.as_deref() == Some("tag") {
        let tag = env::var("GITHUB_REF_NAME").context("missing GitHub release tag")?;
        Some(
            tag.strip_prefix('v')
                .context("release tag must start with v")?
                .to_owned(),
        )
    } else {
        None
    };
    let hints: Vec<_> = requested
        .into_iter()
        .chain((!input.is_empty()).then_some(input.as_str()))
        .chain(tag.as_deref())
        .collect();
    check_versions(
        version,
        compatibility["version"]
            .as_str()
            .context("missing compatibility version")?,
        apps[0]["version"]
            .as_str()
            .context("missing asset app version")?,
        &hints,
    )?;
    Ok(version.to_owned())
}

fn ordinary(path: &Path) -> Result<()> {
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) => {
                #[cfg(windows)]
                let linked = {
                    use std::os::windows::fs::MetadataExt;
                    metadata.file_attributes() & 0x400 != 0
                };
                #[cfg(not(windows))]
                let linked = metadata.file_type().is_symlink();
                ensure!(
                    !linked,
                    "release symlinks/junctions are forbidden: {}",
                    ancestor.display()
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("inspect release path"),
        }
    }
    Ok(())
}

fn resolve(root: &Path, path: &Path) -> Result<PathBuf> {
    ensure!(
        !path
            .components()
            .any(|part| matches!(part, Component::CurDir | Component::ParentDir)),
        "release paths cannot traverse parents"
    );
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        root.join(path)
    };
    ordinary(&path)?;
    let mut ancestor = path.as_path();
    let mut missing = Vec::new();
    while !ancestor.exists() {
        missing.push(
            ancestor
                .file_name()
                .context("release path has no existing ancestor")?
                .to_owned(),
        );
        ancestor = ancestor.parent().context("release path has no parent")?;
    }
    let mut resolved = ancestor.canonicalize()?;
    for name in missing.into_iter().rev() {
        resolved.push(name);
    }
    Ok(resolved)
}

fn safe_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty() && !name.contains(['\\', ':']) && !name.chars().any(char::is_control),
        "invalid ZIP path"
    );
    for part in name.split('/') {
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        ensure!(
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.contains(['<', '>', '"', '|', '?', '*'])
                && !part.ends_with(['.', ' '])
                && !["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
                && !((stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.len() == 4
                    && matches!(stem.as_bytes()[3], b'1'..=b'9')),
            "unsafe ZIP path: {name}"
        );
    }
    Ok(())
}

fn files(root: &Path, directory: &Path, output: &mut BTreeSet<String>) -> Result<()> {
    ordinary(directory)?;
    ensure!(directory.is_dir(), "release payload is not a directory");
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        ordinary(&path)?;
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_dir() {
            files(root, &path, output)?;
        } else {
            ensure!(
                metadata.is_file(),
                "release payload must contain ordinary files"
            );
            let name = path
                .strip_prefix(root)?
                .to_str()
                .context("release path must be UTF-8")?
                .replace('\\', "/");
            safe_name(&name)?;
            ensure!(
                !output
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&name)),
                "duplicate ZIP path"
            );
            output.insert(name);
        }
    }
    Ok(())
}

fn digest(reader: &mut impl Read) -> Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let size = reader.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        hash.update(&buffer[..size]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn hash_file(path: &Path) -> Result<String> {
    ordinary(path)?;
    ensure!(
        fs::symlink_metadata(path)?.is_file(),
        "checksum target is not a file"
    );
    digest(&mut fs::File::open(path)?)
}

fn create(path: &Path, bytes: &[u8]) -> Result<()> {
    ordinary(path)?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn archive(directory: &Path, path: &Path) -> Result<()> {
    let mut names = BTreeSet::new();
    files(directory, directory, &mut names)?;
    ordinary(path)?;
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .last_modified_time(zip::DateTime::DEFAULT)
        .unix_permissions(0o644);
    for name in names {
        writer.start_file(&name, options)?;
        ordinary(&directory.join(&name))?;
        std::io::copy(&mut fs::File::open(directory.join(name))?, &mut writer)?;
    }
    writer.finish()?.sync_all()?;
    verify_archive(directory, path)
}

fn verify_archive(directory: &Path, path: &Path) -> Result<()> {
    ordinary(path)?;
    let mut expected = BTreeSet::new();
    files(directory, directory, &mut expected)?;
    let mut file = fs::File::open(path)?;
    ensure!(file.metadata()?.len() >= 22, "truncated ZIP footer");
    file.seek(SeekFrom::End(-22))?;
    let mut footer = [0; 22];
    file.read_exact(&mut footer)?;
    ensure!(
        &footer[..4] == b"PK\x05\x06" && footer[20..22] == [0, 0],
        "ZIP must end at its uncommented directory footer"
    );
    file.rewind()?;
    let mut archive = ZipArchive::new(file)?;
    ensure!(
        archive.offset() == 0 && archive.comment().is_empty(),
        "ZIP prefixes and comments are not release payload"
    );
    ensure!(
        archive.len() == expected.len(),
        "ZIP file count differs from portable payload"
    );
    let mut actual = BTreeSet::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let name = entry.name()?.into_owned();
        safe_name(&name)?;
        ensure!(
            expected.contains(&name) && actual.insert(name.clone()),
            "extra, duplicate or incorrectly cased ZIP path: {name}"
        );
        ensure!(
            entry.is_file()
                && !entry.encrypted()
                && entry.comment_raw().is_empty()
                && entry.compression() == CompressionMethod::Stored,
            "ZIP entry must be an ordinary unencrypted stored file"
        );
        ensure!(
            entry
                .unix_mode()
                .is_none_or(|mode| mode & 0o170000 == 0o100000),
            "ZIP symlinks and special files are forbidden"
        );
        let source = directory.join(&name);
        ensure!(
            entry.size() == fs::metadata(&source)?.len(),
            "ZIP size differs from portable file: {name}"
        );
        ensure!(
            digest(&mut entry)? == hash_file(&source)?,
            "ZIP SHA256 differs from portable file: {name}"
        );
    }
    ensure!(actual == expected, "ZIP is missing portable files");
    Ok(())
}

fn archive_name(version: &str) -> String {
    format!("CrayonShinChan-{version}-rust-x64.zip")
}

fn release_output(root: &Path, path: &Path, executable: &Path) -> Result<PathBuf> {
    let output = resolve(root, path)?;
    ensure!(
        output.starts_with(root.join("target")) && output != root.join("target"),
        "release output must be below native-rust/target"
    );
    if output.exists() {
        ensure!(
            output.is_dir() && fs::read_dir(&output)?.next().is_none(),
            "refusing to overwrite a nonempty release directory"
        );
    }
    ensure!(
        !executable.starts_with(&output),
        "release output cannot contain its source executable"
    );
    Ok(output)
}

fn notes(version: &str, archive: &str, hash: &str) -> String {
    format!(
        "# 蜡笔小新 {version} · Rust portable\n\n此资产为 Windows x64 Rust 便携 ZIP。解压后运行 crayon-rust.exe；需要系统已安装 Microsoft Edge WebView2 Runtime。\n\n播放器脚本、样式和预设已嵌入可执行文件；文件与第三方许可证清单随包提供。版本、PE 版本资源、文件 SHA256 与 ZIP 内容均由 Rust xtask 校验。\n\n- 文件：{archive}\n- SHA256：{hash}\n\n此工作流仅生成 GitHub Actions artifacts，不创建或更新 GitHub Release。此 ZIP 不是安装器；安装、卸载、代码签名和自动更新流程尚未完成原生迁移。\n"
    )
}

fn write_release(directory: &Path, version: &str) -> Result<()> {
    let name = archive_name(version);
    archive(&directory.join(PORTABLE), &directory.join(&name))?;
    let hash = hash_file(&directory.join(&name))?;
    create(
        &directory.join(NOTES),
        notes(version, &name, &hash).as_bytes(),
    )?;
    let sums = format!(
        "{hash}  {name}\n{}  {NOTES}\n",
        hash_file(&directory.join(NOTES))?
    );
    create(&directory.join(SUMS), sums.as_bytes())
}

fn verify_release(directory: &Path, version: &str) -> Result<()> {
    ordinary(directory)?;
    let name = archive_name(version);
    let expected: BTreeSet<_> = [PORTABLE, name.as_str(), NOTES, SUMS]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let actual: BTreeSet<_> = fs::read_dir(directory)?
        .map(|entry| {
            let entry = entry?;
            ordinary(&entry.path())?;
            entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("release name must be UTF-8"))
        })
        .collect::<Result<_>>()?;
    ensure!(
        actual == expected,
        "release has missing or unexpected assets"
    );
    verify_pe_version(
        &fs::read(directory.join(PORTABLE).join(EXECUTABLE))?,
        version,
    )?;
    verify_archive(&directory.join(PORTABLE), &directory.join(&name))?;
    let hash = hash_file(&directory.join(&name))?;
    ensure!(
        fs::read_to_string(directory.join(NOTES))? == notes(version, &name, &hash),
        "release notes differ from verified release facts"
    );
    let sums = format!(
        "{hash}  {name}\n{}  {NOTES}\n",
        hash_file(&directory.join(NOTES))?
    );
    ensure!(
        fs::read_to_string(directory.join(SUMS))? == sums,
        "release SHA256 manifest mismatch"
    );
    Ok(())
}

pub fn run(root: &Path, command: &str, arguments: &[&str]) -> Result<()> {
    let options = Options::parse(command, arguments)?;
    let root = root.canonicalize()?;
    let version = source_version(&root, options.version)?;
    match command {
        "check" => {
            if let Some(path) = env::var_os("GITHUB_OUTPUT").filter(|path| !path.is_empty()) {
                ordinary(Path::new(&path))?;
                let mut output = fs::OpenOptions::new().append(true).open(path)?;
                writeln!(output, "version={version}")?;
            }
            println!("[PASS] Release source and requested/tag versions: {version}");
        }
        "package" => {
            let executable = resolve(&root, options.path("--exe")?)?;
            let output = release_output(&root, options.path("--output")?, &executable)?;
            ordinary(&executable)?;
            verify_pe_version(&fs::read(executable)?, &version)?;
            let portable = output.join(PORTABLE);
            let mut values = options.values.clone();
            let portable_text = portable.to_str().context("portable output must be UTF-8")?;
            values.insert("--output", portable_text);
            let summary =
                distribution::package(&root, &distribution::Options::parse(&flatten(&values))?)?;
            ensure!(
                summary.version == version,
                "portable version differs from release version"
            );
            write_release(&output, &version)?;
            verify_release(&output, &version)?;
            println!(
                "[PASS] Rust portable ZIP, PE version, SHA256 and notes: {}",
                output.display()
            );
        }
        "verify" => {
            let directory = resolve(&root, options.path("--directory")?)?;
            let portable = directory.join(PORTABLE);
            let portable_text = portable
                .to_str()
                .context("portable directory must be UTF-8")?;
            let summary = distribution::verify(
                &root,
                &distribution::Options::parse(&["--directory", portable_text])?,
            )?;
            ensure!(
                summary.version == version,
                "portable version differs from release version"
            );
            verify_release(&directory, &version)?;
            println!(
                "[PASS] Rust release assets verified: {}",
                directory.display()
            );
        }
        _ => unreachable!("validated command"),
    }
    Ok(())
}

fn slice(bytes: &[u8], offset: usize, length: usize) -> Result<&[u8]> {
    bytes
        .get(offset..offset.checked_add(length).context("PE offset overflow")?)
        .context("truncated PE/resource data")
}

fn word(bytes: &[u8], offset: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(slice(bytes, offset, 2)?.try_into()?))
}

fn dword(bytes: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(slice(bytes, offset, 4)?.try_into()?))
}

fn aligned(offset: usize) -> Result<usize> {
    Ok(offset
        .checked_add(3)
        .context("resource alignment overflow")?
        & !3)
}

struct Block<'a> {
    end: usize,
    key: String,
    kind: u16,
    value: &'a [u8],
    children: usize,
}

fn block(bytes: &[u8], offset: usize, limit: usize) -> Result<Block<'_>> {
    let length = usize::from(word(bytes, offset)?);
    ensure!(length >= 6, "invalid version block length");
    let end = offset
        .checked_add(length)
        .context("version block overflow")?;
    ensure!(end <= limit, "version block escapes resource");
    let value_length = usize::from(word(bytes, offset + 2)?);
    let kind = word(bytes, offset + 4)?;
    ensure!(kind <= 1, "invalid version block type");
    let mut cursor = offset + 6;
    let mut key = Vec::new();
    loop {
        ensure!(cursor + 2 <= end, "unterminated version key");
        let character = word(bytes, cursor)?;
        cursor += 2;
        if character == 0 {
            break;
        }
        key.push(character);
    }
    let start = aligned(cursor)?;
    let length = value_length
        .checked_mul(if kind == 1 { 2 } else { 1 })
        .context("version value overflow")?;
    let value_end = start
        .checked_add(length)
        .context("version value overflow")?;
    ensure!(value_end <= end, "version value escapes block");
    Ok(Block {
        end,
        key: String::from_utf16(&key)?,
        kind,
        value: slice(bytes, start, length)?,
        children: aligned(value_end)?,
    })
}

fn children<'a>(bytes: &'a [u8], parent: &Block<'_>) -> Result<Vec<Block<'a>>> {
    let mut output = Vec::new();
    let mut offset = parent.children;
    while offset < parent.end {
        let child = block(bytes, offset, parent.end)?;
        offset = aligned(child.end)?;
        output.push(child);
    }
    Ok(output)
}

fn verify_version_resource(bytes: &[u8], version: &str) -> Result<()> {
    let numbers = version_numbers(version)?;
    let root = block(bytes, 0, bytes.len())?;
    ensure!(
        root.key == "VS_VERSION_INFO" && root.kind == 0 && root.value.len() == 52,
        "missing VS_FIXEDFILEINFO"
    );
    ensure!(
        dword(root.value, 0)? == 0xfeef04bd && dword(root.value, 4)? == 0x00010000,
        "invalid VS_FIXEDFILEINFO signature/version"
    );
    let ms = (u32::from(numbers[0]) << 16) | u32::from(numbers[1]);
    let ls = u32::from(numbers[2]) << 16;
    ensure!(
        dword(root.value, 8)? == ms
            && dword(root.value, 12)? == ls
            && dword(root.value, 16)? == ms
            && dword(root.value, 20)? == ls,
        "PE numeric file/product version differs from {version}"
    );
    ensure!(
        dword(root.value, 36)? == 1,
        "PE version resource is not an application"
    );
    let mut checked = 0;
    for info in children(bytes, &root)? {
        if info.key != "StringFileInfo" {
            continue;
        }
        ensure!(info.kind == 1, "invalid PE string-file-info type");
        for table in children(bytes, &info)? {
            ensure!(table.kind == 1, "invalid PE string-table type");
            let mut names = BTreeSet::new();
            for value in children(bytes, &table)? {
                if !["FileVersion", "ProductVersion"].contains(&value.key.as_str()) {
                    continue;
                }
                ensure!(
                    names.insert(value.key.clone()),
                    "duplicate PE version string"
                );
                ensure!(
                    value.kind == 1 && value.value.len() % 2 == 0,
                    "invalid UTF-16 version string"
                );
                let words: Vec<_> = value
                    .value
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| u16::from_le_bytes(*pair))
                    .collect();
                ensure!(
                    String::from_utf16(&words)?.strip_suffix('\0') == Some(version),
                    "PE string version differs from {version}"
                );
            }
            ensure!(
                names.len() == 2,
                "PE translation lacks file/product version strings"
            );
            checked += 1;
        }
    }
    ensure!(
        checked > 0,
        "PE resource has no file/product version strings"
    );
    Ok(())
}

fn resource_entries(bytes: &[u8], offset: usize) -> Result<Vec<(u32, u32)>> {
    let count = usize::from(word(bytes, offset + 12)?) + usize::from(word(bytes, offset + 14)?);
    ensure!(count <= 4096, "excessive PE resource entries");
    slice(bytes, offset + 16, count * 8)?;
    (0..count)
        .map(|index| {
            Ok((
                dword(bytes, offset + 16 + index * 8)?,
                dword(bytes, offset + 20 + index * 8)?,
            ))
        })
        .collect()
}

fn verify_pe_version(bytes: &[u8], version: &str) -> Result<()> {
    ensure!(slice(bytes, 0, 2)? == b"MZ", "missing PE DOS signature");
    let pe = dword(bytes, 60)? as usize;
    ensure!(
        pe >= 64 && slice(bytes, pe, 4)? == b"PE\0\0" && word(bytes, pe + 4)? == 0x8664,
        "expected Windows x64 PE"
    );
    let count = usize::from(word(bytes, pe + 6)?);
    let flags = word(bytes, pe + 22)?;
    let optional = pe.checked_add(24).context("PE header overflow")?;
    let optional_size = usize::from(word(bytes, pe + 20)?);
    ensure!(
        (1..=96).contains(&count)
            && flags & 2 != 0
            && flags & 0x2000 == 0
            && optional_size >= 136
            && word(bytes, optional)? == 0x20b,
        "expected PE32+ application with resource directory"
    );
    slice(bytes, optional, optional_size)?;
    ensure!(
        dword(bytes, optional + 108)? >= 3,
        "PE has no resource data directory"
    );
    let sections = optional + optional_size;
    slice(bytes, sections, count * 40)?;
    let mapped = |rva: u32, length: usize| -> Result<&[u8]> {
        let mut matches = Vec::new();
        for index in 0..count {
            let section = sections + index * 40;
            let virtual_address = dword(bytes, section + 12)?;
            let raw_size = dword(bytes, section + 16)?;
            let virtual_size = dword(bytes, section + 8)?;
            if let Some(delta) = rva
                .checked_sub(virtual_address)
                .filter(|delta| *delta < raw_size.max(virtual_size))
            {
                ensure!(
                    u64::from(delta) + length as u64 <= u64::from(raw_size),
                    "PE resource exceeds raw section"
                );
                let offset = (dword(bytes, section + 20)? as usize)
                    .checked_add(delta as usize)
                    .context("PE section overflow")?;
                matches.push(slice(bytes, offset, length)?);
            }
        }
        ensure!(
            matches.len() == 1,
            "PE resource RVA must map to exactly one section"
        );
        Ok(matches[0])
    };
    let resources = mapped(
        dword(bytes, optional + 128)?,
        dword(bytes, optional + 132)? as usize,
    )?;
    let types: Vec<_> = resource_entries(resources, 0)?
        .into_iter()
        .filter(|(name, _)| *name == 16)
        .collect();
    ensure!(
        types.len() == 1 && types[0].1 & 0x80000000 != 0,
        "PE must contain one RT_VERSION resource type"
    );
    let mut checked = 0;
    for (_, names) in resource_entries(resources, (types[0].1 & 0x7fffffff) as usize)? {
        ensure!(
            names & 0x80000000 != 0,
            "version resource name is not a directory"
        );
        for (_, leaf) in resource_entries(resources, (names & 0x7fffffff) as usize)? {
            checked += 1;
            ensure!(checked <= 4096, "excessive PE version resources");
            ensure!(
                leaf & 0x80000000 == 0,
                "version language is not a data entry"
            );
            let entry = leaf as usize;
            slice(resources, entry, 16)?;
            verify_version_resource(
                mapped(
                    dword(resources, entry)?,
                    dword(resources, entry + 4)? as usize,
                )?,
                version,
            )?;
        }
    }
    ensure!(checked > 0, "PE has no version resource data");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version_block(key: &str, value: &[u8], text: bool, children: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = vec![0; 6];
        bytes[2..4]
            .copy_from_slice(&((value.len() / if text { 2 } else { 1 }) as u16).to_le_bytes());
        bytes[4..6].copy_from_slice(&u16::from(text).to_le_bytes());
        for character in key.encode_utf16().chain([0]) {
            bytes.extend_from_slice(&character.to_le_bytes());
        }
        bytes.resize(aligned(bytes.len()).unwrap(), 0);
        bytes.extend_from_slice(value);
        bytes.resize(aligned(bytes.len()).unwrap(), 0);
        for child in children {
            bytes.extend_from_slice(child);
            bytes.resize(aligned(bytes.len()).unwrap(), 0);
        }
        let length = bytes.len() as u16;
        bytes[..2].copy_from_slice(&length.to_le_bytes());
        bytes
    }

    fn pe_fixture(numeric: &str, text: &str) -> Vec<u8> {
        let numbers = version_numbers(numeric).unwrap();
        let mut fixed = vec![0; 52];
        for (offset, value) in [
            (0, 0xfeef04bd),
            (4, 0x10000),
            (8, (u32::from(numbers[0]) << 16) | u32::from(numbers[1])),
            (12, u32::from(numbers[2]) << 16),
            (16, (u32::from(numbers[0]) << 16) | u32::from(numbers[1])),
            (20, u32::from(numbers[2]) << 16),
            (36, 1),
        ] {
            fixed[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        let value: Vec<_> = text
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let table = version_block(
            "040904b0",
            &[],
            true,
            &[
                version_block("FileVersion", &value, true, &[]),
                version_block("ProductVersion", &value, true, &[]),
            ],
        );
        let version = version_block(
            "VS_VERSION_INFO",
            &fixed,
            false,
            &[version_block("StringFileInfo", &[], true, &[table])],
        );
        let mut resource = vec![0; 88];
        for offset in [14, 38, 62] {
            resource[offset..offset + 2].copy_from_slice(&1_u16.to_le_bytes());
        }
        for (offset, value) in [
            (16, 16_u32),
            (20, 0x80000018),
            (40, 1),
            (44, 0x80000030),
            (64, 1033),
            (68, 72),
            (72, 0x1000 + 88),
            (76, version.len() as u32),
        ] {
            resource[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        resource.extend(version);
        let mut bytes = vec![0; 0x200];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[60..64].copy_from_slice(&0x80_u32.to_le_bytes());
        bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
        for (offset, value) in [
            (0x84, 0x8664_u16),
            (0x86, 1),
            (0x94, 0xf0),
            (0x96, 2),
            (0x98, 0x20b),
        ] {
            bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        }
        for (offset, value) in [
            (0x98 + 108, 16_u32),
            (0x98 + 128, 0x1000),
            (0x98 + 132, resource.len() as u32),
            (0x188 + 8, resource.len() as u32),
            (0x188 + 12, 0x1000),
            (0x188 + 16, resource.len() as u32),
            (0x188 + 20, 0x200),
        ] {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes.extend(resource);
        bytes
    }

    fn fixture() -> tempfile::TempDir {
        let temporary = tempfile::tempdir().unwrap();
        let portable = temporary.path().join(PORTABLE);
        fs::create_dir_all(portable.join("licenses/example")).unwrap();
        fs::write(portable.join(EXECUTABLE), pe_fixture("1.2.3", "1.2.3")).unwrap();
        fs::write(
            portable.join("licenses/example/LICENSE"),
            b"synthetic MIT license",
        )
        .unwrap();
        temporary
    }

    #[test]
    fn release_versions_reject_drift_invalid_tags_and_pe_overflow() {
        check_versions("1.2.3", "1.2.3", "1.2.3", &["1.2.3"]).unwrap();
        for version in [
            "v1.2.3",
            "01.2.3",
            "1.2",
            "1.2.3.4",
            "1.2.3-beta",
            "65536.0.0",
            "1.2.3\n",
        ] {
            assert!(version_numbers(version).is_err(), "accepted {version}");
        }
        assert!(check_versions("1.2.3", "1.2.4", "1.2.3", &[]).is_err());
        assert!(check_versions("1.2.3", "1.2.3", "1.2.4", &[]).is_err());
        assert!(check_versions("1.2.3", "1.2.3", "1.2.3", &["9.9.9"]).is_err());
    }

    #[test]
    fn release_options_require_explicit_complete_safe_modes() {
        assert!(Options::parse("check", &[]).is_ok());
        assert!(Options::parse("check", &["--version", "1.2.3"]).is_ok());
        for (command, arguments) in [
            ("package", vec![]),
            ("verify", vec![]),
            ("check", vec!["--directory", "target/release-assets"]),
            ("verify", vec!["--directory", ".."]),
            ("verify", vec!["--directory", "CON"]),
            (
                "verify",
                vec!["--directory", "target/a", "--exe", "target/a.exe"],
            ),
            ("check", vec!["--version", "1.2.3", "--version", "1.2.3"]),
        ] {
            assert!(
                Options::parse(command, &arguments).is_err(),
                "accepted {command} {arguments:?}"
            );
        }
        for name in [
            "../outside",
            "/absolute",
            "a\\b",
            "C:/x",
            "LICENSE:stream",
            "a//b",
            "NUL.txt",
            "a.",
            "a\n",
        ] {
            assert!(safe_name(name).is_err(), "accepted {name}");
        }
        assert!(safe_name("licenses/示例/LICENSE").is_ok());
    }

    #[test]
    fn release_output_rejects_escape_nonempty_and_source_overlap_without_writes() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("target/release")).unwrap();
        let executable = root.join("target/release").join(EXECUTABLE);
        fs::write(&executable, b"synthetic source").unwrap();
        let expected = root.join("target/release-assets");
        assert_eq!(
            release_output(&root, Path::new("target/release-assets"), &executable).unwrap(),
            expected
        );
        assert!(!expected.exists());
        for path in ["target", "target/release", "target/../outside", "user-data"] {
            assert!(
                release_output(&root, Path::new(path), &executable).is_err(),
                "accepted {path}"
            );
        }
        fs::create_dir(&expected).unwrap();
        fs::write(expected.join("user.txt"), b"keep").unwrap();
        assert!(release_output(&root, &expected, &executable).is_err());
        assert_eq!(fs::read(expected.join("user.txt")).unwrap(), b"keep");
        assert_eq!(fs::read(&executable).unwrap(), b"synthetic source");
        assert!(!root.join("user-data").exists());
    }

    #[test]
    fn pe_versions_validate_real_resource_tree_numeric_strings_and_bounds() {
        let bytes = pe_fixture("1.2.3", "1.2.3");
        verify_pe_version(&bytes, "1.2.3").unwrap();
        assert!(verify_pe_version(&bytes, "1.2.4").is_err());
        assert!(verify_pe_version(&pe_fixture("1.2.3", "9.9.9"), "1.2.3").is_err());
        for length in [0, 64, 0x80, 0x180, 0x200, bytes.len() - 1] {
            assert!(verify_pe_version(&bytes[..length], "1.2.3").is_err());
        }
        let mut changed = bytes.clone();
        changed[0x98 + 128..0x98 + 132].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(verify_pe_version(&changed, "1.2.3").is_err());
        let mut changed = bytes;
        changed[0x214..0x218].copy_from_slice(&0xfffffff0_u32.to_le_bytes());
        assert!(verify_pe_version(&changed, "1.2.3").is_err());
    }

    #[test]
    fn synthetic_release_roundtrip_checks_zip_hashes_notes_and_refuses_overwrite() {
        let temporary = fixture();
        let directory = temporary.path();
        write_release(directory, "1.2.3").unwrap();
        verify_release(directory, "1.2.3").unwrap();
        let archive = directory.join(archive_name("1.2.3"));
        let hash = hash_file(&archive).unwrap();
        assert!(write_release(directory, "1.2.3").is_err());
        assert_eq!(hash_file(&archive).unwrap(), hash);
        fs::write(
            directory.join(SUMS),
            format!("{}  ../outside\n", "0".repeat(64)),
        )
        .unwrap();
        assert!(verify_release(directory, "1.2.3").is_err());
    }

    #[test]
    fn release_verification_rejects_payload_zip_notes_and_asset_tampering() {
        for target in [
            "portable/licenses/example/LICENSE",
            NOTES,
            SUMS,
            "CrayonShinChan-1.2.3-rust-x64.zip",
        ] {
            let temporary = fixture();
            write_release(temporary.path(), "1.2.3").unwrap();
            fs::write(temporary.path().join(target), b"modified").unwrap();
            assert!(
                verify_release(temporary.path(), "1.2.3").is_err(),
                "accepted {target}"
            );
        }
        let temporary = fixture();
        write_release(temporary.path(), "1.2.3").unwrap();
        fs::write(temporary.path().join("unlisted.exe"), b"unlisted installer").unwrap();
        assert!(verify_release(temporary.path(), "1.2.3").is_err());
    }

    #[test]
    fn zip_verification_rejects_traversal_substitution_and_case_collisions_without_extraction() {
        for name in ["../outside", "CRAYON-RUST.EXE", "licenses/example/LICENSE"] {
            let temporary = fixture();
            let path = temporary.path().join("malicious.zip");
            let mut writer = ZipWriter::new(fs::File::create(&path).unwrap());
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            writer.start_file(EXECUTABLE, options).unwrap();
            writer.write_all(&pe_fixture("1.2.3", "1.2.3")).unwrap();
            writer.start_file(name, options).unwrap();
            writer.write_all(b"substituted license").unwrap();
            writer.finish().unwrap();
            assert!(verify_archive(&temporary.path().join(PORTABLE), &path).is_err());
            assert!(!temporary.path().join("outside").exists());
        }
    }

    #[test]
    fn zip_verification_rejects_size_bombs_encryption_compression_and_symlink_attributes() {
        for mutation in ["size", "encrypted", "compressed", "symlink"] {
            let temporary = fixture();
            let portable = temporary.path().join(PORTABLE);
            let path = temporary.path().join("changed.zip");
            archive(&portable, &path).unwrap();
            let mut bytes = fs::read(&path).unwrap();
            let local: Vec<_> = bytes
                .windows(4)
                .enumerate()
                .filter_map(|(index, signature)| (signature == b"PK\x03\x04").then_some(index))
                .collect();
            let central: Vec<_> = bytes
                .windows(4)
                .enumerate()
                .filter_map(|(index, signature)| (signature == b"PK\x01\x02").then_some(index))
                .collect();
            assert_eq!(central.len(), 2);
            assert_eq!(local.len(), 2);
            for offset in central {
                match mutation {
                    "size" => {
                        bytes[offset + 24..offset + 28].copy_from_slice(&u32::MAX.to_le_bytes())
                    }
                    "encrypted" => bytes[offset + 8] |= 1,
                    "compressed" => {
                        bytes[offset + 10..offset + 12].copy_from_slice(&8_u16.to_le_bytes())
                    }
                    "symlink" => {
                        bytes[offset + 5] = 3;
                        bytes[offset + 38..offset + 42]
                            .copy_from_slice(&(0o120777_u32 << 16).to_le_bytes());
                    }
                    _ => unreachable!(),
                }
            }
            for offset in local {
                match mutation {
                    "size" => {
                        bytes[offset + 22..offset + 26].copy_from_slice(&u32::MAX.to_le_bytes())
                    }
                    "encrypted" => bytes[offset + 6] |= 1,
                    "compressed" => {
                        bytes[offset + 8..offset + 10].copy_from_slice(&8_u16.to_le_bytes())
                    }
                    _ => {}
                }
            }
            fs::write(&path, bytes).unwrap();
            assert!(
                verify_archive(&portable, &path).is_err(),
                "accepted {mutation}"
            );
        }
    }

    #[test]
    fn zip_verification_rejects_duplicate_entries() {
        let temporary = tempfile::tempdir().unwrap();
        let portable = temporary.path().join(PORTABLE);
        fs::create_dir(&portable).unwrap();
        for name in ["aaa", "bbb"] {
            fs::write(portable.join(name), b"synthetic file").unwrap();
        }
        let path = temporary.path().join("duplicate.zip");
        archive(&portable, &path).unwrap();
        let mut bytes = fs::read(&path).unwrap();
        let positions: Vec<_> = bytes
            .windows(3)
            .enumerate()
            .filter_map(|(index, name)| (name == b"bbb").then_some(index))
            .collect();
        assert_eq!(positions.len(), 2);
        for offset in positions {
            bytes[offset..offset + 3].copy_from_slice(b"aaa");
        }
        fs::write(&path, bytes).unwrap();
        assert!(verify_archive(&portable, &path).is_err());
    }

    #[test]
    fn zip_verification_rejects_executable_prefixes_and_unlisted_trailing_bytes() {
        for prefix in [true, false] {
            let temporary = fixture();
            let portable = temporary.path().join(PORTABLE);
            let path = temporary.path().join("changed.zip");
            archive(&portable, &path).unwrap();
            let original = fs::read(&path).unwrap();
            let bytes = if prefix {
                [b"MZsynthetic stub".as_slice(), original.as_slice()].concat()
            } else {
                [original.as_slice(), b"unlisted trailing bytes".as_slice()].concat()
            };
            fs::write(&path, bytes).unwrap();
            assert!(verify_archive(&portable, &path).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn release_paths_reject_symlinks_without_reading_the_target() {
        let temporary = fixture();
        let path = temporary.path().join(PORTABLE).join("linked");
        std::os::unix::fs::symlink(temporary.path(), &path).unwrap();
        assert!(ordinary(&path).is_err());
        assert!(
            archive(
                &temporary.path().join(PORTABLE),
                &temporary.path().join("bad.zip")
            )
            .is_err()
        );
        assert!(!temporary.path().join("bad.zip").exists());
    }
}
