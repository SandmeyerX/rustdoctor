use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use doctor_core::project::sync::{SyncReport, TargetOverrides, init_project, sync_project};
use doctor_core::project::{
    DepMode, DepsConfig, ProjectUnit, manifest_path, read_manifest, read_project_units, units_path,
};

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn crate_paths(project_dir: &Path, key: &str) -> Vec<String> {
    let manifest = read_manifest(project_dir).unwrap();
    let entry = manifest.crates.get(key).unwrap();
    let units: Vec<ProjectUnit> =
        read_project_units(&units_path(project_dir, entry).unwrap()).unwrap();
    units.into_iter().map(|unit| unit.path).collect()
}

fn has_item(paths: &[String], item: &str) -> bool {
    paths
        .iter()
        .any(|path| path == item || path.ends_with(&format!("::{item}")))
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

fn assert_no_temp_lock_dirs(target_dir: &Path) {
    if !target_dir.is_dir() {
        return;
    }
    let leftovers: Vec<String> = fs::read_dir(target_dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".rustdoctor-lock-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "leftover isolated lock dirs: {leftovers:?}"
    );
}

struct Fixture {
    ws_manifest: PathBuf,
    app_src: PathBuf,
    member_src: PathBuf,
    ext_src: PathBuf,
}

impl Fixture {
    fn new(base: &Path) -> Self {
        let ws = base.join("ws");
        let app = ws.join("app");
        let member = ws.join("member");
        let ext = base.join("ext_dep");
        let leaf = base.join("leaf");

        write_file(
            &ws.join("Cargo.toml"),
            r#"[workspace]
members = ["app", "member"]
resolver = "2"
"#,
        );
        write_file(
            &app.join("Cargo.toml"),
            r#"[package]
name = "app"
version = "0.1.0"
edition = "2021"

[features]
default = ["root_default"]
root_default = []
boost = ["member/boost", "ext_dep/boost"]

[dependencies]
member = { path = "../member", default-features = false, features = ["extra"] }
ext_dep = { path = "../../ext_dep", default-features = false, features = ["extra"] }
multi1 = { package = "multi", path = "../../multi1" }
multi2 = { package = "multi", path = "../../multi2" }

[dev-dependencies]
dev_dep = { path = "../../dev_dep" }

[build-dependencies]
build_dep = { path = "../../build_dep" }

[target.'cfg(any())'.dependencies]
never_dep = { path = "../../never_dep" }
"#,
        );
        let app_src = app.join("src/lib.rs");
        write_file(
            &app_src,
            r#"/// Root always available.
pub fn root_always() {}

#[cfg(feature = "root_default")]
/// Root default feature.
pub fn root_default_only() {}

#[cfg(feature = "boost")]
/// Root boost feature.
pub fn root_boost_only() {}
"#,
        );
        write_file(
            &app.join("build.rs"),
            "fn main() {\n    println!(\"cargo:rerun-if-changed=build.rs\");\n}\n",
        );

        write_file(
            &member.join("Cargo.toml"),
            r#"[package]
name = "member"
version = "0.1.0"
edition = "2021"

[features]
default = ["base"]
base = []
extra = []
boost = []
"#,
        );
        let member_src = member.join("src/lib.rs");
        write_file(
            &member_src,
            r#"/// Member always available.
pub fn member_always() {}

#[cfg(feature = "base")]
/// Member default feature.
pub fn base_only() {}

#[cfg(feature = "extra")]
/// Member extra feature.
pub fn extra_only() {}

#[cfg(feature = "boost")]
/// Member boost feature.
pub fn boost_only() {}
"#,
        );

        write_file(
            &ext.join("Cargo.toml"),
            r#"[package]
name = "ext_dep"
version = "0.1.0"
edition = "2021"

[features]
default = ["base"]
base = []
extra = []
boost = ["leaf/boost"]

[dependencies]
leaf = { path = "../leaf" }
"#,
        );
        let ext_src = ext.join("src/lib.rs");
        write_file(
            &ext_src,
            r#"/// External always available.
pub fn ext_always() {}

#[cfg(feature = "base")]
/// External default feature.
pub fn base_only() {}

#[cfg(feature = "extra")]
/// External extra feature.
pub fn extra_only() {}

#[cfg(feature = "boost")]
/// External boost feature.
pub fn boost_only() {}
"#,
        );

        write_file(
            &leaf.join("Cargo.toml"),
            r#"[package]
name = "leaf"
version = "0.1.0"
edition = "2021"

[features]
default = []
boost = []
"#,
        );
        write_file(
            &leaf.join("src/lib.rs"),
            r#"/// Leaf always available.
pub fn leaf_always() {}

#[cfg(feature = "boost")]
/// Leaf boost feature.
pub fn leaf_boost_only() {}
"#,
        );

        for (dir, name, item) in [
            ("dev_dep", "dev_dep", "dev_only"),
            ("build_dep", "build_dep", "build_only"),
            ("never_dep", "never_dep", "never_only"),
        ] {
            let package_dir = base.join(dir);
            write_file(
                &package_dir.join("Cargo.toml"),
                &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            );
            write_file(
                &package_dir.join("src/lib.rs"),
                &format!("/// {name}.\npub fn {item}() {{}}\n"),
            );
        }

        for (dir, version, item) in [
            ("multi1", "0.1.0", "multi_one"),
            ("multi2", "0.2.0", "multi_two"),
        ] {
            let package_dir = base.join(dir);
            write_file(
                &package_dir.join("Cargo.toml"),
                &format!(
                    "[package]\nname = \"multi\"\nversion = \"{version}\"\nedition = \"2021\"\n"
                ),
            );
            write_file(
                &package_dir.join("src/lib.rs"),
                &format!("/// {item}.\npub fn {item}() {{}}\n"),
            );
        }

        Self {
            ws_manifest: ws.join("Cargo.toml"),
            app_src,
            member_src,
            ext_src,
        }
    }
}

fn selection_override(mode: DepMode, explicit: &[&str]) -> TargetOverrides {
    TargetOverrides {
        deps: Some(DepsConfig {
            mode,
            explicit: explicit.iter().map(|spec| (*spec).to_string()).collect(),
        }),
        ..TargetOverrides::default()
    }
}

#[test]
fn project_sync_stage1_selects_features_caches_and_recovers() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(temp.path());
    let project = temp.path().join("project");

    let report = init_project(
        &project,
        &TargetOverrides {
            manifest_path: Some(fixture.ws_manifest.clone()),
            package: Some("app".to_string()),
            deps: Some(DepsConfig {
                mode: DepMode::None,
                explicit: Vec::new(),
            }),
            ..TargetOverrides::default()
        },
    )
    .unwrap();
    assert_eq!(report.crates.len(), 1);
    assert_eq!(
        summary_keys(&report),
        BTreeSet::from(["app@0.1.0".to_string()])
    );
    assert_eq!(
        generated_keys(&report),
        BTreeSet::from(["app@0.1.0".to_string()])
    );
    let root_paths = crate_paths(&project, "app@0.1.0");
    assert!(has_item(&root_paths, "root_always"), "{root_paths:?}");
    assert!(has_item(&root_paths, "root_default_only"), "{root_paths:?}");
    assert!(!has_item(&root_paths, "root_boost_only"), "{root_paths:?}");
    assert!(!project.join("manual").exists());

    // Same manifest source / features can be cached.
    let report = sync_project(&project, &TargetOverrides::default(), false).unwrap();
    assert_eq!(
        summary_keys(&report),
        BTreeSet::from(["app@0.1.0".to_string()])
    );
    assert!(generated_keys(&report).is_empty());

    // list selects only the requested dependency.
    let report = sync_project(
        &project,
        &selection_override(DepMode::List, &["member"]),
        false,
    )
    .unwrap();
    assert_eq!(
        summary_keys(&report),
        BTreeSet::from(["app@0.1.0".to_string(), "member@0.1.0".to_string()])
    );
    assert_eq!(
        generated_keys(&report),
        BTreeSet::from(["member@0.1.0".to_string()])
    );
    let manifest = read_manifest(&project).unwrap();
    assert!(
        manifest.crates["member@0.1.0"]
            .resolved_features
            .contains(&"extra".to_string())
    );
    let member_paths = crate_paths(&project, "member@0.1.0");
    assert!(has_item(&member_paths, "member_always"), "{member_paths:?}");
    assert!(has_item(&member_paths, "extra_only"), "{member_paths:?}");
    assert!(!has_item(&member_paths, "boost_only"), "{member_paths:?}");
    assert!(!manifest.crates.contains_key("ext_dep@0.1.0"));

    // Ambiguous --dep spec fails before touching manifest or units.
    let manifest_before_failure = fs::read(manifest_path(&project)).unwrap();
    let error = sync_project(
        &project,
        &selection_override(DepMode::List, &["multi"]),
        false,
    )
    .unwrap_err();
    assert!(error.contains("ambiguous"), "{error}");
    assert_eq!(
        fs::read(manifest_path(&project)).unwrap(),
        manifest_before_failure
    );

    // all selects normal reachable libs, excluding dev/build/target-inactive edges.
    let report = sync_project(&project, &selection_override(DepMode::All, &[]), false).unwrap();
    assert_eq!(
        summary_keys(&report),
        BTreeSet::from([
            "app@0.1.0".to_string(),
            "ext_dep@0.1.0".to_string(),
            "leaf@0.1.0".to_string(),
            "member@0.1.0".to_string(),
            "multi@0.1.0".to_string(),
            "multi@0.2.0".to_string(),
        ])
    );
    assert_eq!(
        generated_keys(&report),
        BTreeSet::from([
            "ext_dep@0.1.0".to_string(),
            "leaf@0.1.0".to_string(),
            "multi@0.1.0".to_string(),
            "multi@0.2.0".to_string(),
        ])
    );
    let manifest = read_manifest(&project).unwrap();
    for excluded in ["dev_dep@0.1.0", "build_dep@0.1.0", "never_dep@0.1.0"] {
        assert!(!manifest.crates.contains_key(excluded), "{excluded}");
    }
    assert!(manifest.crates.values().all(|entry| entry.active));
    assert_eq!(
        manifest.crates["ext_dep@0.1.0"].resolved_features,
        vec!["extra".to_string()]
    );
    let ext_paths = crate_paths(&project, "ext_dep@0.1.0");
    assert!(has_item(&ext_paths, "ext_always"), "{ext_paths:?}");
    assert!(has_item(&ext_paths, "extra_only"), "{ext_paths:?}");
    assert!(!has_item(&ext_paths, "base_only"), "{ext_paths:?}");
    assert!(!has_item(&ext_paths, "boost_only"), "{ext_paths:?}");
    let leaf_paths = crate_paths(&project, "leaf@0.1.0");
    assert!(has_item(&leaf_paths, "leaf_always"), "{leaf_paths:?}");
    assert!(!has_item(&leaf_paths, "leaf_boost_only"), "{leaf_paths:?}");

    // No changes => everything cached.
    let report = sync_project(&project, &TargetOverrides::default(), false).unwrap();
    assert!(generated_keys(&report).is_empty());
    assert_no_temp_lock_dirs(&project.join("target"));

    // Root feature changes propagate into exact dependency feature sets.
    let report = sync_project(
        &project,
        &TargetOverrides {
            features: Some(vec!["boost".to_string()]),
            ..TargetOverrides::default()
        },
        false,
    )
    .unwrap();
    assert_eq!(
        generated_keys(&report),
        BTreeSet::from([
            "app@0.1.0".to_string(),
            "ext_dep@0.1.0".to_string(),
            "leaf@0.1.0".to_string(),
            "member@0.1.0".to_string(),
        ])
    );
    let manifest = read_manifest(&project).unwrap();
    assert_eq!(manifest.target.features, vec!["boost".to_string()]);
    assert!(
        manifest.crates["app@0.1.0"]
            .resolved_features
            .contains(&"root_default".to_string())
    );
    assert!(
        manifest.crates["app@0.1.0"]
            .resolved_features
            .contains(&"boost".to_string())
    );
    assert!(
        manifest.crates["member@0.1.0"]
            .resolved_features
            .contains(&"boost".to_string())
    );
    assert!(
        manifest.crates["member@0.1.0"]
            .resolved_features
            .contains(&"extra".to_string())
    );
    assert_eq!(
        manifest.crates["ext_dep@0.1.0"].resolved_features,
        vec!["boost".to_string(), "extra".to_string()]
    );
    assert!(
        manifest.crates["leaf@0.1.0"]
            .resolved_features
            .contains(&"boost".to_string())
    );
    let root_paths = crate_paths(&project, "app@0.1.0");
    assert!(has_item(&root_paths, "root_default_only"), "{root_paths:?}");
    assert!(has_item(&root_paths, "root_boost_only"), "{root_paths:?}");
    let member_paths = crate_paths(&project, "member@0.1.0");
    assert!(has_item(&member_paths, "extra_only"), "{member_paths:?}");
    assert!(has_item(&member_paths, "boost_only"), "{member_paths:?}");
    let ext_paths = crate_paths(&project, "ext_dep@0.1.0");
    assert!(has_item(&ext_paths, "extra_only"), "{ext_paths:?}");
    assert!(has_item(&ext_paths, "boost_only"), "{ext_paths:?}");
    assert!(!has_item(&ext_paths, "base_only"), "{ext_paths:?}");
    assert!(has_item(
        &crate_paths(&project, "leaf@0.1.0"),
        "leaf_boost_only"
    ));

    // Source change without version change regenerates only that crate.
    let member_fp_before = manifest.crates["member@0.1.0"].doc_fingerprint.clone();
    let mut member_source = fs::read_to_string(&fixture.member_src).unwrap();
    member_source.push_str("\n/// Added later.\npub fn added_later() {}\n");
    write_file(&fixture.member_src, &member_source);
    let report = sync_project(&project, &TargetOverrides::default(), false).unwrap();
    assert_eq!(
        generated_keys(&report),
        BTreeSet::from(["member@0.1.0".to_string()])
    );
    let manifest = read_manifest(&project).unwrap();
    assert_ne!(
        manifest.crates["member@0.1.0"].doc_fingerprint,
        member_fp_before
    );
    assert!(has_item(
        &crate_paths(&project, "member@0.1.0"),
        "added_later"
    ));

    // Deleting one crate directory restores only that crate.
    let member_dir = project.join("crates").join("member@0.1.0");
    fs::remove_dir_all(&member_dir).unwrap();
    let report = sync_project(&project, &TargetOverrides::default(), false).unwrap();
    assert_eq!(
        generated_keys(&report),
        BTreeSet::from(["member@0.1.0".to_string()])
    );
    assert!(has_item(
        &crate_paths(&project, "member@0.1.0"),
        "added_later"
    ));

    // Switching back to list retains old crates as inactive history.
    let report = sync_project(
        &project,
        &selection_override(DepMode::List, &["member"]),
        false,
    )
    .unwrap();
    assert_eq!(
        summary_keys(&report),
        BTreeSet::from(["app@0.1.0".to_string(), "member@0.1.0".to_string()])
    );
    assert!(generated_keys(&report).is_empty());
    let manifest = read_manifest(&project).unwrap();
    assert_eq!(manifest.crates.len(), 6);
    assert!(manifest.crates["app@0.1.0"].active);
    assert!(manifest.crates["member@0.1.0"].active);
    for inactive in ["ext_dep@0.1.0", "leaf@0.1.0", "multi@0.1.0", "multi@0.2.0"] {
        assert!(!manifest.crates[inactive].active, "{inactive}");
    }
    assert!(project.join("crates").join("ext_dep@0.1.0").is_dir());
    assert!(manifest.crates["member@0.1.0"].selected_by.as_str() == "explicit");
    assert_no_temp_lock_dirs(&project.join("target"));
    assert!(temp.path().join("ws").join("Cargo.lock").is_file());
    assert!(!temp.path().join("ext_dep").join("Cargo.lock").exists());
    assert!(!temp.path().join("leaf").join("Cargo.lock").exists());

    // Keep fixture source paths referenced (useful when debugging failures).
    let _ = (&fixture.app_src, &fixture.ext_src);
}

#[test]
fn project_sync_failure_preserves_manifest_units_and_cleans_temp_locks() {
    let temp = tempfile::tempdir().unwrap();
    let ws = temp.path().join("ws");
    let app = ws.join("app");
    let ext = temp.path().join("ext_dep");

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
ext_dep = { path = "../../ext_dep" }
"#,
    );
    let app_src = app.join("src/lib.rs");
    write_file(&app_src, "/// Root base.\npub fn root_base() {}\n");
    write_file(
        &ext.join("Cargo.toml"),
        "[package]\nname = \"ext_dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    let ext_src = ext.join("src/lib.rs");
    let ext_original = "/// External base.\npub fn ext_base() {}\n";
    write_file(&ext_src, ext_original);

    let project = temp.path().join("project");
    let report = init_project(
        &project,
        &TargetOverrides {
            manifest_path: Some(ws.join("Cargo.toml")),
            package: Some("app".to_string()),
            deps: Some(DepsConfig {
                mode: DepMode::List,
                explicit: vec!["ext_dep".to_string()],
            }),
            ..TargetOverrides::default()
        },
    )
    .unwrap();
    assert_eq!(
        summary_keys(&report),
        BTreeSet::from(["app@0.1.0".to_string(), "ext_dep@0.1.0".to_string()])
    );

    let manifest_bytes = fs::read(manifest_path(&project)).unwrap();
    let manifest = read_manifest(&project).unwrap();
    let app_units_path = units_path(&project, &manifest.crates["app@0.1.0"]).unwrap();
    let ext_units_path = units_path(&project, &manifest.crates["ext_dep@0.1.0"]).unwrap();
    let app_units_bytes = fs::read(&app_units_path).unwrap();
    let ext_units_bytes = fs::read(&ext_units_path).unwrap();

    let mut app_source = fs::read_to_string(&app_src).unwrap();
    app_source.push_str("\n/// Added before failure.\npub fn root_added() {}\n");
    write_file(&app_src, &app_source);
    write_file(
        &ext_src,
        "#[cfg(doc)]\ncompile_error!(\"simulated rustdoc-only generation failure\");\n",
    );

    let error = sync_project(&project, &TargetOverrides::default(), false).unwrap_err();
    assert!(error.contains("ext_dep@0.1.0"), "{error}");
    assert_eq!(fs::read(manifest_path(&project)).unwrap(), manifest_bytes);
    assert_eq!(fs::read(&app_units_path).unwrap(), app_units_bytes);
    assert_eq!(fs::read(&ext_units_path).unwrap(), ext_units_bytes);
    assert_no_temp_lock_dirs(&project.join("target"));

    // Retry after fixing the external source regenerates both changed crates.
    let mut ext_fixed = ext_original.to_string();
    ext_fixed.push_str("\n/// Added after failure.\npub fn ext_added() {}\n");
    write_file(&ext_src, &ext_fixed);
    let report = sync_project(&project, &TargetOverrides::default(), false).unwrap();
    assert_eq!(
        generated_keys(&report),
        BTreeSet::from(["app@0.1.0".to_string(), "ext_dep@0.1.0".to_string()])
    );
    assert!(has_item(&crate_paths(&project, "app@0.1.0"), "root_added"));
    assert!(has_item(
        &crate_paths(&project, "ext_dep@0.1.0"),
        "ext_added"
    ));
    assert!(has_item(
        &crate_paths(&project, "ext_dep@0.1.0"),
        "ext_base"
    ));
    assert_ne!(fs::read(manifest_path(&project)).unwrap(), manifest_bytes);
    assert_no_temp_lock_dirs(&project.join("target"));
    assert!(temp.path().join("ws").join("Cargo.lock").is_file());
    assert!(!temp.path().join("ext_dep").join("Cargo.lock").exists());
}
