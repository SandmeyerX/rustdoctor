use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use doctor_core::hash::source_hash;
use doctor_core::project::{
    AutoRecord, AutoStatus, CrateEntry, CrateRole, DepMode, DepsConfig, MANIFEST_FORMAT_VERSION,
    Manifest, ManualRecord, ProjectUnit, SelectedBy, TargetConfig, auto_path, manual_path,
    units_path, write_auto, write_manifest, write_manual, write_project_units,
};

fn temp_project() -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "rustdoctor-cli-status-{}-{nonce}",
        std::process::id()
    ))
}

fn fixture_project(project: &Path) -> (CrateEntry, CrateEntry, ProjectUnit) {
    fs::create_dir_all(project).unwrap();
    let source = "Doc source.";
    let unit = ProjectUnit {
        item_id: "item-1".to_string(),
        path: "demo::f".to_string(),
        kind: "function".to_string(),
        signature: "fn f()".to_string(),
        source: source.to_string(),
        source_hash: source_hash(source),
        span: Some("src/lib.rs:1:1".to_string()),
        crate_key: "demo@0.1.0".to_string(),
        crate_name: "demo".to_string(),
        crate_version: "0.1.0".to_string(),
    };
    let root = CrateEntry {
        dir: "demo@0.1.0".to_string(),
        role: CrateRole::Root,
        active: true,
        selected_by: SelectedBy::Root,
        package_id: "path+demo@0.1.0".to_string(),
        package_name: "demo".to_string(),
        crate_name: "demo".to_string(),
        version: "0.1.0".to_string(),
        source: None,
        resolved_features: vec!["feat".to_string()],
        target_triple: "x86_64-pc-windows-msvc".to_string(),
        rustdoc_version: "rustdoc test".to_string(),
        doc_fingerprint: source_hash("fingerprint"),
        reexport_crates: Vec::new(),
    };
    let inactive = CrateEntry {
        dir: "dep@0.2.0".to_string(),
        role: CrateRole::Dep,
        active: false,
        selected_by: SelectedBy::Auto,
        package_id: "path+dep@0.2.0".to_string(),
        package_name: "dep".to_string(),
        crate_name: "dep".to_string(),
        version: "0.2.0".to_string(),
        source: None,
        resolved_features: Vec::new(),
        target_triple: "x86_64-pc-windows-msvc".to_string(),
        rustdoc_version: "rustdoc test".to_string(),
        doc_fingerprint: String::new(),
        reexport_crates: Vec::new(),
    };
    let manifest = Manifest {
        format_version: MANIFEST_FORMAT_VERSION,
        store_root: None,
        target: TargetConfig {
            manifest_path: "../Cargo.toml".to_string(),
            package: "demo".to_string(),
            features: Vec::new(),
            all_features: false,
            no_default_features: false,
            target_triple: None,
            toolchain: None,
            rustdoc: None,
            target_dir: "target".to_string(),
            deps: DepsConfig {
                mode: DepMode::Auto,
                explicit: Vec::new(),
            },
        },
        root_crate_key: "demo@0.1.0".to_string(),
        crates: BTreeMap::from([
            ("demo@0.1.0".to_string(), root.clone()),
            ("dep@0.2.0".to_string(), inactive.clone()),
        ]),
    };
    write_manifest(project, &manifest).unwrap();
    write_project_units(&units_path(project, &root).unwrap(), &[unit.clone()]).unwrap();
    write_auto(
        &auto_path(project, &root).unwrap(),
        &[AutoRecord {
            item_id: unit.item_id.clone(),
            path: unit.path.clone(),
            kind: unit.kind.clone(),
            source_hash: unit.source_hash.clone(),
            translation: "自动译文".to_string(),
            status: AutoStatus::Ok,
            backend: "mock".to_string(),
            error: None,
        }],
    )
    .unwrap();
    write_manual(
        &manual_path(project, "demo").unwrap(),
        &[ManualRecord {
            item_id: unit.item_id.clone(),
            path: unit.path.clone(),
            kind: unit.kind.clone(),
            source_hash: unit.source_hash.clone(),
            source: unit.source.clone(),
            translation: "人工译文".to_string(),
            note: None,
        }],
    )
    .unwrap();
    (root, inactive, unit)
}

fn run_cli(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_doctor_cli"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn project_status_cli_reports_counts_json_and_all_crates() {
    let project = temp_project();
    let _ = fixture_project(&project);
    let project_arg = project.to_string_lossy().into_owned();

    let output = run_cli(&["project", "status", "--project", &project_arg, "--json"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let status: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status["root_crate_key"], "demo@0.1.0");
    assert_eq!(status["target"]["deps"]["mode"], "auto");
    assert_eq!(status["warnings"], serde_json::json!([]));
    let crates = status["crates"].as_array().unwrap();
    assert_eq!(crates.len(), 1, "{crates:?}");
    assert_eq!(crates[0]["crate_key"], "demo@0.1.0");
    assert_eq!(crates[0]["units"], 1);
    assert_eq!(crates[0]["auto_ok"], 1);
    assert_eq!(crates[0]["manual_active"], 1);
    assert_eq!(crates[0]["pending"], 0);
    assert_eq!(crates[0]["fingerprint_status"], "ok");
    assert_eq!(crates[0]["resolved_features"], serde_json::json!(["feat"]));

    let output = run_cli(&[
        "project",
        "status",
        "--project",
        &project_arg,
        "--all-crates",
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("root=demo@0.1.0"), "{text}");
    assert!(text.contains("deps=auto"), "{text}");
    assert!(text.contains("demo@0.1.0 (demo@0.1.0): 1 units"), "{text}");
    assert!(text.contains("active=active"), "{text}");
    assert!(text.contains("selected_by=root"), "{text}");
    assert!(
        text.contains("manual active=1/stale=0/obsolete=0/conflict=0"),
        "{text}"
    );
    assert!(text.contains("fingerprint=ok"), "{text}");
    assert!(text.contains("dep@0.2.0 (dep@0.2.0): 0 units"), "{text}");
    assert!(text.contains("active=inactive"), "{text}");
    assert!(text.contains("selected_by=auto"), "{text}");
    assert!(text.contains("fingerprint=missing-fingerprint"), "{text}");

    let output = run_cli(&["project", "status", "--project", &project_arg]);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("demo@0.1.0"), "{text}");
    assert!(!text.contains("dep@0.2.0"), "{text}");

    let output = run_cli(&["project", "translate", "--project", &project_arg]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("missing --backend"), "{stderr}");

    let output = run_cli(&[
        "project",
        "translate",
        "--project",
        &project_arg,
        "--backend",
        "mock",
    ]);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("translated 1 crate(s)"), "{text}");
    assert!(text.contains("demo@0.1.0"), "{text}");

    let output = run_cli(&["project", "map", "--project", &project_arg, "--strict"]);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("project map: 1 entries"), "{text}");
    assert!(text.contains("1 participating crate(s)"), "{text}");
    assert!(
        project.join("translations.map.json").is_file(),
        "default map output missing"
    );

    let output = run_cli(&[
        "project",
        "review",
        "list",
        "--project",
        &project_arg,
        "--json",
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["counts"]["active"], 1);
    assert_eq!(report["counts"]["total"], 1);
    assert_eq!(report["counts"]["pending"], 0);

    let output = run_cli(&[
        "project",
        "review",
        "list",
        "--project",
        &project_arg,
        "--state",
        "stale",
    ]);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("state=stale"), "{text}");
    assert!(text.contains("0 matching entries"), "{text}");

    let _ = fs::remove_dir_all(&project);
}
