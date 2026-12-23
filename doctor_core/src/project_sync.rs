use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::project::{
    self, CrateEntry, CrateRole, DepMode, DepsConfig, MANIFEST_FORMAT_VERSION, Manifest,
    ProjectUnit, SelectedBy, TargetConfig, absolute_path, crates_dir, default_crate_dir,
    manifest_path, path_to_stored, read_manifest, read_project_units, relative_path,
    resolve_project_path, validate_dir_name, validate_manifest, validate_target_config,
    write_manifest, write_project_units,
};
use crate::project_deps::{
    DocFingerprintInput, FeatureMode, MetadataRequest, RustdocGenerateRequest, Selection,
    assign_crate_keys, compute_doc_fingerprint, find_root_package, generate_rustdoc_json,
    load_metadata, resolve_host_triple, rustdoc_info, select_packages,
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
    run_sync(&project_dir, target, None, false)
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
    run_sync(&project_dir, target, Some(&existing), force)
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

fn run_sync(
    project_dir: &Path,
    target: TargetConfig,
    existing: Option<&Manifest>,
    force: bool,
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
    })?;
    let root_id = find_root_package(&graph, &target.package)?;
    let selection = select_packages(&graph, &root_id, &target.deps)?;
    let warnings_limit = 200;
    let mut warnings = Vec::new();
    warnings.extend(selection.warnings.iter().cloned());
    warnings.truncate(warnings_limit);
    let keys = assign_crate_keys(&graph, &selection, existing)?;
    let root_key = keys
        .get(&root_id)
        .ok_or_else(|| "internal error: root crate key was not assigned".to_string())?
        .clone();

    let target_dir = absolute_path(&resolve_project_path(project_dir, &target.target_dir))?;
    let mut crates: BTreeMap<String, CrateEntry> = existing
        .map(|manifest| manifest.crates.clone())
        .unwrap_or_default();
    for entry in crates.values_mut() {
        entry.active = false;
    }

    let mut summaries = Vec::new();
    let mut pending_writes: Vec<(String, PathBuf, Vec<ProjectUnit>)> = Vec::new();
    for selected in &selection.crates {
        let package = graph.packages.get(&selected.package_id).ok_or_else(|| {
            format!(
                "selected package {} is missing from cargo metadata",
                selected.package_id
            )
        })?;
        let crate_name = package.crate_name()?.to_string();
        let key = keys[&selected.package_id].clone();
        let existing_entry = existing
            .and_then(|manifest| manifest.crates.get(&key))
            .filter(|entry| entry.package_id == package.id);
        let dir = existing_entry
            .map(|entry| entry.dir.clone())
            .unwrap_or_else(|| default_crate_dir(&key));
        validate_dir_name(&dir)?;
        let node = graph.nodes.get(&selected.package_id).ok_or_else(|| {
            format!(
                "package {} is missing from the cargo resolve graph",
                package.label()
            )
        })?;
        let resolved_features = node.features.clone();
        let checksum = graph.checksum(&selected.package_id);
        let is_local_source = package
            .source
            .as_deref()
            .is_none_or(|source| source.starts_with("git+"));
        let source_root = if is_local_source {
            package.manifest_path.parent()
        } else {
            None
        };
        let fingerprint = compute_doc_fingerprint(&DocFingerprintInput {
            package_id: &package.id,
            source: package.source.as_deref(),
            checksum,
            source_root,
            resolved_features: &resolved_features,
            target_triple: &resolved_triple,
            rustdoc_id: &rustdoc_id,
        })
        .map_err(|error| {
            format!(
                "failed to compute doc_fingerprint for crate {key} ({}): {error}",
                package.label()
            )
        })?;

        let crate_units_path = crates_dir(project_dir).join(&dir).join("units.jsonl");
        let mut reused_units: Option<Vec<ProjectUnit>> = None;
        if !force
            && let Some(entry) = existing_entry
            && entry.doc_fingerprint == fingerprint
            && crate_units_path.is_file()
        {
            match read_project_units(&crate_units_path) {
                Ok(units) => reused_units = Some(units),
                Err(error) => {
                    warnings.push(format!(
                        "crate {key}: cached units.jsonl is unreadable, regenerating: {error}"
                    ));
                }
            }
        }

        let is_root = package.id == root_id;
        let (units_len, reexport_crates, generated) = if let Some(units) = reused_units {
            let reexport = existing_entry
                .map(|entry| entry.reexport_crates.clone())
                .unwrap_or_default();
            (units.len(), reexport, false)
        } else {
            let krate = generate_rustdoc_json(&RustdocGenerateRequest {
                manifest_path: &manifest_file,
                package_manifest_path: &package.manifest_path,
                workspace_root: &graph.workspace_root,
                is_workspace_member: graph.workspace_members.contains(&package.id),
                package_id: &package.id,
                crate_name: &crate_name,
                version: &package.version,
                target_triple: &resolved_triple,
                target_dir: &target_dir,
                toolchain,
                rustdoc: rustdoc_override,
                feature_mode: if is_root {
                    FeatureMode::Root {
                        features: &target.features,
                        all_features: target.all_features,
                        no_default_features: target.no_default_features,
                    }
                } else {
                    FeatureMode::Resolved(&resolved_features)
                },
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
            let units = project::extract_project_units(&krate, &key, &crate_name, &package.version);
            let count = units.len();
            pending_writes.push((key.clone(), crate_units_path.clone(), units));
            (count, reexport, true)
        };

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
            resolved_features,
            target_triple: resolved_triple.clone(),
            rustdoc_version: rustdoc_info.version.clone(),
            doc_fingerprint: fingerprint,
            reexport_crates,
        };
        crates.insert(key.clone(), entry);
        summaries.push(CrateSummary {
            crate_key: key,
            crate_name,
            version: package.version.clone(),
            dir,
            selected_by: selected.selected_by,
            units: units_len,
            generated,
        });
    }

    let manifest = Manifest {
        format_version: MANIFEST_FORMAT_VERSION,
        target,
        root_crate_key: root_key.clone(),
        crates,
    };
    validate_manifest(&manifest)?;

    for (key, path, units) in &pending_writes {
        write_project_units(path, units).map_err(|error| {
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
    warnings.truncate(warnings_limit);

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
    graph: &crate::project_deps::MetadataGraph,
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
}
