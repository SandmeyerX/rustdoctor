use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::project::{
    AutoRecord, AutoStatus, ManualRecord, ProjectUnit, absolute_path, auto_path_in,
    format_manual_conflict, manual_path_in, path_to_stored, read_auto, read_manifest, read_manual,
    read_project_units, scan_manual, select_active_crates, units_path_in,
    validate_source_hash_format, write_manual,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewState {
    Active,
    Stale,
    Obsolete,
    Conflict,
    Pending,
    Error,
    All,
}

impl ReviewState {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim() {
            "active" => Ok(Self::Active),
            "stale" => Ok(Self::Stale),
            "obsolete" => Ok(Self::Obsolete),
            "conflict" => Ok(Self::Conflict),
            "pending" => Ok(Self::Pending),
            "error" => Ok(Self::Error),
            "all" => Ok(Self::All),
            other => Err(format!(
                "invalid --state value: {other} (expected active|stale|obsolete|conflict|pending|error|all)"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Stale => "stale",
            Self::Obsolete => "obsolete",
            Self::Conflict => "conflict",
            Self::Pending => "pending",
            Self::Error => "error",
            Self::All => "all",
        }
    }

    pub fn matches(self, entry_state: Self) -> bool {
        self == Self::All || self == entry_state
    }

    fn sort_order(self) -> u8 {
        match self {
            Self::Active => 0,
            Self::Stale => 1,
            Self::Obsolete => 2,
            Self::Conflict => 3,
            Self::Pending => 4,
            Self::Error => 5,
            Self::All => 6,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReviewCounts {
    pub active: usize,
    pub stale: usize,
    pub obsolete: usize,
    pub conflict: usize,
    pub pending: usize,
    pub error: usize,
    pub total: usize,
}

impl ReviewCounts {
    fn add(&mut self, state: ReviewState) {
        match state {
            ReviewState::Active => self.active += 1,
            ReviewState::Stale => self.stale += 1,
            ReviewState::Obsolete => self.obsolete += 1,
            ReviewState::Conflict => self.conflict += 1,
            ReviewState::Pending => self.pending += 1,
            ReviewState::Error => self.error += 1,
            ReviewState::All => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewEntry {
    pub state: ReviewState,
    pub crate_key: String,
    pub crate_name: String,
    pub item_id: String,
    pub path: String,
    pub kind: String,
    pub source_hash: String,
    pub source: String,
    pub translation: Option<String>,
    pub note: Option<String>,
    pub error: Option<String>,
    pub backend: Option<String>,
    pub accepted_translation: Option<String>,
    pub line: Option<usize>,
    pub accepted_line: Option<usize>,
    pub manual_file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewListOptions {
    pub crate_spec: Option<String>,
    pub state: ReviewState,
}

impl Default for ReviewListOptions {
    fn default() -> Self {
        Self {
            crate_spec: None,
            state: ReviewState::All,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewListReport {
    pub project_dir: String,
    pub state: ReviewState,
    pub crates: Vec<String>,
    pub counts: ReviewCounts,
    pub matched_entries: usize,
    pub entries: Vec<ReviewEntry>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewTranslationInput {
    Translation(String),
    AcceptAuto,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewSetOptions {
    pub crate_spec: String,
    pub item: String,
    pub kind: Option<String>,
    pub input: ReviewTranslationInput,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewSetReport {
    pub crate_key: String,
    pub crate_name: String,
    pub manual_path: PathBuf,
    pub record: ManualRecord,
    pub updated: bool,
    pub previous: Option<ManualRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewClearOptions {
    pub crate_spec: String,
    pub item: String,
    pub kind: Option<String>,
    pub source_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewClearReport {
    pub crate_key: String,
    pub crate_name: String,
    pub manual_path: PathBuf,
    pub removed: ManualRecord,
    pub remaining: usize,
}

fn ensure_single_crate(
    manifest: &crate::project::Manifest,
    selector: &str,
) -> Result<String, String> {
    let keys = select_active_crates(manifest, &[selector.to_string()])?;
    if keys.len() != 1 {
        return Err(format!(
            "crate selector {selector:?} must resolve to exactly one active crate; matched: {}",
            keys.join(", ")
        ));
    }
    Ok(keys[0].clone())
}

fn require_units(
    project_dir: &Path,
    manifest: &crate::project::Manifest,
    crate_key: &str,
    entry: &crate::project::CrateEntry,
) -> Result<Vec<ProjectUnit>, String> {
    let units_file = units_path_in(project_dir, manifest, entry)?;
    if !units_file.is_file() {
        return Err(format!(
            "crate {crate_key}: missing {}; run `project sync` first",
            units_file.display()
        ));
    }
    read_project_units(&units_file).map_err(|error| format!("crate {crate_key}: {error}"))
}

fn locate_review_unit<'a>(
    units: &'a [ProjectUnit],
    item: &str,
    kind: Option<&str>,
) -> Result<&'a ProjectUnit, String> {
    if item.trim().is_empty() {
        return Err("--item must not be empty".to_string());
    }
    let kind = match kind {
        Some(value) if value.trim().is_empty() => {
            return Err("--kind must not be empty".to_string());
        }
        Some(value) => Some(value.trim()),
        None => None,
    };

    if let Some(unit) = units.iter().find(|unit| unit.item_id == item) {
        if let Some(requested) = kind
            && unit.kind != requested
        {
            return Err(format!(
                "item_id {item} is a {} at {}; --kind {requested} does not match (omit --kind or use the matching item_id)",
                unit.kind, unit.path
            ));
        }
        return Ok(unit);
    }

    let path_matches: Vec<&ProjectUnit> = units.iter().filter(|unit| unit.path == item).collect();
    if path_matches.is_empty() {
        return Err(format!(
            "unknown --item {item:?}: no current unit has that item_id or path in this crate; run `project review list` or inspect the crate's units.jsonl"
        ));
    }

    let filtered: Vec<&ProjectUnit> = path_matches
        .iter()
        .copied()
        .filter(|unit| kind.is_none_or(|requested| unit.kind == requested))
        .collect();
    if filtered.is_empty() {
        let mut kinds: Vec<&str> = path_matches.iter().map(|unit| unit.kind.as_str()).collect();
        kinds.sort_unstable();
        kinds.dedup();
        return Err(format!(
            "no unit at path {item:?} has kind {}; available kinds: {} (use --kind or pass an item_id)",
            kind.unwrap_or("-"),
            kinds.join(", ")
        ));
    }
    if filtered.len() > 1 {
        let mut candidates: Vec<String> = filtered
            .iter()
            .map(|unit| format!("kind={} item_id={}", unit.kind, unit.item_id))
            .collect();
        candidates.sort();
        let hint = if kind.is_some() {
            "pass an item_id with --item".to_string()
        } else {
            "add --kind <kind> or pass an item_id with --item".to_string()
        };
        return Err(format!(
            "--item {item:?} matches {} units in this crate; {hint}; candidates: {}",
            filtered.len(),
            candidates.join(", ")
        ));
    }
    Ok(filtered[0])
}

fn manual_scan_warning(
    crate_name: &str,
    manual_file: &Path,
    scan: &crate::project::ManualScan,
) -> String {
    let details: Vec<String> = scan
        .conflict_details
        .iter()
        .take(3)
        .map(|conflict| format_manual_conflict(manual_file, conflict))
        .collect();
    let more = if scan.conflicts > details.len() {
        format!(
            "; ... and {} more conflict(s)",
            scan.conflicts - details.len()
        )
    } else {
        String::new()
    };
    format!(
        "crate {crate_name}: shared manual file {} has {} conflicting duplicate record(s): {}{more}",
        manual_file.display(),
        scan.conflicts,
        details.join("; ")
    )
}

pub fn review_list(
    project_dir: &Path,
    options: &ReviewListOptions,
) -> Result<ReviewListReport, String> {
    let project_dir = absolute_path(project_dir)?;
    let manifest = read_manifest(&project_dir)?;
    let selectors: Vec<String> = options.crate_spec.iter().cloned().collect();
    let selected_keys = select_active_crates(&manifest, &selectors)?;

    let mut manual_cache: HashMap<String, (PathBuf, crate::project::ManualScan)> = HashMap::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut all_entries: Vec<ReviewEntry> = Vec::new();
    let mut counts = ReviewCounts::default();

    for key in &selected_keys {
        let entry = manifest.crates.get(key).ok_or_else(|| {
            format!("internal error: active crate {key} is missing from manifest")
        })?;
        let units = require_units(&project_dir, &manifest, key, entry)?;
        let auto_file = auto_path_in(&project_dir, &manifest, entry)?;
        let auto = read_auto(&auto_file).map_err(|error| format!("crate {key}: {error}"))?;

        if !manual_cache.contains_key(&entry.crate_name) {
            let manual_file = manual_path_in(&project_dir, &manifest, &entry.crate_name)?;
            let scan = scan_manual(&manual_file)
                .map_err(|error| format!("crate {key}: invalid shared manual file: {error}"))?;
            if scan.conflicts > 0 {
                warnings.push(manual_scan_warning(&entry.crate_name, &manual_file, &scan));
            }
            manual_cache.insert(entry.crate_name.clone(), (manual_file, scan));
        }
        let (manual_file, scan) = manual_cache
            .get(&entry.crate_name)
            .ok_or_else(|| "internal error: manual scan missing".to_string())?;
        let manual_file_text = path_to_stored(manual_file);

        let unit_keys: HashSet<(&str, &str)> = units
            .iter()
            .map(|unit| (unit.item_id.as_str(), unit.source_hash.as_str()))
            .collect();
        let unit_item_ids: HashSet<&str> = units.iter().map(|unit| unit.item_id.as_str()).collect();
        let mut active_manual_keys: HashSet<(&str, &str)> = HashSet::new();
        let mut crate_entries: Vec<ReviewEntry> = Vec::new();

        for record in &scan.records {
            let record_key = (record.item_id.as_str(), record.source_hash.as_str());
            let state = if unit_keys.contains(&record_key) {
                active_manual_keys.insert(record_key);
                ReviewState::Active
            } else if unit_item_ids.contains(record.item_id.as_str()) {
                ReviewState::Stale
            } else {
                ReviewState::Obsolete
            };
            counts.add(state);
            crate_entries.push(ReviewEntry {
                state,
                crate_key: key.clone(),
                crate_name: entry.crate_name.clone(),
                item_id: record.item_id.clone(),
                path: record.path.clone(),
                kind: record.kind.clone(),
                source_hash: record.source_hash.clone(),
                source: record.source.clone(),
                translation: Some(record.translation.clone()),
                note: record.note.clone(),
                error: None,
                backend: None,
                accepted_translation: None,
                line: None,
                accepted_line: None,
                manual_file: Some(manual_file_text.clone()),
            });
        }

        for conflict in &scan.conflict_details {
            counts.add(ReviewState::Conflict);
            crate_entries.push(ReviewEntry {
                state: ReviewState::Conflict,
                crate_key: key.clone(),
                crate_name: entry.crate_name.clone(),
                item_id: conflict.item_id.clone(),
                path: conflict.path.clone(),
                kind: conflict.kind.clone(),
                source_hash: conflict.source_hash.clone(),
                source: conflict.source.clone(),
                translation: Some(conflict.translation.clone()),
                note: conflict.note.clone(),
                error: None,
                backend: None,
                accepted_translation: Some(conflict.accepted_translation.clone()),
                line: Some(conflict.line),
                accepted_line: Some(conflict.accepted_line),
                manual_file: Some(manual_file_text.clone()),
            });
        }

        let auto_map: HashMap<(&str, &str), &AutoRecord> = auto
            .iter()
            .map(|record| {
                (
                    (record.item_id.as_str(), record.source_hash.as_str()),
                    record,
                )
            })
            .collect();
        for unit in &units {
            let unit_key = (unit.item_id.as_str(), unit.source_hash.as_str());
            if active_manual_keys.contains(&unit_key) {
                continue;
            }
            let auto_record = auto_map.get(&unit_key);
            let has_auto_ok = auto_record.is_some_and(|record| {
                record.status == AutoStatus::Ok && !record.translation.trim().is_empty()
            });
            if has_auto_ok {
                continue;
            }
            let (state, error, backend) = match auto_record {
                Some(record) if record.status == AutoStatus::Error => (
                    ReviewState::Error,
                    record.error.clone(),
                    Some(record.backend.clone()),
                ),
                _ => (ReviewState::Pending, None, None),
            };
            counts.add(state);
            crate_entries.push(ReviewEntry {
                state,
                crate_key: key.clone(),
                crate_name: entry.crate_name.clone(),
                item_id: unit.item_id.clone(),
                path: unit.path.clone(),
                kind: unit.kind.clone(),
                source_hash: unit.source_hash.clone(),
                source: unit.source.clone(),
                translation: None,
                note: None,
                error,
                backend,
                accepted_translation: None,
                line: None,
                accepted_line: None,
                manual_file: None,
            });
        }

        crate_entries.sort_by(|left, right| {
            left.state
                .sort_order()
                .cmp(&right.state.sort_order())
                .then_with(|| left.path.cmp(&right.path))
                .then_with(|| left.kind.cmp(&right.kind))
                .then_with(|| left.item_id.cmp(&right.item_id))
                .then_with(|| left.source_hash.cmp(&right.source_hash))
                .then_with(|| left.line.cmp(&right.line))
        });
        all_entries.extend(crate_entries);
    }

    counts.total = all_entries.len();
    let matched_entries = all_entries
        .iter()
        .filter(|entry| options.state.matches(entry.state))
        .count();
    let entries: Vec<ReviewEntry> = all_entries
        .into_iter()
        .filter(|entry| options.state.matches(entry.state))
        .collect();

    Ok(ReviewListReport {
        project_dir: path_to_stored(&project_dir),
        state: options.state,
        crates: selected_keys,
        counts,
        matched_entries,
        entries,
        warnings,
    })
}

pub fn review_set(
    project_dir: &Path,
    options: &ReviewSetOptions,
) -> Result<ReviewSetReport, String> {
    let project_dir = absolute_path(project_dir)?;
    let manifest = read_manifest(&project_dir)?;
    let crate_key = ensure_single_crate(&manifest, &options.crate_spec)?;
    let entry = manifest
        .crates
        .get(&crate_key)
        .ok_or_else(|| format!("internal error: crate {crate_key} is missing from manifest"))?;
    let units = require_units(&project_dir, &manifest, &crate_key, entry)?;
    let unit = locate_review_unit(&units, &options.item, options.kind.as_deref())?;

    let translation = match &options.input {
        ReviewTranslationInput::Translation(text) => {
            if text.trim().is_empty() {
                return Err(format!(
                    "refusing to store a blank manual translation for {} [{}] (item_id {}); provide non-whitespace text",
                    unit.path, unit.kind, unit.item_id
                ));
            }
            text.clone()
        }
        ReviewTranslationInput::AcceptAuto => {
            let auto_file = auto_path_in(&project_dir, &manifest, entry)?;
            let auto =
                read_auto(&auto_file).map_err(|error| format!("crate {crate_key}: {error}"))?;
            let matching = auto.iter().find(|record| {
                record.item_id == unit.item_id && record.source_hash == unit.source_hash
            });
            match matching {
                Some(record)
                    if record.status == AutoStatus::Ok && !record.translation.trim().is_empty() =>
                {
                    record.translation.clone()
                }
                Some(record) => {
                    let reason = if record.status == AutoStatus::Error {
                        format!(
                            "its auto record has status=error ({})",
                            record.error.as_deref().unwrap_or("unknown error")
                        )
                    } else {
                        "its auto record has an empty translation".to_string()
                    };
                    return Err(format!(
                        "cannot --accept-auto for {} [{}] (item_id {} / {}): {reason}; rerun `project translate --force` or use --translation/--translation-file/--stdin instead",
                        unit.path, unit.kind, unit.item_id, unit.source_hash
                    ));
                }
                None => {
                    return Err(format!(
                        "cannot --accept-auto for {} [{}] (item_id {} / {}): no matching auto record in {}; run `project translate` first or provide a translation",
                        unit.path,
                        unit.kind,
                        unit.item_id,
                        unit.source_hash,
                        auto_file.display()
                    ));
                }
            }
        }
    };

    let manual_file = manual_path_in(&project_dir, &manifest, &entry.crate_name)?;
    let existing = read_manual(&manual_file)
        .map_err(|error| format!("crate {crate_key}: invalid shared manual file: {error}"))?;
    let previous = existing
        .iter()
        .find(|record| record.item_id == unit.item_id && record.source_hash == unit.source_hash)
        .cloned();
    let updated = previous.is_some();
    let record = ManualRecord {
        item_id: unit.item_id.clone(),
        path: unit.path.clone(),
        kind: unit.kind.clone(),
        source_hash: unit.source_hash.clone(),
        source: unit.source.clone(),
        translation,
        note: options.note.clone(),
    };
    let mut records: Vec<ManualRecord> = existing
        .into_iter()
        .filter(|record| {
            !(record.item_id == unit.item_id && record.source_hash == unit.source_hash)
        })
        .collect();
    records.push(record.clone());
    write_manual(&manual_file, &records)?;

    Ok(ReviewSetReport {
        crate_key,
        crate_name: entry.crate_name.clone(),
        manual_path: manual_file,
        record,
        updated,
        previous,
    })
}

pub fn review_clear(
    project_dir: &Path,
    options: &ReviewClearOptions,
) -> Result<ReviewClearReport, String> {
    let project_dir = absolute_path(project_dir)?;
    let manifest = read_manifest(&project_dir)?;
    let crate_key = ensure_single_crate(&manifest, &options.crate_spec)?;
    let entry = manifest
        .crates
        .get(&crate_key)
        .ok_or_else(|| format!("internal error: crate {crate_key} is missing from manifest"))?;
    let units = require_units(&project_dir, &manifest, &crate_key, entry)?;
    let unit = locate_review_unit(&units, &options.item, options.kind.as_deref())?;

    let target_hash = match &options.source_hash {
        Some(hash) => {
            validate_source_hash_format(hash).map_err(|error| {
                format!(
                    "invalid --source-hash for {} [{}] (item_id {}): {error}",
                    unit.path, unit.kind, unit.item_id
                )
            })?;
            hash.clone()
        }
        None => unit.source_hash.clone(),
    };

    let manual_file = manual_path_in(&project_dir, &manifest, &entry.crate_name)?;
    let existing = read_manual(&manual_file)
        .map_err(|error| format!("crate {crate_key}: invalid shared manual file: {error}"))?;
    let Some(position) = existing
        .iter()
        .position(|record| record.item_id == unit.item_id && record.source_hash == target_hash)
    else {
        let available: Vec<&str> = existing
            .iter()
            .filter(|record| record.item_id == unit.item_id)
            .map(|record| record.source_hash.as_str())
            .collect();
        return Err(format!(
            "no manual record found for {} [{}] (item_id {}) with source_hash {target_hash} in {}; available hashes for this item: {}; use --source-hash <sha256:...> to clear a historical record",
            unit.path,
            unit.kind,
            unit.item_id,
            manual_file.display(),
            if available.is_empty() {
                "-".to_string()
            } else {
                available.join(", ")
            }
        ));
    };

    let mut remaining = existing;
    let removed = remaining.remove(position);
    write_manual(&manual_file, &remaining)?;
    Ok(ReviewClearReport {
        crate_key,
        crate_name: entry.crate_name.clone(),
        manual_path: manual_file,
        removed,
        remaining: remaining.len(),
    })
}
