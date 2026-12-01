// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

use std::fs::{self, File};
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

static OUTPUT_SILENT: AtomicBool = AtomicBool::new(false);
static OUTPUT_NO_COLOR: AtomicBool = AtomicBool::new(false);
static OUTPUT_NO_UNICODE: AtomicBool = AtomicBool::new(false);
static OUTPUT_NO_PROGRESS: AtomicBool = AtomicBool::new(false);

/// `--silent`: successful build output is suppressed.
pub fn output_silent() -> bool {
    OUTPUT_SILENT.load(Ordering::Relaxed)
}

pub fn configure_output(silent: bool, no_color: bool, no_unicode: bool, no_progress: bool) {
    OUTPUT_SILENT.store(silent, Ordering::Relaxed);
    OUTPUT_NO_COLOR.store(no_color, Ordering::Relaxed);
    OUTPUT_NO_UNICODE.store(no_unicode, Ordering::Relaxed);
    OUTPUT_NO_PROGRESS.store(no_progress, Ordering::Relaxed);
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DependencyKind {
    #[default]
    Path,
    Git,
    Archive,
    Source,
    Qzi,
}

impl DependencyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::Git => "git",
            Self::Archive => "archive",
            Self::Source => "source",
            Self::Qzi => "qzi",
        }
    }
}

#[derive(Debug, Clone)]
pub struct LockedSource {
    pub revision: Option<String>,
    pub checksum: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MaterializedDependency {
    pub kind: DependencyKind,
    pub path: PathBuf,
    pub revision: Option<String>,
    pub checksum: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MaterializedInterface {
    pub root: PathBuf,
    pub src_dir: PathBuf,
    pub entry: PathBuf,
}

pub fn materialize_qzi_interface(
    cache_root: &Path,
    package_name: &str,
    qzi_path: &Path,
    interface: &str,
) -> Result<MaterializedInterface, String> {
    if interface.is_empty() {
        return Err(format!(
            "QZI dependency '{}' has no public interface; rebuild it with QZI v7",
            qzi_path.display()
        ));
    }
    let bundle = crate::bytecode::parse_qzi_interface(interface)?;
    let checksum = sha256_file(qzi_path)?;
    // A unified artifact can expose a different interface for each target.
    // The gateway layout version is part of the key: a changed generator
    // must not reuse gateways written by an older one.
    let root = cache_root
        .join(checksum)
        .join(sha256_bytes(format!("gateway-v2\n{interface}").as_bytes()));
    let src_dir = root.join("src");
    let entry = src_dir.join("mod.qz");
    if !entry.exists() {
        fs::create_dir_all(&src_dir).map_err(|error| {
            format!(
                "cannot create QZI interface cache '{}': {error}",
                src_dir.display()
            )
        })?;
        let mut gateway = String::new();
        // A name exported by several modules (`a.run`, `b.run`) is reached
        // through its module only, as in the library's own sources.
        let mut exporters: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        for module in &bundle.modules {
            for name in &module.exports {
                *exporters.entry(name.as_str()).or_default() += 1;
            }
        }
        let shared: std::collections::HashSet<String> = exporters
            .into_iter()
            .filter(|(_, count)| *count > 1)
            .map(|(name, _)| name.to_string())
            .collect();
        for module in bundle.modules {
            if !module
                .name
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '_')
            {
                return Err(format!(
                    "QZI interface has invalid module name '{}'",
                    module.name
                ));
            }
            fs::write(src_dir.join(format!("{}.qz", module.name)), module.source)
                .map_err(|error| format!("cannot write cached QZI interface module: {error}"))?;
            if module.exports.is_empty() {
                // An impl-only module has no symbol to re-export, but it still
                // must be loaded so its inherent methods and trait impls are
                // registered during semantic analysis.
                gateway.push_str("import ./");
                gateway.push_str(&module.name);
                gateway.push_str(";\n");
                continue;
            }
            // The module itself (`import lib.a;`), as `pub import a;` in the
            // library's mod.qz, and its names at the package root.
            gateway.push_str("pub import ./");
            gateway.push_str(&module.name);
            gateway.push_str(";\n");
            let exports: Vec<&String> = module.exports.iter().filter(|name| !shared.contains(*name)).collect();
            if exports.is_empty() {
                continue;
            }
            gateway.push_str("pub import ./");
            gateway.push_str(&module.name);
            if exports.len() == 1 {
                gateway.push('.');
                gateway.push_str(exports[0]);
            } else {
                gateway.push_str(".{");
                gateway.push_str(&exports.iter().map(|name| name.as_str()).collect::<Vec<_>>().join(", "));
                gateway.push('}');
            }
            gateway.push_str(";\n");
        }
        if gateway.is_empty() {
            return Err(format!(
                "QZI dependency '{package_name}' exports no source-visible symbols"
            ));
        }
        fs::write(&entry, gateway)
            .map_err(|error| format!("cannot write cached QZI interface gateway: {error}"))?;
    }
    Ok(MaterializedInterface {
        root,
        src_dir,
        entry,
    })
}

pub fn infer_path_kind(path: &Path) -> Result<DependencyKind, String> {
    if path.is_dir() {
        return Ok(DependencyKind::Path);
    }
    match path.extension().and_then(|extension| extension.to_str()) {
        Some("qz") => Ok(DependencyKind::Source),
        Some("qzi") => Ok(DependencyKind::Qzi),
        _ => Err(format!(
            "cannot infer dependency type from '{}' (expected a project directory, .qz, or .qzi)",
            path.display()
        )),
    }
}

pub fn materialize_path(
    project_root: &Path,
    path: &str,
    explicit_kind: Option<DependencyKind>,
) -> Result<MaterializedDependency, String> {
    let joined = project_root.join(path);
    let canonical = joined
        .canonicalize()
        .map_err(|error| format!("cannot resolve dependency '{}': {error}", joined.display()))?;
    let inferred = infer_path_kind(&canonical)?;
    if let Some(kind) = explicit_kind
        && kind != inferred
        && !(kind == DependencyKind::Path && inferred == DependencyKind::Path)
    {
        return Err(format!(
            "dependency '{}' has type '{}', but its path is '{}'",
            path,
            kind.as_str(),
            inferred.as_str()
        ));
    }
    let checksum = canonical
        .is_file()
        .then(|| sha256_file(&canonical))
        .transpose()?;
    Ok(MaterializedDependency {
        kind: inferred,
        path: canonical,
        revision: None,
        checksum,
    })
}

pub fn materialize_url(
    name: &str,
    kind: DependencyKind,
    url: &str,
    git_selector: Option<&str>,
    requested_checksum: Option<&str>,
    locked: Option<&LockedSource>,
    cache: &Path,
) -> Result<MaterializedDependency, String> {
    if matches!(kind, DependencyKind::Path) {
        return Err("URL dependency cannot use type 'path'".to_string());
    }
    fs::create_dir_all(&cache)
        .map_err(|error| format!("cannot create package cache '{}': {error}", cache.display()))?;
    let cache_key = sha256_bytes(url.as_bytes());
    let locked_revision = locked.and_then(|entry| entry.revision.as_deref());
    let locked_checksum = locked.and_then(|entry| entry.checksum.as_deref());
    let revision = if git_selector == Some("latest") {
        Some("origin/HEAD")
    } else {
        locked_revision.or(git_selector)
    };
    let checksum = locked_checksum.or(requested_checksum);

    match kind {
        DependencyKind::Git => materialize_git(
            name,
            url,
            revision,
            locked.is_some(),
            git_selector == Some("latest"),
            cache,
            &cache_key,
        ),
        DependencyKind::Archive => materialize_archive(name, url, checksum, cache, &cache_key),
        DependencyKind::Source | DependencyKind::Qzi => {
            materialize_file(name, kind, url, checksum, cache, &cache_key)
        }
        DependencyKind::Path => unreachable!(),
    }
}

fn materialize_git(
    name: &str,
    url: &str,
    revision: Option<&str>,
    locked: bool,
    floating: bool,
    cache: &Path,
    cache_key: &str,
) -> Result<MaterializedDependency, String> {
    let destination = cache.join("git").join(cache_key);
    let cached = destination.join(".git").exists();
    if !cached {
        fs::create_dir_all(destination.parent().unwrap()).map_err(|error| {
            format!(
                "cannot create git package cache '{}': {error}",
                cache.display()
            )
        })?;
        let temporary = temporary_sibling(&destination);
        if temporary.exists() {
            fs::remove_dir_all(&temporary).map_err(|error| {
                format!(
                    "cannot clear temporary package '{}': {error}",
                    temporary.display()
                )
            })?;
        }
        let status = run_git_with_progress(
            Command::new("git")
                .args(["clone", "--progress", "--no-checkout", url])
                .arg(git_path(&temporary)),
            "fetching",
            "fetched",
            name,
            url,
        )
        .map_err(|error| format!("cannot start git for dependency '{name}': {error}"))?;
        if !status.success() {
            return Err(format!("git clone failed for dependency '{name}'"));
        }
        if destination.exists() {
            fs::remove_dir_all(&temporary)
                .map_err(|error| format!("cannot clear duplicate package download: {error}"))?;
        } else {
            fs::rename(&temporary, &destination).map_err(|error| {
                format!("cannot install git dependency '{name}' into cache: {error}")
            })?;
        }
    }
    if cached && (!locked || floating) {
        let status = run_git_with_progress(
            Command::new("git")
                .arg("-C")
                .arg(git_path(&destination))
                .args(["fetch", "--progress", "--tags", "origin"]),
            "updating",
            "updated",
            name,
            url,
        )
        .map_err(|error| format!("cannot update dependency '{name}': {error}"))?;
        if !status.success() {
            return Err(format!("git fetch failed for dependency '{name}'"));
        }
    }
    let checkout = revision.unwrap_or("origin/HEAD");
    let status = Command::new("git")
        .arg("-C")
        .arg(git_path(&destination))
        .args(["checkout", "--quiet", "--detach", checkout])
        .status()
        .map_err(|error| format!("cannot checkout dependency '{name}': {error}"))?;
    if !status.success() {
        return Err(format!(
            "cannot checkout revision '{checkout}' for dependency '{name}'"
        ));
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(git_path(&destination))
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|error| format!("cannot resolve git revision for '{name}': {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "cannot resolve git revision for dependency '{name}'"
        ));
    }
    let resolved_revision = String::from_utf8(output.stdout)
        .map_err(|_| format!("git returned invalid UTF-8 for dependency '{name}'"))?
        .trim()
        .to_string();
    Ok(MaterializedDependency {
        kind: DependencyKind::Git,
        path: find_package_root(&destination)?,
        revision: Some(resolved_revision),
        checksum: None,
    })
}

fn run_git_with_progress(
    command: &mut Command,
    active: &str,
    complete: &str,
    name: &str,
    url: &str,
) -> io::Result<std::process::ExitStatus> {
    let silent =
        OUTPUT_SILENT.load(Ordering::Relaxed) || OUTPUT_NO_PROGRESS.load(Ordering::Relaxed);
    let no_unicode = OUTPUT_NO_UNICODE.load(Ordering::Relaxed);
    let is_tty =
        !OUTPUT_NO_COLOR.load(Ordering::Relaxed) && !no_unicode && crate::progress::stderr_is_tty();
    let started = Instant::now();
    command.stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let stderr = child.stderr.take().expect("Git stderr was piped");
    let (progress_tx, progress_rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(stderr);
        let mut captured = String::new();
        let mut fragment = Vec::new();
        loop {
            fragment.clear();
            let Ok(read) = reader.read_until(b'\r', &mut fragment) else {
                break;
            };
            if read == 0 {
                break;
            }
            let text = String::from_utf8_lossy(&fragment)
                .trim_matches(['\r', '\n'])
                .to_string();
            if !text.is_empty() {
                captured.push_str(&text);
                captured.push('\n');
                if let Some(percent) = git_progress_percent(&text) {
                    let _ = progress_tx.send(percent);
                }
            }
        }
        captured
    });

    if !silent && !is_tty && !no_unicode {
        eprintln!("  ◇  {active:<9}  {name}  ·  {url}");
    } else if !silent && no_unicode {
        eprintln!("[..] {active:<9}  {name}  |  {url}");
    }
    let mut last_percent = None;
    let status = loop {
        match progress_rx.recv_timeout(std::time::Duration::from_millis(50)) {
            Ok(percent) if !silent && is_tty && last_percent != Some(percent) => {
                const WIDTH: usize = 20;
                let filled = percent * WIDTH / 100;
                let bar = format!("{}{}", "━".repeat(filled), "─".repeat(WIDTH - filled));
                eprint!(
                    "\r\x1b[K  \x1b[36m◇\x1b[0m  \x1b[1m{active:<9}\x1b[0m  {name}  \x1b[2m[{bar}]\x1b[0m {percent:>3}%"
                );
                let _ = io::stderr().flush();
                let _ = io::stdout().flush();
                last_percent = Some(percent);
            }
            _ => {}
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
    };
    let captured = reader.join().unwrap_or_default();

    let elapsed = if started.elapsed().as_secs() >= 1 {
        format!("{:.2}s", started.elapsed().as_secs_f64())
    } else {
        format!("{}ms", started.elapsed().as_millis())
    };
    if silent {
        return Ok(status);
    }
    if status.success() {
        if is_tty {
            eprintln!(
                "\r\x1b[K  \x1b[32m◆\x1b[0m  \x1b[1m{complete:<9}\x1b[0m  {name}  \x1b[2m· {elapsed}\x1b[0m"
            );
        } else if no_unicode {
            eprintln!("[ok] {complete:<9}  {name}  |  {elapsed}");
        } else {
            eprintln!("  ◆  {complete:<9}  {name}  ·  {elapsed}");
        }
    } else if is_tty {
        eprintln!(
            "\r\x1b[K  \x1b[31m◆\x1b[0m  \x1b[1m{active:<9}\x1b[0m  {name}  \x1b[2m· failed\x1b[0m"
        );
    } else if no_unicode {
        eprintln!("[fail] {active:<9}  {name}");
    } else {
        eprintln!("  ◆  {active:<9}  {name}  ·  failed");
    }
    if !status.success() && !captured.trim().is_empty() {
        eprint!("{captured}");
    }
    Ok(status)
}

fn git_progress_percent(text: &str) -> Option<usize> {
    let percent = text.find('%')?;
    let digits: String = text[..percent]
        .chars()
        .rev()
        .take_while(|character| character.is_ascii_digit())
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    digits.parse::<usize>().ok().filter(|value| *value <= 100)
}

fn git_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let value = path.to_string_lossy();
        if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = value.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

fn materialize_archive(
    name: &str,
    url: &str,
    expected_checksum: Option<&str>,
    cache: &Path,
    cache_key: &str,
) -> Result<MaterializedDependency, String> {
    let directory = cache.join("archive").join(cache_key);
    let archive_path = directory.with_extension(archive_extension(url));
    let actual_checksum = download_cached(name, url, &archive_path, expected_checksum)?;
    if !directory.join(".quazi-unpacked").exists() {
        eprintln!("  Unpacking {name}");
        let temporary = temporary_sibling(&directory);
        if temporary.exists() {
            fs::remove_dir_all(&temporary)
                .map_err(|error| format!("cannot clear temporary archive directory: {error}"))?;
        }
        fs::create_dir_all(&temporary)
            .map_err(|error| format!("cannot create temporary archive directory: {error}"))?;
        extract_archive(&archive_path, &temporary)?;
        File::create(temporary.join(".quazi-unpacked"))
            .map_err(|error| format!("cannot finish archive extraction: {error}"))?;
        if directory.exists() {
            fs::remove_dir_all(&directory)
                .map_err(|error| format!("cannot replace cached archive: {error}"))?;
        }
        fs::rename(&temporary, &directory)
            .map_err(|error| format!("cannot install archive dependency '{name}': {error}"))?;
    }
    Ok(MaterializedDependency {
        kind: DependencyKind::Archive,
        path: find_package_root(&directory)?,
        revision: None,
        checksum: Some(actual_checksum),
    })
}

fn materialize_file(
    name: &str,
    kind: DependencyKind,
    url: &str,
    expected_checksum: Option<&str>,
    cache: &Path,
    cache_key: &str,
) -> Result<MaterializedDependency, String> {
    let extension = if kind == DependencyKind::Qzi {
        "qzi"
    } else {
        "qz"
    };
    let path = cache
        .join(kind.as_str())
        .join(format!("{cache_key}.{extension}"));
    let checksum = download_cached(name, url, &path, expected_checksum)?;
    Ok(MaterializedDependency {
        kind,
        path,
        revision: None,
        checksum: Some(checksum),
    })
}

fn download_cached(
    name: &str,
    url: &str,
    destination: &Path,
    expected_checksum: Option<&str>,
) -> Result<String, String> {
    if destination.exists() {
        let checksum = sha256_file(destination)?;
        verify_checksum(name, &checksum, expected_checksum)?;
        return Ok(checksum);
    }
    fs::create_dir_all(destination.parent().unwrap()).map_err(|error| {
        format!(
            "cannot create download cache '{}': {error}",
            destination.display()
        )
    })?;
    eprintln!("  Downloading {name}  ·  {url}");
    let response = ureq::get(url)
        .call()
        .map_err(|error| format!("cannot download dependency '{name}' from '{url}': {error}"))?;
    let temporary = temporary_sibling(destination);
    let mut input = response.into_reader();
    let mut output = File::create(&temporary)
        .map_err(|error| format!("cannot create temporary download: {error}"))?;
    io::copy(&mut input, &mut output)
        .map_err(|error| format!("cannot save dependency '{name}': {error}"))?;
    output
        .flush()
        .map_err(|error| format!("cannot flush dependency '{name}': {error}"))?;
    let checksum = sha256_file(&temporary)?;
    verify_checksum(name, &checksum, expected_checksum)?;
    fs::rename(&temporary, destination)
        .map_err(|error| format!("cannot install downloaded dependency '{name}': {error}"))?;
    Ok(checksum)
}

fn verify_checksum(name: &str, actual: &str, expected: Option<&str>) -> Result<(), String> {
    if let Some(expected) = expected {
        let expected = expected.strip_prefix("sha256:").unwrap_or(expected);
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(format!(
                "checksum mismatch for dependency '{name}': expected sha256:{expected}, got sha256:{actual}"
            ));
        }
    }
    Ok(())
}

fn extract_archive(path: &Path, destination: &Path) -> Result<(), String> {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    if name.ends_with(".zip") {
        let file = File::open(path)
            .map_err(|error| format!("cannot open archive '{}': {error}", path.display()))?;
        let mut archive = zip::ZipArchive::new(file)
            .map_err(|error| format!("invalid zip archive '{}': {error}", path.display()))?;
        for index in 0..archive.len() {
            let mut entry = archive
                .by_index(index)
                .map_err(|error| format!("cannot read zip entry: {error}"))?;
            let relative = entry
                .enclosed_name()
                .ok_or_else(|| "zip archive contains an unsafe path".to_string())?;
            let output = destination.join(relative);
            if entry.is_dir() {
                fs::create_dir_all(&output)
                    .map_err(|error| format!("cannot create archive directory: {error}"))?;
            } else {
                if let Some(parent) = output.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|error| format!("cannot create archive directory: {error}"))?;
                }
                let mut file = File::create(&output)
                    .map_err(|error| format!("cannot create archive file: {error}"))?;
                io::copy(&mut entry, &mut file)
                    .map_err(|error| format!("cannot extract archive file: {error}"))?;
            }
        }
        return Ok(());
    }
    let file = File::open(path)
        .map_err(|error| format!("cannot open archive '{}': {error}", path.display()))?;
    let reader: Box<dyn Read> = if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        Box::new(GzDecoder::new(file))
    } else if name.ends_with(".tar") {
        Box::new(file)
    } else {
        return Err(format!(
            "unsupported archive '{}': expected .zip, .tar, .tar.gz, or .tgz",
            path.display()
        ));
    };
    let mut archive = tar::Archive::new(reader);
    for entry in archive
        .entries()
        .map_err(|error| format!("cannot read tar archive: {error}"))?
    {
        let mut entry = entry.map_err(|error| format!("cannot read tar entry: {error}"))?;
        if !entry
            .unpack_in(destination)
            .map_err(|error| format!("cannot extract tar entry: {error}"))?
        {
            return Err("tar archive contains an unsafe path".to_string());
        }
    }
    Ok(())
}

fn find_package_root(extracted: &Path) -> Result<PathBuf, String> {
    if extracted.join("quazi.toml").exists() {
        return extracted
            .canonicalize()
            .map_err(|error| format!("cannot resolve package root: {error}"));
    }
    let mut candidates = fs::read_dir(extracted)
        .map_err(|error| format!("cannot inspect package '{}': {error}", extracted.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && path.join("quazi.toml").exists());
    let root = candidates.next().ok_or_else(|| {
        format!(
            "downloaded package '{}' has no quazi.toml",
            extracted.display()
        )
    })?;
    if candidates.next().is_some() {
        return Err(format!(
            "downloaded package '{}' contains multiple project roots",
            extracted.display()
        ));
    }
    root.canonicalize()
        .map_err(|error| format!("cannot resolve package root: {error}"))
}

fn archive_extension(url: &str) -> &'static str {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    if path.ends_with(".tar.gz") {
        "tar.gz"
    } else if path.ends_with(".tgz") {
        "tgz"
    } else if path.ends_with(".tar") {
        "tar"
    } else {
        "zip"
    }
}

fn temporary_sibling(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("package");
    path.with_file_name(format!(".{name}.{}.tmp", std::process::id()))
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|error| format!("cannot hash '{}': {error}", path.display()))?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("cannot hash '{}': {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::{git_progress_percent, materialize_qzi_interface};
    use crate::bytecode::interface::{QziInterfaceBundle, QziInterfaceModule};
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn parses_real_git_progress_percentages() {
        assert_eq!(
            git_progress_percent("remote: Receiving objects:  42% (21/50)"),
            Some(42)
        );
        assert_eq!(
            git_progress_percent("Resolving deltas: 100% (8/8)"),
            Some(100)
        );
        assert_eq!(git_progress_percent("Cloning into 'dep'..."), None);
    }

    #[test]
    fn materialized_qzi_gateway_loads_impl_only_modules() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "quazi-qzi-impl-interface-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("create test directory");
        let qzi_path = root.join("library.qzi");
        fs::write(&qzi_path, b"interface fixture").expect("write QZI fixture");
        let interface = toml::to_string(&QziInterfaceBundle {
            heap_fixed_array_refs: false,
            modules: vec![
                QziInterfaceModule {
                    name: "types".to_string(),
                    exports: vec!["Api".to_string()],
                    source: "pub struct Api {}\n".to_string(),
                },
                QziInterfaceModule {
                    name: "methods".to_string(),
                    exports: Vec::new(),
                    source: "impl Api { pub fn value(self: Api) i32; }\n".to_string(),
                },
            ],
        })
        .expect("serialize QZI interface");

        let materialized =
            materialize_qzi_interface(&root.join("cache"), "library", &qzi_path, &interface)
                .expect("materialize QZI interface");
        let gateway = fs::read_to_string(materialized.entry).expect("read gateway");
        assert!(gateway.contains("pub import ./types.Api;"));
        assert!(gateway.contains("import ./methods;"));

        let alternate = interface.replace("i32;", "bool;");
        let alternate = materialize_qzi_interface(
            &root.join("cache"),
            "library",
            &qzi_path,
            &alternate,
        )
        .expect("materialize alternate target interface");
        assert_ne!(materialized.root, alternate.root);
        let original = fs::read_to_string(materialized.src_dir.join("methods.qz")).unwrap();
        let alternate = fs::read_to_string(alternate.src_dir.join("methods.qz")).unwrap();
        assert!(original.contains("i32;"));
        assert!(alternate.contains("bool;"));

        fs::remove_dir_all(root).expect("remove test directory");
    }
}
