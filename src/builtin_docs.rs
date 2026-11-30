use std::fs;
use std::path::Path;

use crate::extract::Unit;
use crate::hash::stable_id;

const KEYWORD_FILE: &str = "keyword_docs.rs";
const ATTRIBUTE_FILE: &str = "attribute_docs.rs";

/// Extracts the builtin keyword and attribute documentation that rustdoc renders from
/// `library/core/src/{keyword_docs,attribute_docs}.rs`.
///
/// These items are present in rustdoc's clean AST but are dropped by the JSON backend, so they
/// never appear in rustdoc JSON. The source files are the only stable input available to the
/// extractor.
pub fn extract(dir: &Path) -> Result<Vec<Unit>, String> {
    let mut units = Vec::new();
    let mut found = false;
    for (file, kind) in [(KEYWORD_FILE, "keyword"), (ATTRIBUTE_FILE, "attribute")] {
        let path = dir.join(file);
        if !path.exists() {
            continue;
        }
        found = true;
        units.extend(parse_file(&path, kind)?);
    }
    if !found {
        return Err(format!(
            "no {KEYWORD_FILE} or {ATTRIBUTE_FILE} in {}",
            dir.display()
        ));
    }
    units.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));
    Ok(units)
}

fn parse_file(path: &Path, kind: &str) -> Result<Vec<Unit>, String> {
    let text = fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let text = text.replace("\r\n", "\n");
    let lines: Vec<&str> = text.lines().collect();
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("?");

    let mut units = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index].trim();
        let Some(name) = doc_marker(line, kind) else {
            index += 1;
            continue;
        };
        let marker_line = index + 1;
        index += 1;

        // The source files place a plain `//` line between the marker and the doc comment.
        while index < lines.len() && !lines[index].starts_with("///") {
            index += 1;
        }
        let mut docs = Vec::new();
        while index < lines.len() {
            let Some(rest) = lines[index].strip_prefix("///") else {
                break;
            };
            docs.push(rest);
            index += 1;
        }
        if docs.is_empty() {
            return Err(format!(
                "{}:{marker_line}: no doc comment after {kind} {name:?}",
                path.display()
            ));
        }

        let source = combine_doc_lines(&docs);
        let unit_path = format!("{kind}::{name}");
        units.push(Unit {
            id: stable_id(&[&unit_path, kind, &source]),
            path: unit_path,
            kind: kind.to_string(),
            signature: format!("{kind} {name}"),
            source,
            span: Some(format!("{file_name}:{marker_line}")),
            crate_name: "core".to_string(),
            crate_version: None,
        });
    }
    Ok(units)
}

fn doc_marker<'a>(line: &'a str, kind: &str) -> Option<&'a str> {
    let prefix = match kind {
        "keyword" => "#[doc(keyword = \"",
        "attribute" => "#[doc(attribute = \"",
        _ => return None,
    };
    line.strip_prefix(prefix)?.strip_suffix("\")]")
}

/// Mirrors rustdoc's `unindent_doc_fragments` + `add_doc_fragment` for a run of sugared `///`
/// lines: remove the common leading indentation and join with newlines, without a trailing one.
fn combine_doc_lines(lines: &[&str]) -> String {
    let min_indent = lines
        .iter()
        .filter(|line| line.chars().any(|c| !c.is_whitespace()))
        .map(|line| line.chars().take_while(|c| *c == ' ' || *c == '\t').count())
        .min()
        .unwrap_or(0);

    let mut out = String::new();
    for line in lines {
        if line.chars().any(|c| !c.is_whitespace()) {
            out.push_str(&line[min_indent..]);
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out.pop();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combines_sugared_doc_lines() {
        let docs = [
            " Cast between types.",
            "",
            " # Examples",
            "",
            "     let x = 1;",
        ];
        assert_eq!(
            combine_doc_lines(&docs),
            "Cast between types.\n\n# Examples\n\n    let x = 1;"
        );
    }

    #[test]
    fn finds_markers() {
        assert_eq!(
            doc_marker(r#"#[doc(keyword = "as")]"#, "keyword"),
            Some("as")
        );
        assert_eq!(
            doc_marker(r#"#[doc(attribute = "must_use")]"#, "attribute"),
            Some("must_use")
        );
        assert_eq!(doc_marker(r#"#[doc(keyword = "as")]"#, "attribute"), None);
    }

    #[test]
    fn parses_blocks() {
        let text = "\
#[doc(keyword = \"as\")]\n\
//\n\
/// First line.\n\
///\n\
///     code\n\
const _: () = ();\n\
\n\
#[doc(keyword = \"if\")]\n\
//\n\
/// Second line.\n";
        let dir =
            std::env::temp_dir().join(format!("rustdoctor-builtin-docs-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(KEYWORD_FILE);
        fs::write(&path, text).unwrap();

        let units = parse_file(&path, "keyword").unwrap();
        assert_eq!(units.len(), 2);
        assert_eq!(units[0].path, "keyword::as");
        assert_eq!(units[0].source, "First line.\n\n    code");
        assert_eq!(units[1].path, "keyword::if");
        assert_eq!(units[1].source, "Second line.");

        fs::remove_dir_all(&dir).unwrap();
    }
}
