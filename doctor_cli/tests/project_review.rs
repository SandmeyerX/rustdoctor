use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use doctor_core::hash::source_hash;
use doctor_core::project::{
    AutoRecord, AutoStatus, CrateEntry, CrateRole, DepMode, DepsConfig, MANIFEST_FORMAT_VERSION,
    Manifest, ManualRecord, ProjectUnit, SelectedBy, TargetConfig, auto_path, manual_path,
    read_manual, units_path, write_auto, write_manifest, write_manual, write_project_units,
};

static NEXT_PROJECT: AtomicUsize = AtomicUsize::new(0);

fn temp_project(label: &str) -> PathBuf {
    let nonce = NEXT_PROJECT.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "rustdoctor-cli-review-{label}-{}-{nonce}",
        std::process::id()
    ))
}

fn crate_entry(
    key: &str,
    crate_name: &str,
    version: &str,
    role: CrateRole,
    active: bool,
    selected_by: SelectedBy,
) -> CrateEntry {
    CrateEntry {
        dir: key.to_string(),
        role,
        active,
        selected_by,
        package_id: format!("path+{key}"),
        package_name: crate_name.to_string(),
        crate_name: crate_name.to_string(),
        version: version.to_string(),
        source: None,
        resolved_features: Vec::new(),
        target_triple: "x86_64-pc-windows-msvc".to_string(),
        rustdoc_version: "rustdoc test".to_string(),
        doc_fingerprint: source_hash(&format!("fingerprint:{key}")),
        reexport_crates: Vec::new(),
    }
}

fn root_entry(version: &str) -> CrateEntry {
    crate_entry(
        &format!("demo@{version}"),
        "demo",
        version,
        CrateRole::Root,
        true,
        SelectedBy::Root,
    )
}

fn unit(
    crate_key: &str,
    crate_name: &str,
    version: &str,
    item_id: &str,
    path: &str,
    kind: &str,
    source: &str,
) -> ProjectUnit {
    ProjectUnit {
        item_id: item_id.to_string(),
        path: path.to_string(),
        kind: kind.to_string(),
        signature: format!("fn {item_id}()"),
        source: source.to_string(),
        source_hash: source_hash(source),
        span: None,
        crate_key: crate_key.to_string(),
        crate_name: crate_name.to_string(),
        crate_version: version.to_string(),
    }
}

fn auto_ok(unit: &ProjectUnit, translation: &str, backend: &str) -> AutoRecord {
    AutoRecord {
        item_id: unit.item_id.clone(),
        path: unit.path.clone(),
        kind: unit.kind.clone(),
        source_hash: unit.source_hash.clone(),
        translation: translation.to_string(),
        status: AutoStatus::Ok,
        backend: backend.to_string(),
        error: None,
    }
}

fn auto_error(unit: &ProjectUnit, error: &str, backend: &str) -> AutoRecord {
    AutoRecord {
        item_id: unit.item_id.clone(),
        path: unit.path.clone(),
        kind: unit.kind.clone(),
        source_hash: unit.source_hash.clone(),
        translation: String::new(),
        status: AutoStatus::Error,
        backend: backend.to_string(),
        error: Some(error.to_string()),
    }
}

fn manual(unit: &ProjectUnit, translation: &str, note: Option<&str>) -> ManualRecord {
    ManualRecord {
        item_id: unit.item_id.clone(),
        path: unit.path.clone(),
        kind: unit.kind.clone(),
        source_hash: unit.source_hash.clone(),
        source: unit.source.clone(),
        translation: translation.to_string(),
        note: note.map(str::to_string),
    }
}

fn write_project(
    project: &Path,
    root_key: &str,
    crates: Vec<(&str, CrateEntry, Vec<ProjectUnit>)>,
) -> Manifest {
    fs::create_dir_all(project).unwrap();
    let mut entries = BTreeMap::new();
    for (key, entry, units) in &crates {
        write_project_units(&units_path(project, entry).unwrap(), units).unwrap();
        entries.insert((*key).to_string(), entry.clone());
    }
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
        root_crate_key: root_key.to_string(),
        crates: entries,
    };
    write_manifest(project, &manifest).unwrap();
    manifest
}

fn write_crate_auto(project: &Path, manifest: &Manifest, key: &str, records: &[AutoRecord]) {
    let entry = &manifest.crates[key];
    write_auto(&auto_path(project, entry).unwrap(), records).unwrap();
}

fn run_cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_doctor_cli"))
        .args(args)
        .output()
        .unwrap()
}

fn run_cli_with_stdin(args: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_doctor_cli"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
    }
    child.wait_with_output().unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn review_list_cli_classifies_filters_and_prints_json() {
    let base = temp_project("list");
    let project = base.join("project");
    let root = root_entry("0.1.0");
    let u_active = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-active",
        "demo::active",
        "function",
        "Active source.",
    );
    let u_stale = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-stale",
        "demo::stale",
        "function",
        "Stale current source.",
    );
    let u_pending = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-pending",
        "demo::pending",
        "function",
        "Pending source.",
    );
    let u_error = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-error",
        "demo::error",
        "function",
        "Error source.",
    );
    let u_auto = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-auto",
        "demo::auto",
        "function",
        "Auto source.",
    );
    let u_override = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-override",
        "demo::override",
        "function",
        "Override source.",
    );
    let u_conflict = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-conflict",
        "demo::conflict",
        "function",
        "Conflict source.",
    );
    let manifest = write_project(
        &project,
        "demo@0.1.0",
        vec![(
            "demo@0.1.0",
            root,
            vec![
                u_active.clone(),
                u_stale.clone(),
                u_pending.clone(),
                u_error.clone(),
                u_auto.clone(),
                u_override.clone(),
                u_conflict.clone(),
            ],
        )],
    );
    write_crate_auto(
        &project,
        &manifest,
        "demo@0.1.0",
        &[
            auto_ok(&u_stale, "auto stale", "mock"),
            auto_ok(&u_auto, "auto ok", "mock"),
            auto_error(&u_error, "model timeout", "openai"),
            auto_error(&u_override, "masked by manual", "openai"),
        ],
    );

    let manual_file = manual_path(&project, "demo").unwrap();
    let active = manual(&u_active, "人工 active", Some("checked"));
    let conflict_first = manual(&u_conflict, "冲突 accepted", Some("accepted"));
    let conflict_second = manual(&u_conflict, "冲突 duplicate", Some("duplicate"));
    let stale = ManualRecord {
        item_id: u_stale.item_id.clone(),
        path: u_stale.path.clone(),
        kind: u_stale.kind.clone(),
        source_hash: source_hash("Old stale source."),
        source: "Old stale source.".to_string(),
        translation: "旧 stale".to_string(),
        note: Some("old".to_string()),
    };
    let obsolete = ManualRecord {
        item_id: "gone-item".to_string(),
        path: "demo::gone".to_string(),
        kind: "function".to_string(),
        source_hash: source_hash("Gone source."),
        source: "Gone source.".to_string(),
        translation: "旧 obsolete".to_string(),
        note: None,
    };
    let override_record = manual(&u_override, "人工 override", None);
    let raw = [
        active,
        conflict_first,
        conflict_second,
        stale,
        obsolete,
        override_record,
    ]
    .iter()
    .map(|record| serde_json::to_string(record).unwrap())
    .collect::<Vec<_>>()
    .join("\n");
    fs::create_dir_all(manual_file.parent().unwrap()).unwrap();
    fs::write(&manual_file, format!("{raw}\n")).unwrap();

    let project_arg = project.to_string_lossy().into_owned();
    let output = run_cli(&[
        "project",
        "review",
        "list",
        "--project",
        &project_arg,
        "--json",
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(stderr(&output).is_empty(), "{}", stderr(&output));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["state"], "all");
    assert_eq!(report["crates"], serde_json::json!(["demo@0.1.0"]));
    assert_eq!(report["counts"]["active"], 3);
    assert_eq!(report["counts"]["stale"], 1);
    assert_eq!(report["counts"]["obsolete"], 1);
    assert_eq!(report["counts"]["conflict"], 1);
    assert_eq!(report["counts"]["pending"], 1);
    assert_eq!(report["counts"]["error"], 1);
    assert_eq!(report["counts"]["total"], 8);
    assert_eq!(report["matched_entries"], 8);
    let warnings = report["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    let warning = warnings[0].as_str().unwrap();
    let manual_text = manual_file.display().to_string();
    assert!(warning.contains(&manual_text), "{warning}");
    assert!(warning.contains(":3:"), "{warning}");
    assert!(warning.contains("accepted at line 2"), "{warning}");
    assert!(warning.contains("fix:"), "{warning}");
    let entries = report["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 8);
    let find = |state: &str, item_id: &str| {
        entries
            .iter()
            .find(|entry| entry["state"] == state && entry["item_id"] == item_id)
            .unwrap_or_else(|| panic!("missing {state}/{item_id} in {report}"))
    };
    let conflict = find("conflict", "u-conflict");
    assert_eq!(conflict["path"], "demo::conflict");
    assert_eq!(conflict["kind"], "function");
    assert_eq!(conflict["source"], "Conflict source.");
    assert_eq!(conflict["source_hash"], u_conflict.source_hash);
    assert_eq!(conflict["translation"], "冲突 duplicate");
    assert_eq!(conflict["accepted_translation"], "冲突 accepted");
    assert_eq!(conflict["note"], "duplicate");
    assert_eq!(conflict["line"], 3);
    assert_eq!(conflict["accepted_line"], 2);
    let stale_entry = find("stale", "u-stale");
    assert_eq!(stale_entry["source"], "Old stale source.");
    assert_eq!(stale_entry["translation"], "旧 stale");
    assert_eq!(stale_entry["note"], "old");
    let obsolete_entry = find("obsolete", "gone-item");
    assert_eq!(obsolete_entry["path"], "demo::gone");
    assert_eq!(obsolete_entry["translation"], "旧 obsolete");
    let pending_entry = find("pending", "u-pending");
    assert_eq!(pending_entry["translation"], serde_json::Value::Null);
    assert_eq!(pending_entry["error"], serde_json::Value::Null);
    let error_entry = find("error", "u-error");
    assert_eq!(error_entry["error"], "model timeout");
    assert_eq!(error_entry["backend"], "openai");
    assert_eq!(error_entry["source"], "Error source.");
    assert!(
        !entries.iter().any(|entry| entry["item_id"] == "u-auto"
            || entry["item_id"] == "u-override" && entry["state"] == "error"),
        "effective auto ok and manual-masked auto error must not be listed: {report}"
    );

    let output = run_cli(&[
        "project",
        "review",
        "list",
        "--project",
        &project_arg,
        "--state",
        "pending",
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("state=pending"), "{text}");
    assert!(text.contains("1 matching entries of 8 total"), "{text}");
    assert!(text.contains("[pending]"), "{text}");
    assert!(text.contains("demo::pending"), "{text}");
    assert!(text.contains("Pending source."), "{text}");

    let output = run_cli(&[
        "project",
        "review",
        "list",
        "--project",
        &project_arg,
        "--state",
        "error",
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("[error]"), "{text}");
    assert!(text.contains("demo::error"), "{text}");
    assert!(text.contains("model timeout"), "{text}");
    assert!(text.contains("backend=openai"), "{text}");

    let output = run_cli(&[
        "project",
        "review",
        "list",
        "--project",
        &project_arg,
        "--state",
        "conflict",
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("[conflict]"), "{text}");
    assert!(text.contains("line 3 conflicts with line 2"), "{text}");
    assert!(text.contains("fix:"), "{text}");
    assert!(text.contains("冲突 duplicate"), "{text}");

    for state in ["active", "stale", "obsolete"] {
        let output = run_cli(&[
            "project",
            "review",
            "list",
            "--project",
            &project_arg,
            "--state",
            state,
        ]);
        assert!(
            output.status.success(),
            "state={state}: {}",
            stderr(&output)
        );
        let text = stdout(&output);
        assert!(text.contains(&format!("state={state}")), "{text}");
        assert!(text.contains(&format!("[{state}]")), "{text}");
    }

    let output = run_cli(&[
        "project",
        "review",
        "list",
        "--project",
        &project_arg,
        "--state",
        "bogus",
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("invalid --state value: bogus"),
        "{}",
        stderr(&output)
    );

    let output = run_cli(&[
        "project",
        "review",
        "list",
        "--project",
        &project_arg,
        "--crate",
        "missing",
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("unknown crate selector"),
        "{}",
        stderr(&output)
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn review_set_and_clear_cli_support_all_sources_and_validation() {
    let base = temp_project("set-clear");
    let project = base.join("project");
    let root = root_entry("0.1.0");
    let u_fn = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-fn",
        "demo::dup",
        "function",
        "Dup function source.",
    );
    let u_method = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-method",
        "demo::dup",
        "method",
        "Dup method source.",
    );
    let u_auto = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-auto",
        "demo::auto",
        "function",
        "Auto source.",
    );
    let u_auto_error = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-auto-error",
        "demo::auto-error",
        "function",
        "Auto error source.",
    );
    let u_no_auto = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-no-auto",
        "demo::no-auto",
        "function",
        "No auto source.",
    );
    let u_other = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-other",
        "demo::other",
        "function",
        "Other source.",
    );
    let manifest = write_project(
        &project,
        "demo@0.1.0",
        vec![(
            "demo@0.1.0",
            root,
            vec![
                u_fn.clone(),
                u_method.clone(),
                u_auto.clone(),
                u_auto_error.clone(),
                u_no_auto.clone(),
                u_other.clone(),
            ],
        )],
    );
    write_crate_auto(
        &project,
        &manifest,
        "demo@0.1.0",
        &[
            auto_ok(&u_auto, "自动译文", "mock"),
            auto_error(&u_auto_error, "model exploded", "hy2-mt"),
        ],
    );
    let project_arg = project.to_string_lossy().into_owned();
    let manual_file = manual_path(&project, "demo").unwrap();

    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "demo::dup",
        "--translation",
        "未消歧",
    ]);
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(error.contains("matches 2 units"), "{error}");
    assert!(error.contains("--kind"), "{error}");
    assert!(error.contains("item_id"), "{error}");
    assert!(error.contains("u-fn"), "{error}");
    assert!(error.contains("u-method"), "{error}");
    assert!(!manual_file.exists());

    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "demo::dup",
        "--kind",
        "function",
        "--translation",
        "函数人工",
        "--note",
        "reviewed",
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("added manual translation for demo::dup [function] in demo@0.1.0"),
        "{text}"
    );
    let loaded = read_manual(&manual_file).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].item_id, "u-fn");
    assert_eq!(loaded[0].path, "demo::dup");
    assert_eq!(loaded[0].kind, "function");
    assert_eq!(loaded[0].source, "Dup function source.");
    assert_eq!(loaded[0].source_hash, u_fn.source_hash);
    assert_eq!(loaded[0].translation, "函数人工");
    assert_eq!(loaded[0].note.as_deref(), Some("reviewed"));

    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "u-method",
        "--translation",
        "方法人工",
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(stdout(&output).contains("added manual translation for demo::dup [method]"));
    let loaded = read_manual(&manual_file).unwrap();
    assert_eq!(loaded.len(), 2);
    assert!(
        loaded
            .iter()
            .any(|record| record.item_id == "u-method" && record.translation == "方法人工")
    );

    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "u-fn",
        "--translation",
        "函数更新",
        "--note",
        "v2",
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(stdout(&output).contains("updated manual translation for demo::dup [function]"));
    let loaded = read_manual(&manual_file).unwrap();
    assert_eq!(loaded.len(), 2);
    let fn_record = loaded
        .iter()
        .find(|record| record.item_id == "u-fn")
        .unwrap();
    assert_eq!(fn_record.translation, "函数更新");
    assert_eq!(fn_record.note.as_deref(), Some("v2"));

    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "u-method",
        "--kind",
        "function",
        "--translation",
        "x",
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("does not match"),
        "{}",
        stderr(&output)
    );
    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "demo::dup",
        "--kind",
        "trait",
        "--translation",
        "x",
    ]);
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(error.contains("no unit at path"), "{error}");
    assert!(error.contains("function, method"), "{error}");
    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "demo::missing",
        "--translation",
        "x",
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("unknown --item"),
        "{}",
        stderr(&output)
    );

    let translation_file = base.join("译文 文件.txt");
    fs::write(&translation_file, "来自文件\n第二行  \r\n").unwrap();
    let translation_file_arg = translation_file.to_string_lossy().into_owned();
    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "u-other",
        "--translation-file",
        &translation_file_arg,
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let loaded = read_manual(&manual_file).unwrap();
    assert_eq!(
        loaded
            .iter()
            .find(|record| record.item_id == "u-other")
            .unwrap()
            .translation,
        "来自文件\n第二行  "
    );

    fs::write(&translation_file, "双换行\n\n").unwrap();
    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "u-other",
        "--translation-file",
        &translation_file_arg,
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let loaded = read_manual(&manual_file).unwrap();
    assert_eq!(
        loaded
            .iter()
            .find(|record| record.item_id == "u-other")
            .unwrap()
            .translation,
        "双换行\n"
    );

    let output = run_cli_with_stdin(
        &[
            "project",
            "review",
            "set",
            "--project",
            &project_arg,
            "--crate",
            "demo",
            "--item",
            "demo::no-auto",
            "--stdin",
        ],
        "来自标准输入\n",
    );
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let loaded = read_manual(&manual_file).unwrap();
    assert_eq!(
        loaded
            .iter()
            .find(|record| record.item_id == "u-no-auto")
            .unwrap()
            .translation,
        "来自标准输入"
    );

    let before = fs::read(&manual_file).unwrap();
    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "u-fn",
        "--translation",
        "  \t\n",
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("blank manual translation"),
        "{}",
        stderr(&output)
    );
    assert_eq!(fs::read(&manual_file).unwrap(), before);

    fs::write(&translation_file, " \n\n").unwrap();
    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "u-fn",
        "--translation-file",
        &translation_file_arg,
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("blank manual translation"),
        "{}",
        stderr(&output)
    );
    assert_eq!(fs::read(&manual_file).unwrap(), before);

    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "u-fn",
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("missing translation source"),
        "{}",
        stderr(&output)
    );
    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "u-fn",
        "--translation",
        "x",
        "--accept-auto",
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("use only one of --translation"),
        "{}",
        stderr(&output)
    );
    assert_eq!(fs::read(&manual_file).unwrap(), before);

    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "demo::auto",
        "--accept-auto",
        "--note",
        "approved",
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let loaded = read_manual(&manual_file).unwrap();
    let accepted = loaded
        .iter()
        .find(|record| record.item_id == "u-auto")
        .unwrap();
    assert_eq!(accepted.translation, "自动译文");
    assert_eq!(accepted.note.as_deref(), Some("approved"));
    assert_eq!(accepted.source, "Auto source.");
    assert_eq!(accepted.source_hash, u_auto.source_hash);

    let before = fs::read(&manual_file).unwrap();
    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "u-auto-error",
        "--accept-auto",
    ]);
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(error.contains("cannot --accept-auto"), "{error}");
    assert!(error.contains("status=error"), "{error}");
    assert!(error.contains("model exploded"), "{error}");
    assert_eq!(fs::read(&manual_file).unwrap(), before);

    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "demo::no-auto",
        "--accept-auto",
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("no matching auto record"),
        "{}",
        stderr(&output)
    );
    assert_eq!(fs::read(&manual_file).unwrap(), before);

    let output = run_cli(&[
        "project",
        "review",
        "clear",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "u-fn",
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("removed manual translation for demo::dup [function]"),
        "{text}"
    );
    assert!(text.contains("item_id=u-fn"), "{text}");
    assert!(text.contains(&u_fn.source_hash), "{text}");
    assert!(text.contains("(4 record(s) remain)"), "{text}");
    let loaded = read_manual(&manual_file).unwrap();
    assert_eq!(loaded.len(), 4);
    assert!(!loaded.iter().any(|record| record.item_id == "u-fn"));

    let before = fs::read(&manual_file).unwrap();
    let output = run_cli(&[
        "project",
        "review",
        "clear",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "u-fn",
    ]);
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(error.contains("no manual record found"), "{error}");
    assert!(
        error.contains(&manual_file.display().to_string()),
        "{error}"
    );
    assert_eq!(fs::read(&manual_file).unwrap(), before);

    let output = run_cli(&[
        "project",
        "review",
        "clear",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "demo::dup",
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("matches 2 units"),
        "{}",
        stderr(&output)
    );
    let output = run_cli(&[
        "project",
        "review",
        "clear",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "demo::dup",
        "--kind",
        "method",
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let loaded = read_manual(&manual_file).unwrap();
    assert_eq!(loaded.len(), 3);
    assert!(!loaded.iter().any(|record| record.item_id == "u-method"));

    let before = fs::read(&manual_file).unwrap();
    let output = run_cli(&[
        "project",
        "review",
        "clear",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "demo::auto",
        "--source-hash",
        "sha256:bad",
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("invalid --source-hash"),
        "{}",
        stderr(&output)
    );
    assert_eq!(fs::read(&manual_file).unwrap(), before);

    let historical = ManualRecord {
        item_id: u_fn.item_id.clone(),
        path: u_fn.path.clone(),
        kind: u_fn.kind.clone(),
        source_hash: source_hash("Old function source."),
        source: "Old function source.".to_string(),
        translation: "旧函数译文".to_string(),
        note: Some("historical".to_string()),
    };
    let mut records = read_manual(&manual_file).unwrap();
    records.push(historical.clone());
    write_manual(&manual_file, &records).unwrap();
    let output = run_cli(&[
        "project",
        "review",
        "clear",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "u-fn",
        "--source-hash",
        &historical.source_hash,
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(stdout(&output).contains(&historical.source_hash));
    let loaded = read_manual(&manual_file).unwrap();
    assert_eq!(loaded.len(), 3);
    assert!(
        loaded
            .iter()
            .any(|record| record.item_id == "u-auto" && record.translation == "自动译文")
    );
    assert!(
        loaded
            .iter()
            .any(|record| record.item_id == "u-other" && record.translation == "双换行\n")
    );
    assert!(
        loaded
            .iter()
            .any(|record| record.item_id == "u-no-auto" && record.translation == "来自标准输入")
    );

    let output = run_cli(&[
        "project",
        "review",
        "clear",
        "--project",
        &project_arg,
        "--crate",
        "demo",
        "--item",
        "u-fn",
        "--source-hash",
        &historical.source_hash,
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("no manual record found"),
        "{}",
        stderr(&output)
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn review_cli_shares_manual_across_versions_and_handles_windows_paths() {
    let base = temp_project("paths");
    let project = base.join("项目 with spaces").join("demo project");
    let root = root_entry("0.1.0");
    let root_unit = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "root-u",
        "demo::root",
        "function",
        "Root source.",
    );
    let dep_v1 = crate_entry(
        "dep@0.1.0",
        "dep",
        "0.1.0",
        CrateRole::Dep,
        true,
        SelectedBy::Explicit,
    );
    let dep_v2 = crate_entry(
        "dep@0.2.0",
        "dep",
        "0.2.0",
        CrateRole::Dep,
        true,
        SelectedBy::Explicit,
    );
    let dep_v3_inactive = crate_entry(
        "dep@0.3.0",
        "dep",
        "0.3.0",
        CrateRole::Dep,
        false,
        SelectedBy::Auto,
    );
    let v1_unit = unit(
        "dep@0.1.0",
        "dep",
        "0.1.0",
        "dep-v1",
        "dep::shared",
        "function",
        "V1 source.",
    );
    let v2_unit = unit(
        "dep@0.2.0",
        "dep",
        "0.2.0",
        "dep-v2",
        "dep::shared",
        "function",
        "V2 source.",
    );
    let v3_unit = unit(
        "dep@0.3.0",
        "dep",
        "0.3.0",
        "dep-v3",
        "dep::shared",
        "function",
        "V3 source.",
    );
    write_project(
        &project,
        "demo@0.1.0",
        vec![
            ("demo@0.1.0", root, vec![root_unit.clone()]),
            ("dep@0.1.0", dep_v1, vec![v1_unit.clone()]),
            ("dep@0.2.0", dep_v2, vec![v2_unit.clone()]),
            ("dep@0.3.0", dep_v3_inactive, vec![v3_unit]),
        ],
    );
    let project_arg = project.to_string_lossy().into_owned();

    let translation_file = base.join("译文 文件.txt");
    fs::write(&translation_file, "根 译文\n").unwrap();
    let translation_file_arg = translation_file.to_string_lossy().into_owned();
    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "demo@0.1.0",
        "--item",
        "demo::root",
        "--translation-file",
        &translation_file_arg,
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));

    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "dep",
        "--item",
        "dep::shared",
        "--translation",
        "未消歧",
    ]);
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(error.contains("ambiguous crate selector"), "{error}");
    assert!(error.contains("dep@0.1.0"), "{error}");
    assert!(error.contains("dep@0.2.0"), "{error}");

    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "dep@0.2.0",
        "--item",
        "dep::shared",
        "--translation",
        "V2 译文",
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let shared_manual = manual_path(&project, "dep").unwrap();
    assert!(shared_manual.exists());
    let output = run_cli(&[
        "project",
        "review",
        "set",
        "--project",
        &project_arg,
        "--crate",
        "dep@0.1.0",
        "--item",
        "dep::shared",
        "--translation",
        "V1 译文",
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let loaded = read_manual(&shared_manual).unwrap();
    assert_eq!(loaded.len(), 2);
    assert!(
        loaded
            .iter()
            .any(|record| record.item_id == "dep-v1" && record.translation == "V1 译文")
    );
    assert!(
        loaded
            .iter()
            .any(|record| record.item_id == "dep-v2" && record.translation == "V2 译文")
    );

    let output = run_cli(&[
        "project",
        "review",
        "clear",
        "--project",
        &project_arg,
        "--crate",
        "dep@0.1.0",
        "--item",
        "dep::shared",
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let loaded = read_manual(&shared_manual).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].item_id, "dep-v2");
    assert_eq!(loaded[0].translation, "V2 译文");

    let output = run_cli(&[
        "project",
        "review",
        "list",
        "--project",
        &project_arg,
        "--crate",
        "dep@0.1.0",
        "--json",
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["counts"]["active"], 0);
    assert_eq!(report["counts"]["obsolete"], 1);
    assert_eq!(report["counts"]["pending"], 1);
    assert_eq!(report["counts"]["total"], 2);

    let output = run_cli(&[
        "project",
        "review",
        "list",
        "--project",
        &project_arg,
        "--crate",
        "dep@0.2.0",
        "--json",
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["counts"]["active"], 1);
    assert_eq!(report["counts"]["obsolete"], 0);
    assert_eq!(report["counts"]["pending"], 0);
    assert_eq!(report["counts"]["total"], 1);

    let output = run_cli(&[
        "project",
        "review",
        "list",
        "--project",
        &project_arg,
        "--crate",
        "dep@0.3.0",
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("is inactive"),
        "{}",
        stderr(&output)
    );

    let output = run_cli(&["project", "status", "--project", &project_arg, "--json"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let status_json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status_json["crates"].as_array().unwrap().len(), 3);
    assert!(status_json["warnings"].is_array());

    let out_dir = base.join("输出 目录");
    fs::create_dir_all(&out_dir).unwrap();
    let out_map = out_dir.join("my map.json");
    let out_map_arg = out_map.to_string_lossy().into_owned();
    let output = run_cli(&[
        "project",
        "map",
        "--project",
        &project_arg,
        "--out",
        &out_map_arg,
    ]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(out_map.is_file());
    let map: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&out_map).unwrap()).unwrap();
    assert_eq!(map["Root source."], "根 译文");
    assert_eq!(map["V2 source."], "V2 译文");
    assert_eq!(map.as_object().unwrap().len(), 2);

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn map_strict_cli_reports_details_without_overwriting_and_status_json_warns() {
    let base = temp_project("map-strict");
    let project = base.join("conflict project");
    let root = root_entry("0.1.0");
    let u_conflict = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-conflict",
        "demo::conflict",
        "function",
        "Conflict source.",
    );
    write_project(
        &project,
        "demo@0.1.0",
        vec![("demo@0.1.0", root, vec![u_conflict.clone()])],
    );
    let manual_file = manual_path(&project, "demo").unwrap();
    let first = manual(&u_conflict, "第一译文", Some("first"));
    let mut second = manual(&u_conflict, "第二译文", Some("second"));
    second.note = Some("second".to_string());
    let raw = format!(
        "{}\n{}\n",
        serde_json::to_string(&first).unwrap(),
        serde_json::to_string(&second).unwrap()
    );
    fs::create_dir_all(manual_file.parent().unwrap()).unwrap();
    fs::write(&manual_file, &raw).unwrap();
    let old_map = base.join("旧 map.json");
    fs::write(&old_map, "OLD MAP CONTENT").unwrap();

    let project_arg = project.to_string_lossy().into_owned();
    let old_map_arg = old_map.to_string_lossy().into_owned();
    let output = run_cli(&[
        "project",
        "map",
        "--project",
        &project_arg,
        "--out",
        &old_map_arg,
        "--strict",
    ]);
    assert!(!output.status.success());
    let error = stderr(&output);
    let manual_text = manual_file.display().to_string();
    assert!(error.contains(&manual_text), "{error}");
    assert!(error.contains(":2:"), "{error}");
    assert!(error.contains("accepted at line 1"), "{error}");
    assert!(error.contains("fix:"), "{error}");
    assert!(error.contains("conflicting duplicate"), "{error}");
    assert!(error.contains("before building the project map"), "{error}");
    assert_eq!(fs::read_to_string(&old_map).unwrap(), "OLD MAP CONTENT");

    let output = run_cli(&["project", "status", "--project", &project_arg, "--json"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let status: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let warnings = status["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    let warning = warnings[0].as_str().unwrap();
    assert!(warning.contains(&manual_text), "{warning}");
    assert!(warning.contains(":2:"), "{warning}");
    assert!(warning.contains("fix:"), "{warning}");
    assert!(warning.contains("conflicting duplicate"), "{warning}");
    assert_eq!(status["crates"][0]["manual_conflict"], 1);
    assert_eq!(status["crates"][0]["manual_active"], 1);

    let base2 = temp_project("map-strict-pending");
    let project2 = base2.join("strict project");
    let root2 = root_entry("0.1.0");
    let u_stale = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-stale",
        "demo::changed",
        "function",
        "New source.",
    );
    let u_pending = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-pending",
        "demo::pending",
        "function",
        "Pending source.",
    );
    write_project(
        &project2,
        "demo@0.1.0",
        vec![(
            "demo@0.1.0",
            root2,
            vec![u_stale.clone(), u_pending.clone()],
        )],
    );
    let manual_file2 = manual_path(&project2, "demo").unwrap();
    let stale = ManualRecord {
        item_id: u_stale.item_id.clone(),
        path: u_stale.path.clone(),
        kind: u_stale.kind.clone(),
        source_hash: source_hash("Old source."),
        source: "Old source.".to_string(),
        translation: "旧译文".to_string(),
        note: None,
    };
    write_manual(&manual_file2, &[stale]).unwrap();
    let old_map2 = base2.join("保留 map.json");
    fs::write(&old_map2, "KEEP OLD MAP").unwrap();
    let project2_arg = project2.to_string_lossy().into_owned();
    let old_map2_arg = old_map2.to_string_lossy().into_owned();
    let output = run_cli(&[
        "project",
        "map",
        "--project",
        &project2_arg,
        "--out",
        &old_map2_arg,
        "--strict",
    ]);
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(
        error.contains("project map failed with 2 error(s)"),
        "{error}"
    );
    assert!(error.contains("was not written or overwritten"), "{error}");
    assert!(
        error.contains("--strict: 1 stale manual record(s) found in active crates"),
        "{error}"
    );
    assert!(
        error.contains("project review list --state stale"),
        "{error}"
    );
    assert!(error.contains("project review set/clear"), "{error}");
    assert!(
        error.contains("--strict: 2 active unit(s) have no valid translation"),
        "{error}"
    );
    assert!(error.contains("path demo::changed"), "{error}");
    assert!(error.contains("demo::pending"), "{error}");
    assert!(error.contains("project translate"), "{error}");
    assert!(error.contains("fix:"), "{error}");
    assert_eq!(fs::read_to_string(&old_map2).unwrap(), "KEEP OLD MAP");

    let _ = fs::remove_dir_all(&base);
    let _ = fs::remove_dir_all(&base2);
}
