use serde::{Deserialize, Serialize};

use crate::extract::Unit;
use crate::md;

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
    if !masked.text.chars().any(|ch| ch.is_ascii_alphabetic()) {
        return Ok(unit.source.clone());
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

        match md::unmask(&translated, &masked.slots) {
            Ok(value) => return Ok(value),
            Err(error) => last_error = error,
        }
    }

    Err(last_error)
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
        "[Background Information]\n
You are a professional technical translator working on Rust API documentation. \n
API info:\n
{context}\n\n

[Strict Rules]\n
1. Translate natural-language prose only.\n
2. You MUST retain every placeholder such as ⟦RD0⟧ exactly as written. Strictly do not omit, escape, or alter these symbols in any way, and pay close attention to their placement and order.\n
3. Do not translate Rust identifiers, type names, function names, crate names, URLs, or code. More generally, NEVER translate or alter any code tags, keys, properties, or code-adjacent syntax.\n
4. Preserve headings, lists, tables, block quotes, emphasis markers, and blank lines. Translate ONLY the visible, user-facing text content; do not translate structural or syntactic elements.\n
5. Output only the translated Markdown. Do not add explanations.\n\n

Translate the user's Markdown from English into Simplified Chinese. 
Preserve all Markdown syntax and placeholders exactly. Output only the translated Markdown.\n\n

[Source Text]\n
{masked_text}"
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
