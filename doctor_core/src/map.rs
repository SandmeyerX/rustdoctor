use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::extract::Unit;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslationRecord {
    pub id: String,
    pub path: String,
    pub kind: String,
    pub source: String,
    pub translation: String,
    pub status: String,
}

pub fn read_units(path: &Path) -> Result<Vec<Unit>, String> {
    let file = File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let reader = BufReader::new(file);
    let mut units = Vec::new();
    for (index, line) in reader.lines().enumerate() {
        let line = line.map_err(|error| format!("{}: {error}", path.display()))?;
        if line.trim().is_empty() {
            continue;
        }
        let unit = serde_json::from_str(&line)
            .map_err(|error| format!("{}:{}: {error}", path.display(), index + 1))?;
        units.push(unit);
    }
    Ok(units)
}

pub fn write_units(path: &Path, units: &[Unit]) -> Result<(), String> {
    let file = File::create(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut writer = BufWriter::new(file);
    for unit in units {
        serde_json::to_writer(&mut writer, unit)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        writer
            .write_all(b"\n")
            .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    writer
        .flush()
        .map_err(|error| format!("{}: {error}", path.display()))
}

pub fn read_translations(path: &Path) -> Result<Vec<TranslationRecord>, String> {
    let file = File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let reader = BufReader::new(file);
    let mut records = Vec::new();
    for (index, line) in reader.lines().enumerate() {
        let line = line.map_err(|error| format!("{}: {error}", path.display()))?;
        if line.trim().is_empty() {
            continue;
        }
        let record = serde_json::from_str(&line)
            .map_err(|error| format!("{}:{}: {error}", path.display(), index + 1))?;
        records.push(record);
    }
    Ok(records)
}

pub struct TranslationsWriter {
    path: PathBuf,
    writer: BufWriter<File>,
}

impl TranslationsWriter {
    pub fn create(path: &Path) -> Result<Self, String> {
        let file = File::create(path).map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(Self {
            path: path.to_path_buf(),
            writer: BufWriter::new(file),
        })
    }

    pub fn write(&mut self, record: &TranslationRecord) -> Result<(), String> {
        serde_json::to_writer(&mut self.writer, record)
            .map_err(|error| format!("{}: {error}", self.path.display()))?;
        self.writer
            .write_all(b"\n")
            .map_err(|error| format!("{}: {error}", self.path.display()))
    }

    pub fn flush(&mut self) -> Result<(), String> {
        self.writer
            .flush()
            .map_err(|error| format!("{}: {error}", self.path.display()))
    }
}

pub fn write_map(path: &Path, records: &[TranslationRecord]) -> Result<usize, String> {
    let mut map: HashMap<&str, &str> = HashMap::new();
    for record in records {
        if record.status == "ok" && !record.source.is_empty() {
            map.insert(&record.source, &record.translation);
        }
    }
    let file = File::create(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let writer = BufWriter::new(file);
    serde_json::to_writer_pretty(writer, &map)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(map.len())
}
