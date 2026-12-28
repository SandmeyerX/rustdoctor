use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rustdoc_types::{Crate, ItemEnum};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::extract::DocEntry;
use crate::hash::{source_hash, stable_id};

pub mod deps;
pub mod map;
pub mod review;
pub mod sync;
pub mod translate;

pub const MANIFEST_FORMAT_VERSION: u32 = 1;
pub const PROJECT_ITEM_DOMAIN: &str = "project-item-v1";

const SYSROOT_CRATES: &[&str] = &[
    "core",
    "alloc",
    "std",
    "proc_macro",
    "test",
    "compiler_builtins",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DepMode {
    None,
    Auto,
    All,
    List,
}

impl DepMode {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "none" => Ok(Self::None),
            "auto" => Ok(Self::Auto),
            "all" => Ok(Self::All),
            "list" => Ok(Self::List),
            other => Err(format!(
                "invalid --deps value: {other} (expected none|auto|all|list)"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Auto => "auto",
            Self::All => "all",
            Self::List => "list",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepsConfig {
    pub mode: DepMode,
    pub explicit: Vec<String>,
}

impl Default for DepsConfig {
    fn default() -> Self {
        Self {
            mode: DepMode::Auto,
            explicit: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetConfig {
    pub manifest_path: String,
    pub package: String,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default)]
    pub all_features: bool,
    #[serde(default)]
    pub no_default_features: bool,
    #[serde(default)]
    pub target_triple: Option<String>,
    #[serde(default)]
    pub toolchain: Option<String>,
    #[serde(default)]
    pub rustdoc: Option<String>,
    pub target_dir: String,
    #[serde(default)]
    pub deps: DepsConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CrateRole {
    Root,
    Dep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SelectedBy {
    Root,
    Auto,
    All,
    Explicit,
}

impl SelectedBy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Auto => "auto",
            Self::All => "all",
            Self::Explicit => "explicit",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrateEntry {
    pub dir: String,
    pub role: CrateRole,
    pub active: bool,
    pub selected_by: SelectedBy,
    pub package_id: String,
    pub package_name: String,
    pub crate_name: String,
    pub version: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub resolved_features: Vec<String>,
    pub target_triple: String,
    pub rustdoc_version: String,
    pub doc_fingerprint: String,
    #[serde(default)]
    pub reexport_crates: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_root: Option<String>,
    pub target: TargetConfig,
    pub root_crate_key: String,
    pub crates: BTreeMap<String, CrateEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectUnit {
    pub item_id: String,
    pub path: String,
    pub kind: String,
    pub signature: String,
    pub source: String,
    pub source_hash: String,
    #[serde(default)]
    pub span: Option<String>,
    pub crate_key: String,
    pub crate_name: String,
    pub crate_version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoStatus {
    Ok,
    Error,
}

impl AutoStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoRecord {
    pub item_id: String,
    pub path: String,
    pub kind: String,
    pub source_hash: String,
    pub translation: String,
    pub status: AutoStatus,
    pub backend: String,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualRecord {
    pub item_id: String,
    pub path: String,
    pub kind: String,
    pub source_hash: String,
    pub source: String,
    pub translation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualConflict {
    pub item_id: String,
    pub path: String,
    pub kind: String,
    pub source_hash: String,
    pub source: String,
    pub translation: String,
    pub note: Option<String>,
    pub accepted_translation: String,
    pub line: usize,
    pub accepted_line: usize,
}

/// Result of scanning a shared manual file.
///
/// `records` keeps the first valid record per `(item_id, source_hash)` key.
/// Duplicate records for the same key with different translations are counted
/// in `conflicts` and described in `conflict_details` instead of being returned
/// as usable records.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ManualScan {
    pub records: Vec<ManualRecord>,
    pub conflicts: usize,
    pub conflict_details: Vec<ManualConflict>,
}

/// Counts derived from a crate's current units, matching auto records, and
/// the shared manual records viewed from that crate's perspective.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StatusCounts {
    pub units: usize,
    pub auto_ok: usize,
    pub auto_error: usize,
    pub manual_active: usize,
    pub manual_stale: usize,
    pub manual_obsolete: usize,
    pub manual_conflict: usize,
    pub pending: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrateStatus {
    pub crate_key: String,
    pub crate_name: String,
    pub version: String,
    pub role: CrateRole,
    pub active: bool,
    pub selected_by: SelectedBy,
    pub dir: String,
    pub resolved_features: Vec<String>,
    pub doc_fingerprint: String,
    pub fingerprint_status: String,
    #[serde(flatten)]
    pub counts: StatusCounts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectStatus {
    pub project_dir: String,
    pub root_crate_key: String,
    pub target: TargetConfig,
    pub crates: Vec<CrateStatus>,
    pub warnings: Vec<String>,
}

pub fn manifest_path(project_dir: &Path) -> PathBuf {
    project_dir.join("manifest.json")
}

/// Resolve the directory that holds the shared crate store and `manual/`.
///
/// Normal single-project manifests keep `store_root = None`, in which case the
/// store lives directly in the project directory (`<project>/crates` and
/// `<project>/manual`). Archive manifests set `store_root` to a path relative
/// to the project directory (usually `../..`), and crate entry `dir` values are
/// relative to that store root (`crates/<name>/<version>/<variant>`).
pub fn effective_store_root(project_dir: &Path, manifest: &Manifest) -> Result<PathBuf, String> {
    match manifest.store_root.as_deref() {
        Some(stored) => {
            if stored.trim().is_empty() {
                return Err("manifest.store_root must not be empty".to_string());
            }
            let path = Path::new(stored);
            if path.is_absolute() {
                return Err(format!(
                    "manifest.store_root must be relative to the project directory: {stored}"
                ));
            }
            Ok(resolve_project_path(project_dir, stored))
        }
        None => Ok(project_dir.to_path_buf()),
    }
}

fn store_root_path(project_dir: &Path, store_root: Option<&str>) -> Result<PathBuf, String> {
    match store_root {
        Some(stored) => {
            if stored.trim().is_empty() {
                return Err("store_root must not be empty".to_string());
            }
            let path = Path::new(stored);
            if path.is_absolute() {
                return Err(format!(
                    "store_root must be relative to the project directory: {stored}"
                ));
            }
            Ok(resolve_project_path(project_dir, stored))
        }
        None => Ok(project_dir.to_path_buf()),
    }
}

pub fn crates_dir(project_dir: &Path) -> PathBuf {
    project_dir.join("crates")
}

pub fn crate_dir(project_dir: &Path, entry: &CrateEntry) -> Result<PathBuf, String> {
    validate_dir_name(&entry.dir)?;
    Ok(crates_dir(project_dir).join(&entry.dir))
}

/// Resolve a crate's storage directory for a manifest, honoring `store_root`.
pub fn crate_dir_in(
    project_dir: &Path,
    manifest: &Manifest,
    entry: &CrateEntry,
) -> Result<PathBuf, String> {
    validate_dir_name(&entry.dir)?;
    let store_root = effective_store_root(project_dir, manifest)?;
    Ok(crate_dir_in_store(
        &store_root,
        manifest.store_root.is_some(),
        &entry.dir,
    ))
}

pub fn crate_dir_for_store(
    project_dir: &Path,
    store_root: Option<&str>,
    dir: &str,
) -> Result<PathBuf, String> {
    validate_dir_name(dir)?;
    let store = store_root_path(project_dir, store_root)?;
    Ok(crate_dir_in_store(&store, store_root.is_some(), dir))
}

fn crate_dir_in_store(store_root: &Path, shared_store_layout: bool, dir: &str) -> PathBuf {
    if shared_store_layout {
        store_root.join(dir)
    } else {
        store_root.join("crates").join(dir)
    }
}

pub fn units_path(project_dir: &Path, entry: &CrateEntry) -> Result<PathBuf, String> {
    Ok(crate_dir(project_dir, entry)?.join("units.jsonl"))
}

pub fn units_path_in(
    project_dir: &Path,
    manifest: &Manifest,
    entry: &CrateEntry,
) -> Result<PathBuf, String> {
    Ok(crate_dir_in(project_dir, manifest, entry)?.join("units.jsonl"))
}

pub fn auto_path(project_dir: &Path, entry: &CrateEntry) -> Result<PathBuf, String> {
    Ok(crate_dir(project_dir, entry)?.join("auto.jsonl"))
}

pub fn auto_path_in(
    project_dir: &Path,
    manifest: &Manifest,
    entry: &CrateEntry,
) -> Result<PathBuf, String> {
    Ok(crate_dir_in(project_dir, manifest, entry)?.join("auto.jsonl"))
}

pub fn manual_path(project_dir: &Path, crate_name: &str) -> Result<PathBuf, String> {
    validate_manual_crate_name(crate_name)?;
    Ok(project_dir
        .join("manual")
        .join(format!("{crate_name}.jsonl")))
}

pub fn manual_path_in(
    project_dir: &Path,
    manifest: &Manifest,
    crate_name: &str,
) -> Result<PathBuf, String> {
    validate_manual_crate_name(crate_name)?;
    Ok(effective_store_root(project_dir, manifest)?
        .join("manual")
        .join(format!("{crate_name}.jsonl")))
}

pub fn manual_path_for_store(
    project_dir: &Path,
    store_root: Option<&str>,
    crate_name: &str,
) -> Result<PathBuf, String> {
    validate_manual_crate_name(crate_name)?;
    Ok(store_root_path(project_dir, store_root)?
        .join("manual")
        .join(format!("{crate_name}.jsonl")))
}

fn validate_manual_crate_name(crate_name: &str) -> Result<(), String> {
    if crate_name.is_empty()
        || crate_name == "."
        || crate_name == ".."
        || crate_name.contains('/')
        || crate_name.contains('\\')
    {
        return Err(format!(
            "invalid crate name for manual path: {crate_name:?}"
        ));
    }
    Ok(())
}

pub fn default_crate_dir(crate_key: &str) -> String {
    let mut out = String::with_capacity(crate_key.len());
    for ch in crate_key.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '@' | '+') {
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

/// Default shared-store directory for an archive crate entry.
///
/// The path is relative to the archive store root and follows
/// `crates/<crate_name>/<version>/<variant_hash>`.
pub fn default_archive_crate_dir(
    crate_name: &str,
    version: &str,
    resolved_features: &[String],
    target_triple: &str,
) -> String {
    let variant = variant_hash(resolved_features, target_triple);
    format!("crates/{crate_name}/{version}/{variant}")
}

pub fn validate_dir_name(dir: &str) -> Result<(), String> {
    if dir.is_empty() {
        return Err("crate dir must not be empty".to_string());
    }
    let path = Path::new(dir);
    if path.is_absolute() {
        return Err(format!("crate dir must be relative: {dir}"));
    }
    let mut components = path.components();
    let mut count = 0usize;
    for component in &mut components {
        match component {
            Component::Normal(_) => count += 1,
            _ => {
                return Err(format!(
                    "crate dir must be a relative path without '.', '..' or root components: {dir}"
                ));
            }
        }
    }
    if count == 0 {
        return Err(format!("crate dir must not be empty: {dir}"));
    }
    Ok(())
}

/// Stable short hash identifying a crate document variant by its sorted
/// resolved feature set and target triple.
pub fn variant_hash(resolved_features: &[String], target_triple: &str) -> String {
    let mut features = resolved_features.to_vec();
    features.sort();
    features.dedup();
    let mut input = String::from("rustdoctor-variant-v1\0");
    input.push_str(target_triple);
    input.push('\0');
    for feature in &features {
        input.push_str(feature);
        input.push('\0');
    }
    crate::hash::sha256_hex(input.as_bytes())[..12].to_string()
}

pub fn is_sysroot_crate(name: &str) -> bool {
    SYSROOT_CRATES.contains(&name)
}

pub fn project_item_id(crate_name: &str, path: &str, kind: &str, ordinal: u32) -> String {
    stable_id(&[
        PROJECT_ITEM_DOMAIN,
        crate_name,
        path,
        kind,
        &ordinal.to_string(),
    ])
}

pub fn extract_project_units(
    krate: &Crate,
    crate_key: &str,
    crate_name: &str,
    crate_version: &str,
) -> Vec<ProjectUnit> {
    let docs = crate::extract::extract_docs(krate);
    build_project_units(&docs, crate_key, crate_name, crate_version)
}

fn build_project_units(
    docs: &[DocEntry],
    crate_key: &str,
    crate_name: &str,
    crate_version: &str,
) -> Vec<ProjectUnit> {
    let hashes: Vec<String> = docs.iter().map(|doc| source_hash(&doc.source)).collect();
    let mut groups: BTreeMap<(&str, &str), Vec<usize>> = BTreeMap::new();
    for (index, doc) in docs.iter().enumerate() {
        groups
            .entry((doc.path.as_str(), doc.kind.as_str()))
            .or_default()
            .push(index);
    }

    let mut ordinals = vec![0u32; docs.len()];
    for indices in groups.values_mut() {
        indices.sort_by(|left, right| {
            let a = &docs[*left];
            let b = &docs[*right];
            a.span
                .cmp(&b.span)
                .then_with(|| a.signature.cmp(&b.signature))
                .then_with(|| hashes[*left].cmp(&hashes[*right]))
        });
        for (ordinal, index) in indices.iter().enumerate() {
            ordinals[*index] = ordinal as u32;
        }
    }

    let mut units: Vec<ProjectUnit> = docs
        .iter()
        .enumerate()
        .map(|(index, doc)| ProjectUnit {
            item_id: project_item_id(crate_name, &doc.path, &doc.kind, ordinals[index]),
            path: doc.path.clone(),
            kind: doc.kind.clone(),
            signature: doc.signature.clone(),
            source: doc.source.clone(),
            source_hash: hashes[index].clone(),
            span: doc.span.clone(),
            crate_key: crate_key.to_string(),
            crate_name: crate_name.to_string(),
            crate_version: crate_version.to_string(),
        })
        .collect();
    sort_project_units(&mut units);
    units
}

pub fn sort_project_units(units: &mut [ProjectUnit]) {
    units.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.item_id.cmp(&b.item_id))
    });
}

pub fn reexport_crates(krate: &Crate) -> Vec<String> {
    let mut names = BTreeSet::new();
    for item in krate.index.values() {
        let ItemEnum::Use(use_) = &item.inner else {
            continue;
        };
        let Some(id) = use_.id else {
            continue;
        };
        let Some(summary) = krate.paths.get(&id) else {
            continue;
        };
        if summary.crate_id == 0 {
            continue;
        }
        let Some(external) = krate.external_crates.get(&summary.crate_id) else {
            continue;
        };
        if !is_sysroot_crate(&external.name) {
            names.insert(external.name.clone());
        }
    }
    names.into_iter().collect()
}

pub fn validate_source_hash_format(hash: &str) -> Result<(), String> {
    let Some(hex) = hash.strip_prefix("sha256:") else {
        return Err(format!(
            "invalid source_hash {hash:?}: expected \"sha256:\" followed by 64 lowercase hex digits"
        ));
    };
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(format!(
            "invalid source_hash {hash:?}: expected \"sha256:\" followed by 64 lowercase hex digits"
        ));
    }
    Ok(())
}

pub fn validate_target_config(target: &TargetConfig) -> Result<(), String> {
    if target.manifest_path.trim().is_empty() {
        return Err("manifest.target.manifest_path must not be empty".to_string());
    }
    if target.package.trim().is_empty() {
        return Err("manifest.target.package must not be empty".to_string());
    }
    if target.target_dir.trim().is_empty() {
        return Err("manifest.target.target_dir must not be empty".to_string());
    }
    match target.deps.mode {
        DepMode::List => {
            if target
                .deps
                .explicit
                .iter()
                .all(|spec| spec.trim().is_empty())
            {
                return Err(
                    "manifest.target.deps.mode=list requires at least one explicit --dep spec"
                        .to_string(),
                );
            }
        }
        _ => {
            if !target.deps.explicit.is_empty() {
                return Err(format!(
                    "manifest.target.deps.explicit must be empty when mode={}",
                    target.deps.mode.as_str()
                ));
            }
        }
    }
    Ok(())
}

pub fn validate_manifest(manifest: &Manifest) -> Result<(), String> {
    if manifest.format_version != MANIFEST_FORMAT_VERSION {
        return Err(format!(
            "unsupported manifest format_version {} (expected {})",
            manifest.format_version, MANIFEST_FORMAT_VERSION
        ));
    }
    validate_target_config(&manifest.target)?;
    if let Some(store_root) = &manifest.store_root {
        if store_root.trim().is_empty() {
            return Err("manifest.store_root must not be empty".to_string());
        }
        if Path::new(store_root).is_absolute() {
            return Err(format!(
                "manifest.store_root must be relative to the project directory: {store_root}"
            ));
        }
    }
    if manifest.root_crate_key.is_empty() {
        return Err("manifest.root_crate_key must not be empty".to_string());
    }
    let Some(root) = manifest.crates.get(&manifest.root_crate_key) else {
        return Err(format!(
            "manifest.root_crate_key {} is missing from crates",
            manifest.root_crate_key
        ));
    };
    if root.role != CrateRole::Root || !root.active {
        return Err(format!(
            "root crate {} must have role=root and active=true",
            manifest.root_crate_key
        ));
    }

    let mut dirs: HashMap<String, String> = HashMap::new();
    for (key, entry) in &manifest.crates {
        if key.trim().is_empty() {
            return Err("manifest crate key must not be empty".to_string());
        }
        let expected_prefix = format!("{}@{}", entry.crate_name, entry.version);
        let key_ok = key == &expected_prefix
            || key
                .strip_prefix(&expected_prefix)
                .is_some_and(|rest| rest.starts_with('+') && rest.len() > 1);
        if !key_ok {
            return Err(format!(
                "manifest crate key {key:?} does not match crate_name/version {}",
                expected_prefix
            ));
        }
        if entry.package_id.trim().is_empty()
            || entry.package_name.trim().is_empty()
            || entry.crate_name.trim().is_empty()
            || entry.version.trim().is_empty()
        {
            return Err(format!(
                "manifest crate {key} is missing required package metadata"
            ));
        }
        validate_dir_name(&entry.dir).map_err(|error| format!("manifest crate {key}: {error}"))?;
        let normalized_dir = entry.dir.to_ascii_lowercase();
        if let Some(other) = dirs.insert(normalized_dir, key.clone()) {
            return Err(format!(
                "manifest crates {other} and {key} share dir {:?}",
                entry.dir
            ));
        }
        if !entry.doc_fingerprint.is_empty() {
            validate_source_hash_format(&entry.doc_fingerprint)
                .map_err(|error| format!("manifest crate {key} doc_fingerprint: {error}"))?;
        }
    }
    Ok(())
}

pub fn read_manifest(project_dir: &Path) -> Result<Manifest, String> {
    let path = manifest_path(project_dir);
    let data = fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let manifest: Manifest = serde_json::from_slice(&data)
        .map_err(|error| format!("{}: invalid manifest JSON: {error}", path.display()))?;
    validate_manifest(&manifest).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(manifest)
}

pub fn write_manifest(project_dir: &Path, manifest: &Manifest) -> Result<(), String> {
    validate_manifest(manifest)?;
    let path = manifest_path(project_dir);
    write_atomic_with(&path, |writer| {
        serde_json::to_writer_pretty(&mut *writer, manifest)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        writer
            .write_all(b"\n")
            .map_err(|error| format!("{}: {error}", path.display()))
    })
}

/// Write any serializable value as pretty JSON with a trailing newline using
/// an atomic replacement of the destination file.
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    write_atomic_with(path, |writer| {
        serde_json::to_writer_pretty(&mut *writer, value)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        writer
            .write_all(b"\n")
            .map_err(|error| format!("{}: {error}", path.display()))
    })
}

/// Resolve `--crate` selectors against active project crates.
///
/// With no selectors, every active crate is returned. Each selector may be a
/// full `crate_key` or a crate name; a crate name that matches multiple active
/// versions is rejected as ambiguous. Results are sorted with the root crate
/// first and then by crate key.
pub fn select_active_crates(
    manifest: &Manifest,
    selectors: &[String],
) -> Result<Vec<String>, String> {
    let mut selected = BTreeSet::new();
    if selectors.is_empty() {
        selected.extend(
            manifest
                .crates
                .iter()
                .filter(|(_, entry)| entry.active)
                .map(|(key, _)| key.clone()),
        );
    } else {
        for raw in selectors {
            let selector = raw.trim();
            if selector.is_empty() {
                return Err("--crate spec must not be empty".to_string());
            }
            if let Some((key, entry)) = manifest.crates.get_key_value(selector) {
                if !entry.active {
                    return Err(format!(
                        "crate {key} is inactive in this project; re-enable and sync it before selecting it"
                    ));
                }
                selected.insert(key.clone());
                continue;
            }

            let all_matches: Vec<(&String, &CrateEntry)> = manifest
                .crates
                .iter()
                .filter(|(_, entry)| {
                    entry.crate_name == selector
                        || format!("{}@{}", entry.crate_name, entry.version) == selector
                })
                .collect();
            let active_matches: Vec<(&String, &CrateEntry)> = all_matches
                .iter()
                .copied()
                .filter(|(_, entry)| entry.active)
                .collect();
            if active_matches.len() == 1 {
                selected.insert(active_matches[0].0.clone());
            } else if active_matches.len() > 1 {
                let keys: Vec<&str> = active_matches.iter().map(|(key, _)| key.as_str()).collect();
                return Err(format!(
                    "ambiguous crate selector {selector:?}: matches {}; use a crate_key or name@version",
                    keys.join(", ")
                ));
            } else if !all_matches.is_empty() {
                let keys: Vec<&str> = all_matches.iter().map(|(key, _)| key.as_str()).collect();
                return Err(format!(
                    "crate selector {selector:?} only matches inactive crate(s): {}; re-enable and sync first",
                    keys.join(", ")
                ));
            } else {
                let active: Vec<&str> = manifest
                    .crates
                    .iter()
                    .filter(|(_, entry)| entry.active)
                    .map(|(key, _)| key.as_str())
                    .collect();
                return Err(format!(
                    "unknown crate selector {selector:?}; active crates: {}",
                    if active.is_empty() {
                        "-".to_string()
                    } else {
                        active.join(", ")
                    }
                ));
            }
        }
    }

    let root_key = manifest.root_crate_key.as_str();
    let mut keys: Vec<String> = selected.into_iter().collect();
    keys.sort_by(|left, right| {
        (left.as_str() != root_key)
            .cmp(&(right.as_str() != root_key))
            .then_with(|| left.cmp(right))
    });
    Ok(keys)
}

pub fn read_project_units(path: &Path) -> Result<Vec<ProjectUnit>, String> {
    let records = read_jsonl::<ProjectUnit>(path)?;
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut units = Vec::with_capacity(records.len());
    for (line, unit) in records {
        validate_project_unit(&unit)
            .map_err(|error| format!("{}:{line}: {error}", path.display()))?;
        if let Some(previous) = seen.insert(unit.item_id.clone(), line) {
            return Err(format!(
                "{}:{line}: duplicate item_id {} (first seen at line {previous})",
                path.display(),
                unit.item_id
            ));
        }
        units.push(unit);
    }
    Ok(units)
}

fn validate_project_unit(unit: &ProjectUnit) -> Result<(), String> {
    if unit.item_id.trim().is_empty()
        || unit.path.trim().is_empty()
        || unit.kind.trim().is_empty()
        || unit.crate_key.trim().is_empty()
        || unit.crate_name.trim().is_empty()
        || unit.crate_version.trim().is_empty()
    {
        return Err("unit is missing required identity fields".to_string());
    }
    validate_source_hash_format(&unit.source_hash)?;
    let actual = source_hash(&unit.source);
    if actual != unit.source_hash {
        return Err(format!(
            "source_hash mismatch for item {}: expected {}, computed {}",
            unit.item_id, unit.source_hash, actual
        ));
    }
    Ok(())
}

pub fn write_project_units(path: &Path, units: &[ProjectUnit]) -> Result<(), String> {
    let mut seen: HashMap<&str, ()> = HashMap::new();
    for unit in units {
        validate_project_unit(unit)?;
        if seen.insert(unit.item_id.as_str(), ()).is_some() {
            return Err(format!(
                "duplicate item_id {} in project units",
                unit.item_id
            ));
        }
    }
    let mut sorted: Vec<&ProjectUnit> = units.iter().collect();
    sorted.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.item_id.cmp(&b.item_id))
    });
    write_jsonl_atomic(path, &sorted)
}

pub fn read_auto(path: &Path) -> Result<Vec<AutoRecord>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let records = read_jsonl::<AutoRecord>(path)?;
    let mut seen: HashMap<(String, String), usize> = HashMap::new();
    let mut out = Vec::with_capacity(records.len());
    for (line, record) in records {
        validate_auto_record(&record)
            .map_err(|error| format!("{}:{line}: {error}", path.display()))?;
        let key = (record.item_id.clone(), record.source_hash.clone());
        if let Some(previous) = seen.insert(key, line) {
            return Err(format!(
                "{}:{line}: duplicate auto record for item {} / {} (first seen at line {previous})",
                path.display(),
                record.item_id,
                record.source_hash
            ));
        }
        out.push(record);
    }
    Ok(out)
}

pub(crate) fn validate_auto_record(record: &AutoRecord) -> Result<(), String> {
    if record.item_id.trim().is_empty()
        || record.path.trim().is_empty()
        || record.kind.trim().is_empty()
        || record.backend.trim().is_empty()
    {
        return Err("auto record is missing required fields".to_string());
    }
    validate_source_hash_format(&record.source_hash)?;
    match record.status {
        AutoStatus::Ok => {
            if record.translation.trim().is_empty() {
                return Err("auto record with status=ok has an empty translation".to_string());
            }
            if let Some(error) = &record.error {
                return Err(format!(
                    "auto record with status=ok must not have an error: {error}"
                ));
            }
        }
        AutoStatus::Error => {
            if !record.translation.is_empty() {
                return Err(
                    "auto record with status=error must have an empty translation".to_string(),
                );
            }
            if record
                .error
                .as_deref()
                .is_none_or(|error| error.trim().is_empty())
            {
                return Err("auto record with status=error must have a non-empty error".to_string());
            }
        }
    }
    Ok(())
}

pub fn write_auto(path: &Path, records: &[AutoRecord]) -> Result<(), String> {
    let mut seen: HashMap<(String, String), &AutoRecord> = HashMap::new();
    for record in records {
        validate_auto_record(record)?;
        let key = (record.item_id.clone(), record.source_hash.clone());
        if let Some(previous) = seen.insert(key, record)
            && previous != record
        {
            return Err(format!(
                "conflicting auto records for item {} / {}",
                record.item_id, record.source_hash
            ));
        }
    }
    let mut sorted: Vec<&AutoRecord> = records.iter().collect();
    sorted.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.item_id.cmp(&b.item_id))
            .then_with(|| a.source_hash.cmp(&b.source_hash))
    });
    write_jsonl_atomic(path, &sorted)
}

pub fn read_manual(path: &Path) -> Result<Vec<ManualRecord>, String> {
    let scan = parse_manual(path, false)?;
    Ok(scan.records)
}

/// Load a shared manual file, counting duplicate-key translation conflicts
/// instead of failing on them. Structural errors (invalid JSON, missing
/// fields, blank translation, `source_hash` mismatch) are still errors.
pub fn scan_manual(path: &Path) -> Result<ManualScan, String> {
    parse_manual(path, true)
}

fn parse_manual(path: &Path, allow_conflicts: bool) -> Result<ManualScan, String> {
    if !path.exists() {
        return Ok(ManualScan::default());
    }
    let records = read_jsonl::<ManualRecord>(path)?;
    let mut seen: HashMap<(String, String), (usize, ManualRecord)> = HashMap::new();
    let mut out: Vec<ManualRecord> = Vec::new();
    let mut conflicts = 0usize;
    let mut conflict_details: Vec<ManualConflict> = Vec::new();
    for (line, record) in records {
        validate_manual_record(&record)
            .map_err(|error| format!("{}:{line}: {error}", path.display()))?;
        let key = (record.item_id.clone(), record.source_hash.clone());
        if let Some((previous_line, previous)) = seen.get(&key) {
            if previous.translation != record.translation {
                if allow_conflicts {
                    conflicts += 1;
                    conflict_details.push(ManualConflict {
                        item_id: record.item_id.clone(),
                        path: record.path.clone(),
                        kind: record.kind.clone(),
                        source_hash: record.source_hash.clone(),
                        source: record.source.clone(),
                        translation: record.translation.clone(),
                        note: record.note.clone(),
                        accepted_translation: previous.translation.clone(),
                        line,
                        accepted_line: *previous_line,
                    });
                    continue;
                }
                return Err(format!(
                    "{}:{line}: manual conflict for item {} / {}: translation differs from line {previous_line}; fix: remove line {line} or make both translations identical, then rerun",
                    path.display(),
                    record.item_id,
                    record.source_hash
                ));
            }
            continue;
        }
        seen.insert(key, (line, record.clone()));
        out.push(record);
    }
    Ok(ManualScan {
        records: out,
        conflicts,
        conflict_details,
    })
}

fn validate_manual_record(record: &ManualRecord) -> Result<(), String> {
    if record.item_id.trim().is_empty()
        || record.path.trim().is_empty()
        || record.kind.trim().is_empty()
    {
        return Err(
            "manual record is missing required identity fields (fill in item_id/path/kind or remove the record)"
                .to_string(),
        );
    }
    validate_source_hash_format(&record.source_hash)?;
    if record.translation.trim().is_empty() {
        return Err(format!(
            "manual translation for item {} must not be blank (remove the record or provide a translation)",
            record.item_id
        ));
    }
    let actual = source_hash(&record.source);
    if actual != record.source_hash {
        return Err(format!(
            "source_hash mismatch for item {}: recorded {}, computed {} (fix: restore the source text that matches the recorded hash, or update both source and source_hash deliberately; do not hand-edit the hash alone)",
            record.item_id, record.source_hash, actual
        ));
    }
    Ok(())
}

/// Format one duplicate-key manual conflict with the file, line numbers and a
/// concrete repair hint. Shared by status/review/map diagnostics.
pub fn format_manual_conflict(manual_file: &Path, conflict: &ManualConflict) -> String {
    format!(
        "{}:{}: item {} path {} [{}] source_hash {} has conflicting duplicate translation {} (accepted at line {}: {}); fix: remove line {} or make both translations identical, then rerun",
        manual_file.display(),
        conflict.line,
        conflict.item_id,
        conflict.path,
        conflict.kind,
        conflict.source_hash,
        preview_text(&conflict.translation, 60),
        conflict.accepted_line,
        preview_text(&conflict.accepted_translation, 60),
        conflict.line
    )
}

/// Short escaped preview of text for diagnostics.
pub fn preview_text(value: &str, max_chars: usize) -> String {
    let mut escaped = String::new();
    for ch in value.chars() {
        match ch {
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            other => escaped.push(other),
        }
    }
    let mut out = String::new();
    let mut chars = escaped.chars();
    for _ in 0..max_chars {
        let Some(ch) = chars.next() else {
            return format!("\"{out}\"");
        };
        out.push(ch);
    }
    if chars.next().is_some() {
        out.push_str("...");
    }
    format!("\"{out}\"")
}

pub fn write_manual(path: &Path, records: &[ManualRecord]) -> Result<(), String> {
    let mut seen: HashMap<(String, String), ManualRecord> = HashMap::new();
    for record in records {
        validate_manual_record(record)?;
        let key = (record.item_id.clone(), record.source_hash.clone());
        if let Some(previous) = seen.get(&key) {
            if previous.translation != record.translation {
                return Err(format!(
                    "manual conflict for item {} / {}: translation differs",
                    record.item_id, record.source_hash
                ));
            }
        } else {
            seen.insert(key, record.clone());
        }
    }
    let mut sorted: Vec<&ManualRecord> = seen.values().collect();
    sorted.sort_by(|a, b| {
        a.item_id
            .cmp(&b.item_id)
            .then_with(|| a.source_hash.cmp(&b.source_hash))
    });
    write_jsonl_atomic(path, &sorted)
}

/// Resolve counts and effective translation availability for a crate from its
/// current units, its `auto.jsonl` records, and the shared manual records.
pub fn compute_status_counts(
    units: &[ProjectUnit],
    auto: &[AutoRecord],
    manual: &[ManualRecord],
    manual_conflicts: usize,
) -> StatusCounts {
    let unit_keys: HashSet<(&str, &str)> = units
        .iter()
        .map(|unit| (unit.item_id.as_str(), unit.source_hash.as_str()))
        .collect();
    let unit_item_ids: HashSet<&str> = units.iter().map(|unit| unit.item_id.as_str()).collect();

    let mut counts = StatusCounts {
        units: units.len(),
        manual_conflict: manual_conflicts,
        ..StatusCounts::default()
    };

    let mut active_manual_keys: HashSet<(&str, &str)> = HashSet::new();
    for record in manual {
        let key = (record.item_id.as_str(), record.source_hash.as_str());
        if unit_keys.contains(&key) {
            counts.manual_active += 1;
            if !record.translation.trim().is_empty() {
                active_manual_keys.insert(key);
            }
        } else if unit_item_ids.contains(record.item_id.as_str()) {
            counts.manual_stale += 1;
        } else {
            counts.manual_obsolete += 1;
        }
    }

    let mut auto_ok_keys: HashSet<(&str, &str)> = HashSet::new();
    for record in auto {
        let key = (record.item_id.as_str(), record.source_hash.as_str());
        if !unit_keys.contains(&key) {
            continue;
        }
        match record.status {
            AutoStatus::Ok if !record.translation.trim().is_empty() => {
                counts.auto_ok += 1;
                auto_ok_keys.insert(key);
            }
            AutoStatus::Ok => {}
            AutoStatus::Error => counts.auto_error += 1,
        }
    }

    counts.pending = units
        .iter()
        .filter(|unit| {
            let key = (unit.item_id.as_str(), unit.source_hash.as_str());
            !active_manual_keys.contains(&key) && !auto_ok_keys.contains(&key)
        })
        .count();
    counts
}

pub fn project_status(project_dir: &Path, include_inactive: bool) -> Result<ProjectStatus, String> {
    let project_dir = absolute_path(project_dir)?;
    let manifest = read_manifest(&project_dir)?;
    let mut warnings = Vec::new();
    let mut manual_cache: BTreeMap<String, ManualScan> = BTreeMap::new();
    let mut crates = Vec::new();

    for (key, entry) in &manifest.crates {
        if !include_inactive && !entry.active {
            continue;
        }
        let units_file = units_path_in(&project_dir, &manifest, entry)?;
        let units_exists = units_file.is_file();
        let units = if units_exists {
            read_project_units(&units_file).map_err(|error| format!("crate {key}: {error}"))?
        } else {
            Vec::new()
        };
        let auto_file = auto_path_in(&project_dir, &manifest, entry)?;
        let auto = read_auto(&auto_file).map_err(|error| format!("crate {key}: {error}"))?;

        if !manual_cache.contains_key(&entry.crate_name) {
            let manual_file = manual_path_in(&project_dir, &manifest, &entry.crate_name)?;
            let scan = scan_manual(&manual_file)
                .map_err(|error| format!("crate {key}: invalid shared manual file: {error}"))?;
            if scan.conflicts > 0 {
                let first = scan
                    .conflict_details
                    .first()
                    .map(|conflict| format_manual_conflict(&manual_file, conflict))
                    .unwrap_or_else(|| {
                        format!(
                            "{} has {} conflicting duplicate record(s)",
                            manual_file.display(),
                            scan.conflicts
                        )
                    });
                let more = if scan.conflicts > 1 {
                    format!("; ... and {} more conflict(s)", scan.conflicts - 1)
                } else {
                    String::new()
                };
                warnings.push(format!(
                    "crate {}: shared manual file {} has {} conflicting duplicate record(s); resolve them before running project map: {first}{more}",
                    entry.crate_name,
                    manual_file.display(),
                    scan.conflicts
                ));
            }
            manual_cache.insert(entry.crate_name.clone(), scan);
        }
        let scan = &manual_cache[&entry.crate_name];
        let counts = compute_status_counts(&units, &auto, &scan.records, scan.conflicts);
        let fingerprint_status = if entry.doc_fingerprint.is_empty() {
            "missing-fingerprint"
        } else if !units_exists {
            "missing-units"
        } else {
            "ok"
        };
        crates.push(CrateStatus {
            crate_key: key.clone(),
            crate_name: entry.crate_name.clone(),
            version: entry.version.clone(),
            role: entry.role,
            active: entry.active,
            selected_by: entry.selected_by,
            dir: entry.dir.clone(),
            resolved_features: entry.resolved_features.clone(),
            doc_fingerprint: entry.doc_fingerprint.clone(),
            fingerprint_status: fingerprint_status.to_string(),
            counts,
        });
    }

    crates.sort_by(|a, b| {
        (a.crate_key != manifest.root_crate_key)
            .cmp(&(b.crate_key != manifest.root_crate_key))
            .then_with(|| a.crate_key.cmp(&b.crate_key))
    });
    Ok(ProjectStatus {
        project_dir: path_to_stored(&project_dir),
        root_crate_key: manifest.root_crate_key.clone(),
        target: manifest.target.clone(),
        crates,
        warnings,
    })
}

fn read_jsonl<T: DeserializeOwned>(path: &Path) -> Result<Vec<(usize, T)>, String> {
    let file = File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let reader = BufReader::new(file);
    let mut records = Vec::new();
    for (index, line) in reader.lines().enumerate() {
        let line = line.map_err(|error| format!("{}: {error}", path.display()))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let record = serde_json::from_str(trimmed)
            .map_err(|error| format!("{}:{}: {error}", path.display(), index + 1))?;
        records.push((index + 1, record));
    }
    Ok(records)
}

pub fn write_jsonl_atomic<T: Serialize>(path: &Path, records: &[T]) -> Result<(), String> {
    write_atomic_with(path, |writer| {
        for record in records {
            serde_json::to_writer(&mut *writer, record)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            writer
                .write_all(b"\n")
                .map_err(|error| format!("{}: {error}", path.display()))?;
        }
        Ok(())
    })
}

fn write_atomic_with<F>(path: &Path, write: F) -> Result<(), String>
where
    F: FnOnce(&mut BufWriter<File>) -> Result<(), String>,
{
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    let temp_path = temp_sibling(path, "tmp")?;
    let result = (|| -> Result<(), String> {
        {
            let file = File::create(&temp_path)
                .map_err(|error| format!("{}: {error}", temp_path.display()))?;
            let mut writer = BufWriter::new(file);
            write(&mut writer)?;
            writer
                .flush()
                .map_err(|error| format!("{}: {error}", temp_path.display()))?;
            writer
                .get_ref()
                .sync_all()
                .map_err(|error| format!("{}: {error}", temp_path.display()))?;
        }
        replace_file(&temp_path, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

fn replace_file(temp_path: &Path, target: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        if target.exists() {
            let backup = temp_sibling(target, "bak")?;
            fs::rename(target, &backup).map_err(|error| {
                format!(
                    "{}: failed to move existing file aside: {error}",
                    target.display()
                )
            })?;
            match fs::rename(temp_path, target) {
                Ok(()) => {
                    let _ = fs::remove_file(&backup);
                    Ok(())
                }
                Err(error) => {
                    let _ = fs::rename(&backup, target);
                    Err(format!("{}: {error}", target.display()))
                }
            }
        } else {
            fs::rename(temp_path, target).map_err(|error| format!("{}: {error}", target.display()))
        }
    }
    #[cfg(not(windows))]
    {
        fs::rename(temp_path, target).map_err(|error| format!("{}: {error}", target.display()))
    }
}

fn temp_sibling(path: &Path, kind: &str) -> Result<PathBuf, String> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .ok_or_else(|| format!("{}: missing file name", path.display()))?
        .to_string_lossy();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!(
        ".{file_name}.{kind}-{}-{nonce}-{sequence}",
        std::process::id()
    )))
}

/// Convert a path to an absolute, lexically cleaned path (`.`/`..` removed)
/// without resolving symlinks or adding Windows verbatim prefixes.
pub fn absolute_path(path: &Path) -> Result<PathBuf, String> {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| format!("failed to read current directory: {error}"))?
            .join(path)
    };
    Ok(normalize_lexical(&joined))
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if out.file_name().is_some() {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Return `target` relative to `base` when possible, otherwise `target` as-is.
///
/// Both paths are expected to be absolute and lexically normalized (see
/// [`absolute_path`]). Targets on a different drive/root are returned as-is.
pub fn relative_path(base: &Path, target: &Path) -> PathBuf {
    let base_components: Vec<Component<'_>> = base.components().collect();
    let target_components: Vec<Component<'_>> = target.components().collect();
    let common = base_components
        .iter()
        .zip(&target_components)
        .take_while(|(left, right)| left == right)
        .count();
    if common == 0 && (base.is_absolute() || target.is_absolute()) {
        return target.to_path_buf();
    }
    let mut out = PathBuf::new();
    for component in &base_components[common..] {
        match component {
            Component::Normal(_) | Component::ParentDir => out.push(".."),
            _ => return target.to_path_buf(),
        }
    }
    for component in &target_components[common..] {
        out.push(component.as_os_str());
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Serialize a relative path for manifest JSON using forward slashes.
pub fn path_to_stored(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.replace('\\', "/")
}

pub fn resolve_project_path(project_dir: &Path, stored: &str) -> PathBuf {
    let path = Path::new(stored);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        project_dir.join(path)
    };
    normalize_lexical(&joined)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdoc_types::{
        Crate as RustdocCrate, ExternalCrate, Id, Item, ItemKind, ItemSummary, Target, Use,
        Visibility,
    };
    use serde::Serializer;
    use serde::ser::Error as _;

    fn entry(key: &str, dir: &str, role: CrateRole) -> (String, CrateEntry) {
        let (name, version) = key.split_once('@').unwrap();
        let crate_name = name.split('+').next().unwrap().to_string();
        (
            key.to_string(),
            CrateEntry {
                dir: dir.to_string(),
                role,
                active: true,
                selected_by: if role == CrateRole::Root {
                    SelectedBy::Root
                } else {
                    SelectedBy::All
                },
                package_id: format!("path+file:///tmp/{key}"),
                package_name: crate_name.replace('_', "-"),
                crate_name,
                version: version.to_string(),
                source: None,
                resolved_features: Vec::new(),
                target_triple: "x86_64-unknown-linux-gnu".to_string(),
                rustdoc_version: "rustdoc 1.0.0".to_string(),
                doc_fingerprint: source_hash("fingerprint"),
                reexport_crates: Vec::new(),
            },
        )
    }

    fn manifest_with_entries() -> Manifest {
        let root = entry("demo@0.1.0", "demo@0.1.0", CrateRole::Root);
        let dep = entry("dep@0.2.0", "dep@0.2.0", CrateRole::Dep);
        Manifest {
            format_version: MANIFEST_FORMAT_VERSION,
            store_root: None,
            target: TargetConfig {
                manifest_path: "../Cargo.toml".to_string(),
                package: "demo".to_string(),
                features: vec!["alloc".to_string()],
                all_features: false,
                no_default_features: false,
                target_triple: None,
                toolchain: None,
                rustdoc: None,
                target_dir: "target".to_string(),
                deps: DepsConfig {
                    mode: DepMode::All,
                    explicit: Vec::new(),
                },
            },
            root_crate_key: "demo@0.1.0".to_string(),
            crates: BTreeMap::from([root, dep]),
        }
    }

    fn unit(item_id: &str, path: &str, source: &str) -> ProjectUnit {
        ProjectUnit {
            item_id: item_id.to_string(),
            path: path.to_string(),
            kind: "function".to_string(),
            signature: format!("fn {path}"),
            source: source.to_string(),
            source_hash: source_hash(source),
            span: Some("src/lib.rs:1:1".to_string()),
            crate_key: "demo@0.1.0".to_string(),
            crate_name: "demo".to_string(),
            crate_version: "0.1.0".to_string(),
        }
    }

    fn manual(item_id: &str, source: &str, translation: &str) -> ManualRecord {
        ManualRecord {
            item_id: item_id.to_string(),
            path: "demo::item".to_string(),
            kind: "function".to_string(),
            source_hash: source_hash(source),
            source: source.to_string(),
            translation: translation.to_string(),
            note: None,
        }
    }

    fn auto_ok(item_id: &str, source: &str, translation: &str) -> AutoRecord {
        AutoRecord {
            item_id: item_id.to_string(),
            path: format!("demo::{item_id}"),
            kind: "function".to_string(),
            source_hash: source_hash(source),
            translation: translation.to_string(),
            status: AutoStatus::Ok,
            backend: "mock".to_string(),
            error: None,
        }
    }

    fn auto_error(item_id: &str, source: &str) -> AutoRecord {
        AutoRecord {
            item_id: item_id.to_string(),
            path: format!("demo::{item_id}"),
            kind: "function".to_string(),
            source_hash: source_hash(source),
            translation: String::new(),
            status: AutoStatus::Error,
            backend: "mock".to_string(),
            error: Some("boom".to_string()),
        }
    }

    #[test]
    fn project_item_id_matches_fixed_vector() {
        assert_eq!(
            project_item_id("phc", "phc::PasswordHash", "struct", 0),
            "c45c9d3b2cd2e752"
        );
        assert_eq!(
            project_item_id("argon2", "argon2::Params", "struct", 0),
            "140733d747827881"
        );
        assert_ne!(
            project_item_id("phc", "phc::PasswordHash", "struct", 0),
            project_item_id("phc", "phc::PasswordHash", "struct", 1)
        );
        assert_ne!(
            project_item_id("phc", "phc::PasswordHash", "struct", 0),
            project_item_id("other", "phc::PasswordHash", "struct", 0)
        );
    }

    #[test]
    fn item_identity_survives_source_and_version_changes_but_tracks_crate_name() {
        let docs_old = vec![DocEntry {
            path: "demo::f".to_string(),
            kind: "function".to_string(),
            signature: "fn f()".to_string(),
            source: "Old docs.".to_string(),
            span: Some("src/lib.rs:1:1".to_string()),
        }];
        let docs_new = vec![DocEntry {
            path: "demo::f".to_string(),
            kind: "function".to_string(),
            signature: "fn f(x: u8)".to_string(),
            source: "New docs.".to_string(),
            span: Some("src/lib.rs:1:1".to_string()),
        }];
        let old = build_project_units(&docs_old, "demo@0.1.0", "demo", "0.1.0");
        let new_version = build_project_units(&docs_new, "demo@0.2.0", "demo", "0.2.0");
        assert_eq!(old[0].item_id, new_version[0].item_id);
        assert_ne!(old[0].source_hash, new_version[0].source_hash);

        let other_crate = build_project_units(&docs_old, "other@0.1.0", "other", "0.1.0");
        assert_ne!(old[0].item_id, other_crate[0].item_id);
    }

    #[test]
    fn duplicate_path_and_kind_get_stable_ordinals() {
        let docs = vec![
            DocEntry {
                path: "demo::f".to_string(),
                kind: "function".to_string(),
                signature: "fn f()".to_string(),
                source: "second docs".to_string(),
                span: Some("src/lib.rs:20:1".to_string()),
            },
            DocEntry {
                path: "demo::f".to_string(),
                kind: "function".to_string(),
                signature: "fn f()".to_string(),
                source: "first docs".to_string(),
                span: Some("src/lib.rs:10:1".to_string()),
            },
        ];
        let first = build_project_units(&docs, "demo@0.1.0", "demo", "0.1.0");
        let second = build_project_units(&docs, "demo@0.2.0", "demo", "0.2.0");
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].path, "demo::f");
        assert_ne!(first[0].item_id, first[1].item_id);
        let ids_first: BTreeSet<_> = first.iter().map(|unit| unit.item_id.clone()).collect();
        let ids_second: BTreeSet<_> = second.iter().map(|unit| unit.item_id.clone()).collect();
        assert_eq!(ids_first, ids_second);
        assert_eq!(
            project_item_id("demo", "demo::f", "function", 0),
            project_item_id("demo", "demo::f", "function", 0)
        );
        assert_eq!(
            build_project_units(&docs, "demo@0.1.0", "demo", "0.1.0")
                .iter()
                .map(|unit| unit.item_id.clone())
                .collect::<Vec<_>>(),
            first
                .iter()
                .map(|unit| unit.item_id.clone())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn manifest_roundtrip_and_validation() {
        let temp = tempfile::tempdir().unwrap();
        let manifest = manifest_with_entries();
        write_manifest(temp.path(), &manifest).unwrap();
        let loaded = read_manifest(temp.path()).unwrap();
        assert_eq!(loaded, manifest);

        let mut bad_version = manifest.clone();
        bad_version.format_version = 99;
        assert!(validate_manifest(&bad_version).is_err());

        let mut unsafe_dir = manifest.clone();
        unsafe_dir.crates.get_mut("demo@0.1.0").unwrap().dir = "../escape".to_string();
        assert!(validate_manifest(&unsafe_dir).is_err());

        let mut duplicate_dir = manifest.clone();
        duplicate_dir.crates.get_mut("dep@0.2.0").unwrap().dir = "demo@0.1.0".to_string();
        assert!(validate_manifest(&duplicate_dir).is_err());

        let mut list_without_dep = manifest.clone();
        list_without_dep.target.deps = DepsConfig {
            mode: DepMode::List,
            explicit: Vec::new(),
        };
        assert!(validate_manifest(&list_without_dep).is_err());

        let mut non_list_with_dep = manifest.clone();
        non_list_with_dep.target.deps.explicit = vec!["dep".to_string()];
        assert!(validate_manifest(&non_list_with_dep).is_err());
    }

    #[test]
    fn units_roundtrip_sorting_and_hash_validation() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("units.jsonl");
        let units = vec![
            unit("b", "demo::b", "second"),
            unit("a", "demo::a", "first"),
        ];
        write_project_units(&path, &units).unwrap();
        let loaded = read_project_units(&path).unwrap();
        assert_eq!(loaded[0].path, "demo::a");
        assert_eq!(loaded[1].path, "demo::b");

        let mut invalid = loaded.clone();
        invalid[0].source_hash = source_hash("other");
        assert!(write_project_units(&path, &invalid).is_err());

        let mut duplicate = loaded;
        duplicate[1].item_id = duplicate[0].item_id.clone();
        assert!(write_project_units(&path, &duplicate).is_err());
    }

    #[test]
    fn manual_roundtrip_dedupes_identical_and_rejects_conflicts() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("manual.jsonl");
        let record = manual("item-a", "source text", "译文一");
        write_manual(&path, &[record.clone(), record.clone()]).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 1);
        let loaded = read_manual(&path).unwrap();
        assert_eq!(loaded, vec![record.clone()]);

        let mut duplicate_identical = record.clone();
        duplicate_identical.note = Some("different note".to_string());
        let mut both = record.clone();
        both.translation = "another translation".to_string();
        let raw = format!(
            "{}\n{}\n",
            serde_json::to_string(&duplicate_identical).unwrap(),
            serde_json::to_string(&both).unwrap()
        );
        fs::write(&path, raw).unwrap();
        let error = read_manual(&path).unwrap_err();
        assert!(error.contains("manual conflict"), "{error}");
        assert!(error.contains(":2:"), "{error}");

        let mut bad_hash = record;
        bad_hash.source_hash = source_hash("different source");
        fs::write(
            &path,
            format!("{}\n", serde_json::to_string(&bad_hash).unwrap()),
        )
        .unwrap();
        let error = read_manual(&path).unwrap_err();
        assert!(error.contains(":1:"), "{error}");
        assert!(error.contains("source_hash mismatch"), "{error}");
        assert!(error.contains("do not hand-edit"), "{error}");
    }

    #[test]
    fn manual_rejects_blank_translation_and_invalid_hash_format() {
        let record = manual("item-a", "source", "译文");
        let mut blank = record.clone();
        blank.translation = "  \n".to_string();
        assert!(validate_manual_record(&blank).is_err());

        let mut bad_format = record;
        bad_format.source_hash = "sha256:ABC".to_string();
        assert!(validate_manual_record(&bad_format).is_err());
        assert!(validate_source_hash_format("sha256:nothex").is_err());
        assert!(validate_source_hash_format(&source_hash("ok")).is_ok());
    }

    #[test]
    fn auto_roundtrip_and_status_validation() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("auto.jsonl");
        assert!(read_auto(&path).unwrap().is_empty());
        let records = vec![
            AutoRecord {
                item_id: "item-b".to_string(),
                path: "demo::b".to_string(),
                kind: "function".to_string(),
                source_hash: source_hash("b"),
                translation: "乙".to_string(),
                status: AutoStatus::Ok,
                backend: "mock".to_string(),
                error: None,
            },
            AutoRecord {
                item_id: "item-a".to_string(),
                path: "demo::a".to_string(),
                kind: "function".to_string(),
                source_hash: source_hash("a"),
                translation: String::new(),
                status: AutoStatus::Error,
                backend: "mock".to_string(),
                error: Some("timeout".to_string()),
            },
        ];
        write_auto(&path, &records).unwrap();
        let loaded = read_auto(&path).unwrap();
        assert_eq!(loaded[0].item_id, "item-a");
        assert_eq!(loaded[1].item_id, "item-b");

        let mut invalid_ok = loaded[1].clone();
        invalid_ok.translation.clear();
        assert!(write_auto(&path, &[invalid_ok]).is_err());
        let mut invalid_error = loaded[1].clone();
        invalid_error.status = AutoStatus::Error;
        invalid_error.error = Some("boom".to_string());
        assert!(write_auto(&path, &[invalid_error]).is_err());
    }

    #[test]
    fn atomic_write_failure_preserves_old_file() {
        struct FailingRecord;
        impl Serialize for FailingRecord {
            fn serialize<S>(&self, _serializer: S) -> Result<S::Ok, S::Error>
            where
                S: Serializer,
            {
                Err(S::Error::custom("intentional serialization failure"))
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("data.jsonl");
        fs::write(&path, "old-content\n").unwrap();
        let error = write_jsonl_atomic(&path, &[FailingRecord]).unwrap_err();
        assert!(
            error.contains("intentional serialization failure"),
            "{error}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "old-content\n");
        let leftovers: Vec<_> = fs::read_dir(temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(leftovers.len(), 1, "{leftovers:?}");

        write_jsonl_atomic(&path, &[serde_json::json!({"ok": true})]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"ok\":true}\n");
        let leftovers: Vec<_> = fs::read_dir(temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(leftovers.len(), 1, "{leftovers:?}");
    }

    #[test]
    fn path_helpers_normalize_and_relativize() {
        let cwd = std::env::current_dir().unwrap();
        let base = absolute_path(&cwd.join("out").join("proj")).unwrap();
        let target = absolute_path(&cwd.join("out").join("Cargo.toml")).unwrap();
        assert_eq!(
            relative_path(&base, &target),
            PathBuf::from("..").join("Cargo.toml")
        );
        assert_eq!(relative_path(&target, &target), PathBuf::from("."));
        let resolved = resolve_project_path(&base, "../Cargo.toml");
        assert_eq!(resolved, target);
    }

    fn use_item(id: u32, target: Option<u32>, is_glob: bool) -> Item {
        Item {
            id: Id(id),
            crate_id: 0,
            name: Some("reexport".to_string()),
            span: None,
            visibility: Visibility::Public,
            docs: None,
            links: HashMap::new(),
            attrs: Vec::new(),
            deprecation: None,
            stability: None,
            const_stability: None,
            inner: ItemEnum::Use(Use {
                source: "extern_crate".to_string(),
                name: "reexport".to_string(),
                id: target.map(Id),
                is_glob,
            }),
        }
    }

    #[test]
    fn reexport_crates_scans_external_use_paths_and_filters_locals_and_sysroot() {
        let mut index = HashMap::new();
        index.insert(Id(1), use_item(1, Some(101), false)); // local crate use
        index.insert(Id(2), use_item(2, Some(102), false)); // alpha
        index.insert(Id(3), use_item(3, Some(103), true)); // beta via glob
        index.insert(Id(4), use_item(4, Some(104), false)); // std (sysroot)
        index.insert(Id(5), use_item(5, None, false)); // primitive rename, no id
        index.insert(Id(6), use_item(6, Some(106), false)); // missing path summary
        index.insert(Id(7), use_item(7, Some(102), false)); // duplicate alpha

        let mut paths = HashMap::new();
        paths.insert(
            Id(101),
            ItemSummary {
                crate_id: 0,
                path: vec!["demo".to_string(), "local".to_string()],
                kind: ItemKind::Use,
            },
        );
        for (id, crate_id, path) in [(102, 4, "alpha"), (103, 5, "beta"), (104, 6, "std")] {
            paths.insert(
                Id(id),
                ItemSummary {
                    crate_id,
                    path: vec![path.to_string()],
                    kind: ItemKind::Module,
                },
            );
        }
        let external_crates = HashMap::from([
            (
                4,
                ExternalCrate {
                    name: "alpha".to_string(),
                    html_root_url: None,
                    path: PathBuf::from("libalpha.rmeta"),
                },
            ),
            (
                5,
                ExternalCrate {
                    name: "beta".to_string(),
                    html_root_url: None,
                    path: PathBuf::from("libbeta.rmeta"),
                },
            ),
            (
                6,
                ExternalCrate {
                    name: "std".to_string(),
                    html_root_url: None,
                    path: PathBuf::from("libstd.rmeta"),
                },
            ),
        ]);
        let krate = RustdocCrate {
            root: Id(0),
            crate_version: Some("0.1.0".to_string()),
            includes_private: false,
            index,
            paths,
            external_crates,
            target: Target {
                triple: "x86_64-unknown-linux-gnu".to_string(),
                target_features: Vec::new(),
            },
            format_version: 1,
        };
        assert_eq!(
            reexport_crates(&krate),
            vec!["alpha".to_string(), "beta".to_string()]
        );
    }

    #[test]
    fn manual_scan_counts_conflicts_and_keeps_first_record() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("manual.jsonl");
        let first = manual("item-a", "source a", "译文甲");
        let other = manual("item-b", "source b", "译文乙");
        let mut conflicting = first.clone();
        conflicting.translation = "另一译文".to_string();
        let lines = [
            serde_json::to_string(&first).unwrap(),
            serde_json::to_string(&first).unwrap(),
            serde_json::to_string(&conflicting).unwrap(),
            serde_json::to_string(&other).unwrap(),
        ];
        fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();

        let scan = scan_manual(&path).unwrap();
        assert_eq!(scan.records.len(), 2);
        assert_eq!(scan.records[0], first);
        assert_eq!(scan.records[1], other);
        assert_eq!(scan.conflicts, 1);
        let error = read_manual(&path).unwrap_err();
        assert!(error.contains("manual conflict"), "{error}");

        // Structural errors remain errors for scan_manual.
        fs::write(&path, "{\"item_id\":\"incomplete\"}\n").unwrap();
        assert!(scan_manual(&path).is_err());
        let mut bad_hash = manual("item-a", "source a", "译文甲");
        bad_hash.source_hash = source_hash("other source");
        fs::write(
            &path,
            format!("{}\n", serde_json::to_string(&bad_hash).unwrap()),
        )
        .unwrap();
        let error = scan_manual(&path).unwrap_err();
        assert!(error.contains("source_hash mismatch"), "{error}");
    }

    #[test]
    fn status_counts_classify_manual_auto_pending_and_source_fallback() {
        let units = vec![
            unit("item-1", "demo::one", "one"),
            unit("item-2", "demo::two", "two"),
            unit("item-3", "demo::three", "three"),
            unit("item-4", "demo::four", "four"),
        ];
        let manual_records = vec![
            manual("item-1", "one", "人工一"),
            manual("item-2", "old two", "旧人工二"),
            manual("gone", "gone source", "旧人工"),
        ];
        let auto_records = vec![
            auto_ok("item-1", "old one", "旧自动一"),
            auto_ok("item-2", "two", "自动二"),
            auto_error("item-3", "three"),
            auto_ok("item-4", "four", "自动四"),
        ];
        let counts = compute_status_counts(&units, &auto_records, &manual_records, 2);
        assert_eq!(
            counts,
            StatusCounts {
                units: 4,
                auto_ok: 2,
                auto_error: 1,
                manual_active: 1,
                manual_stale: 1,
                manual_obsolete: 1,
                manual_conflict: 2,
                pending: 1,
            }
        );

        // When the source reverts to the stale manual record's hash, it becomes
        // active again without touching the shared manual file.
        let mut reverted = units;
        reverted[1].source = "old two".to_string();
        reverted[1].source_hash = source_hash("old two");
        let counts = compute_status_counts(&reverted, &auto_records, &manual_records, 0);
        assert_eq!(counts.manual_active, 2);
        assert_eq!(counts.manual_stale, 0);
        assert_eq!(counts.manual_obsolete, 1);
        assert_eq!(counts.pending, 1);
    }

    #[test]
    fn project_status_filters_inactive_and_reports_fingerprints_and_conflicts() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let mut manifest = manifest_with_entries();
        {
            let dep = manifest.crates.get_mut("dep@0.2.0").unwrap();
            dep.active = false;
            dep.doc_fingerprint.clear();
        }
        write_manifest(&project, &manifest).unwrap();

        let root_entry = manifest.crates["demo@0.1.0"].clone();
        let root_unit = unit("item-a", "demo::a", "source a");
        write_project_units(&units_path(&project, &root_entry).unwrap(), &[root_unit]).unwrap();
        write_auto(
            &auto_path(&project, &root_entry).unwrap(),
            &[auto_ok("item-a", "source a", "自动译文")],
        )
        .unwrap();

        let active_manual = manual("item-a", "source a", "人工译文");
        let mut conflicting = active_manual.clone();
        conflicting.translation = "另一人工译文".to_string();
        let manual_file = manual_path(&project, "demo").unwrap();
        fs::create_dir_all(manual_file.parent().unwrap()).unwrap();
        fs::write(
            &manual_file,
            format!(
                "{}\n{}\n",
                serde_json::to_string(&active_manual).unwrap(),
                serde_json::to_string(&conflicting).unwrap()
            ),
        )
        .unwrap();

        let status = project_status(&project, false).unwrap();
        assert_eq!(status.crates.len(), 1);
        let root = &status.crates[0];
        assert_eq!(root.crate_key, "demo@0.1.0");
        assert_eq!(root.counts.units, 1);
        assert_eq!(root.counts.auto_ok, 1);
        assert_eq!(root.counts.manual_active, 1);
        assert_eq!(root.counts.manual_conflict, 1);
        assert_eq!(root.counts.pending, 0);
        assert_eq!(root.fingerprint_status, "ok");
        assert_eq!(status.warnings.len(), 1);
        assert!(
            status.warnings[0].contains("conflicting"),
            "{:?}",
            status.warnings
        );

        let status = project_status(&project, true).unwrap();
        assert_eq!(status.crates.len(), 2);
        assert_eq!(status.crates[0].crate_key, "demo@0.1.0");
        assert!(status.crates[0].active);
        assert_eq!(status.crates[1].crate_key, "dep@0.2.0");
        assert!(!status.crates[1].active);
        assert_eq!(status.crates[1].fingerprint_status, "missing-fingerprint");

        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["root_crate_key"], "demo@0.1.0");
        assert_eq!(json["crates"][0]["manual_active"], 1);
        assert_eq!(json["crates"][0]["manual_conflict"], 1);
        assert_eq!(json["crates"][0]["fingerprint_status"], "ok");
        assert_eq!(json["crates"][1]["active"], false);
        assert_eq!(
            json["crates"][1]["fingerprint_status"],
            "missing-fingerprint"
        );
    }
}
