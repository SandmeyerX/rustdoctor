use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use doctor_core::project::sync::{SyncReport, TargetOverrides, init_project, sync_project};
use doctor_core::project::{
    AutoRecord, AutoStatus, CrateRole, DepMode, DepsConfig, ManualRecord, ProjectUnit, SelectedBy,
    auto_path, manual_path, project_status, read_auto, read_manifest, read_project_units,
    units_path, write_auto, write_manual,
};

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn summary_keys(report: &SyncReport) -> BTreeSet<String> {
    report
        .crates
        .iter()
        .map(|summary| summary.crate_key.clone())
        .collect()
}

fn generated_keys(report: &SyncReport) -> BTreeSet<String> {
    report
        .crates
        .iter()
        .filter(|summary| summary.generated)
        .map(|summary| summary.crate_key.clone())
        .collect()
}

fn selection_override(mode: DepMode) -> TargetOverrides {
    TargetOverrides {
        deps: Some(DepsConfig {
            mode,
            explicit: Vec::new(),
        }),
        ..TargetOverrides::default()
    }
}

fn unit_by_suffix<'a>(units: &'a [ProjectUnit], suffix: &str) -> &'a ProjectUnit {
    units
        .iter()
        .find(|unit| unit.path.ends_with(suffix))
        .unwrap_or_else(|| {
            panic!(
                "missing unit ending with {suffix}; paths: {:?}",
                units.iter().map(|unit| &unit.path).collect::<Vec<_>>()
            )
        })
}

fn auto_record(unit: &ProjectUnit, status: AutoStatus, translation: &str) -> AutoRecord {
    AutoRecord {
        item_id: unit.item_id.clone(),
        path: unit.path.clone(),
        kind: unit.kind.clone(),
        source_hash: unit.source_hash.clone(),
        translation: translation.to_string(),
        status,
        backend: "mock".to_string(),
        error: (status == AutoStatus::Error).then(|| "boom".to_string()),
    }
}

fn manual_record(unit: &ProjectUnit, translation: &str) -> ManualRecord {
    ManualRecord {
        item_id: unit.item_id.clone(),
        path: unit.path.clone(),
        kind: unit.kind.clone(),
        source_hash: unit.source_hash.clone(),
        source: unit.source.clone(),
        translation: translation.to_string(),
        note: None,
    }
}

struct Fixture {
    ws_manifest: PathBuf,
    lib_a_manifest: PathBuf,
    lib_a_src: PathBuf,
}

impl Fixture {
    fn new(base: &Path) -> Self {
        let ws = base.join("ws");
        let app = ws.join("app");
        let lib_a = base.join("lib_a");
        let lib_b = base.join("lib_b");
        let unused = base.join("unused");

        write_file(
            &ws.join("Cargo.toml"),
            "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
        );
        write_file(
            &app.join("Cargo.toml"),
            r#"[package]
name = "app"
version = "0.1.0"
edition = "2021"

[dependencies]
lib_a = { path = "../../lib_a" }
unused = { path = "../../unused" }
"#,
        );
        write_file(
            &app.join("src/lib.rs"),
            r#"pub use lib_a;

/// Root only function.
pub fn root_only() {}
"#,
        );

        let lib_a_manifest = lib_a.join("Cargo.toml");
        write_file(
            &lib_a_manifest,
            r#"[package]
name = "lib_a"
version = "0.1.0"
edition = "2021"

[dependencies]
lib_b = { path = "../lib_b" }
"#,
        );
        let lib_a_src = lib_a.join("src/lib.rs");
        write_file(
            &lib_a_src,
            r#"pub use lib_b;

/// Shared documentation.
pub fn shared() {}

/// Changing documentation v1.
pub fn changing() {}

/// Removed documentation.
pub fn removed() {}

/// Error documentation.
pub fn errored() {}
"#,
        );

        write_file(
            &lib_b.join("Cargo.toml"),
            r#"[package]
name = "lib_b"
version = "0.1.0"
edition = "2021"
"#,
        );
        write_file(
            &lib_b.join("src/lib.rs"),
            "/// Beta documentation.\npub fn beta() {}\n",
        );

        write_file(
            &unused.join("Cargo.toml"),
            r#"[package]
name = "unused"
version = "0.1.0"
edition = "2021"
"#,
        );
        write_file(
            &unused.join("src/lib.rs"),
            "/// Unused documentation.\npub fn unused_item() {}\n",
        );

        Self {
            ws_manifest: ws.join("Cargo.toml"),
            lib_a_manifest,
            lib_a_src,
        }
    }

    fn init(&self, project: &Path) -> SyncReport {
        init_project(
            project,
            &TargetOverrides {
                manifest_path: Some(self.ws_manifest.clone()),
                package: Some("app".to_string()),
                ..TargetOverrides::default()
            },
        )
        .unwrap()
    }
}

#[test]
fn auto_discovers_reexport_closure_and_skips_unrelated_reachable_dependencies() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(temp.path());
    let project = temp.path().join("project");

    let report = fixture.init(&project);
    assert_eq!(
        summary_keys(&report),
        BTreeSet::from([
            "app@0.1.0".to_string(),
            "lib_a@0.1.0".to_string(),
            "lib_b@0.1.0".to_string(),
        ])
    );
    assert_eq!(generated_keys(&report), summary_keys(&report));
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);

    let manifest = read_manifest(&project).unwrap();
    assert_eq!(manifest.target.deps.mode, DepMode::Auto);
    assert!(manifest.target.deps.explicit.is_empty());
    assert!(!manifest.crates.contains_key("unused@0.1.0"));
    assert!(!project.join("crates").join("unused@0.1.0").exists());
    assert!(!project.join("manual").exists());

    let root = &manifest.crates["app@0.1.0"];
    assert_eq!(root.role, CrateRole::Root);
    assert_eq!(root.selected_by, SelectedBy::Root);
    assert_eq!(root.reexport_crates, vec!["lib_a".to_string()]);
    let lib_a = &manifest.crates["lib_a@0.1.0"];
    assert_eq!(lib_a.role, CrateRole::Dep);
    assert_eq!(lib_a.selected_by, SelectedBy::Auto);
    assert_eq!(lib_a.reexport_crates, vec!["lib_b".to_string()]);
    let lib_b = &manifest.crates["lib_b@0.1.0"];
    assert_eq!(lib_b.selected_by, SelectedBy::Auto);
    assert!(lib_b.reexport_crates.is_empty());

    let root_units = read_project_units(&units_path(&project, root).unwrap()).unwrap();
    assert_eq!(root_units.len(), 1, "{root_units:?}");
    assert!(root_units[0].path.ends_with("::root_only"));
    let lib_a_units = read_project_units(&units_path(&project, lib_a).unwrap()).unwrap();
    assert_eq!(lib_a_units.len(), 4, "{lib_a_units:?}");
    let lib_b_units = read_project_units(&units_path(&project, lib_b).unwrap()).unwrap();
    assert_eq!(lib_b_units.len(), 1, "{lib_b_units:?}");
    assert!(lib_b_units[0].path.ends_with("::beta"));

    let report = sync_project(&project, &TargetOverrides::default(), false).unwrap();
    assert!(generated_keys(&report).is_empty());
    assert_eq!(
        summary_keys(&report),
        BTreeSet::from([
            "app@0.1.0".to_string(),
            "lib_a@0.1.0".to_string(),
            "lib_b@0.1.0".to_string(),
        ])
    );
}

#[test]
fn auto_discovery_rejects_ambiguous_multi_version_reexport() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let ws = base.join("ws");
    let app = ws.join("app");
    write_file(
        &ws.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
    );
    write_file(
        &app.join("Cargo.toml"),
        r#"[package]
name = "app"
version = "0.1.0"
edition = "2021"

[dependencies]
multi_v1 = { package = "multi", path = "../../multi1" }
multi_v2 = { package = "multi", path = "../../multi2" }
"#,
    );
    write_file(&app.join("src/lib.rs"), "pub use multi_v1::multi_one;\n");
    for (dir, version, item) in [
        ("multi1", "0.1.0", "multi_one"),
        ("multi2", "0.2.0", "multi_two"),
    ] {
        let package = base.join(dir);
        write_file(
            &package.join("Cargo.toml"),
            &format!("[package]\nname = \"multi\"\nversion = \"{version}\"\nedition = \"2021\"\n"),
        );
        write_file(
            &package.join("src/lib.rs"),
            &format!("/// {item}.\npub fn {item}() {{}}\n"),
        );
    }

    let project = base.join("project");
    let error = init_project(
        &project,
        &TargetOverrides {
            manifest_path: Some(ws.join("Cargo.toml")),
            package: Some("app".to_string()),
            ..TargetOverrides::default()
        },
    )
    .unwrap_err();
    assert!(error.contains("ambiguous"), "{error}");
    assert!(error.contains("multi@0.1.0"), "{error}");
    assert!(error.contains("multi@0.2.0"), "{error}");
    assert!(
        error.contains("--deps list --dep multi@<version>"),
        "{error}"
    );
    assert!(!project.join("manifest.json").exists());
}

#[test]
fn sync_applies_diff_cross_version_auto_reuse_manual_states_and_inactive_retention() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(temp.path());
    let project = temp.path().join("project");
    fixture.init(&project);

    // Seed translations for lib_a@0.1.0.
    let manifest = read_manifest(&project).unwrap();
    let old_entry = manifest.crates["lib_a@0.1.0"].clone();
    let old_units = read_project_units(&units_path(&project, &old_entry).unwrap()).unwrap();
    assert_eq!(old_units.len(), 4, "{old_units:?}");
    let shared = unit_by_suffix(&old_units, "::shared").clone();
    let changing = unit_by_suffix(&old_units, "::changing").clone();
    let removed = unit_by_suffix(&old_units, "::removed").clone();
    let errored = unit_by_suffix(&old_units, "::errored").clone();

    let old_auto_path = auto_path(&project, &old_entry).unwrap();
    write_auto(
        &old_auto_path,
        &[
            auto_record(&shared, AutoStatus::Ok, "shared auto v1"),
            auto_record(&changing, AutoStatus::Ok, "changing auto v1"),
            auto_record(&removed, AutoStatus::Ok, "removed auto v1"),
            auto_record(&errored, AutoStatus::Error, ""),
        ],
    )
    .unwrap();

    let manual_file = manual_path(&project, "lib_a").unwrap();
    write_manual(
        &manual_file,
        &[
            manual_record(&shared, "shared manual"),
            manual_record(&changing, "changing manual v1"),
            manual_record(&removed, "removed manual"),
        ],
    )
    .unwrap();
    let manual_before = fs::read(&manual_file).unwrap();

    // Same-version source change: diff + same-directory auto filtering and
    // manual active/stale/obsolete classification.
    write_file(
        &fixture.lib_a_src,
        r#"pub use lib_b;

/// Shared documentation.
pub fn shared() {}

/// Changing documentation v2a.
pub fn changing() {}

/// Added documentation.
pub fn added() {}

/// Error documentation.
pub fn errored() {}
"#,
    );
    let report = sync_project(&project, &TargetOverrides::default(), false).unwrap();
    assert_eq!(
        generated_keys(&report),
        BTreeSet::from(["lib_a@0.1.0".to_string()])
    );
    let summary = report
        .crates
        .iter()
        .find(|summary| summary.crate_key == "lib_a@0.1.0")
        .unwrap();
    assert_eq!(summary.units, 4);
    assert_eq!(summary.added, 1, "{summary:?}");
    assert_eq!(summary.removed, 1, "{summary:?}");
    assert_eq!(summary.changed, 1, "{summary:?}");
    assert_eq!(summary.unchanged, 2, "{summary:?}");
    assert_eq!(summary.auto_ok, 1, "{summary:?}");
    assert_eq!(summary.auto_error, 1, "{summary:?}");
    assert_eq!(summary.manual_active, 1, "{summary:?}");
    assert_eq!(summary.manual_stale, 1, "{summary:?}");
    assert_eq!(summary.manual_obsolete, 1, "{summary:?}");
    assert_eq!(summary.manual_conflict, 0, "{summary:?}");
    assert_eq!(summary.pending, 3, "{summary:?}");
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);

    let same_dir_units = read_project_units(&units_path(&project, &old_entry).unwrap()).unwrap();
    let changing_v2a = unit_by_suffix(&same_dir_units, "::changing").clone();
    let auto_after_same_dir = read_auto(&old_auto_path).unwrap();
    assert_eq!(auto_after_same_dir.len(), 2, "{auto_after_same_dir:?}");
    assert!(
        auto_after_same_dir
            .iter()
            .any(|record| record.item_id == shared.item_id
                && record.translation == "shared auto v1"
                && record.status == AutoStatus::Ok)
    );
    assert!(
        auto_after_same_dir
            .iter()
            .any(|record| record.item_id == errored.item_id && record.status == AutoStatus::Error)
    );
    assert!(
        !auto_after_same_dir
            .iter()
            .any(|record| record.item_id == changing.item_id || record.item_id == removed.item_id)
    );

    // Simulate translating the changed item before the version bump; this
    // record must be dropped when its source changes again in the new version.
    let mut translated_v2a = auto_after_same_dir;
    translated_v2a.push(auto_record(
        &changing_v2a,
        AutoStatus::Ok,
        "changing auto v2a",
    ));
    write_auto(&old_auto_path, &translated_v2a).unwrap();

    // Version bump with another source change: new crate_key/dir, matching
    // auto reused from the old version, changed/new/error items left pending,
    // manual states visible from the new version's perspective.
    write_file(
        &fixture.lib_a_manifest,
        r#"[package]
name = "lib_a"
version = "0.2.0"
edition = "2021"

[dependencies]
lib_b = { path = "../lib_b" }
"#,
    );
    write_file(
        &fixture.lib_a_src,
        r#"pub use lib_b;

/// Shared documentation.
pub fn shared() {}

/// Changing documentation v2b.
pub fn changing() {}

/// Added documentation.
pub fn added() {}

/// New v2 documentation.
pub fn new_v2() {}

/// Error documentation.
pub fn errored() {}
"#,
    );
    let report = sync_project(&project, &TargetOverrides::default(), false).unwrap();
    assert_eq!(
        generated_keys(&report),
        BTreeSet::from(["lib_a@0.2.0".to_string()])
    );
    assert_eq!(
        summary_keys(&report),
        BTreeSet::from([
            "app@0.1.0".to_string(),
            "lib_a@0.2.0".to_string(),
            "lib_b@0.1.0".to_string(),
        ])
    );
    let summary = report
        .crates
        .iter()
        .find(|summary| summary.crate_key == "lib_a@0.2.0")
        .unwrap();
    assert_eq!(summary.units, 5, "{summary:?}");
    assert_eq!(summary.added, 5, "{summary:?}");
    assert_eq!(summary.removed, 0, "{summary:?}");
    assert_eq!(summary.changed, 0, "{summary:?}");
    assert_eq!(summary.unchanged, 0, "{summary:?}");
    assert_eq!(summary.auto_ok, 1, "{summary:?}");
    assert_eq!(summary.auto_error, 0, "{summary:?}");
    assert_eq!(summary.manual_active, 1, "{summary:?}");
    assert_eq!(summary.manual_stale, 1, "{summary:?}");
    assert_eq!(summary.manual_obsolete, 1, "{summary:?}");
    assert_eq!(summary.manual_conflict, 0, "{summary:?}");
    assert_eq!(summary.pending, 4, "{summary:?}");
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);

    let manifest = read_manifest(&project).unwrap();
    assert_eq!(manifest.crates.len(), 4);
    assert_eq!(manifest.root_crate_key, "app@0.1.0");
    assert!(manifest.crates["app@0.1.0"].active);
    assert!(manifest.crates["lib_b@0.1.0"].active);
    assert!(manifest.crates["lib_a@0.2.0"].active);
    assert!(!manifest.crates["lib_a@0.1.0"].active);
    assert!(project.join("crates").join("lib_a@0.1.0").is_dir());
    assert!(project.join("crates").join("lib_a@0.2.0").is_dir());
    assert!(old_auto_path.is_file());
    assert!(units_path(&project, &old_entry).unwrap().is_file());

    let new_entry = manifest.crates["lib_a@0.2.0"].clone();
    let new_auto = read_auto(&auto_path(&project, &new_entry).unwrap()).unwrap();
    assert_eq!(new_auto.len(), 1, "{new_auto:?}");
    assert_eq!(new_auto[0].item_id, shared.item_id);
    assert_eq!(new_auto[0].source_hash, shared.source_hash);
    assert_eq!(new_auto[0].translation, "shared auto v1");
    assert_eq!(new_auto[0].path, shared.path);
    assert_eq!(new_auto[0].kind, shared.kind);

    // project status filters inactive crates by default and includes them
    // with --all-crates, with counts computed per version.
    let status = project_status(&project, false).unwrap();
    let keys: Vec<&str> = status
        .crates
        .iter()
        .map(|entry| entry.crate_key.as_str())
        .collect();
    assert_eq!(keys, vec!["app@0.1.0", "lib_a@0.2.0", "lib_b@0.1.0"]);
    let new_status = &status.crates[1];
    assert_eq!(new_status.counts.units, 5);
    assert_eq!(new_status.counts.auto_ok, 1);
    assert_eq!(new_status.counts.auto_error, 0);
    assert_eq!(new_status.counts.manual_active, 1);
    assert_eq!(new_status.counts.manual_stale, 1);
    assert_eq!(new_status.counts.manual_obsolete, 1);
    assert_eq!(new_status.counts.pending, 4);
    assert_eq!(new_status.fingerprint_status, "ok");
    assert!(status.warnings.is_empty());

    let all_status = project_status(&project, true).unwrap();
    let keys: Vec<&str> = all_status
        .crates
        .iter()
        .map(|entry| entry.crate_key.as_str())
        .collect();
    assert_eq!(
        keys,
        vec!["app@0.1.0", "lib_a@0.1.0", "lib_a@0.2.0", "lib_b@0.1.0"]
    );
    let old_status = &all_status.crates[1];
    assert!(!old_status.active);
    assert_eq!(old_status.counts.units, 4);
    assert_eq!(old_status.counts.auto_ok, 2);
    assert_eq!(old_status.counts.auto_error, 1);
    assert_eq!(old_status.counts.manual_active, 1);
    assert_eq!(old_status.counts.manual_stale, 1);
    assert_eq!(old_status.counts.manual_obsolete, 1);
    assert_eq!(old_status.counts.pending, 2);
    assert_eq!(old_status.fingerprint_status, "ok");

    // Removing dependencies leaves the old version/core dirs and manual file
    // intact as inactive history; re-enabling auto reuses cached outputs.
    let report = sync_project(&project, &selection_override(DepMode::None), false).unwrap();
    assert_eq!(
        summary_keys(&report),
        BTreeSet::from(["app@0.1.0".to_string()])
    );
    assert!(generated_keys(&report).is_empty());
    let manifest = read_manifest(&project).unwrap();
    assert!(manifest.crates["app@0.1.0"].active);
    assert!(!manifest.crates["lib_a@0.2.0"].active);
    assert!(!manifest.crates["lib_b@0.1.0"].active);
    assert!(project.join("crates").join("lib_a@0.2.0").is_dir());
    assert!(old_auto_path.is_file());
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);
    let status = project_status(&project, false).unwrap();
    assert_eq!(status.crates.len(), 1);
    assert_eq!(status.crates[0].crate_key, "app@0.1.0");
    let all_status = project_status(&project, true).unwrap();
    let inactive = all_status
        .crates
        .iter()
        .find(|entry| entry.crate_key == "lib_a@0.2.0")
        .unwrap();
    assert!(!inactive.active);
    assert_eq!(inactive.counts.manual_active, 1);

    let report = sync_project(&project, &selection_override(DepMode::Auto), false).unwrap();
    assert_eq!(
        summary_keys(&report),
        BTreeSet::from([
            "app@0.1.0".to_string(),
            "lib_a@0.2.0".to_string(),
            "lib_b@0.1.0".to_string(),
        ])
    );
    assert!(
        generated_keys(&report).is_empty(),
        "{:?}",
        generated_keys(&report)
    );
    let manifest = read_manifest(&project).unwrap();
    assert!(manifest.crates["lib_a@0.2.0"].active);
    assert!(manifest.crates["lib_b@0.1.0"].active);
    let summary = report
        .crates
        .iter()
        .find(|summary| summary.crate_key == "lib_a@0.2.0")
        .unwrap();
    assert_eq!(summary.auto_ok, 1, "{summary:?}");
    assert_eq!(summary.manual_active, 1, "{summary:?}");
    assert_eq!(summary.manual_stale, 1, "{summary:?}");
    assert_eq!(summary.manual_obsolete, 1, "{summary:?}");
    assert_eq!(summary.manual_conflict, 0, "{summary:?}");
    assert_eq!(summary.pending, 4, "{summary:?}");

    // A conflicting duplicate in the shared manual file is reported and
    // counted, keeps the first record, and is never rewritten by sync.
    let shared_manual = read_manual_records(&manual_file)
        .into_iter()
        .find(|record| record.item_id == shared.item_id && record.source_hash == shared.source_hash)
        .unwrap();
    let mut conflicting = shared_manual;
    conflicting.translation = "shared manual conflict".to_string();
    let mut raw = String::from_utf8(manual_before.clone()).unwrap();
    raw.push_str(&serde_json::to_string(&conflicting).unwrap());
    raw.push('\n');
    write_file(&manual_file, &raw);
    let conflict_bytes = fs::read(&manual_file).unwrap();

    let report = sync_project(&project, &TargetOverrides::default(), false).unwrap();
    assert!(generated_keys(&report).is_empty());
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("shared manual file") && warning.contains("conflict")),
        "{:?}",
        report.warnings
    );
    let summary = report
        .crates
        .iter()
        .find(|summary| summary.crate_key == "lib_a@0.2.0")
        .unwrap();
    assert_eq!(summary.manual_active, 1, "{summary:?}");
    assert_eq!(summary.manual_conflict, 1, "{summary:?}");
    assert_eq!(summary.manual_stale, 1, "{summary:?}");
    assert_eq!(summary.manual_obsolete, 1, "{summary:?}");
    assert_eq!(summary.pending, 4, "{summary:?}");
    assert_eq!(fs::read(&manual_file).unwrap(), conflict_bytes);

    let status = project_status(&project, false).unwrap();
    assert!(!status.warnings.is_empty());
    let new_status = status
        .crates
        .iter()
        .find(|entry| entry.crate_key == "lib_a@0.2.0")
        .unwrap();
    assert_eq!(new_status.counts.manual_conflict, 1);
    assert_eq!(new_status.counts.manual_active, 1);
}

fn read_manual_records(path: &Path) -> Vec<ManualRecord> {
    doctor_core::project::read_manual(path).unwrap()
}
