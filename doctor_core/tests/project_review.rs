use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use doctor_core::hash::source_hash;
use doctor_core::project::map::{ProjectMapOptions, map_project};
use doctor_core::project::review::{
    ReviewClearOptions, ReviewListOptions, ReviewSetOptions, ReviewState, ReviewTranslationInput,
    review_clear, review_list, review_set,
};
use doctor_core::project::{
    AutoRecord, AutoStatus, CrateEntry, CrateRole, DepMode, DepsConfig, MANIFEST_FORMAT_VERSION,
    Manifest, ManualRecord, ProjectUnit, SelectedBy, TargetConfig, auto_path, manual_path,
    read_manual, units_path, write_auto, write_manifest, write_manual, write_project_units,
};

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

fn write_project(
    project: &Path,
    root_key: &str,
    crates: Vec<(&str, CrateEntry, Vec<ProjectUnit>)>,
) -> Manifest {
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

fn set_text(
    project: &Path,
    crate_spec: &str,
    item: &str,
    kind: Option<&str>,
    translation: &str,
    note: Option<&str>,
) -> Result<doctor_core::project::review::ReviewSetReport, String> {
    review_set(
        project,
        &ReviewSetOptions {
            crate_spec: crate_spec.to_string(),
            item: item.to_string(),
            kind: kind.map(str::to_string),
            input: ReviewTranslationInput::Translation(translation.to_string()),
            note: note.map(str::to_string),
        },
    )
}

fn clear(
    project: &Path,
    crate_spec: &str,
    item: &str,
    kind: Option<&str>,
    source_hash: Option<&str>,
) -> Result<doctor_core::project::review::ReviewClearReport, String> {
    review_clear(
        project,
        &ReviewClearOptions {
            crate_spec: crate_spec.to_string(),
            item: item.to_string(),
            kind: kind.map(str::to_string),
            source_hash: source_hash.map(str::to_string),
        },
    )
}

#[test]
fn review_list_classifies_states_filters_and_reports_json() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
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
    let units = vec![
        u_active.clone(),
        u_stale.clone(),
        u_pending.clone(),
        u_error.clone(),
        u_auto.clone(),
        u_override.clone(),
    ];
    let manifest = write_project(&project, "demo@0.1.0", vec![("demo@0.1.0", root, units)]);
    write_crate_auto(
        &project,
        &manifest,
        "demo@0.1.0",
        &[
            auto_ok(&u_stale, "auto stale", "mock"),
            auto_ok(&u_auto, "auto ok", "mock"),
            auto_error(&u_error, "model timeout", "openai"),
            auto_error(&u_override, "must be ignored", "openai"),
            auto_ok(&u_active, "auto active", "mock"),
        ],
    );

    let manual_file = manual_path(&project, "demo").unwrap();
    let stale_record = ManualRecord {
        item_id: u_stale.item_id.clone(),
        path: u_stale.path.clone(),
        kind: u_stale.kind.clone(),
        source_hash: source_hash("Old stale source."),
        source: "Old stale source.".to_string(),
        translation: "旧人工 stale".to_string(),
        note: Some("old".to_string()),
    };
    let obsolete_record = ManualRecord {
        item_id: "gone-item".to_string(),
        path: "demo::gone".to_string(),
        kind: "function".to_string(),
        source_hash: source_hash("Gone source."),
        source: "Gone source.".to_string(),
        translation: "旧人工 obsolete".to_string(),
        note: None,
    };
    let active_record = manual(&u_active, "人工 active", Some("checked"));
    let mut conflict_record = manual(&u_active, "冲突 active", Some("dup note"));
    conflict_record.note = Some("dup note".to_string());
    let override_record = manual(&u_override, "人工 override", None);
    let lines = [
        serde_json::to_string(&active_record).unwrap(),
        serde_json::to_string(&conflict_record).unwrap(),
        serde_json::to_string(&stale_record).unwrap(),
        serde_json::to_string(&obsolete_record).unwrap(),
        serde_json::to_string(&override_record).unwrap(),
    ];
    fs::create_dir_all(manual_file.parent().unwrap()).unwrap();
    fs::write(&manual_file, format!("{}\n", lines.join("\n"))).unwrap();

    let report = review_list(
        &project,
        &ReviewListOptions {
            crate_spec: None,
            state: ReviewState::All,
        },
    )
    .unwrap();
    assert_eq!(report.crates, ["demo@0.1.0"]);
    assert_eq!(report.state, ReviewState::All);
    assert_eq!(
        report.counts,
        doctor_core::project::review::ReviewCounts {
            active: 2,
            stale: 1,
            obsolete: 1,
            conflict: 1,
            pending: 1,
            error: 1,
            total: 7,
        }
    );
    assert_eq!(report.matched_entries, 7);
    assert_eq!(report.entries.len(), 7);
    assert_eq!(report.warnings.len(), 1);
    let warning = &report.warnings[0];
    assert!(warning.contains("conflicting duplicate"), "{warning}");
    assert!(
        warning.contains(&manual_file.display().to_string()),
        "{warning}"
    );
    assert!(warning.contains("line 2"), "{warning}");
    assert!(warning.contains("line 1"), "{warning}");
    assert!(warning.contains("fix:"), "{warning}");
    assert!(warning.contains("demo::active"), "{warning}");

    let find = |state: ReviewState, item_id: &str| {
        report
            .entries
            .iter()
            .find(|entry| entry.state == state && entry.item_id == item_id)
            .unwrap_or_else(|| panic!("missing {state:?} entry for {item_id}: {report:?}"))
    };
    let active = find(ReviewState::Active, "u-active");
    assert_eq!(active.path, "demo::active");
    assert_eq!(active.kind, "function");
    assert_eq!(active.source_hash, u_active.source_hash);
    assert_eq!(active.source, "Active source.");
    assert_eq!(active.translation.as_deref(), Some("人工 active"));
    assert_eq!(active.note.as_deref(), Some("checked"));
    assert!(active.manual_file.is_some());

    let override_entry = find(ReviewState::Active, "u-override");
    assert_eq!(override_entry.translation.as_deref(), Some("人工 override"));
    assert!(
        !report
            .entries
            .iter()
            .any(|entry| entry.item_id == "u-override" && entry.state == ReviewState::Error),
        "manual translation must mask auto error: {report:?}"
    );

    let stale = find(ReviewState::Stale, "u-stale");
    assert_eq!(stale.source, "Old stale source.");
    assert_eq!(stale.translation.as_deref(), Some("旧人工 stale"));
    assert_eq!(stale.note.as_deref(), Some("old"));
    assert_eq!(stale.source_hash, source_hash("Old stale source."));

    let obsolete = find(ReviewState::Obsolete, "gone-item");
    assert_eq!(obsolete.path, "demo::gone");
    assert_eq!(obsolete.translation.as_deref(), Some("旧人工 obsolete"));

    let conflict = find(ReviewState::Conflict, "u-active");
    assert_eq!(conflict.translation.as_deref(), Some("冲突 active"));
    assert_eq!(
        conflict.accepted_translation.as_deref(),
        Some("人工 active")
    );
    assert_eq!(conflict.note.as_deref(), Some("dup note"));
    assert_eq!(conflict.line, Some(2));
    assert_eq!(conflict.accepted_line, Some(1));

    let pending = find(ReviewState::Pending, "u-pending");
    assert_eq!(pending.path, "demo::pending");
    assert_eq!(pending.source, "Pending source.");
    assert_eq!(pending.source_hash, u_pending.source_hash);
    assert!(pending.translation.is_none());
    assert!(pending.error.is_none());

    let error = find(ReviewState::Error, "u-error");
    assert_eq!(error.error.as_deref(), Some("model timeout"));
    assert_eq!(error.backend.as_deref(), Some("openai"));
    assert_eq!(error.source, "Error source.");
    assert!(error.translation.is_none());
    assert!(
        !report.entries.iter().any(|entry| entry.item_id == "u-auto"
            || entry.item_id == "u-error" && entry.state == ReviewState::Pending),
        "effective auto ok must not be listed: {report:?}"
    );

    for (state, expected_items) in [
        (ReviewState::Active, vec!["u-active", "u-override"]),
        (ReviewState::Stale, vec!["u-stale"]),
        (ReviewState::Obsolete, vec!["gone-item"]),
        (ReviewState::Conflict, vec!["u-active"]),
        (ReviewState::Pending, vec!["u-pending"]),
        (ReviewState::Error, vec!["u-error"]),
    ] {
        let filtered = review_list(
            &project,
            &ReviewListOptions {
                crate_spec: Some("demo".to_string()),
                state,
            },
        )
        .unwrap();
        assert_eq!(filtered.state, state);
        assert_eq!(filtered.counts, report.counts);
        assert_eq!(filtered.matched_entries, expected_items.len());
        let mut ids: Vec<&str> = filtered
            .entries
            .iter()
            .map(|entry| entry.item_id.as_str())
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, expected_items, "state={state:?}");
        assert!(
            filtered.entries.iter().all(|entry| entry.state == state),
            "state={state:?}"
        );
    }

    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["state"], "all");
    assert_eq!(json["counts"]["total"], 7);
    assert_eq!(json["counts"]["conflict"], 1);
    assert_eq!(json["matched_entries"], 7);
    let entries = json["entries"].as_array().unwrap();
    let json_conflict = entries
        .iter()
        .find(|entry| entry["state"] == "conflict")
        .unwrap();
    assert_eq!(json_conflict["item_id"], "u-active");
    assert_eq!(json_conflict["path"], "demo::active");
    assert_eq!(json_conflict["kind"], "function");
    assert_eq!(json_conflict["source_hash"], u_active.source_hash);
    assert_eq!(json_conflict["source"], "Active source.");
    assert_eq!(json_conflict["translation"], "冲突 active");
    assert_eq!(json_conflict["note"], "dup note");
    assert_eq!(json_conflict["accepted_translation"], "人工 active");
    assert_eq!(json_conflict["line"], 2);
    assert_eq!(json_conflict["accepted_line"], 1);
    let json_pending = entries
        .iter()
        .find(|entry| entry["state"] == "pending")
        .unwrap();
    assert!(json_pending.get("translation").is_some());
    assert!(json_pending.get("note").is_some());
    assert_eq!(json_pending["translation"], serde_json::Value::Null);
    assert_eq!(json_pending["error"], serde_json::Value::Null);

    assert_eq!(ReviewState::parse("stale").unwrap(), ReviewState::Stale);
    assert_eq!(ReviewState::parse("all").unwrap(), ReviewState::All);
    assert!(
        ReviewState::parse("bogus")
            .unwrap_err()
            .contains("invalid --state")
    );
    let error = review_list(
        &project,
        &ReviewListOptions {
            crate_spec: Some("missing".to_string()),
            state: ReviewState::All,
        },
    )
    .unwrap_err();
    assert!(error.contains("unknown crate selector"), "{error}");
}

#[test]
fn review_set_updates_shared_manual_and_supports_accept_auto() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let root = root_entry("0.1.0");
    let u_dup_fn = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-dup-fn",
        "demo::dup",
        "function",
        "Dup function.",
    );
    let u_dup_method = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-dup-method",
        "demo::dup",
        "method",
        "Dup method.",
    );
    let u_single = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-single",
        "demo::single",
        "function",
        "Single source.",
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
    let manifest = write_project(
        &project,
        "demo@0.1.0",
        vec![(
            "demo@0.1.0",
            root,
            vec![
                u_dup_fn.clone(),
                u_dup_method.clone(),
                u_single.clone(),
                u_auto.clone(),
                u_auto_error.clone(),
                u_no_auto.clone(),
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

    let manual_file = manual_path(&project, "demo").unwrap();
    let single_old = manual(&u_single, "旧 manual", Some("old"));
    let method_old = manual(&u_dup_method, "保留", None);
    write_manual(&manual_file, &[single_old.clone(), method_old.clone()]).unwrap();

    let error = set_text(&project, "demo", "demo::dup", None, "新译文", None).unwrap_err();
    assert!(error.contains("matches 2 units"), "{error}");
    assert!(error.contains("--kind"), "{error}");
    assert!(error.contains("item_id"), "{error}");
    assert!(error.contains("u-dup-fn"), "{error}");
    assert!(error.contains("u-dup-method"), "{error}");

    let report = set_text(
        &project,
        "demo",
        "demo::dup",
        Some("method"),
        "方法新译文",
        Some("人工"),
    )
    .unwrap();
    assert!(report.updated);
    assert_eq!(report.crate_key, "demo@0.1.0");
    assert_eq!(report.crate_name, "demo");
    assert_eq!(report.manual_path, manual_file);
    assert_eq!(report.previous.as_ref(), Some(&method_old));
    assert_eq!(report.record.item_id, "u-dup-method");
    assert_eq!(report.record.path, "demo::dup");
    assert_eq!(report.record.kind, "method");
    assert_eq!(report.record.source, "Dup method.");
    assert_eq!(report.record.source_hash, u_dup_method.source_hash);
    assert_eq!(report.record.translation, "方法新译文");
    assert_eq!(report.record.note.as_deref(), Some("人工"));
    let loaded = read_manual(&manual_file).unwrap();
    assert_eq!(loaded.len(), 2);
    assert!(loaded.contains(&single_old));
    assert!(loaded.contains(&report.record));
    assert!(!loaded.contains(&method_old));

    // Repeat update updates the existing key instead of appending a duplicate.
    let report = set_text(
        &project,
        "demo",
        "u-dup-method",
        Some("method"),
        "第二版",
        None,
    )
    .unwrap();
    assert!(report.updated);
    assert_eq!(report.previous.as_ref().unwrap().translation, "方法新译文");
    assert_eq!(report.record.note, None);
    let loaded = read_manual(&manual_file).unwrap();
    assert_eq!(loaded.len(), 2);
    assert_eq!(
        loaded
            .iter()
            .find(|record| record.item_id == "u-dup-method")
            .unwrap()
            .translation,
        "第二版"
    );
    assert!(loaded.contains(&single_old));

    // Add a new record by item_id even though its path would be ambiguous.
    let added = set_text(&project, "demo", "u-dup-fn", None, "函数译文", None).unwrap();
    assert!(!added.updated);
    assert!(added.previous.is_none());
    assert_eq!(added.record.item_id, "u-dup-fn");
    assert_eq!(added.record.kind, "function");
    let loaded = read_manual(&manual_file).unwrap();
    assert_eq!(loaded.len(), 3);
    assert!(loaded.contains(&single_old));
    assert!(
        loaded
            .iter()
            .any(|record| record.item_id == "u-dup-method" && record.translation == "第二版")
    );
    assert!(
        loaded
            .iter()
            .any(|record| record.item_id == "u-dup-fn" && record.translation == "函数译文")
    );

    // Unknown item and kind mismatch errors.
    let error = set_text(&project, "demo", "demo::missing", None, "x", None).unwrap_err();
    assert!(error.contains("unknown --item"), "{error}");
    let error = set_text(
        &project,
        "demo",
        "u-dup-method",
        Some("function"),
        "x",
        None,
    )
    .unwrap_err();
    assert!(error.contains("does not match"), "{error}");
    assert!(error.contains("method"), "{error}");
    let error = set_text(&project, "demo", "demo::dup", Some("trait"), "x", None).unwrap_err();
    assert!(error.contains("no unit at path"), "{error}");
    assert!(error.contains("function, method"), "{error}");

    // Blank translations are rejected without touching the file.
    let before = fs::read(&manual_file).unwrap();
    let error = set_text(&project, "demo", "demo::single", None, "  \n\t ", None).unwrap_err();
    assert!(error.contains("blank"), "{error}");
    assert_eq!(fs::read(&manual_file).unwrap(), before);

    // --accept-auto copies the current status=ok auto translation.
    let accepted = review_set(
        &project,
        &ReviewSetOptions {
            crate_spec: "demo".to_string(),
            item: "demo::auto".to_string(),
            kind: None,
            input: ReviewTranslationInput::AcceptAuto,
            note: Some("approved".to_string()),
        },
    )
    .unwrap();
    assert!(!accepted.updated);
    assert_eq!(accepted.record.item_id, "u-auto");
    assert_eq!(accepted.record.source, "Auto source.");
    assert_eq!(accepted.record.source_hash, u_auto.source_hash);
    assert_eq!(accepted.record.translation, "自动译文");
    assert_eq!(accepted.record.note.as_deref(), Some("approved"));
    let loaded = read_manual(&manual_file).unwrap();
    assert!(loaded.contains(&accepted.record));
    assert!(loaded.contains(&single_old));

    let before = fs::read(&manual_file).unwrap();
    let error = review_set(
        &project,
        &ReviewSetOptions {
            crate_spec: "demo".to_string(),
            item: "u-auto-error".to_string(),
            kind: None,
            input: ReviewTranslationInput::AcceptAuto,
            note: None,
        },
    )
    .unwrap_err();
    assert!(error.contains("cannot --accept-auto"), "{error}");
    assert!(error.contains("status=error"), "{error}");
    assert!(error.contains("model exploded"), "{error}");
    assert_eq!(fs::read(&manual_file).unwrap(), before);

    let error = review_set(
        &project,
        &ReviewSetOptions {
            crate_spec: "demo".to_string(),
            item: "demo::no-auto".to_string(),
            kind: None,
            input: ReviewTranslationInput::AcceptAuto,
            note: None,
        },
    )
    .unwrap_err();
    assert!(error.contains("no matching auto record"), "{error}");
    assert!(error.contains("demo::no-auto"), "{error}");
    assert_eq!(fs::read(&manual_file).unwrap(), before);
}

#[test]
fn review_set_and_clear_share_manual_across_active_crate_versions() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let root = root_entry("0.1.0");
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
    let root_unit = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "root-u",
        "demo::f",
        "function",
        "Root source.",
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
    write_project(
        &project,
        "demo@0.1.0",
        vec![
            ("demo@0.1.0", root, vec![root_unit]),
            ("dep@0.1.0", dep_v1, vec![v1_unit.clone()]),
            ("dep@0.2.0", dep_v2, vec![v2_unit.clone()]),
        ],
    );

    let error = set_text(&project, "dep", "dep::shared", None, "x", None).unwrap_err();
    assert!(error.contains("ambiguous crate selector"), "{error}");

    let shared_manual = manual_path(&project, "dep").unwrap();
    let report = set_text(&project, "dep@0.2.0", "dep::shared", None, "V2 译文", None).unwrap();
    assert_eq!(report.crate_key, "dep@0.2.0");
    assert_eq!(report.manual_path, shared_manual);
    assert_eq!(report.record.item_id, "dep-v2");
    let report = set_text(&project, "dep@0.1.0", "dep::shared", None, "V1 译文", None).unwrap();
    assert_eq!(report.crate_key, "dep@0.1.0");
    assert_eq!(report.manual_path, shared_manual);
    assert_eq!(report.record.item_id, "dep-v1");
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

    // Clearing one version's record must keep the other version's shared record.
    let cleared = clear(&project, "dep@0.1.0", "dep::shared", None, None).unwrap();
    assert_eq!(cleared.removed.item_id, "dep-v1");
    assert_eq!(cleared.remaining, 1);
    let loaded = read_manual(&shared_manual).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].item_id, "dep-v2");
    assert_eq!(loaded[0].translation, "V2 译文");

    // list reflects the shared file from each active crate version's perspective.
    let list_v1 = review_list(
        &project,
        &ReviewListOptions {
            crate_spec: Some("dep@0.1.0".to_string()),
            state: ReviewState::All,
        },
    )
    .unwrap();
    assert_eq!(list_v1.counts.obsolete, 1);
    assert_eq!(list_v1.counts.stale, 0);
    let list_v2 = review_list(
        &project,
        &ReviewListOptions {
            crate_spec: Some("dep@0.2.0".to_string()),
            state: ReviewState::All,
        },
    )
    .unwrap();
    assert_eq!(list_v2.counts.active, 1);
    assert_eq!(list_v2.counts.obsolete, 0);
}

#[test]
fn review_clear_targets_current_or_historical_hash_without_touching_others() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let root = root_entry("0.1.0");
    let u_changed = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-changed",
        "demo::changed",
        "function",
        "New source.",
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
    let u_dup_fn = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-dup-fn",
        "demo::dup",
        "function",
        "Dup fn source.",
    );
    let u_dup_method = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-dup-method",
        "demo::dup",
        "method",
        "Dup method source.",
    );
    write_project(
        &project,
        "demo@0.1.0",
        vec![(
            "demo@0.1.0",
            root,
            vec![
                u_changed.clone(),
                u_other.clone(),
                u_dup_fn.clone(),
                u_dup_method.clone(),
            ],
        )],
    );
    let manual_file = manual_path(&project, "demo").unwrap();
    let current = manual(&u_changed, "new zh", Some("current"));
    let historical = ManualRecord {
        item_id: u_changed.item_id.clone(),
        path: u_changed.path.clone(),
        kind: u_changed.kind.clone(),
        source_hash: source_hash("Old source."),
        source: "Old source.".to_string(),
        translation: "old zh".to_string(),
        note: Some("historical".to_string()),
    };
    let other = manual(&u_other, "other zh", None);
    let gone = ManualRecord {
        item_id: "gone".to_string(),
        path: "demo::gone".to_string(),
        kind: "function".to_string(),
        source_hash: source_hash("Gone source."),
        source: "Gone source.".to_string(),
        translation: "gone zh".to_string(),
        note: None,
    };
    let dup_fn = manual(&u_dup_fn, "dup fn zh", None);
    let dup_method = manual(&u_dup_method, "dup method zh", None);
    write_manual(
        &manual_file,
        &[
            current.clone(),
            historical.clone(),
            other.clone(),
            gone.clone(),
            dup_fn.clone(),
            dup_method.clone(),
        ],
    )
    .unwrap();

    let cleared = clear(&project, "demo", "demo::changed", None, None).unwrap();
    assert_eq!(cleared.removed, current);
    assert_eq!(cleared.manual_path, manual_file);
    assert_eq!(cleared.remaining, 5);
    let loaded = read_manual(&manual_file).unwrap();
    assert_eq!(loaded.len(), 5);
    assert!(loaded.contains(&historical));
    assert!(loaded.contains(&other));
    assert!(loaded.contains(&gone));
    assert!(loaded.contains(&dup_fn));
    assert!(loaded.contains(&dup_method));
    assert!(!loaded.contains(&current));

    let before = fs::read(&manual_file).unwrap();
    let error = clear(&project, "demo", "demo::changed", None, None).unwrap_err();
    assert!(error.contains("no manual record found"), "{error}");
    assert!(
        error.contains(&manual_file.display().to_string()),
        "{error}"
    );
    assert!(error.contains(&historical.source_hash), "{error}");
    assert!(error.contains("--source-hash"), "{error}");
    assert_eq!(fs::read(&manual_file).unwrap(), before);

    let error = clear(&project, "demo", "demo::changed", None, Some("sha256:bad")).unwrap_err();
    assert!(error.contains("invalid --source-hash"), "{error}");
    assert_eq!(fs::read(&manual_file).unwrap(), before);

    let cleared = clear(
        &project,
        "demo",
        "u-changed",
        None,
        Some(&historical.source_hash),
    )
    .unwrap();
    assert_eq!(cleared.removed, historical);
    assert_eq!(cleared.remaining, 4);
    let loaded = read_manual(&manual_file).unwrap();
    assert_eq!(loaded.len(), 4);
    assert!(loaded.contains(&other));
    assert!(loaded.contains(&gone));
    assert!(loaded.contains(&dup_fn));
    assert!(loaded.contains(&dup_method));

    let before = fs::read(&manual_file).unwrap();
    let missing_hash = source_hash("never stored");
    let error = clear(&project, "demo", "demo::changed", None, Some(&missing_hash)).unwrap_err();
    assert!(error.contains("no manual record found"), "{error}");
    assert!(
        error.contains("available hashes for this item: -"),
        "{error}"
    );
    assert_eq!(fs::read(&manual_file).unwrap(), before);

    // Ambiguous path requires --kind or item_id, and clear preserves all other records.
    let error = clear(&project, "demo", "demo::dup", None, None).unwrap_err();
    assert!(error.contains("matches 2 units"), "{error}");
    assert!(error.contains("u-dup-fn"), "{error}");
    assert!(error.contains("u-dup-method"), "{error}");
    assert_eq!(fs::read(&manual_file).unwrap(), before);
    let cleared = clear(&project, "demo", "demo::dup", Some("method"), None).unwrap();
    assert_eq!(cleared.removed, dup_method);
    assert_eq!(cleared.remaining, 3);
    let loaded = read_manual(&manual_file).unwrap();
    assert!(loaded.contains(&dup_fn));
    assert!(loaded.contains(&other));
    assert!(loaded.contains(&gone));
    assert!(!loaded.contains(&dup_method));
}

#[test]
fn review_operations_handle_unicode_paths_and_reject_invalid_manual_files() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("目录 with spaces").join("my project");
    let root = root_entry("0.1.0");
    let u = unit(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        "u-space",
        "demo::space",
        "function",
        "Space source.",
    );
    write_project(
        &project,
        "demo@0.1.0",
        vec![("demo@0.1.0", root, vec![u.clone()])],
    );
    let manual_file = manual_path(&project, "demo").unwrap();
    assert!(manual_file.to_string_lossy().contains("目录 with spaces"));

    let set = set_text(
        &project,
        "demo@0.1.0",
        "demo::space",
        None,
        "带空格路径译文",
        Some("路径测试"),
    )
    .unwrap();
    assert_eq!(set.manual_path, manual_file);
    let report = review_list(&project, &ReviewListOptions::default()).unwrap();
    assert_eq!(report.counts.active, 1);
    assert_eq!(
        report.entries[0].translation.as_deref(),
        Some("带空格路径译文")
    );
    let cleared = clear(&project, "demo@0.1.0", "demo::space", None, None).unwrap();
    assert_eq!(cleared.removed.translation, "带空格路径译文");
    assert_eq!(read_manual(&manual_file).unwrap().len(), 0);

    // Invalid source_hash in a shared manual file must report file, line and fix hint.
    let mut bad = manual(&u, "坏哈希", None);
    bad.source_hash = source_hash("different source");
    fs::create_dir_all(manual_file.parent().unwrap()).unwrap();
    fs::write(
        &manual_file,
        format!("{}\n", serde_json::to_string(&bad).unwrap()),
    )
    .unwrap();
    let before = fs::read(&manual_file).unwrap();
    let error = review_list(&project, &ReviewListOptions::default()).unwrap_err();
    let path_text = manual_file.display().to_string();
    assert!(error.contains(&path_text), "{error}");
    assert!(error.contains(":1:"), "{error}");
    assert!(error.contains("source_hash mismatch"), "{error}");
    assert!(error.contains("fix:"), "{error}");
    let error = set_text(&project, "demo", "demo::space", None, "x", None).unwrap_err();
    assert!(error.contains(&path_text), "{error}");
    assert!(error.contains(":1:"), "{error}");
    assert!(error.contains("source_hash mismatch"), "{error}");
    assert_eq!(fs::read(&manual_file).unwrap(), before);
    let error = clear(&project, "demo", "demo::space", None, None).unwrap_err();
    assert!(error.contains(&path_text), "{error}");
    assert!(error.contains("source_hash mismatch"), "{error}");
    assert_eq!(fs::read(&manual_file).unwrap(), before);

    // A conflicting duplicate must block set/clear instead of being silently dropped.
    let first = manual(&u, "第一版", None);
    let mut second = manual(&u, "第二版", None);
    second.note = Some("conflict".to_string());
    let raw = format!(
        "{}\n{}\n",
        serde_json::to_string(&first).unwrap(),
        serde_json::to_string(&second).unwrap()
    );
    fs::write(&manual_file, &raw).unwrap();
    let error = set_text(&project, "demo", "demo::space", None, "新", None).unwrap_err();
    assert!(error.contains(&path_text), "{error}");
    assert!(error.contains(":2:"), "{error}");
    assert!(error.contains("manual conflict"), "{error}");
    assert!(error.contains("fix:"), "{error}");
    assert_eq!(fs::read_to_string(&manual_file).unwrap(), raw);
    let error = clear(&project, "demo", "demo::space", None, None).unwrap_err();
    assert!(error.contains(":2:"), "{error}");
    assert!(error.contains("manual conflict"), "{error}");
    assert_eq!(fs::read_to_string(&manual_file).unwrap(), raw);
}

#[test]
fn map_strict_reports_capped_error_details_and_preserves_old_map() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let root = root_entry("0.1.0");
    let units: Vec<ProjectUnit> = (0..25)
        .map(|index| {
            let path = format!("demo::pending_{index:02}");
            let source = format!("Pending source {index:02}.");
            unit(
                "demo@0.1.0",
                "demo",
                "0.1.0",
                &format!("u-pending-{index:02}"),
                &path,
                "function",
                &source,
            )
        })
        .collect();
    write_project(&project, "demo@0.1.0", vec![("demo@0.1.0", root, units)]);
    let old_map = temp.path().join("existing map.json");
    fs::write(&old_map, "OLD MAP CONTENT").unwrap();
    let error = map_project(
        &project,
        &ProjectMapOptions {
            out: Some(old_map.clone()),
            strict: true,
        },
    )
    .unwrap_err();
    assert!(
        error.contains("project map failed with 1 error(s)"),
        "{error}"
    );
    assert!(error.contains("was not written or overwritten"), "{error}");
    assert!(
        error.contains("--strict: 25 active unit(s) have no valid translation"),
        "{error}"
    );
    assert!(
        error.contains(
            "fix: run `project translate` or set a manual translation via `project review set`"
        ),
        "{error}"
    );
    assert_eq!(
        error
            .matches("has no valid manual/auto translation")
            .count(),
        20,
        "{error}"
    );
    assert!(error.contains("... and 5 more"), "{error}");
    assert_eq!(fs::read_to_string(&old_map).unwrap(), "OLD MAP CONTENT");
}
