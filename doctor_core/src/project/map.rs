use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::project::{
    AutoRecord, AutoStatus, ManualRecord, absolute_path, auto_path_in, format_manual_conflict,
    manual_path_in, read_auto, read_manifest, read_project_units, scan_manual,
    select_active_crates, units_path_in, write_json_atomic,
};

const WARNINGS_LIMIT: usize = 200;
const ERROR_DETAIL_LIMIT: usize = 20;
const FATAL_ERROR_LIMIT: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectMapOptions {
    pub out: Option<PathBuf>,
    pub strict: bool,
}

impl Default for ProjectMapOptions {
    fn default() -> Self {
        Self {
            out: None,
            strict: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectMapReport {
    pub out_path: PathBuf,
    pub entries: usize,
    pub crates: usize,
    pub units: usize,
    pub manual_units: usize,
    pub auto_units: usize,
    pub manual_entries: usize,
    pub auto_entries: usize,
    pub manual_overrides: usize,
    pub auto_conflicts: usize,
    pub skipped_units: usize,
    pub pending_units: usize,
    pub empty_source_units: usize,
    pub stale_manual: usize,
    pub obsolete_manual: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Manual,
    Auto,
}

impl Origin {
    fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Auto => "auto",
        }
    }
}

#[derive(Debug, Clone)]
struct Candidate {
    crate_key: String,
    item_id: String,
    path: String,
    kind: String,
    origin: Origin,
    translation: String,
}

pub fn map_project(
    project_dir: &Path,
    options: &ProjectMapOptions,
) -> Result<ProjectMapReport, String> {
    let project_dir = absolute_path(project_dir)?;
    let manifest = read_manifest(&project_dir)?;
    let out_path = match &options.out {
        Some(path) => absolute_path(path)?,
        None => project_dir.join("translations.map.json"),
    };
    let active_keys = select_active_crates(&manifest, &[])?;
    let root_key = manifest.root_crate_key.clone();

    let mut manual_cache: BTreeMap<String, crate::project::ManualScan> = BTreeMap::new();
    let mut candidates_by_source: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();
    let mut stale_details: Vec<String> = Vec::new();
    let mut pending_details: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    let mut units_total = 0usize;
    let mut manual_units = 0usize;
    let mut auto_units = 0usize;
    let mut skipped_units = 0usize;
    let mut pending_units = 0usize;
    let mut empty_source_units = 0usize;
    let mut stale_manual = 0usize;
    let mut obsolete_manual = 0usize;

    for key in &active_keys {
        let entry = manifest.crates.get(key).ok_or_else(|| {
            format!("internal error: active crate {key} is missing from manifest")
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
        let auto_map: HashMap<(&str, &str), &AutoRecord> = auto
            .iter()
            .map(|record| {
                (
                    (record.item_id.as_str(), record.source_hash.as_str()),
                    record,
                )
            })
            .collect();

        if !manual_cache.contains_key(&entry.crate_name) {
            let manual_file = manual_path_in(&project_dir, &manifest, &entry.crate_name)?;
            let scan = scan_manual(&manual_file)
                .map_err(|error| format!("crate {key}: invalid shared manual file: {error}"))?;
            if scan.conflicts > 0 {
                let details = scan
                    .conflict_details
                    .iter()
                    .take(ERROR_DETAIL_LIMIT)
                    .map(|conflict| format_manual_conflict(&manual_file, conflict))
                    .collect::<Vec<_>>()
                    .join("; ");
                let more = if scan.conflict_details.len() > ERROR_DETAIL_LIMIT {
                    format!(
                        "; ... and {} more conflict(s) not shown",
                        scan.conflict_details.len() - ERROR_DETAIL_LIMIT
                    )
                } else {
                    String::new()
                };
                return Err(format!(
                    "crate {}: shared manual file {} has {} conflicting duplicate record(s); fix the duplicate entries in the shared manual file before building the project map: {details}{more}",
                    entry.crate_name,
                    manual_file.display(),
                    scan.conflicts
                ));
            }
            manual_cache.insert(entry.crate_name.clone(), scan);
        }
        let scan = manual_cache
            .get(&entry.crate_name)
            .ok_or_else(|| "internal error: manual scan missing".to_string())?;

        let unit_keys: HashSet<(&str, &str)> = units
            .iter()
            .map(|unit| (unit.item_id.as_str(), unit.source_hash.as_str()))
            .collect();
        let unit_item_ids: HashSet<&str> = units.iter().map(|unit| unit.item_id.as_str()).collect();
        let mut manual_by_key: HashMap<(&str, &str), &ManualRecord> = HashMap::new();
        for record in &scan.records {
            let unit_key = (record.item_id.as_str(), record.source_hash.as_str());
            if unit_keys.contains(&unit_key) {
                if !record.translation.trim().is_empty() {
                    manual_by_key.insert(unit_key, record);
                }
            } else if unit_item_ids.contains(record.item_id.as_str()) {
                stale_manual += 1;
                stale_details.push(format!(
                    "crate {key}: item {} path {} [{}] manual source_hash {} is stale",
                    record.item_id, record.path, record.kind, record.source_hash
                ));
            } else {
                obsolete_manual += 1;
            }
        }

        for unit in &units {
            units_total += 1;
            let unit_key = (unit.item_id.as_str(), unit.source_hash.as_str());
            let mut effective: Option<(Origin, &str)> = None;
            if let Some(record) = manual_by_key.get(&unit_key)
                && !record.translation.trim().is_empty()
            {
                effective = Some((Origin::Manual, record.translation.as_str()));
            } else if let Some(record) = auto_map.get(&unit_key)
                && record.status == AutoStatus::Ok
                && !record.translation.trim().is_empty()
            {
                effective = Some((Origin::Auto, record.translation.as_str()));
            }

            let Some((origin, translation)) = effective else {
                skipped_units += 1;
                pending_units += 1;
                pending_details.push(format!(
                    "crate {key}: path {} [{}] item_id {} has no valid manual/auto translation",
                    unit.path, unit.kind, unit.item_id
                ));
                continue;
            };
            match origin {
                Origin::Manual => manual_units += 1,
                Origin::Auto => auto_units += 1,
            }
            if unit.source.is_empty() {
                empty_source_units += 1;
                continue;
            }
            let translation = crate::md::ensure_heading_anchors(&unit.source, translation);
            candidates_by_source
                .entry(unit.source.clone())
                .or_default()
                .push(Candidate {
                    crate_key: key.clone(),
                    item_id: unit.item_id.clone(),
                    path: unit.path.clone(),
                    kind: unit.kind.clone(),
                    origin,
                    translation,
                });
        }
    }

    let mut fatal_errors: Vec<String> = Vec::new();
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    let mut manual_entries = 0usize;
    let mut auto_entries = 0usize;
    let mut manual_overrides = 0usize;
    let mut auto_conflicts = 0usize;

    for (source, candidates) in &candidates_by_source {
        let first_translation = &candidates[0].translation;
        if candidates
            .iter()
            .all(|candidate| candidate.translation == *first_translation)
        {
            map.insert(source.clone(), first_translation.clone());
            if candidates
                .iter()
                .any(|candidate| candidate.origin == Origin::Manual)
            {
                manual_entries += 1;
            } else {
                auto_entries += 1;
            }
            continue;
        }

        let manual_candidates: Vec<&Candidate> = candidates
            .iter()
            .filter(|candidate| candidate.origin == Origin::Manual)
            .collect();
        if !manual_candidates.is_empty() {
            let first_manual = &manual_candidates[0].translation;
            if manual_candidates
                .iter()
                .any(|candidate| candidate.translation != *first_manual)
            {
                fatal_errors.push(manual_conflict_message(source, candidates));
                continue;
            }
            manual_overrides += 1;
            warnings.push(manual_override_warning(source, candidates, first_manual));
            map.insert(source.clone(), first_manual.clone());
            manual_entries += 1;
            continue;
        }

        auto_conflicts += 1;
        let winner = candidates
            .iter()
            .min_by(|left, right| compare_auto_priority(left, right, &root_key))
            .ok_or_else(|| "internal error: empty conflict candidate list".to_string())?;
        let message = auto_conflict_message(source, candidates, winner, options.strict);
        if options.strict {
            fatal_errors.push(message);
        } else {
            warnings.push(message);
            map.insert(source.clone(), winner.translation.clone());
            auto_entries += 1;
        }
    }

    if options.strict {
        if stale_manual > 0 {
            fatal_errors.push(format!(
                "--strict: {} stale manual record(s) found in active crates: {}; fix: inspect with `project review list --state stale` and update or clear intended records with `project review set/clear` (stale records are not used by the map)",
                stale_manual,
                summarize_details(&stale_details)
            ));
        }
        if pending_units > 0 {
            fatal_errors.push(format!(
                "--strict: {} active unit(s) have no valid translation: {}; fix: run `project translate` or set a manual translation via `project review set`",
                pending_units,
                summarize_details(&pending_details)
            ));
        }
    }

    if !fatal_errors.is_empty() {
        return Err(format_fatal_errors(&out_path, &fatal_errors));
    }

    write_json_atomic(&out_path, &map)?;
    warnings.truncate(WARNINGS_LIMIT);
    Ok(ProjectMapReport {
        out_path,
        entries: map.len(),
        crates: active_keys.len(),
        units: units_total,
        manual_units,
        auto_units,
        manual_entries,
        auto_entries,
        manual_overrides,
        auto_conflicts,
        skipped_units,
        pending_units,
        empty_source_units,
        stale_manual,
        obsolete_manual,
        warnings,
    })
}

fn compare_auto_priority(left: &Candidate, right: &Candidate, root_key: &str) -> Ordering {
    (left.crate_key != root_key)
        .cmp(&(right.crate_key != root_key))
        .then_with(|| left.crate_key.cmp(&right.crate_key))
        .then_with(|| left.item_id.cmp(&right.item_id))
        .then_with(|| left.path.cmp(&right.path))
        .then_with(|| left.kind.cmp(&right.kind))
}

fn source_preview(source: &str) -> String {
    let mut escaped = String::new();
    for ch in source.chars() {
        match ch {
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            other => escaped.push(other),
        }
    }
    let mut out = String::new();
    let mut chars = escaped.chars();
    for _ in 0..80 {
        let Some(ch) = chars.next() else {
            return format!("\"{out}\"");
        };
        out.push(ch);
    }
    if chars.next().is_some() {
        out.push_str("...");
    }
    format!("\"{out}\"")
}

fn translation_preview(translation: &str) -> String {
    source_preview(translation)
}

fn candidate_summary(candidates: &[Candidate]) -> String {
    let mut parts = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        parts.push(format!(
            "crate {} path {} [{}] item_id {} ({}, translation {})",
            candidate.crate_key,
            candidate.path,
            candidate.kind,
            candidate.item_id,
            candidate.origin.as_str(),
            translation_preview(&candidate.translation)
        ));
    }
    summarize_strings(&parts)
}

fn manual_conflict_message(source: &str, candidates: &[Candidate]) -> String {
    format!(
        "manual translation conflict for source {}: {}",
        source_preview(source),
        candidate_summary(candidates)
    )
}

fn manual_override_warning(
    source: &str,
    candidates: &[Candidate],
    manual_translation: &str,
) -> String {
    format!(
        "manual translation overrides differing auto translation for source {}: using manual translation {} for {} affected unit(s): {}",
        source_preview(source),
        translation_preview(manual_translation),
        candidates.len(),
        candidate_summary(candidates)
    )
}

fn auto_conflict_message(
    source: &str,
    candidates: &[Candidate],
    winner: &Candidate,
    strict: bool,
) -> String {
    let prefix = if strict {
        "--strict: unresolved auto translation conflict for source"
    } else {
        "auto translation conflict for source"
    };
    let winner_text = format!(
        "crate {} path {} [{}] item_id {} (translation {})",
        winner.crate_key,
        winner.path,
        winner.kind,
        winner.item_id,
        translation_preview(&winner.translation)
    );
    let discarded: Vec<String> = candidates
        .iter()
        .filter(|candidate| !std::ptr::eq(*candidate, winner))
        .map(|candidate| {
            format!(
                "crate {} path {} [{}] item_id {} (translation {})",
                candidate.crate_key,
                candidate.path,
                candidate.kind,
                candidate.item_id,
                translation_preview(&candidate.translation)
            )
        })
        .collect();
    format!(
        "{prefix} {}: winner {}; discarded {} other candidate(s): {}",
        source_preview(source),
        winner_text,
        discarded.len(),
        summarize_strings(&discarded)
    )
}

fn summarize_strings(parts: &[String]) -> String {
    if parts.is_empty() {
        return "-".to_string();
    }
    let mut out = parts
        .iter()
        .take(ERROR_DETAIL_LIMIT)
        .cloned()
        .collect::<Vec<_>>()
        .join("; ");
    if parts.len() > ERROR_DETAIL_LIMIT {
        out.push_str(&format!(
            "; ... and {} more",
            parts.len() - ERROR_DETAIL_LIMIT
        ));
    }
    out
}

fn summarize_details(details: &[String]) -> String {
    summarize_strings(details)
}

fn format_fatal_errors(out_path: &Path, errors: &[String]) -> String {
    let mut out = format!(
        "project map failed with {} error(s); {} was not written or overwritten",
        errors.len(),
        out_path.display()
    );
    for (index, error) in errors.iter().take(FATAL_ERROR_LIMIT).enumerate() {
        out.push_str(&format!("\n  {}. {error}", index + 1));
    }
    if errors.len() > FATAL_ERROR_LIMIT {
        out.push_str(&format!(
            "\n  ... and {} more error(s) not shown; fix the above and rerun",
            errors.len() - FATAL_ERROR_LIMIT
        ));
    }
    out
}
