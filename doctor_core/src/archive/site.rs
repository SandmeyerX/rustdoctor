//! Static site generation for archive repositories.
//!
//! The builder renders every published archive crate with the patched
//! rustdoc, assembles isolated version directories under `docs/<crate>/<version>/`,
//! generates relative redirects for `latest`/crate roots, writes `crates.json`
//! and a landing page, and validates the complete assembled site before
//! atomically replacing the output directory.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;

use crate::archive::catalog::{
    CatalogRoot, read_catalog, read_docs_rs_metadata, resolve_root_features,
};
use crate::archive::html_fix::{HTML_FIX_VERSION, repair_crate_html};
use crate::archive::project_dir_for_root;
use crate::archive::source::{
    SourceConfig, cargo_config_for_vendor, vendor_closure_for, vendor_lock_packages,
};
use crate::hash::sha256_hex;
use crate::html::{HtmlReport, check_site};
use crate::project::map::{ProjectMapOptions, map_project};
use crate::project::{
    CrateEntry, Manifest, absolute_path, manifest_path, path_to_stored, read_manifest,
    relative_path, write_manifest,
};

pub const SITE_FORMAT_VERSION: u32 = 1;
static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Options for `archive site build`.
#[derive(Debug, Clone)]
pub struct SiteBuildOptions {
    pub out: PathBuf,
    /// Optional catalog root filters. Empty selects every published root.
    pub roots: Vec<String>,
    /// `latest`, `all`, or a comma-separated list mixing those keywords with
    /// exact semver versions.
    pub versions: String,
    /// Optional GitHub Pages project base path (for example `/rustdocs-zh/`).
    pub base_path: Option<String>,
    /// Optional patched rustdoc binary override.
    pub rustdoc: Option<String>,
}

impl SiteBuildOptions {
    pub fn new(out: impl Into<PathBuf>) -> Self {
        Self {
            out: out.into(),
            roots: Vec::new(),
            versions: "latest".to_string(),
            base_path: None,
            rustdoc: None,
        }
    }
}

/// One crate entry in `site/crates.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SiteCrateInfo {
    pub name: String,
    pub latest: String,
    /// Published versions sorted from newest to oldest.
    pub versions: Vec<String>,
    /// Catalog roots that selected this crate.
    pub roots: Vec<String>,
    /// Relative page path for the latest version.
    pub path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SiteIndex {
    pub format_version: u32,
    pub crates: Vec<SiteCrateInfo>,
}

#[derive(Debug, Clone)]
pub struct SiteBuildReport {
    pub out_dir: PathBuf,
    pub roots: Vec<String>,
    pub crates: Vec<SiteCrateInfo>,
    pub generated: usize,
    pub cache_hits: usize,
    pub warnings: Vec<String>,
    pub html: HtmlReport,
}

#[derive(Debug, Default)]
struct VersionSelection {
    all: bool,
    latest: bool,
    explicit: BTreeSet<String>,
}

impl VersionSelection {
    fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let value = if trimmed.is_empty() {
            "latest"
        } else {
            trimmed
        };
        let mut selection = Self::default();
        for raw_token in value.split(',') {
            let token = raw_token.trim();
            if token.is_empty() {
                return Err(format!(
                    "invalid --versions value {raw:?}: empty version entry"
                ));
            }
            match token.to_ascii_lowercase().as_str() {
                "all" => selection.all = true,
                "latest" => selection.latest = true,
                _ => {
                    semver::Version::parse(token).map_err(|error| {
                        format!(
                            "invalid --versions entry {token:?}: expected latest, all, or a semver version: {error}"
                        )
                    })?;
                    selection.explicit.insert(token.to_string());
                }
            }
        }
        Ok(selection)
    }

    fn wants(&self, entry: &CrateEntry) -> bool {
        self.all || self.explicit.contains(&entry.version) || (self.latest && entry.active)
    }
}

fn select_roots(
    catalog: &crate::archive::catalog::Catalog,
    requested: &[String],
) -> Result<(Vec<CatalogRoot>, bool), String> {
    if requested.is_empty() {
        let roots: Vec<CatalogRoot> = catalog
            .roots
            .iter()
            .filter(|root| root.publish)
            .cloned()
            .collect();
        if roots.is_empty() {
            return Err(
                "no published catalog roots: add a root with `archive add` or set publish = true in catalog.toml"
                    .to_string(),
            );
        }
        return Ok((roots, false));
    }
    let mut wanted = BTreeSet::new();
    for raw in requested {
        let name = raw.trim();
        if name.is_empty() {
            return Err("--root must not be empty".to_string());
        }
        if !catalog.roots.iter().any(|root| root.name == name) {
            return Err(format!(
                "unknown catalog root {name:?}; available roots: {}",
                if catalog.roots.is_empty() {
                    "-".to_string()
                } else {
                    catalog
                        .roots
                        .iter()
                        .map(|root| root.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            ));
        }
        wanted.insert(name.to_string());
    }
    // Keep catalog order for deterministic builds. Explicitly requested roots
    // are built even when publish = false (useful for previews).
    let roots = catalog
        .roots
        .iter()
        .filter(|root| wanted.contains(&root.name))
        .cloned()
        .collect();
    Ok((roots, true))
}

#[derive(Debug, Clone)]
struct Candidate {
    root: String,
    root_order: usize,
    key: String,
    entry: CrateEntry,
    map_path: PathBuf,
    lock_path: Option<PathBuf>,
    is_root: bool,
}

fn ordered_entries(manifest: &Manifest) -> Vec<(String, CrateEntry)> {
    let mut entries: Vec<(String, CrateEntry)> = manifest
        .crates
        .iter()
        .map(|(key, entry)| (key.clone(), entry.clone()))
        .collect();
    entries.sort_by(|left, right| {
        (left.0 != manifest.root_crate_key)
            .cmp(&(right.0 != manifest.root_crate_key))
            .then_with(|| left.0.cmp(&right.0))
    });
    entries
}

fn sanitize_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out == "." || out == ".." {
        out = "_".to_string();
    }
    out
}

fn validate_version_component(version: &str) -> Result<(), String> {
    if version.is_empty()
        || version == "."
        || version == ".."
        || !version
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '+'))
    {
        return Err(format!("invalid crate version for site path: {version:?}"));
    }
    Ok(())
}

fn map_root_project(project_dir: &Path, map_path: &Path) -> Result<Vec<String>, String> {
    if let Some(parent) = map_path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    let report = map_project(
        project_dir,
        &ProjectMapOptions {
            out: Some(map_path.to_path_buf()),
            strict: false,
        },
    )?;
    Ok(report.warnings)
}

fn build_historical_map(
    archive_dir: &Path,
    temp_root: &Path,
    candidate_index: usize,
    manifest: &Manifest,
    entry_key: &str,
    entry: &CrateEntry,
    map_path: &Path,
) -> Result<Vec<String>, String> {
    let safe_key = sanitize_component(&format!("{entry_key}-{candidate_index}"));
    let project_dir = temp_root.join(safe_key);
    if project_dir.exists() {
        fs::remove_dir_all(&project_dir)
            .map_err(|error| format!("{}: {error}", project_dir.display()))?;
    }
    fs::create_dir_all(&project_dir)
        .map_err(|error| format!("{}: {error}", project_dir.display()))?;

    let mut temp_manifest = manifest.clone();
    temp_manifest.store_root = Some(path_to_stored(&relative_path(&project_dir, archive_dir)));
    temp_manifest.root_crate_key = entry_key.to_string();
    for (key, item) in temp_manifest.crates.iter_mut() {
        item.active = key == entry_key;
        if key == entry_key {
            item.role = crate::project::CrateRole::Root;
        }
    }
    if !temp_manifest.crates.contains_key(entry_key) {
        let mut historical = entry.clone();
        historical.active = true;
        historical.role = crate::project::CrateRole::Root;
        temp_manifest
            .crates
            .insert(entry_key.to_string(), historical);
    }
    write_manifest(&project_dir, &temp_manifest)?;
    map_root_project(&project_dir, map_path)
}

fn lock_contains_package(text: &str, name: &str, version: &str) -> bool {
    let mut current_name: Option<&str> = None;
    let mut current_version: Option<&str> = None;
    let mut in_package = false;
    let mut matches = false;
    let flush = |current_name: &mut Option<&str>,
                 current_version: &mut Option<&str>,
                 in_package: &mut bool,
                 matches: &mut bool| {
        if *in_package && *current_name == Some(name) && *current_version == Some(version) {
            *matches = true;
        }
        *current_name = None;
        *current_version = None;
        *in_package = false;
    };
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') {
            flush(
                &mut current_name,
                &mut current_version,
                &mut in_package,
                &mut matches,
            );
            in_package = line == "[[package]]";
            continue;
        }
        if !in_package {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let value = value.trim().trim_matches('"');
            match key.trim() {
                "name" => current_name = Some(value),
                "version" => current_version = Some(value),
                _ => {}
            }
        }
    }
    flush(
        &mut current_name,
        &mut current_version,
        &mut in_package,
        &mut matches,
    );
    matches
}

fn find_lock_for_crate(
    archive_dir: &Path,
    preferred: Option<&Path>,
    package_name: &str,
    version: &str,
) -> Option<PathBuf> {
    if let Some(path) = preferred
        && let Ok(text) = fs::read_to_string(path)
        && lock_contains_package(&text, package_name, version)
    {
        return Some(path.to_path_buf());
    }
    let projects = archive_dir.join("projects");
    let read_dir = fs::read_dir(&projects).ok()?;
    let mut locks: Vec<PathBuf> = read_dir
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.path().join("Cargo.lock"))
        .collect();
    locks.sort();
    for lock in locks {
        if let Ok(text) = fs::read_to_string(&lock)
            && lock_contains_package(&text, package_name, version)
        {
            return Some(lock);
        }
    }
    preferred
        .filter(|path| path.is_file())
        .map(Path::to_path_buf)
}

fn find_repo_patched_rustdoc() -> Option<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent()?;
    for relative in [
        "rust/build/x86_64-pc-windows-msvc/stage2/bin/rustdoc.exe",
        "rust/build/x86_64-unknown-linux-gnu/stage2/bin/rustdoc",
        "rust/build/aarch64-apple-darwin/stage2/bin/rustdoc",
        "rust/build/x86_64-apple-darwin/stage2/bin/rustdoc",
    ] {
        let candidate = root.join(relative);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn resolve_rustdoc(
    explicit: Option<&str>,
    manifest_rustdoc: Option<&str>,
    env_value: Option<&str>,
) -> Result<PathBuf, String> {
    let candidate = explicit
        .map(str::to_string)
        .or_else(|| env_value.map(str::to_string))
        .or_else(|| manifest_rustdoc.map(str::to_string));
    if let Some(value) = candidate {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err("rustdoc path must not be empty".to_string());
        }
        let path = Path::new(trimmed);
        if path.is_absolute()
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.starts_with('.')
            || path.exists()
        {
            return absolute_path(path);
        }
        return Ok(path.to_path_buf());
    }
    if let Some(found) = find_repo_patched_rustdoc() {
        return Ok(found);
    }
    Err(
        "patched rustdoc not found: set RUSTDOCTOR_PATCHED_RUSTDOC, pass --rustdoc <path>, or place rustdoc under rust/build/<triple>/stage2/bin/"
            .to_string(),
    )
}

fn rustdoc_version_line(rustdoc: &Path) -> String {
    match Command::new(rustdoc).arg("--version").output() {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_string(),
        _ => String::new(),
    }
}

fn sibling_rustc(rustdoc: &Path) -> Option<PathBuf> {
    if !rustdoc.is_absolute() {
        return None;
    }
    let parent = rustdoc.parent()?;
    let candidates = if cfg!(windows) {
        vec![parent.join("rustc.exe"), parent.join("rustc")]
    } else {
        vec![parent.join("rustc")]
    };
    candidates.into_iter().find(|path| path.is_file())
}

fn copy_dir_contents(src: &Path, dst: &Path) -> Result<(), String> {
    let metadata = fs::metadata(src).map_err(|error| format!("{}: {error}", src.display()))?;
    if !metadata.is_dir() {
        return Err(format!("{}: not a directory", src.display()));
    }
    fs::create_dir_all(dst).map_err(|error| format!("{}: {error}", dst.display()))?;
    let mut entries: Vec<_> = fs::read_dir(src)
        .map_err(|error| format!("{}: {error}", src.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("{}: {error}", src.display()))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let target = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_contents(&path, &target)?;
        } else if file_type.is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| format!("{}: {error}", parent.display()))?;
            }
            fs::copy(&path, &target).map_err(|error| {
                format!("copy {} -> {}: {error}", path.display(), target.display())
            })?;
        }
    }
    Ok(())
}

fn unique_temp_sibling(path: &Path, tag: &str) -> Result<PathBuf, String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "dir".to_string());
    let counter = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!(".{name}.{tag}-{}-{counter}", std::process::id())))
}

fn write_text_file(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    fs::write(path, content).map_err(|error| format!("{}: {error}", path.display()))
}

fn html_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn redirect_html(target: &str) -> String {
    let escaped = html_escape(target);
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n<meta http-equiv=\"refresh\" content=\"0; url={escaped}\">\n<title>Redirecting…</title>\n</head>\n<body>\n<p>Redirecting to <a href=\"{escaped}\">{escaped}</a>…</p>\n</body>\n</html>\n"
    )
}

fn sort_versions_desc(versions: &BTreeSet<String>) -> Vec<String> {
    let mut parsed: Vec<(semver::Version, String)> = versions
        .iter()
        .map(|version| {
            (
                semver::Version::parse(version).unwrap_or_else(|_| semver::Version::new(0, 0, 0)),
                version.clone(),
            )
        })
        .collect();
    parsed.sort_by(|left, right| right.0.cmp(&left.0));
    parsed.sort_by_key(|(version, _)| !version.pre.is_empty());
    parsed.dedup_by(|left, right| left.1 == right.1);
    parsed.into_iter().map(|(_, text)| text).collect()
}

fn crates_json_text(index: &SiteIndex) -> Result<String, String> {
    let mut text = serde_json::to_string_pretty(index)
        .map_err(|error| format!("failed to serialize crates.json: {error}"))?;
    text.push('\n');
    Ok(text)
}

fn landing_html(index: &SiteIndex) -> String {
    let mut items = String::new();
    for krate in &index.crates {
        let name = html_escape(&krate.name);
        let latest = html_escape(&krate.latest);
        let roots = html_escape(&krate.roots.join(", "));
        let versions = html_escape(&krate.versions.join(", "));
        items.push_str(&format!(
            "<li data-name=\"{name}\"><a href=\"docs/{name}/index.html\">{name}</a> <span class=\"version\">{latest}</span> <span class=\"meta\">roots: {roots}; versions: {versions}</span></li>\n"
        ));
    }
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n<title>Rustdoc translations archive</title>\n<style>\nbody {{ font-family: system-ui, sans-serif; max-width: 60rem; margin: 2rem auto; padding: 0 1rem; color: #222; }}\ninput {{ width: 100%; padding: 0.5rem; margin: 1rem 0; box-sizing: border-box; }}\nul {{ list-style: none; padding: 0; }}\nli {{ padding: 0.45rem 0; border-bottom: 1px solid #eee; }}\n.version {{ font-family: monospace; color: #555; }}\n.meta {{ color: #777; font-size: 0.85rem; margin-left: 0.5rem; }}\n</style>\n</head>\n<body>\n<h1>Rustdoc translations archive</h1>\n<p>Translated crate documentation. Site index: <a href=\"crates.json\">crates.json</a>.</p>\n<input id=\"crate-filter\" type=\"search\" placeholder=\"Filter crates…\" aria-label=\"Filter crates\">\n<ul id=\"crate-list\">\n{items}</ul>\n<script>\nconst input = document.getElementById('crate-filter');\nconst items = Array.from(document.querySelectorAll('#crate-list li'));\ninput.addEventListener('input', () => {{\n  const query = input.value.trim().toLowerCase();\n  for (const item of items) {{\n    item.hidden = query !== '' && !item.dataset.name.toLowerCase().includes(query);\n  }}\n}});\n</script>\n</body>\n</html>\n"
    )
}

fn cache_dir_ready(cache_dir: &Path, crate_name: &str) -> bool {
    cache_dir.join(crate_name).join("index.html").is_file()
}

fn write_cache_dir(cache_dir: &Path, raw_doc_dir: &Path, crate_name: &str) -> Result<(), String> {
    if cache_dir_ready(cache_dir, crate_name) {
        return Ok(());
    }
    let temp = unique_temp_sibling(cache_dir, "tmp")?;
    let result = (|| -> Result<(), String> {
        copy_dir_contents(raw_doc_dir, &temp)?;
        if let Some(parent) = cache_dir.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        }
        if cache_dir.exists() {
            fs::remove_dir_all(cache_dir)
                .map_err(|error| format!("{}: {error}", cache_dir.display()))?;
        }
        fs::rename(&temp, cache_dir).map_err(|error| format!("{}: {error}", cache_dir.display()))
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&temp);
    }
    result
}

struct TempTargetGuard {
    dir: PathBuf,
}

impl Drop for TempTargetGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn cargo_config_lock(lock_path: &Path) -> String {
    let stored = path_to_stored(lock_path);
    let quoted = serde_json::to_string(&stored).unwrap_or_else(|_| format!("\"{stored}\""));
    format!("resolver.lockfile-path={quoted}")
}

fn crate_cache_key(
    entry: &CrateEntry,
    build_triple: &str,
    rustdoc_version: &str,
    maps_hash: &str,
) -> String {
    let cache_material = format!(
        "site_format={}\nhtml_fix={}\ncrate={}@{}\npackage={}\ntriple={}\nfeatures={}\nbackend={}\nfingerprint={}\nmap={}\n",
        SITE_FORMAT_VERSION,
        HTML_FIX_VERSION,
        entry.crate_name,
        entry.version,
        entry.package_name,
        build_triple,
        entry.resolved_features.join(","),
        rustdoc_version,
        entry.doc_fingerprint,
        maps_hash,
    );
    sha256_hex(cache_material.as_bytes())[..16].to_string()
}

fn generate_crate_html(
    archive_dir: &Path,
    candidate: &Candidate,
    build_triple: &str,
    cargo_target_root: &Path,
    cache_dir: &Path,
    rustdoc: &Path,
    rustdoc_version: &str,
    config: &SourceConfig,
    staging_version_dir: &Path,
) -> Result<(), String> {
    let entry = &candidate.entry;
    validate_version_component(&entry.version)?;
    let vendor_dir = archive_dir.join("target").join("vendor");
    let crate_dir = vendor_dir.join(format!("{}-{}", entry.package_name, entry.version));
    if !crate_dir.join("Cargo.toml").is_file() {
        let locked_text = find_lock_for_crate(
            archive_dir,
            candidate.lock_path.as_deref(),
            &entry.package_name,
            &entry.version,
        )
        .and_then(|path| fs::read_to_string(path).ok())
        .filter(|text| lock_contains_package(text, &entry.package_name, &entry.version));
        let vendored = match locked_text {
            Some(lock_text) => vendor_lock_packages(archive_dir, &lock_text, config),
            None => vendor_closure_for(
                archive_dir,
                &entry.package_name,
                &entry.version,
                None,
                config,
            ),
        };
        vendored.map_err(|error| {
            format!(
                "failed to vendor {}@{} for site build: {error}",
                entry.package_name, entry.version
            )
        })?;
    }
    let crate_manifest = crate_dir.join("Cargo.toml");
    if !crate_manifest.is_file() {
        return Err(format!(
            "vendored crate manifest is missing for {}@{}: {}",
            entry.package_name,
            entry.version,
            crate_manifest.display()
        ));
    }

    let sanitized = sanitize_component(&format!(
        "{}-{}-{}",
        entry.package_name, entry.version, candidate.key
    ));
    let build_target = cargo_target_root.join(sanitized);
    fs::create_dir_all(&build_target)
        .map_err(|error| format!("{}: {error}", build_target.display()))?;

    let maps_hash = fs::read(&candidate.map_path)
        .map(|bytes| sha256_hex(&bytes))
        .map_err(|error| format!("{}: {error}", candidate.map_path.display()))?;
    let cache_key = crate_cache_key(entry, build_triple, rustdoc_version, &maps_hash);
    let raw_cache_dir = cache_dir
        .join(&entry.crate_name)
        .join(&entry.version)
        .join(&cache_key);
    let cache_hit = cache_dir_ready(&raw_cache_dir, &entry.crate_name);

    if let Some(parent) = staging_version_dir.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    if staging_version_dir.exists() {
        fs::remove_dir_all(staging_version_dir)
            .map_err(|error| format!("{}: {error}", staging_version_dir.display()))?;
    }

    if cache_hit {
        copy_dir_contents(&raw_cache_dir, staging_version_dir)?;
    } else {
        let lock_dir = archive_dir
            .join("target")
            .join("site-build")
            .join("locks")
            .join(format!(
                "{}-{}-{}-{}",
                sanitize_component(&entry.package_name),
                sanitize_component(&entry.version),
                cache_key,
                STAGING_COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&lock_dir)
            .map_err(|error| format!("{}: {error}", lock_dir.display()))?;
        let lock_path = lock_dir.join("Cargo.lock");
        let lock_seed = find_lock_for_crate(
            archive_dir,
            candidate.lock_path.as_deref(),
            &entry.package_name,
            &entry.version,
        );
        if let Some(seed) = lock_seed {
            fs::copy(&seed, &lock_path).map_err(|error| {
                format!(
                    "failed to copy lockfile {} -> {}: {error}",
                    seed.display(),
                    lock_path.display()
                )
            })?;
        } else {
            write_text_file(&lock_path, "version = 4\n")?;
        }

        let mut command = Command::new("cargo");
        command
            .arg("rustdoc")
            .arg("--manifest-path")
            .arg(&crate_manifest)
            .arg("--lib")
            .arg("--target")
            .arg(build_triple)
            .arg("--target-dir")
            .arg(&build_target);
        for item in cargo_config_for_vendor(&vendor_dir) {
            command.arg("--config").arg(item);
        }
        command.arg("--config").arg(cargo_config_lock(&lock_path));
        command.arg("--no-default-features");
        if !entry.resolved_features.is_empty() {
            command
                .arg("--features")
                .arg(entry.resolved_features.join(","));
        }
        command
            .arg("-Z")
            .arg("unstable-options")
            .arg("-Z")
            .arg("avoid-dev-deps")
            .env("CARGO_NET_OFFLINE", "true")
            .env("RUSTDOC", rustdoc)
            .env("RUSTC_BOOTSTRAP", "1")
            .env("RUSTDOCTOR_TRANSLATIONS", &candidate.map_path);
        if let Some(rustc) = sibling_rustc(rustdoc) {
            command.env("RUSTC", rustc);
        }
        let output = command.output().map_err(|error| {
            format!(
                "failed to run cargo rustdoc for {}@{}: {error}",
                entry.package_name, entry.version
            )
        })?;
        if !output.status.success() {
            return Err(format!(
                "cargo rustdoc failed for {}@{} while building site: {}\n{}",
                entry.package_name,
                entry.version,
                output.status,
                summarize_command_output(&output)
            ));
        }

        let target_doc_dir = build_target.join(build_triple).join("doc");
        // Proc-macro crates are documented for the host and Cargo writes their
        // output directly under `<target-dir>/doc`.
        let host_doc_dir = build_target.join("doc");
        let raw_doc_dir = [target_doc_dir.clone(), host_doc_dir]
            .into_iter()
            .find(|dir| dir.join(&entry.crate_name).join("index.html").is_file())
            .ok_or_else(|| {
                format!(
                    "cargo rustdoc for {}@{} did not produce {}",
                    entry.package_name,
                    entry.version,
                    target_doc_dir
                        .join(&entry.crate_name)
                        .join("index.html")
                        .display()
                )
            })?;
        repair_crate_html(&raw_doc_dir, &entry.crate_name)?;
        write_cache_dir(&raw_cache_dir, &raw_doc_dir, &entry.crate_name)?;
        copy_dir_contents(&raw_cache_dir, staging_version_dir)?;
        let _ = fs::remove_dir_all(&build_target);
    }

    // Version root redirects into the full rustdoc output tree, whose crate
    // landing page lives under `<crate_name>/index.html`.
    let redirect_target = format!("{}/index.html", entry.crate_name);
    write_text_file(
        &staging_version_dir.join("index.html"),
        &redirect_html(&redirect_target),
    )?;
    Ok(())
}

fn summarize_command_output(output: &std::process::Output) -> String {
    let mut text = String::new();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stderr
        .lines()
        .chain(stdout.lines())
        .rev()
        .take(40)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        text.push_str(line);
        text.push('\n');
    }
    text.trim_end().to_string()
}

fn build_site_into(
    archive_dir: &Path,
    options: &SiteBuildOptions,
    config: &SourceConfig,
    staging_dir: &Path,
) -> Result<SiteBuildReport, String> {
    let catalog = read_catalog(archive_dir)?;
    let (selected_roots, explicit_roots) = select_roots(&catalog, &options.roots)?;
    let version_selection = VersionSelection::parse(&options.versions)?;
    let maps_dir = archive_dir.join("target").join("site-build").join("maps");
    if maps_dir.exists() {
        let _ = fs::remove_dir_all(&maps_dir);
    }
    fs::create_dir_all(&maps_dir).map_err(|error| format!("{}: {error}", maps_dir.display()))?;
    let history_root = archive_dir
        .join("target")
        .join("site-build")
        .join("history");
    if history_root.exists() {
        let _ = fs::remove_dir_all(&history_root);
    }
    fs::create_dir_all(&history_root)
        .map_err(|error| format!("{}: {error}", history_root.display()))?;

    let cargo_target_root = archive_dir.join("target").join("site-build").join(format!(
        "cargo-{}-{}",
        std::process::id(),
        STAGING_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&cargo_target_root)
        .map_err(|error| format!("{}: {error}", cargo_target_root.display()))?;
    let _target_guard = TempTargetGuard {
        dir: cargo_target_root.clone(),
    };

    let mut warnings: Vec<String> = Vec::new();
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut seen_versions: HashSet<(String, String)> = HashSet::new();
    let mut seen_dirs: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut active_versions: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut manifest_rustdoc: Option<String> = None;

    for (root_order, catalog_root) in selected_roots.iter().enumerate() {
        let project_dir = project_dir_for_root(archive_dir, &catalog_root.name)?;
        if !manifest_path(&project_dir).is_file() {
            return Err(format!(
                "archive root {:?} has not been synchronized: {} is missing; run `rustdoctor archive sync` first",
                catalog_root.name,
                manifest_path(&project_dir).display()
            ));
        }
        let manifest = read_manifest(&project_dir)?;
        if manifest_rustdoc.is_none() {
            manifest_rustdoc = manifest.target.rustdoc.clone();
        }
        let root_map_path =
            maps_dir.join(format!("{}.json", sanitize_component(&catalog_root.name)));
        let mut root_map_ready = false;
        let project_lock = project_dir.join("Cargo.lock");
        let entries = ordered_entries(&manifest);
        for (entry_index, (key, entry)) in entries.into_iter().enumerate() {
            if !version_selection.wants(&entry) {
                continue;
            }
            validate_version_component(&entry.version)?;
            let dedupe_key = (entry.crate_name.clone(), entry.version.clone());
            if let Some(previous_dir) = seen_dirs.get(&dedupe_key)
                && previous_dir != &entry.dir
            {
                warnings.push(format!(
                    "crate {}@{} has multiple feature variants ({} and {}); publishing the first variant from root {}",
                    entry.crate_name, entry.version, previous_dir, entry.dir, catalog_root.name
                ));
            }
            if !seen_versions.insert(dedupe_key.clone()) {
                continue;
            }
            seen_dirs.insert(dedupe_key.clone(), entry.dir.clone());
            if entry.active {
                active_versions
                    .entry(entry.crate_name.clone())
                    .or_default()
                    .insert(entry.version.clone());
            }
            let is_root_entry = key == manifest.root_crate_key;
            let map_path;
            let lock_path;
            if entry.active {
                if !root_map_ready {
                    let map_warnings = map_root_project(&project_dir, &root_map_path)?;
                    warnings.extend(
                        map_warnings
                            .into_iter()
                            .map(|warning| format!("root {}: {warning}", catalog_root.name)),
                    );
                    root_map_ready = true;
                }
                map_path = root_map_path.clone();
                lock_path = Some(project_lock.clone());
            } else {
                let history_map = maps_dir.join(format!(
                    "history-{}-{}.json",
                    sanitize_component(&catalog_root.name),
                    sanitize_component(&format!("{key}-{entry_index}"))
                ));
                let map_warnings = build_historical_map(
                    archive_dir,
                    &history_root,
                    entry_index,
                    &manifest,
                    &key,
                    &entry,
                    &history_map,
                )?;
                warnings.extend(
                    map_warnings
                        .into_iter()
                        .map(|warning| format!("history {key}: {warning}")),
                );
                map_path = history_map;
                lock_path = Some(project_lock.clone());
            }
            candidates.push(Candidate {
                root: catalog_root.name.clone(),
                root_order,
                key,
                entry,
                map_path,
                lock_path,
                is_root: is_root_entry,
            });
        }
    }

    if candidates.is_empty() {
        return Err(format!(
            "no crate versions matched --versions {:?} in the selected archive roots",
            options.versions
        ));
    }

    let rustdoc = resolve_rustdoc(
        options.rustdoc.as_deref(),
        manifest_rustdoc.as_deref(),
        std::env::var("RUSTDOCTOR_PATCHED_RUSTDOC").ok().as_deref(),
    )?;
    let rustdoc_version = rustdoc_version_line(&rustdoc);
    let build_triple = crate::project::deps::resolve_host_triple(None)?;
    let cache_root = archive_dir.join("target").join("site-cache").join("docs");

    let mut generated = 0usize;
    let mut cache_hits = 0usize;
    let mut roots_in_site: BTreeSet<String> = BTreeSet::new();
    let mut crate_roots: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut crate_versions: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for candidate in &candidates {
        let entry = &candidate.entry;
        let staging_version_dir = staging_dir
            .join("docs")
            .join(&entry.crate_name)
            .join(&entry.version);
        let maps_hash = fs::read(&candidate.map_path)
            .map(|bytes| sha256_hex(&bytes))
            .map_err(|error| format!("{}: {error}", candidate.map_path.display()))?;
        let cache_key = crate_cache_key(entry, &build_triple, &rustdoc_version, &maps_hash);
        let cache_dir = cache_root
            .join(&entry.crate_name)
            .join(&entry.version)
            .join(&cache_key);
        let cache_existed = cache_dir_ready(&cache_dir, &entry.crate_name);
        generate_crate_html(
            archive_dir,
            candidate,
            &build_triple,
            &cargo_target_root,
            &cache_root,
            &rustdoc,
            &rustdoc_version,
            config,
            &staging_version_dir,
        )?;
        if cache_existed {
            cache_hits += 1;
        } else {
            generated += 1;
        }
        roots_in_site.insert(candidate.root.clone());
        crate_roots
            .entry(entry.crate_name.clone())
            .or_default()
            .insert(candidate.root.clone());
        crate_versions
            .entry(entry.crate_name.clone())
            .or_default()
            .insert(entry.version.clone());
        // Keep the root variable referenced when root manifests differ.
        let _ = (&candidate.root, candidate.root_order, candidate.is_root);
    }

    let mut crate_infos: Vec<SiteCrateInfo> = Vec::new();
    for (crate_name, versions_set) in &crate_versions {
        let versions = sort_versions_desc(versions_set);
        let latest = active_versions
            .get(crate_name)
            .and_then(|active| versions.iter().find(|version| active.contains(*version)))
            .cloned()
            .unwrap_or_else(|| versions.first().cloned().unwrap_or_default());
        if latest.is_empty() {
            continue;
        }
        let crate_dir = staging_dir.join("docs").join(crate_name);
        write_text_file(
            &crate_dir.join("index.html"),
            &redirect_html(&format!("{latest}/index.html")),
        )?;
        write_text_file(
            &crate_dir.join("latest").join("index.html"),
            &redirect_html(&format!("../{latest}/index.html")),
        )?;
        crate_infos.push(SiteCrateInfo {
            name: crate_name.clone(),
            latest,
            versions,
            roots: crate_roots
                .remove(crate_name)
                .unwrap_or_default()
                .into_iter()
                .collect(),
            path: format!("docs/{crate_name}/index.html"),
        });
    }
    crate_infos.sort_by(|left, right| left.name.cmp(&right.name));

    let index = SiteIndex {
        format_version: SITE_FORMAT_VERSION,
        crates: crate_infos.clone(),
    };
    write_text_file(&staging_dir.join("crates.json"), &crates_json_text(&index)?)?;
    write_text_file(&staging_dir.join("index.html"), &landing_html(&index))?;
    write_text_file(&staging_dir.join(".nojekyll"), "")?;

    let html = check_site(staging_dir, options.base_path.as_deref())?;
    if !html.passed() {
        let details = html
            .issues
            .iter()
            .take(20)
            .map(|issue| {
                format!(
                    "[{}] {}: {}",
                    issue.check,
                    issue.file.display(),
                    issue.message
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let more = if html.issues.len() > 20 {
            format!("\n... and {} more issue(s)", html.issues.len() - 20)
        } else {
            String::new()
        };
        return Err(format!(
            "site check-html failed for {} with {} issue(s):\n{details}{more}",
            staging_dir.display(),
            html.issues.len()
        ));
    }

    let _ = explicit_roots;
    Ok(SiteBuildReport {
        out_dir: options.out.clone(),
        roots: roots_in_site.into_iter().collect(),
        crates: crate_infos,
        generated,
        cache_hits,
        warnings,
        html,
    })
}

fn commit_site(out_dir: &Path, staging_dir: &Path) -> Result<(), String> {
    if let Some(parent) = out_dir.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    if out_dir.exists() && !out_dir.is_dir() {
        return Err(format!(
            "{} exists and is not a directory",
            out_dir.display()
        ));
    }
    let backup = unique_temp_sibling(out_dir, "backup")?;
    if out_dir.exists() {
        fs::rename(out_dir, &backup).map_err(|error| format!("{}: {error}", out_dir.display()))?;
    }
    match fs::rename(staging_dir, out_dir) {
        Ok(()) => {
            if backup.exists() {
                let _ = fs::remove_dir_all(&backup);
            }
            Ok(())
        }
        Err(error) => {
            if backup.exists() {
                let _ = fs::rename(&backup, out_dir);
            }
            Err(format!("{}: {error}", out_dir.display()))
        }
    }
}

/// Build the static documentation site for an archive repository.
pub fn build_site(
    archive_dir: &Path,
    options: &SiteBuildOptions,
) -> Result<SiteBuildReport, String> {
    let config = SourceConfig::from_env();
    build_site_with_config(archive_dir, options, &config)
}

/// [`build_site`] with explicit source acquisition configuration.
pub fn build_site_with_config(
    archive_dir: &Path,
    options: &SiteBuildOptions,
    config: &SourceConfig,
) -> Result<SiteBuildReport, String> {
    let archive_dir = absolute_path(archive_dir)?;
    let out_dir = absolute_path(&options.out)?;
    if out_dir == archive_dir {
        return Err("--out must not be the archive directory itself".to_string());
    }
    let staging_dir = unique_temp_sibling(&out_dir, "staging")?;
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    fs::create_dir_all(&staging_dir)
        .map_err(|error| format!("{}: {error}", staging_dir.display()))?;
    let mut options = options.clone();
    options.out = out_dir.clone();
    let result = (|| -> Result<SiteBuildReport, String> {
        let mut report = build_site_into(&archive_dir, &options, config, &staging_dir)?;
        commit_site(&out_dir, &staging_dir)?;
        report.out_dir = out_dir.clone();
        Ok(report)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    result
}

/// Convenience helper used by tests and diagnostics: report which versions of
/// a crate are known from archive project manifests.
pub fn known_crate_versions(archive_dir: &Path, crate_name: &str) -> Result<Vec<String>, String> {
    let archive_dir = absolute_path(archive_dir)?;
    let catalog = read_catalog(&archive_dir)?;
    let mut versions = BTreeSet::new();
    for root in &catalog.roots {
        let project_dir = project_dir_for_root(&archive_dir, &root.name)?;
        if !manifest_path(&project_dir).is_file() {
            continue;
        }
        let manifest = read_manifest(&project_dir)?;
        for entry in manifest.crates.values() {
            if entry.crate_name == crate_name {
                versions.insert(entry.version.clone());
            }
        }
    }
    Ok(sort_versions_desc(&versions))
}

/// Resolve the effective feature policy of a root crate using its vendored
/// manifest metadata; exposed for CLI diagnostics and tests.
pub fn root_feature_policy(
    root: &CatalogRoot,
    crate_dir: &Path,
) -> Result<crate::archive::catalog::RootFeaturePolicy, String> {
    let metadata = read_docs_rs_metadata(crate_dir)?;
    Ok(resolve_root_features(root, &metadata))
}
