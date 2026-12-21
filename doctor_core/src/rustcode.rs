//! Rust code-block comment scanning and translation.
//!
//! Only comments are exposed for translation; strings, raw strings, character
//! literals, lifetimes and all non-comment code are preserved byte for byte.

use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Comment {
    pub start: usize,
    pub end: usize,
    pub body_start: usize,
    pub body_end: usize,
    pub is_line: bool,
}

/// Returns true for code blocks whose body should be scanned as Rust.
pub fn is_rust_code_block(info: &str) -> bool {
    let info = info.trim();
    if info.is_empty() {
        return true;
    }
    let first = info.split(',').next().unwrap_or("").trim();
    if first.eq_ignore_ascii_case("rust")
        || first.eq_ignore_ascii_case("ignore")
        || first.eq_ignore_ascii_case("compile_fail")
        || first.eq_ignore_ascii_case("should_panic")
        || first.eq_ignore_ascii_case("no_run")
        || first.eq_ignore_ascii_case("test_harness")
    {
        return true;
    }
    let lower = first.to_ascii_lowercase();
    lower.starts_with("edition") && lower[7..].chars().all(|ch| ch.is_ascii_digit())
}

/// Scans Rust source for all line and block comments.
pub fn comments(code: &str) -> Vec<Comment> {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut comments = Vec::new();
    let mut i = 0;

    while i < len {
        match bytes[i] {
            b'/' if i + 1 < len && bytes[i + 1] == b'/' => {
                let marker_len = if code[i..].starts_with("///") && !code[i..].starts_with("////")
                    || code[i..].starts_with("//!")
                {
                    3
                } else {
                    2
                };
                let body_start = (i + marker_len).min(len);
                let mut end = body_start;
                while end < len && bytes[end] != b'\n' {
                    end += 1;
                }
                let body_end = if end > body_start && bytes[end - 1] == b'\r' {
                    end - 1
                } else {
                    end
                };
                comments.push(Comment {
                    start: i,
                    end,
                    body_start,
                    body_end,
                    is_line: true,
                });
                i = end;
            }
            b'/' if i + 1 < len && bytes[i + 1] == b'*' => {
                let marker_len = if code[i..].starts_with("/**") && !code[i..].starts_with("/**/")
                    || code[i..].starts_with("/*!")
                {
                    3
                } else {
                    2
                };
                let body_start = (i + marker_len).min(len);
                let mut depth = 1usize;
                let mut j = i + 2;
                let mut end = len;
                let mut body_end = len;
                while j + 1 < len {
                    if bytes[j] == b'/' && bytes[j + 1] == b'*' {
                        depth += 1;
                        j += 2;
                    } else if bytes[j] == b'*' && bytes[j + 1] == b'/' {
                        depth -= 1;
                        if depth == 0 {
                            end = j + 2;
                            body_end = j.max(body_start);
                            break;
                        }
                        j += 2;
                    } else {
                        j += 1;
                    }
                }
                comments.push(Comment {
                    start: i,
                    end,
                    body_start,
                    body_end,
                    is_line: false,
                });
                i = end;
            }
            b'"' => {
                i = skip_string(bytes, i);
            }
            b'\'' => {
                i = skip_char_or_lifetime(code, i);
            }
            b'b' | b'c' | b'r' => {
                if let Some(end) = raw_string_end(code, i) {
                    i = end;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }

    comments
}

/// Replaces comments whose body was translated by `translate`.
///
/// The callback receives the trimmed comment core without surrounding
/// whitespace. If it returns `None`, changes the number of newlines, or adds a
/// newline to a line comment, the original comment is kept unchanged.
pub fn translate_comments(code: &str, translate: &mut dyn FnMut(&str) -> Option<String>) -> String {
    let comments = comments(code);
    if comments.is_empty() {
        return code.to_string();
    }

    let mut out = String::with_capacity(code.len());
    let mut last = 0;
    for comment in comments {
        out.push_str(&code[last..comment.start]);
        out.push_str(&code[comment.start..comment.body_start]);
        let body = &code[comment.body_start..comment.body_end];
        let translated = translate_comment_body(body, comment.is_line, translate);
        match translated {
            Some(value) => out.push_str(&value),
            None => out.push_str(body),
        }
        out.push_str(&code[comment.body_end..comment.end]);
        last = comment.end;
    }
    out.push_str(&code[last..]);
    out
}

fn translate_comment_body(
    body: &str,
    is_line: bool,
    translate: &mut dyn FnMut(&str) -> Option<String>,
) -> Option<String> {
    let leading = &body[..body.len() - body.trim_start().len()];
    let rest = body.trim_start();
    let core = rest.trim_end();
    let trailing = &rest[core.len()..];
    if core.is_empty() || !core.chars().any(|ch| ch.is_ascii_alphabetic()) {
        return None;
    }

    let translated = translate(core)?;
    let translated = translated.trim();
    if translated.is_empty() || translated == core {
        return None;
    }
    let newlines = |text: &str| text.bytes().filter(|byte| *byte == b'\n').count();
    if is_line && translated.contains(['\n', '\r']) {
        return None;
    }
    if !is_line && newlines(translated) != newlines(core) {
        return None;
    }

    let mut out = String::with_capacity(leading.len() + translated.len() + trailing.len());
    out.push_str(leading);
    out.push_str(translated);
    out.push_str(trailing);
    Some(out)
}

/// Removes comments from Rust code so only code and string literals remain.
pub fn strip_comments(code: &str) -> String {
    let comments = comments(code);
    if comments.is_empty() {
        return code.to_string();
    }
    let mut out = String::with_capacity(code.len());
    let mut last = 0;
    for comment in comments {
        out.push_str(&code[last..comment.start]);
        last = comment.end;
    }
    out.push_str(&code[last..]);
    out
}

fn skip_string(bytes: &[u8], quote: usize) -> usize {
    let mut i = quote + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i = (i + 2).min(bytes.len()),
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

fn raw_string_end(code: &str, start: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    if start > 0 {
        let previous = bytes[start - 1];
        if previous.is_ascii_alphanumeric() || previous == b'_' {
            return None;
        }
    }
    let mut i = start;
    if matches!(bytes[i], b'b' | b'c') {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'r' {
        return None;
    }
    i += 1;
    let mut hashes = 0usize;
    while i < bytes.len() && bytes[i] == b'#' {
        hashes += 1;
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'"' {
        return None;
    }
    i += 1;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let mut j = i + 1;
            let mut found = 0usize;
            while found < hashes && j < bytes.len() && bytes[j] == b'#' {
                found += 1;
                j += 1;
            }
            if found == hashes {
                return Some(j);
            }
        }
        i += 1;
    }
    Some(bytes.len())
}

fn skip_char_or_lifetime(code: &str, quote: usize) -> usize {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut i = quote + 1;
    if i >= len || bytes[i] == b'\n' || bytes[i] == b'\r' {
        return quote + 1;
    }
    if bytes[i] == b'\\' {
        i += 1;
        if i >= len {
            return quote + 1;
        }
        match bytes[i] {
            b'x' => {
                i += 1;
                for _ in 0..2 {
                    if i < len && bytes[i].is_ascii_hexdigit() {
                        i += 1;
                    }
                }
            }
            b'u' => {
                i += 1;
                if i < len && bytes[i] == b'{' {
                    i += 1;
                    while i < len && bytes[i] != b'}' {
                        i += 1;
                    }
                    if i < len {
                        i += 1;
                    }
                }
            }
            _ => i = advance_char(code, i),
        }
        if i < len && bytes[i] == b'\'' {
            return i + 1;
        }
        return quote + 1;
    }
    let next = advance_char(code, i);
    if next < len && bytes[next] == b'\'' {
        return next + 1;
    }
    quote + 1
}

fn advance_char(code: &str, index: usize) -> usize {
    index + code[index..].chars().next().map_or(0, char::len_utf8)
}

/// Translates comments inside Rust code blocks in a Markdown document.
///
/// Fenced and indented code blocks are supported. Container prefixes (list
/// indentation, blockquote `>` markers) and fence lines are preserved.
pub fn translate_rust_code_blocks(
    source: &str,
    translate: &mut dyn FnMut(&str) -> Option<String>,
) -> String {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_HEADING_ATTRIBUTES;
    let blocks: Vec<(CodeBlockKind<'_>, Range<usize>)> = Parser::new_ext(source, options)
        .into_offset_iter()
        .filter_map(|(event, range)| match event {
            Event::Start(Tag::CodeBlock(kind)) => Some((kind, range)),
            _ => None,
        })
        .collect();
    if blocks.is_empty() {
        return source.to_string();
    }

    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    for (kind, range) in blocks {
        let info = match &kind {
            CodeBlockKind::Fenced(info) => info.trim(),
            CodeBlockKind::Indented => "",
        };
        if !is_rust_code_block(info) {
            continue;
        }
        if let Some(replacement) = translate_block(source, &range, &kind, translate) {
            replacements.push(replacement);
        }
    }
    if replacements.is_empty() {
        return source.to_string();
    }

    replacements.sort_by_key(|(start, _, _)| *start);
    let mut out = source.to_string();
    for (start, end, replacement) in replacements.into_iter().rev() {
        out.replace_range(start..end, &replacement);
    }
    out
}

fn translate_block(
    source: &str,
    range: &Range<usize>,
    kind: &CodeBlockKind<'_>,
    translate: &mut dyn FnMut(&str) -> Option<String>,
) -> Option<(usize, usize, String)> {
    if range.start >= range.end {
        return None;
    }
    let raw = &source[range.clone()];
    let line_start = source[..range.start]
        .rfind('\n')
        .map_or(0, |index| index + 1);
    let prefix = &source[line_start..range.start];
    let prefix = if prefix.chars().all(|ch| ch.is_whitespace() || ch == '>') {
        prefix
    } else {
        ""
    };

    let (body_offset, body_raw, first_line_prefixed) = match kind {
        CodeBlockKind::Fenced(_) => {
            let first_nl = raw.find('\n')?;
            let last_nl = raw.rfind('\n')?;
            if last_nl <= first_nl {
                return None;
            }
            let body_start = first_nl + 1;
            let body_end = last_nl + 1;
            (body_start, &raw[body_start..body_end], true)
        }
        CodeBlockKind::Indented => (0, raw, false),
    };

    let mut normalized = String::with_capacity(body_raw.len());
    let mut meta: Vec<(bool, &str)> = Vec::new();
    for (index, line) in body_raw.split_inclusive('\n').enumerate() {
        let had_prefix = if index == 0 && !first_line_prefixed {
            false
        } else {
            !prefix.is_empty() && line.starts_with(prefix)
        };
        let rest = if had_prefix {
            &line[prefix.len()..]
        } else {
            line
        };
        normalized.push_str(rest);
        meta.push((had_prefix, rest));
    }

    let translated = translate_comments(&normalized, translate);
    if translated == normalized {
        return None;
    }
    let translated_lines: Vec<&str> = translated.split_inclusive('\n').collect();
    if translated_lines.len() != meta.len() {
        return None;
    }

    let mut new_body = String::with_capacity(body_raw.len());
    for ((had_prefix, _), line) in meta.iter().zip(translated_lines) {
        if *had_prefix {
            new_body.push_str(prefix);
        }
        new_body.push_str(line);
    }

    let start = range.start + body_offset;
    let end = start + body_raw.len();
    Some((start, end, new_body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_skip_strings_raw_strings_and_lifetimes() {
        let code = "// line\nlet s = \"// no\"; /* block */\nlet r = r#\"/* no */\"#;\nfn f<'a>(x: &'a str) { let c = '/'; let q = '\\''; }\n/// doc\n//! inner\n";
        let found: Vec<&str> = comments(code)
            .iter()
            .map(|comment| &code[comment.body_start..comment.body_end])
            .collect();
        assert_eq!(found, [" line", " block ", " doc", " inner"]);
    }

    #[test]
    fn translate_only_comments() {
        let code = "let s = \"// not a comment\"; // hello\n/* world */ let x = 1;\n";
        let translated = translate_comments(code, &mut |core| Some(format!("译 {core}")));
        assert_eq!(
            translated,
            "let s = \"// not a comment\"; // 译 hello\n/* 译 world */ let x = 1;\n"
        );
    }

    #[test]
    fn translates_comments_inside_list_and_blockquote_code_blocks() {
        let source = "- item\n\n  ```rust\n  // list comment\n  let x = 1;\n  ```\n\n> ```rust\n> /* quote comment */\n> let y = 2;\n> ```\n";
        let translated = translate_rust_code_blocks(source, &mut |core| Some(format!("译 {core}")));
        assert_eq!(
            translated,
            "- item\n\n  ```rust\n  // 译 list comment\n  let x = 1;\n  ```\n\n> ```rust\n> /* 译 quote comment */\n> let y = 2;\n> ```\n"
        );
    }

    #[test]
    fn strip_comments_keeps_code_and_strings() {
        let code = "let s = \"// str\"; /* comment */ let x = 1; // tail\n";
        assert_eq!(strip_comments(code), "let s = \"// str\";  let x = 1; \n");
    }
}
