use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use doctor_core::hash::source_hash;
use doctor_core::project::{
    AutoRecord, AutoStatus, CrateEntry, CrateRole, DepMode, DepsConfig, MANIFEST_FORMAT_VERSION,
    Manifest, ManualRecord, ProjectUnit, SelectedBy, TargetConfig, auto_path, manual_path,
    read_auto, units_path, write_auto, write_manifest, write_manual, write_project_units,
};

static NEXT_PROJECT: AtomicUsize = AtomicUsize::new(0);

fn temp_project(label: &str) -> PathBuf {
    let nonce = NEXT_PROJECT.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "rustdoctor-cli-stage3-{label}-{}-{nonce}",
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
    source: &str,
) -> ProjectUnit {
    ProjectUnit {
        item_id: item_id.to_string(),
        path: path.to_string(),
        kind: "function".to_string(),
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

fn run_cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_doctor_cli"))
        .args(args)
        .output()
        .unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn project_help_and_cli_argument_errors_are_clear() {
    let project = temp_project("args");
    fs::create_dir_all(&project).unwrap();
    let project_arg = project.to_string_lossy().into_owned();

    let output = run_cli(&["project", "--help"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("project translate"), "{text}");
    assert!(text.contains("project map"), "{text}");
    assert!(text.contains("--backend mock|openai|hy2-mt"), "{text}");
    assert!(
        text.contains("--crate <name[@version]|crate_key>"),
        "{text}"
    );
    assert!(text.contains("--strict"), "{text}");
    assert!(text.contains("project review"), "{text}");
    assert!(text.contains("review"), "{text}");

    let output = run_cli(&["project", "help"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("project translate"));

    let output = run_cli(&["project", "review"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("rustdoctor project review <list|set|clear>"),
        "{text}"
    );
    assert!(text.contains("project review set"), "{text}");
    assert!(text.contains("--accept-auto"), "{text}");

    let output = run_cli(&["project", "review", "list"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("missing --project"),
        "{}",
        stderr(&output)
    );

    let output = run_cli(&["project", "translate", "--project", &project_arg]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("missing --backend"),
        "{}",
        stderr(&output)
    );

    let output = run_cli(&[
        "project",
        "translate",
        "--project",
        &project_arg,
        "--backend",
        "nope",
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("unknown backend: nope"),
        "{}",
        stderr(&output)
    );

    let output = run_cli(&[
        "project",
        "translate",
        "--project",
        &project_arg,
        "--backend",
        "mock",
        "--limit",
        "nope",
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("invalid --limit"),
        "{}",
        stderr(&output)
    );

    let output = run_cli(&["project", "map"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("missing --project"),
        "{}",
        stderr(&output)
    );

    let output = run_cli(&["project", "map", "--project", &project_arg, "--wat"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("unknown option --wat"),
        "{}",
        stderr(&output)
    );

    let _ = fs::remove_dir_all(&project);
}

#[test]
fn project_translate_cli_supports_crate_filters_limit_force_and_manual_protection() {
    let project = temp_project("translate");
    let root_entry = crate_entry(
        "root@0.1.0",
        "root",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let dep_entry = crate_entry(
        "dep@0.1.0",
        "dep",
        "0.1.0",
        CrateRole::Dep,
        true,
        SelectedBy::Auto,
    );
    let root_manual = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-manual",
        "root::manual",
        "Manual source.",
    );
    let root_a = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-a",
        "root::a",
        "Root shared.",
    );
    let root_b = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-b",
        "root::b",
        "Root shared.",
    );
    let root_c = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-c",
        "root::c",
        "Root other.",
    );
    let dep_a = unit(
        "dep@0.1.0",
        "dep",
        "0.1.0",
        "dep-a",
        "dep::a",
        "Dep source.",
    );
    let manifest = write_project(
        &project,
        "root@0.1.0",
        vec![
            (
                "root@0.1.0",
                root_entry,
                vec![root_manual.clone(), root_a, root_b, root_c],
            ),
            ("dep@0.1.0", dep_entry, vec![dep_a]),
        ],
    );
    let manual_file = manual_path(&project, "root").unwrap();
    write_manual(&manual_file, &[manual(&root_manual, "人工译文")]).unwrap();
    let manual_before = fs::read(&manual_file).unwrap();
    let project_arg = project.to_string_lossy().into_owned();

    let output = run_cli(&[
        "project",
        "translate",
        "--project",
        &project_arg,
        "--backend",
        "mock",
        "--crate",
        "root",
        "--prefix",
        "ZH:",
        "--limit",
        "1",
        "--max-chars",
        "100",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("root@0.1.0 (root@0.1.0): 4 units [translated=1, failed=0, reused existing=0, reused source=1, manual skipped=1, limit deferred=1, records=2]"),
        "{text}"
    );
    assert!(!text.contains("dep@0.1.0 (dep@0.1.0)"), "{text}");
    assert!(
        text.contains("translated 1 crate(s): 1 new ok, 0 failed, 1 model call(s), 0 reused existing, 1 reused source, 1 skipped manual, 1 deferred by limit; 2 auto record(s) written"),
        "{text}"
    );
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);
    let root_auto =
        read_auto(&auto_path(&project, &manifest.crates["root@0.1.0"]).unwrap()).unwrap();
    assert_eq!(root_auto.len(), 2);
    assert!(root_auto.iter().all(|record| {
        record.status == AutoStatus::Ok
            && record.translation == "ZH:Root shared.\n"
            && record.backend == "mock"
    }));
    assert!(
        root_auto
            .iter()
            .all(|record| record.item_id != "root-manual")
    );
    let dep_auto_file = auto_path(&project, &manifest.crates["dep@0.1.0"]).unwrap();
    assert!(read_auto(&dep_auto_file).unwrap().is_empty());

    // Repeated --crate selects both crates; --limit 0 defers everything
    // without spending model calls or overwriting existing records.
    let output = run_cli(&[
        "project",
        "translate",
        "--project",
        &project_arg,
        "--backend",
        "mock",
        "--crate",
        "root",
        "--crate",
        "dep",
        "--force",
        "--limit",
        "0",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("root@0.1.0 (root@0.1.0)"), "{text}");
    assert!(text.contains("dep@0.1.0 (dep@0.1.0)"), "{text}");
    assert!(
        text.contains("translated 2 crate(s): 0 new ok, 0 failed, 0 model call(s)"),
        "{text}"
    );
    assert!(
        text.contains("3 skipped manual, 0 deferred by limit")
            || text.contains("1 skipped manual, 4 deferred by limit"),
        "{text}"
    );
    assert_eq!(
        read_auto(&auto_path(&project, &manifest.crates["root@0.1.0"]).unwrap())
            .unwrap()
            .len(),
        2
    );
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);

    let output = run_cli(&[
        "project",
        "translate",
        "--project",
        &project_arg,
        "--backend",
        "mock",
        "--crate",
        "root",
        "--force",
        "--prefix",
        "F:",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("translated 1 crate(s): 2 new ok, 0 failed, 2 model call(s), 0 reused existing, 1 reused source, 1 skipped manual, 0 deferred by limit; 3 auto record(s) written"),
        "{text}"
    );
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);
    let root_auto =
        read_auto(&auto_path(&project, &manifest.crates["root@0.1.0"]).unwrap()).unwrap();
    assert_eq!(root_auto.len(), 3);
    let translations: BTreeMap<&str, &str> = root_auto
        .iter()
        .map(|record| (record.item_id.as_str(), record.translation.as_str()))
        .collect();
    assert_eq!(translations["root-a"], "F:Root shared.\n");
    assert_eq!(translations["root-b"], "F:Root shared.\n");
    assert_eq!(translations["root-c"], "F:Root other.\n");
    assert!(!translations.contains_key("root-manual"));
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);

    let _ = fs::remove_dir_all(&project);
}

#[test]
fn project_map_cli_reports_conflicts_strict_exit_code_and_preserves_old_map() {
    let project = temp_project("map");
    let root_entry = crate_entry(
        "root@0.1.0",
        "root",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let dep_entry = crate_entry(
        "dep@0.1.0",
        "dep",
        "0.1.0",
        CrateRole::Dep,
        true,
        SelectedBy::Auto,
    );
    let root_conflict = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-conflict",
        "root::conflict",
        "Shared conflict.",
    );
    let root_manual = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-manual",
        "root::manual",
        "Manual source.",
    );
    let dep_conflict = unit(
        "dep@0.1.0",
        "dep",
        "0.1.0",
        "dep-conflict",
        "dep::conflict",
        "Shared conflict.",
    );
    let dep_manual = unit(
        "dep@0.1.0",
        "dep",
        "0.1.0",
        "dep-manual",
        "dep::manual",
        "Manual source.",
    );
    let manifest = write_project(
        &project,
        "root@0.1.0",
        vec![
            (
                "root@0.1.0",
                root_entry,
                vec![root_conflict.clone(), root_manual.clone()],
            ),
            (
                "dep@0.1.0",
                dep_entry,
                vec![dep_conflict.clone(), dep_manual.clone()],
            ),
        ],
    );
    write_crate_auto(
        &project,
        &manifest,
        "root@0.1.0",
        &[
            auto_ok(&root_conflict, "root zh", "mock"),
            auto_ok(&root_manual, "root auto zh", "mock"),
        ],
    );
    write_crate_auto(
        &project,
        &manifest,
        "dep@0.1.0",
        &[
            auto_ok(&dep_conflict, "dep zh", "mock"),
            auto_ok(&dep_manual, "dep auto zh", "mock"),
        ],
    );
    let manual_file = manual_path(&project, "root").unwrap();
    let stale = ManualRecord {
        item_id: root_manual.item_id.clone(),
        path: root_manual.path.clone(),
        kind: root_manual.kind.clone(),
        source_hash: source_hash("Old manual source."),
        source: "Old manual source.".to_string(),
        translation: "old manual zh".to_string(),
        note: None,
    };
    write_manual(&manual_file, &[manual(&root_manual, "manual zh"), stale]).unwrap();
    let manual_before = fs::read(&manual_file).unwrap();
    let project_arg = project.to_string_lossy().into_owned();

    let custom_map = project.join("custom-map.json");
    let custom_arg = custom_map.to_string_lossy().into_owned();
    let output = run_cli(&[
        "project",
        "map",
        "--project",
        &project_arg,
        "--out",
        &custom_arg,
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("project map: 2 entries, 2 participating crate(s), 4 active unit(s), manual coverage=1 unit(s)/1 entry(ies), conflicts: 1 manual override(s)/1 auto resolved, skipped=0 unit(s), empty-source ignored=0, stale manual=1, obsolete manual=0"),
        "{text}"
    );
    assert!(text.contains(&custom_map.display().to_string()), "{text}");
    let errors_text = stderr(&output);
    assert!(
        errors_text.contains(
            "manual translation overrides differing auto translation for source \"Manual source.\""
        ),
        "{errors_text}"
    );
    assert!(
        errors_text.contains("auto translation conflict for source \"Shared conflict.\"")
            && errors_text.contains("winner crate root@0.1.0"),
        "{errors_text}"
    );
    let map: BTreeMap<String, String> =
        serde_json::from_slice(&fs::read(&custom_map).unwrap()).unwrap();
    assert_eq!(
        map,
        BTreeMap::from([
            ("Manual source.".to_string(), "manual zh".to_string()),
            ("Shared conflict.".to_string(), "root zh".to_string()),
        ])
    );
    assert!(!project.join("translations.map.json").exists());
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);

    let strict_map = project.join("strict-map.json");
    fs::write(&strict_map, b"OLD STRICT MAP\n").unwrap();
    let strict_arg = strict_map.to_string_lossy().into_owned();
    let output = run_cli(&[
        "project",
        "map",
        "--project",
        &project_arg,
        "--out",
        &strict_arg,
        "--strict",
    ]);
    assert!(!output.status.success());
    assert_eq!(output.status.code(), Some(1));
    let errors_text = stderr(&output);
    assert!(
        errors_text.contains(
            "--strict: unresolved auto translation conflict for source \"Shared conflict.\""
        ),
        "{errors_text}"
    );
    assert!(
        errors_text.contains("winner crate root@0.1.0"),
        "{errors_text}"
    );
    assert!(
        errors_text.contains("--strict: 1 stale manual record(s)"),
        "{errors_text}"
    );
    assert!(
        errors_text.contains("crate root@0.1.0: item root-manual"),
        "{errors_text}"
    );
    assert_eq!(fs::read(&strict_map).unwrap(), b"OLD STRICT MAP\n");
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);

    let _ = fs::remove_dir_all(&project);
}

#[test]
fn project_translate_cli_hy2_mt_uses_endpoint_and_backend_switch_keeps_manual() {
    let project = temp_project("hy2mt");
    let root_entry = crate_entry(
        "root@0.1.0",
        "root",
        "0.1.0",
        CrateRole::Root,
        true,
        SelectedBy::Root,
    );
    let root_manual = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-manual",
        "root::manual",
        "Manual source.",
    );
    let root_pending = unit(
        "root@0.1.0",
        "root",
        "0.1.0",
        "root-pending",
        "root::pending",
        "Returns a value.",
    );
    let manifest = write_project(
        &project,
        "root@0.1.0",
        vec![(
            "root@0.1.0",
            root_entry,
            vec![root_manual.clone(), root_pending],
        )],
    );
    let manual_file = manual_path(&project, "root").unwrap();
    write_manual(&manual_file, &[manual(&root_manual, "人工译文")]).unwrap();
    let manual_before = fs::read(&manual_file).unwrap();
    let project_arg = project.to_string_lossy().into_owned();

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || -> String {
        let start = Instant::now();
        let (mut stream, _) = loop {
            match listener.accept() {
                Ok(pair) => break pair,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        start.elapsed() < Duration::from_secs(15),
                        "timed out waiting for hy2-mt request"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("accept failed: {error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut request = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let read = match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        || error.kind() == std::io::ErrorKind::TimedOut =>
                {
                    break;
                }
                Err(error) => panic!("read failed: {error}"),
            };
            request.extend_from_slice(&buffer[..read]);
            if let Some(head_end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&request[..head_end]).to_string();
                let content_length = head
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        if name.eq_ignore_ascii_case("content-length") {
                            value.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                if request.len() >= head_end + 4 + content_length {
                    break;
                }
            }
        }
        let body = r#"{"choices":[{"message":{"content":"HY Returns a value."}}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(response.as_bytes()).unwrap();
        stream.flush().unwrap();
        String::from_utf8_lossy(&request).to_string()
    });

    let endpoint = format!("http://{addr}/v1/chat/completions");
    let output = run_cli(&[
        "project",
        "translate",
        "--project",
        &project_arg,
        "--backend",
        "hy2-mt",
        "--endpoint",
        &endpoint,
        "--api-key",
        "test-secret",
        "--force",
        "--limit",
        "1",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("translated 1 crate(s): 1 new ok, 0 failed, 1 model call(s)"),
        "{text}"
    );
    assert!(text.contains("1 skipped manual"), "{text}");
    let request = server.join().unwrap();
    let request_lower = request.to_ascii_lowercase();
    assert!(
        request_lower.contains("authorization: bearer test-secret"),
        "{request}"
    );
    assert!(request.contains("\"model\": \"Hy-MT2\""), "{request}");
    assert!(request.contains("[Source Text]"), "{request}");
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);

    let auto_file = auto_path(&project, &manifest.crates["root@0.1.0"]).unwrap();
    let auto = read_auto(&auto_file).unwrap();
    assert_eq!(auto.len(), 1);
    assert_eq!(auto[0].item_id, "root-pending");
    assert_eq!(auto[0].status, AutoStatus::Ok);
    assert_eq!(auto[0].backend, "hy2-mt");
    assert_eq!(auto[0].translation, "HY Returns a value.");
    assert!(auto[0].error.is_none());

    let output = run_cli(&[
        "project",
        "translate",
        "--project",
        &project_arg,
        "--backend",
        "mock",
        "--force",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("translated 1 crate(s): 1 new ok, 0 failed, 1 model call(s)"),
        "{text}"
    );
    assert!(text.contains("1 skipped manual"), "{text}");
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);
    let auto = read_auto(&auto_file).unwrap();
    assert_eq!(auto.len(), 1);
    assert_eq!(auto[0].item_id, "root-pending");
    assert_eq!(auto[0].backend, "mock");
    assert_eq!(auto[0].translation, "【译】Returns a value.\n");

    let _ = fs::remove_dir_all(&project);
}
