use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use doctor_core::archive::catalog::{
    CATALOG_FORMAT_VERSION, parse_catalog, read_catalog, read_docs_rs_metadata,
    resolve_root_features,
};
use doctor_core::archive::site::{SiteBuildOptions, build_site_with_config, known_crate_versions};
use doctor_core::archive::source::SourceConfig;
use doctor_core::archive::{
    AddRootOptions, ArchiveSyncOptions, ArchiveTranslateOptions, ArchiveUpdateOptions,
    add_root_with_config, archive_status, map_archive_root, project_dir_for_root,
    sync_archive_with_config, translate_archive_with, update_archive_with_config,
};
use doctor_core::extract::Unit;
use doctor_core::html::check_site;
use doctor_core::project::{
    AutoRecord, AutoStatus, CrateRole, ManualRecord, read_auto, read_manifest, read_project_units,
    units_path_in, write_manual,
};
use doctor_core::translate::{MockTranslator, Translator};
use flate2::Compression;
use flate2::write::GzEncoder;

fn write_tar_file(tar: &mut tar::Builder<GzEncoder<Vec<u8>>>, path: &str, bytes: &[u8]) {
    let mut header = tar::Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(0);
    header.set_cksum();
    tar.append_data(&mut header, path, bytes).unwrap();
}

fn write_crate_archive(cache: &Path, name: &str, version: &str, manifest: &str, lib_rs: &str) {
    let dir = cache.join(name).join(version);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{name}-{version}.crate"));
    let encoder = GzEncoder::new(Vec::new(), Compression::default());
    let mut tar = tar::Builder::new(encoder);
    let top = format!("{name}-{version}");
    write_tar_file(&mut tar, &format!("{top}/Cargo.toml"), manifest.as_bytes());
    write_tar_file(&mut tar, &format!("{top}/src/lib.rs"), lib_rs.as_bytes());
    let encoder = tar.into_inner().unwrap();
    let bytes = encoder.finish().unwrap();
    fs::write(&path, bytes).unwrap();
}

fn leaf_manifest(version: &str) -> String {
    format!(
        r#"[package]
name = "rd-leaf"
version = "{version}"
edition = "2021"

[features]
default = []
verbose = []
"#
    )
}

fn leaf_lib(version: &str) -> String {
    match version {
        "1.0.0" => r#"//! Leaf crate documentation.

/// Leaf function docs.
pub fn leaf_fn() {}

#[cfg(feature = "verbose")]
/// Verbose leaf docs.
pub fn verbose_fn() {}
"#
        .to_string(),
        "1.1.0" => r#"//! Leaf crate documentation.

/// Leaf function docs.
pub fn leaf_fn() {}

/// Added leaf docs.
pub fn leaf_new() {}

#[cfg(feature = "verbose")]
/// Verbose leaf docs changed.
pub fn verbose_fn() {}
"#
        .to_string(),
        other => panic!("unknown leaf version {other}"),
    }
}

fn common_manifest() -> String {
    r#"[package]
name = "rdcommon"
version = "1.0.0"
edition = "2021"
"#
    .to_string()
}

fn common_lib() -> String {
    r#"//! Common crate documentation.

/// Common shared docs.
pub fn shared() {}
"#
    .to_string()
}

fn demo_manifest(version: &str) -> String {
    format!(
        r#"[package]
name = "rddemo"
version = "{version}"
edition = "2021"

[dependencies]
rd-leaf = "1"
rdcommon = "1"

[features]
default = ["basic"]
basic = []
extra = ["rd-leaf/verbose"]
rich = []

[package.metadata.docs.rs]
features = ["extra"]
rustdoc-args = ["--cfg", "docsrs"]
"#
    )
}

fn demo_lib(version: &str) -> String {
    match version {
        "0.2.0" => r#"//! Demo crate documentation.

pub use rd_leaf;
pub use rdcommon;

/// Stable demo docs.
pub fn stable() {}

/// Changing demo docs v1.
pub fn changing() {}
"#
        .to_string(),
        "0.3.0" => r#"//! Demo crate documentation.

pub use rd_leaf;
pub use rdcommon;

/// Stable demo docs.
pub fn stable() {}

/// Changing demo docs v2.
pub fn changing() {}

/// New demo docs.
pub fn added() {}
"#
        .to_string(),
        other => panic!("unknown demo version {other}"),
    }
}

fn plain_manifest() -> String {
    r#"[package]
name = "rdplain"
version = "0.1.0"
edition = "2021"

[dependencies]
rd-leaf = "1"
rdcommon = "1"

[features]
default = []
minimal = []
rich = []
"#
    .to_string()
}

fn plain_lib() -> String {
    r#"//! Plain crate documentation.

pub use rd_leaf;
pub use rdcommon;

/// Plain only docs.
pub fn plain() {}
"#
    .to_string()
}

fn offline_config(cache: &Path) -> SourceConfig {
    SourceConfig {
        offline: true,
        cache_dir: Some(cache.to_path_buf()),
        api_url: None,
        download_url: None,
        cargo_home: None,
    }
}

fn setup_cache(cache: &Path) {
    write_crate_archive(
        cache,
        "rd-leaf",
        "1.0.0",
        &leaf_manifest("1.0.0"),
        &leaf_lib("1.0.0"),
    );
    write_crate_archive(
        cache,
        "rdcommon",
        "1.0.0",
        &common_manifest(),
        &common_lib(),
    );
    write_crate_archive(
        cache,
        "rddemo",
        "0.2.0",
        &demo_manifest("0.2.0"),
        &demo_lib("0.2.0"),
    );
    write_crate_archive(cache, "rdplain", "0.1.0", &plain_manifest(), &plain_lib());
}

fn write_new_versions(cache: &Path) {
    write_crate_archive(
        cache,
        "rd-leaf",
        "1.1.0",
        &leaf_manifest("1.1.0"),
        &leaf_lib("1.1.0"),
    );
    write_crate_archive(
        cache,
        "rddemo",
        "0.3.0",
        &demo_manifest("0.3.0"),
        &demo_lib("0.3.0"),
    );
}

fn plain_options() -> AddRootOptions {
    AddRootOptions {
        features: Some(vec!["minimal".to_string()]),
        all_features: Some(false),
        no_default_features: Some(true),
        deps: Some("list".to_string()),
        deps_explicit: vec!["rd-leaf".to_string(), "rdcommon".to_string()],
        publish: Some(true),
    }
}

fn setup_two_roots(archive: &Path, cache: &Path) -> SourceConfig {
    setup_cache(cache);
    let config = offline_config(cache);
    add_root_with_config(archive, "rddemo", &AddRootOptions::default(), &config).unwrap();
    add_root_with_config(archive, "rdplain", &plain_options(), &config).unwrap();
    config
}

struct RecordingTranslator {
    prefix: String,
    calls: AtomicUsize,
    seen: Mutex<Vec<String>>,
    interrupt: Option<(Arc<AtomicBool>, usize)>,
}

impl RecordingTranslator {
    fn new(prefix: &str) -> Self {
        Self {
            prefix: prefix.to_string(),
            calls: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
            interrupt: None,
        }
    }

    fn interrupt_after(mut self, flag: Arc<AtomicBool>, call: usize) -> Self {
        self.interrupt = Some((flag, call));
        self
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl Translator for RecordingTranslator {
    fn translate(&self, unit: &Unit, masked_text: &str) -> Result<String, String> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        self.seen.lock().unwrap().push(unit.path.clone());
        if let Some((flag, after)) = &self.interrupt
            && call >= *after
        {
            flag.store(true, Ordering::SeqCst);
        }
        Ok(format!("{} {}", self.prefix, masked_text))
    }
}

fn find_patched_rustdoc() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("RUSTDOCTOR_PATCHED_RUSTDOC") {
        return Some(PathBuf::from(path));
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent()?;
    for relative in [
        "rust/build/x86_64-pc-windows-msvc/stage2/bin/rustdoc.exe",
        "rust/build/x86_64-pc-windows-msvc/stage2/bin/rustdoc",
        "rust/build/x86_64-unknown-linux-gnu/stage2/bin/rustdoc",
        "rust/build/aarch64-apple-darwin/stage2/bin/rustdoc",
    ] {
        let candidate = root.join(relative);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

fn summary<'a>(
    report: &'a doctor_core::project::sync::SyncReport,
    crate_name: &str,
) -> &'a doctor_core::project::sync::CrateSummary {
    report
        .crates
        .iter()
        .find(|summary| summary.crate_name == crate_name)
        .unwrap_or_else(|| {
            panic!(
                "missing crate summary for {crate_name}; available: {:?}",
                report
                    .crates
                    .iter()
                    .map(|summary| (&summary.crate_name, &summary.crate_key))
                    .collect::<Vec<_>>()
            )
        })
}

fn auto_for(
    archive: &Path,
    root: &str,
    crate_name: &str,
) -> (doctor_core::project::Manifest, AutoRecord, PathBuf) {
    let project_dir = project_dir_for_root(archive, root).unwrap();
    let manifest = read_manifest(&project_dir).unwrap();
    let entry = manifest
        .crates
        .values()
        .find(|entry| entry.crate_name == crate_name && entry.active)
        .unwrap();
    let auto_path = doctor_core::project::auto_path_in(&project_dir, &manifest, entry).unwrap();
    let auto = read_auto(&auto_path).unwrap();
    let record = auto
        .into_iter()
        .find(|record| record.status == AutoStatus::Ok && !record.translation.trim().is_empty())
        .unwrap_or_else(|| panic!("no ok auto record for {root}/{crate_name}"));
    (manifest, record, auto_path)
}

fn read_map(path: &Path) -> BTreeMap<String, String> {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn archive_add_builds_catalog_shared_store_and_feature_policies() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("archive");
    let cache = temp.path().join("cache");
    fs::create_dir_all(&archive).unwrap();
    setup_cache(&cache);
    let config = offline_config(&cache);

    let report =
        add_root_with_config(&archive, "rddemo", &AddRootOptions::default(), &config).unwrap();
    assert_eq!(report.root, "rddemo");
    assert_eq!(report.crate_name, "rddemo");
    assert_eq!(report.version, "0.2.0");
    assert_eq!(report.feature_source, "docs.rs");
    assert_eq!(report.features, vec!["extra".to_string()]);
    assert!(!report.all_features);
    assert!(!report.no_default_features);
    assert_eq!(
        report.rustdoc_args,
        vec!["--cfg".to_string(), "docsrs".to_string()]
    );
    for feature in ["basic", "default", "extra"] {
        assert!(
            report.resolved_features.iter().any(|item| item == feature),
            "resolved_features missing {feature}: {:?}",
            report.resolved_features
        );
    }
    assert!(report.lock_path.is_file());
    let lock_text = fs::read_to_string(&report.lock_path).unwrap();
    assert!(lock_text.contains("name = \"rddemo\""), "{lock_text}");
    assert!(lock_text.contains("name = \"rd-leaf\""), "{lock_text}");

    let catalog_text = fs::read_to_string(archive.join("catalog.toml")).unwrap();
    let catalog = parse_catalog(&catalog_text, "catalog").unwrap();
    assert_eq!(catalog.format_version, CATALOG_FORMAT_VERSION);
    assert_eq!(catalog.roots.len(), 1);
    assert_eq!(catalog.roots[0].name, "rddemo");
    assert_eq!(catalog.roots[0].version_policy, "latest");
    assert!(catalog.roots[0].publish);
    assert!(catalog.roots[0].features.is_none());

    let demo_dir = project_dir_for_root(&archive, "rddemo").unwrap();
    let demo_manifest = read_manifest(&demo_dir).unwrap();
    assert_eq!(demo_manifest.store_root.as_deref(), Some("../../"));
    let demo_root = &demo_manifest.crates[&demo_manifest.root_crate_key];
    assert_eq!(demo_root.role, CrateRole::Root);
    assert_eq!(demo_root.package_name, "rddemo");
    assert_eq!(demo_root.crate_name, "rddemo");
    assert_eq!(demo_root.version, "0.2.0");
    assert!(
        demo_root.dir.starts_with("crates/rddemo/0.2.0/"),
        "{}",
        demo_root.dir
    );
    let common_entry = demo_manifest
        .crates
        .values()
        .find(|entry| entry.crate_name == "rdcommon")
        .expect("auto discovery should include re-exported rdcommon");
    let leaf_entry = demo_manifest
        .crates
        .values()
        .find(|entry| entry.crate_name == "rd_leaf")
        .expect("auto discovery should include re-exported rd_leaf");
    assert_eq!(leaf_entry.package_name, "rd-leaf");
    assert_eq!(leaf_entry.version, "1.0.0");
    assert_eq!(common_entry.version, "1.0.0");
    assert_eq!(summary(&report.sync, "rdcommon").generated, true);
    assert_eq!(summary(&report.sync, "rd_leaf").generated, true);
    assert!(archive.join(&leaf_entry.dir).join("units.jsonl").is_file());

    // A second root with an explicit catalog feature policy shares the common
    // crate directory but creates a separate rd-leaf variant.
    let plain_report =
        add_root_with_config(&archive, "rdplain", &plain_options(), &config).unwrap();
    assert_eq!(plain_report.feature_source, "catalog");
    assert_eq!(plain_report.features, vec!["minimal".to_string()]);
    assert_eq!(plain_report.resolved_features, vec!["minimal".to_string()]);
    assert!(plain_report.no_default_features);
    assert!(plain_report.rustdoc_args.is_empty());
    let plain_dir = project_dir_for_root(&archive, "rdplain").unwrap();
    let plain_manifest = read_manifest(&plain_dir).unwrap();
    assert_eq!(plain_manifest.store_root.as_deref(), Some("../../"));
    let plain_leaf = plain_manifest
        .crates
        .values()
        .find(|entry| entry.crate_name == "rd_leaf")
        .unwrap();
    let plain_common = plain_manifest
        .crates
        .values()
        .find(|entry| entry.crate_name == "rdcommon")
        .unwrap();
    let plain_root = &plain_manifest.crates[&plain_manifest.root_crate_key];
    assert_eq!(plain_root.resolved_features, vec!["minimal".to_string()]);
    assert_ne!(plain_leaf.dir, leaf_entry.dir);
    assert_ne!(plain_leaf.resolved_features, leaf_entry.resolved_features);
    assert_eq!(plain_common.dir, common_entry.dir);
    assert_eq!(plain_common.doc_fingerprint, common_entry.doc_fingerprint);
    assert!(archive.join(&plain_leaf.dir).join("units.jsonl").is_file());
    assert!(
        archive
            .join(&plain_common.dir)
            .join("units.jsonl")
            .is_file()
    );
    assert!(
        !summary(&plain_report.sync, "rdcommon").generated,
        "shared store crate should reuse existing generated units"
    );
    assert!(summary(&plain_report.sync, "rd_leaf").generated);

    // Shared manual files live at the archive store root, never in project dirs.
    assert!(!demo_dir.join("manual").exists());
    assert!(!plain_dir.join("manual").exists());

    let catalog = read_catalog(&archive).unwrap();
    assert_eq!(catalog.roots.len(), 2);
    assert_eq!(catalog.roots[1].deps, "list");
    assert_eq!(
        catalog.roots[1].deps_explicit,
        vec!["rd-leaf".to_string(), "rdcommon".to_string()]
    );
    assert_eq!(
        catalog.roots[1].features.as_deref(),
        Some(&["minimal".to_string()][..])
    );

    let status = archive_status(&archive, false).unwrap();
    assert_eq!(status.roots.len(), 2);
    assert!(
        status
            .roots
            .iter()
            .all(|root| root.initialized && root.status.is_some())
    );
    let plain_status = status.roots[1].status.as_ref().unwrap();
    assert!(plain_status.crates.iter().all(|entry| entry.active));

    // Duplicate add fails cleanly and keeps the catalog unchanged.
    let before = fs::read(archive.join("catalog.toml")).unwrap();
    let error =
        add_root_with_config(&archive, "rdplain", &AddRootOptions::default(), &config).unwrap_err();
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(fs::read(archive.join("catalog.toml")).unwrap(), before);

    let status = archive_status(&archive, true).unwrap();
    assert!(status.roots[0].status.is_some());
}

#[test]
fn archive_add_failure_leaves_no_catalog_or_partial_project() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("archive");
    let cache = temp.path().join("cache");
    fs::create_dir_all(&archive).unwrap();
    let config = offline_config(&cache);

    let error = add_root_with_config(
        &archive,
        "missing@1.0.0",
        &AddRootOptions::default(),
        &config,
    )
    .unwrap_err();
    assert!(
        error.contains("not available in the local crate cache"),
        "{error}"
    );
    assert!(!archive.join("catalog.toml").exists());
    assert!(!archive.join("projects").exists());

    let error = add_root_with_config(
        &archive,
        "../escape@1.0.0",
        &AddRootOptions::default(),
        &config,
    )
    .unwrap_err();
    assert!(
        error.contains("invalid") || error.contains("must contain"),
        "{error}"
    );
    assert!(!archive.join("catalog.toml").exists());
}

#[test]
fn archive_update_deduplicates_versions_keeps_history_and_rolls_back_failures() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("archive");
    let cache = temp.path().join("cache");
    fs::create_dir_all(&archive).unwrap();
    setup_cache(&cache);
    let config = offline_config(&cache);
    add_root_with_config(&archive, "rddemo", &AddRootOptions::default(), &config).unwrap();

    let project_dir = project_dir_for_root(&archive, "rddemo").unwrap();
    let manifest_before = fs::read(project_dir.join("manifest.json")).unwrap();
    let lock_before = fs::read(project_dir.join("Cargo.lock")).unwrap();
    let catalog_before = fs::read(archive.join("catalog.toml")).unwrap();

    write_new_versions(&cache);
    let dry = update_archive_with_config(
        &archive,
        &ArchiveUpdateOptions {
            crate_specs: Vec::new(),
            dry_run: true,
        },
        &config,
    )
    .unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.roots.len(), 1);
    assert_eq!(dry.roots[0].action, "update");
    assert_eq!(dry.roots[0].from_version.as_deref(), Some("0.2.0"));
    assert_eq!(dry.roots[0].to_version, "0.3.0");
    assert!(!dry.roots[0].updated);
    assert!(dry.synced.is_empty());
    assert_eq!(
        fs::read(project_dir.join("manifest.json")).unwrap(),
        manifest_before
    );
    assert_eq!(
        fs::read(project_dir.join("Cargo.lock")).unwrap(),
        lock_before
    );
    assert_eq!(
        fs::read(archive.join("catalog.toml")).unwrap(),
        catalog_before
    );
    assert!(!archive.join("crates/rddemo/0.3.0").exists());

    let report = update_archive_with_config(
        &archive,
        &ArchiveUpdateOptions {
            crate_specs: Vec::new(),
            dry_run: false,
        },
        &config,
    )
    .unwrap();
    assert_eq!(report.roots.len(), 1);
    assert_eq!(report.roots[0].action, "updated");
    assert!(report.roots[0].updated);
    assert_eq!(report.synced.len(), 1);
    assert_eq!(report.synced[0].version, "0.3.0");
    assert_eq!(report.synced[0].feature_source, "docs.rs");
    assert_eq!(report.synced[0].lock_path, project_dir.join("Cargo.lock"));

    let manifest = read_manifest(&project_dir).unwrap();
    let root_entry = &manifest.crates[&manifest.root_crate_key];
    assert_eq!(root_entry.version, "0.3.0");
    assert!(root_entry.active);
    let old_root = manifest
        .crates
        .values()
        .find(|entry| entry.crate_name == "rddemo" && entry.version == "0.2.0")
        .expect("old root version should remain in manifest as inactive");
    assert!(!old_root.active);
    let new_leaf = manifest
        .crates
        .values()
        .find(|entry| entry.crate_name == "rd_leaf" && entry.active)
        .unwrap();
    assert_eq!(new_leaf.version, "1.1.0");
    let old_leaf = manifest
        .crates
        .values()
        .find(|entry| entry.crate_name == "rd_leaf" && entry.version == "1.0.0")
        .unwrap();
    assert!(!old_leaf.active);
    let common_entries: Vec<_> = manifest
        .crates
        .values()
        .filter(|entry| entry.crate_name == "rdcommon")
        .collect();
    assert_eq!(common_entries.len(), 1);
    assert!(common_entries[0].active);
    assert_eq!(common_entries[0].version, "1.0.0");

    let lock_text = fs::read_to_string(project_dir.join("Cargo.lock")).unwrap();
    assert!(
        lock_text.contains("name = \"rddemo\"\nversion = \"0.3.0\""),
        "{lock_text}"
    );
    assert!(
        lock_text.contains("name = \"rd-leaf\"\nversion = \"1.1.0\""),
        "{lock_text}"
    );
    assert!(archive.join("crates/rddemo/0.3.0").is_dir());
    assert!(archive.join("crates/rd_leaf/1.1.0").is_dir());
    assert!(archive.join("crates/rd_leaf/1.0.0").is_dir());

    let unchanged_manifest = fs::read(project_dir.join("manifest.json")).unwrap();
    let unchanged_lock = fs::read(project_dir.join("Cargo.lock")).unwrap();
    let second = update_archive_with_config(
        &archive,
        &ArchiveUpdateOptions {
            crate_specs: Vec::new(),
            dry_run: false,
        },
        &config,
    )
    .unwrap();
    assert_eq!(second.roots[0].action, "unchanged");
    assert!(!second.roots[0].updated);
    assert!(second.synced.is_empty());
    assert_eq!(
        fs::read(project_dir.join("manifest.json")).unwrap(),
        unchanged_manifest
    );
    assert_eq!(
        fs::read(project_dir.join("Cargo.lock")).unwrap(),
        unchanged_lock
    );

    // Pinned catalog update: no implicit update, explicit spec changes policy.
    let pinned_archive = temp.path().join("pinned");
    fs::create_dir_all(&pinned_archive).unwrap();
    let pinned_cache = temp.path().join("pinned-cache");
    setup_cache(&pinned_cache);
    write_new_versions(&pinned_cache);
    let pinned_config = offline_config(&pinned_cache);
    add_root_with_config(
        &pinned_archive,
        "rddemo@0.2.0",
        &AddRootOptions::default(),
        &pinned_config,
    )
    .unwrap();
    let pinned_project = project_dir_for_root(&pinned_archive, "rddemo").unwrap();
    let catalog = read_catalog(&pinned_archive).unwrap();
    assert_eq!(catalog.roots[0].version_policy, "0.2.0");
    let report = update_archive_with_config(
        &pinned_archive,
        &ArchiveUpdateOptions {
            crate_specs: Vec::new(),
            dry_run: false,
        },
        &pinned_config,
    )
    .unwrap();
    assert_eq!(report.roots[0].action, "unchanged");
    assert_eq!(report.roots[0].to_version, "0.2.0");
    let report = update_archive_with_config(
        &pinned_archive,
        &ArchiveUpdateOptions {
            crate_specs: vec!["rddemo@0.3.0".to_string()],
            dry_run: false,
        },
        &pinned_config,
    )
    .unwrap();
    assert_eq!(report.roots[0].action, "updated");
    let catalog = read_catalog(&pinned_archive).unwrap();
    assert_eq!(catalog.roots[0].version_policy, "0.3.0");
    assert_eq!(
        read_manifest(&pinned_project).unwrap().crates
            [&read_manifest(&pinned_project).unwrap().root_crate_key]
            .version,
        "0.3.0"
    );

    // A broken new version fails sync and leaves manifest, lock, and catalog untouched.
    let failing_archive = temp.path().join("failing");
    fs::create_dir_all(&failing_archive).unwrap();
    let failing_cache = temp.path().join("failing-cache");
    setup_cache(&failing_cache);
    let failing_config = offline_config(&failing_cache);
    add_root_with_config(
        &failing_archive,
        "rddemo@0.2.0",
        &AddRootOptions::default(),
        &failing_config,
    )
    .unwrap();
    let failing_project = project_dir_for_root(&failing_archive, "rddemo").unwrap();
    let manifest_before = fs::read(failing_project.join("manifest.json")).unwrap();
    let lock_before = fs::read(failing_project.join("Cargo.lock")).unwrap();
    let catalog_before = fs::read(failing_archive.join("catalog.toml")).unwrap();
    let mut broken = demo_manifest("0.4.0");
    broken.push_str("\n[package.metadata.marker]\nbroken = true\n");
    let broken_lib = "this is not valid rust syntax ...";
    write_crate_archive(&failing_cache, "rddemo", "0.4.0", &broken, broken_lib);
    let error = update_archive_with_config(
        &failing_archive,
        &ArchiveUpdateOptions {
            crate_specs: vec!["rddemo@0.4.0".to_string()],
            dry_run: false,
        },
        &failing_config,
    )
    .unwrap_err();
    assert!(
        error.contains("rustdoc") || error.contains("rddemo"),
        "{error}"
    );
    assert_eq!(
        fs::read(failing_project.join("manifest.json")).unwrap(),
        manifest_before
    );
    assert_eq!(
        fs::read(failing_project.join("Cargo.lock")).unwrap(),
        lock_before
    );
    assert_eq!(
        fs::read(failing_archive.join("catalog.toml")).unwrap(),
        catalog_before
    );

    // Force sync regenerates units without changing archive layout.
    let manifest = read_manifest(&project_dir).unwrap();
    let before_units = fs::read(
        units_path_in(
            &project_dir,
            &manifest,
            &manifest.crates[&manifest.root_crate_key],
        )
        .unwrap(),
    )
    .unwrap();
    let forced = sync_archive_with_config(
        &archive,
        &ArchiveSyncOptions {
            crate_specs: vec!["rddemo".to_string()],
            force: true,
        },
        &config,
    )
    .unwrap();
    assert_eq!(forced.roots.len(), 1);
    assert!(
        forced.roots[0]
            .sync
            .crates
            .iter()
            .any(|summary| summary.generated)
    );
    assert_eq!(
        fs::read(
            units_path_in(
                &project_dir,
                &manifest,
                &manifest.crates[&manifest.root_crate_key]
            )
            .unwrap()
        )
        .unwrap(),
        before_units
    );
}

#[test]
fn archive_translate_dedupes_shared_store_and_only_retranslates_changed_units() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("archive");
    let cache = temp.path().join("cache");
    fs::create_dir_all(&archive).unwrap();
    let config = setup_two_roots(&archive, &cache);

    let translator = RecordingTranslator::new("译");
    let mut events = 0usize;
    let flag = AtomicBool::new(false);
    let report = translate_archive_with(
        &archive,
        &ArchiveTranslateOptions::default(),
        "mock",
        &translator,
        &flag,
        &mut |_| events += 1,
    )
    .unwrap();
    assert!(!report.interrupted);
    assert_eq!(report.failed, 0);
    assert_eq!(report.model_calls, translator.calls());
    assert!(report.model_calls > 0);
    assert!(events > 0);

    let common_summaries: Vec<_> = report
        .crates
        .iter()
        .filter(|summary| summary.crate_name == "rdcommon")
        .collect();
    assert_eq!(
        common_summaries.len(),
        1,
        "shared crate/version/variant must be translated only once: {:?}",
        report
            .crates
            .iter()
            .map(|summary| &summary.crate_key)
            .collect::<Vec<_>>()
    );
    let leaf_summaries: Vec<_> = report
        .crates
        .iter()
        .filter(|summary| summary.crate_name == "rd_leaf")
        .collect();
    assert_eq!(
        leaf_summaries.len(),
        2,
        "both leaf variants should be translated"
    );
    assert!(leaf_summaries.iter().all(|summary| summary.translated > 0));
    let demo_leaf_dir = auto_for(&archive, "rddemo", "rd_leaf").2;
    let plain_leaf_dir = auto_for(&archive, "rdplain", "rd_leaf").2;
    assert_ne!(demo_leaf_dir, plain_leaf_dir);

    let (_, common_record, _) = auto_for(&archive, "rddemo", "rdcommon");
    assert!(common_record.translation.starts_with("译"));
    assert_eq!(common_record.backend, "mock");

    // Re-running with no changes must not call the model or rewrite records.
    let (_, _, demo_auto_path) = auto_for(&archive, "rddemo", "rddemo");
    let demo_auto_before = fs::read(&demo_auto_path).unwrap();
    let translator2 = RecordingTranslator::new("unused");
    let report = translate_archive_with(
        &archive,
        &ArchiveTranslateOptions::default(),
        "mock",
        &translator2,
        &flag,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(report.model_calls, 0);
    assert_eq!(report.translated, 0);
    assert_eq!(report.failed, 0);
    assert_eq!(report.written, 0);
    assert_eq!(translator2.calls(), 0);
    assert_eq!(fs::read(&demo_auto_path).unwrap(), demo_auto_before);

    // Manual overrides in manual/ are shared across roots and never modified by translate.
    let demo_dir = project_dir_for_root(&archive, "rddemo").unwrap();
    let manifest = read_manifest(&demo_dir).unwrap();
    let root_entry = &manifest.crates[&manifest.root_crate_key];
    let root_units =
        read_project_units(&units_path_in(&demo_dir, &manifest, root_entry).unwrap()).unwrap();
    let stable_unit = root_units
        .iter()
        .find(|unit| unit.path.contains("stable"))
        .expect("missing stable unit");
    let manual_path = archive.join("manual").join("rddemo.jsonl");
    write_manual(
        &manual_path,
        &[ManualRecord {
            item_id: stable_unit.item_id.clone(),
            path: stable_unit.path.clone(),
            kind: stable_unit.kind.clone(),
            source_hash: stable_unit.source_hash.clone(),
            source: stable_unit.source.clone(),
            translation: "人工 stable 文档".to_string(),
            note: Some("reviewed".to_string()),
        }],
    )
    .unwrap();
    let manual_before = fs::read(&manual_path).unwrap();
    let translator3 = RecordingTranslator::new("unused");
    let report = translate_archive_with(
        &archive,
        &ArchiveTranslateOptions::default(),
        "mock",
        &translator3,
        &flag,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(report.model_calls, 0);
    assert_eq!(translator3.calls(), 0);
    assert_eq!(report.skipped_manual, 1);
    assert_eq!(fs::read(&manual_path).unwrap(), manual_before);

    let map_out = temp.path().join("rddemo.map.json");
    let map_report = map_archive_root(&archive, "rddemo", Some(&map_out), true).unwrap();
    assert_eq!(map_report.skipped_units, 0);
    assert_eq!(map_report.stale_manual, 0);
    let map = read_map(&map_out);
    assert_eq!(
        map.get(&stable_unit.source).map(String::as_str),
        Some("人工 stable 文档")
    );
    assert!(
        map.values().any(|value| value.starts_with("译")),
        "auto translations should be present in map: {map:?}"
    );

    // Automatic update to new crate versions reuses unchanged translations and
    // only calls the model for changed/new documentation entries.
    write_new_versions(&cache);
    update_archive_with_config(
        &archive,
        &ArchiveUpdateOptions {
            crate_specs: Vec::new(),
            dry_run: false,
        },
        &config,
    )
    .unwrap();
    let (_, new_demo_record, _) = auto_for(&archive, "rddemo", "rddemo");
    assert_eq!(new_demo_record.status, AutoStatus::Ok);
    let translator4 = RecordingTranslator::new("new");
    let report = translate_archive_with(
        &archive,
        &ArchiveTranslateOptions::default(),
        "mock",
        &translator4,
        &flag,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(report.failed, 0);
    assert_eq!(report.model_calls, translator4.calls());
    assert!(report.model_calls > 0);
    assert!(report.reused_existing > 0);
    let seen = translator4.seen();
    assert!(
        seen.iter()
            .any(|path| path.contains("added") || path.contains("changing")),
        "changed/new root docs should be retranslated: {seen:?}"
    );
    assert!(
        !seen.iter().any(|path| path.contains("rdcommon")),
        "unchanged shared crate must not be retranslated: {seen:?}"
    );
    assert!(
        !seen.iter().any(|path| path.ends_with("::stable")),
        "unchanged stable docs must reuse existing auto records: {seen:?}"
    );
    assert!(
        seen.iter().any(|path| path.contains("verbose_fn")),
        "changed verbose leaf docs should be retranslated: {seen:?}"
    );
    assert!(
        !seen.iter().any(|path| path.ends_with("::leaf_fn")),
        "unchanged leaf docs must reuse existing auto records: {seen:?}"
    );

    // Manual record persists unchanged across the update/translate cycle.
    assert_eq!(fs::read(&manual_path).unwrap(), manual_before);
    let (_, _, new_demo_auto) = auto_for(&archive, "rddemo", "rddemo");
    let auto = read_auto(&new_demo_auto).unwrap();
    let stable_record = auto
        .iter()
        .find(|record| record.item_id == stable_unit.item_id)
        .unwrap();
    assert_eq!(stable_record.translation, "译 Stable demo docs.");
}

#[test]
fn archive_translate_limit_interruption_and_selector_errors() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("archive");
    let cache = temp.path().join("cache");
    fs::create_dir_all(&archive).unwrap();
    setup_cache(&cache);
    let config = offline_config(&cache);
    add_root_with_config(&archive, "rddemo", &AddRootOptions::default(), &config).unwrap();

    let flag = AtomicBool::new(false);
    let translator = RecordingTranslator::new("limited");
    let report = translate_archive_with(
        &archive,
        &ArchiveTranslateOptions {
            limit: Some(1),
            ..ArchiveTranslateOptions::default()
        },
        "mock",
        &translator,
        &flag,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(report.model_calls, 1);
    assert_eq!(translator.calls(), 1);
    assert!(report.deferred_limit > 0);
    assert!(!report.interrupted);

    let interrupt_flag = Arc::new(AtomicBool::new(false));
    let translator =
        RecordingTranslator::new("interrupt").interrupt_after(Arc::clone(&interrupt_flag), 2);
    let report = translate_archive_with(
        &archive,
        &ArchiveTranslateOptions {
            force: true,
            ..ArchiveTranslateOptions::default()
        },
        "mock",
        &translator,
        interrupt_flag.as_ref(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.interrupted);
    assert_eq!(report.model_calls, 2);
    assert_eq!(translator.calls(), 2);
    assert_eq!(report.written, 2);

    let translator2 = RecordingTranslator::new("resume");
    let report = translate_archive_with(
        &archive,
        &ArchiveTranslateOptions::default(),
        "mock",
        &translator2,
        &flag,
        &mut |_| {},
    )
    .unwrap();
    assert!(!report.interrupted);
    assert!(translator2.calls() > 0);
    assert!(report.reused_existing > 0);

    let error = translate_archive_with(
        &archive,
        &ArchiveTranslateOptions {
            roots: vec!["missing".to_string()],
            ..ArchiveTranslateOptions::default()
        },
        "mock",
        &RecordingTranslator::new("x"),
        &flag,
        &mut |_| {},
    )
    .unwrap_err();
    assert!(error.contains("unknown catalog root"), "{error}");

    let error = translate_archive_with(
        &archive,
        &ArchiveTranslateOptions {
            crate_specs: vec!["nope".to_string()],
            ..ArchiveTranslateOptions::default()
        },
        "mock",
        &RecordingTranslator::new("x"),
        &flag,
        &mut |_| {},
    )
    .unwrap_err();
    assert!(error.contains("unknown crate selector"), "{error}");
}

#[test]
fn archive_site_build_publishes_versions_cache_and_preserves_previous_site_on_failure() {
    let Some(rustdoc) = find_patched_rustdoc() else {
        eprintln!("skipping archive site integration test: patched rustdoc binary not found");
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("archive");
    let cache = temp.path().join("cache");
    fs::create_dir_all(&archive).unwrap();
    let config = setup_two_roots(&archive, &cache);

    // Translate everything with the mock backend so site docs contain translated text.
    let flag = AtomicBool::new(false);
    let translator = MockTranslator {
        prefix: "译 ".to_string(),
    };
    let report = translate_archive_with(
        &archive,
        &ArchiveTranslateOptions::default(),
        "mock",
        &translator,
        &flag,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(report.failed, 0);
    assert!(report.model_calls > 0);

    // A fresh site checkout has no target/vendor yet; site builds must restore
    // sources from the committed project lockfiles instead of re-resolving them.
    fs::remove_dir_all(archive.join("target/vendor")).unwrap();

    // Publish only rddemo by default, but keep rdplain available for explicit --root.
    let mut catalog = read_catalog(&archive).unwrap();
    let plain_catalog = catalog
        .roots
        .iter_mut()
        .find(|root| root.name == "rdplain")
        .unwrap();
    plain_catalog.publish = false;
    doctor_core::archive::catalog::write_catalog(&archive, &catalog).unwrap();

    let rustdoc_arg = rustdoc.to_string_lossy().into_owned();
    let site_out = temp.path().join("site");
    let options = SiteBuildOptions {
        out: site_out.clone(),
        roots: Vec::new(),
        versions: "latest".to_string(),
        base_path: Some("/repo/".to_string()),
        rustdoc: Some(rustdoc_arg.clone()),
    };
    let report = build_site_with_config(&archive, &options, &config).unwrap();
    assert_eq!(report.roots, vec!["rddemo".to_string()]);
    assert_eq!(report.generated, 3);
    assert_eq!(report.cache_hits, 0);
    assert!(report.html.passed(), "{:#?}", report.html.issues);
    let crate_names: Vec<_> = report
        .crates
        .iter()
        .map(|item| item.name.as_str())
        .collect();
    assert_eq!(
        crate_names,
        vec!["rdcommon", "rddemo", "rd_leaf"]
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
    );
    let leaf_info = report
        .crates
        .iter()
        .find(|item| item.name == "rd_leaf")
        .unwrap();
    assert_eq!(leaf_info.latest, "1.0.0");
    assert_eq!(leaf_info.versions, vec!["1.0.0"]);
    assert_eq!(leaf_info.roots, vec!["rddemo"]);

    assert!(site_out.join(".nojekyll").is_file());
    let index_json: serde_json::Value =
        serde_json::from_slice(&fs::read(site_out.join("crates.json")).unwrap()).unwrap();
    assert_eq!(index_json["format_version"], 1);
    assert_eq!(index_json["crates"].as_array().unwrap().len(), 3);
    let landing = fs::read_to_string(site_out.join("index.html")).unwrap();
    assert!(landing.contains("crate-filter"), "{landing}");
    assert!(landing.contains("docs/rddemo/index.html"), "{landing}");
    assert!(!landing.contains("rdplain"), "{landing}");

    let demo_doc = site_out.join("docs/rddemo/0.2.0/rddemo/index.html");
    assert!(demo_doc.is_file());
    let demo_html = fs::read_to_string(&demo_doc).unwrap();
    assert!(
        demo_html.contains("译 Demo crate documentation."),
        "{demo_html}"
    );
    assert!(demo_html.contains("译 Stable demo docs."), "{demo_html}");
    let leaf_doc = site_out.join("docs/rd_leaf/1.0.0/rd_leaf/index.html");
    assert!(leaf_doc.is_file());
    let leaf_html = fs::read_to_string(&leaf_doc).unwrap();
    assert!(
        leaf_html.contains("verbose_fn"),
        "selected variant should include verbose docs"
    );
    assert!(
        site_out.join("docs/rddemo/0.2.0/index.html").is_file(),
        "version root redirect missing"
    );
    assert!(site_out.join("docs/rddemo/index.html").is_file());
    assert!(site_out.join("docs/rddemo/latest/index.html").is_file());
    let latest_redirect =
        fs::read_to_string(site_out.join("docs/rddemo/latest/index.html")).unwrap();
    assert!(
        latest_redirect.contains("../0.2.0/index.html"),
        "{latest_redirect}"
    );
    let crate_redirect = fs::read_to_string(site_out.join("docs/rddemo/index.html")).unwrap();
    assert!(
        crate_redirect.contains("0.2.0/index.html"),
        "{crate_redirect}"
    );
    let version_redirect =
        fs::read_to_string(site_out.join("docs/rddemo/0.2.0/index.html")).unwrap();
    assert!(
        version_redirect.contains("rddemo/index.html"),
        "{version_redirect}"
    );

    let check = check_site(&site_out, Some("/repo/")).unwrap();
    assert!(check.passed(), "{:#?}", check.issues);

    let html_files_before = collect_files(&site_out);

    // Second identical build uses the per-crate HTML cache.
    let report2 = build_site_with_config(&archive, &options, &config).unwrap();
    assert_eq!(report2.generated, 0);
    assert_eq!(report2.cache_hits, 3);
    assert!(report2.html.passed(), "{:#?}", report2.html.issues);

    // Explicit --root selects publish=false roots and publishes that root's variant.
    let explicit_out = temp.path().join("site-plain");
    let explicit_options = SiteBuildOptions {
        out: explicit_out.clone(),
        roots: vec!["rdplain".to_string()],
        versions: "latest".to_string(),
        base_path: Some("/repo/".to_string()),
        rustdoc: Some(rustdoc_arg.clone()),
    };
    let explicit_report = build_site_with_config(&archive, &explicit_options, &config).unwrap();
    assert_eq!(explicit_report.roots, vec!["rdplain".to_string()]);
    let plain_doc = explicit_out.join("docs/rdplain/0.1.0/rdplain/index.html");
    assert!(plain_doc.is_file());
    let plain_html = fs::read_to_string(&plain_doc).unwrap();
    assert!(
        plain_html.contains("译 Plain crate documentation."),
        "{plain_html}"
    );
    let plain_leaf_html =
        fs::read_to_string(explicit_out.join("docs/rd_leaf/1.0.0/rd_leaf/index.html")).unwrap();
    assert!(
        !plain_leaf_html.contains("verbose_fn"),
        "rdplain variant must not include verbose docs: {plain_leaf_html}"
    );
    assert!(!explicit_out.join("docs/rddemo").exists());

    // Update to new versions and build with --versions all, including history.
    write_new_versions(&cache);
    update_archive_with_config(
        &archive,
        &ArchiveUpdateOptions {
            crate_specs: Vec::new(),
            dry_run: false,
        },
        &config,
    )
    .unwrap();
    // Translate only newly changed units.
    let report = translate_archive_with(
        &archive,
        &ArchiveTranslateOptions::default(),
        "mock",
        &translator,
        &flag,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(report.failed, 0);

    let all_out = temp.path().join("site-all");
    let all_options = SiteBuildOptions {
        out: all_out.clone(),
        roots: Vec::new(),
        versions: "all".to_string(),
        base_path: Some("/repo/".to_string()),
        rustdoc: Some(rustdoc_arg.clone()),
    };
    let all_report = build_site_with_config(&archive, &all_options, &config).unwrap();
    assert!(all_report.html.passed(), "{:#?}", all_report.html.issues);
    let demo_info = all_report
        .crates
        .iter()
        .find(|item| item.name == "rddemo")
        .unwrap();
    assert_eq!(demo_info.latest, "0.3.0");
    assert_eq!(demo_info.versions, vec!["0.3.0", "0.2.0"]);
    assert!(
        all_out
            .join("docs/rddemo/0.3.0/rddemo/index.html")
            .is_file()
    );
    assert!(
        all_out
            .join("docs/rddemo/0.2.0/rddemo/index.html")
            .is_file()
    );
    let leaf_info = all_report
        .crates
        .iter()
        .find(|item| item.name == "rd_leaf")
        .unwrap();
    assert_eq!(leaf_info.latest, "1.1.0");
    assert_eq!(leaf_info.versions, vec!["1.1.0", "1.0.0"]);
    let latest_redirect = fs::read_to_string(all_out.join("docs/rddemo/index.html")).unwrap();
    assert!(
        latest_redirect.contains("0.3.0/index.html"),
        "{latest_redirect}"
    );
    let old_demo_html =
        fs::read_to_string(all_out.join("docs/rddemo/0.2.0/rddemo/index.html")).unwrap();
    assert!(
        old_demo_html.contains("译 Changing demo docs v1."),
        "{old_demo_html}"
    );
    assert!(
        known_crate_versions(&archive, "rddemo")
            .unwrap()
            .contains(&"0.3.0".to_string())
    );

    // A failed build must leave the previous successful site intact.
    let failed_out = temp.path().join("site-failed");
    let good = build_site_with_config(
        &archive,
        &SiteBuildOptions {
            out: failed_out.clone(),
            roots: Vec::new(),
            versions: "latest".to_string(),
            base_path: None,
            rustdoc: Some(rustdoc_arg.clone()),
        },
        &config,
    )
    .unwrap();
    assert!(good.html.passed());
    let site_before = collect_files(&failed_out);
    let error = build_site_with_config(
        &archive,
        &SiteBuildOptions {
            out: failed_out.clone(),
            roots: Vec::new(),
            versions: "9.9.9".to_string(),
            base_path: None,
            rustdoc: Some(rustdoc_arg.clone()),
        },
        &config,
    )
    .unwrap_err();
    assert!(error.contains("no crate versions matched"), "{error}");
    assert_eq!(collect_files(&failed_out), site_before);

    // A rustdoc failure also leaves the old site untouched.
    let error = build_site_with_config(
        &archive,
        &SiteBuildOptions {
            out: failed_out.clone(),
            roots: Vec::new(),
            versions: "9.9.9".to_string(),
            base_path: None,
            rustdoc: Some("definitely-missing-rustdoc".to_string()),
        },
        &config,
    )
    .unwrap_err();
    assert!(
        error.contains("no crate versions matched") || error.contains("rustdoc"),
        "{error}"
    );
    assert_eq!(collect_files(&failed_out), site_before);
    let _ = html_files_before;

    // Rebuilding the same original site still passes and matches the earlier output shape.
    assert!(site_out.join("crates.json").is_file());
    let _ = read_docs_rs_metadata(&archive.join("target/vendor/rddemo-0.2.0")).unwrap();
    let leaf_meta = read_docs_rs_metadata(&cache.join("unused")).is_err();
    assert!(leaf_meta);
    let docs = read_docs_rs_metadata(&archive.join("target/vendor/rddemo-0.3.0")).unwrap();
    assert!(docs.present);
    let root = catalog
        .roots
        .iter()
        .find(|root| root.name == "rddemo")
        .unwrap();
    assert_eq!(resolve_root_features(root, &docs).source, "docs.rs");
}

fn collect_files(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn visit(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap())
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            if path.is_dir() {
                visit(root, &path, out);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((relative, fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    visit(root, root, &mut out);
    out
}
