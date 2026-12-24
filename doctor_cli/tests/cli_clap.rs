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
