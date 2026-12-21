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
    if let Some(dir) = params
        .builtin_docs
        .as_deref()
        .filter(|d| !d.trim().is_empty())
    {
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

#[derive(Debug, Default)]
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
            if record.status == "ok" && !record.translation.trim().is_empty() {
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

    let total = params
        .limit
        .map_or(units.len(), |limit| limit.min(units.len()));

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
            match doctor_core::translate::translate_unit(
                translator.as_ref(),
                unit,
                params.max_chars,
            ) {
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

#[derive(Clone, Debug)]
pub struct MapRow {
    pub status: String,
    pub path: String,
    pub source: String,
    pub translation: String,
}

#[derive(Debug)]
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use tempfile::TempDir;

    /// Real rustdoc JSON fixture, tracked at the repository root.
    const RYU_JSON: &[u8] = include_bytes!("../../samples/ryu.json");

    fn write_bytes(dir: &TempDir, name: &str, bytes: &[u8]) -> String {
        let path = dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        path.display().to_string()
    }

    fn temp_path(dir: &TempDir, name: &str) -> String {
        dir.path().join(name).display().to_string()
    }

    /// Writes a minimal units.jsonl; only the non-optional `Unit` fields are
    /// emitted (`span` and `crate_version` deserialize to `None`).
    fn write_units_jsonl(dir: &TempDir, name: &str, sources: &[(&str, &str)]) -> String {
        let path = dir.path().join(name);
        let mut file = fs::File::create(&path).unwrap();
        for (id, source) in sources {
            writeln!(
                file,
                r#"{{"id":"{id}","path":"crate::{id}","kind":"function","signature":"","source":"{source}","crate_name":"fixture"}}"#
            )
            .unwrap();
        }
        path.display().to_string()
    }

    /// Writes a translations.jsonl; rows are (source, translation, status).
    fn write_translations_jsonl(dir: &TempDir, name: &str, rows: &[(&str, &str, &str)]) -> String {
        let path = dir.path().join(name);
        let mut file = fs::File::create(&path).unwrap();
        for (index, (source, translation, status)) in rows.iter().enumerate() {
            writeln!(
                file,
                r#"{{"id":"t{index}","path":"crate::t{index}","kind":"function","source":"{source}","translation":"{translation}","status":"{status}"}}"#
            )
            .unwrap();
        }
        path.display().to_string()
    }

    fn translate_params(units: &str, out: &str) -> TranslateParams {
        TranslateParams {
            units: units.to_string(),
            out: out.to_string(),
            backend: "mock".to_string(),
            prefix: DEFAULT_PREFIX.to_string(),
            ..Default::default()
        }
    }

    // -- extract -------------------------------------------------------------

    #[test]
    fn extract_writes_units_from_json_file() {
        let dir = TempDir::new().unwrap();
        let json = write_bytes(&dir, "ryu.json", RYU_JSON);
        let out = temp_path(&dir, "units.jsonl");
        let lines = run_extract(&ExtractParams {
            json: Some(json),
            out: out.clone(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("extracted "), "got {:?}", lines[0]);
        assert!(lines[0].ends_with(&out));

        let units = read_units(Path::new(&out)).unwrap();
        assert!(!units.is_empty());
    }

    #[test]
    fn extract_is_deterministic() {
        let dir = TempDir::new().unwrap();
        let json = write_bytes(&dir, "ryu.json", RYU_JSON);
        let ids = |out: &str| -> Vec<String> {
            run_extract(&ExtractParams {
                json: Some(json.clone()),
                out: out.to_string(),
                ..Default::default()
            })
            .unwrap();
            read_units(Path::new(out))
                .unwrap()
                .into_iter()
                .map(|unit| unit.id)
                .collect()
        };
        assert_eq!(
            ids(&temp_path(&dir, "a.jsonl")),
            ids(&temp_path(&dir, "b.jsonl"))
        );
    }

    #[test]
    fn extract_dir_deduplicates_by_id() {
        let dir = TempDir::new().unwrap();
        write_bytes(&dir, "a.json", RYU_JSON);
        write_bytes(&dir, "b.json", RYU_JSON);

        let single_out = temp_path(&dir, "single.jsonl");
        run_extract(&ExtractParams {
            json: Some(dir.path().join("a.json").display().to_string()),
            out: single_out.clone(),
            ..Default::default()
        })
        .unwrap();
        let single_count = read_units(Path::new(&single_out)).unwrap().len();

        let merged_out = temp_path(&dir, "merged.jsonl");
        let lines = run_extract(&ExtractParams {
            json_dir: Some(dir.path().display().to_string()),
            out: merged_out.clone(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            lines[0],
            format!("merged 2 JSON files, {single_count} unique units")
        );
        assert_eq!(
            read_units(Path::new(&merged_out)).unwrap().len(),
            single_count
        );
    }

    #[test]
    fn extract_validates_required_inputs() {
        let dir = TempDir::new().unwrap();
        let out = temp_path(&dir, "units.jsonl");

        let error = run_extract(&ExtractParams {
            out: out.clone(),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(error, "missing --json or --json-dir");

        let error = run_extract(&ExtractParams {
            json: Some("x.json".into()),
            json_dir: Some(dir.path().display().to_string()),
            out: out.clone(),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(error, "use either --json or --json-dir");

        let error = run_extract(&ExtractParams {
            json: Some("x.json".into()),
            out: "   ".into(),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(error, "missing --out");

        let error = run_extract(&ExtractParams {
            json: Some("no/such/file.json".into()),
            out,
            ..Default::default()
        })
        .unwrap_err();
        assert!(error.contains("no/such/file.json"), "got {error}");
    }

    // -- translate -----------------------------------------------------------

    #[test]
    fn load_reusable_only_takes_ok_records() {
        let dir = TempDir::new().unwrap();
        let path = write_translations_jsonl(
            &dir,
            "existing.jsonl",
            &[
                ("s1", "t1", "ok"),
                ("s2", "t2", "error"),
                ("s3", "t3", "ok"),
            ],
        );
        let map = load_reusable(Some(&path)).unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(map.get("s1").map(String::as_str), Some("t1"));
        assert_eq!(map.get("s3").map(String::as_str), Some("t3"));
        assert!(!map.contains_key("s2"));

        assert!(load_reusable(None).unwrap().is_empty());
        assert!(load_reusable(Some("   ")).unwrap().is_empty());
    }

    #[test]
    fn build_translator_selects_backend() {
        // `Box<dyn Translator>` is not `Debug`, so use `err()` rather than
        // `unwrap_err()`.
        let error = build_translator(&TranslateParams {
            backend: "nope".into(),
            ..Default::default()
        })
        .err()
        .expect("unknown backend must fail");
        assert_eq!(error, "unknown backend: nope");

        // Construction never touches the network.
        for backend in ["mock", "openai", "hy2-mt"] {
            build_translator(&TranslateParams {
                backend: backend.into(),
                ..Default::default()
            })
            .unwrap();
        }
    }

    #[test]
    fn translate_mock_writes_ok_records() {
        let dir = TempDir::new().unwrap();
        let units = write_units_jsonl(
            &dir,
            "units.jsonl",
            &[
                ("u1", "This is sample doc one."),
                ("u2", "This is sample doc two."),
                ("u3", "This is sample doc three."),
            ],
        );
        let out = temp_path(&dir, "out.jsonl");
        let params = translate_params(&units, &out);

        let cancel = AtomicBool::new(false);
        let outcome = run_translate(&params, &mut |_, _, _| {}, &cancel).unwrap();
        assert_eq!(
            outcome.message,
            format!("translated 3, reused 0, failed 0 -> {out}")
        );
        assert!(!outcome.interrupted);

        let records = read_translations(Path::new(&out)).unwrap();
        assert_eq!(records.len(), 3);
        assert!(records.iter().all(|record| record.status == "ok"));
        // MockTranslator prefixes every translatable line.
        assert!(
            records
                .iter()
                .all(|record| record.translation.starts_with(DEFAULT_PREFIX))
        );
    }

    #[test]
    fn translate_respects_limit() {
        let dir = TempDir::new().unwrap();
        let units = write_units_jsonl(
            &dir,
            "units.jsonl",
            &[("u1", "doc one."), ("u2", "doc two."), ("u3", "doc three.")],
        );
        let out = temp_path(&dir, "out.jsonl");
        let params = TranslateParams {
            limit: Some(2),
            ..translate_params(&units, &out)
        };

        let cancel = AtomicBool::new(false);
        let outcome = run_translate(&params, &mut |_, _, _| {}, &cancel).unwrap();
        assert_eq!(
            outcome.message,
            format!("translated 2, reused 0, failed 0 -> {out}")
        );
        assert_eq!(read_translations(Path::new(&out)).unwrap().len(), 2);
    }

    #[test]
    fn translate_reuses_existing_ok_records() {
        let dir = TempDir::new().unwrap();
        let units = write_units_jsonl(
            &dir,
            "units.jsonl",
            &[("u1", "doc one."), ("u2", "doc two.")],
        );
        let existing = write_translations_jsonl(
            &dir,
            "existing.jsonl",
            &[("doc one.", "REUSED", "ok"), ("stale", "OLD", "error")],
        );
        let out = temp_path(&dir, "out.jsonl");
        let params = TranslateParams {
            existing: Some(existing),
            ..translate_params(&units, &out)
        };

        let cancel = AtomicBool::new(false);
        let outcome = run_translate(&params, &mut |_, _, _| {}, &cancel).unwrap();
        assert_eq!(
            outcome.message,
            format!("translated 1, reused 1, failed 0 -> {out}")
        );

        let records = read_translations(Path::new(&out)).unwrap();
        assert_eq!(records.len(), 2);
        let reused = records.iter().find(|r| r.source == "doc one.").unwrap();
        assert_eq!(reused.translation, "REUSED");
    }

    #[test]
    fn translate_cancel_stops_at_item_boundary_and_flushes() {
        let dir = TempDir::new().unwrap();
        let units = write_units_jsonl(
            &dir,
            "units.jsonl",
            &[("u1", "doc one."), ("u2", "doc two."), ("u3", "doc three.")],
        );
        let out = temp_path(&dir, "out.jsonl");
        let params = translate_params(&units, &out);

        // Cancel as soon as the first record is written: the next item must be
        // skipped and the completed record already on disk.
        let cancel = AtomicBool::new(false);
        let flag = &cancel;
        let mut progress = |done: usize, _total: usize, _path: &str| {
            if done >= 1 {
                flag.store(true, Ordering::SeqCst);
            }
        };
        let outcome = run_translate(&params, &mut progress, &cancel).unwrap();
        assert_eq!(
            outcome.message,
            format!("interrupted; saved 1 translation records -> {out}")
        );
        assert!(outcome.interrupted);
        assert_eq!(read_translations(Path::new(&out)).unwrap().len(), 1);
    }

    #[test]
    fn translate_validates_required_inputs() {
        let dir = TempDir::new().unwrap();
        let out = temp_path(&dir, "out.jsonl");

        let error = run_translate(
            &TranslateParams {
                out: out.clone(),
                ..Default::default()
            },
            &mut |_, _, _| {},
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert_eq!(error, "missing --units");

        let error = run_translate(
            &TranslateParams {
                units: "units.jsonl".into(),
                out: "  ".into(),
                ..Default::default()
            },
            &mut |_, _, _| {},
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert_eq!(error, "missing --out");
    }

    // -- map ------------------------------------------------------------------

    #[test]
    fn map_writes_and_previews() {
        let dir = TempDir::new().unwrap();
        let translations = write_translations_jsonl(
            &dir,
            "translations.jsonl",
            &[
                ("s1", "t1", "ok"),
                ("s2", "t2", "ok"),
                ("s3", "t3", "error"),
                ("s4", "t4", "ok"),
            ],
        );
        let out = temp_path(&dir, "map.json");
        let outcome = run_map(&MapParams {
            translations: translations.clone(),
            out: out.clone(),
            preview_limit: 2,
        })
        .unwrap();
        // `write_map` only counts ok records; the preview shows all records.
        assert_eq!(outcome.message, format!("wrote 3 entries -> {out}"));
        assert_eq!(outcome.preview.len(), 2);
        assert_eq!(outcome.preview[0].source, "s1");
        assert_eq!(outcome.preview[0].status, "ok");
        assert_eq!(outcome.preview[1].source, "s2");

        // A preview limit above the record count keeps everything.
        let outcome = run_map(&MapParams {
            translations,
            out: temp_path(&dir, "map2.json"),
            preview_limit: 50,
        })
        .unwrap();
        assert_eq!(outcome.preview.len(), 4);
    }

    #[test]
    fn map_validates_required_inputs() {
        let error = run_map(&MapParams {
            translations: "  ".into(),
            out: "map.json".into(),
            preview_limit: 50,
        })
        .unwrap_err();
        assert_eq!(error, "missing --translations");

        let error = run_map(&MapParams {
            translations: "t.jsonl".into(),
            out: String::new(),
            preview_limit: 50,
        })
        .unwrap_err();
        assert_eq!(error, "missing --out");
    }
}
