use serde::{Deserialize, Serialize};

use crate::extract::Unit;
use crate::{bench, md, rustcode};

pub trait Translator {
    fn translate(&self, unit: &Unit, masked_text: &str) -> Result<String, String>;
}

const MAX_ATTEMPTS: usize = 2;

pub fn translate_unit(
    translator: &dyn Translator,
    unit: &Unit,
    max_chars: usize,
) -> Result<String, String> {
    let masked = md::mask(&unit.source);
    if !md::has_unmasked_text(&masked.text) {
        let mut last_error = String::new();
        for _ in 0..MAX_ATTEMPTS {
            let value = match translate_code_comments(translator, unit, &unit.source) {
                Ok(value) => value,
                Err(error) => {
                    last_error = error;
                    continue;
                }
            };
            if let Err(error) = bench::validate_structure(&unit.source, &value) {
                last_error = error;
                continue;
            }
            return Ok(value);
        }
        return Err(last_error);
    }

    let mut last_error = String::new();
    for _ in 0..MAX_ATTEMPTS {
        let mut translated = String::new();
        let mut request_error = None;
        for (index, chunk) in split_chunks(&masked.text, max_chars)
            .into_iter()
            .enumerate()
        {
            if index != 0 && !translated.ends_with("\n\n") {
                translated.push_str("\n\n");
            }
            match translator.translate(unit, chunk) {
                Ok(part) => translated.push_str(&part),
                Err(error) => {
                    request_error = Some(error);
                    break;
                }
            }
        }
        if let Some(error) = request_error {
            last_error = error;
            continue;
        }
        if translated.trim().is_empty() {
            last_error = "empty translation from backend".to_string();
            continue;
        }

        let value = match md::unmask(&translated, &masked.slots) {
            Ok(value) => value,
            Err(error) => {
                let lossy = md::unmask_lossy(&translated, &masked.slots);
                last_error = match bench::validate_structure(&unit.source, &lossy) {
                    Err(structure_error) => format!("{error}; {structure_error}"),
                    Ok(()) => error,
                };
                continue;
            }
        };
        if value.trim().is_empty() {
            last_error = "empty translation from backend".to_string();
            continue;
        }
        let value = match translate_code_comments(translator, unit, &value) {
            Ok(value) => value,
            Err(error) => {
                last_error = error;
                continue;
            }
        };
        if let Err(error) = bench::validate_structure(&unit.source, &value) {
            last_error = error;
            continue;
        }
        return Ok(value);
    }

    Err(last_error)
}

fn translate_code_comments(
    translator: &dyn Translator,
    unit: &Unit,
    source: &str,
) -> Result<String, String> {
    let mut error = None;
    let translated = rustcode::translate_rust_code_blocks(source, &mut |core| {
        if error.is_some() {
            return None;
        }
        match translator.translate(unit, core) {
            Ok(translated) => {
                let cleaned = translated.trim();
                if cleaned.is_empty() {
                    error = Some("empty comment translation from backend".to_string());
                    None
                } else {
                    Some(cleaned.to_string())
                }
            }
            Err(message) => {
                error = Some(message);
                None
            }
        }
    });
    match error {
        Some(error) => Err(error),
        None => Ok(translated),
    }
}

fn split_chunks(text: &str, max_chars: usize) -> Vec<&str> {
    if max_chars == 0 || text.len() <= max_chars {
        return vec![text];
    }

    let mut chunks = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let mut end = (start + max_chars).min(text.len());
        while end > start && !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            // max_chars is smaller than the next character
            end = start + text[start..].chars().next().map_or(1, char::len_utf8);
        }

        // Never cut through a ⟦RDn⟧ placeholder: back up to its opening
        // bracket, or extend past it when it starts the chunk and is longer
        // than max_chars.
        if end < text.len()
            && let Some(offset) = text[start..end].rfind('⟦')
        {
            let open = start + offset;
            if !text[open..end].contains('⟧') {
                if open > start {
                    end = open;
                } else if let Some(offset) = text[end..].find('⟧') {
                    end += offset + '⟧'.len_utf8();
                }
            }
        }

        let split = if end == text.len() {
            end
        } else {
            text[start..end]
                .rfind("\n\n")
                .map(|offset| start + offset + 2)
                .filter(|&split| split > start)
                .unwrap_or(end)
        };
        if split == start {
            // Guarantee forward progress on malformed input.
            let next = start + text[start..].chars().next().map_or(1, char::len_utf8);
            chunks.push(&text[start..next]);
            start = next;
        } else {
            chunks.push(&text[start..split]);
            start = split;
        }
    }
    chunks
}

fn build_prompt(unit: &Unit, masked_text: &str) -> (String, String) {
    let system = "You are a professional technical translator working on Rust API documentation. \
Translate the user's Markdown from English into Simplified Chinese. Preserve all Markdown \
syntax and placeholders exactly. Output only the translated Markdown."
        .to_string();

    let mut context = format!(
        "- Crate: {} {}\n- Item: {}\n- Kind: {}",
        unit.crate_name,
        unit.crate_version.as_deref().unwrap_or(""),
        unit.path,
        unit.kind
    );
    if !unit.signature.is_empty() {
        context.push_str("\n- Signature: ");
        context.push_str(&unit.signature);
    }

    let user = format!(
        "Context:\n{context}\n\n\
Rules:\n\
1. Translate natural-language prose only.\n\
2. Keep every placeholder such as ⟦RD0⟧ exactly as written, without spaces or changes, and keep the same order.\n\
3. Do not translate Rust identifiers, type names, function names, crate names, URLs, or code.\n\
4. Preserve headings, lists, tables, block quotes, emphasis markers, and blank lines.\n\
5. Output only the translated Markdown. Do not add explanations.\n\n\
Source:\n{masked_text}"
    );

    (system, user)
}

pub struct MockTranslator {
    pub prefix: String,
}

impl Translator for MockTranslator {
    fn translate(&self, _unit: &Unit, masked_text: &str) -> Result<String, String> {
        let mut out = String::new();
        for line in masked_text.lines() {
            out.push_str(&prefix_line(line, &self.prefix));
            out.push('\n');
        }
        Ok(out)
    }
}

fn prefix_line(line: &str, prefix: &str) -> String {
    let trimmed = line.trim_start();
    if trimmed.is_empty()
        || trimmed.starts_with("```")
        || trimmed.starts_with("~~~")
        || trimmed.starts_with('|')
        || trimmed.starts_with("⟦RD")
        || trimmed.starts_with("---")
    {
        return line.to_string();
    }
    let indent = &line[..line.len() - trimmed.len()];
    let mut marker_len = 0;
    for ch in trimmed.chars() {
        if matches!(
            ch,
            '#' | '>' | '-' | '*' | '+' | '.' | ')' | ' ' | '\t' | '0'..='9'
        ) {
            marker_len += ch.len_utf8();
        } else {
            break;
        }
    }
    if trimmed[marker_len..].trim().is_empty() {
        return line.to_string();
    }
    format!(
        "{indent}{}{prefix}{}",
        &trimmed[..marker_len],
        &trimmed[marker_len..]
    )
}

pub struct OpenAiTranslator {
    pub endpoint: String,
    pub model: String,
    pub api_key: Option<String>,
    pub temperature: f32,
    pub max_tokens: u32,
}

impl Translator for OpenAiTranslator {
    fn translate(&self, unit: &Unit, masked_text: &str) -> Result<String, String> {
        let (system, user) = build_prompt(unit, masked_text);
        let body = ChatRequest {
            model: self.model.clone(),
            messages: vec![
                Message {
                    role: "system",
                    content: system,
                },
                Message {
                    role: "user",
                    content: user,
                },
            ],
            temperature: self.temperature,
            max_tokens: self.max_tokens,
        };

        let mut request = ureq::post(&self.endpoint);
        if let Some(api_key) = &self.api_key {
            request = request.header("Authorization", format!("Bearer {api_key}"));
        }
        let mut response = request
            .send_json(&body)
            .map_err(|error| format!("request failed: {error}"))?;
        let parsed: ChatResponse = response
            .body_mut()
            .read_json()
            .map_err(|error| format!("invalid response: {error}"))?;
        let content = parsed
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| "response has no choices".to_string())?
            .message
            .content;

        Ok(clean_response(&content))
    }
}

pub struct HyMT2Translator {
    pub endpoint: String,
    pub api_key: Option<String>,
}

/// 只返回 User 提示词，无 System prompt
fn build_hy_mt2_prompt(unit: &Unit, masked_text: &str) -> String {
    let mut context = format!(
        "- Crate: {} {}\n- Item: {}\n- Kind: {}",
        unit.crate_name,
        unit.crate_version.as_deref().unwrap_or(""),
        unit.path,
        unit.kind
    );
    if !unit.signature.is_empty() {
        context.push_str("\n- Signature: ");
        context.push_str(&unit.signature);
    }

    let user = format!(
        "[Background Information]\n{context}\n\n\
         Please accurately translate the following Markdown documentation into Simplified Chinese, \
         taking the background information into consideration.\n\n\
         The text contains opaque placeholders such as ⟦RD0⟧. They stand for code, links, \
         code blocks, or link reference definitions. Keep every placeholder exactly as written, \
         in the same order, and exactly as many times as it appears in the source. Never omit, \
         translate, escape, or move a placeholder, including placeholders that stand alone at \
         the end of the document. Do not translate Rust identifiers, URLs, or code. Preserve the \
         Markdown structure. Only output the translated Markdown without any additional \
         explanation.\n\n\
         [Source Text]\n{masked_text}"
    );

    user
}

impl Translator for HyMT2Translator {
    fn translate(&self, unit: &Unit, masked_text: &str) -> Result<String, String> {
        let user = build_hy_mt2_prompt(unit, masked_text);
        let body = ChatRequest {
            model: "Hy-MT2".to_string(),
            messages: vec![Message {
                role: "user",
                content: user,
            }],
            temperature: 0.7,
            max_tokens: 4096,
        };

        let mut request = ureq::post(&self.endpoint);
        if let Some(api_key) = &self.api_key {
            request = request.header("Authorization", format!("Bearer {api_key}"));
        }
        let mut response = request
            .send_json(&body)
            .map_err(|error| format!("request failed: {error}"))?;
        let parsed: ChatResponse = response
            .body_mut()
            .read_json()
            .map_err(|error| format!("invalid response: {error}"))?;
        let content = parsed
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| "response has no choices".to_string())?
            .message
            .content;

        Ok(clean_response(&content))
    }
}

#[derive(Serialize)]
struct ChatRequest {
    model: String,
    messages: Vec<Message>,
    temperature: f32,
    max_tokens: u32,
}

#[derive(Serialize)]
struct Message {
    role: &'static str,
    content: String,
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: ResponseMessage,
}

#[derive(Deserialize)]
struct ResponseMessage {
    content: String,
}

fn clean_response(response: &str) -> String {
    let mut text = response.trim().to_string();
    if text.starts_with("```markdown\n") || text.starts_with("```md\n") {
        text = text
            .split_once('\n')
            .map(|(_, rest)| rest.to_string())
            .unwrap_or(text);
        if text.ends_with("```") {
            text.truncate(text.len() - 3);
        }
        text = text.trim_end().to_string();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(&'static str);

    impl Translator for Fixed {
        fn translate(&self, _unit: &Unit, _masked_text: &str) -> Result<String, String> {
            Ok(self.0.to_string())
        }
    }

    fn unit(source: &str) -> Unit {
        Unit {
            id: "unit-1".to_string(),
            path: "demo::item".to_string(),
            kind: "function".to_string(),
            signature: "fn item()".to_string(),
            source: source.to_string(),
            span: None,
            crate_name: "demo".to_string(),
            crate_version: None,
        }
    }

    #[test]
    fn heading_translation_preserves_original_anchor() {
        let source = "# Supported Rust versions\n\nSee [rustc 1.65+](#supported-rust-versions).\n\n## Example\n";
        let translated = translate_unit(
            &MockTranslator {
                prefix: "译 ".to_string(),
            },
            &unit(source),
            6000,
        )
        .expect("translation succeeds");
        assert!(
            translated.contains("{#supported-rust-versions}"),
            "{translated}"
        );
        assert!(translated.contains("{#example}"), "{translated}");
    }

    #[test]
    fn empty_translation_is_rejected() {
        let error = translate_unit(&Fixed("  \n"), &unit("Returns a value."), 6000)
            .expect_err("empty translation must fail");
        assert!(error.contains("empty"), "{error}");
    }

    #[test]
    fn broken_markdown_structure_is_rejected() {
        let source = "## Usage\n\nReturns a value.";
        let error = translate_unit(&Fixed("### 用法\n\n返回一个值。"), &unit(source), 6000)
            .expect_err("changed heading level must fail");
        assert!(error.contains("heading"), "{error}");
    }

    #[test]
    fn comment_only_code_block_is_translated() {
        let source = "```rust\n// Returns the value\nlet x = 1;\n```\n";
        let translated = translate_unit(
            &MockTranslator {
                prefix: "译 ".to_string(),
            },
            &unit(source),
            6000,
        )
        .expect("comment-only translation succeeds");
        assert_eq!(
            translated,
            "```rust\n// 译 Returns the value\nlet x = 1;\n```\n"
        );
    }

    #[test]
    fn non_rust_code_comments_are_left_untouched() {
        let source = "```text\n// keep this comment\nlet x = 1;\n```\n";
        let translated = translate_unit(
            &MockTranslator {
                prefix: "译 ".to_string(),
            },
            &unit(source),
            6000,
        )
        .expect("translation succeeds");
        assert_eq!(translated, source);
    }

    #[test]
    fn mock_translation_preserves_blank_blockquote_list_separators() {
        let source = "Before.\n\n> Lead:\n>\n> - first item that wraps onto\n>   a continuation line.\n>\n> After.\n";
        let translated = translate_unit(
            &MockTranslator {
                prefix: "译 ".to_string(),
            },
            &unit(source),
            6000,
        )
        .expect("blockquote list translation succeeds");
        assert!(translated.contains("\n>\n"), "{translated}");
        assert!(translated.contains("> - 译 first item"), "{translated}");
        assert!(translated.contains(">   译 a continuation"), "{translated}");
    }

    #[test]
    fn code_comments_are_translated_without_touching_code_or_strings() {
        let source = "Example:\n\n```rust\n// Returns the value\nlet s = \"// not a comment\"; /* keep code */\nlet r = r#\"/* not comment */\"#;\n```\n\n- item\n\n  ```rust\n  // Indented comment\n  let x = \"// str\";\n  ```\n";
        let translated = translate_unit(
            &MockTranslator {
                prefix: "译 ".to_string(),
            },
            &unit(source),
            6000,
        )
        .expect("translation succeeds");
        assert!(
            translated.contains("// 译 Returns the value"),
            "{translated}"
        );
        assert!(translated.contains("/* 译 keep code */"), "{translated}");
        assert!(
            translated.contains("let s = \"// not a comment\";"),
            "{translated}"
        );
        assert!(
            translated.contains("let r = r#\"/* not comment */\"#;"),
            "{translated}"
        );
        assert!(
            translated.contains("  // 译 Indented comment"),
            "{translated}"
        );
        assert!(translated.contains("  let x = \"// str\";"), "{translated}");
    }
}
