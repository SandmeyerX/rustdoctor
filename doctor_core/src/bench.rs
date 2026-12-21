use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};

use crate::map::TranslationRecord;
use crate::md::is_url_terminator;
use crate::rustcode;

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Finding {
    pub check: String,
    pub severity: Severity,
    pub message: String,
}

impl Finding {
    fn error(check: &str, message: impl Into<String>) -> Self {
        Self {
            check: check.to_string(),
            severity: Severity::Error,
            message: message.into(),
        }
    }

    fn warning(check: &str, message: impl Into<String>) -> Self {
        Self {
            check: check.to_string(),
            severity: Severity::Warning,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnitReport {
    pub id: String,
    pub path: String,
    pub kind: String,
    pub status: String,
    pub passed: bool,
    pub findings: Vec<Finding>,
    pub source_chars: usize,
    pub translation_chars: usize,
    pub length_ratio: f64,
    pub prose_cjk_ratio: f64,
    pub prose_ascii_letters: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Summary {
    pub units: usize,
    pub ok: usize,
    pub passed: usize,
    pub failed: usize,
    pub pass_rate: f64,
    /// Number of units affected by each error check (not raw finding count).
    pub error_counts: BTreeMap<String, usize>,
    /// Number of units affected by each warning check (not raw finding count).
    pub warning_counts: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub schema_version: u32,
    pub translations: String,
    pub summary: Summary,
    pub units: Vec<UnitReport>,
}

/// Evaluate every translation record against the source text it was produced from.
///
/// This is the v0 hard-constraint gate: Markdown structure, code, links and
/// placeholders must survive translation. Length/language heuristics are
/// warnings only; they never fail a unit on their own.
pub fn evaluate(records: &[TranslationRecord], translations: &str) -> Report {
    let mut units = Vec::with_capacity(records.len());
    let mut error_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut warning_counts: BTreeMap<String, usize> = BTreeMap::new();

    for record in records {
        let unit = evaluate_unit(record);
        let mut seen_errors = BTreeSet::new();
        let mut seen_warnings = BTreeSet::new();
        for finding in &unit.findings {
            match finding.severity {
                Severity::Error => {
                    seen_errors.insert(finding.check.clone());
                }
                Severity::Warning => {
                    seen_warnings.insert(finding.check.clone());
                }
            }
        }
        for check in seen_errors {
            *error_counts.entry(check).or_default() += 1;
        }
        for check in seen_warnings {
            *warning_counts.entry(check).or_default() += 1;
        }
        units.push(unit);
    }

    let total = units.len();
    let ok = records
        .iter()
        .filter(|record| record.status == "ok")
        .count();
    let passed = units.iter().filter(|unit| unit.passed).count();
    let failed = total - passed;
    let pass_rate = if total == 0 {
        1.0
    } else {
        passed as f64 / total as f64
    };

    Report {
        schema_version: SCHEMA_VERSION,
        translations: translations.to_string(),
        summary: Summary {
            units: total,
            ok,
            passed,
            failed,
            pass_rate: round4(pass_rate),
            error_counts,
            warning_counts,
        },
        units,
    }
}

pub fn write_report(path: &Path, report: &Report) -> Result<(), String> {
    let mut json = serde_json::to_string_pretty(report)
        .map_err(|error| format!("serialize report: {error}"))?;
    json.push('\n');
    fs::write(path, json).map_err(|error| format!("{}: {error}", path.display()))
}

pub fn render_markdown(report: &Report) -> String {
    let summary = &report.summary;
    let mut out = String::new();
    out.push_str("# Translation eval\n\n");
    out.push_str(&format!("- translations: `{}`\n", report.translations));
    out.push_str(&format!("- units: {}\n", summary.units));
    out.push_str(&format!(
        "- passed: {} ({:.1}%)\n",
        summary.passed,
        summary.pass_rate * 100.0
    ));
    out.push_str(&format!("- failed: {}\n\n", summary.failed));

    if !summary.error_counts.is_empty() {
        out.push_str("## Errors\n\n| check | units |\n|---|---:|\n");
        for (check, count) in &summary.error_counts {
            out.push_str(&format!("| `{check}` | {count} |\n"));
        }
        out.push('\n');
    }

    if !summary.warning_counts.is_empty() {
        out.push_str("## Warnings\n\n| check | units |\n|---|---:|\n");
        for (check, count) in &summary.warning_counts {
            out.push_str(&format!("| `{check}` | {count} |\n"));
        }
        out.push('\n');
    }

    let failing: Vec<&UnitReport> = report.units.iter().filter(|unit| !unit.passed).collect();
    if !failing.is_empty() {
        out.push_str("## Failing units\n\n");
        for unit in failing {
            out.push_str(&format!("### `{}` ({})\n\n", unit.path, unit.id));
            for finding in unit
                .findings
                .iter()
                .filter(|finding| finding.severity == Severity::Error)
            {
                out.push_str(&format!("- **{}**: {}\n", finding.check, finding.message));
            }
            out.push('\n');
        }
    }

    out
}

fn evaluate_unit(record: &TranslationRecord) -> UnitReport {
    let source = facts(&record.source);
    let translation = facts(&record.translation);
    let source_chars = non_whitespace_chars(&record.source);
    let translation_chars = non_whitespace_chars(&record.translation);
    let length_ratio = if source_chars == 0 {
        1.0
    } else {
        translation_chars as f64 / source_chars as f64
    };
    let cjk = count_cjk(&translation.prose);
    let ascii_letters = count_ascii_letters(&translation.prose);
    let prose_cjk_ratio = if cjk + ascii_letters == 0 {
        0.0
    } else {
        cjk as f64 / (cjk + ascii_letters) as f64
    };

    let mut findings = Vec::new();
    if record.status != "ok" {
        findings.push(Finding::error(
            "translation_status",
            format!("record status is {:?}, expected \"ok\"", record.status),
        ));
    } else {
        if !record.source.trim().is_empty() && record.translation.trim().is_empty() {
            findings.push(Finding::error("empty_translation", "translation is empty"));
        }
        check_placeholder_leak(record, &mut findings);
        check_code_blocks(&source, &translation, &mut findings);
        check_links(&source, &translation, &mut findings);
        check_reference_definitions(&source, &translation, &mut findings);
        check_inline_code(&source, &translation, &mut findings);
        check_headings(&source, &translation, &mut findings);
        check_block_skeleton(&source, &translation, &mut findings);
        check_tables(&source, &translation, &mut findings);
        check_paragraphs(&source, &translation, &mut findings);
        check_length_ratio(length_ratio, &source, &mut findings);
        check_untranslated(&source, &translation, &mut findings);
    }

    let passed = !findings
        .iter()
        .any(|finding| finding.severity == Severity::Error);

    UnitReport {
        id: record.id.clone(),
        path: record.path.clone(),
        kind: record.kind.clone(),
        status: record.status.clone(),
        passed,
        findings,
        source_chars,
        translation_chars,
        length_ratio: round4(length_ratio),
        prose_cjk_ratio: round4(prose_cjk_ratio),
        prose_ascii_letters: ascii_letters,
    }
}

fn check_placeholder_leak(record: &TranslationRecord, findings: &mut Vec<Finding>) {
    let source_open = record.source.matches('⟦').count();
    let translation_open = record.translation.matches('⟦').count();
    let source_close = record.source.matches('⟧').count();
    let translation_close = record.translation.matches('⟧').count();
    if translation_open > source_open
        || translation_close > source_close
        || (record.translation.contains("【RD") && !record.source.contains("【RD"))
    {
        findings.push(Finding::error(
            "placeholder_leak",
            format!(
                "unmasked placeholder marker found in translation (⟦: {translation_open} vs {source_open}, ⟧: {translation_close} vs {source_close})"
            ),
        ));
    }
}

fn check_code_blocks(source: &DocFacts, translation: &DocFacts, findings: &mut Vec<Finding>) {
    if source.code_blocks.len() != translation.code_blocks.len() {
        findings.push(Finding::error(
            "code_block",
            format!(
                "expected {} code block(s), found {}",
                source.code_blocks.len(),
                translation.code_blocks.len()
            ),
        ));
        return;
    }

    for (index, ((source_lang, source_text), (translation_lang, translation_text))) in source
        .code_blocks
        .iter()
        .zip(&translation.code_blocks)
        .enumerate()
    {
        if source_lang != translation_lang {
            findings.push(Finding::error(
                "code_block",
                format!(
                    "code block #{} language changed: {:?} -> {:?}",
                    index + 1,
                    source_lang,
                    translation_lang
                ),
            ));
            return;
        }
        if rustcode::is_rust_code_block(source_lang) {
            if rustcode::comments(source_text).len() != rustcode::comments(translation_text).len()
                || rustcode::strip_comments(source_text)
                    != rustcode::strip_comments(translation_text)
            {
                findings.push(Finding::error(
                    "code_block",
                    format!(
                        "code block #{} code or strings changed: {}",
                        index + 1,
                        first_diff_line(
                            &rustcode::strip_comments(source_text),
                            &rustcode::strip_comments(translation_text)
                        )
                    ),
                ));
                return;
            }
        } else if source_text != translation_text {
            findings.push(Finding::error(
                "code_block",
                format!(
                    "code block #{} content changed: {}",
                    index + 1,
                    first_diff_line(source_text, translation_text)
                ),
            ));
            return;
        }
    }
}

fn check_links(source: &DocFacts, translation: &DocFacts, findings: &mut Vec<Finding>) {
    // Link destinations are compared as a multiset, not a sequence: Chinese
    // word order legitimately moves "based on [metadata]" before `[enabled]`.
    // Missing destinations are structural errors; repeats/new URLs are
    // suspicious but harmless enough to be warnings.
    let (missing, extra) = multiset_diff(&source.links, &translation.links);
    if !missing.is_empty() {
        findings.push(Finding::error(
            "link_url",
            format!("missing link/image URL(s): {}", summarize(&missing)),
        ));
    }
    if !extra.is_empty() {
        findings.push(Finding::warning(
            "link_url_extra",
            format!("unexpected link/image URL(s): {}", summarize(&extra)),
        ));
    }

    let (missing, extra) = multiset_diff(&source.link_texts, &translation.link_texts);
    if !missing.is_empty() || !extra.is_empty() {
        let mut parts = Vec::new();
        if !missing.is_empty() {
            parts.push(format!("missing {}", summarize(&missing)));
        }
        if !extra.is_empty() {
            parts.push(format!("unexpected {}", summarize(&extra)));
        }
        findings.push(Finding::error(
            "link_text",
            format!("link/image text changed: {}", parts.join("; ")),
        ));
    }

    let (missing, extra) = multiset_diff(&source.bare_urls, &translation.bare_urls);
    if !missing.is_empty() {
        findings.push(Finding::error(
            "bare_url",
            format!("missing bare URL(s): {}", summarize(&missing)),
        ));
    }
    if !extra.is_empty() {
        findings.push(Finding::warning(
            "bare_url_extra",
            format!("unexpected bare URL(s): {}", summarize(&extra)),
        ));
    }
}

fn check_reference_definitions(
    source: &DocFacts,
    translation: &DocFacts,
    findings: &mut Vec<Finding>,
) {
    let (missing, extra) = multiset_diff(&source.refdefs, &translation.refdefs);
    if !missing.is_empty() || !extra.is_empty() {
        let mut parts = Vec::new();
        if !missing.is_empty() {
            parts.push(format!("missing {}", summarize(&missing)));
        }
        if !extra.is_empty() {
            parts.push(format!("unexpected {}", summarize(&extra)));
        }
        findings.push(Finding::error(
            "refdef",
            format!("reference definitions changed: {}", parts.join("; ")),
        ));
    }
}

fn check_inline_code(source: &DocFacts, translation: &DocFacts, findings: &mut Vec<Finding>) {
    let (missing, extra) = multiset_diff(&source.inline_codes, &translation.inline_codes);
    if !missing.is_empty() {
        findings.push(Finding::error(
            "inline_code",
            format!("missing inline code: {}", summarize(&missing)),
        ));
    }
    if !extra.is_empty() {
        // Repeating inline code is allowed ("返回该 `Ident`"); introducing a
        // brand new code string is suspicious but not structurally fatal.
        findings.push(Finding::warning(
            "inline_code_extra",
            format!("unexpected inline code: {}", summarize(&extra)),
        ));
    }
}

fn check_headings(source: &DocFacts, translation: &DocFacts, findings: &mut Vec<Finding>) {
    if source.headings == translation.headings {
        return;
    }
    let mismatch = source
        .headings
        .iter()
        .zip(&translation.headings)
        .position(|(expected, actual)| expected != actual);
    match mismatch {
        Some(index) => findings.push(Finding::error(
            "heading",
            format!(
                "heading #{} level changed: H{} -> H{}",
                index + 1,
                source.headings[index],
                translation.headings[index]
            ),
        )),
        None => findings.push(Finding::error(
            "heading",
            format!(
                "expected {} heading(s), found {}",
                source.headings.len(),
                translation.headings.len()
            ),
        )),
    }
}

fn check_block_skeleton(source: &DocFacts, translation: &DocFacts, findings: &mut Vec<Finding>) {
    if source.skeleton == translation.skeleton {
        return;
    }
    let mismatch = source
        .skeleton
        .iter()
        .zip(&translation.skeleton)
        .position(|(expected, actual)| expected != actual);
    match mismatch {
        Some(index) => findings.push(Finding::error(
            "block_skeleton",
            format!(
                "block #{} changed: {:?} -> {:?}",
                index + 1,
                source.skeleton[index],
                translation.skeleton[index]
            ),
        )),
        None => findings.push(Finding::error(
            "block_skeleton",
            format!(
                "expected {} block(s), found {}",
                source.skeleton.len(),
                translation.skeleton.len()
            ),
        )),
    }
}

fn check_tables(source: &DocFacts, translation: &DocFacts, findings: &mut Vec<Finding>) {
    if source.tables == translation.tables {
        return;
    }
    let mismatch = source
        .tables
        .iter()
        .zip(&translation.tables)
        .position(|(expected, actual)| expected != actual);
    match mismatch {
        Some(index) => findings.push(Finding::error(
            "table_shape",
            format!(
                "table #{} shape changed: {}x{} -> {}x{} (rows x columns)",
                index + 1,
                source.tables[index].0,
                source.tables[index].1,
                translation.tables[index].0,
                translation.tables[index].1
            ),
        )),
        None => findings.push(Finding::error(
            "table_shape",
            format!(
                "expected {} table(s), found {}",
                source.tables.len(),
                translation.tables.len()
            ),
        )),
    }
}

fn check_paragraphs(source: &DocFacts, translation: &DocFacts, findings: &mut Vec<Finding>) {
    if source.paragraphs != translation.paragraphs {
        findings.push(Finding::warning(
            "paragraph_count",
            format!(
                "expected {} paragraph(s), found {}",
                source.paragraphs, translation.paragraphs
            ),
        ));
    }
}

fn check_length_ratio(ratio: f64, source: &DocFacts, findings: &mut Vec<Finding>) {
    if count_ascii_letters(&source.prose) == 0 {
        return;
    }
    if !(0.2..=3.0).contains(&ratio) {
        findings.push(Finding::warning(
            "length_ratio",
            format!("translation/source non-whitespace char ratio is {ratio:.2}"),
        ));
    }
}

fn check_untranslated(source: &DocFacts, translation: &DocFacts, findings: &mut Vec<Finding>) {
    let source_letters = count_ascii_letters(&source.prose);
    if source_letters >= 30 && count_cjk(&translation.prose) == 0 {
        findings.push(Finding::warning(
            "untranslated",
            format!(
                "source prose has {source_letters} ASCII letter(s) but translation prose has no CJK characters"
            ),
        ));
    }
}

/// Structural facts extracted from one Markdown document.
///
/// Facts are intentionally rendered-level (what pulldown-cmark sees), not
/// raw text, so fences and reference definitions are normalised the same way
/// on both sides of the comparison.
#[derive(Debug, Default)]
struct DocFacts {
    code_blocks: Vec<(String, String)>,
    links: Vec<String>,
    link_texts: Vec<String>,
    bare_urls: Vec<String>,
    refdefs: Vec<String>,
    inline_codes: Vec<String>,
    headings: Vec<u8>,
    skeleton: Vec<&'static str>,
    tables: Vec<(usize, usize)>,
    paragraphs: usize,
    prose: String,
}

/// Validates that a translation preserves the hard structural constraints.
pub fn validate_structure(source: &str, translation: &str) -> Result<(), String> {
    let source = facts(source);
    let translation = facts(translation);
    let mut findings = Vec::new();
    check_code_blocks(&source, &translation, &mut findings);
    check_links(&source, &translation, &mut findings);
    check_reference_definitions(&source, &translation, &mut findings);
    check_inline_code(&source, &translation, &mut findings);
    check_headings(&source, &translation, &mut findings);
    check_block_skeleton(&source, &translation, &mut findings);
    check_tables(&source, &translation, &mut findings);
    let errors: Vec<String> = findings
        .into_iter()
        .filter(|finding| finding.severity == Severity::Error)
        .map(|finding| format!("{}: {}", finding.check, finding.message))
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

fn facts(text: &str) -> DocFacts {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_HEADING_ATTRIBUTES;
    let mut facts = DocFacts {
        refdefs: scan_reference_definitions(text),
        ..DocFacts::default()
    };
    let mut in_code: Option<(String, String)> = None;
    let mut link_texts: Vec<String> = Vec::new();
    let mut table_rows = 0usize;
    let mut table_columns = 0usize;
    let mut row_columns = 0usize;

    for event in Parser::new_ext(text, options) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => facts.paragraphs += 1,
                Tag::Heading { level, .. } => {
                    facts.headings.push(level as u8);
                    facts.skeleton.push("heading");
                }
                Tag::BlockQuote(_) => facts.skeleton.push("blockquote"),
                Tag::CodeBlock(kind) => {
                    facts.skeleton.push("code_block");
                    in_code = Some((code_language(&kind), String::new()));
                }
                Tag::HtmlBlock => facts.skeleton.push("html_block"),
                Tag::List(_) => facts.skeleton.push("list"),
                Tag::Item => facts.skeleton.push("item"),
                Tag::FootnoteDefinition(_) => facts.skeleton.push("footnote_definition"),
                Tag::Table(_) => {
                    facts.skeleton.push("table");
                    table_rows = 0;
                    table_columns = 0;
                }
                Tag::TableHead => {
                    table_rows += 1;
                    row_columns = 0;
                }
                Tag::TableRow => {
                    table_rows += 1;
                    row_columns = 0;
                }
                Tag::TableCell => row_columns += 1,
                Tag::MetadataBlock(_) => facts.skeleton.push("metadata_block"),
                Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                    facts.links.push(dest_url.to_string());
                    link_texts.push(String::new());
                }
                _ => {}
            },
            Event::End(end) => match end {
                TagEnd::CodeBlock => {
                    if let Some((language, content)) = in_code.take() {
                        facts.code_blocks.push((language, content));
                    }
                }
                TagEnd::Link | TagEnd::Image => {
                    if let Some(text) = link_texts.pop() {
                        facts.link_texts.push(text);
                    }
                }
                TagEnd::TableHead => table_columns = table_columns.max(row_columns),
                TagEnd::TableRow => table_columns = table_columns.max(row_columns),
                TagEnd::Table => facts.tables.push((table_rows, table_columns)),
                _ => {}
            },
            Event::Text(value) => {
                if let Some((_, content)) = in_code.as_mut() {
                    content.push_str(&value);
                } else {
                    if let Some(link_text) = link_texts.last_mut() {
                        link_text.push_str(&value);
                    }
                    facts.prose.push_str(&value);
                }
            }
            Event::Code(value) if in_code.is_none() => {
                if let Some(link_text) = link_texts.last_mut() {
                    link_text.push_str(&value);
                }
                facts.inline_codes.push(value.to_string());
            }
            _ => {}
        }
    }

    facts.bare_urls = scan_bare_urls(&facts.prose);
    facts
}

fn code_language(kind: &CodeBlockKind<'_>) -> String {
    match kind {
        CodeBlockKind::Fenced(info) => info.trim().to_string(),
        CodeBlockKind::Indented => String::new(),
    }
}

fn scan_reference_definitions(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut definitions = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let trimmed = lines[index].trim();
        let Some(rest) = trimmed.strip_prefix('[') else {
            index += 1;
            continue;
        };
        let Some(close) = rest.find("]:") else {
            index += 1;
            continue;
        };
        let label = rest[..close].trim();
        if label.is_empty() || label.starts_with('^') {
            // Footnote definitions contain translatable prose, not URLs.
            index += 1;
            continue;
        }

        let mut destination = rest[close + 2..].trim().to_string();
        let mut next = index + 1;
        while destination.is_empty() && next < lines.len() {
            let continuation = lines[next];
            if continuation.trim().is_empty()
                || (!continuation.starts_with(' ') && !continuation.starts_with('\t'))
            {
                break;
            }
            destination = continuation.trim().to_string();
            next += 1;
        }

        if destination.is_empty() {
            index += 1;
            continue;
        }
        definitions.push(format!("[{label}]: {destination}"));
        index = next;
    }
    definitions
}

fn scan_bare_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut cursor = 0;
    while let Some(relative) = text[cursor..].find("http") {
        let start = cursor + relative;
        let rest = &text[start..];
        let scheme_len = if rest.starts_with("https://") {
            "https://".len()
        } else if rest.starts_with("http://") {
            "http://".len()
        } else {
            cursor = start + 4;
            continue;
        };
        if start > 0 {
            let previous = text[..start].chars().next_back().unwrap_or(' ');
            if previous.is_ascii_alphanumeric() || previous == '_' {
                cursor = start + scheme_len;
                continue;
            }
        }
        let base = start + scheme_len;
        let mut end = base;
        for (offset, ch) in text[base..].char_indices() {
            if is_url_terminator(ch) {
                break;
            }
            end = base + offset + ch.len_utf8();
        }
        while end > start {
            let last = text[..end].chars().next_back().unwrap_or(' ');
            if matches!(last, '.' | ',' | ';' | ':') {
                end -= last.len_utf8();
            } else {
                break;
            }
        }
        if end > start + scheme_len {
            urls.push(text[start..end].to_string());
        }
        cursor = end.max(start + scheme_len);
    }
    urls
}

fn multiset_diff(expected: &[String], actual: &[String]) -> (Vec<String>, Vec<String>) {
    let mut counts: BTreeMap<&str, i64> = BTreeMap::new();
    for item in expected {
        *counts.entry(item.as_str()).or_default() += 1;
    }
    for item in actual {
        *counts.entry(item.as_str()).or_default() -= 1;
    }

    let mut missing = Vec::new();
    let mut extra = Vec::new();
    for (item, count) in counts {
        if count > 0 {
            for _ in 0..count {
                missing.push(item.to_string());
            }
        } else if count < 0 {
            for _ in 0..-count {
                extra.push(item.to_string());
            }
        }
    }
    (missing, extra)
}

fn summarize(items: &[String]) -> String {
    const LIMIT: usize = 3;
    let mut listed: Vec<String> = items
        .iter()
        .take(LIMIT)
        .map(|item| format!("{item:?}"))
        .collect();
    if items.len() > LIMIT {
        listed.push(format!("(+{} more)", items.len() - LIMIT));
    }
    listed.join(", ")
}

fn first_diff_line(expected: &str, actual: &str) -> String {
    let expected_lines: Vec<&str> = expected.lines().collect();
    let actual_lines: Vec<&str> = actual.lines().collect();
    let max_lines = expected_lines.len().max(actual_lines.len());
    for index in 0..max_lines {
        let expected_line = expected_lines.get(index).copied().unwrap_or("<missing>");
        let actual_line = actual_lines.get(index).copied().unwrap_or("<missing>");
        if expected_line != actual_line {
            return format!(
                "line {}: expected {:?}, found {:?}",
                index + 1,
                clip(expected_line, 100),
                clip(actual_line, 100)
            );
        }
    }
    "content differs in line endings or trailing whitespace".to_string()
}

fn clip(text: &str, max_chars: usize) -> String {
    let mut clipped: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        clipped.push('…');
    }
    clipped
}

fn non_whitespace_chars(text: &str) -> usize {
    text.chars().filter(|ch| !ch.is_whitespace()).count()
}

fn count_ascii_letters(text: &str) -> usize {
    text.chars().filter(|ch| ch.is_ascii_alphabetic()).count()
}

fn count_cjk(text: &str) -> usize {
    text.chars().filter(|ch| is_cjk(*ch)).count()
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch,
        '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{3040}'..='\u{30ff}'
            | '\u{ac00}'..='\u{d7af}'
    )
}

fn round4(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(source: &str, translation: &str) -> TranslationRecord {
        TranslationRecord {
            id: "unit-1".to_string(),
            path: "tracing::test".to_string(),
            kind: "function".to_string(),
            source: source.to_string(),
            translation: translation.to_string(),
            status: "ok".to_string(),
        }
    }

    fn checks(findings: &[Finding], severity: Severity) -> Vec<&str> {
        findings
            .iter()
            .filter(|finding| finding.severity == severity)
            .map(|finding| finding.check.as_str())
            .collect()
    }

    #[test]
    fn clean_translation_passes() {
        let source =
            "Returns a `Span` from the [docs](https://example.com).\n\n```rust\nlet x = 1;\n```\n";
        let translation =
            "从 [docs](https://example.com) 返回一个 `Span`。\n\n```rust\nlet x = 1;\n```\n";
        let unit = evaluate_unit(&record(source, translation));
        assert!(unit.passed, "{:?}", unit.findings);
        assert!(unit.findings.is_empty(), "{:?}", unit.findings);
    }

    #[test]
    fn changed_code_block_fails() {
        let source = "Example:\n\n```rust\nlet x = 1;\n```\n";
        let translation = "示例：\n\n```rust\nlet x = 2;\n```\n";
        let unit = evaluate_unit(&record(source, translation));
        assert!(!unit.passed);
        assert_eq!(checks(&unit.findings, Severity::Error), ["code_block"]);
    }

    #[test]
    fn translated_link_url_fails() {
        let source = "See [docs](https://example.com/reference).";
        let translation = "见 [docs](https://example.com/zh/reference)。";
        let unit = evaluate_unit(&record(source, translation));
        assert!(!unit.passed);
        assert_eq!(checks(&unit.findings, Severity::Error), ["link_url"]);
    }

    #[test]
    fn reordered_links_are_allowed() {
        let source = "Whether it is [enabled](u1) depends on the [metadata](u2).";
        let translation = "取决于 [metadata](u2)，判断是否 [enabled](u1)。";
        let unit = evaluate_unit(&record(source, translation));
        assert!(unit.passed, "{:?}", unit.findings);
    }

    #[test]
    fn changed_bare_url_fails() {
        let source = "See https://example.com/reference for details.";
        let translation = "详见 https://example.com/zh/reference。";
        let unit = evaluate_unit(&record(source, translation));
        assert!(!unit.passed);
        assert_eq!(checks(&unit.findings, Severity::Error), ["bare_url"]);
    }

    #[test]
    fn autolink_before_fullwidth_punctuation_passes() {
        let source = "See <https://example.com/a> for details.";
        let translation = "详情见（<https://example.com/a>）。";
        let unit = evaluate_unit(&record(source, translation));
        assert!(unit.passed, "{:?}", unit.findings);
    }

    #[test]
    fn placeholder_leak_fails() {
        let source = "Returns a `Span`.";
        let translation = "返回一个 `Span`，见 ⟦RD0⟧。";
        let unit = evaluate_unit(&record(source, translation));
        assert!(!unit.passed);
        assert_eq!(
            checks(&unit.findings, Severity::Error),
            ["placeholder_leak"]
        );
    }

    #[test]
    fn repeated_inline_code_is_allowed() {
        let source = "Returns a `Span`.";
        let translation = "返回一个 `Span`，即 `Span`。";
        let unit = evaluate_unit(&record(source, translation));
        assert!(unit.passed, "{:?}", unit.findings);
    }

    #[test]
    fn missing_inline_code_fails() {
        let source = "Returns a `Span`.";
        let translation = "返回一个范围。";
        let unit = evaluate_unit(&record(source, translation));
        assert!(!unit.passed);
        assert_eq!(checks(&unit.findings, Severity::Error), ["inline_code"]);
    }

    #[test]
    fn changed_heading_level_fails() {
        let source = "## Usage\n\nText.";
        let translation = "### 用法\n\n文本。";
        let unit = evaluate_unit(&record(source, translation));
        assert!(!unit.passed);
        assert_eq!(checks(&unit.findings, Severity::Error), ["heading"]);
    }

    #[test]
    fn changed_table_shape_fails() {
        let source = "| A | B |\n|---|---|\n| 1 | 2 |\n";
        let translation = "| 甲 | 乙 | 丙 |\n|---|---|---|\n| 一 | 二 | 三 |\n";
        let unit = evaluate_unit(&record(source, translation));
        assert!(!unit.passed);
        assert_eq!(checks(&unit.findings, Severity::Error), ["table_shape"]);
    }

    #[test]
    fn table_facts_include_the_header_row() {
        let facts = facts("| A | B |\n|---|---|\n| 1 | 2 |\n");
        assert_eq!(facts.tables, vec![(2, 2)]);
    }

    #[test]
    fn changed_reference_definition_fails() {
        let source = "[docs]: https://example.com\n\nSee the docs.";
        let translation = "[文档]: https://example.com/zh\n\n见文档。";
        let unit = evaluate_unit(&record(source, translation));
        assert!(!unit.passed);
        assert_eq!(checks(&unit.findings, Severity::Error), ["refdef"]);
    }

    #[test]
    fn dropped_list_item_fails_skeleton() {
        let source = "- one\n- two\n";
        let translation = "- 一\n";
        let unit = evaluate_unit(&record(source, translation));
        assert!(!unit.passed);
        assert_eq!(checks(&unit.findings, Severity::Error), ["block_skeleton"]);
    }

    #[test]
    fn untranslated_text_is_only_a_warning() {
        let source = "This function returns the inner value after checking that it is valid.";
        let translation = source;
        let unit = evaluate_unit(&record(source, translation));
        assert!(unit.passed, "{:?}", unit.findings);
        let warnings = checks(&unit.findings, Severity::Warning);
        assert!(warnings.contains(&"untranslated"), "{warnings:?}");
    }

    #[test]
    fn non_ok_status_fails() {
        let mut record = record("Text.", "文本。");
        record.status = "error".to_string();
        let unit = evaluate_unit(&record);
        assert!(!unit.passed);
        assert_eq!(
            checks(&unit.findings, Severity::Error),
            ["translation_status"]
        );
    }

    #[test]
    fn summary_counts_units_not_findings() {
        let good = record("Text.", "文本。");
        let bad = record(
            "Example:\n\n```rust\nlet x = 1;\n```\n",
            "示例：\n\n```rust\nlet x = 2;\n```\n",
        );
        let report = evaluate(&[good, bad], "test.jsonl");
        assert_eq!(report.summary.units, 2);
        assert_eq!(report.summary.passed, 1);
        assert_eq!(report.summary.failed, 1);
        assert_eq!(report.summary.error_counts.get("code_block"), Some(&1));
    }

    #[test]
    fn translated_rust_comment_is_allowed() {
        let source = "Example:\n\n```rust\n// Returns the value\nlet x = 1;\n```\n";
        let translation = "示例：\n\n```rust\n// 返回该值\nlet x = 1;\n```\n";
        let unit = evaluate_unit(&record(source, translation));
        assert!(unit.passed, "{:?}", unit.findings);
    }

    #[test]
    fn changed_code_inside_rust_block_still_fails() {
        let source = "```rust\n// Returns the value\nlet x = 1;\n```\n";
        let translation = "```rust\n// 返回该值\nlet x = 2;\n```\n";
        let unit = evaluate_unit(&record(source, translation));
        assert!(!unit.passed);
        assert_eq!(checks(&unit.findings, Severity::Error), ["code_block"]);
    }

    #[test]
    fn translated_link_text_fails() {
        let source = "See [docs](https://example.com).";
        let translation = "见 [文档](https://example.com)。";
        let unit = evaluate_unit(&record(source, translation));
        assert!(!unit.passed);
        assert_eq!(checks(&unit.findings, Severity::Error), ["link_text"]);
    }
}
