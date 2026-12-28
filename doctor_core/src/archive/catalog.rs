//! Catalog parsing and root feature policy resolution for archive repositories.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::project::{DepMode, DepsConfig};

pub const CATALOG_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    pub format_version: u32,
    #[serde(default)]
    pub roots: Vec<CatalogRoot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogRoot {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all_features: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_default_features: Option<bool>,
    #[serde(default = "default_deps")]
    pub deps: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty", alias = "explicit")]
    pub deps_explicit: Vec<String>,
    #[serde(default = "default_version_policy")]
    pub version_policy: String,
    #[serde(default = "default_publish")]
    pub publish: bool,
}

fn default_deps() -> String {
    "auto".to_string()
}

fn default_version_policy() -> String {
    "latest".to_string()
}

fn default_publish() -> bool {
    true
}

impl CatalogRoot {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            features: None,
            all_features: None,
            no_default_features: None,
            deps: default_deps(),
            deps_explicit: Vec::new(),
            version_policy: default_version_policy(),
            publish: true,
        }
    }

    pub fn deps_config(&self) -> Result<DepsConfig, String> {
        let mode = DepMode::parse(self.deps.trim())?;
        let explicit: Vec<String> = self
            .deps_explicit
            .iter()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .collect();
        match mode {
            DepMode::List => {
                if explicit.is_empty() {
                    return Err(format!(
                        "catalog root {}: deps=\"list\" requires at least one explicit dependency in deps_explicit",
                        self.name
                    ));
                }
            }
            _ => {
                if !self.deps_explicit.is_empty() {
                    return Err(format!(
                        "catalog root {}: deps_explicit requires deps=\"list\" (current deps={})",
                        self.name, self.deps
                    ));
                }
            }
        }
        Ok(DepsConfig { mode, explicit })
    }

    /// Whether an exact version is pinned in `version_policy` (as opposed to `latest`).
    pub fn pinned_version(&self) -> Result<Option<String>, String> {
        let trimmed = self.version_policy.trim();
        if trimmed.eq_ignore_ascii_case("latest") {
            return Ok(None);
        }
        let version = trimmed.strip_prefix('=').unwrap_or(trimmed);
        semver::Version::parse(version).map_err(|error| {
            format!(
                "catalog root {}: invalid version_policy {:?} (expected latest or a semver version): {error}",
                self.name, self.version_policy
            )
        })?;
        Ok(Some(version.to_string()))
    }

    pub fn feature_policy_source(&self) -> &'static str {
        if self.features.is_some()
            || self.all_features.is_some()
            || self.no_default_features.is_some()
        {
            "catalog"
        } else {
            "crate-metadata"
        }
    }
}

pub fn catalog_path(archive_dir: &Path) -> PathBuf {
    archive_dir.join("catalog.toml")
}

pub fn empty_catalog() -> Catalog {
    Catalog {
        format_version: CATALOG_FORMAT_VERSION,
        roots: Vec::new(),
    }
}

pub fn validate_catalog(catalog: &Catalog) -> Result<(), String> {
    if catalog.format_version != CATALOG_FORMAT_VERSION {
        return Err(format!(
            "unsupported catalog format_version {} (expected {})",
            catalog.format_version, CATALOG_FORMAT_VERSION
        ));
    }
    let mut seen = BTreeSet::new();
    for root in &catalog.roots {
        let name = root.name.trim();
        if name.is_empty() {
            return Err("catalog root name must not be empty".to_string());
        }
        if name != root.name
            || !name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        {
            return Err(format!(
                "catalog root name {:?} must contain only ASCII letters, digits, '-' or '_'",
                root.name
            ));
        }
        if !seen.insert(name.to_string()) {
            return Err(format!("catalog contains duplicate root {:?}", root.name));
        }
        root.deps_config()?;
        root.pinned_version()?;
        if let Some(features) = &root.features {
            for feature in features {
                if feature.trim().is_empty() {
                    return Err(format!(
                        "catalog root {}: features must not contain empty entries",
                        root.name
                    ));
                }
            }
        }
    }
    Ok(())
}

pub fn read_catalog_text(archive_dir: &Path) -> Result<String, String> {
    let path = catalog_path(archive_dir);
    fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))
}

pub fn parse_catalog(text: &str, origin: &str) -> Result<Catalog, String> {
    let catalog: Catalog = toml::from_str(text)
        .map_err(|error| format!("{origin}: failed to parse catalog.toml: {error}"))?;
    validate_catalog(&catalog).map_err(|error| format!("{origin}: {error}"))?;
    Ok(catalog)
}

pub fn read_catalog(archive_dir: &Path) -> Result<Catalog, String> {
    let path = catalog_path(archive_dir);
    let text = read_catalog_text(archive_dir)?;
    parse_catalog(&text, &path.display().to_string())
}

pub fn write_catalog(archive_dir: &Path, catalog: &Catalog) -> Result<(), String> {
    validate_catalog(catalog)?;
    let path = catalog_path(archive_dir);
    let text = toml::to_string_pretty(catalog)
        .map_err(|error| format!("failed to serialize catalog.toml: {error}"))?;
    write_text_atomic(&path, &text)
}

pub fn write_text_atomic(path: &Path, content: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let nonce = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0)
    );
    let tmp = parent.join(format!(".{file_name}.tmp-{nonce}"));
    fs::write(&tmp, content).map_err(|error| format!("{}: {error}", tmp.display()))?;
    if let Err(_error) = fs::rename(&tmp, path) {
        // Windows cannot replace an existing destination with rename; swap via
        // a temporary backup so repeated writes stay atomic.
        let backup = parent.join(format!(".{file_name}.bak-{nonce}"));
        let moved = if path.exists() {
            fs::rename(path, &backup).is_ok()
        } else {
            false
        };
        match fs::rename(&tmp, path) {
            Ok(()) => {
                if moved {
                    let _ = fs::remove_file(&backup);
                }
                return Ok(());
            }
            Err(second) => {
                if moved {
                    let _ = fs::rename(&backup, path);
                }
                let _ = fs::remove_file(&tmp);
                return Err(format!("{}: {second}", path.display()));
            }
        }
    }
    Ok(())
}

/// Split `<crate>[@version]` into its name and optional exact version.
pub fn parse_crate_spec(spec: &str) -> Result<(String, Option<String>), String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("crate spec must not be empty".to_string());
    }
    match trimmed.split_once('@') {
        Some((name, version)) => {
            let name = name.trim();
            let version = version.trim();
            if name.is_empty() {
                return Err(format!("invalid crate spec {spec:?}: missing crate name"));
            }
            let version = version.strip_prefix('=').unwrap_or(version);
            semver::Version::parse(version).map_err(|error| {
                format!("invalid crate spec {spec:?}: invalid version {version:?}: {error}")
            })?;
            Ok((name.to_string(), Some(version.to_string())))
        }
        None => Ok((trimmed.to_string(), None)),
    }
}

pub fn normalize_features(features: &[String]) -> Vec<String> {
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsRsMetadata {
    pub present: bool,
    pub all_features: bool,
    pub no_default_features: bool,
    pub features: Vec<String>,
    pub rustdoc_args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootFeaturePolicy {
    pub features: Vec<String>,
    pub all_features: bool,
    pub no_default_features: bool,
    pub source: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rustdoc_args: Vec<String>,
}

/// Parse `[package.metadata.docs.rs]` from an unpacked crate's `Cargo.toml`.
pub fn read_docs_rs_metadata(crate_dir: &Path) -> Result<DocsRsMetadata, String> {
    let manifest_path = crate_dir.join("Cargo.toml");
    let text = fs::read_to_string(&manifest_path)
        .map_err(|error| format!("{}: {error}", manifest_path.display()))?;
    let value: toml::Value = toml::from_str(&text)
        .map_err(|error| format!("{}: invalid Cargo.toml: {error}", manifest_path.display()))?;
    Ok(docs_rs_from_manifest_value(&value))
}

pub fn docs_rs_from_manifest_text(text: &str) -> Result<DocsRsMetadata, String> {
    let value: toml::Value =
        toml::from_str(text).map_err(|error| format!("invalid Cargo.toml: {error}"))?;
    Ok(docs_rs_from_manifest_value(&value))
}

fn docs_rs_from_manifest_value(value: &toml::Value) -> DocsRsMetadata {
    let Some(table) = value
        .get("package")
        .and_then(|package| package.get("metadata"))
        .and_then(|metadata| metadata.get("docs"))
        .and_then(|docs| docs.get("rs"))
        .and_then(toml::Value::as_table)
    else {
        return DocsRsMetadata::default();
    };
    let bool_key = |key: &str| {
        table
            .get(key)
            .and_then(toml::Value::as_bool)
            .unwrap_or(false)
    };
    let string_array = |key: &str| {
        table
            .get(key)
            .and_then(toml::Value::as_array)
            .map(|array| {
                array
                    .iter()
                    .filter_map(toml::Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    DocsRsMetadata {
        present: true,
        all_features: bool_key("all-features"),
        no_default_features: bool_key("no-default-features"),
        features: normalize_features(&string_array("features")),
        rustdoc_args: string_array("rustdoc-args"),
    }
}

/// Resolve the effective root feature policy from catalog overrides and
/// crates.io/docs.rs metadata defaults.
pub fn resolve_root_features(root: &CatalogRoot, metadata: &DocsRsMetadata) -> RootFeaturePolicy {
    let catalog_has_policy = root.features.is_some()
        || root.all_features.is_some()
        || root.no_default_features.is_some();
    if catalog_has_policy {
        return RootFeaturePolicy {
            features: normalize_features(root.features.as_deref().unwrap_or(&[])),
            all_features: root.all_features.unwrap_or(false),
            no_default_features: root.no_default_features.unwrap_or(false),
            source: "catalog".to_string(),
            rustdoc_args: Vec::new(),
        };
    }
    if metadata.present
        && (metadata.all_features || metadata.no_default_features || !metadata.features.is_empty())
    {
        return RootFeaturePolicy {
            features: metadata.features.clone(),
            all_features: metadata.all_features,
            no_default_features: metadata.no_default_features,
            source: "docs.rs".to_string(),
            rustdoc_args: metadata.rustdoc_args.clone(),
        };
    }
    RootFeaturePolicy {
        features: Vec::new(),
        all_features: false,
        no_default_features: false,
        source: "default".to_string(),
        rustdoc_args: metadata.rustdoc_args.clone(),
    }
}

/// Extract the declared feature names and implicit optional-dependency
/// features from a crate manifest so a wrapper workspace can mirror them.
pub fn read_crate_feature_names(crate_dir: &Path) -> Result<Vec<String>, String> {
    let manifest_path = crate_dir.join("Cargo.toml");
    let text = fs::read_to_string(&manifest_path)
        .map_err(|error| format!("{}: {error}", manifest_path.display()))?;
    let value: toml::Value = toml::from_str(&text)
        .map_err(|error| format!("{}: invalid Cargo.toml: {error}", manifest_path.display()))?;
    Ok(feature_names_from_manifest_value(&value))
}

pub fn feature_names_from_manifest_value(value: &toml::Value) -> Vec<String> {
    let mut names = BTreeSet::new();
    let mut suppressed = BTreeSet::new();
    if let Some(features) = value.get("features").and_then(toml::Value::as_table) {
        for (key, entries) in features {
            names.insert(key.clone());
            if let Some(entries) = entries.as_array() {
                for entry in entries {
                    if let Some(entry) = entry.as_str()
                        && let Some(dependency) = entry.trim().strip_prefix("dep:")
                    {
                        suppressed.insert(dependency.trim().to_string());
                    }
                }
            }
        }
    }
    for section in ["dependencies", "build-dependencies"] {
        collect_optional_dependency_features(value, section, &suppressed, &mut names);
    }
    if let Some(targets) = value.get("target").and_then(toml::Value::as_table) {
        for target in targets.values() {
            for section in ["dependencies", "build-dependencies"] {
                collect_optional_dependency_features(target, section, &suppressed, &mut names);
            }
        }
    }
    names.into_iter().collect()
}

fn collect_optional_dependency_features(
    value: &toml::Value,
    section: &str,
    suppressed: &BTreeSet<String>,
    names: &mut BTreeSet<String>,
) {
    if let Some(deps) = value.get(section).and_then(toml::Value::as_table) {
        for (name, spec) in deps {
            if spec
                .get("optional")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false)
                && !suppressed.contains(name)
            {
                names.insert(name.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_catalog_defaults_and_round_trips() {
        let text = r#"
format_version = 1

[[roots]]
name = "argon2"
features = []
all_features = false
no_default_features = false
deps = "auto"
version_policy = "latest"
publish = true
"#;
        let catalog = parse_catalog(text, "test").unwrap();
        assert_eq!(catalog.roots.len(), 1);
        let root = &catalog.roots[0];
        assert_eq!(root.name, "argon2");
        assert_eq!(root.features.as_deref(), Some(&[][..]));
        assert!(root.publish);
        assert_eq!(root.pinned_version().unwrap(), None);
        let encoded = toml::to_string_pretty(&catalog).unwrap();
        let reparsed = parse_catalog(&encoded, "roundtrip").unwrap();
        assert_eq!(reparsed, catalog);
    }

    #[test]
    fn minimal_catalog_uses_docs_rs_feature_defaults() {
        let catalog = parse_catalog(
            "format_version = 1\n[[roots]]\nname = \"demo\"\nversion_policy = \"1.2.3\"\n",
            "test",
        )
        .unwrap();
        let root = &catalog.roots[0];
        assert_eq!(root.pinned_version().unwrap().as_deref(), Some("1.2.3"));
        let metadata = docs_rs_from_manifest_text(
            r#"
[package]
name = "demo"
version = "1.2.3"
[package.metadata.docs.rs]
all-features = true
features = ["extra"]
rustdoc-args = ["--cfg", "docsrs"]
"#,
        )
        .unwrap();
        let policy = resolve_root_features(root, &metadata);
        assert!(policy.all_features);
        assert_eq!(policy.features, vec!["extra".to_string()]);
        assert_eq!(policy.source, "docs.rs");
        assert_eq!(policy.rustdoc_args, vec!["--cfg", "docsrs"]);
    }

    #[test]
    fn catalog_feature_fields_override_docs_rs() {
        let root = CatalogRoot {
            name: "demo".to_string(),
            features: Some(vec!["b,a".to_string(), "a".to_string()]),
            all_features: Some(false),
            no_default_features: Some(true),
            deps: "auto".to_string(),
            deps_explicit: Vec::new(),
            version_policy: "latest".to_string(),
            publish: true,
        };
        let metadata = DocsRsMetadata {
            present: true,
            all_features: true,
            no_default_features: false,
            features: vec!["other".to_string()],
            rustdoc_args: Vec::new(),
        };
        let policy = resolve_root_features(&root, &metadata);
        assert_eq!(policy.features, vec!["a".to_string(), "b".to_string()]);
        assert!(!policy.all_features);
        assert!(policy.no_default_features);
        assert_eq!(policy.source, "catalog");
    }

    #[test]
    fn parses_crate_specs() {
        assert_eq!(parse_crate_spec("angry").unwrap(), ("angry".into(), None));
        assert_eq!(
            parse_crate_spec("argon2@0.6.0").unwrap(),
            ("argon2".into(), Some("0.6.0".into()))
        );
        assert!(parse_crate_spec("argon2@nope").is_err());
    }

    #[test]
    fn rejects_duplicate_roots_and_invalid_deps() {
        let text = r#"
format_version = 1
[[roots]]
name = "demo"
[[roots]]
name = "demo"
"#;
        assert!(parse_catalog(text, "test").is_err());
        let text = r#"
format_version = 1
[[roots]]
name = "demo"
deps = "list"
"#;
        assert!(parse_catalog(text, "test").is_err());
    }
}
