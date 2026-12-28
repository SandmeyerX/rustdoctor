use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

struct Cli {
    archive: PathBuf,
    cache: PathBuf,
}

impl Cli {
    fn new(archive: PathBuf, cache: PathBuf) -> Self {
        Self { archive, cache }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_doctor_cli"))
            .args(args)
            .env("RUSTDOCTOR_OFFLINE", "1")
            .env("RUSTDOCTOR_CRATE_CACHE", &self.cache)
            .output()
            .unwrap()
    }

    fn run_archive(&self, args: &[&str]) -> Output {
        let archive = self.archive.to_string_lossy().into_owned();
        let mut full = vec!["archive", "--archive", archive.as_str()];
        full.extend_from_slice(args);
        self.run(&full)
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

fn assert_success(output: &Output, what: &str) -> String {
    assert!(
        output.status.success(),
        "{what} failed: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        stdout(output),
        stderr(output)
    );
    stdout(output)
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

fn collect_units(archive: &Path, root: &str) -> Vec<serde_json::Value> {
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(archive.join("projects").join(root).join("manifest.json")).unwrap(),
    )
    .unwrap();
    let mut units = Vec::new();
    for entry in manifest["crates"].as_object().unwrap().values() {
        if entry["active"].as_bool() != Some(true) {
            continue;
        }
        let dir = archive.join(entry["dir"].as_str().unwrap());
        let path = dir.join("units.jsonl");
        if !path.is_file() {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            units.push(serde_json::from_str::<serde_json::Value>(line).unwrap());
        }
    }
    units
}

fn collect_relative_files(root: &Path) -> Vec<String> {
    fn visit(root: &Path, dir: &Path, out: &mut Vec<String>) {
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
                out.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    let mut out = Vec::new();
    visit(root, root, &mut out);
    out
}

#[test]
fn archive_cli_add_update_translate_review_map_status_and_sync() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("archive");
    let cache = temp.path().join("cache");
    fs::create_dir_all(&archive).unwrap();
    setup_cache(&cache);
    let cli = Cli::new(archive.clone(), cache.clone());

    // Empty archive repository: `archive add` creates catalog, project,
    // shared store entries, translation units, and the lockfile.
    let text = assert_success(&cli.run_archive(&["add", "rddemo"]), "archive add rddemo");
    assert!(text.contains("feature_source=docs.rs"), "{text}");
    assert!(text.contains("features=[extra]"), "{text}");
    assert!(
        text.contains("resolved_features=[basic,default,extra]"),
        "{text}"
    );
    assert!(text.contains("rustdoc_args=[--cfg,docsrs]"), "{text}");
    assert!(text.contains("lock_updated=true"), "{text}");
    assert!(archive.join("catalog.toml").is_file());
    assert!(archive.join("projects/rddemo/manifest.json").is_file());
    let lock_text = fs::read_to_string(archive.join("projects/rddemo/Cargo.lock")).unwrap();
    assert!(lock_text.contains("name = \"rddemo\""), "{lock_text}");
    assert!(lock_text.contains("name = \"rd-leaf\""), "{lock_text}");
    assert!(archive.join("crates/rddemo/0.2.0").is_dir());
    assert!(archive.join("crates/rd_leaf/1.0.0").is_dir());
    assert!(archive.join("crates/rdcommon/1.0.0").is_dir());
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(archive.join("projects/rddemo/manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["store_root"], "../../");
    for entry in manifest["crates"].as_object().unwrap().values() {
        let dir = entry["dir"].as_str().unwrap();
        assert!(dir.starts_with("crates/"), "{dir}");
        assert!(!dir.starts_with("../../"), "{dir}");
    }

    let text = assert_success(
        &cli.run_archive(&[
            "add",
            "rdplain",
            "--features",
            "minimal",
            "--no-default-features",
            "--deps",
            "list",
            "--dep",
            "rd-leaf",
            "--dep",
            "rdcommon",
            "--no-publish",
        ]),
        "archive add rdplain",
    );
    assert!(text.contains("feature_source=catalog"), "{text}");
    assert!(text.contains("features=[minimal]"), "{text}");
    assert!(text.contains("no_default_features=true"), "{text}");
    assert!(text.contains("resolved_features=[minimal]"), "{text}");
    let catalog_text = fs::read_to_string(archive.join("catalog.toml")).unwrap();
    assert!(catalog_text.contains("publish = false"), "{catalog_text}");
    assert!(catalog_text.contains("deps = \"list\""), "{catalog_text}");
    assert!(
        manifest["crates"].as_object().unwrap().len() >= 3,
        "auto discovered roots should keep shared store entries"
    );

    // Per-crate shared store: both roots reference rdcommon at the same dir,
    // while rd-leaf has distinct feature-variant directories.
    let demo_manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(archive.join("projects/rddemo/manifest.json")).unwrap())
            .unwrap();
    let plain_manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(archive.join("projects/rdplain/manifest.json")).unwrap())
            .unwrap();
    let dir_for = |manifest: &serde_json::Value, crate_name: &str| -> String {
        manifest["crates"]
            .as_object()
            .unwrap()
            .values()
            .find(|entry| entry["crate_name"] == crate_name && entry["active"] == true)
            .unwrap()["dir"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(
        dir_for(&demo_manifest, "rdcommon"),
        dir_for(&plain_manifest, "rdcommon")
    );
    assert_ne!(
        dir_for(&demo_manifest, "rd_leaf"),
        dir_for(&plain_manifest, "rd_leaf")
    );

    // Status JSON reports both initialized roots and crate unit counts.
    let status_text = assert_success(
        &cli.run_archive(&["status", "--json"]),
        "archive status --json",
    );
    let status: serde_json::Value = serde_json::from_str(&status_text).unwrap();
    assert_eq!(status["roots"].as_array().unwrap().len(), 2);
    for root in status["roots"].as_array().unwrap() {
        assert_eq!(root["initialized"], true, "{root}");
        assert!(
            root["status"]["crates"].as_array().unwrap().len() >= 3,
            "{root}"
        );
        for krate in root["status"]["crates"].as_array().unwrap() {
            assert!(krate["units"].as_u64().unwrap() > 0, "{krate}");
            assert_eq!(krate["active"], true, "{krate}");
        }
    }
    let status_plain = assert_success(&cli.run_archive(&["status"]), "archive status");
    assert!(status_plain.contains("archive "), "{status_plain}");
    assert!(status_plain.contains("root rddemo:"), "{status_plain}");
    assert!(status_plain.contains("root rdplain:"), "{status_plain}");

    // Translate all roots with the mock backend; shared store entries are
    // translated only once across roots, and rerunning makes no model calls.
    let text = assert_success(
        &cli.run_archive(&["translate", "--backend", "mock", "--prefix", "CLI:"]),
        "archive translate",
    );
    assert!(!text.contains("0 model call(s)"), "{text}");
    assert!(text.contains("0 failed"), "{text}");
    let first_summary_line = text
        .lines()
        .find(|line| line.contains("translated "))
        .expect("translate summary line");
    assert!(
        first_summary_line.contains("auto record(s) written"),
        "{text}"
    );
    let mut auto_before = BTreeMap::new();
    for file in collect_relative_files(&archive.join("crates")) {
        if file.ends_with("auto.jsonl") {
            auto_before.insert(
                file.clone(),
                fs::read(archive.join("crates").join(file)).unwrap(),
            );
        }
    }
    let repeat = assert_success(
        &cli.run_archive(&["translate", "--backend", "mock", "--prefix", "CLI:"]),
        "archive translate repeat",
    );
    assert!(repeat.contains("0 model call(s)"), "{repeat}");
    assert!(repeat.contains("0 auto record(s) written"), "{repeat}");
    for (file, before) in &auto_before {
        assert_eq!(
            &fs::read(archive.join("crates").join(file)).unwrap(),
            before,
            "{file}"
        );
    }

    // Manual review override in the shared manual store; translate protects it
    // and map emits manual text while keeping auto translations for others.
    let units = collect_units(&archive, "rddemo");
    let stable = units
        .iter()
        .find(|unit| {
            unit["crate_name"] == "rddemo"
                && unit["source"]
                    .as_str()
                    .is_some_and(|source| source.contains("Stable demo docs."))
        })
        .expect("stable unit should exist");
    let stable_path = stable["path"].as_str().unwrap();
    let stable_kind = stable["kind"].as_str().unwrap();
    let stable_source = stable["source"].as_str().unwrap();
    let text = assert_success(
        &cli.run_archive(&[
            "review",
            "set",
            "--root",
            "rddemo",
            "--crate",
            "rddemo",
            "--item",
            stable_path,
            "--kind",
            stable_kind,
            "--translation",
            "人工 stable 文档",
            "--note",
            "reviewed by cli test",
        ]),
        "archive review set",
    );
    assert!(text.contains("added manual translation"), "{text}");
    let manual_file = archive.join("manual").join("rddemo.jsonl");
    assert!(manual_file.is_file());
    let manual_before = fs::read(&manual_file).unwrap();
    let review_text = assert_success(
        &cli.run_archive(&[
            "review", "list", "--root", "rddemo", "--crate", "rddemo", "--state", "active",
            "--json",
        ]),
        "archive review list --json",
    );
    let review: serde_json::Value = serde_json::from_str(&review_text).unwrap();
    assert_eq!(review["counts"]["active"].as_u64(), Some(1), "{review}");
    assert_eq!(review["entries"][0]["translation"], "人工 stable 文档");
    assert_eq!(review["entries"][0]["note"], "reviewed by cli test");
    assert_eq!(review["entries"][0]["path"], stable_path);

    let map_path = temp.path().join("rddemo.map.json");
    let map_arg = map_path.to_string_lossy().into_owned();
    let text = assert_success(
        &cli.run_archive(&["map", "--root", "rddemo", "--out", &map_arg, "--strict"]),
        "archive map --strict",
    );
    assert!(text.contains("archive map (root=rddemo)"), "{text}");
    let map: BTreeMap<String, String> =
        serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
    assert_eq!(
        map.get(stable_source).map(String::as_str),
        Some("人工 stable 文档")
    );
    assert!(
        map.values().any(|value| value.starts_with("CLI:")),
        "{map:?}"
    );

    let text = assert_success(
        &cli.run_archive(&["translate", "--backend", "mock", "--prefix", "OTHER:"]),
        "archive translate with manual",
    );
    assert!(text.contains("skipped manual"), "{text}");
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);

    // Update: dry-run is a no-op; real update bumps versions and keeps history;
    // translation only calls the model for changed/new documentation entries.
    write_new_versions(&cache);
    let manifest_before = fs::read(archive.join("projects/rddemo/manifest.json")).unwrap();
    let lock_before = fs::read(archive.join("projects/rddemo/Cargo.lock")).unwrap();
    let text = assert_success(
        &cli.run_archive(&["update", "--dry-run"]),
        "archive update --dry-run",
    );
    assert!(text.contains("would update"), "{text}");
    assert_eq!(
        fs::read(archive.join("projects/rddemo/manifest.json")).unwrap(),
        manifest_before
    );
    assert_eq!(
        fs::read(archive.join("projects/rddemo/Cargo.lock")).unwrap(),
        lock_before
    );
    assert!(!archive.join("crates/rddemo/0.3.0").exists());

    let text = assert_success(&cli.run_archive(&["update"]), "archive update");
    assert!(text.contains("updated"), "{text}");
    assert!(text.contains("archive update: 2 root(s) checked"), "{text}");
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(archive.join("projects/rddemo/manifest.json")).unwrap())
            .unwrap();
    let root_entry = manifest["crates"][manifest["root_crate_key"].as_str().unwrap()].clone();
    assert_eq!(root_entry["version"], "0.3.0");
    assert_eq!(root_entry["active"], true);
    assert!(
        manifest["crates"]
            .as_object()
            .unwrap()
            .values()
            .any(|entry| {
                entry["crate_name"] == "rddemo"
                    && entry["version"] == "0.2.0"
                    && entry["active"] == false
            })
    );
    let lock_text = fs::read_to_string(archive.join("projects/rddemo/Cargo.lock")).unwrap();
    assert!(
        lock_text.contains("name = \"rddemo\"\nversion = \"0.3.0\""),
        "{lock_text}"
    );
    assert!(
        lock_text.contains("name = \"rd-leaf\"\nversion = \"1.1.0\""),
        "{lock_text}"
    );

    let text = assert_success(
        &cli.run_archive(&["translate", "--backend", "mock", "--prefix", "NEW:"]),
        "archive translate after update",
    );
    assert!(!text.contains("0 model call(s)"), "{text}");
    assert!(text.contains("reused existing="), "{text}");
    assert!(text.contains("0 failed"), "{text}");
    let repeat = assert_success(
        &cli.run_archive(&["translate", "--backend", "mock", "--prefix", "NEW:"]),
        "archive translate after update repeat",
    );
    assert!(repeat.contains("0 model call(s)"), "{repeat}");
    assert_eq!(fs::read(&manual_file).unwrap(), manual_before);

    // Status --all-crates includes historical inactive versions.
    let all_text = assert_success(
        &cli.run_archive(&["status", "--json", "--all-crates"]),
        "archive status --json --all-crates",
    );
    let all_status: serde_json::Value = serde_json::from_str(&all_text).unwrap();
    let demo_status = all_status["roots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|root| root["root"] == "rddemo")
        .unwrap();
    assert!(
        demo_status["status"]["crates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|krate| krate["crate_key"] == "rddemo@0.2.0" && krate["active"] == false),
        "{demo_status}"
    );

    // Sync force regenerates units without changing archive layout.
    let text = assert_success(
        &cli.run_archive(&["sync", "--crate", "rddemo", "--force"]),
        "archive sync --force",
    );
    assert!(
        text.contains("archive sync: 1 root(s) synchronized"),
        "{text}"
    );
    assert!(text.contains("lock_updated=true"), "{text}");

    // Review clear removes only the targeted manual entry.
    let text = assert_success(
        &cli.run_archive(&[
            "review",
            "clear",
            "--root",
            "rddemo",
            "--crate",
            "rddemo",
            "--item",
            stable_path,
            "--kind",
            stable_kind,
        ]),
        "archive review clear",
    );
    assert!(text.contains("removed manual translation"), "{text}");
    let text = assert_success(
        &cli.run_archive(&[
            "review", "list", "--root", "rddemo", "--state", "active", "--json",
        ]),
        "archive review list after clear",
    );
    let review: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(review["counts"]["active"].as_u64(), Some(0), "{review}");
}

#[test]
fn archive_cli_site_build_and_check_html_with_patched_rustdoc() {
    let Some(rustdoc) = find_patched_rustdoc() else {
        eprintln!("skipping archive site CLI test: patched rustdoc binary not found");
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("archive");
    let cache = temp.path().join("cache");
    fs::create_dir_all(&archive).unwrap();
    setup_cache(&cache);
    let cli = Cli::new(archive.clone(), cache.clone());

    assert_success(&cli.run_archive(&["add", "rddemo"]), "add rddemo");
    assert_success(
        &cli.run_archive(&[
            "add",
            "rdplain",
            "--features",
            "minimal",
            "--deps",
            "list",
            "--dep",
            "rd-leaf",
            "--dep",
            "rdcommon",
            "--no-publish",
        ]),
        "add rdplain",
    );
    assert_success(
        &cli.run_archive(&["translate", "--backend", "mock", "--prefix", "CLI:"]),
        "translate all",
    );
    write_new_versions(&cache);
    assert_success(&cli.run_archive(&["update"]), "update to newer versions");
    assert_success(
        &cli.run_archive(&["translate", "--backend", "mock", "--prefix", "CLI:"]),
        "translate updated",
    );

    // Default site only publishes publish=true roots; optional base path
    // matches a GitHub Pages project site.
    let site = temp.path().join("site");
    let site_arg = site.to_string_lossy().into_owned();
    let rustdoc_arg = rustdoc.to_string_lossy().into_owned();
    let text = assert_success(
        &cli.run_archive(&[
            "site",
            "build",
            "--out",
            &site_arg,
            "--base-path",
            "/repo/",
            "--rustdoc",
            &rustdoc_arg,
        ]),
        "archive site build",
    );
    assert!(text.contains("archive site: 1 root(s)"), "{text}");
    assert!(text.contains("0 issue(s)"), "{text}");
    assert!(site.join(".nojekyll").is_file());
    assert!(site.join("crates.json").is_file());
    assert!(site.join("index.html").is_file());
    assert!(site.join("docs/rddemo/0.3.0/rddemo/index.html").is_file());
    assert!(site.join("docs/rddemo/index.html").is_file());
    assert!(site.join("docs/rddemo/latest/index.html").is_file());
    assert!(!site.join("docs/rdplain").exists());
    let landing = fs::read_to_string(site.join("index.html")).unwrap();
    assert!(landing.contains("rddemo"), "{landing}");
    let doc_html = fs::read_to_string(site.join("docs/rddemo/0.3.0/rddemo/index.html")).unwrap();
    assert!(
        doc_html.contains("CLI:Demo crate documentation."),
        "{doc_html}"
    );
    let redirect = fs::read_to_string(site.join("docs/rddemo/index.html")).unwrap();
    assert!(redirect.contains("0.3.0/index.html"), "{redirect}");

    let check = cli.run(&["check-html", "--html", &site_arg, "--base-path", "/repo/"]);
    let text = assert_success(&check, "check-html --base-path");
    assert!(text.contains("0 issue(s)"), "{text}");
    assert!(check.status.success());

    // --versions all republishes history in active manifests plus inactive
    // historical crate versions, and caches generated crate HTML.
    let all_site = temp.path().join("site-all");
    let all_arg = all_site.to_string_lossy().into_owned();
    let text = assert_success(
        &cli.run_archive(&[
            "site",
            "build",
            "--out",
            &all_arg,
            "--versions",
            "all",
            "--base-path",
            "/repo/",
            "--rustdoc",
            &rustdoc_arg,
        ]),
        "archive site build --versions all",
    );
    assert!(text.contains("archive site:"), "{text}");
    assert!(
        all_site
            .join("docs/rddemo/0.3.0/rddemo/index.html")
            .is_file()
    );
    assert!(
        all_site
            .join("docs/rddemo/0.2.0/rddemo/index.html")
            .is_file()
    );
    assert!(
        all_site
            .join("docs/rd_leaf/1.1.0/rd_leaf/index.html")
            .is_file()
    );
    assert!(
        all_site
            .join("docs/rd_leaf/1.0.0/rd_leaf/index.html")
            .is_file()
    );
    let cached = assert_success(
        &cli.run_archive(&[
            "site",
            "build",
            "--out",
            &all_arg,
            "--versions",
            "all",
            "--base-path",
            "/repo/",
            "--rustdoc",
            &rustdoc_arg,
        ]),
        "archive site build cache hit",
    );
    assert!(cached.contains("0 generated"), "{cached}");
    assert!(!cached.contains("0 cached"), "{cached}");

    // Explicit --root can preview a publish=false root without affecting the
    // published site.
    let preview_site = temp.path().join("site-preview");
    let preview_arg = preview_site.to_string_lossy().into_owned();
    let text = assert_success(
        &cli.run_archive(&[
            "site",
            "build",
            "--out",
            &preview_arg,
            "--root",
            "rdplain",
            "--base-path",
            "/repo/",
            "--rustdoc",
            &rustdoc_arg,
        ]),
        "archive site build preview root",
    );
    assert!(text.contains("rdplain"), "{text}");
    assert!(
        preview_site
            .join("docs/rdplain/0.1.0/rdplain/index.html")
            .is_file()
    );
    assert!(!preview_site.join("docs/rddemo").exists());
    let plain_html =
        fs::read_to_string(preview_site.join("docs/rd_leaf/1.0.0/rd_leaf/index.html")).unwrap();
    assert!(!plain_html.contains("verbose_fn"), "{plain_html}");

    // Failed site builds return nonzero and keep the previous site untouched.
    let before = collect_relative_files(&preview_site);
    let output = cli.run_archive(&[
        "site",
        "build",
        "--out",
        &preview_arg,
        "--versions",
        "9.9.9",
        "--rustdoc",
        &rustdoc_arg,
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("no crate versions matched"),
        "{}",
        stderr(&output)
    );
    assert_eq!(collect_relative_files(&preview_site), before);

    // The built site is relocatable across GitHub Pages base paths.
    let relocated = assert_success(
        &cli.run_archive(&[
            "site",
            "build",
            "--out",
            &preview_arg,
            "--root",
            "rdplain",
            "--base-path",
            "/other/",
            "--rustdoc",
            &rustdoc_arg,
        ]),
        "archive site build relocated base path",
    );
    assert!(relocated.contains("0 issue(s)"), "{relocated}");
    let check = cli.run(&[
        "check-html",
        "--html",
        &preview_arg,
        "--base-path",
        "/other/",
    ]);
    let text = assert_success(&check, "check-html relocated base path");
    assert!(text.contains("0 issue(s)"), "{text}");
}
