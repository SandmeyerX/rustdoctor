use std::collections::BTreeMap;
use std::fs::{self, File};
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
    let mut map: BTreeMap<&str, &str> = BTreeMap::new();
    for record in records {
        if record.status == "ok"
            && !record.source.is_empty()
            && !record.translation.trim().is_empty()
        {
            map.insert(&record.source, &record.translation);
        }
    }

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .ok_or_else(|| format!("{}: missing file name", path.display()))?
        .to_string_lossy();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let temp_path = parent.join(format!(".{file_name}.tmp-{}-{nonce}", std::process::id()));

    let result = (|| -> Result<(), String> {
        {
            let file = File::create(&temp_path)
                .map_err(|error| format!("{}: {error}", temp_path.display()))?;
            let mut writer = BufWriter::new(file);
            serde_json::to_writer_pretty(&mut writer, &map)
                .map_err(|error| format!("{}: {error}", temp_path.display()))?;
            writer
                .write_all(b"\n")
                .map_err(|error| format!("{}: {error}", temp_path.display()))?;
            writer
                .flush()
                .map_err(|error| format!("{}: {error}", temp_path.display()))?;
        }
        if let Err(rename_error) = fs::rename(&temp_path, path) {
            if path.exists() {
                fs::remove_file(path).map_err(|error| format!("{}: {error}", path.display()))?;
                fs::rename(&temp_path, path)
                    .map_err(|error| format!("{}: {error}", path.display()))?;
            } else {
                return Err(format!("{}: {rename_error}", path.display()));
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result?;
    Ok(map.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(source: &str, translation: &str) -> TranslationRecord {
        TranslationRecord {
            id: "id".to_string(),
            path: "demo::item".to_string(),
            kind: "function".to_string(),
            source: source.to_string(),
            translation: translation.to_string(),
            status: "ok".to_string(),
        }
    }

    #[test]
    fn write_map_filters_empty_translations_and_sorts_keys() {
        let path = std::env::temp_dir().join(format!(
            "rustdoctor-map-test-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let records = vec![
            record("B source", "乙"),
            record("Empty source", "  "),
            record("A source", "甲"),
        ];
        let count = write_map(&path, &records).expect("write map");
        assert_eq!(count, 2);
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(text.contains("\"A source\": \"甲\""), "{text}");
        assert!(text.contains("\"B source\": \"乙\""), "{text}");
        assert!(!text.contains("Empty source"), "{text}");
        assert!(
            text.find("A source").unwrap() < text.find("B source").unwrap(),
            "{text}"
        );
    }
}
