use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use doctor_core::map::TranslationRecord;
use doctor_core::project::{DepMode, DepsConfig, absolute_path, path_to_stored, project_status};
use doctor_core::project_map::{ProjectMapOptions, map_project};
use doctor_core::project_sync::{SyncReport, TargetOverrides};
use doctor_core::project_translate::{
    ProjectTranslateOptions, TranslateProgress, translate_project_with,
};
use doctor_core::translate::{HyMT2Translator, MockTranslator, OpenAiTranslator, Translator};
use doctor_core::{bench, builtin_docs, extract, html, map, md, project_sync, translate};
use indicatif::{ProgressBar, ProgressStyle};

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode, String> {
    let mut args = env::args().skip(1);
    let Some(command) = args.next() else {
        print_usage();
        return Ok(ExitCode::SUCCESS);
    };
    let args: Vec<String> = args.collect();
    let mut exit = ExitCode::SUCCESS;
    let interrupted = match command.as_str() {
        "extract" => {
            cmd_extract(&args)?;
            false
        }
        "translate" => cmd_translate(&args)?,
        "eval" => {
            if !cmd_eval(&args)? {
                exit = ExitCode::FAILURE;
            }
            false
        }
        "map" => {
            cmd_map(&args)?;
            false
        }
        "check-html" => {
            if !cmd_check_html(&args)? {
                exit = ExitCode::FAILURE;
            }
            false
        }
        "run" => cmd_run(&args)?,
        "project" => cmd_project(&args)?,
        "debug" => {
            cmd_debug(&args)?;
            false
        }
        "help" | "--help" | "-h" => {
            print_usage();
            false
        }
        other => return Err(format!("unknown command: {other}")),
    };
    Ok(if interrupted {
        ExitCode::from(130)
    } else {
        exit
    })
}

fn cmd_extract(args: &[String]) -> Result<(), String> {
    let options = Options::parse(args)?;
    let out_path = options.require("out")?;
    let mut units = match (options.get("json"), options.get("json-dir")) {
        (Some(_), Some(_)) => return Err("use either --json or --json-dir".to_string()),
        (None, None) => return Err("missing --json or --json-dir".to_string()),
        (Some(json), None) => extract::extract(&load_json(json)?),
        (None, Some(dir)) => extract_dir(Path::new(dir))?,
    };
    let mut builtin = 0;
    if let Some(dir) = options.get("builtin-docs") {
        let extra = builtin_docs::extract(Path::new(dir))?;
        builtin = extra.len();
        merge_units(&mut units, extra);
    }
    map::write_units(Path::new(&out_path), &units)?;
    if builtin > 0 {
        println!(
            "extracted {} translation units ({builtin} builtin docs) -> {out_path}",
            units.len()
        );
    } else {
        println!("extracted {} translation units -> {out_path}", units.len());
    }
    Ok(())
}

fn merge_units(units: &mut Vec<extract::Unit>, extra: Vec<extract::Unit>) {
    let mut seen: HashSet<String> = units.iter().map(|unit| unit.id.clone()).collect();
    for unit in extra {
        if seen.insert(unit.id.clone()) {
            units.push(unit);
        }
    }
    units.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));
}

fn extract_dir(dir: &Path) -> Result<Vec<extract::Unit>, String> {
    let mut json_paths = Vec::new();
    for entry in fs::read_dir(dir).map_err(|error| format!("{}: {error}", dir.display()))? {
        let entry = entry.map_err(|error| format!("{}: {error}", dir.display()))?;
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            json_paths.push(path);
        }
    }
    json_paths.sort();
    if json_paths.is_empty() {
        return Err(format!("no *.json files in {}", dir.display()));
    }

    let mut units = Vec::new();
    let mut seen = HashSet::new();
    for path in &json_paths {
        let krate = load_json(&path.display().to_string())?;
        for unit in extract::extract(&krate) {
            if seen.insert(unit.id.clone()) {
                units.push(unit);
            }
        }
    }
    units.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));
    println!(
        "merged {} JSON files, {} unique units",
        json_paths.len(),
        units.len()
    );
    Ok(units)
}

fn cmd_translate(args: &[String]) -> Result<bool, String> {
    let options = Options::parse(args)?;
    let units_path = options.require("units")?;
    let out_path = options.require("out")?;
    let units = map::read_units(Path::new(&units_path))?;

    let mut existing: HashMap<String, String> = HashMap::new();
    if let Some(path) = options.get("existing") {
        for record in map::read_translations(Path::new(path))? {
            if record.status == "ok" && !record.translation.trim().is_empty() {
                existing.insert(record.source, record.translation);
            }
        }
    }

    let backend = options.get("backend").unwrap_or("mock");
    let translator: Box<dyn Translator> = match backend {
        "mock" => Box::new(MockTranslator {
            prefix: options.get("prefix").unwrap_or("【译】").to_string(),
        }),
        "openai" => Box::new(OpenAiTranslator {
            endpoint: options
                .get("endpoint")
                .unwrap_or("http://127.0.0.1:8080/v1/chat/completions")
                .to_string(),
            model: options.get("model").unwrap_or("local").to_string(),
            api_key: options
                .get("api-key")
                .map(str::to_string)
                .or_else(|| env::var("OPENAI_API_KEY").ok()),
            temperature: options
                .get("temperature")
                .unwrap_or("0.2")
                .parse()
                .map_err(|_| "invalid --temperature".to_string())?,
            max_tokens: options
                .get("max-tokens")
                .unwrap_or("4096")
                .parse()
                .map_err(|_| "invalid --max-tokens".to_string())?,
        }),
        "hy2-mt" => Box::new(HyMT2Translator {
            endpoint: options
                .get("endpoint")
                .unwrap_or("http://127.0.0.1:8080/v1/chat/completions")
                .to_string(),
            api_key: options
                .get("api-key")
                .map(str::to_string)
                .or_else(|| env::var("OPENAI_API_KEY").ok()),
        }),
        other => return Err(format!("unknown backend: {other}")),
    };
    let max_chars: usize = options
        .get("max-chars")
        .unwrap_or("6000")
        .parse()
        .map_err(|_| "invalid --max-chars".to_string())?;
    let limit: Option<usize> = options
        .get("limit")
        .map(|value| value.parse().map_err(|_| "invalid --limit".to_string()))
        .transpose()?;
    let total = limit.map_or(units.len(), |limit| limit.min(units.len()));

    let progress = ProgressBar::new(total as u64);
    progress.set_style(
        ProgressStyle::with_template(
            "{spinner:.green} [{elapsed_precise}] [{bar:40.cyan/blue}] {pos}/{len} ({eta}) {wide_msg}",
        )
        .map_err(|error| format!("invalid progress template: {error}"))?
        .progress_chars("=>-"),
    );
    progress.enable_steady_tick(Duration::from_millis(200));

    let interrupted = Arc::new(AtomicBool::new(false));
    {
        let flag = Arc::clone(&interrupted);
        if let Err(error) = ctrlc::set_handler(move || {
            if flag.swap(true, Ordering::SeqCst) {
                // Second Ctrl+C: leave immediately. Completed records are flushed.
                std::process::exit(130);
            }
        }) {
            eprintln!("warning: failed to install Ctrl+C handler: {error}");
        }
    }

    let mut output = map::TranslationsWriter::create(Path::new(&out_path))?;
    let mut reused = 0;
    let mut translated = 0;
    let mut failed = 0;
    let mut written = 0;

    for unit in units.iter().take(total) {
        if interrupted.load(Ordering::SeqCst) {
            break;
        }
        progress.set_message(unit.path.clone());
        let record = if let Some(translation) = existing.get(&unit.source) {
            reused += 1;
            TranslationRecord {
                id: unit.id.clone(),
                path: unit.path.clone(),
                kind: unit.kind.clone(),
                source: unit.source.clone(),
                translation: translation.clone(),
                status: "ok".to_string(),
            }
        } else {
            match translate::translate_unit(translator.as_ref(), unit, max_chars) {
                Ok(translation) => {
                    translated += 1;
                    existing.insert(unit.source.clone(), translation.clone());
                    TranslationRecord {
                        id: unit.id.clone(),
                        path: unit.path.clone(),
                        kind: unit.kind.clone(),
                        source: unit.source.clone(),
                        translation,
                        status: "ok".to_string(),
                    }
                }
                Err(error) => {
                    failed += 1;
                    progress.suspend(|| eprintln!("warning: {}: {error}", unit.path));
                    TranslationRecord {
                        id: unit.id.clone(),
                        path: unit.path.clone(),
                        kind: unit.kind.clone(),
                        source: unit.source.clone(),
                        translation: unit.source.clone(),
                        status: "error".to_string(),
                    }
                }
            }
        };
        output.write(&record)?;
        output.flush()?;
        written += 1;
        progress.inc(1);
    }

    output.flush()?;

    if interrupted.load(Ordering::SeqCst) && written < total {
        progress.abandon_with_message(format!("interrupted ({written}/{total})"));
        println!("interrupted; saved {written} translation records -> {out_path}");
        return Ok(true);
    }

    progress.finish_with_message("done");
    println!("translated {translated}, reused {reused}, failed {failed} -> {out_path}");
    Ok(false)
}

fn cmd_eval(args: &[String]) -> Result<bool, String> {
    let options = Options::parse(args)?;
    let translations_path = options.require("translations")?;
    let records = map::read_translations(Path::new(&translations_path))?;
    let report = bench::evaluate(&records, &translations_path);

    if let Some(path) = options.get("out") {
        bench::write_report(Path::new(path), &report)?;
        println!("report -> {path}");
    }
    if let Some(path) = options.get("markdown") {
        fs::write(path, bench::render_markdown(&report))
            .map_err(|error| format!("{path}: {error}"))?;
        println!("markdown -> {path}");
    }

    let summary = &report.summary;
    println!(
        "eval: {} units, {} passed ({:.1}%), {} failed ({} not ok)",
        summary.units,
        summary.passed,
        summary.pass_rate * 100.0,
        summary.failed,
        summary.units - summary.ok
    );
    for (check, count) in &summary.error_counts {
        println!("  error   {check}: {count}");
    }
    for (check, count) in &summary.warning_counts {
        println!("  warning {check}: {count}");
    }

    Ok(summary.failed == 0)
}

fn cmd_map(args: &[String]) -> Result<(), String> {
    let options = Options::parse(args)?;
    let translations_path = options.require("translations")?;
    let out_path = options.require("out")?;
    let records = map::read_translations(Path::new(&translations_path))?;
    let count = map::write_map(Path::new(&out_path), &records)?;
    println!("wrote {count} entries -> {out_path}");
    Ok(())
}

fn cmd_check_html(args: &[String]) -> Result<bool, String> {
    let options = Options::parse(args)?;
    let html_dir = options.require("html")?;
    let report = html::check_dir(Path::new(&html_dir))?;
    for issue in &report.issues {
        println!(
            "error [{}] {}: {}",
            issue.check,
            issue.file.display(),
            issue.message
        );
    }
    println!(
        "check-html: checked {} files and {} links, {} issue(s)",
        report.files,
        report.links,
        report.issues.len()
    );
    Ok(report.passed())
}

fn cmd_run(args: &[String]) -> Result<bool, String> {
    let options = Options::parse(args)?;
    let rustdoc = options.require("rustdoc")?;
    let source = options.require("source")?;
    let crate_name = options.require("crate-name")?;
    let out_dir = PathBuf::from(options.require("out-dir")?);
    let edition = options.get("edition").unwrap_or("2021");
    let backend = options.get("backend").unwrap_or("mock");
    let json_dir = out_dir.join("json");
    let html_dir = out_dir.join("html");
    let units_path = out_dir.join("units.jsonl");
    let translations_path = out_dir.join("translations.jsonl");
    let map_path = out_dir.join("translations.map.json");

    fs::create_dir_all(&json_dir).map_err(|error| format!("{}: {error}", json_dir.display()))?;

    let mut json_args = vec![
        "--crate-name".to_string(),
        crate_name.clone(),
        "--edition".to_string(),
        edition.to_string(),
        "--crate-type".to_string(),
        "lib".to_string(),
        source.clone(),
        "-o".to_string(),
        json_dir.display().to_string(),
        "--output-format".to_string(),
        "json".to_string(),
        "-Z".to_string(),
        "unstable-options".to_string(),
    ];
    json_args.extend(options.rest().iter().cloned());
    run_command(&rustdoc, &json_args, None)?;

    let json_path = json_dir.join(format!("{crate_name}.json"));
    let krate = load_json(&json_path.display().to_string())?;
    let units = extract::extract(&krate);
    map::write_units(&units_path, &units)?;
    println!("extracted {} translation units", units.len());

    let mut translate_args = vec![
        "--units".to_string(),
        units_path.display().to_string(),
        "--out".to_string(),
        translations_path.display().to_string(),
        "--backend".to_string(),
        backend.to_string(),
    ];
    if translations_path.exists() {
        translate_args.push("--existing".to_string());
        translate_args.push(translations_path.display().to_string());
    }
    for key in [
        "endpoint",
        "model",
        "api-key",
        "temperature",
        "max-tokens",
        "max-chars",
        "prefix",
        "limit",
    ] {
        if let Some(value) = options.get(key) {
            translate_args.push(format!("--{key}"));
            translate_args.push(value.to_string());
        }
    }
    let interrupted = cmd_translate(&translate_args)?;
    if interrupted {
        println!("interrupted; skipping map and html");
        return Ok(true);
    }
    cmd_map(&[
        "--translations".to_string(),
        translations_path.display().to_string(),
        "--out".to_string(),
        map_path.display().to_string(),
    ])?;

    fs::create_dir_all(&html_dir).map_err(|error| format!("{}: {error}", html_dir.display()))?;
    let mut html_args = vec![
        "--crate-name".to_string(),
        crate_name.clone(),
        "--edition".to_string(),
        edition.to_string(),
        "--crate-type".to_string(),
        "lib".to_string(),
        source.clone(),
        "-o".to_string(),
        html_dir.display().to_string(),
    ];
    html_args.extend(options.rest().iter().cloned());
    run_command(
        &rustdoc,
        &html_args,
        Some(("RUSTDOCTOR_TRANSLATIONS", &map_path.display().to_string())),
    )?;

    let index = html_dir.join(crate_name).join("index.html");
    println!("done: {}", index.display());
    Ok(false)
}

fn cmd_debug(args: &[String]) -> Result<(), String> {
    let options = Options::parse(args)?;
    let json_path = options.require("json")?;
    let krate = load_json(&json_path)?;
    let units = extract::extract(&krate);
    for unit in units.iter().take(
        options
            .get("limit")
            .and_then(|v| v.parse().ok())
            .unwrap_or(10),
    ) {
        println!("{} [{}] {}", unit.path, unit.kind, unit.signature);
        println!("  span: {}", unit.span.as_deref().unwrap_or("-"));
        let masked = md::mask(&unit.source);
        println!("  slots: {}", masked.slots.len());
        println!("  masked: {}", masked.text.replace('\n', "\\n"));
    }
    Ok(())
}

const PROJECT_INIT_VALUE_OPTS: &[&str] = &[
    "manifest-path",
    "package",
    "out",
    "deps",
    "dep",
    "features",
    "target",
    "toolchain",
    "rustdoc",
    "target-dir",
];
const PROJECT_INIT_BOOL_OPTS: &[&str] =
    &["all-features", "no-default-features", "no-deps", "all-deps"];
const PROJECT_SYNC_VALUE_OPTS: &[&str] = &[
    "project",
    "manifest-path",
    "package",
    "deps",
    "dep",
    "features",
    "target",
    "toolchain",
    "rustdoc",
    "target-dir",
];
const PROJECT_SYNC_BOOL_OPTS: &[&str] = &[
    "all-features",
    "no-default-features",
    "no-deps",
    "all-deps",
    "force",
];
const PROJECT_STATUS_VALUE_OPTS: &[&str] = &["project"];
const PROJECT_STATUS_BOOL_OPTS: &[&str] = &["json", "all-crates"];
const PROJECT_TRANSLATE_VALUE_OPTS: &[&str] = &[
    "project",
    "backend",
    "crate",
    "limit",
    "max-chars",
    "endpoint",
    "model",
    "api-key",
    "temperature",
    "max-tokens",
    "prefix",
];
const PROJECT_TRANSLATE_BOOL_OPTS: &[&str] = &["force"];
const PROJECT_MAP_VALUE_OPTS: &[&str] = &["project", "out"];
const PROJECT_MAP_BOOL_OPTS: &[&str] = &["strict"];

fn cmd_project(args: &[String]) -> Result<bool, String> {
    let Some(subcommand) = args.first() else {
        print_project_usage();
        return Ok(false);
    };
    let rest = &args[1..];
    match subcommand.as_str() {
        "init" => {
            cmd_project_init(rest)?;
            Ok(false)
        }
        "sync" => {
            cmd_project_sync(rest)?;
            Ok(false)
        }
        "translate" => cmd_project_translate(rest),
        "status" => {
            cmd_project_status(rest)?;
            Ok(false)
        }
        "map" => {
            cmd_project_map(rest)?;
            Ok(false)
        }
        "review" => Err(
            "project review is not implemented yet (stage 3 supports init, sync, translate, status, and map)"
                .to_string(),
        ),
        "help" | "--help" | "-h" => {
            print_project_usage();
            Ok(false)
        }
        other => Err(format!("unknown project subcommand: {other}")),
    }
}

fn cmd_project_init(args: &[String]) -> Result<(), String> {
    let options = ProjectArgs::parse(args, PROJECT_INIT_VALUE_OPTS, PROJECT_INIT_BOOL_OPTS)?;
    let manifest_path = options.require("manifest-path")?;
    let package = options.require("package")?;
    let out = options.require("out")?;
    let features = collect_features(&options);
    let overrides = TargetOverrides {
        manifest_path: Some(absolute_path(Path::new(&manifest_path))?),
        package: Some(package),
        features,
        all_features: options.has("all-features").then_some(true),
        no_default_features: options.has("no-default-features").then_some(true),
        deps: parse_project_deps(&options)?,
        target_triple: options.get("target").map(str::to_string),
        toolchain: options.get("toolchain").map(str::to_string),
        rustdoc: options
            .get("rustdoc")
            .map(normalize_rustdoc_option)
            .transpose()?,
        target_dir: options
            .get("target-dir")
            .map(resolve_target_dir_option)
            .transpose()?,
    };
    let out_abs = absolute_path(Path::new(&out))?;
    let report = project_sync::init_project(&out_abs, &overrides)?;
    print_sync_report("initialized", &out_abs, &report);
    Ok(())
}

fn cmd_project_sync(args: &[String]) -> Result<(), String> {
    let options = ProjectArgs::parse(args, PROJECT_SYNC_VALUE_OPTS, PROJECT_SYNC_BOOL_OPTS)?;
    let project = options.require("project")?;
    let project_abs = absolute_path(Path::new(&project))?;
    let features = collect_features(&options);
    let overrides = TargetOverrides {
        manifest_path: options
            .get("manifest-path")
            .map(|value| absolute_path(Path::new(value)))
            .transpose()?,
        package: options.get("package").map(str::to_string),
        features,
        all_features: options.has("all-features").then_some(true),
        no_default_features: options.has("no-default-features").then_some(true),
        deps: parse_project_deps(&options)?,
        target_triple: options.get("target").map(str::to_string),
        toolchain: options.get("toolchain").map(str::to_string),
        rustdoc: options
            .get("rustdoc")
            .map(normalize_rustdoc_option)
            .transpose()?,
        target_dir: options
            .get("target-dir")
            .map(resolve_target_dir_option)
            .transpose()?,
    };
    let report = project_sync::sync_project(&project_abs, &overrides, options.has("force"))?;
    print_sync_report("synced", &project_abs, &report);
    Ok(())
}

fn cmd_project_status(args: &[String]) -> Result<(), String> {
    let options = ProjectArgs::parse(args, PROJECT_STATUS_VALUE_OPTS, PROJECT_STATUS_BOOL_OPTS)?;
    let project = options.require("project")?;
    let project_abs = absolute_path(Path::new(&project))?;
    let status = project_status(&project_abs, options.has("all-crates"))?;
    if options.has("json") {
        let json = serde_json::to_string_pretty(&status)
            .map_err(|error| format!("failed to serialize project status: {error}"))?;
        println!("{json}");
        return Ok(());
    }
    for warning in &status.warnings {
        eprintln!("warning: {warning}");
    }
    println!(
        "project {} (root={}, package={}, deps={})",
        status.project_dir,
        status.root_crate_key,
        status.target.package,
        status.target.deps.mode.as_str()
    );
    for crate_status in &status.crates {
        let counts = &crate_status.counts;
        let features = if crate_status.resolved_features.is_empty() {
            "-".to_string()
        } else {
            crate_status.resolved_features.join(",")
        };
        let state = if crate_status.active {
            "active"
        } else {
            "inactive"
        };
        println!(
            "  {} ({}@{}): {} units [active={state}, selected_by={}, version={}, features=[{features}], auto ok={}/error={}, manual active={}/stale={}/obsolete={}/conflict={}, pending={}, fingerprint={}]",
            crate_status.crate_key,
            crate_status.crate_name,
            crate_status.version,
            counts.units,
            crate_status.selected_by.as_str(),
            crate_status.version,
            counts.auto_ok,
            counts.auto_error,
            counts.manual_active,
            counts.manual_stale,
            counts.manual_obsolete,
            counts.manual_conflict,
            counts.pending,
            crate_status.fingerprint_status,
        );
    }
    Ok(())
}

fn install_interrupt_handler() -> Arc<AtomicBool> {
    let interrupted = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&interrupted);
    if let Err(error) = ctrlc::set_handler(move || {
        if flag.swap(true, Ordering::SeqCst) {
            // Second Ctrl+C: leave immediately. Completed records are in the journal.
            std::process::exit(130);
        }
    }) {
        eprintln!("warning: failed to install Ctrl+C handler: {error}");
    }
    interrupted
}

fn cmd_project_translate(args: &[String]) -> Result<bool, String> {
    let options = ProjectArgs::parse(
        args,
        PROJECT_TRANSLATE_VALUE_OPTS,
        PROJECT_TRANSLATE_BOOL_OPTS,
    )?;
    let project = options.require("project")?;
    let project_abs = absolute_path(Path::new(&project))?;
    let backend = options.require("backend")?;
    let translator: Box<dyn Translator> = match backend.as_str() {
        "mock" => Box::new(MockTranslator {
            prefix: options.get("prefix").unwrap_or("【译】").to_string(),
        }),
        "openai" => Box::new(OpenAiTranslator {
            endpoint: options
                .get("endpoint")
                .unwrap_or("http://127.0.0.1:8080/v1/chat/completions")
                .to_string(),
            model: options.get("model").unwrap_or("local").to_string(),
            api_key: options
                .get("api-key")
                .map(str::to_string)
                .or_else(|| env::var("OPENAI_API_KEY").ok()),
            temperature: options
                .get("temperature")
                .unwrap_or("0.2")
                .parse()
                .map_err(|_| "invalid --temperature".to_string())?,
            max_tokens: options
                .get("max-tokens")
                .unwrap_or("4096")
                .parse()
                .map_err(|_| "invalid --max-tokens".to_string())?,
        }),
        "hy2-mt" => Box::new(HyMT2Translator {
            endpoint: options
                .get("endpoint")
                .unwrap_or("http://127.0.0.1:8080/v1/chat/completions")
                .to_string(),
            api_key: options
                .get("api-key")
                .map(str::to_string)
                .or_else(|| env::var("OPENAI_API_KEY").ok()),
        }),
        other => {
            return Err(format!(
                "unknown backend: {other} (expected mock|openai|hy2-mt)"
            ));
        }
    };
    let max_chars: usize = options
        .get("max-chars")
        .unwrap_or("6000")
        .parse()
        .map_err(|_| "invalid --max-chars".to_string())?;
    let limit: Option<usize> = options
        .get("limit")
        .map(|value| value.parse().map_err(|_| "invalid --limit".to_string()))
        .transpose()?;
    let translate_options = ProjectTranslateOptions {
        crate_specs: options.get_all("crate").to_vec(),
        force: options.has("force"),
        limit,
        max_chars,
    };

    let progress = ProgressBar::new(0);
    progress.set_style(
        ProgressStyle::with_template(
            "{spinner:.green} [{elapsed_precise}] [{bar:40.cyan/blue}] {pos}/{len} ({eta}) {wide_msg}",
        )
        .map_err(|error| format!("invalid progress template: {error}"))?
        .progress_chars("=>-"),
    );
    progress.enable_steady_tick(Duration::from_millis(200));
    let interrupted = install_interrupt_handler();
    let report = {
        let progress_ref = &progress;
        translate_project_with(
            &project_abs,
            &translate_options,
            &backend,
            translator.as_ref(),
            interrupted.as_ref(),
            &mut |state: &TranslateProgress| {
                progress_ref.set_length(state.total as u64);
                progress_ref.set_position(state.processed as u64);
                if !state.crate_key.is_empty() || !state.path.is_empty() {
                    progress_ref.set_message(format!("{} {}", state.crate_key, state.path));
                }
            },
        )?
    };

    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    for summary in &report.crates {
        println!(
            "  {} ({}@{}): {} units [translated={}, failed={}, reused existing={}, reused source={}, manual skipped={}, limit deferred={}, records={}]",
            summary.crate_key,
            summary.crate_name,
            summary.version,
            summary.units,
            summary.translated,
            summary.failed,
            summary.reused_existing,
            summary.reused_source,
            summary.skipped_manual,
            summary.deferred_limit,
            summary.updated_records,
        );
    }
    if report.interrupted {
        progress.abandon_with_message(format!("interrupted ({} saved)", report.written));
        println!(
            "interrupted; saved {} completed translation record(s) -> {}",
            report.written,
            project_abs.display()
        );
        return Ok(true);
    }
    progress.finish_with_message("done");
    println!(
        "translated {} crate(s): {} new ok, {} failed, {} model call(s), {} reused existing, {} reused source, {} skipped manual, {} deferred by limit; {} auto record(s) written",
        report.crates.len(),
        report.translated,
        report.failed,
        report.model_calls,
        report.reused_existing,
        report.reused_source,
        report.skipped_manual,
        report.deferred_limit,
        report.written,
    );
    Ok(false)
}

fn cmd_project_map(args: &[String]) -> Result<(), String> {
    let options = ProjectArgs::parse(args, PROJECT_MAP_VALUE_OPTS, PROJECT_MAP_BOOL_OPTS)?;
    let project = options.require("project")?;
    let project_abs = absolute_path(Path::new(&project))?;
    let out = options
        .get("out")
        .map(|value| absolute_path(Path::new(value)))
        .transpose()?;
    let report = map_project(
        &project_abs,
        &ProjectMapOptions {
            out,
            strict: options.has("strict"),
        },
    )?;
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    println!(
        "project map: {} entries, {} participating crate(s), {} active unit(s), manual coverage={} unit(s)/{} entry(ies), conflicts: {} manual override(s)/{} auto resolved, skipped={} unit(s), empty-source ignored={}, stale manual={}, obsolete manual={} -> {}",
        report.entries,
        report.crates,
        report.units,
        report.manual_units,
        report.manual_entries,
        report.manual_overrides,
        report.auto_conflicts,
        report.skipped_units,
        report.empty_source_units,
        report.stale_manual,
        report.obsolete_manual,
        report.out_path.display(),
    );
    Ok(())
}

fn collect_features(options: &ProjectArgs) -> Option<Vec<String>> {
    let values = options.get_all("features");
    if values.is_empty() {
        None
    } else {
        Some(values.to_vec())
    }
}

fn parse_project_deps(options: &ProjectArgs) -> Result<Option<DepsConfig>, String> {
    let deps_value = options.get("deps");
    let no_deps = options.has("no-deps");
    let all_deps = options.has("all-deps");
    let dep_specs = options.get_all("dep");
    let mode_count =
        usize::from(deps_value.is_some()) + usize::from(no_deps) + usize::from(all_deps);
    if mode_count > 1 {
        return Err("use only one of --deps, --no-deps, or --all-deps".to_string());
    }
    let mode = if let Some(value) = deps_value {
        Some(DepMode::parse(value)?)
    } else if no_deps {
        Some(DepMode::None)
    } else if all_deps {
        Some(DepMode::All)
    } else if !dep_specs.is_empty() {
        Some(DepMode::List)
    } else {
        None
    };
    let Some(mode) = mode else {
        return Ok(None);
    };
    if mode == DepMode::List {
        if dep_specs.is_empty() {
            return Err("--deps list requires at least one --dep <name[@version]>".to_string());
        }
        return Ok(Some(DepsConfig {
            mode,
            explicit: dep_specs.to_vec(),
        }));
    }
    if !dep_specs.is_empty() {
        return Err(format!(
            "--dep can only be used with --deps list (mode is {})",
            mode.as_str()
        ));
    }
    Ok(Some(DepsConfig {
        mode,
        explicit: Vec::new(),
    }))
}

fn normalize_rustdoc_option(value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("--rustdoc must not be empty".to_string());
    }
    let path = Path::new(trimmed);
    if path.is_absolute()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.starts_with('.')
        || path.exists()
    {
        let absolute = absolute_path(path)?;
        Ok(path_to_stored(&absolute))
    } else {
        Ok(trimmed.to_string())
    }
}

fn resolve_target_dir_option(value: &str) -> Result<PathBuf, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("--target-dir must not be empty".to_string());
    }
    absolute_path(Path::new(trimmed))
}

fn print_sync_report(action: &str, project_dir: &Path, report: &SyncReport) {
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    for crate_summary in &report.crates {
        let status = if crate_summary.generated {
            "generated"
        } else {
            "cached"
        };
        println!(
            "  {} ({}@{}): {} units [{status}, selected_by={}, diff +{} -{} ~{} ={}, auto ok={}/error={}, manual active={}/stale={}/obsolete={}/conflict={}, pending={}]",
            crate_summary.crate_key,
            crate_summary.crate_name,
            crate_summary.version,
            crate_summary.units,
            crate_summary.selected_by.as_str(),
            crate_summary.added,
            crate_summary.removed,
            crate_summary.changed,
            crate_summary.unchanged,
            crate_summary.auto_ok,
            crate_summary.auto_error,
            crate_summary.manual_active,
            crate_summary.manual_stale,
            crate_summary.manual_obsolete,
            crate_summary.manual_conflict,
            crate_summary.pending,
        );
    }
    let generated = report
        .crates
        .iter()
        .filter(|crate_summary| crate_summary.generated)
        .count();
    let cached = report.crates.len() - generated;
    let total_units: usize = report.crates.iter().map(|entry| entry.units).sum();
    println!(
        "{action} {} crate(s) ({generated} generated, {cached} cached), {total_units} units -> {}",
        report.crates.len(),
        project_dir.join("manifest.json").display()
    );
}

fn print_project_usage() {
    println!(
        "rustdoctor project <init|sync|translate|status|map> [options]\n\n\
project init --manifest-path <Cargo.toml> --package <package-spec> --out <project-dir>\n\
  [--deps none|auto|all|list] [--no-deps | --all-deps] [--dep <name[@version]>]...\n\
  [--features <a,b>] [--all-features] [--no-default-features]\n\
  [--target <triple>] [--toolchain <toolchain>] [--rustdoc <path>] [--target-dir <dir>]\n\n\
project sync --project <project-dir>\n\
  [--manifest-path ...] [--package ...] [--deps ...] [--dep ...] [--no-deps | --all-deps]\n\
  [--features ...] [--all-features] [--no-default-features]\n\
  [--target ...] [--toolchain ...] [--rustdoc ...] [--target-dir ...] [--force]\n\n\
project translate --project <project-dir> --backend mock|openai|hy2-mt\n\
  [--crate <name[@version]|crate_key>]... [--force] [--limit N] [--max-chars 6000]\n\
  [--endpoint <url>] [--model <name>] [--api-key <key>]\n\
  [--temperature <f>] [--max-tokens <n>] [--prefix <text>]\n\n\
project status --project <project-dir> [--json] [--all-crates]\n\n\
project map --project <project-dir> [--out <map.json>] [--strict]\n"
    );
}

struct ProjectArgs {
    values: HashMap<String, Vec<String>>,
    flags: HashSet<String>,
}

impl ProjectArgs {
    fn parse(args: &[String], value_opts: &[&str], bool_opts: &[&str]) -> Result<Self, String> {
        let mut values: HashMap<String, Vec<String>> = HashMap::new();
        let mut flags = HashSet::new();
        let mut index = 0;
        while index < args.len() {
            let arg = &args[index];
            let Some(body) = arg.strip_prefix("--") else {
                return Err(format!("unexpected argument: {arg}"));
            };
            if let Some((name, value)) = body.split_once('=') {
                if !value_opts.contains(&name) {
                    if bool_opts.contains(&name) {
                        return Err(format!("--{name} does not take a value"));
                    }
                    return Err(format!("unknown option --{name}"));
                }
                values
                    .entry(name.to_string())
                    .or_default()
                    .push(value.to_string());
                index += 1;
                continue;
            }
            if bool_opts.contains(&body) {
                flags.insert(body.to_string());
                index += 1;
                continue;
            }
            if value_opts.contains(&body) {
                let Some(value) = args.get(index + 1) else {
                    return Err(format!("missing value for --{body}"));
                };
                if value.starts_with("--") {
                    return Err(format!("missing value for --{body}"));
                }
                values
                    .entry(body.to_string())
                    .or_default()
                    .push(value.clone());
                index += 2;
                continue;
            }
            return Err(format!("unknown option --{body}"));
        }
        Ok(Self { values, flags })
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.values
            .get(name)
            .and_then(|values| values.last())
            .map(String::as_str)
    }

    fn get_all(&self, name: &str) -> &[String] {
        self.values.get(name).map(Vec::as_slice).unwrap_or(&[])
    }

    fn has(&self, name: &str) -> bool {
        self.flags.contains(name)
    }

    fn require(&self, name: &str) -> Result<String, String> {
        self.get(name)
            .map(str::to_string)
            .ok_or_else(|| format!("missing --{name}"))
    }
}

fn load_json(path: &str) -> Result<rustdoc_types::Crate, String> {
    let data = fs::read(path).map_err(|error| format!("{path}: {error}"))?;
    serde_json::from_slice(&data).map_err(|error| format!("{path}: {error}"))
}

fn run_command(program: &str, args: &[String], env: Option<(&str, &str)>) -> Result<(), String> {
    let mut command = Command::new(program);
    command.args(args);
    if let Some((key, value)) = env {
        command.env(key, value);
    }
    let status = command
        .status()
        .map_err(|error| format!("failed to run {program}: {error}"))?;
    if !status.success() {
        return Err(format!("{program} exited with {status}"));
    }
    Ok(())
}

fn print_usage() {
    println!(
        "rustdoctor <command> [options]\n\n\
Commands:\n\
  extract    (--json <rustdoc.json> | --json-dir <dir>) --out <units.jsonl> [--builtin-docs <core/src>]\n\
  translate  --units <units.jsonl> --out <translations.jsonl> [--backend mock|openai] [--existing <file>] [--limit N]\n\
  eval       --translations <translations.jsonl> [--out <report.json>] [--markdown <report.md>]\n\
  map        --translations <translations.jsonl> --out <map.json>\n\
  check-html --html <html-dir>                       Validate ids, fragments, and links\n\
  run        --rustdoc <rustdoc> --source <lib.rs> --crate-name <name> --out-dir <dir> [--backend mock|openai]\n\
  project    init|sync|translate|status|map ... (see `rustdoctor project --help`)\n\
  debug      --json <rustdoc.json> [--limit N]\n\n\
Backends:\n\
  mock       prefix each prose line with 【译】\n\
  openai     POST to an OpenAI-compatible /v1/chat/completions endpoint\n\n\
Interrupt:\n\
  Ctrl+C finishes the current item, saves completed translations, and exits with code 130.\n\
  Press Ctrl+C again to exit immediately.\n"
    );
}

struct Options {
    values: HashMap<String, String>,
    rest: Vec<String>,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut values = HashMap::new();
        let mut rest = Vec::new();
        let mut index = 0;
        while index < args.len() {
            let arg = &args[index];
            if arg == "--" {
                rest.extend_from_slice(&args[index + 1..]);
                break;
            }
            if let Some(name) = arg.strip_prefix("--") {
                if let Some((name, value)) = name.split_once('=') {
                    values.insert(name.to_string(), value.to_string());
                    index += 1;
                } else {
                    let Some(value) = args.get(index + 1) else {
                        return Err(format!("missing value for --{name}"));
                    };
                    values.insert(name.to_string(), value.clone());
                    index += 2;
                }
            } else {
                rest.push(arg.clone());
                index += 1;
            }
        }
        Ok(Self { values, rest })
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    fn require(&self, name: &str) -> Result<String, String> {
        self.get(name)
            .map(str::to_string)
            .ok_or_else(|| format!("missing --{name}"))
    }

    fn rest(&self) -> &[String] {
        &self.rest
    }
}
