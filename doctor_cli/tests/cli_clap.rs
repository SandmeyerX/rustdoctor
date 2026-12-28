use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let nonce = NEXT_TEMP.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "rustdoctor-cli-clap-{label}-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_doctor_cli"))
        .args(args)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

fn assert_failure_contains(output: &Output, expected: &str) {
    assert!(!output.status.success(), "stdout: {}", stdout(output));
    assert_eq!(output.status.code(), Some(1));
    let text = stderr(output);
    assert!(text.contains(expected), "expected {expected:?} in {text:?}");
}

#[test]
fn clap_help_and_unknown_command_dispatch_preserve_cli_contract() {
    let output = run_cli(&[]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("rustdoctor <command> [options]"), "{text}");
    assert!(text.contains("Commands:"), "{text}");
    assert!(text.contains("project"), "{text}");

    let output = run_cli(&["--help"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("Usage: rustdoctor"), "{text}");
    assert!(text.contains("Commands:"), "{text}");
    assert!(text.contains("extract"), "{text}");
    assert!(text.contains("translate"), "{text}");
    assert!(text.contains("project"), "{text}");
    assert!(text.contains("debug"), "{text}");
    assert!(text.contains("hy2-mt"), "{text}");
    assert!(text.contains("Interrupt:"), "{text}");

    for args in [&["-h"][..], &["help"][..]] {
        let output = run_cli(args);
        assert!(output.status.success(), "{}", stderr(&output));
        assert!(stdout(&output).contains("Usage: rustdoctor"));
    }

    let output = run_cli(&["project"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("rustdoctor project <init|sync|translate|status|map|review>"),
        "{text}"
    );
    assert!(text.contains("project map"), "{text}");
    assert!(text.contains("project review"), "{text}");

    for args in [
        &["project", "--help"][..],
        &["project", "-h"][..],
        &["project", "help"][..],
    ] {
        let output = run_cli(args);
        assert!(output.status.success(), "{}", stderr(&output));
        let text = stdout(&output);
        assert!(text.contains("project translate"), "{text}");
        assert!(text.contains("project review"), "{text}");
        assert!(text.contains("--strict"), "{text}");
        assert!(text.contains("review"), "{text}");
    }

    let output = run_cli(&["project", "translate", "--help"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("--backend <mock|openai|hy2-mt>"), "{text}");
    assert!(
        text.contains("--crate <name[@version]|crate_key>"),
        "{text}"
    );

    assert_failure_contains(&run_cli(&["wat"]), "unknown command: wat");
    assert_failure_contains(
        &run_cli(&["project", "wat"]),
        "unknown project subcommand: wat",
    );

    let output = run_cli(&["project", "review"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("rustdoctor project review <list|set|clear>"),
        "{text}"
    );
    assert!(text.contains("project review list"), "{text}");
    assert!(text.contains("--accept-auto"), "{text}");

    let output = run_cli(&["project", "review", "--help"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("list"), "{text}");
    assert!(text.contains("set"), "{text}");
    assert!(text.contains("clear"), "{text}");
    assert!(text.contains("--state"), "{text}");
}

#[test]
fn clap_options_support_equals_repeated_options_and_error_mapping() {
    let dir = temp_dir("options");
    let units = dir.join("units.jsonl");
    let missing_units = dir.join("missing.jsonl");
    let out = dir.join("translations.jsonl");
    fs::write(
        &units,
        "{\"id\":\"u1\",\"path\":\"demo::f\",\"kind\":\"function\",\"signature\":\"fn f()\",\"source\":\"Hello.\",\"span\":null,\"crate_name\":\"demo\",\"crate_version\":null}\n",
    )
    .unwrap();

    let output = run_cli(&[
        "translate",
        &format!("--units={}", missing_units.display()),
        &format!("--units={}", units.display()),
        &format!("--out={}", out.display()),
        "--backend=openai",
        "--temperature=bad",
        "--backend=mock",
        "--prefix=ZH:",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("translated 1, reused 0, failed 0"),
        "{}",
        stdout(&output)
    );
    let record: serde_json::Value =
        serde_json::from_str(fs::read_to_string(&out).unwrap().trim()).unwrap();
    assert_eq!(record["id"], "u1");
    assert_eq!(record["translation"], "ZH:Hello.\n");
    assert_eq!(record["status"], "ok");

    let output = run_cli(&[
        "translate",
        &format!("--units={}", units.display()),
        &format!("--out={}", out.display()),
        "--backend",
        "mock",
        "--backend",
        "openai",
        "--temperature",
        "nope",
    ]);
    assert_failure_contains(&output, "invalid --temperature");

    let output = run_cli(&[
        "translate",
        &format!("--units={}", units.display()),
        &format!("--out={}", out.display()),
        "--backend=mock",
        "--limit=nope",
    ]);
    assert_failure_contains(&output, "invalid --limit");

    let output = run_cli(&[
        "translate",
        &format!("--units={}", units.display()),
        &format!("--out={}", out.display()),
        "--backend=mock",
        "--max-chars=nope",
    ]);
    assert_failure_contains(&output, "invalid --max-chars");

    let output = run_cli(&[
        "translate",
        &format!("--units={}", units.display()),
        &format!("--out={}", out.display()),
        "--backend=nope",
    ]);
    assert_failure_contains(&output, "unknown backend: nope");

    assert_failure_contains(
        &run_cli(&["translate", "--out", "out", "--units"]),
        "missing value for --units",
    );
    assert_failure_contains(&run_cli(&["extract", "--wat=1"]), "unknown option --wat");
    assert_failure_contains(
        &run_cli(&["extract", "extra"]),
        "unexpected argument: extra",
    );
    assert_failure_contains(
        &run_cli(&["extract", "--out=x"]),
        "missing --json or --json-dir",
    );
    assert_failure_contains(
        &run_cli(&["extract", "--json=a", "--json-dir=b", "--out=c"]),
        "use either --json or --json-dir",
    );
    assert_failure_contains(
        &run_cli(&["map", "--translations", "t", "--out"]),
        "missing value for --out",
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn clap_project_argument_validation_and_repeated_target_options() {
    let dir = temp_dir("project-args");
    let dir_arg = dir.to_string_lossy().into_owned();

    assert_failure_contains(&run_cli(&["project", "init"]), "missing --manifest-path");
    assert_failure_contains(
        &run_cli(&["project", "init", "--manifest-path", "Cargo.toml"]),
        "missing --package",
    );
    assert_failure_contains(
        &run_cli(&[
            "project",
            "init",
            "--manifest-path",
            "Cargo.toml",
            "--package",
            "demo",
        ]),
        "missing --out",
    );
    assert_failure_contains(
        &run_cli(&[
            "project",
            "init",
            "--manifest-path",
            "Cargo.toml",
            "--package",
            "demo",
            "--out",
            &dir_arg,
            "--deps",
            "list",
        ]),
        "--deps list requires at least one --dep <name[@version]>",
    );
    assert_failure_contains(
        &run_cli(&[
            "project",
            "init",
            "--manifest-path",
            "Cargo.toml",
            "--package",
            "demo",
            "--out",
            &dir_arg,
            "--deps",
            "auto",
            "--dep",
            "serde",
        ]),
        "--dep can only be used with --deps list (mode is auto)",
    );
    assert_failure_contains(
        &run_cli(&[
            "project",
            "init",
            "--manifest-path",
            "Cargo.toml",
            "--package",
            "demo",
            "--out",
            &dir_arg,
            "--deps",
            "list",
            "--no-deps",
        ]),
        "use only one of --deps, --no-deps, or --all-deps",
    );

    for subcommand in ["init", "sync"] {
        let mut args = vec!["project", subcommand];
        if subcommand == "sync" {
            args.extend(["--project", &dir_arg]);
        } else {
            args.extend([
                "--manifest-path",
                "Cargo.toml",
                "--package",
                "demo",
                "--out",
                &dir_arg,
            ]);
        }
        args.extend([
            "--deps",
            "list",
            "--dep",
            "serde",
            "--dep",
            "tokio@1.0",
            "--features",
            "a",
            "--features",
            "b",
            "--target-dir",
            "",
        ]);
        let output = run_cli(&args);
        assert_failure_contains(&output, "--target-dir must not be empty");
    }

    assert_failure_contains(
        &run_cli(&["project", "map", "--project", &dir_arg, "--strict=true"]),
        "--strict does not take a value",
    );
    assert_failure_contains(
        &run_cli(&["project", "map", "--project", &dir_arg, "extra"]),
        "unexpected argument: extra",
    );
    assert_failure_contains(
        &run_cli(&["project", "map", "--project"]),
        "missing value for --project",
    );

    let output = run_cli(&[
        "project",
        "map",
        "--project",
        &dir_arg,
        "--strict",
        "--strict",
    ]);
    assert_failure_contains(&output, "manifest.json");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn clap_archive_help_dispatch_and_argument_validation() {
    let output = run_cli(&["--help"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("archive"), "{text}");

    let output = run_cli(&["archive"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("rustdoctor archive <add|update|sync|translate|status|review|map|site>"),
        "{text}"
    );
    assert!(
        text.contains("archive site build --out <site-dir>"),
        "{text}"
    );
    assert!(text.contains("--archive <dir>"), "{text}");

    for args in [
        &["archive", "--help"][..],
        &["archive", "-h"][..],
        &["archive", "help"][..],
    ] {
        let output = run_cli(args);
        assert!(output.status.success(), "{}", stderr(&output));
        let text = stdout(&output);
        assert!(text.contains("add"), "{text}");
        assert!(text.contains("update"), "{text}");
        assert!(text.contains("sync"), "{text}");
        assert!(text.contains("translate"), "{text}");
        assert!(text.contains("status"), "{text}");
        assert!(text.contains("review"), "{text}");
        assert!(text.contains("map"), "{text}");
        assert!(text.contains("site"), "{text}");
        assert!(text.contains("--archive <dir>"), "{text}");
    }

    let output = run_cli(&["archive", "review"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("rustdoctor archive review <list|set|clear>"),
        "{text}"
    );
    assert!(text.contains("--root <root>"), "{text}");

    let output = run_cli(&["archive", "review", "--help"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("list"), "{text}");
    assert!(text.contains("set"), "{text}");
    assert!(text.contains("clear"), "{text}");
    assert!(text.contains("archive review list"), "{text}");

    let output = run_cli(&["archive", "site"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("rustdoctor archive site build --out <site-dir>"),
        "{}",
        stdout(&output)
    );

    let output = run_cli(&["archive", "site", "--help"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("archive site build --out <site-dir>"));

    let output = run_cli(&["archive", "site", "build", "--help"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("--out <site-dir>"), "{text}");
    assert!(text.contains("--root <root>"), "{text}");
    assert!(text.contains("--versions <latest|all|...>"), "{text}");
    assert!(text.contains("--base-path <path>"), "{text}");
    assert!(text.contains("--rustdoc <path>"), "{text}");

    let output = run_cli(&["archive", "translate", "--help"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("--root <root>"), "{text}");
    assert!(
        text.contains("--crate <name[@version]|crate_key>"),
        "{text}"
    );
    assert!(text.contains("--limit <N>"), "{text}");

    assert_failure_contains(
        &run_cli(&["archive", "wat"]),
        "unknown archive subcommand: wat",
    );
    assert_failure_contains(&run_cli(&["archive", "add"]), "missing crate argument");
    assert_failure_contains(
        &run_cli(&["archive", "add", "demo", "--publish", "--no-publish"]),
        "use only one of --publish or --no-publish",
    );
    assert_failure_contains(
        &run_cli(&["archive", "add", "demo", "--dep", "serde"]),
        "--dep requires --deps list",
    );
    assert_failure_contains(
        &run_cli(&["archive", "add", "demo", "--deps", "list"]),
        "--deps list requires at least one --dep <name[@version]>",
    );
    assert_failure_contains(
        &run_cli(&["archive", "add", "demo", "--deps", "auto", "--dep", "serde"]),
        "--dep can only be used with --deps list (mode is auto)",
    );
    assert_failure_contains(
        &run_cli(&["archive", "add", "demo@not-a-version"]),
        "invalid version",
    );
    assert_failure_contains(
        &run_cli(&["archive", "map", "--out", "map.json"]),
        "missing --root",
    );
    assert_failure_contains(
        &run_cli(&["archive", "map", "--root", "demo"]),
        "missing --out",
    );
    assert_failure_contains(&run_cli(&["archive", "site", "build"]), "missing --out");
    assert_failure_contains(
        &run_cli(&[
            "archive",
            "translate",
            "--backend",
            "mock",
            "--limit",
            "nope",
        ]),
        "invalid --limit",
    );
    assert_failure_contains(
        &run_cli(&["archive", "update", "--dry-run=true"]),
        "--dry-run does not take a value",
    );
    assert_failure_contains(
        &run_cli(&["archive", "site", "build", "--out", "site", "extra"]),
        "unexpected argument: extra",
    );
    assert_failure_contains(
        &run_cli(&["archive", "status", "--archive"]),
        "missing value for --archive",
    );
}

#[test]
fn clap_check_html_supports_pages_base_path() {
    let dir = temp_dir("check-html-base");
    fs::write(
        dir.join("index.html"),
        r#"<a href="docs/demo/index.html#intro">rel</a>
<a href="/repo/docs/demo/index.html#intro">abs</a>"#,
    )
    .unwrap();
    fs::create_dir_all(dir.join("docs/demo")).unwrap();
    fs::write(
        dir.join("docs/demo/index.html"),
        r#"<h2 id="intro">Intro</h2><a href="../../index.html">up</a>"#,
    )
    .unwrap();
    let dir_arg = dir.to_string_lossy().into_owned();
    let output = run_cli(&["check-html", "--html", &dir_arg, "--base-path", "/repo/"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("2 files"), "{}", stdout(&output));

    fs::write(
        dir.join("index.html"),
        r#"<a href="/other/docs/demo/index.html">wrong</a>"#,
    )
    .unwrap();
    let output = run_cli(&["check-html", "--html", &dir_arg, "--base-path", "/repo/"]);
    assert!(!output.status.success(), "{}", stdout(&output));
    assert!(
        stdout(&output).contains("missing_base_path"),
        "{}",
        stdout(&output)
    );
    assert!(
        stdout(&output).contains("1 issue(s)"),
        "{}",
        stdout(&output)
    );

    let _ = fs::remove_dir_all(&dir);
}
