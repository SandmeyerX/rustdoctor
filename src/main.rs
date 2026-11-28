mod extract;
mod hash;
mod map;
mod md;
mod translate;

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use map::TranslationRecord;
use translate::{HyMT2Translator, MockTranslator, OpenAiTranslator, Translator};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = env::args().skip(1);
    let Some(command) = args.next() else {
        print_usage();
        return Ok(());
    };
    let args: Vec<String> = args.collect();
    match command.as_str() {
        "extract" => cmd_extract(&args),
        "translate" => cmd_translate(&args),
        "map" => cmd_map(&args),
        "run" => cmd_run(&args),
        "debug" => cmd_debug(&args),
        "help" | "--help" | "-h" => {
            print_usage();
            Ok(())
        }
        other => Err(format!("unknown command: {other}")),
    }
}

fn cmd_extract(args: &[String]) -> Result<(), String> {
    let options = Options::parse(args)?;
    let out_path = options.require("out")?;
    let units = match (options.get("json"), options.get("json-dir")) {
        (Some(_), Some(_)) => return Err("use either --json or --json-dir".to_string()),
        (None, None) => return Err("missing --json or --json-dir".to_string()),
        (Some(json), None) => extract::extract(&load_json(json)?),
        (None, Some(dir)) => extract_dir(Path::new(dir))?,
    };
    map::write_units(Path::new(&out_path), &units)?;
    println!("extracted {} translation units -> {out_path}", units.len());
    Ok(())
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

fn cmd_translate(args: &[String]) -> Result<(), String> {
    let options = Options::parse(args)?;
    let units_path = options.require("units")?;
    let out_path = options.require("out")?;
    let units = map::read_units(Path::new(&units_path))?;

    let mut existing: HashMap<String, String> = HashMap::new();
    if let Some(path) = options.get("existing") {
        for record in map::read_translations(Path::new(path))? {
            if record.status == "ok" {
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

    let mut records = Vec::with_capacity(units.len());
    let mut reused = 0;
    let mut translated = 0;
    let mut failed = 0;

    for (index, unit) in units.iter().enumerate() {
        if let Some(limit) = limit
            && index >= limit
        {
            break;
        }
        if let Some(translation) = existing.get(&unit.source) {
            reused += 1;
            records.push(TranslationRecord {
                id: unit.id.clone(),
                path: unit.path.clone(),
                kind: unit.kind.clone(),
                source: unit.source.clone(),
                translation: translation.clone(),
                status: "ok".to_string(),
            });
            continue;
        }
        match translate::translate_unit(translator.as_ref(), unit, max_chars) {
            Ok(translation) => {
                translated += 1;
                existing.insert(unit.source.clone(), translation.clone());
                records.push(TranslationRecord {
                    id: unit.id.clone(),
                    path: unit.path.clone(),
                    kind: unit.kind.clone(),
                    source: unit.source.clone(),
                    translation,
                    status: "ok".to_string(),
                });
            }
            Err(error) => {
                failed += 1;
                eprintln!("warning: {}: {error}", unit.path);
                records.push(TranslationRecord {
                    id: unit.id.clone(),
                    path: unit.path.clone(),
                    kind: unit.kind.clone(),
                    source: unit.source.clone(),
                    translation: unit.source.clone(),
                    status: "error".to_string(),
                });
            }
        }
    }

    map::write_translations(Path::new(&out_path), &records)?;
    println!("translated {translated}, reused {reused}, failed {failed} -> {out_path}");
    Ok(())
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

fn cmd_run(args: &[String]) -> Result<(), String> {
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
        crate_name.to_string(),
        "--edition".to_string(),
        edition.to_string(),
        "--crate-type".to_string(),
        "lib".to_string(),
        source.to_string(),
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
    cmd_translate(&translate_args)?;
    cmd_map(&[
        "--translations".to_string(),
        translations_path.display().to_string(),
        "--out".to_string(),
        map_path.display().to_string(),
    ])?;

    fs::create_dir_all(&html_dir).map_err(|error| format!("{}: {error}", html_dir.display()))?;
    let mut html_args = vec![
        "--crate-name".to_string(),
        crate_name.to_string(),
        "--edition".to_string(),
        edition.to_string(),
        "--crate-type".to_string(),
        "lib".to_string(),
        source.to_string(),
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
    Ok(())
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
  extract    (--json <rustdoc.json> | --json-dir <dir>) --out <units.jsonl>\n\
  translate  --units <units.jsonl> --out <translations.jsonl> [--backend mock|openai] [--existing <file>] [--limit N]\n\
  map        --translations <translations.jsonl> --out <map.json>\n\
  run        --rustdoc <rustdoc> --source <lib.rs> --crate-name <name> --out-dir <dir> [--backend mock|openai]\n\
  debug      --json <rustdoc.json> [--limit N]\n\n\
Backends:\n\
  mock       prefix each prose line with 【译】\n\
  openai     POST to an OpenAI-compatible /v1/chat/completions endpoint\n"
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
