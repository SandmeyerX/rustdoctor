use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use doctor_core::extract::Unit;
use doctor_core::hash::source_hash;
use doctor_core::html;
use doctor_core::project::map::{ProjectMapOptions, map_project};
use doctor_core::project::translate::{
    ProjectTranslateOptions, translate_project, translate_project_with,
};
use doctor_core::project::{
    AutoRecord, AutoStatus, CrateEntry, CrateRole, DepMode, DepsConfig, MANIFEST_FORMAT_VERSION,
    Manifest, ManualRecord, ProjectUnit, SelectedBy, TargetConfig, auto_path,
    extract_project_units, manual_path, read_auto, units_path, write_auto, write_manifest,
    write_manual, write_project_units,
};
use doctor_core::translate::{MockTranslator, Translator};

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
            package: "root".to_string(),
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
        signature: format!("fn {path}()"),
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

fn manual(unit: &ProjectUnit, translation: &str) -> ManualRecord {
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

fn write_crate_auto(project: &Path, manifest: &Manifest, key: &str, records: &[AutoRecord]) {
    let entry = &manifest.crates[key];
    write_auto(&auto_path(project, entry).unwrap(), records).unwrap();
}

fn read_crate_auto(project: &Path, manifest: &Manifest, key: &str) -> Vec<AutoRecord> {
    let entry = &manifest.crates[key];
    read_auto(&auto_path(project, entry).unwrap()).unwrap()
}

struct RecordingTranslator {
    prefix: String,
    calls: AtomicUsize,
    seen: Mutex<Vec<String>>,
    fail_needles: Vec<String>,
    interrupt: Option<(Arc<AtomicBool>, usize)>,
    panic_at: Option<usize>,
}

impl RecordingTranslator {
    fn new(prefix: &str) -> Self {
        Self {
            prefix: prefix.to_string(),
            calls: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
            fail_needles: Vec::new(),
            interrupt: None,
            panic_at: None,
        }
    }

    fn fail_on(mut self, needle: &str) -> Self {
        self.fail_needles.push(needle.to_string());
        self
    }

    fn interrupt_after(mut self, flag: Arc<AtomicBool>, call: usize) -> Self {
        self.interrupt = Some((flag, call));
        self
    }

    fn panic_at(mut self, call: usize) -> Self {
        self.panic_at = Some(call);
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
        if self.panic_at == Some(call) {
            panic!("simulated crash at call {call}");
        }
        if self
            .fail_needles
            .iter()
            .any(|needle| unit.source.contains(needle) || masked_text.contains(needle))
        {
            return Err(format!("simulated model error at call {call}"));
        }
        if let Some((flag, after)) = &self.interrupt
            && call >= *after
        {
            flag.store(true, Ordering::SeqCst);
        }
        Ok(format!("{} {}", self.prefix, masked_text))
    }
}

fn rustdoc_args(rustdoc: &Path, args: &[&str]) -> std::process::Command {
    let mut command = std::process::Command::new(rustdoc);
    command.args(args).env("RUSTC_BOOTSTRAP", "1");
    if let Some(stage2) = rustdoc.parent().and_then(Path::parent)
        && stage2.join("lib").join("rustlib").is_dir()
    {
        command.arg("--sysroot").arg(stage2);
    }
    command
}

fn assert_command_success(output: &std::process::Output, what: &str) {
    assert!(
        output.status.success(),
        "{what} failed: {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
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

#[test]
fn crate_selection_handles_filters_ambiguity_and_inactive_crates() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let root = crate_entry(
        "root@0.1.0",
        "root",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let dup1 = crate_entry(
        "dup@0.1.0",
        "dup",
        "0.1.0",
        CrateRole::Dep,
        true,
        SelectedBy::Auto,
    );
    let dup2 = crate_entry(
        "dup@0.2.0",
        "dup",
        "0.2.0",
        CrateRole::Dep,
        true,
        SelectedBy::Auto,
    );
    let old = crate_entry(
        "old@0.1.0",
        "old",
        "0.1.0",
        CrateRole::Dep,
        false,
        SelectedBy::All,
    );
    let root_u = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-one",
        "root::one",
        "function",
        "Root one.",
    );
    let dup1_u = unit(
        "dup@0.1.0",
        "dup",
        "0.1.0",
        "dup-one",
        "dup::one",
        "function",
        "Dup one.",
    );
    let dup2_u = unit(
        "dup@0.2.0",
        "dup",
        "0.2.0",
        "dup-one",
        "dup::one",
        "function",
        "Dup two.",
    );
    let old_u = unit(
        "old@0.1.0",
        "old",
        "0.1.0",
        "old-one",
        "old::one",
        "function",
        "Old one.",
    );
    let manifest = write_project(
        &project,
        "root@0.1.0",
        vec![
            ("root@0.1.0", root, vec![root_u]),
            ("dup@0.1.0", dup1, vec![dup1_u]),
            ("dup@0.2.0", dup2, vec![dup2_u]),
            ("old@0.1.0", old, vec![old_u]),
        ],
    );

    let translator = RecordingTranslator::new("zh");
    let error = translate_project(
        &project,
        &ProjectTranslateOptions {
            crate_specs: vec!["dup".to_string()],
            ..ProjectTranslateOptions::default()
        },
        "mock",
        &translator,
    )
    .unwrap_err();
    assert!(error.contains("ambiguous"), "{error}");
    assert!(error.contains("dup@0.1.0"), "{error}");
    assert!(error.contains("dup@0.2.0"), "{error}");
    assert_eq!(translator.calls(), 0);

    let report = translate_project(
        &project,
        &ProjectTranslateOptions {
            crate_specs: vec!["dup@0.2.0".to_string()],
            ..ProjectTranslateOptions::default()
        },
        "mock",
        &translator,
    )
    .unwrap();
    assert_eq!(report.crates.len(), 1);
    assert_eq!(report.crates[0].crate_key, "dup@0.2.0");
    assert_eq!(translator.calls(), 1);
    assert_eq!(read_crate_auto(&project, &manifest, "dup@0.2.0").len(), 1);
    assert!(read_crate_auto(&project, &manifest, "root@0.1.0").is_empty());
    assert!(read_crate_auto(&project, &manifest, "old@0.1.0").is_empty());

    let error = translate_project(
        &project,
        &ProjectTranslateOptions {
            crate_specs: vec!["old@0.1.0".to_string()],
            ..ProjectTranslateOptions::default()
        },
        "mock",
        &translator,
    )
    .unwrap_err();
    assert!(error.contains("inactive"), "{error}");

    let error = translate_project(
        &project,
        &ProjectTranslateOptions {
            crate_specs: vec!["missing".to_string()],
            ..ProjectTranslateOptions::default()
        },
        "mock",
        &translator,
    )
    .unwrap_err();
    assert!(error.contains("unknown crate selector"), "{error}");

    let report = translate_project(
        &project,
        &ProjectTranslateOptions {
            crate_specs: vec!["dup@0.1.0".to_string(), "root".to_string()],
            ..ProjectTranslateOptions::default()
        },
        "mock",
        &translator,
    )
    .unwrap();
    let keys: Vec<&str> = report
        .crates
        .iter()
        .map(|entry| entry.crate_key.as_str())
        .collect();
    assert_eq!(keys, vec!["root@0.1.0", "dup@0.1.0"]);
    assert_eq!(
        translator.seen(),
        vec![
            "dup::one".to_string(),
            "root::one".to_string(),
            "dup::one".to_string()
        ]
    );
    assert_eq!(read_crate_auto(&project, &manifest, "root@0.1.0").len(), 1);
    assert_eq!(read_crate_auto(&project, &manifest, "dup@0.1.0").len(), 1);
}

#[test]
fn default_translate_skips_manual_and_reuses_existing_source_then_force_preserves_manual() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let root = crate_entry(
        "root@0.1.0",
        "root",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let dep = crate_entry(
        "dep@0.1.0",
        "dep",
        "0.1.0",
        CrateRole::Dep,
        true,
        SelectedBy::Auto,
    );
    let u_a = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-a",
        "root::a",
        "function",
        "Shared source.",
    );
    let u_b = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-b",
        "root::b",
        "function",
        "Shared source.",
    );
    let u_c = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-c",
        "root::c",
        "function",
        "Existing source.",
    );
    let u_e = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-e",
        "root::e",
        "function",
        "Existing source.",
    );
    let u_m = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-m",
        "root::m",
        "function",
        "Manual source.",
    );
    let d_a = unit(
        "dep@0.1.0",
        "dep",
        "0.1.0",
        "dep-a",
        "dep::a",
        "function",
        "Shared source.",
    );
    let manifest = write_project(
        &project,
        "root@0.1.0",
        vec![
            (
                "root@0.1.0",
                root,
                vec![
                    u_a.clone(),
                    u_b.clone(),
                    u_c.clone(),
                    u_e.clone(),
                    u_m.clone(),
                ],
            ),
            ("dep@0.1.0", dep, vec![d_a.clone()]),
        ],
    );
    write_crate_auto(
        &project,
        &manifest,
        "root@0.1.0",
        &[auto_ok(&u_e, "existing zh", "old-backend")],
    );
    let manual_file = manual_path(&project, "root").unwrap();
    write_manual(&manual_file, &[manual(&u_m, "manual zh")]).unwrap();
    let manual_before = fs::read(&manual_file).unwrap();

    let translator = RecordingTranslator::new("mock");
    let report = translate_project(
        &project,
        &ProjectTranslateOptions::default(),
        "mock",
        &translator,
    )
    .unwrap();
    assert_eq!(report.model_calls, 1);
    assert_eq!(report.translated, 1);
    assert_eq!(report.failed, 0);
    assert_eq!(report.reused_existing, 1);
    assert_eq!(report.reused_source, 3);
    assert_eq!(report.skipped_manual, 1);
    assert_eq!(report.written, 4);
    assert_eq!(translator.calls(), 1);
    assert_eq!(translator.seen(), vec!["root::a".to_string()]);
    let root_summary = report
        .crates
        .iter()
        .find(|entry| entry.crate_key == "root@0.1.0")
        .unwrap();
    assert_eq!(root_summary.units, 5);
    assert_eq!(root_summary.candidates, 3);
    assert_eq!(root_summary.translated, 1);
    assert_eq!(root_summary.reused_existing, 1);
    assert_eq!(root_summary.reused_source, 2);
    assert_eq!(root_summary.skipped_manual, 1);
    assert_eq!(root_summary.updated_records, 3);
    let dep_summary = report
        .crates
        .iter()
        .find(|entry| entry.crate_key == "dep@0.1.0")
        .unwrap();
    assert_eq!(dep_summary.reused_source, 1);
    assert_eq!(dep_summary.updated_records, 1);

    let root_auto = read_crate_auto(&project, &manifest, "root@0.1.0");
    assert_eq!(root_auto.len(), 4);
    let by_id: BTreeMap<&str, &AutoRecord> = root_auto
        .iter()
        .map(|record| (record.item_id.as_str(), record))
        .collect();
    assert_eq!(by_id["root-a"].translation, "mock Shared source.");
    assert_eq!(by_id["root-b"].translation, "mock Shared source.");
    assert_eq!(by_id["root-c"].translation, "existing zh");
    assert_eq!(by_id["root-c"].backend, "old-backend");
    assert_eq!(by_id["root-e"].translation, "existing zh");
    let dep_auto = read_crate_auto(&project, &manifest, "dep@0.1.0");
    assert_eq!(dep_auto.len(), 1);
    assert_eq!(dep_auto[0].translation, "mock Shared source.");
    assert_eq!(dep_auto[0].backend, "mock");
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);

    let root_auto_before =
        fs::read(auto_path(&project, &manifest.crates["root@0.1.0"]).unwrap()).unwrap();
    let dep_auto_before =
        fs::read(auto_path(&project, &manifest.crates["dep@0.1.0"]).unwrap()).unwrap();
    let translator2 = RecordingTranslator::new("unused");
    let report = translate_project(
        &project,
        &ProjectTranslateOptions::default(),
        "mock",
        &translator2,
    )
    .unwrap();
    assert_eq!(report.model_calls, 0);
    assert_eq!(report.translated, 0);
    assert_eq!(report.reused_existing, 5);
    assert_eq!(report.reused_source, 0);
    assert_eq!(report.skipped_manual, 1);
    assert_eq!(report.written, 0);
    assert_eq!(translator2.calls(), 0);
    assert_eq!(
        fs::read(auto_path(&project, &manifest.crates["root@0.1.0"]).unwrap()).unwrap(),
        root_auto_before
    );
    assert_eq!(
        fs::read(auto_path(&project, &manifest.crates["dep@0.1.0"]).unwrap()).unwrap(),
        dep_auto_before
    );
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);

    let translator3 = RecordingTranslator::new("force");
    let report = translate_project(
        &project,
        &ProjectTranslateOptions {
            force: true,
            ..ProjectTranslateOptions::default()
        },
        "hy2-mt",
        &translator3,
    )
    .unwrap();
    assert_eq!(report.model_calls, 2);
    assert_eq!(report.translated, 2);
    assert_eq!(report.reused_source, 3);
    assert_eq!(report.skipped_manual, 1);
    assert_eq!(report.written, 5);
    assert_eq!(translator3.calls(), 2);
    assert_eq!(
        translator3.seen(),
        vec!["root::a".to_string(), "root::c".to_string()]
    );
    let root_auto = read_crate_auto(&project, &manifest, "root@0.1.0");
    assert_eq!(root_auto.len(), 4);
    assert!(
        root_auto
            .iter()
            .all(|record| record.backend == "hy2-mt" && record.status == AutoStatus::Ok),
        "{root_auto:?}"
    );
    let by_id: BTreeMap<&str, &AutoRecord> = root_auto
        .iter()
        .map(|record| (record.item_id.as_str(), record))
        .collect();
    assert_eq!(by_id["root-a"].translation, "force Shared source.");
    assert_eq!(by_id["root-b"].translation, "force Shared source.");
    assert_eq!(by_id["root-c"].translation, "force Existing source.");
    assert_eq!(by_id["root-e"].translation, "force Existing source.");
    let dep_auto = read_crate_auto(&project, &manifest, "dep@0.1.0");
    assert_eq!(dep_auto.len(), 1);
    assert_eq!(dep_auto[0].translation, "force Shared source.");
    assert_eq!(dep_auto[0].backend, "hy2-mt");
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);
}

#[test]
fn limit_counts_only_new_model_entries_and_root_is_processed_first() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let root = crate_entry(
        "zzz@0.1.0",
        "zzz",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let dep = crate_entry(
        "aaa@0.1.0",
        "aaa",
        "0.1.0",
        CrateRole::Dep,
        true,
        SelectedBy::Auto,
    );
    let a1 = unit(
        "zzz@0.1.0",
        "zzz",
        "0.1.0",
        "a1",
        "zzz::a1",
        "function",
        "Source A.",
    );
    let a2 = unit(
        "zzz@0.1.0",
        "zzz",
        "0.1.0",
        "a2",
        "zzz::a2",
        "function",
        "Source A.",
    );
    let b = unit(
        "zzz@0.1.0",
        "zzz",
        "0.1.0",
        "b",
        "zzz::b",
        "function",
        "Source B.",
    );
    let a3 = unit(
        "aaa@0.1.0",
        "aaa",
        "0.1.0",
        "a3",
        "aaa::a3",
        "function",
        "Source A.",
    );
    let c = unit(
        "aaa@0.1.0",
        "aaa",
        "0.1.0",
        "c",
        "aaa::c",
        "function",
        "Source C.",
    );
    let manifest = write_project(
        &project,
        "zzz@0.1.0",
        vec![
            ("zzz@0.1.0", root, vec![a1.clone(), a2.clone(), b.clone()]),
            ("aaa@0.1.0", dep, vec![a3.clone(), c.clone()]),
        ],
    );

    let translator = RecordingTranslator::new("limit");
    let report = translate_project(
        &project,
        &ProjectTranslateOptions {
            limit: Some(1),
            ..ProjectTranslateOptions::default()
        },
        "mock",
        &translator,
    )
    .unwrap();
    assert_eq!(report.model_calls, 1);
    assert_eq!(report.translated, 1);
    assert_eq!(report.reused_source, 2);
    assert_eq!(report.deferred_limit, 2);
    assert_eq!(report.written, 3);
    assert_eq!(translator.calls(), 1);
    assert_eq!(translator.seen(), vec!["zzz::a1".to_string()]);

    let root_auto = read_crate_auto(&project, &manifest, "zzz@0.1.0");
    let root_ids: Vec<&str> = root_auto
        .iter()
        .map(|record| record.item_id.as_str())
        .collect();
    assert_eq!(root_ids, vec!["a1", "a2"]);
    let dep_auto = read_crate_auto(&project, &manifest, "aaa@0.1.0");
    let dep_ids: Vec<&str> = dep_auto
        .iter()
        .map(|record| record.item_id.as_str())
        .collect();
    assert_eq!(dep_ids, vec!["a3"]);
    assert_eq!(root_auto[0].translation, root_auto[1].translation);
    assert_eq!(root_auto[0].translation, dep_auto[0].translation);

    let translator2 = RecordingTranslator::new("second");
    let report = translate_project(
        &project,
        &ProjectTranslateOptions::default(),
        "mock",
        &translator2,
    )
    .unwrap();
    assert_eq!(report.model_calls, 2);
    assert_eq!(report.translated, 2);
    assert_eq!(report.reused_existing, 3);
    assert_eq!(report.reused_source, 0);
    assert_eq!(report.written, 2);
    assert_eq!(
        translator2.seen(),
        vec!["zzz::b".to_string(), "aaa::c".to_string()]
    );
    assert_eq!(read_crate_auto(&project, &manifest, "zzz@0.1.0").len(), 3);
    assert_eq!(read_crate_auto(&project, &manifest, "aaa@0.1.0").len(), 2);
}

#[test]
fn model_errors_are_recorded_and_retried_then_reused_by_source() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let root = crate_entry(
        "root@0.1.0",
        "root",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let e1 = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "e1",
        "root::e1",
        "function",
        "Error source.",
    );
    let e2 = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "e2",
        "root::e2",
        "function",
        "Error source.",
    );
    let g = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "g",
        "root::g",
        "function",
        "Good source.",
    );
    let manifest = write_project(
        &project,
        "root@0.1.0",
        vec![("root@0.1.0", root, vec![e1.clone(), e2.clone(), g.clone()])],
    );

    let failing = RecordingTranslator::new("failed").fail_on("Error source.");
    let report = translate_project(
        &project,
        &ProjectTranslateOptions::default(),
        "mock",
        &failing,
    )
    .unwrap();
    assert_eq!(report.model_calls, 3);
    assert_eq!(report.translated, 1);
    assert_eq!(report.failed, 2);
    assert_eq!(report.written, 3);
    let auto = read_crate_auto(&project, &manifest, "root@0.1.0");
    assert_eq!(auto.len(), 3);
    for record in &auto {
        if record.item_id == "g" {
            assert_eq!(record.status, AutoStatus::Ok);
            assert_eq!(record.translation, "failed Good source.");
            assert!(record.error.is_none());
        } else {
            assert_eq!(record.status, AutoStatus::Error);
            assert!(record.translation.is_empty());
            assert!(
                record
                    .error
                    .as_deref()
                    .is_some_and(|error| error.contains("simulated model error"))
            );
        }
    }

    let retry = RecordingTranslator::new("retry");
    let report = translate_project(
        &project,
        &ProjectTranslateOptions::default(),
        "mock",
        &retry,
    )
    .unwrap();
    assert_eq!(report.model_calls, 1);
    assert_eq!(report.translated, 1);
    assert_eq!(report.failed, 0);
    assert_eq!(report.reused_existing, 1);
    assert_eq!(report.reused_source, 1);
    assert_eq!(report.written, 2);
    assert_eq!(retry.calls(), 1);
    let auto = read_crate_auto(&project, &manifest, "root@0.1.0");
    assert_eq!(auto.len(), 3);
    let by_id: BTreeMap<&str, &AutoRecord> = auto
        .iter()
        .map(|record| (record.item_id.as_str(), record))
        .collect();
    assert_eq!(by_id["e1"].status, AutoStatus::Ok);
    assert_eq!(by_id["e2"].status, AutoStatus::Ok);
    assert_eq!(by_id["e1"].translation, "retry Error source.");
    assert_eq!(by_id["e2"].translation, "retry Error source.");
    assert_eq!(by_id["g"].translation, "failed Good source.");
}

#[test]
fn interruption_saves_completed_records_and_next_run_continues() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let root = crate_entry(
        "root@0.1.0",
        "root",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let old = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "old",
        "root::old",
        "function",
        "Old source.",
    );
    let p1 = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "p1",
        "root::p1",
        "function",
        "Pending 1.",
    );
    let p2 = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "p2",
        "root::p2",
        "function",
        "Pending 2.",
    );
    let p3 = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "p3",
        "root::p3",
        "function",
        "Pending 3.",
    );
    let p4 = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "p4",
        "root::p4",
        "function",
        "Pending 4.",
    );
    let manifest = write_project(
        &project,
        "root@0.1.0",
        vec![("root@0.1.0", root, vec![old.clone(), p1, p2, p3, p4])],
    );
    write_crate_auto(
        &project,
        &manifest,
        "root@0.1.0",
        &[auto_ok(&old, "old zh", "mock")],
    );

    let flag = Arc::new(AtomicBool::new(false));
    let translator = RecordingTranslator::new("interrupt").interrupt_after(Arc::clone(&flag), 2);
    let mut progress_events = Vec::new();
    let report = translate_project_with(
        &project,
        &ProjectTranslateOptions::default(),
        "mock",
        &translator,
        flag.as_ref(),
        &mut |state| progress_events.push((state.total, state.processed, state.path.clone())),
    )
    .unwrap();
    assert!(report.interrupted);
    assert_eq!(report.model_calls, 2);
    assert_eq!(report.translated, 2);
    assert_eq!(report.written, 2);
    assert_eq!(progress_events.first().unwrap().0, 4);
    assert_eq!(progress_events.last().unwrap().1, 2);
    assert!(!project.join(".translate-journal.jsonl").exists());
    let auto = read_crate_auto(&project, &manifest, "root@0.1.0");
    assert_eq!(auto.len(), 3);
    let by_id: BTreeMap<&str, &AutoRecord> = auto
        .iter()
        .map(|record| (record.item_id.as_str(), record))
        .collect();
    assert_eq!(by_id["old"].translation, "old zh");
    assert_eq!(by_id["p1"].translation, "interrupt Pending 1.");
    assert_eq!(by_id["p2"].translation, "interrupt Pending 2.");
    assert!(!by_id.contains_key("p3"));
    assert!(!by_id.contains_key("p4"));

    let translator2 = RecordingTranslator::new("resume");
    let report = translate_project(
        &project,
        &ProjectTranslateOptions::default(),
        "mock",
        &translator2,
    )
    .unwrap();
    assert!(!report.interrupted);
    assert_eq!(report.model_calls, 2);
    assert_eq!(report.translated, 2);
    assert_eq!(report.reused_existing, 3);
    assert_eq!(report.written, 2);
    assert_eq!(
        translator2.seen(),
        vec!["root::p3".to_string(), "root::p4".to_string()]
    );
    let auto = read_crate_auto(&project, &manifest, "root@0.1.0");
    assert_eq!(auto.len(), 5);
}

#[test]
fn crash_mid_run_leaves_old_auto_intact_and_journal_recovers_on_next_run() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let root = crate_entry(
        "root@0.1.0",
        "root",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let old = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "old",
        "root::old",
        "function",
        "Old source.",
    );
    let p1 = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "p1",
        "root::p1",
        "function",
        "Pending 1.",
    );
    let p2 = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "p2",
        "root::p2",
        "function",
        "Pending 2.",
    );
    let p3 = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "p3",
        "root::p3",
        "function",
        "Pending 3.",
    );
    let manifest = write_project(
        &project,
        "root@0.1.0",
        vec![("root@0.1.0", root, vec![old.clone(), p1, p2, p3])],
    );
    write_crate_auto(
        &project,
        &manifest,
        "root@0.1.0",
        &[auto_ok(&old, "old zh", "mock")],
    );
    let auto_file = auto_path(&project, &manifest.crates["root@0.1.0"]).unwrap();
    let auto_before = fs::read(&auto_file).unwrap();

    let crashing = RecordingTranslator::new("crash").panic_at(3);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        translate_project(
            &project,
            &ProjectTranslateOptions::default(),
            "mock",
            &crashing,
        )
    }));
    assert!(result.is_err());
    assert_eq!(fs::read(&auto_file).unwrap(), auto_before);
    let journal_path = project.join(".translate-journal.jsonl");
    assert!(journal_path.is_file());
    let journal_lines = fs::read_to_string(&journal_path).unwrap();
    assert_eq!(
        journal_lines
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count(),
        2
    );
    let auto = read_crate_auto(&project, &manifest, "root@0.1.0");
    assert_eq!(auto.len(), 1);
    assert_eq!(auto[0].item_id, "old");

    let translator = RecordingTranslator::new("resume");
    let report = translate_project(
        &project,
        &ProjectTranslateOptions::default(),
        "mock",
        &translator,
    )
    .unwrap();
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("recovered 2 completed translation record(s)")),
        "{:?}",
        report.warnings
    );
    assert_eq!(report.model_calls, 1);
    assert_eq!(report.translated, 1);
    assert_eq!(report.reused_existing, 3);
    assert_eq!(translator.seen(), vec!["root::p3".to_string()]);
    assert!(!journal_path.exists());
    let auto = read_crate_auto(&project, &manifest, "root@0.1.0");
    assert_eq!(auto.len(), 4);
    let by_id: BTreeMap<&str, &AutoRecord> = auto
        .iter()
        .map(|record| (record.item_id.as_str(), record))
        .collect();
    assert_eq!(by_id["p1"].translation, "crash Pending 1.");
    assert_eq!(by_id["p2"].translation, "crash Pending 2.");
    assert_eq!(by_id["p3"].translation, "resume Pending 3.");
}

#[test]
fn journal_recovery_validates_entries_and_keeps_old_auto_on_invalid_journal() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let root = crate_entry(
        "root@0.1.0",
        "root",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let u1 = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "u1",
        "root::u1",
        "function",
        "Recovered source.",
    );
    let manifest = write_project(
        &project,
        "root@0.1.0",
        vec![("root@0.1.0", root, vec![u1.clone()])],
    );
    write_crate_auto(
        &project,
        &manifest,
        "root@0.1.0",
        &[auto_ok(&u1, "old zh", "mock")],
    );
    let auto_file = auto_path(&project, &manifest.crates["root@0.1.0"]).unwrap();
    let old_auto = fs::read(&auto_file).unwrap();
    let journal_path = project.join(".translate-journal.jsonl");
    fs::write(&journal_path, "{ this is not json\n").unwrap();

    let translator = RecordingTranslator::new("panic").panic_at(1);
    let error = translate_project(
        &project,
        &ProjectTranslateOptions {
            force: true,
            ..ProjectTranslateOptions::default()
        },
        "mock",
        &translator,
    )
    .unwrap_err();
    assert!(error.contains("invalid translation journal"), "{error}");
    assert_eq!(fs::read(&auto_file).unwrap(), old_auto);
    assert!(journal_path.is_file());

    fs::remove_file(&journal_path).unwrap();
    let record = auto_ok(&u1, "recovered zh", "mock");
    let entry = serde_json::json!({
        "crate_key": "root@0.1.0",
        "record": record,
    });
    fs::write(
        &journal_path,
        format!("{}\n", serde_json::to_string(&entry).unwrap()),
    )
    .unwrap();
    let report = translate_project(
        &project,
        &ProjectTranslateOptions::default(),
        "mock",
        &RecordingTranslator::new("panic").panic_at(1),
    )
    .unwrap();
    assert_eq!(report.model_calls, 0);
    assert_eq!(report.reused_existing, 1);
    assert_eq!(report.written, 0);
    assert!(!journal_path.exists());
    let auto = read_crate_auto(&project, &manifest, "root@0.1.0");
    assert_eq!(auto.len(), 1);
    assert_eq!(auto[0].translation, "recovered zh");
}

#[test]
fn manual_duplicate_conflicts_warn_during_translate_without_touching_manual() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let root = crate_entry(
        "root@0.1.0",
        "root",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let u_m = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "m",
        "root::m",
        "function",
        "Manual source.",
    );
    let u_p = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "p",
        "root::p",
        "function",
        "Pending source.",
    );
    let manifest = write_project(
        &project,
        "root@0.1.0",
        vec![("root@0.1.0", root, vec![u_m.clone(), u_p.clone()])],
    );
    let manual_file = manual_path(&project, "root").unwrap();
    write_manual(&manual_file, &[manual(&u_m, "first zh")]).unwrap();
    let mut raw = fs::read_to_string(&manual_file).unwrap();
    let mut duplicate = manual(&u_m, "second zh");
    duplicate.note = Some("duplicate".to_string());
    raw.push_str(&serde_json::to_string(&duplicate).unwrap());
    raw.push('\n');
    fs::write(&manual_file, &raw).unwrap();
    let manual_before = fs::read(&manual_file).unwrap();

    let report = translate_project(
        &project,
        &ProjectTranslateOptions::default(),
        "mock",
        &RecordingTranslator::new("zh"),
    )
    .unwrap();
    assert_eq!(report.skipped_manual, 1);
    assert_eq!(report.model_calls, 1);
    assert_eq!(report.translated, 1);
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("conflicting duplicate record")),
        "{:?}",
        report.warnings
    );
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);
    let auto = read_crate_auto(&project, &manifest, "root@0.1.0");
    assert_eq!(auto.len(), 1);
    assert_eq!(auto[0].item_id, "p");
}

#[test]
fn map_prefers_manual_and_resolves_auto_conflicts_with_warnings() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let root = crate_entry(
        "root@0.1.0",
        "root",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let dep = crate_entry(
        "dep@0.1.0",
        "dep",
        "0.1.0",
        CrateRole::Dep,
        true,
        SelectedBy::Auto,
    );
    let old = crate_entry(
        "old@0.1.0",
        "old",
        "0.1.0",
        CrateRole::Dep,
        false,
        SelectedBy::All,
    );
    let u_auto1 = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-auto1",
        "root::auto1",
        "function",
        "Shared auto.",
    );
    let u_manual = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-manual",
        "root::manual",
        "function",
        "Manual wins.",
    );
    let u_same = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-same",
        "root::same",
        "function",
        "Same source.",
    );
    let u_empty = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-empty",
        "root::empty",
        "function",
        "",
    );
    let u_pending = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-pending",
        "root::pending",
        "function",
        "Pending source.",
    );
    let u_error = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-error",
        "root::error",
        "function",
        "Error source.",
    );
    let d_auto2 = unit(
        "dep@0.1.0",
        "dep",
        "0.1.0",
        "dep-auto2",
        "dep::auto2",
        "function",
        "Shared auto.",
    );
    let d_manual2 = unit(
        "dep@0.1.0",
        "dep",
        "0.1.0",
        "dep-manual2",
        "dep::manual2",
        "function",
        "Manual wins.",
    );
    let d_same2 = unit(
        "dep@0.1.0",
        "dep",
        "0.1.0",
        "dep-same2",
        "dep::same2",
        "function",
        "Same source.",
    );
    let old_u = unit(
        "old@0.1.0",
        "old",
        "0.1.0",
        "old-one",
        "old::one",
        "function",
        "Inactive source.",
    );
    let manifest = write_project(
        &project,
        "root@0.1.0",
        vec![
            (
                "root@0.1.0",
                root,
                vec![
                    u_auto1.clone(),
                    u_manual.clone(),
                    u_same.clone(),
                    u_empty.clone(),
                    u_pending,
                    u_error.clone(),
                ],
            ),
            (
                "dep@0.1.0",
                dep,
                vec![d_auto2.clone(), d_manual2.clone(), d_same2.clone()],
            ),
            ("old@0.1.0", old, vec![old_u.clone()]),
        ],
    );
    write_crate_auto(
        &project,
        &manifest,
        "root@0.1.0",
        &[
            auto_ok(&u_auto1, "root auto zh", "mock"),
            auto_ok(&u_manual, "auto baseline zh", "mock"),
            auto_ok(&u_same, "same zh", "mock"),
            auto_ok(&u_empty, "empty source zh", "mock"),
            auto_error(&u_error, "boom", "mock"),
        ],
    );
    write_crate_auto(
        &project,
        &manifest,
        "dep@0.1.0",
        &[
            auto_ok(&d_auto2, "dep auto zh", "mock"),
            auto_ok(&d_manual2, "dep auto differs zh", "mock"),
            auto_ok(&d_same2, "same zh", "mock"),
        ],
    );
    write_crate_auto(
        &project,
        &manifest,
        "old@0.1.0",
        &[auto_ok(&old_u, "inactive zh", "mock")],
    );
    let manual_file = manual_path(&project, "root").unwrap();
    write_manual(&manual_file, &[manual(&u_manual, "manual chosen zh")]).unwrap();
    let manual_before = fs::read(&manual_file).unwrap();

    let report = map_project(&project, &ProjectMapOptions::default()).unwrap();
    let map_path = project.join("translations.map.json");
    assert_eq!(report.out_path, map_path);
    assert_eq!(report.entries, 3);
    assert_eq!(report.crates, 2);
    assert_eq!(report.units, 9);
    assert_eq!(report.manual_units, 1);
    assert_eq!(report.auto_units, 6);
    assert_eq!(report.manual_entries, 1);
    assert_eq!(report.auto_entries, 2);
    assert_eq!(report.manual_overrides, 1);
    assert_eq!(report.auto_conflicts, 1);
    assert_eq!(report.skipped_units, 2);
    assert_eq!(report.pending_units, 2);
    assert_eq!(report.empty_source_units, 1);
    assert_eq!(report.stale_manual, 0);
    assert_eq!(report.obsolete_manual, 0);
    assert_eq!(report.warnings.len(), 2, "{:?}", report.warnings);
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("manual translation overrides")),
        "{:?}",
        report.warnings
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("auto translation conflict")
                && warning.contains("root@0.1.0")),
        "{:?}",
        report.warnings
    );
    let map: BTreeMap<String, String> =
        serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
    assert_eq!(
        map,
        BTreeMap::from([
            ("Manual wins.".to_string(), "manual chosen zh".to_string()),
            ("Same source.".to_string(), "same zh".to_string()),
            ("Shared auto.".to_string(), "root auto zh".to_string()),
        ])
    );
    let raw_map = fs::read_to_string(&map_path).unwrap();
    let manual_pos = raw_map.find("\"Manual wins.\"").unwrap();
    let same_pos = raw_map.find("\"Same source.\"").unwrap();
    let shared_pos = raw_map.find("\"Shared auto.\"").unwrap();
    assert!(manual_pos < same_pos && same_pos < shared_pos, "{raw_map}");
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);

    let custom = temp.path().join("custom").join("map.json");
    fs::create_dir_all(custom.parent().unwrap()).unwrap();
    fs::write(&custom, b"OLD MAP\n").unwrap();
    let error = map_project(
        &project,
        &ProjectMapOptions {
            out: Some(custom.clone()),
            strict: true,
        },
    )
    .unwrap_err();
    assert!(error.contains("--strict"), "{error}");
    assert!(error.contains("auto translation conflict"), "{error}");
    assert!(error.contains("no valid translation"), "{error}");
    assert_eq!(fs::read(&custom).unwrap(), b"OLD MAP\n");

    let report = map_project(
        &project,
        &ProjectMapOptions {
            out: Some(custom.clone()),
            strict: false,
        },
    )
    .unwrap();
    assert_eq!(report.out_path, custom);
    let custom_map: BTreeMap<String, String> =
        serde_json::from_slice(&fs::read(&custom).unwrap()).unwrap();
    assert_eq!(custom_map, map);
}

#[test]
fn map_manual_conflicts_fail_in_default_and_strict_modes_without_overwrite() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let root = crate_entry(
        "root@0.1.0",
        "root",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let dep = crate_entry(
        "dep@0.1.0",
        "dep",
        "0.1.0",
        CrateRole::Dep,
        true,
        SelectedBy::Auto,
    );
    let u_root = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-conflict",
        "root::conflict",
        "function",
        "Conflict source.",
    );
    let u_dep = unit(
        "dep@0.1.0",
        "dep",
        "0.1.0",
        "dep-conflict",
        "dep::conflict",
        "function",
        "Conflict source.",
    );
    let _manifest = write_project(
        &project,
        "root@0.1.0",
        vec![
            ("root@0.1.0", root, vec![u_root.clone()]),
            ("dep@0.1.0", dep, vec![u_dep.clone()]),
        ],
    );
    let root_manual = manual_path(&project, "root").unwrap();
    let dep_manual = manual_path(&project, "dep").unwrap();
    write_manual(&root_manual, &[manual(&u_root, "manual one")]).unwrap();
    write_manual(&dep_manual, &[manual(&u_dep, "manual two")]).unwrap();
    let root_before = fs::read(&root_manual).unwrap();
    let dep_before = fs::read(&dep_manual).unwrap();
    let map_path = project.join("translations.map.json");
    fs::write(&map_path, b"OLD MAP\n").unwrap();

    for strict in [false, true] {
        let error = map_project(&project, &ProjectMapOptions { out: None, strict }).unwrap_err();
        assert!(error.contains("manual translation conflict"), "{error}");
        assert!(error.contains("Conflict source."), "{error}");
        assert!(error.contains("root-conflict"), "{error}");
        assert!(error.contains("dep-conflict"), "{error}");
        assert_eq!(fs::read(&map_path).unwrap(), b"OLD MAP\n");
        assert_eq!(fs::read(&root_manual).unwrap(), root_before);
        assert_eq!(fs::read(&dep_manual).unwrap(), dep_before);
    }

    // A duplicate-key conflict inside one shared manual file must also fail map.
    let temp2 = tempfile::tempdir().unwrap();
    let project2 = temp2.path().join("project");
    let root2 = crate_entry(
        "root@0.1.0",
        "root",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let u = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "u",
        "root::u",
        "function",
        "Scan conflict source.",
    );
    let _manifest2 = write_project(
        &project2,
        "root@0.1.0",
        vec![("root@0.1.0", root2, vec![u.clone()])],
    );
    let manual_file = manual_path(&project2, "root").unwrap();
    write_manual(&manual_file, &[manual(&u, "first zh")]).unwrap();
    let mut raw = fs::read_to_string(&manual_file).unwrap();
    let mut duplicate = manual(&u, "second zh");
    duplicate.note = Some("duplicate".to_string());
    raw.push_str(&serde_json::to_string(&duplicate).unwrap());
    raw.push('\n');
    fs::write(&manual_file, &raw).unwrap();
    let manual_before = fs::read(&manual_file).unwrap();
    let map_path2 = project2.join("translations.map.json");
    fs::write(&map_path2, b"OLD MAP 2\n").unwrap();
    let error = map_project(&project2, &ProjectMapOptions::default()).unwrap_err();
    assert!(error.contains("conflicting duplicate record"), "{error}");
    assert!(error.contains("manual"), "{error}");
    assert_eq!(fs::read(&map_path2).unwrap(), b"OLD MAP 2\n");
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);
}

#[test]
fn map_strict_rejects_stale_manual_but_default_uses_current_auto_and_ignores_obsolete() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let root = crate_entry(
        "root@0.1.0",
        "root",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let u_ok = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "current-item",
        "root::current",
        "function",
        "Current source.",
    );
    let manifest = write_project(
        &project,
        "root@0.1.0",
        vec![("root@0.1.0", root, vec![u_ok.clone()])],
    );
    write_crate_auto(
        &project,
        &manifest,
        "root@0.1.0",
        &[auto_ok(&u_ok, "current zh", "mock")],
    );
    let manual_file = manual_path(&project, "root").unwrap();
    let obsolete = ManualRecord {
        item_id: "gone-item".to_string(),
        path: "root::gone".to_string(),
        kind: "function".to_string(),
        source_hash: source_hash("Gone source."),
        source: "Gone source.".to_string(),
        translation: "gone zh".to_string(),
        note: None,
    };
    write_manual(&manual_file, &[obsolete.clone()]).unwrap();
    let report = map_project(
        &project,
        &ProjectMapOptions {
            out: None,
            strict: true,
        },
    )
    .unwrap();
    assert_eq!(report.entries, 1);
    assert_eq!(report.stale_manual, 0);
    assert_eq!(report.obsolete_manual, 1);
    let map_path = project.join("translations.map.json");
    let map: BTreeMap<String, String> =
        serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
    assert_eq!(
        map,
        BTreeMap::from([("Current source.".to_string(), "current zh".to_string())])
    );

    let stale = ManualRecord {
        item_id: u_ok.item_id.clone(),
        path: u_ok.path.clone(),
        kind: u_ok.kind.clone(),
        source_hash: source_hash("Old manual source."),
        source: "Old manual source.".to_string(),
        translation: "old manual zh".to_string(),
        note: None,
    };
    write_manual(&manual_file, &[obsolete, stale]).unwrap();
    let manual_before = fs::read(&manual_file).unwrap();
    let report = map_project(&project, &ProjectMapOptions::default()).unwrap();
    assert_eq!(report.entries, 1);
    assert_eq!(report.stale_manual, 1);
    assert_eq!(report.skipped_units, 0);
    let map: BTreeMap<String, String> =
        serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
    assert_eq!(
        map,
        BTreeMap::from([("Current source.".to_string(), "current zh".to_string())])
    );
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);

    let custom = temp.path().join("strict-before-stale.json");
    fs::write(&custom, b"KEEP\n").unwrap();
    let error = map_project(
        &project,
        &ProjectMapOptions {
            out: Some(custom.clone()),
            strict: true,
        },
    )
    .unwrap_err();
    assert!(error.contains("stale manual"), "{error}");
    assert!(error.contains("current-item"), "{error}");
    assert_eq!(fs::read(&custom).unwrap(), b"KEEP\n");
}

#[test]
fn map_strict_rejects_pending_units_and_auto_conflicts_deterministically() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let root = crate_entry(
        "root@0.1.0",
        "root",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let u_pending = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "pending",
        "root::pending",
        "function",
        "Still pending.",
    );
    let manifest = write_project(
        &project,
        "root@0.1.0",
        vec![("root@0.1.0", root, vec![u_pending.clone()])],
    );
    let _ = manifest;
    let map_path = project.join("translations.map.json");
    fs::write(&map_path, b"OLD\n").unwrap();
    let error = map_project(
        &project,
        &ProjectMapOptions {
            out: None,
            strict: true,
        },
    )
    .unwrap_err();
    assert!(error.contains("no valid translation"), "{error}");
    assert!(error.contains("pending"), "{error}");
    assert_eq!(fs::read(&map_path).unwrap(), b"OLD\n");

    let report = map_project(&project, &ProjectMapOptions::default()).unwrap();
    assert_eq!(report.entries, 0);
    assert_eq!(report.skipped_units, 1);
    assert_eq!(report.pending_units, 1);
    let map: BTreeMap<String, String> =
        serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
    assert!(map.is_empty());

    // Deterministic priority: root first even when its key sorts after dep
    // keys, then non-root candidates by (crate_key, item_id).
    let temp2 = tempfile::tempdir().unwrap();
    let project2 = temp2.path().join("project");
    let root2 = crate_entry(
        "zzz@0.1.0",
        "zzz",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let dep_a = crate_entry(
        "aaa@0.1.0",
        "aaa",
        "0.1.0",
        CrateRole::Dep,
        true,
        SelectedBy::Auto,
    );
    let dep_b = crate_entry(
        "bbb@0.1.0",
        "bbb",
        "0.1.0",
        CrateRole::Dep,
        true,
        SelectedBy::Auto,
    );
    let root_priority = unit(
        "zzz@0.1.0",
        "zzz",
        "0.1.0",
        "root-priority",
        "zzz::priority",
        "function",
        "Priority.",
    );
    let dep_a_priority = unit(
        "aaa@0.1.0",
        "aaa",
        "0.1.0",
        "dep-priority",
        "aaa::priority",
        "function",
        "Priority.",
    );
    let dep_a_tie = unit(
        "aaa@0.1.0",
        "aaa",
        "0.1.0",
        "dep-tie",
        "aaa::tie",
        "function",
        "Tie.",
    );
    let dep_b_tie = unit(
        "bbb@0.1.0",
        "bbb",
        "0.1.0",
        "dep-b-tie",
        "bbb::tie",
        "function",
        "Tie.",
    );
    let manifest2 = write_project(
        &project2,
        "zzz@0.1.0",
        vec![
            ("zzz@0.1.0", root2, vec![root_priority.clone()]),
            (
                "aaa@0.1.0",
                dep_a,
                vec![dep_a_priority.clone(), dep_a_tie.clone()],
            ),
            ("bbb@0.1.0", dep_b, vec![dep_b_tie.clone()]),
        ],
    );
    write_crate_auto(
        &project2,
        &manifest2,
        "zzz@0.1.0",
        &[auto_ok(&root_priority, "root zh", "mock")],
    );
    write_crate_auto(
        &project2,
        &manifest2,
        "aaa@0.1.0",
        &[
            auto_ok(&dep_a_priority, "aaa priority zh", "mock"),
            auto_ok(&dep_a_tie, "aaa tie zh", "mock"),
        ],
    );
    write_crate_auto(
        &project2,
        &manifest2,
        "bbb@0.1.0",
        &[auto_ok(&dep_b_tie, "bbb tie zh", "mock")],
    );
    let report = map_project(&project2, &ProjectMapOptions::default()).unwrap();
    assert_eq!(report.entries, 2);
    assert_eq!(report.auto_conflicts, 2);
    assert_eq!(report.warnings.len(), 2, "{:?}", report.warnings);
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("Priority.") && warning.contains("zzz@0.1.0")),
        "{:?}",
        report.warnings
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("Tie.") && warning.contains("aaa@0.1.0")),
        "{:?}",
        report.warnings
    );
    let map_path2 = project2.join("translations.map.json");
    let map: BTreeMap<String, String> =
        serde_json::from_slice(&fs::read(&map_path2).unwrap()).unwrap();
    assert_eq!(
        map,
        BTreeMap::from([
            ("Priority.".to_string(), "root zh".to_string()),
            ("Tie.".to_string(), "aaa tie zh".to_string()),
        ])
    );
    let custom = temp2.path().join("strict.json");
    fs::write(&custom, b"KEEP2\n").unwrap();
    let error = map_project(
        &project2,
        &ProjectMapOptions {
            out: Some(custom.clone()),
            strict: true,
        },
    )
    .unwrap_err();
    assert!(
        error.contains("unresolved auto translation conflict"),
        "{error}"
    );
    assert!(error.contains("Priority."), "{error}");
    assert!(error.contains("Tie."), "{error}");
    assert_eq!(fs::read(&custom).unwrap(), b"KEEP2\n");
}

#[test]
fn map_preserves_exact_source_keys_and_shared_manual_across_versions() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let root = crate_entry(
        "root@0.1.0",
        "root",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let s1 = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "s1",
        "root::spaced",
        "function",
        "  Spaced.  ",
    );
    let s2 = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "s2",
        "root::unspaced",
        "function",
        "Spaced.",
    );
    let s3 = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "s3",
        "root::lines",
        "function",
        "Line\nBreak",
    );
    let manifest = write_project(
        &project,
        "root@0.1.0",
        vec![("root@0.1.0", root, vec![s1.clone(), s2.clone(), s3.clone()])],
    );
    write_crate_auto(
        &project,
        &manifest,
        "root@0.1.0",
        &[
            auto_ok(&s1, "spaced zh", "mock"),
            auto_ok(&s2, "unspaced zh", "mock"),
            auto_ok(&s3, "lines zh", "mock"),
        ],
    );
    let report = map_project(&project, &ProjectMapOptions::default()).unwrap();
    assert_eq!(report.entries, 3);
    assert_eq!(report.manual_overrides, 0);
    assert_eq!(report.auto_conflicts, 0);
    let map: BTreeMap<String, String> =
        serde_json::from_slice(&fs::read(&report.out_path).unwrap()).unwrap();
    assert_eq!(
        map,
        BTreeMap::from([
            ("  Spaced.  ".to_string(), "spaced zh".to_string()),
            ("Line\nBreak".to_string(), "lines zh".to_string()),
            ("Spaced.".to_string(), "unspaced zh".to_string()),
        ])
    );

    let temp2 = tempfile::tempdir().unwrap();
    let project2 = temp2.path().join("project");
    let root2 = crate_entry(
        "root@0.1.0",
        "root",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let v1 = crate_entry(
        "dep@0.1.0",
        "dep",
        "0.1.0",
        CrateRole::Dep,
        true,
        SelectedBy::Auto,
    );
    let v2 = crate_entry(
        "dep@0.2.0",
        "dep",
        "0.2.0",
        CrateRole::Dep,
        true,
        SelectedBy::Auto,
    );
    let root_u = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-u",
        "root::u",
        "function",
        "Root docs.",
    );
    let v1_u = unit(
        "dep@0.1.0",
        "dep",
        "0.1.0",
        "shared-item",
        "dep::f",
        "function",
        "V1 source.",
    );
    let v2_u = unit(
        "dep@0.2.0",
        "dep",
        "0.2.0",
        "shared-item",
        "dep::f",
        "function",
        "V2 source.",
    );
    let manifest2 = write_project(
        &project2,
        "root@0.1.0",
        vec![
            ("root@0.1.0", root2, vec![root_u.clone()]),
            ("dep@0.1.0", v1, vec![v1_u.clone()]),
            ("dep@0.2.0", v2, vec![v2_u.clone()]),
        ],
    );
    write_crate_auto(
        &project2,
        &manifest2,
        "root@0.1.0",
        &[auto_ok(&root_u, "root zh", "mock")],
    );
    write_crate_auto(
        &project2,
        &manifest2,
        "dep@0.2.0",
        &[auto_ok(&v2_u, "v2 auto zh", "mock")],
    );
    let dep_manual = manual_path(&project2, "dep").unwrap();
    write_manual(&dep_manual, &[manual(&v1_u, "v1 manual zh")]).unwrap();
    let manual_before = fs::read(&dep_manual).unwrap();

    let report = map_project(&project2, &ProjectMapOptions::default()).unwrap();
    assert_eq!(report.entries, 3);
    assert_eq!(report.manual_units, 1);
    assert_eq!(report.stale_manual, 1);
    assert_eq!(report.skipped_units, 0);
    let map: BTreeMap<String, String> =
        serde_json::from_slice(&fs::read(&report.out_path).unwrap()).unwrap();
    assert_eq!(
        map,
        BTreeMap::from([
            ("Root docs.".to_string(), "root zh".to_string()),
            ("V1 source.".to_string(), "v1 manual zh".to_string()),
            ("V2 source.".to_string(), "v2 auto zh".to_string()),
        ])
    );
    assert_eq!(fs::read(&dep_manual).unwrap(), manual_before);

    let error = map_project(
        &project2,
        &ProjectMapOptions {
            out: None,
            strict: true,
        },
    )
    .unwrap_err();
    assert!(error.contains("stale manual"), "{error}");
    assert!(error.contains("dep@0.2.0"), "{error}");
}

#[test]
fn project_translate_and_map_feed_patched_rustdoc_and_check_html_passes() {
    let Some(rustdoc) = find_patched_rustdoc() else {
        eprintln!("skipping patched rustdoc stage-3 integration test: binary not found");
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let lib = temp.path().join("lib.rs");
    fs::write(
        &lib,
        "//! # Usage\n//!\n//! See [examples](#examples).\n//!\n//! # Examples\n//!\n//! Example text.\n//!\n//! ```rust\n//! // Returns a value\n//! let x = 1;\n//! ```\n",
    )
    .unwrap();
    let json_dir = temp.path().join("json");
    fs::create_dir_all(&json_dir).unwrap();
    let mut command = rustdoc_args(&rustdoc, &[]);
    command
        .args([
            "--crate-name",
            "demo",
            "--edition",
            "2021",
            "--crate-type",
            "lib",
            "--output-format",
            "json",
            "-Z",
            "unstable-options",
        ])
        .arg(&lib)
        .arg("-o")
        .arg(&json_dir)
        .env_remove("RUSTDOCTOR_TRANSLATIONS");
    let output = command.output().expect("rustdoc should start");
    assert_command_success(&output, "rustdoc JSON generation");
    let data = fs::read(json_dir.join("demo.json")).unwrap();
    let krate: rustdoc_types::Crate = serde_json::from_slice(&data).unwrap();
    let units = extract_project_units(&krate, "demo@0.1.0", "demo", "0.1.0");
    assert!(!units.is_empty());

    let project = temp.path().join("project");
    let root = crate_entry(
        "demo@0.1.0",
        "demo",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let manifest = write_project(&project, "demo@0.1.0", vec![("demo@0.1.0", root, units)]);
    let report = translate_project(
        &project,
        &ProjectTranslateOptions::default(),
        "mock",
        &MockTranslator {
            prefix: "译 ".to_string(),
        },
    )
    .unwrap();
    assert_eq!(report.failed, 0);
    assert_eq!(report.crates.len(), 1);
    let auto = read_crate_auto(&project, &manifest, "demo@0.1.0");
    assert_eq!(auto.len(), report.crates[0].units);
    assert!(
        auto.iter()
            .all(|record| record.status == AutoStatus::Ok && !record.translation.trim().is_empty())
    );

    let map_report = map_project(&project, &ProjectMapOptions::default()).unwrap();
    assert_eq!(map_report.skipped_units, 0);
    assert_eq!(map_report.auto_conflicts, 0);
    assert!(map_report.entries > 0);
    let map_path = project.join("translations.map.json");

    let html_dir = temp.path().join("html");
    fs::create_dir_all(&html_dir).unwrap();
    let mut command = rustdoc_args(&rustdoc, &[]);
    command
        .args([
            "--crate-name",
            "demo",
            "--edition",
            "2021",
            "--crate-type",
            "lib",
            "--enable-index-page",
            "-Z",
            "unstable-options",
        ])
        .arg(&lib)
        .arg("-o")
        .arg(&html_dir)
        .env("RUSTDOCTOR_TRANSLATIONS", &map_path);
    let output = command.output().expect("rustdoc should start");
    assert_command_success(&output, "rustdoc translated HTML generation");
    let index = fs::read_to_string(html_dir.join("demo/index.html")).unwrap();
    assert!(
        index.contains("译 Usage"),
        "translation map was not applied"
    );
    assert!(
        index.contains("译 Returns a value"),
        "code comment translation was not applied"
    );
    let html_report = html::check_dir(&html_dir).unwrap();
    assert!(html_report.passed(), "{:#?}", html_report.issues);
}
