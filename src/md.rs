use std::ops::Range;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

#[derive(Debug, Clone)]
pub struct Slot {
    pub placeholder: String,
    pub original: String,
}

#[derive(Debug, Clone)]
pub struct Masked {
    pub text: String,
    pub slots: Vec<Slot>,
}

pub fn mask(source: &str) -> Masked {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS;
    let mut ranges: Vec<(Range<usize>, bool)> = Vec::new();
    let mut stack: Vec<(TagEnd, Option<usize>)> = Vec::new();

    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                let protect = match &tag {
                    Tag::CodeBlock(_) | Tag::HtmlBlock | Tag::MetadataBlock(_) => true,
                    Tag::Link { .. } | Tag::Image { .. } => true,
                    _ => false,
                };
                stack.push((tag.to_end(), protect.then_some(range.start)));
            }
            Event::End(end) => {
                if let Some((expected, start)) = stack.pop() {
                    debug_assert_eq!(expected, end);
                    if let Some(start) = start {
                        let block = matches!(
                            end,
                            TagEnd::CodeBlock | TagEnd::HtmlBlock | TagEnd::MetadataBlock(_)
                        );
                        ranges.push((start..range.end, block));
                    }
                }
            }
            Event::Code(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_)
            | Event::Html(_)
            | Event::InlineHtml(_)
            | Event::FootnoteReference(_) => {
                ranges.push((range, false));
            }
            _ => {}
        }
    }

    ranges.extend(scan_bare_urls(source));
    ranges.extend(scan_reference_definitions(source));
    ranges.extend(scan_heading_attributes(source));

    let ranges = merge_ranges(ranges);
    let mut text = String::with_capacity(source.len());
    let mut slots = Vec::with_capacity(ranges.len());
    let mut last = 0;

    for (range, block) in ranges {
        if range.start < last || range.end > source.len() || range.start >= range.end {
            continue;
        }
        text.push_str(&source[last..range.start]);
        let index = slots.len();
        let placeholder = format!("⟦RD{index}⟧");
        if block && !text.ends_with('\n') && range.start != 0 {
            text.push('\n');
        }
        text.push_str(&placeholder);
        if block && !source[range.end..].starts_with('\n') && range.end != source.len() {
            text.push('\n');
        }
        slots.push(Slot {
            placeholder,
            original: source[range.clone()].to_string(),
        });
        last = range.end;
    }
    text.push_str(&source[last..]);

    Masked { text, slots }
}

pub fn unmask(translated: &str, slots: &[Slot]) -> Result<String, String> {
    match unmask_exact(translated, slots) {
        Ok(value) => Ok(value),
        Err(first_error) => {
            let normalized = translated.replace('【', "⟦").replace('】', "⟧");
            unmask_exact(&normalized, slots).map_err(|_| first_error)
        }
    }
}

fn unmask_exact(translated: &str, slots: &[Slot]) -> Result<String, String> {
    let mut out = String::with_capacity(translated.len());
    let mut rest = translated;
    let mut seen = vec![false; slots.len()];

    while let Some(start) = rest.find('⟦') {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let Some(end) = after.find('⟧') else {
            return Err(format!("unclosed placeholder at byte {start}"));
        };
        let token_end = end + '⟧'.len_utf8();
        let token = &after[..token_end];
        let index =
            parse_placeholder(token).ok_or_else(|| format!("invalid placeholder {token:?}"))?;
        let Some(slot) = slots.get(index) else {
            return Err(format!("placeholder index {index} out of range"));
        };
        if seen[index] {
            return Err(format!(
                "placeholder {} appears more than once",
                slot.placeholder
            ));
        }
        seen[index] = true;
        out.push_str(&slot.original);
        rest = &after[token_end..];
    }
    out.push_str(rest);

    if let Some(index) = seen.iter().position(|seen| !seen) {
        return Err(format!(
            "placeholder {} is missing from translation",
            slots[index].placeholder
        ));
    }

    Ok(out)
}

fn parse_placeholder(token: &str) -> Option<usize> {
    let inner = token.strip_prefix('⟦')?.strip_suffix('⟧')?.trim();
    let digits = inner.strip_prefix("RD")?.trim();
    digits.parse().ok()
}

fn merge_ranges(mut ranges: Vec<(Range<usize>, bool)>) -> Vec<(Range<usize>, bool)> {
    ranges.retain(|(range, _)| range.start < range.end);
    ranges.sort_by_key(|(range, _)| (range.start, range.end));
    let mut merged: Vec<(Range<usize>, bool)> = Vec::new();
    for (range, block) in ranges {
        if let Some((last, last_block)) = merged.last_mut()
            && range.start <= last.end
        {
            last.end = last.end.max(range.end);
            *last_block |= block;
        } else {
            merged.push((range, block));
        }
    }
    merged
}

fn scan_bare_urls(source: &str) -> Vec<(Range<usize>, bool)> {
    let mut ranges = Vec::new();
    let mut cursor = 0;
    while let Some(relative) = source[cursor..].find("http") {
        let start = cursor + relative;
        let rest = &source[start..];
        let scheme_len = if rest.starts_with("https://") {
            "https://".len()
        } else if rest.starts_with("http://") {
            "http://".len()
        } else {
            cursor = start + 4;
            continue;
        };
        if start > 0 {
            let previous = source[..start].chars().next_back().unwrap_or(' ');
            if previous.is_ascii_alphanumeric() || previous == '_' {
                cursor = start + scheme_len;
                continue;
            }
        }
        let base = start + scheme_len;
        let mut end = base;
        for (offset, ch) in source[base..].char_indices() {
            if ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\'' | ')' | ']' | '}') {
                break;
            }
            end = base + offset + ch.len_utf8();
        }
        while end > start {
            let last = source[..end].chars().next_back().unwrap_or(' ');
            if matches!(last, '.' | ',' | ';' | ':') {
                end -= last.len_utf8();
            } else {
                break;
            }
        }
        if end > start + scheme_len {
            ranges.push((start..end, false));
        }
        cursor = end.max(start + scheme_len);
    }
    ranges
}

fn scan_reference_definitions(source: &str) -> Vec<(Range<usize>, bool)> {
    let mut ranges = Vec::new();
    let mut line_start = 0;
    for line in source.split_inclusive('\n') {
        let line_end = line_start + line.len();
        let trimmed = line.trim_start();
        if trimmed.starts_with('[')
            && let Some(close) = trimmed.find("]:")
            && close > 1
        {
            ranges.push((line_start..line_end, true));
        }
        line_start = line_end;
    }
    ranges
}

fn scan_heading_attributes(source: &str) -> Vec<(Range<usize>, bool)> {
    let mut ranges = Vec::new();
    let mut cursor = 0;
    while let Some(relative) = source[cursor..].find("{#") {
        let start = cursor + relative;
        let Some(relative_end) = source[start..].find('}') else {
            break;
        };
        let end = start + relative_end + 1;
        ranges.push((start..end, false));
        cursor = end;
    }
    ranges
}
