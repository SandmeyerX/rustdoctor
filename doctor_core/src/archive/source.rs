//! crates.io source acquisition, vendoring, and synthetic wrapper workspaces
//! for archive repositories.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use flate2::read::GzDecoder;
use serde::Serialize;
use tar::Archive;

use crate::archive::catalog::{DocsRsMetadata, read_crate_feature_names, read_docs_rs_metadata};
use crate::hash::sha256_hex;
use crate::project::{absolute_path, path_to_stored};

const USER_AGENT: &str = concat!("rustdoctor/", env!("CARGO_PKG_VERSION"));
const DEFAULT_API_URL: &str = "https://crates.io/api/v1";
const DEFAULT_DOWNLOAD_URL: &str = "https://static.crates.io/crates/{name}/{name}-{version}.crate";
const MAX_CRATE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_API_BYTES: u64 = 16 * 1024 * 1024;
static CACHE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Environment-driven source acquisition settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceConfig {
    /// Disable all network access and rely only on cached `.crate` files.
    pub offline: bool,
    /// Override for the crate cache (`RUSTDOCTOR_CRATE_CACHE`).
    pub cache_dir: Option<PathBuf>,
    /// Override for the crates.io API base (`RUSTDOCTOR_CRATES_IO_API_URL`).
    pub api_url: Option<String>,
    /// Override for the crate download URL template (`RUSTDOCTOR_CRATE_DOWNLOAD_URL`).
    pub download_url: Option<String>,
    /// Override for `CARGO_HOME` used to search Cargo's registry cache.
    pub cargo_home: Option<PathBuf>,
}

impl Default for SourceConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

impl SourceConfig {
    pub fn from_env() -> Self {
        Self {
            offline: env_flag("RUSTDOCTOR_OFFLINE"),
            cache_dir: nonempty_env_path("RUSTDOCTOR_CRATE_CACHE"),
            api_url: nonempty_env_string("RUSTDOCTOR_CRATES_IO_API_URL"),
            download_url: nonempty_env_string("RUSTDOCTOR_CRATE_DOWNLOAD_URL"),
            cargo_home: nonempty_env_path("CARGO_HOME"),
        }
    }

    fn cache_dir(&self, archive_dir: &Path) -> PathBuf {
        self.cache_dir
            .clone()
            .unwrap_or_else(|| archive_dir.join("target").join("crate-cache"))
    }

    fn api_url(&self) -> String {
        self.api_url
            .clone()
            .unwrap_or_else(|| DEFAULT_API_URL.to_string())
            .trim_end_matches('/')
            .to_string()
    }

    fn download_url(&self) -> String {
        self.download_url
            .clone()
            .unwrap_or_else(|| DEFAULT_DOWNLOAD_URL.to_string())
    }

    fn cargo_home(&self) -> Option<PathBuf> {
        self.cargo_home
            .clone()
            .or_else(|| nonempty_env_path("CARGO_HOME"))
            .or_else(|| {
                nonempty_env_path("USERPROFILE")
                    .or_else(|| nonempty_env_path("HOME"))
                    .map(|home| home.join(".cargo"))
            })
    }
}

fn env_flag(name: &str) -> bool {
    env::var(name)
        .ok()
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

fn nonempty_env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn nonempty_env_string(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCrate {
    pub name: String,
    pub version: String,
    /// SHA-256 of the `.crate` archive.
    pub checksum: String,
    /// Directory inside `target/vendor`.
    pub crate_dir: PathBuf,
    pub cache_file: PathBuf,
}

#[derive(Debug, Clone)]
pub struct PreparedWorkspace {
    pub archive_dir: PathBuf,
    pub root_name: String,
    pub root_version: String,
    pub root_package_name: String,
    pub root_dir: PathBuf,
    pub workspace_dir: PathBuf,
    pub manifest_path: PathBuf,
    pub vendor_dir: PathBuf,
    pub cargo_config: Vec<String>,
    pub crates: Vec<ResolvedCrate>,
    pub root_crate_names: Vec<String>,
    pub docs_rs: DocsRsMetadata,
    /// Whether an existing project `Cargo.lock` was injected into the
    /// generated wrapper workspace.
    pub lock_injected: bool,
}

impl PreparedWorkspace {
    pub fn crate_dir(&self, package_name: &str, version: &str) -> Option<&Path> {
        self.crates
            .iter()
            .find(|item| item.name == package_name && item.version == version)
            .map(|item| item.crate_dir.as_path())
    }

    pub fn workspace_lock_path(&self) -> PathBuf {
        self.workspace_dir.join("Cargo.lock")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LockPackage {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
}

fn parse_lock_packages(text: &str) -> Vec<LockPackage> {
    let mut packages = Vec::new();
    let mut in_package = false;
    let mut name: Option<String> = None;
    let mut version: Option<String> = None;
    let mut source: Option<String> = None;
    let mut checksum: Option<String> = None;

    fn flush(
        packages: &mut Vec<LockPackage>,
        name: &mut Option<String>,
        version: &mut Option<String>,
        source: &mut Option<String>,
        checksum: &mut Option<String>,
    ) {
        if let (Some(name), Some(version)) = (name.take(), version.take()) {
            packages.push(LockPackage {
                name,
                version,
                source: source.take(),
                checksum: checksum.take(),
            });
        } else {
            *name = None;
            *version = None;
            *source = None;
            *checksum = None;
        }
    }

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') {
            if in_package {
                flush(
                    &mut packages,
                    &mut name,
                    &mut version,
                    &mut source,
                    &mut checksum,
                );
            }
            in_package = line == "[[package]]";
            continue;
        }
        if !in_package {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        let Some(value) = value
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
        else {
            continue;
        };
        match key.trim() {
            "name" => name = Some(value.to_string()),
            "version" => version = Some(value.to_string()),
            "source" => source = Some(value.to_string()),
            "checksum" => checksum = Some(value.to_string()),
            _ => {}
        }
    }
    if in_package {
        flush(
            &mut packages,
            &mut name,
            &mut version,
            &mut source,
            &mut checksum,
        );
    }
    packages
}

fn lock_has_root(text: &str, name: &str, version: &str) -> bool {
    parse_lock_packages(text)
        .iter()
        .any(|package| package.name == name && package.version == version)
}

fn lock_checksums(packages: &[LockPackage], name: &str, version: &str) -> Vec<String> {
    packages
        .iter()
        .filter(|package| package.name == name && package.version == version)
        .filter_map(|package| package.checksum.clone())
        .collect()
}

fn validate_package_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
    {
        return Err(format!(
            "invalid crate name {name:?}: expected ASCII letters, digits, '-' or '_'"
        ));
    }
    Ok(())
}

fn validate_version(version: &str) -> Result<(), String> {
    semver::Version::parse(version)
        .map(|_| ())
        .map_err(|error| format!("invalid semver version {version:?}: {error}"))
}

fn parse_lock_version(version: &str) -> Option<semver::Version> {
    semver::Version::parse(version).ok()
}

fn sort_versions_stable_first_desc(mut versions: Vec<semver::Version>) -> Vec<semver::Version> {
    versions.sort_by(|left, right| right.cmp(left));
    versions.sort_by_key(|version| !version.pre.is_empty());
    versions.dedup();
    versions
}

fn parse_available_versions(raw: Vec<String>) -> Vec<semver::Version> {
    let mut versions: Vec<semver::Version> = raw
        .into_iter()
        .filter_map(|value| semver::Version::parse(value.trim()).ok())
        .collect();
    versions = sort_versions_stable_first_desc(versions);
    versions
}

fn matching_versions(versions: &[semver::Version], req: &semver::VersionReq) -> Vec<String> {
    let mut matched: Vec<semver::Version> = versions
        .iter()
        .filter(|version| req.matches(version))
        .cloned()
        .collect();
    matched = sort_versions_stable_first_desc(matched);
    matched
        .into_iter()
        .map(|version| version.to_string())
        .collect()
}

fn http_get_bytes(url: &str, limit: u64) -> Result<Vec<u8>, String> {
    let mut response = ureq::get(url)
        .config()
        .timeout_global(Some(std::time::Duration::from_secs(120)))
        .build()
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|error| format!("GET {url} failed: {error}"))?;
    response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|error| format!("failed to read response body from {url}: {error}"))
}

#[derive(Debug, Clone)]
struct ApiCrateVersion {
    num: String,
}

fn api_crate_versions(config: &SourceConfig, name: &str) -> Result<Vec<ApiCrateVersion>, String> {
    let url = format!("{}/crates/{}", config.api_url(), name);
    let bytes = http_get_bytes(&url, MAX_API_BYTES)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{url}: invalid JSON response: {error}"))?;
    let mut versions = Vec::new();
    if let Some(array) = value.get("versions").and_then(serde_json::Value::as_array) {
        for entry in array {
            if entry
                .get("yanked")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            let Some(num) = entry.get("num").and_then(serde_json::Value::as_str) else {
                continue;
            };
            if semver::Version::parse(num).is_err() {
                continue;
            }
            versions.push(ApiCrateVersion {
                num: num.to_string(),
            });
        }
    }
    if versions.is_empty()
        && let Some(krate) = value.get("crate")
    {
        let candidate = krate
            .get("max_stable_version")
            .and_then(serde_json::Value::as_str)
            .or_else(|| krate.get("max_version").and_then(serde_json::Value::as_str));
        if let Some(num) = candidate
            && semver::Version::parse(num).is_ok()
        {
            versions.push(ApiCrateVersion {
                num: num.to_string(),
            });
        }
    }
    if versions.is_empty() {
        return Err(format!(
            "{url}: crates.io API response contains no versions for {name}"
        ));
    }
    Ok(versions)
}

fn api_lookup_checksum(config: &SourceConfig, name: &str, version: &str) -> Option<String> {
    if config.offline {
        return None;
    }
    let url = format!("{}/{}/{}", config.api_url(), name, version);
    let bytes = http_get_bytes(&url, MAX_API_BYTES).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value
        .get("version")
        .and_then(|entry| entry.get("checksum"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| value.get("checksum").and_then(serde_json::Value::as_str))
        .map(str::to_string)
        .filter(|value| !value.trim().is_empty())
}

fn push_cache_versions(out: &mut BTreeSet<String>, dir: &Path, name: &str, prefix_match: bool) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    for entry in read_dir.filter_map(Result::ok) {
        let Some(file_name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if prefix_match {
            let Some(rest) = file_name
                .strip_prefix(name)
                .and_then(|rest| rest.strip_prefix('-'))
            else {
                continue;
            };
            let Some(version) = rest.strip_suffix(".crate") else {
                continue;
            };
            if semver::Version::parse(version).is_ok() {
                out.insert(version.to_string());
            }
        } else {
            // Structured cache layout: <cache>/<name>/<version>/<name>-<version>.crate
            let version_dir = entry.path();
            if !version_dir.is_dir() {
                continue;
            }
            let expected = format!("{name}-{file_name}.crate");
            if version_dir.join(&expected).is_file() && semver::Version::parse(&file_name).is_ok() {
                out.insert(file_name);
            }
        }
    }
}

fn cache_versions(archive_dir: &Path, name: &str, config: &SourceConfig) -> Vec<String> {
    let mut found = BTreeSet::new();
    let cache = config.cache_dir(archive_dir);
    push_cache_versions(&mut found, &cache.join(name), name, false);
    push_cache_versions(&mut found, &cache, name, true);
    if let Some(cargo_home) = config.cargo_home() {
        let registry_cache = cargo_home.join("registry").join("cache");
        if let Ok(read_dir) = fs::read_dir(&registry_cache) {
            let mut dirs: Vec<PathBuf> = read_dir
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect();
            dirs.sort();
            for dir in dirs {
                push_cache_versions(&mut found, &dir, name, true);
            }
        }
    }
    found.into_iter().collect()
}

fn available_versions(
    archive_dir: &Path,
    name: &str,
    config: &SourceConfig,
) -> Vec<semver::Version> {
    let mut raw = cache_versions(archive_dir, name, config);
    if !config.offline
        && let Ok(api_versions) = api_crate_versions(config, name)
    {
        raw.extend(api_versions.into_iter().map(|version| version.num));
    }
    parse_available_versions(raw)
}

/// Resolve the latest non-yanked version of `name`, falling back to cached
/// `.crate` files when offline or when the crates.io API is unavailable.
pub fn latest_version(
    archive_dir: &Path,
    name: &str,
    config: &SourceConfig,
) -> Result<String, String> {
    validate_package_name(name)?;
    let archive_dir = absolute_path(archive_dir)?;
    let mut api_error = None;
    if !config.offline {
        match api_crate_versions(config, name) {
            Ok(versions) => {
                let parsed = parse_available_versions(
                    versions.into_iter().map(|version| version.num).collect(),
                );
                if let Some(version) = parsed.first() {
                    return Ok(version.to_string());
                }
            }
            Err(error) => api_error = Some(error),
        }
    }
    let cached = parse_available_versions(cache_versions(&archive_dir, name, config));
    if let Some(version) = cached.first() {
        return Ok(version.to_string());
    }
    let mut message = format!(
        "failed to resolve latest version for crate {name}: no cached .crate files found in {}",
        config.cache_dir(&archive_dir).display()
    );
    if config.offline {
        message.push_str(" (offline mode)");
    } else if let Some(error) = api_error {
        message.push_str(&format!("; crates.io API error: {error}"));
    }
    Err(message)
}

fn cache_candidates(
    archive_dir: &Path,
    name: &str,
    version: &str,
    config: &SourceConfig,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let cache = config.cache_dir(archive_dir);
    out.push(
        cache
            .join(name)
            .join(version)
            .join(format!("{name}-{version}.crate")),
    );
    out.push(cache.join(format!("{name}-{version}.crate")));
    if let Some(cargo_home) = config.cargo_home() {
        let registry_cache = cargo_home.join("registry").join("cache");
        if let Ok(read_dir) = fs::read_dir(&registry_cache) {
            let mut dirs: Vec<PathBuf> = read_dir
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect();
            dirs.sort();
            for dir in dirs {
                out.push(dir.join(format!("{name}-{version}.crate")));
            }
        }
    }
    out
}

fn sidecar_checksum(crate_file: &Path) -> Option<String> {
    let mut sidecar = crate_file.as_os_str().to_os_string();
    sidecar.push(".sha256");
    let text = fs::read_to_string(PathBuf::from(sidecar)).ok()?;
    let trimmed = text.trim().to_ascii_lowercase();
    if trimmed.len() == 64 && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(trimmed)
    } else {
        None
    }
}

fn checksum_matches_expected(actual: &str, expected: &[String]) -> Result<(), String> {
    for value in expected {
        let normalized = value
            .trim()
            .trim_start_matches("sha256:")
            .to_ascii_lowercase();
        if !normalized.is_empty() && normalized != actual {
            return Err(format!(
                "checksum mismatch: expected {normalized}, got {actual}"
            ));
        }
    }
    Ok(())
}

struct FetchedCrate {
    bytes: Vec<u8>,
    checksum: String,
    cache_file: PathBuf,
}

fn write_atomic_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{}: missing parent directory", path.display()))?;
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    let nonce = CACHE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(
        ".{}.tmp-{}-{nonce}",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "crate".to_string()),
        std::process::id()
    ));
    fs::write(&temp, bytes).map_err(|error| format!("{}: {error}", temp.display()))?;
    if let Err(error) = fs::rename(&temp, path) {
        let backup = parent.join(format!(
            ".{}.bak-{}-{nonce}",
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "crate".to_string()),
            std::process::id()
        ));
        let moved = if path.exists() {
            fs::rename(path, &backup).is_ok()
        } else {
            false
        };
        match fs::rename(&temp, path) {
            Ok(()) => {
                if moved {
                    let _ = fs::remove_file(&backup);
                }
            }
            Err(second) => {
                if moved {
                    let _ = fs::rename(&backup, path);
                }
                let _ = fs::remove_file(&temp);
                return Err(format!("{}: {second}", path.display()));
            }
        }
        return Err(format!("{}: {error}", path.display()));
    }
    Ok(())
}

fn fetch_crate(
    archive_dir: &Path,
    name: &str,
    version: &str,
    expected_checksums: &[String],
    config: &SourceConfig,
) -> Result<FetchedCrate, String> {
    let mut last_error: Option<String> = None;
    for candidate in cache_candidates(archive_dir, name, version, config) {
        if !candidate.is_file() {
            continue;
        }
        let metadata = match fs::metadata(&candidate) {
            Ok(metadata) => metadata,
            Err(error) => {
                last_error = Some(format!("{}: {error}", candidate.display()));
                continue;
            }
        };
        if metadata.len() > MAX_CRATE_BYTES {
            last_error = Some(format!(
                "{}: crate archive exceeds {} bytes",
                candidate.display(),
                MAX_CRATE_BYTES
            ));
            continue;
        }
        let bytes = match fs::read(&candidate) {
            Ok(bytes) => bytes,
            Err(error) => {
                last_error = Some(format!("{}: {error}", candidate.display()));
                continue;
            }
        };
        let actual = sha256_hex(&bytes);
        if let Some(sidecar) = sidecar_checksum(&candidate)
            && sidecar != actual
        {
            last_error = Some(format!(
                "{}: cached crate checksum mismatch (sidecar {sidecar}, actual {actual})",
                candidate.display()
            ));
            continue;
        }
        if let Err(error) = checksum_matches_expected(&actual, expected_checksums) {
            last_error = Some(format!("{}: {error}", candidate.display()));
            continue;
        }
        return Ok(FetchedCrate {
            bytes,
            checksum: actual,
            cache_file: candidate,
        });
    }

    if config.offline {
        let mut message = format!(
            "crate {name}@{version} is not available in the local crate cache ({})",
            config.cache_dir(archive_dir).display()
        );
        if let Some(error) = last_error {
            message.push_str(&format!(": {error}"));
        }
        message.push_str("; offline mode is enabled");
        return Err(message);
    }

    let url = config
        .download_url()
        .replace("{name}", name)
        .replace("{version}", version);
    let bytes = http_get_bytes(&url, MAX_CRATE_BYTES).map_err(|error| {
        let cache_hint = last_error
            .as_deref()
            .map(|cached| format!("; cached copies rejected: {cached}"))
            .unwrap_or_default();
        format!("failed to download crate {name}@{version}: {error}{cache_hint}")
    })?;
    if bytes.len() as u64 > MAX_CRATE_BYTES {
        return Err(format!(
            "downloaded crate {name}@{version} exceeds {MAX_CRATE_BYTES} bytes"
        ));
    }
    let actual = sha256_hex(&bytes);
    checksum_matches_expected(&actual, expected_checksums)
        .map_err(|error| format!("crate {name}@{version}: {error}"))?;
    if let Some(api_checksum) = api_lookup_checksum(config, name, version)
        && api_checksum.to_ascii_lowercase() != actual
    {
        return Err(format!(
            "crate {name}@{version}: downloaded archive checksum {actual} does not match crates.io API checksum {api_checksum}"
        ));
    }
    let cache_file = config
        .cache_dir(archive_dir)
        .join(name)
        .join(version)
        .join(format!("{name}-{version}.crate"));
    if let Err(error) = write_atomic_bytes(&cache_file, &bytes) {
        last_error = Some(error);
    }
    let mut sidecar = cache_file.as_os_str().to_os_string();
    sidecar.push(".sha256");
    let _ = fs::write(PathBuf::from(sidecar), format!("{actual}\n"));
    if let Some(error) = last_error {
        // The download is verified and usable even if the cache could not be
        // updated (for example, a read-only cache directory).
        let _ = error;
    }
    Ok(FetchedCrate {
        bytes,
        checksum: actual,
        cache_file,
    })
}

fn validate_archive_path(path: &Path, origin: &Path) -> Result<(), String> {
    for component in path.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            _ => {
                return Err(format!(
                    "unsafe path {} in crate archive {}",
                    path.display(),
                    origin.display()
                ));
            }
        }
    }
    Ok(())
}

fn extract_crate_archive(
    bytes: &[u8],
    expected_top: &str,
    staging: &Path,
    package_checksum: &str,
) -> Result<(), String> {
    let decoder = GzDecoder::new(bytes);
    let mut archive = Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|error| format!("invalid .crate gzip/tar archive: {error}"))?;
    let mut count = 0usize;
    for entry in entries {
        let mut entry = entry.map_err(|error| format!("invalid .crate tar entry: {error}"))?;
        let entry_type = entry.header().entry_type();
        let raw_path = entry
            .path()
            .map_err(|error| format!("invalid path in .crate archive: {error}"))?
            .into_owned();
        validate_archive_path(&raw_path, &raw_path)?;
        let mut components = raw_path.components();
        let Some(Component::Normal(first)) = components.next() else {
            return Err(format!(
                "crate archive entry {} is missing the top-level directory",
                raw_path.display()
            ));
        };
        if first != expected_top {
            return Err(format!(
                "crate archive entry {} is outside expected top-level directory {expected_top:?}",
                raw_path.display()
            ));
        }
        let relative: PathBuf = components.as_path().to_path_buf();
        if relative.as_os_str().is_empty() {
            continue;
        }
        let destination = staging.join(&relative);
        if entry_type.is_dir() {
            fs::create_dir_all(&destination)
                .map_err(|error| format!("{}: {error}", destination.display()))?;
            continue;
        }
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            return Err(format!(
                "crate archive contains unsupported link entry {}",
                raw_path.display()
            ));
        }
        if !entry_type.is_file() {
            continue;
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        }
        let mut file = fs::File::create(&destination)
            .map_err(|error| format!("{}: {error}", destination.display()))?;
        std::io::copy(&mut entry, &mut file)
            .map_err(|error| format!("{}: {error}", destination.display()))?;
        count += 1;
    }
    if count == 0 || !staging.join("Cargo.toml").is_file() {
        return Err("crate archive did not contain a Cargo.toml manifest".to_string());
    }
    let files = collect_checksum_files(staging)?;
    let checksums = serde_json::json!({
        "files": files,
        "package": package_checksum,
    });
    let checksum_path = staging.join(".cargo-checksum.json");
    let text = serde_json::to_string(&checksums)
        .map_err(|error| format!("failed to serialize .cargo-checksum.json: {error}"))?;
    fs::write(&checksum_path, text)
        .map_err(|error| format!("{}: {error}", checksum_path.display()))?;
    Ok(())
}

fn collect_checksum_files(root: &Path) -> Result<BTreeMap<String, String>, String> {
    fn visit(root: &Path, dir: &Path, files: &mut BTreeMap<String, String>) -> Result<(), String> {
        let read_dir = fs::read_dir(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        let mut entries: Vec<_> = read_dir
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("{}: {error}", dir.display()))?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|error| format!("{}: {error}", path.display()))?;
            if file_type.is_dir() {
                visit(root, &path, files)?;
            } else if file_type.is_file() {
                if path
                    .file_name()
                    .is_some_and(|name| name == ".cargo-checksum.json")
                {
                    continue;
                }
                let relative = path
                    .strip_prefix(root)
                    .map_err(|error| format!("{}: {error}", path.display()))?;
                let relative = path_to_stored(relative);
                let bytes =
                    fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
                files.insert(relative, sha256_hex(&bytes));
            }
        }
        Ok(())
    }
    let mut files = BTreeMap::new();
    visit(root, root, &mut files)?;
    Ok(files)
}

fn vendor_checksum_matches(crate_dir: &Path, expected: &str) -> bool {
    let checksum_path = crate_dir.join(".cargo-checksum.json");
    let Ok(text) = fs::read_to_string(&checksum_path) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    value.get("package").and_then(serde_json::Value::as_str) == Some(expected)
        && crate_dir.join("Cargo.toml").is_file()
}

fn ensure_vendor_crate(
    archive_dir: &Path,
    name: &str,
    version: &str,
    expected_checksums: &[String],
    config: &SourceConfig,
) -> Result<ResolvedCrate, String> {
    validate_package_name(name)?;
    validate_version(version)?;
    let fetched = fetch_crate(archive_dir, name, version, expected_checksums, config)?;
    let vendor_dir = archive_dir.join("target").join("vendor");
    fs::create_dir_all(&vendor_dir)
        .map_err(|error| format!("{}: {error}", vendor_dir.display()))?;
    let dir_name = format!("{name}-{version}");
    let crate_dir = vendor_dir.join(&dir_name);
    if !vendor_checksum_matches(&crate_dir, &fetched.checksum) {
        let nonce = CACHE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let staging = vendor_dir.join(format!(".{dir_name}.tmp-{}-{nonce}", std::process::id()));
        if staging.exists() {
            let _ = fs::remove_dir_all(&staging);
        }
        fs::create_dir_all(&staging).map_err(|error| format!("{}: {error}", staging.display()))?;
        let result = extract_crate_archive(&fetched.bytes, &dir_name, &staging, &fetched.checksum);
        if let Err(error) = result {
            let _ = fs::remove_dir_all(&staging);
            return Err(format!(
                "failed to unpack crate {name}@{version} from {}: {error}",
                fetched.cache_file.display()
            ));
        }
        if crate_dir.exists() {
            fs::remove_dir_all(&crate_dir)
                .map_err(|error| format!("{}: {error}", crate_dir.display()))?;
        }
        fs::rename(&staging, &crate_dir).map_err(|error| {
            let _ = fs::remove_dir_all(&staging);
            format!("{}: {error}", crate_dir.display())
        })?;
    }
    Ok(ResolvedCrate {
        name: name.to_string(),
        version: version.to_string(),
        checksum: fetched.checksum,
        crate_dir,
        cache_file: fetched.cache_file,
    })
}

#[derive(Debug, Clone)]
struct DependencySpec {
    package: String,
    req: String,
}

fn collect_dependency_table(
    table: &toml::Table,
    origin: &str,
    out: &mut Vec<DependencySpec>,
) -> Result<(), String> {
    for (key, value) in table {
        let (package, version) = match value {
            toml::Value::String(version) => (key.clone(), Some(version.clone())),
            toml::Value::Table(spec) => {
                let package = spec
                    .get("package")
                    .and_then(toml::Value::as_str)
                    .unwrap_or(key)
                    .to_string();
                let version = spec
                    .get("version")
                    .and_then(toml::Value::as_str)
                    .map(str::to_string);
                if version.is_none() {
                    if spec.get("path").is_some() || spec.get("git").is_some() {
                        return Err(format!(
                            "{origin}: dependency {key:?} uses a path/git source; archive source acquisition only supports registry dependencies with a version requirement"
                        ));
                    }
                }
                (package, version)
            }
            _ => {
                return Err(format!(
                    "{origin}: dependency {key:?} has an unsupported TOML value"
                ));
            }
        };
        let Some(version) = version else {
            return Err(format!(
                "{origin}: dependency {key:?} ({package}) is missing a version requirement"
            ));
        };
        semver::VersionReq::parse(version.trim()).map_err(|error| {
            format!(
                "{origin}: dependency {key:?} has invalid version requirement {version:?}: {error}"
            )
        })?;
        out.push(DependencySpec {
            package,
            req: version.trim().to_string(),
        });
    }
    Ok(())
}

fn read_manifest_dependencies(crate_dir: &Path) -> Result<Vec<DependencySpec>, String> {
    let manifest_path = crate_dir.join("Cargo.toml");
    let text = fs::read_to_string(&manifest_path)
        .map_err(|error| format!("{}: {error}", manifest_path.display()))?;
    let value: toml::Value = toml::from_str(&text)
        .map_err(|error| format!("{}: invalid Cargo.toml: {error}", manifest_path.display()))?;
    let origin = manifest_path.display().to_string();
    let mut out = Vec::new();
    for section in ["dependencies", "build-dependencies"] {
        if let Some(table) = value.get(section).and_then(toml::Value::as_table) {
            collect_dependency_table(table, &origin, &mut out)?;
        }
    }
    if let Some(targets) = value.get("target").and_then(toml::Value::as_table) {
        for target in targets.values() {
            for section in ["dependencies", "build-dependencies"] {
                if let Some(table) = target.get(section).and_then(toml::Value::as_table) {
                    collect_dependency_table(table, &origin, &mut out)?;
                }
            }
        }
    }
    let mut seen = HashSet::new();
    out.retain(|spec| seen.insert((spec.package.clone(), spec.req.clone())));
    Ok(out)
}

fn read_package_name(crate_dir: &Path) -> Result<String, String> {
    let manifest_path = crate_dir.join("Cargo.toml");
    let text = fs::read_to_string(&manifest_path)
        .map_err(|error| format!("{}: {error}", manifest_path.display()))?;
    let value: toml::Value = toml::from_str(&text)
        .map_err(|error| format!("{}: invalid Cargo.toml: {error}", manifest_path.display()))?;
    let name = value
        .get("package")
        .and_then(|package| package.get("name"))
        .and_then(toml::Value::as_str)
        .ok_or_else(|| format!("{}: missing [package].name", manifest_path.display()))?;
    Ok(name.to_string())
}

#[derive(Debug, Clone)]
enum VersionNeed {
    Exact(String),
    Req(semver::VersionReq),
}

fn lock_registry_packages(lock_text: &str) -> Result<Vec<LockPackage>, String> {
    let packages = parse_lock_packages(lock_text);
    let mut selected = Vec::new();
    for package in packages {
        let Some(source) = package.source.as_deref() else {
            // Local workspace members such as the synthetic wrapper crates have
            // no source or checksum and are not vendored from crates.io.
            continue;
        };
        if !source.starts_with("registry+") {
            return Err(format!(
                "Cargo.lock package {}@{} uses unsupported source {source:?}; archive source acquisition only supports registry dependencies",
                package.name, package.version
            ));
        }
        validate_package_name(&package.name)?;
        validate_version(&package.version)?;
        selected.push(package);
    }
    Ok(selected)
}

fn locked_closure_packages(
    lock_text: &str,
    root_name: &str,
    root_version: &str,
) -> Result<Option<Vec<LockPackage>>, String> {
    if !lock_has_root(lock_text, root_name, root_version) {
        return Ok(None);
    }
    let selected = lock_registry_packages(lock_text)?;
    if !selected
        .iter()
        .any(|package| package.name == root_name && package.version == root_version)
    {
        return Ok(None);
    }
    Ok(Some(selected))
}

fn vendor_locked_closure(
    archive_dir: &Path,
    packages: &[LockPackage],
    config: &SourceConfig,
) -> Result<Vec<ResolvedCrate>, String> {
    let mut seen = HashSet::new();
    let mut fetched = Vec::new();
    for package in packages {
        if !seen.insert((package.name.clone(), package.version.clone())) {
            continue;
        }
        let expected: Vec<String> = package.checksum.clone().into_iter().collect();
        fetched.push(ensure_vendor_crate(
            archive_dir,
            &package.name,
            &package.version,
            &expected,
            config,
        )?);
    }
    fetched.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then_with(|| left.version.cmp(&right.version))
    });
    Ok(fetched)
}

fn vendor_crate_closure(
    archive_dir: &Path,
    root_name: &str,
    root_version: &str,
    lock_text: Option<&str>,
    config: &SourceConfig,
) -> Result<Vec<ResolvedCrate>, String> {
    validate_package_name(root_name)?;
    validate_version(root_version)?;
    if let Some(lock_text) = lock_text
        && let Some(locked_packages) = locked_closure_packages(lock_text, root_name, root_version)?
    {
        return vendor_locked_closure(archive_dir, &locked_packages, config);
    }
    let lock_packages = lock_text.map(parse_lock_packages).unwrap_or_default();
    let mut queue = VecDeque::new();
    queue.push_back((
        root_name.to_string(),
        VersionNeed::Exact(root_version.to_string()),
    ));
    let mut fetched: BTreeMap<(String, String), ResolvedCrate> = BTreeMap::new();
    let mut queued: HashSet<(String, String)> = HashSet::new();

    while let Some((name, need)) = queue.pop_front() {
        if let Some((_, version)) = match &need {
            VersionNeed::Exact(version) => Some((name.clone(), version.clone())),
            VersionNeed::Req(_) => None,
        } {
            if fetched.contains_key(&(name.clone(), version.clone())) {
                continue;
            }
        }
        let already_satisfies = match &need {
            VersionNeed::Exact(_) => false,
            VersionNeed::Req(req) => fetched.keys().any(|(fetched_name, version)| {
                fetched_name == &name
                    && parse_lock_version(version)
                        .map(|parsed| req.matches(&parsed))
                        .unwrap_or(false)
            }),
        };
        if already_satisfies {
            continue;
        }

        let candidates: Vec<String> = match &need {
            VersionNeed::Exact(version) => vec![version.clone()],
            VersionNeed::Req(req) => {
                let locked: Vec<semver::Version> = lock_packages
                    .iter()
                    .filter(|package| package.name == name && package.checksum.is_some())
                    .filter_map(|package| parse_lock_version(&package.version))
                    .filter(|version| req.matches(version))
                    .collect();
                let mut candidates: Vec<String> = sort_versions_stable_first_desc(locked)
                    .into_iter()
                    .map(|version| version.to_string())
                    .collect();
                let available = available_versions(archive_dir, &name, config);
                for version in matching_versions(&available, req) {
                    if !candidates.contains(&version) {
                        candidates.push(version);
                    }
                }
                candidates
            }
        };

        if candidates.is_empty() {
            return Err(format!(
                "dependency {name} ({}) has no known versions in Cargo.lock, crate cache, or crates.io",
                match &need {
                    VersionNeed::Exact(version) => format!("={version}"),
                    VersionNeed::Req(req) => req.to_string(),
                }
            ));
        }

        let mut errors = Vec::new();
        let mut chosen: Option<ResolvedCrate> = None;
        for version in candidates {
            if fetched.contains_key(&(name.clone(), version.clone())) {
                chosen = fetched.get(&(name.clone(), version.clone())).cloned();
                break;
            }
            let expected = lock_checksums(&lock_packages, &name, &version);
            match ensure_vendor_crate(archive_dir, &name, &version, &expected, config) {
                Ok(resolved) => {
                    chosen = Some(resolved);
                    break;
                }
                Err(error) => errors.push(format!("{name}@{version}: {error}")),
            }
        }
        let Some(resolved) = chosen else {
            return Err(format!(
                "failed to resolve crate {name} ({}) while vendoring dependencies for {root_name}@{root_version}: {}",
                match &need {
                    VersionNeed::Exact(version) => format!("={version}"),
                    VersionNeed::Req(req) => req.to_string(),
                },
                errors.join("; ")
            ));
        };
        if queued.insert((resolved.name.clone(), resolved.version.clone())) {
            let dependencies = read_manifest_dependencies(&resolved.crate_dir)?;
            for dependency in dependencies {
                let req = semver::VersionReq::parse(&dependency.req).map_err(|error| {
                    format!(
                        "{}: invalid dependency requirement {}: {error}",
                        resolved.crate_dir.display(),
                        dependency.req
                    )
                })?;
                if !queued.contains(&(dependency.package.clone(), String::new())) {
                    // Queue the dependency requirement; deduplication is by
                    // selected version once it has been resolved.
                    let _ = &dependency.package;
                }
                queue.push_back((dependency.package, VersionNeed::Req(req)));
            }
        }
        fetched.insert((resolved.name.clone(), resolved.version.clone()), resolved);
    }

    Ok(fetched.into_values().collect())
}

/// Ensure the full dependency closure of `name@version` is vendored under
/// `<archive>/target/vendor` without generating a wrapper workspace.
pub fn vendor_closure_for(
    archive_dir: &Path,
    name: &str,
    version: &str,
    lock_text: Option<&str>,
    config: &SourceConfig,
) -> Result<Vec<ResolvedCrate>, String> {
    let archive_dir = absolute_path(archive_dir)?;
    vendor_crate_closure(&archive_dir, name, version, lock_text, config)
}

/// Ensure every registry package pinned in `lock_text` is vendored under
/// `<archive>/target/vendor`. Site builds use project lockfiles so generated
/// HTML always matches the versions recorded in the archive manifest.
pub fn vendor_lock_packages(
    archive_dir: &Path,
    lock_text: &str,
    config: &SourceConfig,
) -> Result<Vec<ResolvedCrate>, String> {
    let archive_dir = absolute_path(archive_dir)?;
    let packages = lock_registry_packages(lock_text)?;
    vendor_locked_closure(&archive_dir, &packages, config)
}

/// Convert a path into the forward-slash form used in Cargo `--config` values.
pub fn cargo_config_for_vendor(vendor_dir: &Path) -> Vec<String> {
    let directory = path_to_stored(vendor_dir);
    vec![
        "source.crates-io.replace-with=\"vendored-sources\"".to_string(),
        format!(
            "source.vendored-sources.directory={}",
            serde_json::to_string(&directory).unwrap_or_else(|_| format!("\"{directory}\""))
        ),
    ]
}

fn toml_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| format!("\"{value}\""))
}

fn wrapper_manifest(
    root_package_name: &str,
    root_version: &str,
    root_features: &[String],
    default_features: bool,
) -> String {
    let mut out = String::new();
    out.push_str("[package]\n");
    out.push_str("name = \"ws-wrapper\"\n");
    out.push_str("version = \"0.0.0\"\n");
    out.push_str("edition = \"2021\"\n");
    out.push_str("publish = false\n\n");
    out.push_str("[workspace]\n");
    out.push_str("resolver = \"2\"\n\n");
    out.push_str("[lib]\n");
    out.push_str("path = \"src/lib.rs\"\n\n");
    out.push_str("[dependencies]\n");
    out.push_str(&format!(
        "root_crate = {{ package = {}, version = {}, default-features = {} }}\n",
        toml_string(root_package_name),
        toml_string(&format!("={root_version}")),
        if default_features { "true" } else { "false" }
    ));
    if !root_features.is_empty() {
        out.push_str("\n[features]\n");
        let mut features = root_features.to_vec();
        features.sort();
        features.dedup();
        for feature in features {
            out.push_str(&format!(
                "{} = [{}]\n",
                toml_string(&feature),
                toml_string(&format!("root_crate/{feature}"))
            ));
        }
    }
    out
}

/// Vendor the dependency closure and create the synthetic wrapper workspace
/// for a root crate. Any existing `Cargo.lock` is injected only when it
/// belongs to the same root package/version.
pub fn prepare_workspace(
    archive_dir: &Path,
    root_name: &str,
    root_version: &str,
    existing_lock: Option<&Path>,
    _target_triple: &str,
    requested_features: &[String],
    all_features: bool,
    default_features: bool,
    config: &SourceConfig,
) -> Result<PreparedWorkspace, String> {
    let archive_dir = absolute_path(archive_dir)?;
    validate_package_name(root_name)?;
    validate_version(root_version)?;
    let lock_text = existing_lock
        .and_then(|path| fs::read_to_string(path).ok())
        .filter(|text| lock_has_root(text, root_name, root_version));
    let crates = vendor_crate_closure(
        &archive_dir,
        root_name,
        root_version,
        lock_text.as_deref(),
        config,
    )?;
    let root_crate = crates
        .iter()
        .find(|item| item.name == root_name && item.version == root_version)
        .ok_or_else(|| {
            format!(
                "internal error: vendored closure is missing root crate {root_name}@{root_version}"
            )
        })?;
    let root_dir = root_crate.crate_dir.clone();
    let root_package_name = read_package_name(&root_dir)?;
    let root_crate_names = read_crate_feature_names(&root_dir)?;
    // Expose only the features selected by the catalog unless --all-features is
    // requested. Mirroring every root feature makes Cargo resolve optional
    // dependencies that are never enabled, which breaks lock-driven vendoring.
    let wrapper_features: Vec<String> = if all_features {
        root_crate_names.clone()
    } else {
        requested_features.to_vec()
    };
    let docs_rs = read_docs_rs_metadata(&root_dir)?;
    let workspace_dir = archive_dir.join("target").join("workspace").join(root_name);
    if workspace_dir.exists() {
        fs::remove_dir_all(&workspace_dir)
            .map_err(|error| format!("{}: {error}", workspace_dir.display()))?;
    }
    fs::create_dir_all(workspace_dir.join("src"))
        .map_err(|error| format!("{}: {error}", workspace_dir.display()))?;
    let manifest_path = workspace_dir.join("Cargo.toml");
    fs::write(
        &manifest_path,
        wrapper_manifest(
            &root_package_name,
            root_version,
            &wrapper_features,
            default_features,
        ),
    )
    .map_err(|error| format!("{}: {error}", manifest_path.display()))?;
    let lib_path = workspace_dir.join("src").join("lib.rs");
    fs::write(&lib_path, "pub fn wrapper() {}\n")
        .map_err(|error| format!("{}: {error}", lib_path.display()))?;
    let lock_path = workspace_dir.join("Cargo.lock");
    let lock_injected = if let Some(text) = &lock_text {
        fs::write(&lock_path, text).map_err(|error| format!("{}: {error}", lock_path.display()))?;
        true
    } else {
        if lock_path.exists() {
            fs::remove_file(&lock_path)
                .map_err(|error| format!("{}: {error}", lock_path.display()))?;
        }
        false
    };
    let vendor_dir = archive_dir.join("target").join("vendor");
    let cargo_config = cargo_config_for_vendor(&vendor_dir);
    Ok(PreparedWorkspace {
        archive_dir,
        root_name: root_name.to_string(),
        root_version: root_version.to_string(),
        root_package_name,
        root_dir,
        workspace_dir,
        manifest_path,
        vendor_dir,
        cargo_config,
        crates,
        root_crate_names,
        docs_rs,
        lock_injected,
    })
}

/// Resolve a project's committed `Cargo.lock` contents for reuse.
pub fn read_lock_text(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

#[allow(dead_code)]
fn _assert_serialize_sync<T: Serialize>() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lock_packages_and_matches_root() {
        let lock = r#"
version = 4

[[package]]
name = "leaf"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "aaaa"

[[package]]
name = "root"
version = "0.2.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "bbbb"
"#;
        let packages = parse_lock_packages(lock);
        assert_eq!(packages.len(), 2);
        assert!(lock_has_root(lock, "root", "0.2.0"));
        assert!(!lock_has_root(lock, "root", "0.3.0"));
        assert_eq!(lock_checksums(&packages, "root", "0.2.0"), vec!["bbbb"]);
    }

    #[test]
    fn sort_versions_prefers_stable_and_descending() {
        let versions = parse_available_versions(vec![
            "1.0.0-beta.1".to_string(),
            "0.9.0".to_string(),
            "1.0.0".to_string(),
            "2.0.0-alpha.1".to_string(),
        ]);
        let sorted: Vec<String> = versions.into_iter().map(|v| v.to_string()).collect();
        assert_eq!(
            sorted,
            vec!["1.0.0", "0.9.0", "2.0.0-alpha.1", "1.0.0-beta.1"]
        );
    }

    #[test]
    fn wrapper_manifest_mirrors_features() {
        let manifest = wrapper_manifest("my-root", "0.2.0", &["b".into(), "a".into()], false);
        assert!(manifest.contains("package = \"my-root\""));
        assert!(manifest.contains("version = \"=0.2.0\""));
        assert!(manifest.contains("default-features = false"));
        assert!(manifest.contains("\"a\" = [\"root_crate/a\"]"));
        assert!(manifest.contains("\"b\" = [\"root_crate/b\"]"));
        let manifest = wrapper_manifest("my-root", "0.2.0", &[], true);
        assert!(manifest.contains("default-features = true"));
    }

    #[test]
    fn cargo_config_uses_forward_slashes() {
        let config = cargo_config_for_vendor(Path::new("C:\\tmp\\vendor"));
        assert!(config[1].contains("C:/tmp/vendor"));
    }

    #[test]
    fn locked_closure_prefers_only_registry_packages_from_matching_lock() {
        let lock = r#"
version = 4

[[package]]
name = "leaf"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "aaaa"

[[package]]
name = "root"
version = "0.2.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "bbbb"

[[package]]
name = "ws-wrapper"
version = "0.0.0"
dependencies = [
 "root",
]
"#;
        let selected = locked_closure_packages(lock, "root", "0.2.0")
            .unwrap()
            .expect("matching lock");
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].name, "leaf");
        assert_eq!(selected[1].name, "root");
        assert!(
            locked_closure_packages(lock, "root", "0.3.0")
                .unwrap()
                .is_none()
        );

        let git_lock = lock.replace(
            "source = \"registry+https://github.com/rust-lang/crates.io-index\"",
            "source = \"git+https://example.com/leaf?rev=abc\"",
        );
        let error = locked_closure_packages(&git_lock, "root", "0.2.0").unwrap_err();
        assert!(error.contains("unsupported source"), "{error}");
    }
}
