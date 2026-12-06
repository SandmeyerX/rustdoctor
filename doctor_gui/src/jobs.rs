//! Pure job functions mirroring `doctor_cli` behavior line for line.
//!
//! These run on worker threads; they never touch gpui state so they can also
//! be unit tested and cross-checked against the CLI binary byte-for-byte.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use doctor_core::map::{
    TranslationRecord, TranslationsWriter, read_translations, read_units, write_map, write_units,
};
use doctor_core::translate::{HyMT2Translator, MockTranslator, OpenAiTranslator, Translator};
use doctor_core::{builtin_docs, extract};

/// CLI defaults replicated from `doctor_cli/src/main.rs`.
pub const DEFAULT_PREFIX: &str = "【译】";
pub const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:8080/v1/chat/completions";
pub const DEFAULT_MODEL: &str = "local";
pub const DEFAULT_TEMPERATURE: f32 = 0.2;
pub const DEFAULT_MAX_TOKENS: u32 = 4096;
pub const DEFAULT_MAX_CHARS: usize = 6000;

fn load_json(path: &str) -> Result<rustdoc_types::Crate, String> {
    let data = fs::read(path).map_err(|error| format!("{path}: {error}"))?;
    serde_json::from_slice(&data).map_err(|error| format!("{path}: {error}"))
}

// ---------------------------------------------------------------------------
// extract
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct ExtractParams {
    /// rustdoc JSON file (`--json`).
    pub json: Option<String>,
    /// directory of rustdoc JSON files (`--json-dir`).
    pub json_dir: Option<String>,
    /// output units.jsonl (`--out`, required).
    pub out: String,
    /// core/src directory containing `keyword_docs.rs` and `attribute_docs.rs`.
    pub builtin_docs: Option<String>,
}

fn extract_dir(dir: &Path) -> Result<(Vec<extract::Unit>, usize), String> {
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
    Ok((units, json_paths.len()))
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

/// Runs the extract pipeline; returns the CLI console lines in order.
pub fn run_extract(params: &ExtractParams) -> Result<Vec<String>, String> {
    if params.out.trim().is_empty() {
        return Err("missing --out".to_string());
    }
    let mut lines: Vec<String> = Vec::new();
    let mut units = match (params.json.as_deref(), params.json_dir.as_deref()) {
        (Some(_), Some(_)) => return Err("use either --json or --json-dir".to_string()),
        (None, None) => return Err("missing --json or --json-dir".to_string()),
        (Some(json), None) => extract::extract(&load_json(json)?),
        (None, Some(dir)) => {
            let (units, file_count) = extract_dir(Path::new(dir))?;
            lines.push(format!(
                "merged {file_count} JSON files, {} unique units",
                units.len()
            ));
            units
        }
    };

    let mut builtin = 0;
    if let Some(dir) = params.builtin_docs.as_deref().filter(|d| !d.trim().is_empty()) {
        let extra = builtin_docs::extract(Path::new(dir))?;
        builtin = extra.len();
        merge_units(&mut units, extra);
    }
    write_units(Path::new(&params.out), &units)?;

    if builtin > 0 {
        lines.push(format!(
            "extracted {} translation units ({builtin} builtin docs) -> {}",
            units.len(),
            params.out
        ));
    } else {
        lines.push(format!(
            "extracted {} translation units -> {}",
            units.len(),
            params.out
        ));
    }
    Ok(lines)
}

// ---------------------------------------------------------------------------
// translate
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct TranslateParams {
    /// input units.jsonl (`--units`, required).
    pub units: String,
    /// output translations.jsonl (`--out`, required).
    pub out: String,
    /// previous translations to reuse (`--existing`).
    pub existing: Option<String>,
    /// "mock" | "openai" | "hy2-mt".
    pub backend: String,
    pub prefix: String,
    pub endpoint: String,
    pub model: String,
    /// `None` falls back to the `OPENAI_API_KEY` environment variable.
    pub api_key: Option<String>,
    pub temperature: f32,
    pub max_tokens: u32,
    pub max_chars: usize,
    /// optional item cap (`--limit`).
    pub limit: Option<usize>,
}

#[derive(Default)]
pub struct TranslateOutcome {
    /// CLI summary line: "translated T, reused R, failed F -> out" or the
    /// interrupted variant.
    pub message: String,
    /// per-item failure warnings ("path: error"), capped by the caller.
    pub warnings: Vec<String>,
    // Progress mirror of the run; kept for callers that need exact counts
    // (the panel tracks these live via its snapshot instead).
    #[allow(dead_code)]
    pub written: usize,
    #[allow(dead_code)]
    pub total: usize,
    #[allow(dead_code)]
    pub interrupted: bool,
}

/// Loads reusable translations from a previous run (`--existing`). Only
/// records with status "ok" are reused, mirroring the CLI.
fn load_reusable(existing_path: Option<&str>) -> Result<HashMap<String, String>, String> {
    let mut existing = HashMap::new();
    if let Some(path) = existing_path.filter(|p| !p.trim().is_empty()) {
        for record in read_translations(Path::new(path))? {
            if record.status == "ok" {
                existing.insert(record.source, record.translation);
            }
        }
    }
    Ok(existing)
}

/// Builds the translator selected by `--backend`. An empty api-key falls back
/// to the `OPENAI_API_KEY` environment variable, mirroring the CLI.
fn build_translator(params: &TranslateParams) -> Result<Box<dyn Translator>, String> {
    let api_key = || {
        params
            .api_key
            .clone()
            .or_else(|| env::var("OPENAI_API_KEY").ok())
    };
    match params.backend.as_str() {
        "mock" => Ok(Box::new(MockTranslator {
            prefix: params.prefix.clone(),
        })),
        "openai" => Ok(Box::new(OpenAiTranslator {
            endpoint: params.endpoint.clone(),
            model: params.model.clone(),
            api_key: api_key(),
            temperature: params.temperature,
            max_tokens: params.max_tokens,
        })),
        "hy2-mt" => Ok(Box::new(HyMT2Translator {
            endpoint: params.endpoint.clone(),
            api_key: api_key(),
        })),
        other => Err(format!("unknown backend: {other}")),
    }
}

/// Runs the translate pipeline. `progress` receives (done, total, current
/// path) after each completed item; `cancel` stops at an item boundary like
/// CLI Ctrl+C, flushing completed records before returning.
pub fn run_translate(
    params: &TranslateParams,
    progress: &mut dyn FnMut(usize, usize, &str),
    cancel: &AtomicBool,
) -> Result<TranslateOutcome, String> {
    if params.units.trim().is_empty() {
        return Err("missing --units".to_string());
    }
    if params.out.trim().is_empty() {
        return Err("missing --out".to_string());
    }
    let units = read_units(Path::new(&params.units))?;
    let mut existing = load_reusable(params.existing.as_deref())?;
    let translator = build_translator(params)?;

    let total = params.limit.map_or(units.len(), |limit| limit.min(units.len()));

    let mut output = TranslationsWriter::create(Path::new(&params.out))?;
    let mut reused = 0;
    let mut translated = 0;
    let mut failed = 0;
    let mut written = 0;
    let mut warnings: Vec<String> = Vec::new();

    for unit in units.iter().take(total) {
        if cancel.load(Ordering::SeqCst) {
            break;
        }
        progress(written, total, &unit.path);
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
            match doctor_core::translate::translate_unit(translator.as_ref(), unit, params.max_chars) {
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
                    if warnings.len() < 20 {
                        warnings.push(format!("{}: {error}", unit.path));
                    }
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
        progress(written, total, &unit.path);
    }

    output.flush()?;

    let interrupted = cancel.load(Ordering::SeqCst) && written < total;
    if interrupted {
        return Ok(TranslateOutcome {
            message: format!(
                "interrupted; saved {written} translation records -> {}",
                params.out
            ),
            warnings,
            written,
            total,
            interrupted: true,
        });
    }

    Ok(TranslateOutcome {
        message: format!(
            "translated {translated}, reused {reused}, failed {failed} -> {}",
            params.out
        ),
        warnings,
        written,
        total,
        interrupted: false,
    })
}

// ---------------------------------------------------------------------------
// map
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct MapParams {
    /// input translations.jsonl (`--translations`, required).
    pub translations: String,
    /// output map.json (`--out`, required).
    pub out: String,
    /// how many records to keep for the UI preview.
    pub preview_limit: usize,
}

#[derive(Clone)]
pub struct MapRow {
    pub status: String,
    pub path: String,
    pub source: String,
    pub translation: String,
}

pub struct MapOutcome {
    /// CLI summary line "wrote N entries -> out".
    pub message: String,
    /// first `preview_limit` records of the written file.
    pub preview: Vec<MapRow>,
}

pub fn run_map(params: &MapParams) -> Result<MapOutcome, String> {
    if params.translations.trim().is_empty() {
        return Err("missing --translations".to_string());
    }
    if params.out.trim().is_empty() {
        return Err("missing --out".to_string());
    }
    let records = read_translations(Path::new(&params.translations))?;
    let count = write_map(Path::new(&params.out), &records)?;
    let preview = records
        .iter()
        .take(params.preview_limit)
        .map(|record| MapRow {
            status: record.status.clone(),
            path: record.path.clone(),
            source: record.source.clone(),
            translation: record.translation.clone(),
        })
        .collect();
    Ok(MapOutcome {
        message: format!("wrote {count} entries -> {}", params.out),
        preview,
    })
}
