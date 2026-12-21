use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use doctor_core::{extract, html, translate};
use tempfile::tempdir;

fn rustdoc_args(rustdoc: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(rustdoc);
    command.args(args).env("RUSTC_BOOTSTRAP", "1");
    if let Some(stage2) = rustdoc.parent().and_then(Path::parent)
        && stage2.join("lib").join("rustlib").is_dir()
    {
        command.arg("--sysroot").arg(stage2);
    }
    command
}

fn run(command: &mut Command) -> Output {
    command
        .stdin(Stdio::null())
        .output()
        .expect("rustdoc should start")
}

fn assert_success(output: &Output, what: &str) {
    assert!(
        output.status.success(),
        "{what} failed: {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn small_crate_rustdoc_html_passes_checks() {
    let dir = tempdir().unwrap();
    let lib = dir.path().join("lib.rs");
    fs::write(
        &lib,
        "//! # Usage\n//!\n//! See [examples](#examples) and [detail](detail/index.html#details).\n//!\n//! # Examples\n//!\n//! ```rust\n//! // Returns a value\n//! let x = 1;\n//! ```\n\npub mod detail {\n    //! ## Details\n    //!\n    //! Details text.\n}\n",
    )
    .unwrap();
    let out = dir.path().join("doc");
    fs::create_dir_all(&out).unwrap();

    let rustdoc = std::env::var_os("RUSTDOC")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("rustdoc"));
    let mut command = rustdoc_args(&rustdoc, &[]);
    command.args([
        "--crate-name",
        "demo",
        "--edition",
        "2021",
        "--crate-type",
        "lib",
        "--enable-index-page",
        "-Z",
        "unstable-options",
    ]);
    command.arg(&lib).arg("-o").arg(&out);
    let output = run(&mut command);
    assert_success(&output, "rustdoc HTML generation");

    let report = html::check_dir(&out).unwrap();
    assert!(report.files >= 3, "{report:?}");
    assert!(report.links >= 5, "{report:?}");
    assert!(report.passed(), "{:#?}", report.issues);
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
fn patched_rustdoc_preserves_original_heading_anchors() {
    let Some(rustdoc) = find_patched_rustdoc() else {
        eprintln!("skipping patched rustdoc integration test: binary not found");
        return;
    };
    let dir = tempdir().unwrap();
    let lib = dir.path().join("lib.rs");
    fs::write(
        &lib,
        "//! # Supported Rust versions\n//!\n//! See [rustc 1.65+](#supported-rust-versions).\n//!\n//! # Example\n//!\n//! Example text.\n//!\n//! ```rust\n//! // Returns a value\n//! let x = 1;\n//! ```\n",
    )
    .unwrap();

    let json_dir = dir.path().join("json");
    fs::create_dir_all(&json_dir).unwrap();
    let mut command = rustdoc_args(&rustdoc, &[]);
    command.args([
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
    ]);
    command.arg(&lib).arg("-o").arg(&json_dir);
    let output = run(&mut command);
    assert_success(&output, "rustdoc JSON generation");
    let data = fs::read(json_dir.join("demo.json")).unwrap();
    let krate: rustdoc_types::Crate = serde_json::from_slice(&data).unwrap();
    let units = extract::extract(&krate);
    let unit = units
        .iter()
        .find(|unit| unit.source.contains("Supported Rust versions"))
        .expect("crate docs unit");
    let translator = translate::MockTranslator {
        prefix: "译 ".to_string(),
    };
    let translation = translate::translate_unit(&translator, unit, 6000).unwrap();
    assert!(
        translation.contains("{#supported-rust-versions}"),
        "{translation}"
    );
    let map: HashMap<&str, &str> =
        std::iter::once((unit.source.as_str(), translation.as_str())).collect();
    let map_path = dir.path().join("map.json");
    fs::write(&map_path, serde_json::to_vec(&map).unwrap()).unwrap();

    let html_dir = dir.path().join("html");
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
    let output = run(&mut command);
    assert_success(&output, "rustdoc translated HTML generation");

    let index = fs::read_to_string(html_dir.join("demo/index.html")).unwrap();
    assert!(
        index.contains("译 Supported Rust versions"),
        "heading was not translated"
    );
    assert!(
        index.contains("id=\"supported-rust-versions\""),
        "original heading anchor was not preserved"
    );
    assert!(
        translation.contains("// 译 Returns a value"),
        "{translation}"
    );
    assert!(
        index.contains("译 Returns a value"),
        "code block comment was not translated"
    );
    assert!(
        translation.contains("let x = 1;"),
        "code block body changed"
    );
    assert!(
        index.contains("x = <span class=\"number\">1</span>;"),
        "rendered code block body changed"
    );
    let report = html::check_dir(&html_dir).unwrap();
    assert!(report.passed(), "{:#?}", report.issues);

    let stripped = translation.replace("{#supported-rust-versions}", "");
    assert_ne!(stripped, translation);
    let broken_map: HashMap<&str, &str> =
        std::iter::once((unit.source.as_str(), stripped.as_str())).collect();
    let broken_map_path = dir.path().join("broken-map.json");
    fs::write(&broken_map_path, serde_json::to_vec(&broken_map).unwrap()).unwrap();
    let broken_html_dir = dir.path().join("broken-html");
    fs::create_dir_all(&broken_html_dir).unwrap();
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
        .arg(&broken_html_dir)
        .env("RUSTDOCTOR_TRANSLATIONS", &broken_map_path);
    let output = run(&mut command);
    assert_success(&output, "rustdoc broken translated HTML generation");
    let broken_report = html::check_dir(&broken_html_dir).unwrap();
    assert!(
        broken_report.issues.iter().any(|issue| {
            issue.check == "missing_fragment" && issue.message.contains("#supported-rust-versions")
        }),
        "{:#?}",
        broken_report.issues
    );
}
