//! Archive repository support: catalog, shared crate store, site builds.

pub mod catalog;
mod html_fix;
pub mod site;
pub mod source;

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde::Serialize;

use crate::project::deps::resolve_host_triple;
use crate::project::map::{ProjectMapOptions, ProjectMapReport, map_project};
use crate::project::sync::{SyncReport, sync_archive_project_with_config};
use crate::project::translate::{
    ProjectTranslateOptions, ProjectTranslateReport, TranslateCrateSummary, TranslateProgress,
    translate_project_with,
};
use crate::project::{
    Manifest, ProjectStatus, TargetConfig, absolute_path, crate_dir_in, path_to_stored,
    project_status, read_manifest, relative_path, select_active_crates,
};
use crate::translate::Translator;

use self::catalog::{
    Catalog, CatalogRoot, empty_catalog, parse_crate_spec, read_catalog, read_docs_rs_metadata,
    resolve_root_features, validate_catalog, write_catalog, write_text_atomic,
};
use self::source::{SourceConfig, prepare_workspace, vendor_closure_for};

const ARCHIVE_STORE_ROOT: &str = "../../";

/// Additional options accepted by `archive add`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddRootOptions {
    pub features: Option<Vec<String>>,
    pub all_features: Option<bool>,
    pub no_default_features: Option<bool>,
    pub deps: Option<String>,
    pub deps_explicit: Vec<String>,
    pub publish: Option<bool>,
}

/// Result of syncing one archive root project.
#[derive(Debug, Clone)]
pub struct ArchiveRootSyncReport {
    pub root: String,
    pub crate_name: String,
    pub version: String,
    pub feature_source: String,
    pub features: Vec<String>,
    pub all_features: bool,
    pub no_default_features: bool,
    pub rustdoc_args: Vec<String>,
    pub resolved_features: Vec<String>,
    pub lock_path: PathBuf,
    pub lock_updated: bool,
    pub sync: SyncReport,
}

#[derive(Debug, Clone, Default)]
pub struct ArchiveSyncOptions {
    pub crate_specs: Vec<String>,
    pub force: bool,
}

#[derive(Debug, Clone)]
pub struct ArchiveSyncReport {
    pub roots: Vec<ArchiveRootSyncReport>,
}

#[derive(Debug, Clone)]
pub struct ArchiveUpdateOptions {
    pub crate_specs: Vec<String>,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveUpdateRoot {
    pub root: String,
    pub crate_name: String,
    pub from_version: Option<String>,
    pub to_version: String,
    pub action: String,
    pub updated: bool,
}

#[derive(Debug, Clone)]
pub struct ArchiveUpdateReport {
    pub dry_run: bool,
    pub roots: Vec<ArchiveUpdateRoot>,
    pub synced: Vec<ArchiveRootSyncReport>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArchiveRootStatus {
    pub root: String,
    pub project_dir: String,
    pub initialized: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<ProjectStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArchiveStatusReport {
    pub archive_dir: String,
    pub roots: Vec<ArchiveRootStatus>,
}

#[derive(Debug, Clone, Default)]
pub struct ArchiveTranslateOptions {
    /// Optional catalog root filters; empty selects every catalog root.
    pub roots: Vec<String>,
    pub crate_specs: Vec<String>,
    pub force: bool,
    pub limit: Option<usize>,
    pub max_chars: usize,
}

/// Return the project directory for a catalog root name.
pub fn project_dir_for_root(archive_dir: &Path, root: &str) -> Result<PathBuf, String> {
    let name = root.trim();
    if name.is_empty()
        || name != root
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
    {
        return Err(format!(
            "invalid catalog root name {root:?}: expected ASCII letters, digits, '-' or '_'"
        ));
    }
    Ok(absolute_path(archive_dir)?.join("projects").join(name))
}

fn read_existing_catalog(archive_dir: &Path) -> Result<Option<Catalog>, String> {
    let path = catalog::catalog_path(archive_dir);
    if !path.is_file() {
        return Ok(None);
    }
    read_catalog(archive_dir).map(Some)
}

fn select_catalog_roots(
    catalog: &Catalog,
    specs: &[String],
) -> Result<Vec<(CatalogRoot, Option<String>)>, String> {
    if specs.is_empty() {
        return Ok(catalog
            .roots
            .iter()
            .cloned()
            .map(|root| (root, None))
            .collect());
    }
    let mut selected: Vec<(CatalogRoot, Option<String>)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw_spec in specs {
        let (name, version) = parse_crate_spec(raw_spec)?;
        let root = catalog
            .roots
            .iter()
            .find(|root| root.name == name)
            .cloned()
            .ok_or_else(|| {
                format!(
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
                )
            })?;
        if seen.insert(name) {
            selected.push((root, version));
        }
    }
    Ok(selected)
}

struct FileBackup {
    path: PathBuf,
    bytes: Option<Vec<u8>>,
}

impl FileBackup {
    fn capture(path: &Path) -> Result<Self, String> {
        let bytes = if path.is_file() {
            Some(fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?)
        } else {
            None
        };
        Ok(Self {
            path: path.to_path_buf(),
            bytes,
        })
    }

    fn restore(&self) -> Result<(), String> {
        match &self.bytes {
            Some(bytes) => write_bytes_atomic(&self.path, bytes),
            None => match fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(format!("{}: {error}", self.path.display())),
            },
        }
    }
}

fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let temp = parent.join(format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0)
    ));
    fs::write(&temp, bytes).map_err(|error| format!("{}: {error}", temp.display()))?;
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        // Windows cannot atomically replace existing files with rename.
        if path.exists() {
            let backup = parent.join(format!(
                ".{file_name}.bak-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|value| value.as_nanos())
                    .unwrap_or(0)
            ));
            if fs::rename(path, &backup).is_ok() {
                match fs::rename(&temp, path) {
                    Ok(()) => {
                        let _ = fs::remove_file(&backup);
                        return Ok(());
                    }
                    Err(second) => {
                        let _ = fs::rename(&backup, path);
                        let _ = fs::remove_file(&temp);
                        return Err(format!("{}: {second}", path.display()));
                    }
                }
            }
        }
        return Err(format!("{}: {error}", path.display()));
    }
    Ok(())
}

fn root_entry_info(manifest: &Manifest) -> Result<(String, String), String> {
    let entry = manifest
        .crates
        .get(&manifest.root_crate_key)
        .ok_or_else(|| "manifest root crate entry is missing".to_string())?;
    Ok((entry.crate_name.clone(), entry.version.clone()))
}

fn manifest_root_version(archive_dir: &Path, root: &str) -> Result<Option<String>, String> {
    let project_dir = project_dir_for_root(archive_dir, root)?;
    if !crate::project::manifest_path(&project_dir).is_file() {
        return Ok(None);
    }
    let manifest = read_manifest(&project_dir)?;
    Ok(Some(root_entry_info(&manifest)?.1))
}

fn sync_root_at(
    archive_dir: &Path,
    root: &CatalogRoot,
    version: &str,
    force: bool,
    config: &SourceConfig,
) -> Result<ArchiveRootSyncReport, String> {
    let archive_dir = absolute_path(archive_dir)?;
    let project_dir = project_dir_for_root(&archive_dir, &root.name)?;
    let manifest_file = crate::project::manifest_path(&project_dir);
    let lock_path = project_dir.join("Cargo.lock");
    let existing_manifest = if manifest_file.is_file() {
        Some(read_manifest(&project_dir)?)
    } else {
        None
    };
    let existing_lock_text = fs::read_to_string(&lock_path).ok();
    let project_existed = project_dir.exists();
    let manifest_backup = FileBackup::capture(&manifest_file)?;
    let lock_backup = FileBackup::capture(&lock_path)?;

    let result = (|| -> Result<ArchiveRootSyncReport, String> {
        fs::create_dir_all(&project_dir)
            .map_err(|error| format!("{}: {error}", project_dir.display()))?;

        // Inspect the root crate metadata first so the synthetic wrapper
        // workspace can encode the effective default-feature policy.
        let closure = vendor_closure_for(
            &archive_dir,
            &root.name,
            version,
            existing_lock_text.as_deref(),
            config,
        )?;
        let root_crate = closure
            .iter()
            .find(|item| item.name == root.name && item.version == version)
            .ok_or_else(|| {
                format!(
                    "internal error: vendored closure is missing root crate {}@{version}",
                    root.name
                )
            })?;
        let docs_rs = read_docs_rs_metadata(&root_crate.crate_dir)?;
        let policy = resolve_root_features(root, &docs_rs);
        let target_triple = match existing_manifest
            .as_ref()
            .and_then(|manifest| manifest.target.target_triple.clone())
        {
            Some(triple) => triple,
            None => resolve_host_triple(None)?,
        };
        let prepared = prepare_workspace(
            &archive_dir,
            &root.name,
            version,
            lock_path.is_file().then_some(lock_path.as_path()),
            &target_triple,
            &policy.features,
            policy.all_features,
            !policy.no_default_features,
            config,
        )?;
        let manifest_rel = path_to_stored(&relative_path(&project_dir, &prepared.manifest_path));
        let target = TargetConfig {
            manifest_path: manifest_rel,
            package: prepared.root_package_name.clone(),
            features: policy.features.clone(),
            all_features: policy.all_features,
            no_default_features: policy.no_default_features,
            target_triple: existing_manifest
                .as_ref()
                .and_then(|manifest| manifest.target.target_triple.clone()),
            toolchain: existing_manifest
                .as_ref()
                .and_then(|manifest| manifest.target.toolchain.clone()),
            rustdoc: existing_manifest
                .as_ref()
                .and_then(|manifest| manifest.target.rustdoc.clone()),
            target_dir: "../../target".to_string(),
            deps: root.deps_config()?,
        };
        let report = sync_archive_project_with_config(
            &project_dir,
            target,
            ARCHIVE_STORE_ROOT.to_string(),
            force,
            &prepared.cargo_config,
        )?;
        let workspace_lock = prepared.workspace_lock_path();
        let lock_text = fs::read_to_string(&workspace_lock)
            .map_err(|error| format!("{}: {error}", workspace_lock.display()))?;
        if lock_text.trim().is_empty() {
            return Err(format!(
                "{} is empty after sync; refusing to persist an unusable Cargo.lock",
                workspace_lock.display()
            ));
        }
        write_text_atomic(&lock_path, &lock_text)?;

        let root_entry = report
            .manifest
            .crates
            .get(&report.manifest.root_crate_key)
            .ok_or_else(|| "synced manifest is missing the root crate entry".to_string())?;
        Ok(ArchiveRootSyncReport {
            root: root.name.clone(),
            crate_name: root_entry.crate_name.clone(),
            version: root_entry.version.clone(),
            feature_source: policy.source.clone(),
            features: policy.features.clone(),
            all_features: policy.all_features,
            no_default_features: policy.no_default_features,
            rustdoc_args: policy.rustdoc_args.clone(),
            resolved_features: root_entry.resolved_features.clone(),
            lock_path: lock_path.clone(),
            lock_updated: true,
            sync: report,
        })
    })();

    match result {
        Ok(report) => Ok(report),
        Err(error) => {
            let _ = manifest_backup.restore();
            let _ = lock_backup.restore();
            if !project_existed {
                let _ = fs::remove_dir_all(&project_dir);
                let _ = fs::remove_dir(archive_dir.join("projects"));
            }
            Err(error)
        }
    }
}

/// Add a root crate to the catalog and synchronize its project.
pub fn add_root(
    archive_dir: &Path,
    crate_spec: &str,
    options: &AddRootOptions,
) -> Result<ArchiveRootSyncReport, String> {
    let config = SourceConfig::from_env();
    add_root_with_config(archive_dir, crate_spec, options, &config)
}

/// [`add_root`] with explicit source acquisition configuration.
pub fn add_root_with_config(
    archive_dir: &Path,
    crate_spec: &str,
    options: &AddRootOptions,
    source_config: &SourceConfig,
) -> Result<ArchiveRootSyncReport, String> {
    let archive_dir = absolute_path(archive_dir)?;
    let (name, version_spec) = parse_crate_spec(crate_spec)?;
    let previous_catalog = read_existing_catalog(&archive_dir)?;
    let mut catalog = previous_catalog.clone().unwrap_or_else(empty_catalog);
    if catalog.roots.iter().any(|root| root.name == name) {
        return Err(format!(
            "catalog root {name:?} already exists; use `archive sync` or `archive update` instead"
        ));
    }
    let mut root = CatalogRoot::new(&name);
    if let Some(features) = &options.features {
        root.features = Some(catalog::normalize_features(features));
    }
    if options.all_features.is_some() {
        root.all_features = options.all_features;
    }
    if options.no_default_features.is_some() {
        root.no_default_features = options.no_default_features;
    }
    if let Some(deps) = &options.deps {
        root.deps = deps.trim().to_ascii_lowercase();
    }
    if !options.deps_explicit.is_empty() {
        root.deps_explicit = options
            .deps_explicit
            .iter()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .collect();
    }
    if let Some(publish) = options.publish {
        root.publish = publish;
    }
    if let Some(version) = version_spec {
        root.version_policy = version;
    }
    root.deps_config()?;
    root.pinned_version()?;
    catalog.roots.push(root.clone());
    validate_catalog(&catalog)?;

    let target_version = match root.pinned_version()? {
        Some(version) => version,
        None => source::latest_version(&archive_dir, &name, source_config)?,
    };
    let project_dir = project_dir_for_root(&archive_dir, &name)?;
    let project_existed = project_dir.exists();
    let report = sync_root_at(&archive_dir, &root, &target_version, false, source_config)?;
    if let Err(error) = write_catalog(&archive_dir, &catalog) {
        if !project_existed {
            let _ = fs::remove_dir_all(&project_dir);
            let _ = fs::remove_dir(archive_dir.join("projects"));
        }
        return Err(error);
    }
    Ok(report)
}

/// Update latest-version roots whose resolved version differs from the
/// currently synchronized manifest version.
pub fn update_archive(
    archive_dir: &Path,
    options: &ArchiveUpdateOptions,
) -> Result<ArchiveUpdateReport, String> {
    let config = SourceConfig::from_env();
    update_archive_with_config(archive_dir, options, &config)
}

/// [`update_archive`] with explicit source acquisition configuration.
pub fn update_archive_with_config(
    archive_dir: &Path,
    options: &ArchiveUpdateOptions,
    source_config: &SourceConfig,
) -> Result<ArchiveUpdateReport, String> {
    let archive_dir = absolute_path(archive_dir)?;
    let mut catalog = read_catalog(&archive_dir)?;
    let selected = select_catalog_roots(&catalog, &options.crate_specs)?;
    let mut roots = Vec::new();
    let mut synced = Vec::new();
    let mut catalog_changed = false;
    for (root, requested_version) in selected {
        let current_manifest = {
            let project_dir = project_dir_for_root(&archive_dir, &root.name)?;
            if crate::project::manifest_path(&project_dir).is_file() {
                Some(read_manifest(&project_dir)?)
            } else {
                None
            }
        };
        let current = match &current_manifest {
            Some(manifest) => Some(root_entry_info(manifest)?),
            None => None,
        };
        let from_version = current.as_ref().map(|(_, version)| version.clone());
        let crate_name = current
            .as_ref()
            .map(|(name, _)| name.clone())
            .unwrap_or_else(|| root.name.replace('-', "_"));
        let pinned = root.pinned_version()?;
        let desired = match &requested_version {
            Some(version) => version.clone(),
            None => match &pinned {
                Some(version) => version.clone(),
                None => source::latest_version(&archive_dir, &root.name, source_config)?,
            },
        };
        let pinned_change = requested_version
            .as_ref()
            .is_some_and(|version| pinned.as_deref() != Some(version.as_str()))
            && pinned.is_some();
        if from_version.as_deref() == Some(desired.as_str()) {
            roots.push(ArchiveUpdateRoot {
                root: root.name.clone(),
                crate_name,
                from_version,
                to_version: desired,
                action: "unchanged".to_string(),
                updated: false,
            });
            continue;
        }
        if options.dry_run {
            roots.push(ArchiveUpdateRoot {
                root: root.name.clone(),
                crate_name,
                from_version: from_version.clone(),
                to_version: desired,
                action: if from_version.is_none() {
                    "initialize".to_string()
                } else {
                    "update".to_string()
                },
                updated: false,
            });
            continue;
        }
        let report = sync_root_at(&archive_dir, &root, &desired, false, source_config)?;
        if pinned_change
            && let Some(catalog_root) = catalog
                .roots
                .iter_mut()
                .find(|catalog_root| catalog_root.name == root.name)
        {
            catalog_root.version_policy = desired.clone();
            catalog_changed = true;
        }
        let new_version = report.version.clone();
        let action = if from_version.is_none() {
            "initialized".to_string()
        } else {
            "updated".to_string()
        };
        synced.push(report);
        roots.push(ArchiveUpdateRoot {
            root: root.name.clone(),
            crate_name,
            from_version,
            to_version: new_version,
            action,
            updated: true,
        });
    }
    if catalog_changed {
        write_catalog(&archive_dir, &catalog)?;
    }
    Ok(ArchiveUpdateReport {
        dry_run: options.dry_run,
        roots,
        synced,
    })
}

/// Synchronize catalog roots, optionally filtered by root spec.
pub fn sync_archive(
    archive_dir: &Path,
    options: &ArchiveSyncOptions,
) -> Result<ArchiveSyncReport, String> {
    let config = SourceConfig::from_env();
    sync_archive_with_config(archive_dir, options, &config)
}

/// [`sync_archive`] with explicit source acquisition configuration.
pub fn sync_archive_with_config(
    archive_dir: &Path,
    options: &ArchiveSyncOptions,
    source_config: &SourceConfig,
) -> Result<ArchiveSyncReport, String> {
    let archive_dir = absolute_path(archive_dir)?;
    let catalog = read_catalog(&archive_dir)?;
    let selected = select_catalog_roots(&catalog, &options.crate_specs)?;
    let mut reports = Vec::new();
    for (root, requested_version) in selected {
        let version = match requested_version {
            Some(version) => version,
            None => match root.pinned_version()? {
                Some(version) => version,
                None => match manifest_root_version(&archive_dir, &root.name)? {
                    Some(version) => version,
                    None => source::latest_version(&archive_dir, &root.name, source_config)?,
                },
            },
        };
        reports.push(sync_root_at(
            &archive_dir,
            &root,
            &version,
            options.force,
            source_config,
        )?);
    }
    Ok(ArchiveSyncReport { roots: reports })
}

/// Collect status snapshots for every catalog root.
pub fn archive_status(archive_dir: &Path, all_crates: bool) -> Result<ArchiveStatusReport, String> {
    let archive_dir = absolute_path(archive_dir)?;
    let catalog = read_catalog(&archive_dir)?;
    let mut roots = Vec::new();
    for root in &catalog.roots {
        let project_dir = project_dir_for_root(&archive_dir, &root.name)?;
        let initialized = crate::project::manifest_path(&project_dir).is_file();
        if !initialized {
            roots.push(ArchiveRootStatus {
                root: root.name.clone(),
                project_dir: path_to_stored(&project_dir),
                initialized: false,
                status: None,
                error: None,
            });
            continue;
        }
        match project_status(&project_dir, all_crates) {
            Ok(status) => roots.push(ArchiveRootStatus {
                root: root.name.clone(),
                project_dir: path_to_stored(&project_dir),
                initialized: true,
                status: Some(status),
                error: None,
            }),
            Err(error) => roots.push(ArchiveRootStatus {
                root: root.name.clone(),
                project_dir: path_to_stored(&project_dir),
                initialized: true,
                status: None,
                error: Some(error),
            }),
        }
    }
    Ok(ArchiveStatusReport {
        archive_dir: path_to_stored(&archive_dir),
        roots,
    })
}

/// Build a root project's translation map.
pub fn map_archive_root(
    archive_dir: &Path,
    root: &str,
    out: Option<&Path>,
    strict: bool,
) -> Result<ProjectMapReport, String> {
    let archive_dir = absolute_path(archive_dir)?;
    let project_dir = project_dir_for_root(&archive_dir, root)?;
    if !crate::project::manifest_path(&project_dir).is_file() {
        return Err(format!(
            "archive root {root:?} has not been synchronized: {} is missing",
            crate::project::manifest_path(&project_dir).display()
        ));
    }
    let out = out.map(absolute_path).transpose()?;
    map_project(&project_dir, &ProjectMapOptions { out, strict })
}

fn select_roots_by_name(catalog: &Catalog, roots: &[String]) -> Result<Vec<CatalogRoot>, String> {
    if roots.is_empty() {
        return Ok(catalog.roots.clone());
    }
    let mut selected = Vec::new();
    let mut seen = HashSet::new();
    for name in roots {
        let trimmed = name.trim();
        let root = catalog
            .roots
            .iter()
            .find(|root| root.name == trimmed)
            .cloned()
            .ok_or_else(|| {
                format!(
                    "unknown catalog root {trimmed:?}; available roots: {}",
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
                )
            })?;
        if seen.insert(root.name.clone()) {
            selected.push(root);
        }
    }
    Ok(selected)
}

/// Translate active crate units across archive roots, deduplicating shared
/// store directories so a crate/version/variant is only processed once.
pub fn translate_archive_with(
    archive_dir: &Path,
    options: &ArchiveTranslateOptions,
    backend: &str,
    translator: &dyn Translator,
    interrupted: &AtomicBool,
    on_progress: &mut dyn FnMut(&TranslateProgress),
) -> Result<ProjectTranslateReport, String> {
    if backend.trim().is_empty() {
        return Err("translation backend name must not be empty".to_string());
    }
    let archive_dir = absolute_path(archive_dir)?;
    let catalog = read_catalog(&archive_dir)?;
    let selected_roots = select_roots_by_name(&catalog, &options.roots)?;
    let mut processed_dirs: BTreeSet<String> = BTreeSet::new();
    let mut crates: Vec<TranslateCrateSummary> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut model_calls = 0usize;
    let mut translated = 0usize;
    let mut failed = 0usize;
    let mut reused_existing = 0usize;
    let mut reused_source = 0usize;
    let mut skipped_manual = 0usize;
    let mut deferred_limit = 0usize;
    let mut written = 0usize;
    let mut was_interrupted = false;
    let mut any_match = options.crate_specs.is_empty();
    let mut unmatched_errors: Vec<String> = Vec::new();

    for root in selected_roots {
        if interrupted.load(std::sync::atomic::Ordering::SeqCst) {
            was_interrupted = true;
            break;
        }
        let project_dir = project_dir_for_root(&archive_dir, &root.name)?;
        if !crate::project::manifest_path(&project_dir).is_file() {
            return Err(format!(
                "archive root {:?} has not been synchronized: {} is missing",
                root.name,
                crate::project::manifest_path(&project_dir).display()
            ));
        }
        let manifest = read_manifest(&project_dir)?;
        let requested_keys: Vec<String> = if options.crate_specs.is_empty() {
            select_active_crates(&manifest, &[])?
        } else {
            let mut keys: BTreeSet<String> = BTreeSet::new();
            for spec in &options.crate_specs {
                match select_active_crates(&manifest, std::slice::from_ref(spec)) {
                    Ok(selected) => {
                        any_match = true;
                        keys.extend(selected);
                    }
                    Err(error) => {
                        if spec.trim() == root.name {
                            // Catalog roots use package names while crate keys
                            // use library crate names; accept the root name.
                            if let Some(entry) = manifest.crates.get(&manifest.root_crate_key)
                                && entry.active
                            {
                                any_match = true;
                                keys.insert(manifest.root_crate_key.clone());
                                continue;
                            }
                        }
                        unmatched_errors.push(error);
                    }
                }
            }
            // Preserve root-first ordering.
            let root_key = manifest.root_crate_key.clone();
            let mut ordered: Vec<String> = keys.into_iter().collect();
            ordered.sort_by(|left, right| {
                (left != &root_key)
                    .cmp(&(right != &root_key))
                    .then_with(|| left.cmp(right))
            });
            ordered
        };

        let mut root_keys = Vec::new();
        let mut root_dirs = Vec::new();
        for key in requested_keys {
            let entry = manifest
                .crates
                .get(&key)
                .ok_or_else(|| format!("internal error: crate {key} is missing from manifest"))?;
            let dir = crate_dir_in(&project_dir, &manifest, entry)?;
            let dir_key = path_to_stored(&absolute_path(&dir)?).to_ascii_lowercase();
            if processed_dirs.contains(&dir_key) {
                continue;
            }
            root_keys.push(key);
            root_dirs.push(dir_key);
        }
        if root_keys.is_empty() {
            continue;
        }
        let remaining_limit = options.limit.map(|limit| limit.saturating_sub(model_calls));
        let report = translate_project_with(
            &project_dir,
            &ProjectTranslateOptions {
                crate_specs: root_keys.clone(),
                force: options.force,
                limit: remaining_limit,
                max_chars: options.max_chars,
            },
            backend,
            translator,
            interrupted,
            on_progress,
        )?;
        for dir in root_dirs {
            processed_dirs.insert(dir);
        }
        crates.extend(report.crates);
        warnings.extend(report.warnings);
        model_calls += report.model_calls;
        translated += report.translated;
        failed += report.failed;
        reused_existing += report.reused_existing;
        reused_source += report.reused_source;
        skipped_manual += report.skipped_manual;
        deferred_limit += report.deferred_limit;
        written += report.written;
        if report.interrupted {
            was_interrupted = true;
            break;
        }
    }

    if !options.crate_specs.is_empty() && !any_match {
        return Err(unmatched_errors
            .into_iter()
            .next()
            .unwrap_or_else(|| "no active crate matched --crate selectors".to_string()));
    }

    Ok(ProjectTranslateReport {
        crates,
        warnings,
        model_calls,
        translated,
        failed,
        reused_existing,
        reused_source,
        skipped_manual,
        deferred_limit,
        written,
        interrupted: was_interrupted,
    })
}
