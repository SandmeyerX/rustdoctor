use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use crate::project::deps::{
    DocFingerprintInput, FeatureMode, MetadataGraph, MetadataRequest, PackageInfo,
    RustdocGenerateRequest, Selection, assign_crate_keys, compute_doc_fingerprint,
    discover_auto_selection, find_root_package, generate_rustdoc_json, load_metadata,
    resolve_host_triple, rustdoc_info, select_packages,
};
use crate::project::{
    self, AutoRecord, AutoStatus, CrateEntry, CrateRole, DepMode, DepsConfig,
    MANIFEST_FORMAT_VERSION, Manifest, ProjectUnit, SelectedBy, TargetConfig, absolute_path,
    auto_path_in, compute_status_counts, crate_dir_for_store, default_archive_crate_dir,
    default_crate_dir, format_manual_conflict, manifest_path, manual_path_for_store,
    path_to_stored, read_auto, read_manifest, read_project_units, relative_path,
    resolve_project_path, scan_manual, validate_dir_name, validate_manifest,
    validate_target_config, write_auto, write_manifest, write_project_units,
};

#[derive(Debug, Clone, Default)]
pub struct TargetOverrides {
    pub manifest_path: Option<PathBuf>,
    pub package: Option<String>,
    pub features: Option<Vec<String>>,
    pub all_features: Option<bool>,
    pub no_default_features: Option<bool>,
    pub deps: Option<DepsConfig>,
    pub target_triple: Option<String>,
    pub toolchain: Option<String>,
    pub rustdoc: Option<String>,
    pub target_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrateSummary {
    pub crate_key: String,
    pub crate_name: String,
    pub version: String,
    pub dir: String,
    pub selected_by: SelectedBy,
    pub units: usize,
    pub generated: bool,
    pub added: usize,
    pub removed: usize,
    pub changed: usize,
    pub unchanged: usize,
    pub auto_ok: usize,
    pub auto_error: usize,
    pub manual_active: usize,
    pub manual_stale: usize,
    pub manual_obsolete: usize,
    pub manual_conflict: usize,
    pub pending: usize,
}

#[derive(Debug, Clone)]
pub struct SyncReport {
    pub manifest: Manifest,
    pub crates: Vec<CrateSummary>,
    pub warnings: Vec<String>,
}

pub fn init_project(project_dir: &Path, overrides: &TargetOverrides) -> Result<SyncReport, String> {
    let project_dir = absolute_path(project_dir)?;
    let project_manifest = manifest_path(&project_dir);
    if project_manifest.exists() {
        return Err(format!(
            "{} already contains manifest.json; use `project sync --project {}` instead",
            project_dir.display(),
            project_dir.display()
        ));
    }
    if project_dir.exists() && !project_dir.is_dir() {
        return Err(format!(
            "project path {} exists and is not a directory",
            project_dir.display()
        ));
    }

    let manifest_override = overrides
        .manifest_path
        .clone()
        .ok_or_else(|| "project init requires --manifest-path <Cargo.toml>".to_string())?;
    let mut target = TargetConfig {
        manifest_path: String::new(),
        package: String::new(),
        features: Vec::new(),
        all_features: false,
        no_default_features: false,
        target_triple: None,
        toolchain: None,
        rustdoc: None,
        target_dir: "target".to_string(),
        deps: DepsConfig::default(),
    };
    let mut init_overrides = overrides.clone();
    init_overrides.manifest_path = Some(manifest_override);
    apply_overrides(&mut target, &project_dir, &init_overrides)?;
    if target.manifest_path.is_empty() {
        return Err("project init requires --manifest-path <Cargo.toml>".to_string());
    }
    if target.package.is_empty() {
        return Err("project init requires --package <package-spec>".to_string());
    }
    validate_target_config(&target)?;
    run_sync(&project_dir, target, None, None, false, &[])
}

pub fn sync_project(
    project_dir: &Path,
    overrides: &TargetOverrides,
    force: bool,
) -> Result<SyncReport, String> {
    let project_dir = absolute_path(project_dir)?;
    let existing = read_manifest(&project_dir)?;
    let mut target = existing.target.clone();
    apply_overrides(&mut target, &project_dir, overrides)?;
    validate_target_config(&target)?;
    let store_root = existing.store_root.clone();
    run_sync(
        &project_dir,
        target,
        Some(&existing),
        store_root,
        force,
        &[],
    )
}

/// Archive variant of [`sync_archive_project`] that forwards extra cargo
/// `--config` overrides so the generated workspace resolves vendored crates
/// without touching the user's Cargo configuration.
pub fn sync_archive_project_with_config(
    project_dir: &Path,
    target: TargetConfig,
    store_root: String,
    force: bool,
    cargo_config: &[String],
) -> Result<SyncReport, String> {
    let project_dir = absolute_path(project_dir)?;
    validate_target_config(&target)?;
    let existing = if manifest_path(&project_dir).is_file() {
        Some(read_manifest(&project_dir)?)
    } else {
        None
    };
    if let Some(existing) = &existing {
        if let Some(current) = &existing.store_root {
            if current != &store_root {
                return Err(format!(
                    "{} already uses store_root {current:?}, refusing to change it to {store_root:?}",
                    manifest_path(&project_dir).display()
                ));
            }
        }
    }
    run_sync(
        &project_dir,
        target,
        existing.as_ref(),
        Some(store_root),
        force,
        cargo_config,
    )
}

/// Create or update a project manifest that uses the shared archive store
/// rooted at `store_root` (a path relative to `project_dir`).
pub fn sync_archive_project(
    project_dir: &Path,
    target: TargetConfig,
    store_root: String,
    force: bool,
) -> Result<SyncReport, String> {
    let project_dir = absolute_path(project_dir)?;
    validate_target_config(&target)?;
    let existing = if manifest_path(&project_dir).is_file() {
        Some(read_manifest(&project_dir)?)
    } else {
        None
    };
    if let Some(existing) = &existing {
        if let Some(current) = &existing.store_root {
            if current != &store_root {
                return Err(format!(
                    "{} already uses store_root {current:?}, refusing to change it to {store_root:?}",
                    manifest_path(&project_dir).display()
                ));
            }
        }
    }
    run_sync(
        &project_dir,
        target,
        existing.as_ref(),
        Some(store_root),
        force,
        &[],
    )
}

fn stored_path(project_dir: &Path, absolute: &Path) -> String {
    path_to_stored(&relative_path(project_dir, absolute))
}

fn normalize_features(features: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for value in features {
        for part in value.split(|ch: char| ch == ',' || ch.is_whitespace()) {
            let part = part.trim();
            if !part.is_empty() {
                out.push(part.to_string());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn normalize_deps(deps: &DepsConfig) -> Result<DepsConfig, String> {
    let mut explicit = Vec::new();
    for raw in &deps.explicit {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("--dep spec must not be empty".to_string());
        }
        explicit.push(trimmed.to_string());
    }
    explicit.sort();
    explicit.dedup();
    match deps.mode {
        DepMode::List => {
            if explicit.is_empty() {
                return Err("--deps list requires at least one --dep <name[@version]>".to_string());
            }
        }
        other => {
            if !explicit.is_empty() {
                return Err(format!(
                    "--dep can only be used with --deps list (mode is {})",
                    other.as_str()
                ));
            }
        }
    }
    Ok(DepsConfig {
        mode: deps.mode,
        explicit,
    })
}

fn normalize_nonempty(value: &str, option: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("--{option} must not be empty"));
    }
    Ok(trimmed.to_string())
}

fn apply_overrides(
    target: &mut TargetConfig,
    project_dir: &Path,
    overrides: &TargetOverrides,
) -> Result<(), String> {
    if let Some(manifest_path) = &overrides.manifest_path {
        let absolute = absolute_path(manifest_path)?;
        target.manifest_path = stored_path(project_dir, &absolute);
    }
    if let Some(package) = &overrides.package {
        target.package = normalize_nonempty(package, "package")?;
    }
    if let Some(features) = &overrides.features {
        target.features = normalize_features(features);
    }
    if let Some(all_features) = overrides.all_features {
        target.all_features = all_features;
    }
    if let Some(no_default_features) = overrides.no_default_features {
        target.no_default_features = no_default_features;
    }
    if let Some(deps) = &overrides.deps {
        target.deps = normalize_deps(deps)?;
    }
    if let Some(target_triple) = &overrides.target_triple {
        target.target_triple = Some(normalize_nonempty(target_triple, "target")?);
    }
    if let Some(toolchain) = &overrides.toolchain {
        target.toolchain = Some(normalize_nonempty(toolchain, "toolchain")?);
    }
    if let Some(rustdoc) = &overrides.rustdoc {
        target.rustdoc = Some(normalize_nonempty(rustdoc, "rustdoc")?);
    }
    if let Some(target_dir) = &overrides.target_dir {
        let absolute = absolute_path(target_dir)?;
        target.target_dir = stored_path(project_dir, &absolute);
    }
    Ok(())
}

const WARNINGS_LIMIT: usize = 200;

enum AutoUnitSource {
    Cached { entry_key: String },
    Generated,
}

struct AutoCrateData {
    fingerprint: String,
    units: Vec<ProjectUnit>,
    reexport_crates: Vec<String>,
    source: AutoUnitSource,
}

struct SyncContext<'a> {
    project_dir: &'a Path,
    store_root: Option<&'a str>,
    manifest_file: &'a Path,
    target_dir: &'a Path,
    target: &'a TargetConfig,
    graph: &'a MetadataGraph,
    cargo_config: &'a [String],
    force: bool,
    resolved_triple: &'a str,
    toolchain: Option<&'a str>,
    rustdoc_override: Option<&'a str>,
    rustdoc_id: &'a str,
    root_id: &'a str,
}

impl<'a> SyncContext<'a> {
    fn resolved_features_for(&self, package: &PackageInfo) -> Result<&[String], String> {
        let node = self.graph.nodes.get(&package.id).ok_or_else(|| {
            format!(
                "package {} is missing from the cargo resolve graph",
                package.label()
            )
        })?;
        Ok(&node.features)
    }

    fn fingerprint_for(
        &self,
        package: &PackageInfo,
        resolved_features: &[String],
        key: &str,
    ) -> Result<String, String> {
        let checksum = self.graph.checksum(&package.id);
        let is_local_source = package
            .source
            .as_deref()
            .is_none_or(|source| source.starts_with("git+"));
        let source_root = if is_local_source {
            package.manifest_path.parent()
        } else {
            None
        };
        compute_doc_fingerprint(&DocFingerprintInput {
            package_id: &package.id,
            source: package.source.as_deref(),
            checksum,
            source_root,
            resolved_features,
            target_triple: self.resolved_triple,
            rustdoc_id: self.rustdoc_id,
        })
        .map_err(|error| {
            format!(
                "failed to compute doc_fingerprint for crate {key} ({}): {error}",
                package.label()
            )
        })
    }

    fn generate_units(
        &self,
        package: &PackageInfo,
        key: &str,
        crate_name: &str,
        resolved_features: &[String],
    ) -> Result<(Vec<ProjectUnit>, Vec<String>), String> {
        let is_root = package.id == self.root_id;
        let krate = generate_rustdoc_json(&RustdocGenerateRequest {
            manifest_path: self.manifest_file,
            package_manifest_path: &package.manifest_path,
            workspace_root: &self.graph.workspace_root,
            is_workspace_member: self.graph.workspace_members.contains(&package.id),
            package_id: &package.id,
            crate_name,
            version: &package.version,
            target_triple: self.resolved_triple,
            target_dir: self.target_dir,
            toolchain: self.toolchain,
            rustdoc: self.rustdoc_override,
            feature_mode: if is_root {
                FeatureMode::Root {
                    features: &self.target.features,
                    all_features: self.target.all_features,
                    no_default_features: self.target.no_default_features,
                }
            } else {
                FeatureMode::Resolved(resolved_features)
            },
            cargo_config: self.cargo_config,
        })
        .map_err(|error| {
            format!(
                "failed to generate rustdoc JSON for crate {key} ({}): {error}\nhint: retry with --deps list --dep {}@{} or --deps none to process only the root crate",
                package.label(),
                package.name,
                package.version
            )
        })?;
        let reexport = project::reexport_crates(&krate);
        let units = project::extract_project_units(&krate, key, crate_name, &package.version);
        Ok((units, reexport))
    }

    fn units_file_for(&self, dir: &str) -> Result<PathBuf, String> {
        Ok(crate_dir_for_store(self.project_dir, self.store_root, dir)?.join("units.jsonl"))
    }

    fn try_reuse_units(
        &self,
        key: &str,
        dir: &str,
        existing_entry: Option<&CrateEntry>,
        fingerprint: &str,
        warnings: &mut Vec<String>,
    ) -> Option<Vec<ProjectUnit>> {
        if self.force {
            return None;
        }
        if let Some(entry) = existing_entry {
            if entry.doc_fingerprint != fingerprint {
                return None;
            }
        } else if self.store_root.is_none() {
            return None;
        }
        let path = self.units_file_for(dir).ok()?;
        if !path.is_file() {
            return None;
        }
        match read_project_units(&path) {
            Ok(units) => Some(units),
            Err(error) => {
                warnings.push(format!(
                    "crate {key}: cached units.jsonl is unreadable, regenerating: {error}"
                ));
                None
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_final_units(
        &self,
        package: &PackageInfo,
        key: &str,
        crate_name: &str,
        resolved_features: &[String],
        fingerprint: &str,
        existing_entry: Option<&CrateEntry>,
        dir: &str,
        warnings: &mut Vec<String>,
    ) -> Result<(Vec<ProjectUnit>, Vec<String>, bool), String> {
        if let Some(units) = self.try_reuse_units(key, dir, existing_entry, fingerprint, warnings) {
            let reexport = existing_entry
                .map(|entry| entry.reexport_crates.clone())
                .unwrap_or_default();
            Ok((units, reexport, false))
        } else {
            let (units, reexport) =
                self.generate_units(package, key, crate_name, resolved_features)?;
            Ok((units, reexport, true))
        }
    }
}

fn compute_unit_diff(
    old_units: &[ProjectUnit],
    new_units: &[ProjectUnit],
) -> (usize, usize, usize, usize) {
    let old_by_id: HashMap<&str, &ProjectUnit> = old_units
        .iter()
        .map(|unit| (unit.item_id.as_str(), unit))
        .collect();
    let new_by_id: HashMap<&str, &ProjectUnit> = new_units
        .iter()
        .map(|unit| (unit.item_id.as_str(), unit))
        .collect();
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut changed = 0usize;
    let mut unchanged = 0usize;
    for unit in old_units {
        match new_by_id.get(unit.item_id.as_str()) {
            Some(new) if new.source_hash == unit.source_hash => unchanged += 1,
            Some(_) => changed += 1,
            None => removed += 1,
        }
    }
    for unit in new_units {
        if !old_by_id.contains_key(unit.item_id.as_str()) {
            added += 1;
        }
    }
    (added, removed, changed, unchanged)
}

fn find_shared_store_entry(
    project_dir: &Path,
    store_root: Option<&str>,
    dir: &str,
    fingerprint: &str,
) -> Option<CrateEntry> {
    let store_root = store_root?;
    let store = resolve_project_path(project_dir, store_root);
    let projects = store.join("projects");
    let read_dir = std::fs::read_dir(&projects).ok()?;
    let current = absolute_path(project_dir).ok();
    let mut candidates: Vec<PathBuf> = read_dir
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.path())
        .collect();
    candidates.sort();
    for project in candidates {
        if let Ok(project_abs) = absolute_path(&project) {
            if current.as_deref() == Some(project_abs.as_path()) {
                continue;
            }
        }
        let Ok(manifest) = read_manifest(&project) else {
            continue;
        };
        if let Some((_, entry)) = manifest
            .crates
            .iter()
            .find(|(_, entry)| entry.dir == dir && entry.doc_fingerprint == fingerprint)
        {
            return Some(entry.clone());
        }
    }
    None
}

fn filter_auto_records(
    project_dir: &Path,
    existing: Option<&Manifest>,
    crate_key: &str,
    crate_name: &str,
    units: &[ProjectUnit],
    old_auto: Vec<AutoRecord>,
    warnings: &mut Vec<String>,
) -> Vec<AutoRecord> {
    let unit_keys: HashMap<(&str, &str), ()> = units
        .iter()
        .map(|unit| ((unit.item_id.as_str(), unit.source_hash.as_str()), ()))
        .collect();
    let mut kept: BTreeMap<(String, String), AutoRecord> = BTreeMap::new();
    for record in old_auto {
        if unit_keys.contains_key(&(record.item_id.as_str(), record.source_hash.as_str())) {
            kept.insert((record.item_id.clone(), record.source_hash.clone()), record);
        }
    }

    let missing: Vec<&ProjectUnit> = units
        .iter()
        .filter(|unit| !kept.contains_key(&(unit.item_id.clone(), unit.source_hash.clone())))
        .collect();
    if missing.is_empty() {
        return kept.into_values().collect();
    }

    // New versions/first-time directories may reuse matching ok auto
    // translations from any other crate_key of the same crate_name (including
    // inactive historical versions). Only exact (item_id, source_hash) matches
    // with status=ok and non-empty translation are copied.
    let mut reusable: HashMap<(String, String), AutoRecord> = HashMap::new();
    if let Some(manifest) = existing {
        for (other_key, other_entry) in &manifest.crates {
            if other_key == crate_key || other_entry.crate_name != crate_name {
                continue;
            }
            let path = match auto_path_in(project_dir, manifest, other_entry) {
                Ok(path) => path,
                Err(error) => {
                    warnings.push(format!(
                        "crate {crate_key}: skipped auto reuse from crate {other_key}: {error}"
                    ));
                    continue;
                }
            };
            if !path.is_file() {
                continue;
            }
            match read_auto(&path) {
                Ok(records) => {
                    for record in records {
                        if record.status == AutoStatus::Ok && !record.translation.trim().is_empty()
                        {
                            reusable
                                .entry((record.item_id.clone(), record.source_hash.clone()))
                                .or_insert(record);
                        }
                    }
                }
                Err(error) => warnings.push(format!(
                    "crate {crate_key}: skipped auto reuse from crate {other_key}: {error}"
                )),
            }
        }
    }
    for unit in missing {
        let key = (unit.item_id.clone(), unit.source_hash.clone());
        if let Some(mut record) = reusable.remove(&key) {
            record.path = unit.path.clone();
            record.kind = unit.kind.clone();
            kept.insert(key, record);
        }
    }
    kept.into_values().collect()
}

fn run_sync(
    project_dir: &Path,
    target: TargetConfig,
    existing: Option<&Manifest>,
    store_root: Option<String>,
    force: bool,
    cargo_config: &[String],
) -> Result<SyncReport, String> {
    let manifest_file = absolute_path(&resolve_project_path(project_dir, &target.manifest_path))?;
    if !manifest_file.is_file() {
        return Err(format!(
            "Cargo manifest not found: {} (stored as {:?}; check --manifest-path)",
            manifest_file.display(),
            target.manifest_path
        ));
    }
    let toolchain = target.toolchain.as_deref();
    let rustdoc_override = target.rustdoc.as_deref();
    let resolved_triple = match target.target_triple.as_deref() {
        Some(triple) => normalize_nonempty(triple, "target")?,
        None => resolve_host_triple(toolchain)?,
    };
    let rustdoc_info = rustdoc_info(rustdoc_override, toolchain)?;
    let rustdoc_id = format!(
        "{}|{}|toolchain={}",
        rustdoc_info.program,
        rustdoc_info.version,
        toolchain.unwrap_or("")
    );

    let graph = load_metadata(&MetadataRequest {
        manifest_path: manifest_file.clone(),
        features: target.features.clone(),
        all_features: target.all_features,
        no_default_features: target.no_default_features,
        target_triple: resolved_triple.clone(),
        toolchain: target.toolchain.clone(),
        cargo_config: cargo_config.to_vec(),
    })?;
    let root_id = find_root_package(&graph, &target.package)?;
    let target_dir = absolute_path(&resolve_project_path(project_dir, &target.target_dir))?;
    let store_root_ref = store_root.as_deref();
    let ctx = SyncContext {
        project_dir,
        store_root: store_root_ref,
        manifest_file: &manifest_file,
        target_dir: &target_dir,
        target: &target,
        graph: &graph,
        cargo_config,
        force,
        resolved_triple: &resolved_triple,
        toolchain,
        rustdoc_override,
        rustdoc_id: &rustdoc_id,
        root_id: &root_id,
    };

    let mut warnings = Vec::new();
    let mut auto_data: HashMap<String, AutoCrateData> = HashMap::new();
    let selection = if target.deps.mode == DepMode::Auto {
        let selection = discover_auto_selection(&graph, &root_id, |package_id, _selected_by| {
            let package = graph
                .packages
                .get(package_id)
                .ok_or_else(|| format!("auto-discovered package {package_id} is missing"))?;
            let crate_name = package.crate_name()?.to_string();
            let resolved_features = ctx.resolved_features_for(package)?.to_vec();
            let provisional_key = format!("{crate_name}@{}", package.version);
            let fingerprint = ctx.fingerprint_for(package, &resolved_features, &provisional_key)?;
            let existing_by_package = existing.and_then(|manifest| {
                manifest
                    .crates
                    .iter()
                    .find(|(_, entry)| entry.package_id == package.id)
                    .map(|(key, entry)| (key.clone(), entry.clone()))
            });
            let candidate = if existing_by_package.is_some() {
                existing_by_package
            } else if store_root.is_some() {
                let dir = default_archive_crate_dir(
                    &crate_name,
                    &package.version,
                    &resolved_features,
                    &resolved_triple,
                );
                find_shared_store_entry(project_dir, store_root.as_deref(), &dir, &fingerprint)
                    .map(|entry| (provisional_key.clone(), entry))
            } else {
                None
            };
            let data = if let Some((entry_key, entry)) = candidate {
                if let Some(units) = ctx.try_reuse_units(
                    &provisional_key,
                    &entry.dir,
                    Some(&entry),
                    &fingerprint,
                    &mut warnings,
                ) {
                    AutoCrateData {
                        fingerprint,
                        units,
                        reexport_crates: entry.reexport_crates.clone(),
                        source: AutoUnitSource::Cached { entry_key },
                    }
                } else {
                    let (units, reexport) = ctx.generate_units(
                        package,
                        &provisional_key,
                        &crate_name,
                        &resolved_features,
                    )?;
                    AutoCrateData {
                        fingerprint,
                        units,
                        reexport_crates: reexport,
                        source: AutoUnitSource::Generated,
                    }
                }
            } else {
                let (units, reexport) =
                    ctx.generate_units(package, &provisional_key, &crate_name, &resolved_features)?;
                AutoCrateData {
                    fingerprint,
                    units,
                    reexport_crates: reexport,
                    source: AutoUnitSource::Generated,
                }
            };
            let reexports = data.reexport_crates.clone();
            auto_data.insert(package_id.to_string(), data);
            Ok(reexports)
        })?;
        warnings.extend(selection.warnings.iter().cloned());
        selection
    } else {
        let selection = select_packages(&graph, &root_id, &target.deps)?;
        warnings.extend(selection.warnings.iter().cloned());
        selection
    };
    warnings.truncate(WARNINGS_LIMIT);
    let keys = assign_crate_keys(&graph, &selection, existing)?;
    let root_key = keys
        .get(&root_id)
        .ok_or_else(|| "internal error: root crate key was not assigned".to_string())?
        .clone();

    let mut crates: BTreeMap<String, CrateEntry> = existing
        .map(|manifest| manifest.crates.clone())
        .unwrap_or_default();
    for entry in crates.values_mut() {
        entry.active = false;
    }

    let mut summaries = Vec::new();
    let mut pending_unit_writes: Vec<(String, PathBuf, Vec<ProjectUnit>)> = Vec::new();
    let mut pending_auto_writes: Vec<(String, PathBuf, Vec<AutoRecord>)> = Vec::new();
    let mut manual_cache: BTreeMap<String, crate::project::ManualScan> = BTreeMap::new();

    for selected in &selection.crates {
        let package = graph.packages.get(&selected.package_id).ok_or_else(|| {
            format!(
                "selected package {} is missing from cargo metadata",
                selected.package_id
            )
        })?;
        let crate_name = package.crate_name()?.to_string();
        let key = keys[&selected.package_id].clone();
        let resolved_features = ctx.resolved_features_for(package)?.to_vec();
        let is_root = package.id == root_id;
        let existing_from_manifest = existing
            .and_then(|manifest| manifest.crates.get(&key))
            .filter(|entry| entry.package_id == package.id)
            .cloned();
        let dir = match &existing_from_manifest {
            Some(entry) => entry.dir.clone(),
            None => {
                if store_root.is_some() {
                    default_archive_crate_dir(
                        &crate_name,
                        &package.version,
                        &resolved_features,
                        &resolved_triple,
                    )
                } else {
                    default_crate_dir(&key)
                }
            }
        };
        validate_dir_name(&dir)?;
        let computed_fingerprint = ctx.fingerprint_for(package, &resolved_features, &key)?;
        let shared_entry = if existing_from_manifest.is_none() && store_root.is_some() {
            find_shared_store_entry(
                project_dir,
                store_root.as_deref(),
                &dir,
                &computed_fingerprint,
            )
        } else {
            None
        };
        let existing_entry = existing_from_manifest.as_ref().or(shared_entry.as_ref());

        let (units, reexport_crates, generated, fingerprint) = if target.deps.mode == DepMode::Auto
        {
            let data = auto_data.remove(&package.id).ok_or_else(|| {
                format!(
                    "internal error: auto discovery did not prepare package {}",
                    package.label()
                )
            })?;
            let fingerprint = data.fingerprint;
            let mut units = data.units;
            match data.source {
                AutoUnitSource::Generated => {
                    for unit in &mut units {
                        unit.crate_key = key.clone();
                    }
                    (units, data.reexport_crates, true, fingerprint)
                }
                AutoUnitSource::Cached { entry_key } => {
                    let units_file = ctx.units_file_for(&dir)?;
                    let valid = entry_key == key
                        && units_file.is_file()
                        && match existing_from_manifest.as_ref() {
                            Some(entry) => {
                                entry.package_id == package.id
                                    && entry.doc_fingerprint == fingerprint
                            }
                            None => store_root.is_some(),
                        };
                    if valid {
                        for unit in &mut units {
                            unit.crate_key = key.clone();
                        }
                        (units, data.reexport_crates, false, fingerprint)
                    } else {
                        let (units, reexport) =
                            ctx.generate_units(package, &key, &crate_name, &resolved_features)?;
                        (units, reexport, true, fingerprint)
                    }
                }
            }
        } else {
            let fingerprint = computed_fingerprint;
            let (units, reexport, generated) = ctx.prepare_final_units(
                package,
                &key,
                &crate_name,
                &resolved_features,
                &fingerprint,
                existing_entry,
                &dir,
                &mut warnings,
            )?;
            (units, reexport, generated, fingerprint)
        };
        let mut units = units;
        for unit in &mut units {
            if unit.crate_key != key {
                unit.crate_key = key.clone();
            }
        }

        let crate_units_path = ctx.units_file_for(&dir)?;
        let old_units = if generated {
            if crate_units_path.is_file() {
                match read_project_units(&crate_units_path) {
                    Ok(units) => units,
                    Err(error) => {
                        warnings.push(format!(
                            "crate {key}: existing units.jsonl is unreadable, treating as empty for diff: {error}"
                        ));
                        Vec::new()
                    }
                }
            } else {
                Vec::new()
            }
        } else {
            units.clone()
        };
        let (added, removed, changed, unchanged) = compute_unit_diff(&old_units, &units);

        let crate_auto_path =
            crate_dir_for_store(project_dir, store_root.as_deref(), &dir)?.join("auto.jsonl");
        let old_auto_exists = crate_auto_path.is_file();
        let old_auto = if old_auto_exists {
            read_auto(&crate_auto_path)
                .map_err(|error| format!("crate {key}: failed to read auto.jsonl: {error}"))?
        } else {
            Vec::new()
        };
        let filtered_auto = filter_auto_records(
            project_dir,
            existing,
            &key,
            &crate_name,
            &units,
            old_auto,
            &mut warnings,
        );

        if !manual_cache.contains_key(&crate_name) {
            let manual_file =
                manual_path_for_store(project_dir, store_root.as_deref(), &crate_name)?;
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
                    "crate {crate_name}: shared manual file {} has {} conflicting duplicate record(s); resolve them before running project map: {first}{more}",
                    manual_file.display(),
                    scan.conflicts
                ));
            }
            manual_cache.insert(crate_name.clone(), scan);
        }
        let scan = &manual_cache[&crate_name];
        let counts = compute_status_counts(&units, &filtered_auto, &scan.records, scan.conflicts);
        let units_len = units.len();

        let entry = CrateEntry {
            dir: dir.clone(),
            role: if is_root {
                CrateRole::Root
            } else {
                CrateRole::Dep
            },
            active: true,
            selected_by: selected.selected_by,
            package_id: package.id.clone(),
            package_name: package.name.clone(),
            crate_name: crate_name.clone(),
            version: package.version.clone(),
            source: package.source.clone(),
            resolved_features: resolved_features.clone(),
            target_triple: resolved_triple.clone(),
            rustdoc_version: rustdoc_info.version.clone(),
            doc_fingerprint: fingerprint,
            reexport_crates,
        };
        crates.insert(key.clone(), entry);
        summaries.push(CrateSummary {
            crate_key: key.clone(),
            crate_name,
            version: package.version.clone(),
            dir: dir.clone(),
            selected_by: selected.selected_by,
            units: units_len,
            generated,
            added,
            removed,
            changed,
            unchanged,
            auto_ok: counts.auto_ok,
            auto_error: counts.auto_error,
            manual_active: counts.manual_active,
            manual_stale: counts.manual_stale,
            manual_obsolete: counts.manual_obsolete,
            manual_conflict: counts.manual_conflict,
            pending: counts.pending,
        });
        if generated {
            pending_unit_writes.push((key.clone(), crate_units_path, units));
        }
        if old_auto_exists || !filtered_auto.is_empty() {
            pending_auto_writes.push((key, crate_auto_path, filtered_auto));
        }
    }

    let manifest = Manifest {
        format_version: MANIFEST_FORMAT_VERSION,
        store_root: store_root.clone(),
        target,
        root_crate_key: root_key.clone(),
        crates,
    };
    validate_manifest(&manifest)?;

    for (key, path, units) in &pending_unit_writes {
        write_project_units(path, units).map_err(|error| {
            format!(
                "failed to write {} for crate {key}: {error}",
                path.display()
            )
        })?;
    }
    for (key, path, records) in &pending_auto_writes {
        write_auto(path, records).map_err(|error| {
            format!(
                "failed to write {} for crate {key}: {error}",
                path.display()
            )
        })?;
    }
    write_manifest(project_dir, &manifest)?;

    summaries.sort_by(|a, b| {
        (a.crate_key != root_key)
            .cmp(&(b.crate_key != root_key))
            .then_with(|| a.crate_key.cmp(&b.crate_key))
    });
    warnings.truncate(WARNINGS_LIMIT);

    Ok(SyncReport {
        manifest,
        crates: summaries,
        warnings,
    })
}

/// Report the selected crate set without reading or generating rustdoc JSON.
///
/// This helper is used by unit tests to exercise selection independently of the
/// expensive rustdoc step.
pub fn selection_snapshot(
    graph: &crate::project::deps::MetadataGraph,
    root_spec: &str,
    deps: &DepsConfig,
) -> Result<(Selection, BTreeMap<String, String>), String> {
    let root_id = find_root_package(graph, root_spec)?;
    let selection = select_packages(graph, &root_id, deps)?;
    let keys = assign_crate_keys(graph, &selection, None)?;
    Ok((selection, keys))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_features_splits_sorts_and_dedupes() {
        let features =
            normalize_features(&["b, a".to_string(), "a".to_string(), " c ".to_string()]);
        assert_eq!(features, vec!["a", "b", "c"]);
        assert!(normalize_features(&[]).is_empty());
    }

    #[test]
    fn normalize_deps_enforces_list_requirements() {
        let list = normalize_deps(&DepsConfig {
            mode: DepMode::List,
            explicit: vec![" dep@1.0.0 ".to_string(), "dep@1.0.0".to_string()],
        })
        .unwrap();
        assert_eq!(list.explicit, vec!["dep@1.0.0"]);
        assert!(
            normalize_deps(&DepsConfig {
                mode: DepMode::List,
                explicit: Vec::new(),
            })
            .is_err()
        );
        assert!(
            normalize_deps(&DepsConfig {
                mode: DepMode::All,
                explicit: vec!["dep".to_string()],
            })
            .is_err()
        );
        assert!(
            normalize_deps(&DepsConfig {
                mode: DepMode::All,
                explicit: Vec::new(),
            })
            .is_ok()
        );
        assert!(
            normalize_deps(&DepsConfig {
                mode: DepMode::None,
                explicit: vec![" ".to_string()],
            })
            .is_err()
        );
    }

    #[test]
    fn apply_overrides_stores_relative_paths() {
        let temp = tempfile::tempdir().unwrap();
        let project_dir = temp.path().join("proj");
        let manifest = temp.path().join("Cargo.toml");
        let target_dir = temp.path().join("build-target");
        let mut target = TargetConfig {
            manifest_path: "../old/Cargo.toml".to_string(),
            package: "old".to_string(),
            features: Vec::new(),
            all_features: false,
            no_default_features: false,
            target_triple: None,
            toolchain: None,
            rustdoc: None,
            target_dir: "target".to_string(),
            deps: DepsConfig::default(),
        };
        apply_overrides(
            &mut target,
            &project_dir,
            &TargetOverrides {
                manifest_path: Some(manifest.clone()),
                package: Some("new".to_string()),
                features: Some(vec!["b,a".to_string()]),
                all_features: Some(true),
                no_default_features: Some(true),
                deps: Some(DepsConfig {
                    mode: DepMode::All,
                    explicit: Vec::new(),
                }),
                target_triple: Some("x86_64-unknown-linux-gnu".to_string()),
                toolchain: Some("nightly".to_string()),
                rustdoc: Some("my-rustdoc".to_string()),
                target_dir: Some(target_dir.clone()),
            },
        )
        .unwrap();
        assert_eq!(target.manifest_path, "../Cargo.toml");
        assert_eq!(target.package, "new");
        assert_eq!(target.features, vec!["a", "b"]);
        assert!(target.all_features);
        assert!(target.no_default_features);
        assert_eq!(target.deps.mode, DepMode::All);
        assert_eq!(
            target.target_triple.as_deref(),
            Some("x86_64-unknown-linux-gnu")
        );
        assert_eq!(target.toolchain.as_deref(), Some("nightly"));
        assert_eq!(target.rustdoc.as_deref(), Some("my-rustdoc"));
        assert_eq!(target.target_dir, "../build-target");
        assert_eq!(
            resolve_project_path(&project_dir, &target.manifest_path),
            manifest
        );
        assert_eq!(
            resolve_project_path(&project_dir, &target.target_dir),
            target_dir
        );
    }

    #[test]
    fn compute_unit_diff_counts_added_removed_changed_and_unchanged() {
        let old = vec![
            sync_test_unit("a", "one"),
            sync_test_unit("b", "two"),
            sync_test_unit("c", "three"),
        ];
        let new = vec![
            sync_test_unit("a", "one"),
            sync_test_unit("b", "two changed"),
            sync_test_unit("d", "four"),
        ];
        assert_eq!(compute_unit_diff(&old, &new), (1, 1, 1, 1));
    }

    #[test]
    fn filter_auto_records_filters_current_keys_and_reuses_ok_from_other_versions() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let old_key = "lib@0.1.0";
        let old_entry = sync_test_entry(old_key, "lib", old_key);
        let existing = sync_test_manifest(BTreeMap::from([(old_key.to_string(), old_entry)]));

        let mut old_same = sync_test_auto("same", "same source", AutoStatus::Ok, "old ok");
        old_same.path = "old_path::same".to_string();
        old_same.kind = "old_kind".to_string();
        let old_changed = sync_test_auto("changed", "old source", AutoStatus::Ok, "old changed");
        let old_matching_error = sync_test_auto("new", "new item source", AutoStatus::Error, "");
        write_auto(
            &auto_path_in(&project, &existing, &existing.crates[old_key]).unwrap(),
            &[old_same, old_changed, old_matching_error],
        )
        .unwrap();

        let same = sync_test_unit("same", "same source");
        let changed_new = sync_test_unit("changed", "new source");
        let new_item = sync_test_unit("new", "new item source");
        let units = vec![same.clone(), changed_new.clone(), new_item.clone()];
        let mut warnings = Vec::new();
        let filtered = filter_auto_records(
            &project,
            Some(&existing),
            "lib@0.2.0",
            "lib",
            &units,
            Vec::new(),
            &mut warnings,
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(filtered.len(), 1, "{filtered:?}");
        assert_eq!(filtered[0].item_id, "same");
        assert_eq!(filtered[0].source_hash, same.source_hash);
        assert_eq!(filtered[0].translation, "old ok");
        assert_eq!(filtered[0].path, same.path);
        assert_eq!(filtered[0].kind, same.kind);

        // Same-directory filtering keeps current ok/error records and drops
        // records for changed/removed hashes; errors are never copied across
        // versions, so the `new` error above stays absent.
        let same_dir_old = vec![
            sync_test_auto("same", "same source", AutoStatus::Ok, "new ok"),
            sync_test_auto("changed", "old source", AutoStatus::Ok, "stale ok"),
            sync_test_auto("new", "new item source", AutoStatus::Error, ""),
        ];
        let filtered = filter_auto_records(
            &project,
            Some(&existing),
            "lib@0.2.0",
            "lib",
            &units,
            same_dir_old,
            &mut warnings,
        );
        assert_eq!(filtered.len(), 2, "{filtered:?}");
        let same_record = filtered
            .iter()
            .find(|record| record.item_id == "same")
            .unwrap();
        assert_eq!(same_record.translation, "new ok");
        let new_record = filtered
            .iter()
            .find(|record| record.item_id == "new")
            .unwrap();
        assert_eq!(new_record.status, AutoStatus::Error);
        assert_eq!(new_record.error.as_deref(), Some("boom"));
        assert!(!filtered.iter().any(|record| record.item_id == "changed"));
    }

    fn sync_test_unit(item_id: &str, source: &str) -> ProjectUnit {
        ProjectUnit {
            item_id: item_id.to_string(),
            path: format!("demo::{item_id}"),
            kind: "function".to_string(),
            signature: format!("fn {item_id}()"),
            source: source.to_string(),
            source_hash: crate::hash::source_hash(source),
            span: None,
            crate_key: "lib@0.1.0".to_string(),
            crate_name: "lib".to_string(),
            crate_version: "0.1.0".to_string(),
        }
    }

    fn sync_test_auto(
        item_id: &str,
        source: &str,
        status: AutoStatus,
        translation: &str,
    ) -> AutoRecord {
        AutoRecord {
            item_id: item_id.to_string(),
            path: format!("demo::{item_id}"),
            kind: "function".to_string(),
            source_hash: crate::hash::source_hash(source),
            translation: translation.to_string(),
            status,
            backend: "mock".to_string(),
            error: (status == AutoStatus::Error).then(|| "boom".to_string()),
        }
    }

    fn sync_test_entry(key: &str, crate_name: &str, dir: &str) -> CrateEntry {
        let version = key
            .split_once('@')
            .map(|(_, version)| version)
            .unwrap_or("0.1.0");
        CrateEntry {
            dir: dir.to_string(),
            role: CrateRole::Dep,
            active: false,
            selected_by: SelectedBy::Auto,
            package_id: format!("path+{key}"),
            package_name: crate_name.to_string(),
            crate_name: crate_name.to_string(),
            version: version.to_string(),
            source: None,
            resolved_features: Vec::new(),
            target_triple: "x86_64-unknown-linux-gnu".to_string(),
            rustdoc_version: "rustdoc test".to_string(),
            doc_fingerprint: crate::hash::source_hash("fp"),
            reexport_crates: Vec::new(),
        }
    }

    fn sync_test_manifest(crates: BTreeMap<String, CrateEntry>) -> Manifest {
        Manifest {
            format_version: MANIFEST_FORMAT_VERSION,
            store_root: None,
            target: TargetConfig {
                manifest_path: "../Cargo.toml".to_string(),
                package: "root".to_string(),
                features: Vec::new(),
                all_features: false,
                no_default_features: false,
                target_triple: None,
                toolchain: None,
                rustdoc: None,
                target_dir: "target".to_string(),
                deps: DepsConfig::default(),
            },
            root_crate_key: "root@0.1.0".to_string(),
            crates,
        }
    }
}
