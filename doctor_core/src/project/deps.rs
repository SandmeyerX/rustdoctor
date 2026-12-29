use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use rustdoc_types::Crate;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::extract::root_crate_name;
use crate::hash::sha256_hex;
use crate::project::{DepMode, DepsConfig, Manifest, SelectedBy, is_sysroot_crate};

const EXCLUDED_DIRS: &[&str] = &["target", ".git", ".hg", ".svn"];
const FINGERPRINT_DOMAIN: &str = "rustdoctor-doc-fingerprint-v1";
const GENERATION_ARGS: &str = "cargo-rustdoc-v2|--lib|-Z|unstable-options|--output-format|json|--target|-Z|avoid-dev-deps|resolver.lockfile-path";

static TEMP_LOCK_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub source: Option<String>,
    pub manifest_path: PathBuf,
    pub crate_name: Option<String>,
}

impl PackageInfo {
    pub fn crate_name(&self) -> Result<&str, String> {
        self.crate_name.as_deref().ok_or_else(|| {
            format!(
                "package {}@{} has no library or proc-macro target to document",
                self.name, self.version
            )
        })
    }

    pub fn label(&self) -> String {
        match &self.source {
            Some(source) => format!("{}@{} ({source})", self.name, self.version),
            None => format!("{}@{}", self.name, self.version),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NodeInfo {
    pub features: Vec<String>,
    pub normal_deps: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataGraph {
    pub packages: BTreeMap<String, PackageInfo>,
    pub nodes: BTreeMap<String, NodeInfo>,
    pub workspace_members: BTreeSet<String>,
    pub workspace_root: PathBuf,
    pub checksums: BTreeMap<(String, String, Option<String>), String>,
}

#[derive(Debug, Clone)]
pub struct MetadataRequest {
    pub manifest_path: PathBuf,
    pub features: Vec<String>,
    pub all_features: bool,
    pub no_default_features: bool,
    pub target_triple: String,
    pub toolchain: Option<String>,
    /// Extra `cargo --config KEY=VALUE` overrides (used by archive vendored workspaces).
    pub cargo_config: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedCrate {
    pub package_id: String,
    pub selected_by: SelectedBy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub root_id: String,
    pub crates: Vec<SelectedCrate>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RustdocInfo {
    pub program: String,
    pub version: String,
}

#[derive(Debug, Clone, Copy)]
pub enum FeatureMode<'a> {
    Root {
        features: &'a [String],
        all_features: bool,
        no_default_features: bool,
    },
    Resolved(&'a [String]),
}

#[derive(Debug, Clone)]
pub struct RustdocGenerateRequest<'a> {
    pub manifest_path: &'a Path,
    pub package_manifest_path: &'a Path,
    pub workspace_root: &'a Path,
    pub is_workspace_member: bool,
    pub package_id: &'a str,
    pub crate_name: &'a str,
    pub version: &'a str,
    pub target_triple: &'a str,
    pub target_dir: &'a Path,
    pub toolchain: Option<&'a str>,
    pub rustdoc: Option<&'a str>,
    pub feature_mode: FeatureMode<'a>,
    /// Extra `cargo --config KEY=VALUE` overrides (used by archive vendored workspaces).
    pub cargo_config: &'a [String],
}

#[derive(Debug, Clone)]
pub struct DocFingerprintInput<'a> {
    pub package_id: &'a str,
    pub source: Option<&'a str>,
    pub checksum: Option<&'a str>,
    pub source_root: Option<&'a Path>,
    pub resolved_features: &'a [String],
    pub target_triple: &'a str,
    pub rustdoc_id: &'a str,
}

#[derive(Debug, Deserialize)]
struct RawMetadata {
    packages: Vec<RawPackage>,
    resolve: Option<RawResolve>,
    #[serde(default)]
    workspace_members: Vec<String>,
    workspace_root: String,
}

#[derive(Debug, Deserialize)]
struct RawPackage {
    id: String,
    name: String,
    version: String,
    #[serde(default)]
    source: Option<String>,
    manifest_path: String,
    #[serde(default)]
    targets: Vec<RawTarget>,
}

#[derive(Debug, Deserialize)]
struct RawTarget {
    name: String,
    #[serde(default)]
    kind: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RawResolve {
    #[serde(default)]
    nodes: Vec<RawNode>,
}

#[derive(Debug, Deserialize)]
struct RawNode {
    id: String,
    #[serde(default)]
    deps: Vec<RawDep>,
    #[serde(default)]
    features: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RawDep {
    pkg: String,
    #[serde(default)]
    dep_kinds: Vec<RawDepKind>,
}

#[derive(Debug, Deserialize)]
struct RawDepKind {
    #[serde(default)]
    kind: Option<String>,
}

pub fn load_metadata(request: &MetadataRequest) -> Result<MetadataGraph, String> {
    let mut command = Command::new("cargo");
    if let Some(toolchain) = &request.toolchain {
        command.arg(format!("+{toolchain}"));
    }
    command.args(["metadata", "--format-version", "1"]);
    for config in &request.cargo_config {
        command.arg("--config").arg(config);
    }
    command
        .arg("--manifest-path")
        .arg(&request.manifest_path)
        .arg("--filter-platform")
        .arg(&request.target_triple);
    if request.all_features {
        command.arg("--all-features");
    }
    if request.no_default_features {
        command.arg("--no-default-features");
    }
    if !request.features.is_empty() {
        command.arg("--features").arg(request.features.join(","));
    }
    command.env_remove("RUSTDOCTOR_TRANSLATIONS");
    if !request.cargo_config.is_empty() {
        command.env("CARGO_NET_OFFLINE", "true");
    }
    let output = command.output().map_err(|error| {
        format!(
            "failed to run cargo metadata for {}: {error}",
            request.manifest_path.display()
        )
    })?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed for {}: {}\n{}",
            request.manifest_path.display(),
            output.status,
            summarize_output(&output)
        ));
    }
    parse_metadata(&output.stdout).map_err(|error| {
        format!(
            "invalid cargo metadata output for {}: {error}",
            request.manifest_path.display()
        )
    })
}

fn parse_metadata(bytes: &[u8]) -> Result<MetadataGraph, String> {
    let raw: RawMetadata =
        serde_json::from_slice(bytes).map_err(|error| format!("JSON parse error: {error}"))?;
    let mut packages = BTreeMap::new();
    for package in raw.packages {
        let crate_name = package
            .targets
            .iter()
            .find(|target| {
                target
                    .kind
                    .iter()
                    .any(|kind| kind == "lib" || kind == "proc-macro")
            })
            .map(|target| target.name.replace('-', "_"));
        let info = PackageInfo {
            id: package.id.clone(),
            name: package.name,
            version: package.version,
            source: package.source,
            manifest_path: PathBuf::from(package.manifest_path),
            crate_name,
        };
        if packages.insert(package.id, info).is_some() {
            return Err("cargo metadata contains duplicate package ids".to_string());
        }
    }

    let resolve = raw
        .resolve
        .ok_or_else(|| "cargo metadata is missing resolve data".to_string())?;
    let mut nodes = BTreeMap::new();
    for node in resolve.nodes {
        let mut features = node.features;
        features.sort();
        features.dedup();
        let mut normal_deps = BTreeSet::new();
        for dep in node.deps {
            let is_normal = dep.dep_kinds.is_empty()
                || dep
                    .dep_kinds
                    .iter()
                    .any(|kind| matches!(kind.kind.as_deref(), None | Some("normal")));
            if is_normal {
                normal_deps.insert(dep.pkg);
            }
        }
        let info = NodeInfo {
            features,
            normal_deps: normal_deps.into_iter().collect(),
        };
        if nodes.insert(node.id, info).is_some() {
            return Err("cargo metadata contains duplicate resolve nodes".to_string());
        }
    }

    let workspace_root = PathBuf::from(raw.workspace_root);
    let checksums = read_lock_checksums(&workspace_root.join("Cargo.lock"))?;
    Ok(MetadataGraph {
        packages,
        nodes,
        workspace_members: raw.workspace_members.into_iter().collect(),
        workspace_root,
        checksums,
    })
}

fn read_lock_checksums(
    lock_path: &Path,
) -> Result<BTreeMap<(String, String, Option<String>), String>, String> {
    match fs::read_to_string(lock_path) {
        Ok(content) => Ok(parse_lock_checksums(&content)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(format!("{}: {error}", lock_path.display())),
    }
}

pub fn parse_lock_checksums(content: &str) -> BTreeMap<(String, String, Option<String>), String> {
    let mut out = BTreeMap::new();
    let mut in_package = false;
    let mut name: Option<String> = None;
    let mut version: Option<String> = None;
    let mut source: Option<String> = None;
    let mut checksum: Option<String> = None;

    fn flush(
        out: &mut BTreeMap<(String, String, Option<String>), String>,
        name: &mut Option<String>,
        version: &mut Option<String>,
        source: &mut Option<String>,
        checksum: &mut Option<String>,
    ) {
        if let (Some(name), Some(version), Some(checksum)) =
            (name.take(), version.take(), checksum.take())
        {
            out.insert((name, version, source.take()), checksum);
        } else {
            *name = None;
            *version = None;
            *source = None;
            *checksum = None;
        }
    }

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') {
            if in_package {
                flush(
                    &mut out,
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
        let key = key.trim();
        let value = value.trim();
        let Some(value) = parse_toml_string(value) else {
            continue;
        };
        match key {
            "name" => name = Some(value),
            "version" => version = Some(value),
            "source" => source = Some(value),
            "checksum" => checksum = Some(value),
            _ => {}
        }
    }
    if in_package {
        flush(
            &mut out,
            &mut name,
            &mut version,
            &mut source,
            &mut checksum,
        );
    }
    out
}

fn parse_toml_string(value: &str) -> Option<String> {
    let inner = value.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next()? {
            '\\' => out.push('\\'),
            '"' => out.push('"'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            other => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    Some(out)
}

impl MetadataGraph {
    pub fn checksum(&self, package_id: &str) -> Option<&str> {
        let package = self.packages.get(package_id)?;
        let source = package.source.clone();
        self.checksums
            .get(&(package.name.clone(), package.version.clone(), source))
            .map(String::as_str)
    }

    fn reachable(&self, root_id: &str) -> BTreeSet<String> {
        let mut visited = BTreeSet::new();
        let mut queue = VecDeque::new();
        visited.insert(root_id.to_string());
        queue.push_back(root_id.to_string());
        while let Some(current) = queue.pop_front() {
            let Some(node) = self.nodes.get(&current) else {
                continue;
            };
            for dep in &node.normal_deps {
                if visited.insert(dep.clone()) {
                    queue.push_back(dep.clone());
                }
            }
        }
        visited
    }
}

fn package_matches_spec(package: &PackageInfo, spec: &str) -> bool {
    if package.id == spec {
        return true;
    }
    if let Some((name, version)) = spec.split_once('@') {
        let crate_matches = package.crate_name.as_deref() == Some(name) || package.name == name;
        return crate_matches && package.version == version;
    }
    package.name == spec || matches!(&package.crate_name, Some(crate_name) if crate_name == spec)
}

pub fn find_root_package(graph: &MetadataGraph, spec: &str) -> Result<String, String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err("--package must not be empty".to_string());
    }
    let mut matches: Vec<&PackageInfo> = graph
        .packages
        .values()
        .filter(|package| package_matches_spec(package, spec))
        .collect();
    matches.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.version.cmp(&b.version)));
    match matches.len() {
        1 => {
            let package = matches[0];
            if package.crate_name.is_none() {
                return Err(format!(
                    "package {}@{} ({}) has no library or proc-macro target to document",
                    package.name, package.version, package.id
                ));
            }
            Ok(package.id.clone())
        }
        0 => {
            let mut available: Vec<String> = graph
                .packages
                .values()
                .filter(|package| graph.workspace_members.contains(&package.id))
                .map(PackageInfo::label)
                .collect();
            available.sort();
            Err(format!(
                "package spec {spec:?} did not match any package; workspace packages: {}",
                if available.is_empty() {
                    "<none>".to_string()
                } else {
                    available.join(", ")
                }
            ))
        }
        _ => Err(format!(
            "package spec {spec:?} is ambiguous; candidates: {}",
            matches
                .iter()
                .map(|package| format!("{} [{}]", package.label(), package.id))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

pub fn select_packages(
    graph: &MetadataGraph,
    root_id: &str,
    deps: &DepsConfig,
) -> Result<Selection, String> {
    let root = graph
        .packages
        .get(root_id)
        .ok_or_else(|| format!("root package {root_id} is missing from cargo metadata"))?;
    root.crate_name()?;
    if !graph.nodes.contains_key(root_id) {
        return Err(format!(
            "root package {} is missing from cargo resolve graph",
            root.label()
        ));
    }
    let reachable = graph.reachable(root_id);
    let mut warnings = Vec::new();
    let mut selected: BTreeMap<String, SelectedBy> = BTreeMap::new();
    selected.insert(root_id.to_string(), SelectedBy::Root);

    match deps.mode {
        DepMode::None => {}
        DepMode::Auto => {
            return Err(
                "--deps auto needs rustdoc re-export inspection; project init/sync orchestrate auto discovery"
                    .to_string(),
            );
        }
        DepMode::All => {
            for id in &reachable {
                if id == root_id {
                    continue;
                }
                let Some(package) = graph.packages.get(id) else {
                    return Err(format!(
                        "cargo metadata resolve graph references unknown package {id}"
                    ));
                };
                if is_sysroot_crate(&package.name)
                    || package.crate_name.as_deref().is_some_and(is_sysroot_crate)
                {
                    continue;
                }
                if package.crate_name.is_none() {
                    warnings.push(format!(
                        "skipping {}: no library or proc-macro target",
                        package.label()
                    ));
                    continue;
                }
                selected.insert(id.clone(), SelectedBy::All);
            }
        }
        DepMode::List => {
            if deps.explicit.is_empty() {
                return Err("--deps list requires at least one --dep <name[@version]>".to_string());
            }
            for raw_spec in &deps.explicit {
                let spec = raw_spec.trim();
                if spec.is_empty() {
                    return Err("--dep spec must not be empty".to_string());
                }
                let mut matches: Vec<&PackageInfo> = reachable
                    .iter()
                    .filter(|id| id.as_str() != root_id)
                    .filter_map(|id| graph.packages.get(id))
                    .filter(|package| package_matches_spec(package, spec))
                    .collect();
                matches.sort_by(|a, b| {
                    a.name
                        .cmp(&b.name)
                        .then_with(|| a.version.cmp(&b.version))
                        .then_with(|| a.id.cmp(&b.id))
                });
                if matches.is_empty() {
                    if package_matches_spec(root, spec) {
                        return Err(format!(
                            "--dep {spec:?} refers to the root package; the root crate is always included"
                        ));
                    }
                    let mut available: Vec<String> = reachable
                        .iter()
                        .filter(|id| id.as_str() != root_id)
                        .filter_map(|id| graph.packages.get(id))
                        .map(PackageInfo::label)
                        .collect();
                    available.sort();
                    return Err(format!(
                        "--dep {spec:?} did not match any package reachable from the root via normal dependency edges; available: {}",
                        if available.is_empty() {
                            "<none>".to_string()
                        } else {
                            available.join(", ")
                        }
                    ));
                }
                if matches.len() > 1 {
                    return Err(format!(
                        "--dep {spec:?} is ambiguous; candidates: {} (use name@version or a full package id)",
                        matches
                            .iter()
                            .map(|package| format!("{} [{}]", package.label(), package.id))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                let package = matches[0];
                if package.crate_name.is_none() {
                    return Err(format!(
                        "--dep {spec:?} matched {} which has no library or proc-macro target to document",
                        package.label()
                    ));
                }
                selected.insert(package.id.clone(), SelectedBy::Explicit);
            }
        }
    }

    let mut crates: Vec<SelectedCrate> = selected
        .into_iter()
        .map(|(package_id, selected_by)| SelectedCrate {
            package_id,
            selected_by,
        })
        .collect();
    crates.sort_by(|a, b| {
        let pa = graph.packages.get(&a.package_id);
        let pb = graph.packages.get(&b.package_id);
        match (pa, pb) {
            (Some(pa), Some(pb)) => pa
                .name
                .cmp(&pb.name)
                .then_with(|| pa.version.cmp(&pb.version))
                .then_with(|| pa.id.cmp(&pb.id)),
            _ => a.package_id.cmp(&b.package_id),
        }
    });
    Ok(Selection {
        root_id: root_id.to_string(),
        crates,
        warnings,
    })
}

/// Resolve an external crate name discovered from rustdoc re-exports against
/// the packages reachable from the root through normal dependency edges.
///
/// Matching is by library/proc-macro crate name, excluding the root and the
/// crate that carried the re-export. Returns `Ok(None)` when no package matches
/// and an ambiguity error when multiple versions/packages match.
pub fn resolve_reexport_dependency(
    graph: &MetadataGraph,
    reachable: &BTreeSet<String>,
    root_id: &str,
    source_id: &str,
    crate_name: &str,
) -> Result<Option<String>, String> {
    if is_sysroot_crate(crate_name) {
        return Ok(None);
    }
    let mut matches: Vec<&PackageInfo> = reachable
        .iter()
        .filter(|id| id.as_str() != root_id && id.as_str() != source_id)
        .filter_map(|id| graph.packages.get(id))
        .filter(|package| {
            !is_sysroot_crate(&package.name)
                && !package.crate_name.as_deref().is_some_and(is_sysroot_crate)
                && package.crate_name.as_deref() == Some(crate_name)
        })
        .collect();
    matches.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.version.cmp(&b.version))
            .then_with(|| a.id.cmp(&b.id))
    });
    match matches.len() {
        0 => Ok(None),
        1 => Ok(Some(matches[0].id.clone())),
        _ => Err(format!(
            "re-exported dependency {crate_name:?} is ambiguous; candidates: {} (use --deps list --dep {crate_name}@<version> or a full package id)",
            matches
                .iter()
                .map(|package| format!("{} [{}]", package.label(), package.id))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Run `--deps auto` discovery as a breadth-first traversal over rustdoc
/// re-export names.
///
/// `inspect` is called once per selected package (root first) with the package
/// id and selection reason, and returns the external crate names re-exported by
/// that package. Newly discovered packages are matched against the root's
/// reachable normal dependency graph and queued until the closure is complete.
/// Cycles/repeated names are ignored through the selected set.
pub fn discover_auto_selection<F>(
    graph: &MetadataGraph,
    root_id: &str,
    mut inspect: F,
) -> Result<Selection, String>
where
    F: FnMut(&str, SelectedBy) -> Result<Vec<String>, String>,
{
    let root = graph
        .packages
        .get(root_id)
        .ok_or_else(|| format!("root package {root_id} is missing from cargo metadata"))?;
    root.crate_name()?;
    if !graph.nodes.contains_key(root_id) {
        return Err(format!(
            "root package {} is missing from cargo resolve graph",
            root.label()
        ));
    }
    let reachable = graph.reachable(root_id);
    let mut warnings = Vec::new();
    let mut selected: BTreeMap<String, SelectedBy> = BTreeMap::new();
    selected.insert(root_id.to_string(), SelectedBy::Root);
    let mut queue = VecDeque::new();
    queue.push_back(root_id.to_string());

    while let Some(package_id) = queue.pop_front() {
        let selected_by = selected[&package_id];
        let package = graph.packages.get(&package_id).ok_or_else(|| {
            format!("auto-discovered package {package_id} is missing from cargo metadata")
        })?;
        let crate_name = package.crate_name()?.to_string();
        let source_label = format!("{crate_name}@{}", package.version);
        let reexports = inspect(&package_id, selected_by)?;
        let mut seen_names = BTreeSet::new();
        for name in reexports {
            if !seen_names.insert(name.clone()) {
                continue;
            }
            if is_sysroot_crate(&name) {
                continue;
            }
            match resolve_reexport_dependency(graph, &reachable, root_id, &package_id, &name)
                .map_err(|error| {
                    format!("{error} (while resolving re-exports of {source_label})")
                })?
            {
                Some(dep_id) => {
                    if selected.contains_key(&dep_id) {
                        continue;
                    }
                    selected.insert(dep_id.clone(), SelectedBy::Auto);
                    queue.push_back(dep_id);
                }
                None => warnings.push(format!(
                    "auto dependency {name:?} re-exported by {source_label} did not match any reachable normal dependency package; skipping (use --deps list --dep {name}@<version> or --deps all to include it)"
                )),
            }
        }
    }

    let mut crates: Vec<SelectedCrate> = selected
        .into_iter()
        .map(|(package_id, selected_by)| SelectedCrate {
            package_id,
            selected_by,
        })
        .collect();
    crates.sort_by(|a, b| {
        let pa = graph.packages.get(&a.package_id);
        let pb = graph.packages.get(&b.package_id);
        match (pa, pb) {
            (Some(pa), Some(pb)) => pa
                .name
                .cmp(&pb.name)
                .then_with(|| pa.version.cmp(&pb.version))
                .then_with(|| pa.id.cmp(&pb.id)),
            _ => a.package_id.cmp(&b.package_id),
        }
    });
    Ok(Selection {
        root_id: root_id.to_string(),
        crates,
        warnings,
    })
}

pub fn assign_crate_keys(
    graph: &MetadataGraph,
    selection: &Selection,
    existing: Option<&Manifest>,
) -> Result<BTreeMap<String, String>, String> {
    let mut groups: HashMap<(String, String), usize> = HashMap::new();
    let mut crate_names: HashMap<&str, String> = HashMap::new();
    for selected in &selection.crates {
        let package = graph
            .packages
            .get(&selected.package_id)
            .ok_or_else(|| format!("selected package {} is missing", selected.package_id))?;
        let crate_name = package.crate_name()?.to_string();
        *groups
            .entry((crate_name.clone(), package.version.clone()))
            .or_default() += 1;
        crate_names.insert(selected.package_id.as_str(), crate_name);
    }

    let mut keys = BTreeMap::new();
    let mut used: HashMap<String, String> = HashMap::new();
    for selected in &selection.crates {
        let package = &graph.packages[&selected.package_id];
        let crate_name = &crate_names[selected.package_id.as_str()];
        let base = format!("{crate_name}@{}", package.version);
        let mut key = if groups[&(crate_name.clone(), package.version.clone())] > 1 {
            format!("{base}+{}", package_id_hash8(&package.id))
        } else {
            base.clone()
        };
        if let Some(existing) = existing
            && let Some(entry) = existing.crates.get(&key)
            && entry.package_id != package.id
        {
            let suffixed = format!("{base}+{}", package_id_hash8(&package.id));
            if suffixed != key {
                key = suffixed;
            }
            if let Some(entry) = existing.crates.get(&key)
                && entry.package_id != package.id
            {
                return Err(format!(
                    "cannot assign a unique crate_key for {}: key {key} is already used by {}",
                    package.label(),
                    entry.package_id
                ));
            }
        }
        if let Some(previous) = used.insert(key.clone(), package.id.clone())
            && previous != package.id
        {
            return Err(format!(
                "crate_key collision for {key}: {} and {previous}",
                package.id
            ));
        }
        keys.insert(package.id.clone(), key);
    }
    Ok(keys)
}

fn package_id_hash8(package_id: &str) -> String {
    let full = sha256_hex(package_id.as_bytes());
    full[..8].to_string()
}

pub fn resolve_host_triple(toolchain: Option<&str>) -> Result<String, String> {
    let mut command = Command::new("rustc");
    command.arg("-vV");
    if let Some(toolchain) = toolchain {
        command.env("RUSTUP_TOOLCHAIN", toolchain);
    }
    let output = command
        .output()
        .map_err(|error| format!("failed to run rustc -vV: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "rustc -vV failed: {}\n{}",
            output.status,
            summarize_output(&output)
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .find_map(|line| {
            line.strip_prefix("host: ")
                .map(|host| host.trim().to_string())
        })
        .filter(|host| !host.is_empty())
        .ok_or_else(|| format!("could not parse host triple from rustc -vV:\n{stdout}"))
}

pub fn rustdoc_info(rustdoc: Option<&str>, toolchain: Option<&str>) -> Result<RustdocInfo, String> {
    let program = rustdoc.unwrap_or("rustdoc").to_string();
    let mut command = Command::new(&program);
    command.arg("--version");
    if let Some(toolchain) = toolchain {
        command.env("RUSTUP_TOOLCHAIN", toolchain);
    }
    let output = command
        .output()
        .map_err(|error| format!("failed to run {program} --version: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "{program} --version failed: {}\n{}",
            output.status,
            summarize_output(&output)
        ));
    }
    let version = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if version.is_empty() {
        return Err(format!(
            "{program} --version returned an empty version string"
        ));
    }
    Ok(RustdocInfo { program, version })
}

fn toml_basic_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            ch if ch.is_control() => {
                let _ = write!(out, "\\u{:04X}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

struct TempLock {
    dir: PathBuf,
    path: PathBuf,
}

impl TempLock {
    fn cleanup(self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn prepare_external_lock(target_dir: &Path, workspace_root: &Path) -> Result<TempLock, String> {
    fs::create_dir_all(target_dir).map_err(|error| format!("{}: {error}", target_dir.display()))?;
    let dir = loop {
        let id = TEMP_LOCK_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = target_dir.join(format!(".rustdoctor-lock-{}-{id}", std::process::id()));
        match fs::create_dir(&candidate) {
            Ok(()) => break candidate,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "failed to create isolated Cargo.lock directory {}: {error}",
                    candidate.display()
                ));
            }
        }
    };
    let path = dir.join("Cargo.lock");
    let workspace_lock = workspace_root.join("Cargo.lock");
    let prepared = match fs::copy(&workspace_lock, &path) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::write(&path, b"").map_err(|error| error.to_string())
        }
        Err(error) => Err(format!("{}: {error}", workspace_lock.display())),
    };
    if let Err(error) = prepared {
        let _ = fs::remove_dir_all(&dir);
        return Err(format!(
            "failed to prepare isolated Cargo.lock from {}: {error}",
            workspace_lock.display()
        ));
    }
    Ok(TempLock { dir, path })
}

fn run_cargo_rustdoc(
    request: &RustdocGenerateRequest<'_>,
    temp_lock: Option<&TempLock>,
) -> Result<Output, String> {
    let mut command = Command::new("cargo");
    if let Some(toolchain) = request.toolchain {
        command.arg(format!("+{toolchain}"));
    }
    command.arg("rustdoc");
    if request.is_workspace_member {
        command
            .arg("--manifest-path")
            .arg(request.manifest_path)
            .arg("-p")
            .arg(request.package_id);
    } else {
        command
            .arg("--manifest-path")
            .arg(request.package_manifest_path);
    }
    command
        .arg("--lib")
        .arg("--target")
        .arg(request.target_triple)
        .arg("--target-dir")
        .arg(request.target_dir);
    for config in request.cargo_config {
        command.arg("--config").arg(config);
    }
    match request.feature_mode {
        FeatureMode::Root {
            features,
            all_features,
            no_default_features,
        } => {
            if no_default_features {
                command.arg("--no-default-features");
            }
            if all_features {
                command.arg("--all-features");
            }
            if !features.is_empty() {
                command.arg("--features").arg(features.join(","));
            }
        }
        FeatureMode::Resolved(features) => {
            command.arg("--no-default-features");
            if !features.is_empty() {
                command.arg("--features").arg(features.join(","));
            }
        }
    }
    if let Some(lock) = temp_lock {
        let config = format!(
            "resolver.lockfile-path={}",
            toml_basic_string(&lock.path.to_string_lossy())
        );
        command
            .arg("--config")
            .arg(config)
            .arg("-Z")
            .arg("avoid-dev-deps");
    }
    command
        .arg("-Z")
        .arg("unstable-options")
        .arg("--output-format")
        .arg("json");
    command.env_remove("RUSTDOCTOR_TRANSLATIONS");
    if !request.cargo_config.is_empty() {
        command.env("CARGO_NET_OFFLINE", "true");
    }
    if let Some(rustdoc) = request.rustdoc {
        command.env("RUSTDOC", rustdoc);
    }
    command.output().map_err(|error| {
        format!(
            "failed to run cargo rustdoc for {}@{}: {error}",
            request.crate_name, request.version
        )
    })
}

fn rustdoc_json_candidates(
    target_dir: &Path,
    target_triple: &str,
    crate_name: &str,
) -> Vec<PathBuf> {
    let file = format!("{crate_name}.json");
    vec![
        target_dir.join(target_triple).join("doc").join(&file),
        // Proc-macro crates are documented for the host and Cargo places their
        // rustdoc output directly under `<target-dir>/doc` even when `--target`
        // is passed.
        target_dir.join("doc").join(file),
    ]
}

pub fn generate_rustdoc_json(request: &RustdocGenerateRequest<'_>) -> Result<Crate, String> {
    let json_candidates = rustdoc_json_candidates(
        request.target_dir,
        request.target_triple,
        request.crate_name,
    );
    for candidate in &json_candidates {
        if candidate.exists() {
            fs::remove_file(candidate).map_err(|error| {
                format!(
                    "failed to remove stale rustdoc JSON {}: {error}",
                    candidate.display()
                )
            })?;
        }
    }

    // Packages outside the workspace reject feature flags under the root manifest
    // with `-p`, so document them from their own manifest with an isolated copy of
    // the workspace lockfile (and without resolving their dev-dependencies).
    let temp_lock = if request.is_workspace_member {
        None
    } else {
        Some(prepare_external_lock(
            request.target_dir,
            request.workspace_root,
        )?)
    };
    let output = run_cargo_rustdoc(request, temp_lock.as_ref());
    if let Some(lock) = temp_lock {
        lock.cleanup();
    }
    let output = output?;
    if !output.status.success() {
        return Err(format!(
            "cargo rustdoc failed for {}@{} ({}): {}\n{}",
            request.crate_name,
            request.version,
            request.package_id,
            output.status,
            summarize_output(&output)
        ));
    }
    let Some(json_path) = json_candidates.iter().find(|path| path.is_file()) else {
        return Err(format!(
            "cargo rustdoc succeeded for {}@{} but did not produce {} (or host-output fallback {})",
            request.crate_name,
            request.version,
            json_candidates[0].display(),
            json_candidates[1].display()
        ));
    };
    let bytes = fs::read(json_path).map_err(|error| format!("{}: {error}", json_path.display()))?;
    let krate: Crate = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{}: invalid rustdoc JSON: {error}", json_path.display()))?;
    let actual_version = krate.crate_version.as_deref();
    if actual_version != Some(request.version) {
        return Err(format!(
            "rustdoc JSON for {}@{} has crate_version {:?}, expected {:?}",
            request.crate_name, request.version, actual_version, request.version
        ));
    }
    let actual_root = root_crate_name(&krate);
    if actual_root != request.crate_name {
        return Err(format!(
            "rustdoc JSON for {}@{} has root crate name {:?}, expected {:?}",
            request.crate_name, request.version, actual_root, request.crate_name
        ));
    }
    Ok(krate)
}

pub fn compute_doc_fingerprint(input: &DocFingerprintInput<'_>) -> Result<String, String> {
    let mut hasher = Sha256::new();
    feed_str(&mut hasher, FINGERPRINT_DOMAIN);
    feed_str(&mut hasher, input.package_id);
    feed_str(&mut hasher, input.source.unwrap_or(""));
    feed_str(&mut hasher, input.checksum.unwrap_or(""));
    let mut features = input.resolved_features.to_vec();
    features.sort();
    features.dedup();
    feed_u64(&mut hasher, features.len() as u64);
    for feature in &features {
        feed_str(&mut hasher, feature);
    }
    feed_str(&mut hasher, input.target_triple);
    feed_str(&mut hasher, input.rustdoc_id);
    feed_str(&mut hasher, GENERATION_ARGS);
    match input.source_root {
        Some(root) => {
            feed_str(&mut hasher, "source-dir");
            let digest = directory_digest(root)?;
            feed_str(&mut hasher, &digest);
        }
        None => feed_str(&mut hasher, "no-source-dir"),
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(format!("sha256:{hex}"))
}

fn feed_u64(hasher: &mut Sha256, value: u64) {
    hasher.update(value.to_le_bytes());
}

fn feed_str(hasher: &mut Sha256, value: &str) {
    feed_u64(hasher, value.len() as u64);
    hasher.update(value.as_bytes());
}

pub fn directory_digest(root: &Path) -> Result<String, String> {
    if !root.is_dir() {
        return Err(format!("source root {} is not a directory", root.display()));
    }
    let mut hasher = Sha256::new();
    feed_str(&mut hasher, "rustdoctor-source-tree-v1");
    visit_dir(root, "", &mut hasher)?;
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

fn visit_dir(dir: &Path, prefix: &str, hasher: &mut Sha256) -> Result<(), String> {
    let read_dir = fs::read_dir(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let mut entries = Vec::new();
    for entry in read_dir {
        let entry = entry.map_err(|error| format!("{}: {error}", dir.display()))?;
        entries.push(entry);
    }
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let name_lossy = name.to_string_lossy();
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|error| format!("{}: {error}", path.display()))?;
        if file_type.is_dir() && EXCLUDED_DIRS.contains(&name_lossy.as_ref()) {
            continue;
        }
        let relative = if prefix.is_empty() {
            name_lossy.to_string()
        } else {
            format!("{prefix}/{name_lossy}")
        };
        if file_type.is_dir() {
            feed_str(hasher, "D");
            feed_str(hasher, &relative);
            visit_dir(&path, &relative, hasher)?;
        } else if file_type.is_symlink() {
            let target =
                fs::read_link(&path).map_err(|error| format!("{}: {error}", path.display()))?;
            feed_str(hasher, "L");
            feed_str(hasher, &relative);
            feed_str(hasher, &target.to_string_lossy().replace('\\', "/"));
        } else if file_type.is_file() {
            let metadata =
                fs::metadata(&path).map_err(|error| format!("{}: {error}", path.display()))?;
            feed_str(hasher, "F");
            feed_str(hasher, &relative);
            feed_u64(hasher, metadata.len());
            let mut file =
                File::open(&path).map_err(|error| format!("{}: {error}", path.display()))?;
            let mut buffer = [0u8; 65536];
            loop {
                let read = file
                    .read(&mut buffer)
                    .map_err(|error| format!("{}: {error}", path.display()))?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
            }
        } else {
            feed_str(hasher, "O");
            feed_str(hasher, &relative);
        }
    }
    Ok(())
}

pub fn summarize_output(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut combined = String::new();
    if !stderr.trim().is_empty() {
        combined.push_str(stderr.trim_end());
    }
    if !stdout.trim().is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(stdout.trim_end());
    }
    if combined.trim().is_empty() {
        return "<no output>".to_string();
    }
    const LIMIT: usize = 4000;
    if combined.chars().count() <= LIMIT {
        return combined;
    }
    let tail: String = combined
        .chars()
        .rev()
        .take(LIMIT)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("...{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest_with_dep_key(key: &str, package_id: &str) -> Manifest {
        use crate::project::{CrateEntry, CrateRole, MANIFEST_FORMAT_VERSION, TargetConfig};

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
            crates: BTreeMap::from([
                (
                    "root@0.1.0".to_string(),
                    CrateEntry {
                        dir: "root@0.1.0".to_string(),
                        role: CrateRole::Root,
                        active: true,
                        selected_by: SelectedBy::Root,
                        package_id: "path+file:///tmp/root#root@0.1.0".to_string(),
                        package_name: "root".to_string(),
                        crate_name: "root".to_string(),
                        version: "0.1.0".to_string(),
                        source: None,
                        resolved_features: Vec::new(),
                        target_triple: "x86_64-unknown-linux-gnu".to_string(),
                        rustdoc_version: "rustdoc test".to_string(),
                        doc_fingerprint: crate::hash::source_hash("fp"),
                        reexport_crates: Vec::new(),
                    },
                ),
                (
                    key.to_string(),
                    CrateEntry {
                        dir: key.to_string(),
                        role: CrateRole::Dep,
                        active: false,
                        selected_by: SelectedBy::All,
                        package_id: package_id.to_string(),
                        package_name: "dep".to_string(),
                        crate_name: "dep".to_string(),
                        version: "1.0.0".to_string(),
                        source: Some("registry+test".to_string()),
                        resolved_features: Vec::new(),
                        target_triple: "x86_64-unknown-linux-gnu".to_string(),
                        rustdoc_version: "rustdoc test".to_string(),
                        doc_fingerprint: crate::hash::source_hash("fp"),
                        reexport_crates: Vec::new(),
                    },
                ),
            ]),
        }
    }

    fn fixture_metadata() -> &'static str {
        r#"{
            "packages": [
                {"id":"path+root#root@0.1.0","name":"root","version":"0.1.0","source":null,"manifest_path":"/tmp/root/Cargo.toml","targets":[{"name":"root","kind":["lib"]},{"name":"root-bin","kind":["bin"]}]},
                {"id":"registry+test#lib-helper@1.0.0","name":"lib-helper","version":"1.0.0","source":"registry+test","manifest_path":"/tmp/lib-helper/Cargo.toml","targets":[{"name":"lib_helper","kind":["lib"]}]},
                {"id":"registry+test#dev-only@1.0.0","name":"dev-only","version":"1.0.0","source":"registry+test","manifest_path":"/tmp/dev-only/Cargo.toml","targets":[{"name":"dev_only","kind":["lib"]}]},
                {"id":"registry+test#build-helper@1.0.0","name":"build-helper","version":"1.0.0","source":"registry+test","manifest_path":"/tmp/build-helper/Cargo.toml","targets":[{"name":"build_helper","kind":["lib"]}]},
                {"id":"registry+test#transitive@1.0.0","name":"transitive","version":"1.0.0","source":"registry+test","manifest_path":"/tmp/transitive/Cargo.toml","targets":[{"name":"transitive","kind":["lib"]}]},
                {"id":"registry+test#binonly@1.0.0","name":"binonly","version":"1.0.0","source":"registry+test","manifest_path":"/tmp/binonly/Cargo.toml","targets":[{"name":"binonly","kind":["bin"]}]},
                {"id":"registry+test#multi@1.0.0","name":"multi","version":"1.0.0","source":"registry+test","manifest_path":"/tmp/multi1/Cargo.toml","targets":[{"name":"multi","kind":["lib"]}]},
                {"id":"path+other#multi@1.0.0","name":"multi","version":"1.0.0","source":"path+other","manifest_path":"/tmp/multi2/Cargo.toml","targets":[{"name":"multi","kind":["lib"]}]}
            ],
            "resolve": {
                "nodes": [
                    {"id":"path+root#root@0.1.0","features":["default"],"deps":[
                        {"pkg":"registry+test#lib-helper@1.0.0","dep_kinds":[{"kind":null,"target":null}]},
                        {"pkg":"registry+test#dev-only@1.0.0","dep_kinds":[{"kind":"dev","target":null}]},
                        {"pkg":"registry+test#build-helper@1.0.0","dep_kinds":[{"kind":"build","target":null}]},
                        {"pkg":"registry+test#binonly@1.0.0","dep_kinds":[{"kind":null,"target":null}]},
                        {"pkg":"registry+test#multi@1.0.0","dep_kinds":[{"kind":null,"target":null}]},
                        {"pkg":"path+other#multi@1.0.0","dep_kinds":[{"kind":null,"target":null}]}
                    ]},
                    {"id":"registry+test#lib-helper@1.0.0","features":["alloc","alloc","default"],"deps":[
                        {"pkg":"registry+test#transitive@1.0.0","dep_kinds":[{"kind":null,"target":null}]}
                    ]},
                    {"id":"registry+test#dev-only@1.0.0","features":[],"deps":[]},
                    {"id":"registry+test#build-helper@1.0.0","features":[],"deps":[]},
                    {"id":"registry+test#transitive@1.0.0","features":[],"deps":[]},
                    {"id":"registry+test#binonly@1.0.0","features":[],"deps":[]},
                    {"id":"registry+test#multi@1.0.0","features":[],"deps":[]},
                    {"id":"path+other#multi@1.0.0","features":[],"deps":[]}
                ]
            },
            "workspace_members":["path+root#root@0.1.0"],
            "workspace_root":"/tmp"
        }"#
    }

    fn parsed_fixture() -> MetadataGraph {
        parse_metadata(fixture_metadata().as_bytes()).unwrap()
    }

    fn ids(selection: &Selection) -> Vec<(String, SelectedBy)> {
        selection
            .crates
            .iter()
            .map(|crate_| (crate_.package_id.clone(), crate_.selected_by))
            .collect()
    }

    #[test]
    fn lock_checksum_parser_reads_registry_packages() {
        let content = r#"
version = 4

[[package]]
name = "path-crate"
version = "0.1.0"

[[package]]
name = "registry-crate"
version = "1.2.3"
source = "registry+test"
checksum = "abcdef0123456789"

[[package]]
name = "no-checksum"
version = "0.2.0"
source = "git+https://example.invalid/repo"
"#;
        let checksums = parse_lock_checksums(content);
        assert_eq!(
            checksums.get(&(
                "registry-crate".to_string(),
                "1.2.3".to_string(),
                Some("registry+test".to_string())
            )),
            Some(&"abcdef0123456789".to_string())
        );
        assert_eq!(checksums.len(), 1);
    }

    #[test]
    fn metadata_parser_filters_dev_and_build_edges_and_sorts_features() {
        let graph = parsed_fixture();
        let root_node = &graph.nodes["path+root#root@0.1.0"];
        assert_eq!(
            root_node.normal_deps,
            vec![
                "path+other#multi@1.0.0",
                "registry+test#binonly@1.0.0",
                "registry+test#lib-helper@1.0.0",
                "registry+test#multi@1.0.0",
            ]
        );
        let helper = &graph.nodes["registry+test#lib-helper@1.0.0"];
        assert_eq!(helper.features, vec!["alloc", "default"]);
        assert_eq!(
            helper.normal_deps,
            vec!["registry+test#transitive@1.0.0".to_string()]
        );
        let helper_pkg = &graph.packages["registry+test#lib-helper@1.0.0"];
        assert_eq!(helper_pkg.crate_name.as_deref(), Some("lib_helper"));
    }

    #[test]
    fn find_root_package_handles_unique_ambiguous_and_missing_specs() {
        let graph = parsed_fixture();
        assert_eq!(
            find_root_package(&graph, "root").unwrap(),
            "path+root#root@0.1.0"
        );
        assert_eq!(
            find_root_package(&graph, "root@0.1.0").unwrap(),
            "path+root#root@0.1.0"
        );
        let ambiguous = find_root_package(&graph, "multi").unwrap_err();
        assert!(ambiguous.contains("ambiguous"), "{ambiguous}");
        assert!(ambiguous.contains("1.0.0"), "{ambiguous}");
        assert!(find_root_package(&graph, "multi@1.0.0").is_err());
        let missing = find_root_package(&graph, "nope").unwrap_err();
        assert!(missing.contains("did not match"), "{missing}");
        assert!(missing.contains("root@0.1.0"), "{missing}");
        assert!(find_root_package(&graph, "binonly").is_err());
    }

    #[test]
    fn none_all_and_list_selection_rules() {
        let graph = parsed_fixture();
        let root = "path+root#root@0.1.0";

        let none = select_packages(
            &graph,
            root,
            &DepsConfig {
                mode: DepMode::None,
                explicit: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(none.crates.len(), 1);
        assert_eq!(none.crates[0].package_id, root);

        let all = select_packages(
            &graph,
            root,
            &DepsConfig {
                mode: DepMode::All,
                explicit: Vec::new(),
            },
        )
        .unwrap();
        let all_ids = ids(&all);
        assert_eq!(all_ids.len(), 5);
        assert!(
            all_ids.iter().any(|(id, by)| {
                id == "registry+test#lib-helper@1.0.0" && *by == SelectedBy::All
            })
        );
        assert!(
            all_ids
                .iter()
                .any(|(id, _)| id == "registry+test#transitive@1.0.0")
        );
        assert!(
            !all_ids
                .iter()
                .any(|(id, _)| id == "registry+test#dev-only@1.0.0")
        );
        assert!(
            !all_ids
                .iter()
                .any(|(id, _)| id == "registry+test#build-helper@1.0.0")
        );
        assert!(
            !all_ids
                .iter()
                .any(|(id, _)| id == "registry+test#binonly@1.0.0")
        );
        assert!(
            all.warnings
                .iter()
                .any(|warning| warning.contains("binonly"))
        );

        let list = select_packages(
            &graph,
            root,
            &DepsConfig {
                mode: DepMode::List,
                explicit: vec!["lib-helper@1.0.0".to_string()],
            },
        )
        .unwrap();
        assert_eq!(list.crates.len(), 2);
        let listed = list
            .crates
            .iter()
            .find(|crate_| crate_.package_id == "registry+test#lib-helper@1.0.0")
            .unwrap();
        assert_eq!(listed.selected_by, SelectedBy::Explicit);
        // list does not pull in transitive dependencies of the listed crate
        assert!(
            !ids(&list)
                .iter()
                .any(|(id, _)| id == "registry+test#transitive@1.0.0")
        );

        let missing = select_packages(
            &graph,
            root,
            &DepsConfig {
                mode: DepMode::List,
                explicit: vec!["dev-only".to_string()],
            },
        )
        .unwrap_err();
        assert!(missing.contains("did not match"), "{missing}");

        let ambiguous = select_packages(
            &graph,
            root,
            &DepsConfig {
                mode: DepMode::List,
                explicit: vec!["multi".to_string()],
            },
        )
        .unwrap_err();
        assert!(ambiguous.contains("ambiguous"), "{ambiguous}");

        let auto = select_packages(
            &graph,
            root,
            &DepsConfig {
                mode: DepMode::Auto,
                explicit: Vec::new(),
            },
        )
        .unwrap_err();
        assert!(auto.contains("auto discovery"), "{auto}");
    }

    #[test]
    fn crate_keys_suffix_only_when_name_and_version_collide() {
        let graph = parsed_fixture();
        let root = "path+root#root@0.1.0";
        let ambiguous = select_packages(
            &graph,
            root,
            &DepsConfig {
                mode: DepMode::List,
                explicit: vec!["multi@1.0.0".to_string()],
            },
        )
        .unwrap_err();
        assert!(ambiguous.contains("ambiguous"), "{ambiguous}");

        // Build a colliding selection directly to exercise key assignment.
        let selection = Selection {
            root_id: root.to_string(),
            crates: vec![
                SelectedCrate {
                    package_id: "registry+test#multi@1.0.0".to_string(),
                    selected_by: SelectedBy::Explicit,
                },
                SelectedCrate {
                    package_id: "path+other#multi@1.0.0".to_string(),
                    selected_by: SelectedBy::Explicit,
                },
            ],
            warnings: Vec::new(),
        };
        let keys = assign_crate_keys(&graph, &selection, None).unwrap();
        let key_one = &keys["registry+test#multi@1.0.0"];
        let key_two = &keys["path+other#multi@1.0.0"];
        assert_ne!(key_one, key_two);
        assert!(key_one.starts_with("multi@1.0.0+"), "{key_one}");
        assert_eq!(key_one.len(), "multi@1.0.0+".len() + 8);
        assert_eq!(key_two.len(), "multi@1.0.0+".len() + 8);

        let existing = manifest_with_dep_key("dep@1.0.0", "registry+test#other-dep@1.0.0");
        let non_colliding = Selection {
            root_id: root.to_string(),
            crates: vec![SelectedCrate {
                package_id: "registry+test#lib-helper@1.0.0".to_string(),
                selected_by: SelectedBy::All,
            }],
            warnings: Vec::new(),
        };
        let keys = assign_crate_keys(&graph, &non_colliding, Some(&existing)).unwrap();
        assert_eq!(keys["registry+test#lib-helper@1.0.0"], "lib_helper@1.0.0");

        let colliding_existing =
            manifest_with_dep_key("lib_helper@1.0.0", "registry+test#other-dep@1.0.0");
        let keys = assign_crate_keys(&graph, &non_colliding, Some(&colliding_existing)).unwrap();
        let key = &keys["registry+test#lib-helper@1.0.0"];
        assert_ne!(key, "lib_helper@1.0.0");
        assert!(key.starts_with("lib_helper@1.0.0+"), "{key}");
    }

    #[test]
    fn fingerprint_tracks_features_source_and_excludes_target_dirs() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/lib.rs"), "/// docs\npub fn f() {}\n").unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(root.join("target/junk"), "ignored").unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".git/HEAD"), "ignored").unwrap();

        let features = vec!["alloc".to_string(), "std".to_string()];
        let base = compute_doc_fingerprint(&DocFingerprintInput {
            package_id: "path+file:///tmp/demo#0.1.0",
            source: None,
            checksum: None,
            source_root: Some(root),
            resolved_features: &features,
            target_triple: "x86_64-unknown-linux-gnu",
            rustdoc_id: "rustdoc|rustdoc 1.0.0",
        })
        .unwrap();
        assert!(base.starts_with("sha256:"));
        let repeated = compute_doc_fingerprint(&DocFingerprintInput {
            package_id: "path+file:///tmp/demo#0.1.0",
            source: None,
            checksum: None,
            source_root: Some(root),
            resolved_features: &features,
            target_triple: "x86_64-unknown-linux-gnu",
            rustdoc_id: "rustdoc|rustdoc 1.0.0",
        })
        .unwrap();
        assert_eq!(base, repeated);

        fs::write(root.join("target/junk"), "still ignored").unwrap();
        fs::create_dir_all(root.join(".git/objects")).unwrap();
        fs::write(root.join(".git/objects/x"), "ignored").unwrap();
        let after_ignored = compute_doc_fingerprint(&DocFingerprintInput {
            package_id: "path+file:///tmp/demo#0.1.0",
            source: None,
            checksum: None,
            source_root: Some(root),
            resolved_features: &features,
            target_triple: "x86_64-unknown-linux-gnu",
            rustdoc_id: "rustdoc|rustdoc 1.0.0",
        })
        .unwrap();
        assert_eq!(base, after_ignored);

        fs::write(root.join("src/lib.rs"), "/// changed\npub fn f() {}\n").unwrap();
        let changed_source = compute_doc_fingerprint(&DocFingerprintInput {
            package_id: "path+file:///tmp/demo#0.1.0",
            source: None,
            checksum: None,
            source_root: Some(root),
            resolved_features: &features,
            target_triple: "x86_64-unknown-linux-gnu",
            rustdoc_id: "rustdoc|rustdoc 1.0.0",
        })
        .unwrap();
        assert_ne!(base, changed_source);

        let reordered = vec!["std".to_string(), "alloc".to_string()];
        let same_features = compute_doc_fingerprint(&DocFingerprintInput {
            package_id: "path+file:///tmp/demo#0.1.0",
            source: None,
            checksum: None,
            source_root: Some(root),
            resolved_features: &reordered,
            target_triple: "x86_64-unknown-linux-gnu",
            rustdoc_id: "rustdoc|rustdoc 1.0.0",
        })
        .unwrap();
        assert_eq!(changed_source, same_features);

        let changed_features = vec!["std".to_string()];
        let with_feature_change = compute_doc_fingerprint(&DocFingerprintInput {
            package_id: "path+file:///tmp/demo#0.1.0",
            source: None,
            checksum: None,
            source_root: Some(root),
            resolved_features: &changed_features,
            target_triple: "x86_64-unknown-linux-gnu",
            rustdoc_id: "rustdoc|rustdoc 1.0.0",
        })
        .unwrap();
        assert_ne!(changed_source, with_feature_change);

        let changed_target = compute_doc_fingerprint(&DocFingerprintInput {
            package_id: "path+file:///tmp/demo#0.1.0",
            source: None,
            checksum: None,
            source_root: Some(root),
            resolved_features: &features,
            target_triple: "aarch64-unknown-linux-gnu",
            rustdoc_id: "rustdoc|rustdoc 1.0.0",
        })
        .unwrap();
        assert_ne!(changed_source, changed_target);

        let changed_rustdoc = compute_doc_fingerprint(&DocFingerprintInput {
            package_id: "path+file:///tmp/demo#0.1.0",
            source: None,
            checksum: None,
            source_root: Some(root),
            resolved_features: &features,
            target_triple: "x86_64-unknown-linux-gnu",
            rustdoc_id: "rustdoc|rustdoc 1.0.1",
        })
        .unwrap();
        assert_ne!(changed_source, changed_rustdoc);
    }

    #[test]
    fn fingerprint_uses_registry_checksum_not_directory_hash() {
        let first = compute_doc_fingerprint(&DocFingerprintInput {
            package_id: "registry+test#dep@1.0.0",
            source: Some("registry+test"),
            checksum: Some("aaa"),
            source_root: None,
            resolved_features: &[],
            target_triple: "x86_64-unknown-linux-gnu",
            rustdoc_id: "rustdoc|rustdoc 1.0.0",
        })
        .unwrap();
        let same = compute_doc_fingerprint(&DocFingerprintInput {
            package_id: "registry+test#dep@1.0.0",
            source: Some("registry+test"),
            checksum: Some("aaa"),
            source_root: None,
            resolved_features: &[],
            target_triple: "x86_64-unknown-linux-gnu",
            rustdoc_id: "rustdoc|rustdoc 1.0.0",
        })
        .unwrap();
        assert_eq!(first, same);
        let changed = compute_doc_fingerprint(&DocFingerprintInput {
            package_id: "registry+test#dep@1.0.0",
            source: Some("registry+test"),
            checksum: Some("bbb"),
            source_root: None,
            resolved_features: &[],
            target_triple: "x86_64-unknown-linux-gnu",
            rustdoc_id: "rustdoc|rustdoc 1.0.0",
        })
        .unwrap();
        assert_ne!(first, changed);
    }

    #[test]
    fn directory_digest_changes_when_nested_file_added() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("src")).unwrap();
        fs::write(temp.path().join("src/lib.rs"), "a").unwrap();
        let first = directory_digest(temp.path()).unwrap();
        fs::write(temp.path().join("src/extra.rs"), "b").unwrap();
        let second = directory_digest(temp.path()).unwrap();
        assert_ne!(first, second);
        let missing = directory_digest(&temp.path().join("nope")).unwrap_err();
        assert!(missing.contains("not a directory"), "{missing}");
    }

    #[test]
    fn toml_basic_string_escapes_windows_paths_and_quotes() {
        assert_eq!(
            toml_basic_string(r"C:\Users\me\proj\Cargo.lock"),
            r#""C:\\Users\\me\\proj\\Cargo.lock""#
        );
        assert_eq!(toml_basic_string("a\"b\tc\nd"), "\"a\\\"b\\tc\\nd\"");
        assert_eq!(toml_basic_string("Cargo.lock"), "\"Cargo.lock\"");
    }

    #[test]
    fn resolve_reexport_dependency_uses_reachable_normal_crates_and_filters_sysroot() {
        let mut graph = parsed_fixture();
        let root = "path+root#root@0.1.0";
        let std_id = "sysroot#std@1.0.0".to_string();
        graph.packages.insert(
            std_id.clone(),
            PackageInfo {
                id: std_id.clone(),
                name: "std".to_string(),
                version: "1.0.0".to_string(),
                source: Some("sysroot".to_string()),
                manifest_path: PathBuf::from("/sysroot/std/Cargo.toml"),
                crate_name: Some("std".to_string()),
            },
        );
        graph.nodes.insert(std_id.clone(), NodeInfo::default());
        graph
            .nodes
            .get_mut(root)
            .unwrap()
            .normal_deps
            .push(std_id.clone());
        let reachable = graph.reachable(root);

        assert_eq!(
            resolve_reexport_dependency(&graph, &reachable, root, root, "lib_helper").unwrap(),
            Some("registry+test#lib-helper@1.0.0".to_string())
        );
        assert_eq!(
            resolve_reexport_dependency(&graph, &reachable, root, root, "dev_only").unwrap(),
            None
        );
        assert_eq!(
            resolve_reexport_dependency(&graph, &reachable, root, root, "std").unwrap(),
            None
        );
        assert_eq!(
            resolve_reexport_dependency(&graph, &reachable, root, root, "missing").unwrap(),
            None
        );
        assert_eq!(
            resolve_reexport_dependency(&graph, &reachable, root, root, "root").unwrap(),
            None
        );

        let ambiguous =
            resolve_reexport_dependency(&graph, &reachable, root, root, "multi").unwrap_err();
        assert!(ambiguous.contains("ambiguous"), "{ambiguous}");
        assert!(ambiguous.contains("multi@1.0.0"), "{ambiguous}");
        assert!(
            ambiguous.contains("--deps list --dep multi@<version>"),
            "{ambiguous}"
        );

        let all = select_packages(
            &graph,
            root,
            &DepsConfig {
                mode: DepMode::All,
                explicit: Vec::new(),
            },
        )
        .unwrap();
        assert!(
            !ids(&all)
                .iter()
                .any(|(package_id, _)| package_id == &std_id),
            "{:?}",
            ids(&all)
        );
    }

    #[test]
    fn auto_discovery_follows_reexports_reports_missing_and_rejects_ambiguity() {
        let graph = parsed_fixture();
        let root = "path+root#root@0.1.0";
        let lib_helper = "registry+test#lib-helper@1.0.0";
        let transitive = "registry+test#transitive@1.0.0";

        let mut inspected = Vec::new();
        let selection = discover_auto_selection(&graph, root, |package_id, selected_by| {
            inspected.push((package_id.to_string(), selected_by));
            Ok(match package_id {
                "path+root#root@0.1.0" => vec!["lib_helper".to_string(), "std".to_string()],
                "registry+test#lib-helper@1.0.0" => {
                    vec!["transitive".to_string(), "ghost".to_string()]
                }
                "registry+test#transitive@1.0.0" => vec!["lib_helper".to_string()],
                _ => Vec::new(),
            })
        })
        .unwrap();

        assert_eq!(
            inspected,
            vec![
                (root.to_string(), SelectedBy::Root),
                (lib_helper.to_string(), SelectedBy::Auto),
                (transitive.to_string(), SelectedBy::Auto),
            ]
        );
        assert_eq!(
            ids(&selection),
            vec![
                (lib_helper.to_string(), SelectedBy::Auto),
                (root.to_string(), SelectedBy::Root),
                (transitive.to_string(), SelectedBy::Auto),
            ]
        );
        assert_eq!(selection.warnings.len(), 1, "{:?}", selection.warnings);
        assert!(selection.warnings[0].contains("ghost"));
        assert!(selection.warnings[0].contains("did not match"));

        let ambiguous = discover_auto_selection(&graph, root, |_, _| Ok(vec!["multi".to_string()]))
            .unwrap_err();
        assert!(ambiguous.contains("ambiguous"), "{ambiguous}");
        assert!(
            ambiguous.contains("while resolving re-exports of root@0.1.0"),
            "{ambiguous}"
        );
    }
}
