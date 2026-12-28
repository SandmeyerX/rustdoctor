use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::extract::Unit;
use crate::project::{
    AutoRecord, AutoStatus, Manifest, ProjectUnit, absolute_path, auto_path_in,
    format_manual_conflict, manual_path_in, read_auto, read_manifest, read_project_units,
    scan_manual, select_active_crates, units_path_in, validate_auto_record, write_auto,
};
use crate::translate::{Translator, translate_unit};

const TRANSLATE_JOURNAL_FILE: &str = ".translate-journal.jsonl";
const WARNINGS_LIMIT: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTranslateOptions {
    pub crate_specs: Vec<String>,
    pub force: bool,
    pub limit: Option<usize>,
    pub max_chars: usize,
}

impl Default for ProjectTranslateOptions {
    fn default() -> Self {
        Self {
            crate_specs: Vec::new(),
            force: false,
            limit: None,
            max_chars: 6000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslateCrateSummary {
    pub crate_key: String,
    pub crate_name: String,
    pub version: String,
    pub units: usize,
    pub candidates: usize,
    pub translated: usize,
    pub failed: usize,
    pub reused_existing: usize,
    pub reused_source: usize,
    pub skipped_manual: usize,
    pub deferred_limit: usize,
    pub updated_records: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTranslateReport {
    pub crates: Vec<TranslateCrateSummary>,
    pub warnings: Vec<String>,
    pub model_calls: usize,
    pub translated: usize,
    pub failed: usize,
    pub reused_existing: usize,
    pub reused_source: usize,
    pub skipped_manual: usize,
    pub deferred_limit: usize,
    pub written: usize,
    pub interrupted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslateProgress {
    pub total: usize,
    pub processed: usize,
    pub crate_key: String,
    pub path: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct JournalEntry {
    crate_key: String,
    record: AutoRecord,
}

#[derive(Debug, Clone)]
struct CachedTranslation {
    translation: String,
    backend: String,
    priority: (bool, String, String),
}

struct LoadedCrate {
    key: String,
    units: Vec<ProjectUnit>,
    auto_records: BTreeMap<(String, String), AutoRecord>,
    manual_keys: HashSet<(String, String)>,
    summary: TranslateCrateSummary,
}

pub fn translate_project(
    project_dir: &Path,
    options: &ProjectTranslateOptions,
    backend: &str,
    translator: &dyn Translator,
) -> Result<ProjectTranslateReport, String> {
    let interrupted = AtomicBool::new(false);
    translate_project_with(
        project_dir,
        options,
        backend,
        translator,
        &interrupted,
        &mut |_| {},
    )
}

pub fn translate_project_with(
    project_dir: &Path,
    options: &ProjectTranslateOptions,
    backend: &str,
    translator: &dyn Translator,
    interrupted: &AtomicBool,
    on_progress: &mut dyn FnMut(&TranslateProgress),
) -> Result<ProjectTranslateReport, String> {
    if backend.trim().is_empty() {
        return Err("translation backend name must not be empty".to_string());
    }
    let project_dir = absolute_path(project_dir)?;
    let manifest = read_manifest(&project_dir)?;
    let selected_keys = select_active_crates(&manifest, &options.crate_specs)?;
    let mut warnings = recover_journal(&project_dir, &manifest)?;

    let mut manual_cache: BTreeMap<String, crate::project::ManualScan> = BTreeMap::new();
    let mut loaded: Vec<LoadedCrate> = Vec::with_capacity(selected_keys.len());
    for key in &selected_keys {
        let entry = manifest.crates.get(key).ok_or_else(|| {
            format!("internal error: selected crate {key} is missing from manifest")
        })?;
        let units_file = units_path_in(&project_dir, &manifest, entry)?;
        if !units_file.is_file() {
            return Err(format!(
                "crate {key}: missing {}; run `project sync` first",
                units_file.display()
            ));
        }
        let units = read_project_units(&units_file)
            .map_err(|error| format!("crate {key}: failed to read units: {error}"))?;
        let auto_file = auto_path_in(&project_dir, &manifest, entry)?;
        let auto = read_auto(&auto_file)
            .map_err(|error| format!("crate {key}: failed to read auto.jsonl: {error}"))?;
        let auto_records: BTreeMap<(String, String), AutoRecord> = auto
            .into_iter()
            .map(|record| ((record.item_id.clone(), record.source_hash.clone()), record))
            .collect();

        if !manual_cache.contains_key(&entry.crate_name) {
            let manual_file = manual_path_in(&project_dir, &manifest, &entry.crate_name)?;
            let scan = scan_manual(&manual_file)
                .map_err(|error| format!("crate {key}: invalid shared manual file: {error}"))?;
            if scan.conflicts > 0 {
                let first = scan
                    .conflict_details
                    .first()
                    .map(|conflict| format_manual_conflict(&manual_file, conflict))
                    .unwrap_or_else(|| {
                        format!(
                            "{} has {} conflicting duplicate record(s)",
                            manual_file.display(),
                            scan.conflicts
                        )
                    });
                let more = if scan.conflicts > 1 {
                    format!("; ... and {} more conflict(s)", scan.conflicts - 1)
                } else {
                    String::new()
                };
                warnings.push(format!(
                    "crate {}: shared manual file {} has {} conflicting duplicate record(s); keeping the first record and skipping conflicting duplicates: {first}{more}",
                    entry.crate_name,
                    manual_file.display(),
                    scan.conflicts
                ));
            }
            manual_cache.insert(entry.crate_name.clone(), scan);
        }
        let scan = manual_cache
            .get(&entry.crate_name)
            .ok_or_else(|| "internal error: manual cache entry missing".to_string())?;
        let manual_keys: HashSet<(String, String)> = scan
            .records
            .iter()
            .filter(|record| !record.translation.trim().is_empty())
            .map(|record| (record.item_id.clone(), record.source_hash.clone()))
            .collect();
        let units_len = units.len();
        loaded.push(LoadedCrate {
            key: key.clone(),
            units,
            auto_records,
            manual_keys,
            summary: TranslateCrateSummary {
                crate_key: key.clone(),
                crate_name: entry.crate_name.clone(),
                version: entry.version.clone(),
                units: units_len,
                candidates: 0,
                translated: 0,
                failed: 0,
                reused_existing: 0,
                reused_source: 0,
                skipped_manual: 0,
                deferred_limit: 0,
                updated_records: 0,
            },
        });
    }

    let root_key = manifest.root_crate_key.clone();
    let mut source_cache: BTreeMap<String, CachedTranslation> = BTreeMap::new();
    if !options.force {
        // Seed the run-wide source cache from every active crate, including
        // active crates excluded by a `--crate` filter, so pending entries can
        // reuse already translated sources without another model call.
        let active_keys = select_active_crates(&manifest, &[])?;
        for key in active_keys {
            if let Some(loaded_crate) = loaded.iter().find(|loaded| loaded.key == key) {
                seed_source_cache(
                    &key,
                    &root_key,
                    &loaded_crate.units,
                    &loaded_crate.auto_records,
                    &mut source_cache,
                );
                continue;
            }
            let Some(entry) = manifest.crates.get(&key) else {
                continue;
            };
            let Ok(units_file) = units_path_in(&project_dir, &manifest, entry) else {
                continue;
            };
            if !units_file.is_file() {
                continue;
            }
            let Ok(units) = read_project_units(&units_file) else {
                warnings.push(format!(
                    "crate {key}: skipped source-cache seeding because {} could not be read",
                    units_file.display()
                ));
                continue;
            };
            let Ok(auto_file) = auto_path_in(&project_dir, &manifest, entry) else {
                continue;
            };
            let Ok(auto) = read_auto(&auto_file) else {
                warnings.push(format!(
                    "crate {key}: skipped source-cache seeding because {} could not be read",
                    auto_file.display()
                ));
                continue;
            };
            let auto_records: BTreeMap<(String, String), AutoRecord> = auto
                .into_iter()
                .map(|record| ((record.item_id.clone(), record.source_hash.clone()), record))
                .collect();
            seed_source_cache(&key, &root_key, &units, &auto_records, &mut source_cache);
        }
    }

    let mut queue: Vec<(usize, usize)> = Vec::new();
    for (crate_index, loaded_crate) in loaded.iter_mut().enumerate() {
        for (unit_index, unit) in loaded_crate.units.iter().enumerate() {
            let key = (unit.item_id.clone(), unit.source_hash.clone());
            if loaded_crate.manual_keys.contains(&key) {
                loaded_crate.summary.skipped_manual += 1;
                continue;
            }
            if !options.force
                && loaded_crate.auto_records.get(&key).is_some_and(|record| {
                    record.status == AutoStatus::Ok && !record.translation.trim().is_empty()
                })
            {
                loaded_crate.summary.reused_existing += 1;
                continue;
            }
            loaded_crate.summary.candidates += 1;
            queue.push((crate_index, unit_index));
        }
    }

    queue.sort_by(|&(left_crate, left_unit), &(right_crate, right_unit)| {
        let left = &loaded[left_crate];
        let right = &loaded[right_crate];
        let left_unit = &left.units[left_unit];
        let right_unit = &right.units[right_unit];
        (left.key != root_key)
            .cmp(&(right.key != root_key))
            .then_with(|| left.key.cmp(&right.key))
            .then_with(|| left_unit.path.cmp(&right_unit.path))
            .then_with(|| left_unit.kind.cmp(&right_unit.kind))
            .then_with(|| left_unit.item_id.cmp(&right_unit.item_id))
    });

    let total = queue.len();
    on_progress(&TranslateProgress {
        total,
        processed: 0,
        crate_key: String::new(),
        path: String::new(),
    });

    let journal_path = project_dir.join(TRANSLATE_JOURNAL_FILE);
    let mut journal: Option<File> = None;
    let mut processed = 0usize;
    let mut model_calls = 0usize;
    let mut stopped_early = false;

    for &(crate_index, unit_index) in &queue {
        if interrupted.load(Ordering::SeqCst) {
            stopped_early = true;
            break;
        }
        let unit = loaded[crate_index].units[unit_index].clone();
        let crate_key = loaded[crate_index].key.clone();
        let key = (unit.item_id.clone(), unit.source_hash.clone());
        let cached = source_cache.get(&unit.source).cloned();

        if let Some(cached) = cached {
            let record = AutoRecord {
                item_id: unit.item_id.clone(),
                path: unit.path.clone(),
                kind: unit.kind.clone(),
                source_hash: unit.source_hash.clone(),
                translation: cached.translation,
                status: AutoStatus::Ok,
                backend: cached.backend,
                error: None,
            };
            append_journal(&mut journal, &journal_path, &crate_key, &record)?;
            loaded[crate_index].auto_records.insert(key, record);
            loaded[crate_index].summary.reused_source += 1;
            loaded[crate_index].summary.updated_records += 1;
            processed += 1;
            on_progress(&TranslateProgress {
                total,
                processed,
                crate_key,
                path: unit.path,
            });
            continue;
        }

        if options.limit.is_some_and(|limit| model_calls >= limit) {
            loaded[crate_index].summary.deferred_limit += 1;
            processed += 1;
            on_progress(&TranslateProgress {
                total,
                processed,
                crate_key,
                path: unit.path,
            });
            continue;
        }

        model_calls += 1;
        let legacy = legacy_unit(&unit);
        let result = translate_unit(translator, &legacy, options.max_chars).and_then(|value| {
            if value.trim().is_empty() {
                Err("empty translation from backend".to_string())
            } else {
                Ok(value)
            }
        });
        let record = match result {
            Ok(translation) => {
                if !unit.source.is_empty() {
                    let priority = (
                        crate_key != root_key,
                        crate_key.clone(),
                        unit.item_id.clone(),
                    );
                    source_cache.insert(
                        unit.source.clone(),
                        CachedTranslation {
                            translation: translation.clone(),
                            backend: backend.to_string(),
                            priority,
                        },
                    );
                }
                loaded[crate_index].summary.translated += 1;
                AutoRecord {
                    item_id: unit.item_id.clone(),
                    path: unit.path.clone(),
                    kind: unit.kind.clone(),
                    source_hash: unit.source_hash.clone(),
                    translation,
                    status: AutoStatus::Ok,
                    backend: backend.to_string(),
                    error: None,
                }
            }
            Err(error) => {
                loaded[crate_index].summary.failed += 1;
                AutoRecord {
                    item_id: unit.item_id.clone(),
                    path: unit.path.clone(),
                    kind: unit.kind.clone(),
                    source_hash: unit.source_hash.clone(),
                    translation: String::new(),
                    status: AutoStatus::Error,
                    backend: backend.to_string(),
                    error: Some(error),
                }
            }
        };
        append_journal(&mut journal, &journal_path, &crate_key, &record)?;
        loaded[crate_index].auto_records.insert(key, record);
        loaded[crate_index].summary.updated_records += 1;
        processed += 1;
        on_progress(&TranslateProgress {
            total,
            processed,
            crate_key,
            path: unit.path,
        });
    }

    drop(journal);

    for loaded_crate in &loaded {
        if loaded_crate.summary.updated_records == 0 {
            continue;
        }
        let entry = manifest
            .crates
            .get(&loaded_crate.key)
            .ok_or_else(|| format!("crate {} is missing from manifest", loaded_crate.key))?;
        let auto_file = auto_path_in(&project_dir, &manifest, entry)?;
        let records: Vec<AutoRecord> = loaded_crate.auto_records.values().cloned().collect();
        write_auto(&auto_file, &records).map_err(|error| {
            format!(
                "crate {}: failed to write {}: {error}",
                loaded_crate.key,
                auto_file.display()
            )
        })?;
    }
    match fs::remove_file(&journal_path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("{}: {error}", journal_path.display())),
    }

    let mut crates: Vec<TranslateCrateSummary> =
        loaded.into_iter().map(|entry| entry.summary).collect();
    crates.sort_by(|left, right| {
        (left.crate_key != manifest.root_crate_key)
            .cmp(&(right.crate_key != manifest.root_crate_key))
            .then_with(|| left.crate_key.cmp(&right.crate_key))
    });
    let translated = crates.iter().map(|entry| entry.translated).sum();
    let failed = crates.iter().map(|entry| entry.failed).sum();
    let reused_existing = crates.iter().map(|entry| entry.reused_existing).sum();
    let reused_source = crates.iter().map(|entry| entry.reused_source).sum();
    let skipped_manual = crates.iter().map(|entry| entry.skipped_manual).sum();
    let deferred_limit = crates.iter().map(|entry| entry.deferred_limit).sum();
    let written = crates.iter().map(|entry| entry.updated_records).sum();
    warnings.truncate(WARNINGS_LIMIT);

    Ok(ProjectTranslateReport {
        crates,
        warnings,
        model_calls,
        translated,
        failed,
        reused_existing,
        reused_source,
        skipped_manual,
        deferred_limit,
        written,
        interrupted: stopped_early,
    })
}

fn seed_source_cache(
    crate_key: &str,
    root_key: &str,
    units: &[ProjectUnit],
    auto_records: &BTreeMap<(String, String), AutoRecord>,
    source_cache: &mut BTreeMap<String, CachedTranslation>,
) {
    for unit in units {
        if unit.source.is_empty() {
            continue;
        }
        let key = (unit.item_id.clone(), unit.source_hash.clone());
        let Some(record) = auto_records.get(&key) else {
            continue;
        };
        if record.status != AutoStatus::Ok || record.translation.trim().is_empty() {
            continue;
        }
        let priority = (
            crate_key != root_key,
            crate_key.to_string(),
            unit.item_id.clone(),
        );
        let replace = source_cache
            .get(&unit.source)
            .is_none_or(|existing| priority < existing.priority);
        if replace {
            source_cache.insert(
                unit.source.clone(),
                CachedTranslation {
                    translation: record.translation.clone(),
                    backend: record.backend.clone(),
                    priority,
                },
            );
        }
    }
}

fn legacy_unit(unit: &ProjectUnit) -> Unit {
    Unit {
        id: unit.item_id.clone(),
        path: unit.path.clone(),
        kind: unit.kind.clone(),
        signature: unit.signature.clone(),
        source: unit.source.clone(),
        span: unit.span.clone(),
        crate_name: unit.crate_name.clone(),
        crate_version: Some(unit.crate_version.clone()),
    }
}

fn append_journal(
    journal: &mut Option<File>,
    path: &Path,
    crate_key: &str,
    record: &AutoRecord,
) -> Result<(), String> {
    if journal.is_none() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        *journal = Some(file);
    }
    let entry = JournalEntry {
        crate_key: crate_key.to_string(),
        record: record.clone(),
    };
    let mut line = serde_json::to_string(&entry)
        .map_err(|error| format!("failed to serialize translation journal: {error}"))?;
    line.push('\n');
    let file = journal
        .as_mut()
        .ok_or_else(|| "internal error: translate journal file was not opened".to_string())?;
    file.write_all(line.as_bytes())
        .map_err(|error| format!("{}: {error}", path.display()))?;
    file.flush()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    file.sync_data()
        .map_err(|error| format!("{}: {error}", path.display()))
}

fn recover_journal(project_dir: &Path, manifest: &Manifest) -> Result<Vec<String>, String> {
    let path = project_dir.join(TRANSLATE_JOURNAL_FILE);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let file = File::open(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let reader = BufReader::new(file);
    let mut grouped: BTreeMap<String, BTreeMap<(String, String), AutoRecord>> = BTreeMap::new();
    for (index, line) in reader.lines().enumerate() {
        let line = line.map_err(|error| format!("{}: {error}", path.display()))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let entry: JournalEntry = serde_json::from_str(trimmed).map_err(|error| {
            format!(
                "{}:{}: invalid translation journal: {error}",
                path.display(),
                index + 1
            )
        })?;
        if entry.crate_key.trim().is_empty() {
            return Err(format!(
                "{}:{}: translation journal entry has an empty crate_key",
                path.display(),
                index + 1
            ));
        }
        if !manifest.crates.contains_key(&entry.crate_key) {
            return Err(format!(
                "{}:{}: translation journal references unknown crate {}",
                path.display(),
                index + 1,
                entry.crate_key
            ));
        }
        validate_auto_record(&entry.record).map_err(|error| {
            format!(
                "{}:{}: invalid translation journal record: {error}",
                path.display(),
                index + 1
            )
        })?;
        grouped.entry(entry.crate_key).or_default().insert(
            (
                entry.record.item_id.clone(),
                entry.record.source_hash.clone(),
            ),
            entry.record,
        );
    }

    let mut prepared: Vec<(String, PathBuf, Vec<AutoRecord>, usize)> = Vec::new();
    for (key, updates) in grouped {
        let entry = manifest
            .crates
            .get(&key)
            .ok_or_else(|| format!("translation journal references unknown crate {key}"))?;
        let auto_file = auto_path_in(project_dir, &manifest, entry)?;
        let mut records: BTreeMap<(String, String), AutoRecord> = read_auto(&auto_file)
            .map_err(|error| {
                format!(
                    "crate {key}: failed to read {} while recovering journal: {error}",
                    auto_file.display()
                )
            })?
            .into_iter()
            .map(|record| ((record.item_id.clone(), record.source_hash.clone()), record))
            .collect();
        let recovered = updates.len();
        records.extend(updates);
        prepared.push((key, auto_file, records.into_values().collect(), recovered));
    }

    let mut warnings = Vec::new();
    for (key, auto_file, records, recovered) in prepared {
        write_auto(&auto_file, &records).map_err(|error| {
            format!(
                "crate {key}: failed to recover {recovered} record(s) from journal into {}: {error}",
                auto_file.display()
            )
        })?;
        warnings.push(format!(
            "crate {key}: recovered {recovered} completed translation record(s) from {}",
            path.display()
        ));
    }

    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("{}: {error}", path.display())),
    }
    Ok(warnings)
}
