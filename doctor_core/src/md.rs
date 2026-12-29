use std::collections::HashMap;
use std::ops::Range;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotKind {
    InlineCode,
    Inline,
    Link,
    Block,
    Anchor,
}

impl SlotKind {
    fn priority(self) -> u8 {
        match self {
            SlotKind::InlineCode => 0,
            SlotKind::Inline => 1,
            SlotKind::Anchor => 1,
            SlotKind::Link => 2,
            SlotKind::Block => 3,
        }
    }

    fn merge(self, other: Self) -> Self {
        if other.priority() > self.priority() {
            other
        } else {
            self
        }
    }

    /// Repeating inline markup is harmless: the translation often needs to
    /// name a code item twice ("returns it" -> "返回该 `Ident`"). Repeating a
    /// block or heading anchor would duplicate structural markup, so those
    /// stay strict.
    pub fn allows_repeat(self) -> bool {
        !matches!(self, SlotKind::Block | SlotKind::Anchor)
    }
}

#[derive(Debug, Clone)]
pub struct Slot {
    pub placeholder: String,
    pub original: String,
    pub kind: SlotKind,
}

#[derive(Debug, Clone)]
pub struct Masked {
    pub text: String,
    pub slots: Vec<Slot>,
}

struct HeadingState {
    range: Range<usize>,
    explicit_id: Option<String>,
    slug: String,
}

pub fn mask(source: &str) -> Masked {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_HEADING_ATTRIBUTES;
    let mut ranges: Vec<(Range<usize>, SlotKind)> = Vec::new();
    let mut scan_skip: Vec<Range<usize>> = Vec::new();
    let mut injections: Vec<(usize, String)> = Vec::new();
    let mut stack: Vec<(TagEnd, Option<(usize, SlotKind)>, bool)> = Vec::new();
    let mut heading: Option<HeadingState> = None;
    let mut id_map: HashMap<String, usize> = HashMap::new();

    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                if let Tag::Heading { ref id, .. } = tag {
                    heading = Some(HeadingState {
                        range: range.clone(),
                        explicit_id: id.as_ref().map(|id| id.to_string()),
                        slug: String::new(),
                    });
                }
                if matches!(tag, Tag::FootnoteDefinition(_))
                    && let Some(end) = footnote_marker_end(source, range.start)
                {
                    ranges.push((range.start..end, SlotKind::Inline));
                }
                let protect = match &tag {
                    Tag::CodeBlock(_) | Tag::HtmlBlock | Tag::MetadataBlock(_) => {
                        Some(SlotKind::Block)
                    }
                    Tag::Link { .. } | Tag::Image { .. } => Some(SlotKind::Link),
                    _ => None,
                };
                let skip_scan = matches!(
                    tag,
                    Tag::CodeBlock(_)
                        | Tag::MetadataBlock(_)
                        | Tag::Link { .. }
                        | Tag::Image { .. }
                );
                stack.push((
                    tag.to_end(),
                    protect.map(|kind| (range.start, kind)),
                    skip_scan,
                ));
            }
            Event::End(end) => {
                if let Some((expected, start, skip_scan)) = stack.pop() {
                    debug_assert_eq!(expected, end);
                    if let Some((start, kind)) = start {
                        let full = start..range.end;
                        ranges.push((full.clone(), kind));
                        if skip_scan {
                            scan_skip.push(full);
                        }
                    }
                }
                if matches!(end, TagEnd::Heading(_))
                    && let Some(heading) = heading.take()
                {
                    let candidate = heading
                        .explicit_id
                        .clone()
                        .unwrap_or_else(|| heading.slug.clone());
                    let derived = derive_id(&mut id_map, candidate);
                    if heading.explicit_id.is_none()
                        && !heading.slug.is_empty()
                        && let Some(pos) = heading_insertion_position(source, &heading.range)
                    {
                        injections.push((pos, format!("{{#{derived}}}")));
                    }
                }
            }
            Event::Code(code) => {
                if let Some(heading) = heading.as_mut()
                    && heading.explicit_id.is_none()
                {
                    heading.slug.extend(code.chars().filter_map(slugify));
                }
                ranges.push((range.clone(), SlotKind::InlineCode));
                scan_skip.push(range);
            }
            Event::Text(text) => {
                if let Some(heading) = heading.as_mut()
                    && heading.explicit_id.is_none()
                {
                    heading.slug.extend(text.chars().filter_map(slugify));
                }
            }
            Event::InlineHtml(_) => {
                ranges.push((range.clone(), SlotKind::Inline));
                scan_skip.push(range);
            }
            Event::InlineMath(_)
            | Event::DisplayMath(_)
            | Event::Html(_)
            | Event::FootnoteReference(_) => {
                ranges.push((range, SlotKind::Inline));
            }
            _ => {}
        }
    }

    ranges.extend(scan_bare_urls(source));
    ranges.extend(scan_reference_definitions(source));
    ranges.extend(scan_heading_attributes(source));
    ranges.extend(scan_html_containers(source, &scan_skip));
    let occupied = ranges.clone();
    ranges.extend(scan_unresolved_shortcut_links(source, &occupied));

    injections.sort_by_key(|(pos, _)| *pos);
    let ranges = merge_ranges(ranges);
    let mut text = String::with_capacity(source.len());
    let mut slots = Vec::with_capacity(ranges.len() + injections.len());
    let mut cursor = 0usize;
    let mut injection_index = 0usize;

    let push_anchor = |text: &mut String, slots: &mut Vec<Slot>, injection: &str| {
        let index = slots.len();
        let placeholder = format!("⟦RD{index}⟧");
        text.push_str(&placeholder);
        slots.push(Slot {
            placeholder,
            original: injection.to_string(),
            kind: SlotKind::Anchor,
        });
    };

    for (range, kind) in ranges {
        if range.start < cursor || range.end > source.len() || range.start >= range.end {
            continue;
        }
        while injection_index < injections.len() && injections[injection_index].0 <= range.start {
            let pos = injections[injection_index].0.max(cursor).min(source.len());
            if pos > cursor {
                text.push_str(&source[cursor..pos]);
                cursor = pos;
            }
            push_anchor(&mut text, &mut slots, &injections[injection_index].1);
            injection_index += 1;
        }
        if range.start > cursor {
            text.push_str(&source[cursor..range.start]);
        }
        let index = slots.len();
        let placeholder = format!("⟦RD{index}⟧");
        text.push_str(&placeholder);
        slots.push(Slot {
            placeholder,
            original: source[range.clone()].to_string(),
            kind,
        });
        cursor = range.end;
    }
    while injection_index < injections.len() {
        let pos = injections[injection_index].0.max(cursor).min(source.len());
        if pos > cursor {
            text.push_str(&source[cursor..pos]);
            cursor = pos;
        }
        push_anchor(&mut text, &mut slots, &injections[injection_index].1);
        injection_index += 1;
    }
    if cursor < source.len() {
        text.push_str(&source[cursor..]);
    }

    Masked { text, slots }
}

/// Removes valid placeholders without requiring every slot to be present.
///
/// Used only to diagnose structural problems when strict unmasking fails.
pub fn unmask_lossy(translated: &str, slots: &[Slot]) -> String {
    let mut out = String::with_capacity(translated.len());
    let mut rest = translated;
    while let Some(start) = rest.find('⟦') {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let Some(end) = after.find('⟧') else {
            out.push_str(after);
            return out;
        };
        let token_end = end + '⟧'.len_utf8();
        let token = &after[..token_end];
        match parse_placeholder(token).and_then(|index| slots.get(index)) {
            Some(slot) => out.push_str(&slot.original),
            None => out.push_str(token),
        }
        rest = &after[token_end..];
    }
    out.push_str(rest);
    out
}

/// Returns true when `masked_text` contains text outside placeholder tokens.
pub fn has_unmasked_text(masked_text: &str) -> bool {
    let mut rest = masked_text;
    let mut has_text = false;
    while let Some(start) = rest.find('⟦') {
        if rest[..start].chars().any(|ch| ch.is_ascii_alphabetic()) {
            has_text = true;
            break;
        }
        let after = &rest[start..];
        if let Some(end) = after.find('⟧') {
            rest = &after[end + '⟧'.len_utf8()..];
        } else {
            rest = after;
            break;
        }
    }
    if !has_text && rest.chars().any(|ch| ch.is_ascii_alphabetic()) {
        has_text = true;
    }
    has_text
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
        if seen[index] && !slot.kind.allows_repeat() {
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

fn merge_ranges(mut ranges: Vec<(Range<usize>, SlotKind)>) -> Vec<(Range<usize>, SlotKind)> {
    ranges.retain(|(range, _)| range.start < range.end);
    ranges.sort_by_key(|(range, _)| (range.start, range.end));
    let mut merged: Vec<(Range<usize>, SlotKind)> = Vec::new();
    for (range, kind) in ranges {
        if let Some((last, last_kind)) = merged.last_mut()
            && range.start <= last.end
        {
            last.end = last.end.max(range.end);
            *last_kind = last_kind.merge(kind);
        } else {
            merged.push((range, kind));
        }
    }
    merged
}

pub(crate) fn is_url_terminator(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(ch, '<' | '>' | '"' | '\'' | ')' | ']' | '}')
        || matches!(
            ch as u32,
            // General punctuation, CJK symbols/punctuation, and fullwidth forms.
            0x2010..=0x2027 | 0x3000..=0x303F | 0xFF00..=0xFFEF
        )
}

fn scan_bare_urls(source: &str) -> Vec<(Range<usize>, SlotKind)> {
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
            if is_url_terminator(ch) {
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
            ranges.push((start..end, SlotKind::Link));
        }
        cursor = end.max(start + scheme_len);
    }
    ranges
}

fn footnote_marker_end(source: &str, start: usize) -> Option<usize> {
    let rest = source.get(start..)?;
    if !rest.starts_with("[^") {
        return None;
    }
    let close = rest.find("]:")?;
    Some(start + close + 2)
}

fn slugify(c: char) -> Option<char> {
    if c.is_alphanumeric() || c == '-' || c == '_' {
        if c.is_ascii() {
            Some(c.to_ascii_lowercase())
        } else {
            Some(c)
        }
    } else if c.is_whitespace() && c.is_ascii() {
        Some('-')
    } else {
        None
    }
}

fn is_default_id(id: &str) -> bool {
    matches!(
        id,
        "help"
            | "settings"
            | "not-displayed"
            | "alternative-display"
            | "search"
            | "crate-search"
            | "crate-search-div"
            | "themeStyle"
            | "settings-menu"
            | "help-button"
            | "sidebar-button"
            | "main-content"
            | "toggle-all-docs"
            | "all-types"
            | "default-settings"
            | "sidebar-vars"
            | "copy-path"
            | "rustdoc-toc"
            | "rustdoc-modnav"
            | "fields"
            | "variants"
            | "implementors-list"
            | "synthetic-implementors-list"
            | "foreign-impls"
            | "implementations"
            | "trait-implementations"
            | "synthetic-implementations"
            | "blanket-implementations"
            | "required-associated-types"
            | "provided-associated-types"
            | "provided-associated-consts"
            | "required-associated-consts"
            | "required-methods"
            | "provided-methods"
            | "dyn-compatibility"
            | "implementors"
            | "synthetic-implementors"
            | "implementations-list"
            | "trait-implementations-list"
            | "synthetic-implementations-list"
            | "blanket-implementations-list"
            | "deref-methods"
            | "layout"
            | "aliased-type"
    )
}

fn derive_id(map: &mut HashMap<String, usize>, candidate: String) -> String {
    let id = match map.get_mut(&candidate) {
        None => {
            if is_default_id(&candidate) {
                let id = format!("{candidate}-1");
                map.insert(candidate, 2);
                id
            } else {
                candidate
            }
        }
        Some(next) => {
            let id = format!("{candidate}-{next}");
            *next += 1;
            id
        }
    };
    map.insert(id.clone(), 1);
    id
}

#[derive(Debug, Clone)]
struct HeadingRecord {
    range: Range<usize>,
    level: u8,
    explicit_id: Option<String>,
    slug: String,
}

fn collect_headings(source: &str) -> Vec<HeadingRecord> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_HEADING_ATTRIBUTES;
    let mut headings = Vec::new();
    let mut current: Option<HeadingRecord> = None;
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { level, id, .. }) => {
                current = Some(HeadingRecord {
                    range,
                    level: level as u8,
                    explicit_id: id.map(|id| id.to_string()),
                    slug: String::new(),
                });
            }
            Event::Text(text) => {
                if let Some(heading) = current.as_mut()
                    && heading.explicit_id.is_none()
                {
                    heading.slug.extend(text.chars().filter_map(slugify));
                }
            }
            Event::Code(code) => {
                if let Some(heading) = current.as_mut()
                    && heading.explicit_id.is_none()
                {
                    heading.slug.extend(code.chars().filter_map(slugify));
                }
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(heading) = current.take() {
                    headings.push(heading);
                }
            }
            _ => {}
        }
    }
    headings
}

/// Ensures translated Markdown headings keep the anchors rustdoc generates for
/// the source headings.
///
/// `md::mask` injects explicit `{#slug}` attributes when translating, but
/// imported or older translations may lack them. Without the attributes,
/// rustdoc derives IDs from the translated text and links to source headings
/// break. Headings are paired in order; if the translation heading structure
/// does not match the source, it is returned unchanged.
pub fn ensure_heading_anchors(source: &str, translation: &str) -> String {
    let source_headings = collect_headings(source);
    let target_headings = collect_headings(translation);
    if source_headings.len() != target_headings.len() {
        return translation.to_string();
    }
    if source_headings
        .iter()
        .zip(&target_headings)
        .any(|(source, target)| source.level != target.level)
    {
        return translation.to_string();
    }
    let mut id_map = HashMap::new();
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    for (source, target) in source_headings.iter().zip(&target_headings) {
        let candidate = source
            .explicit_id
            .clone()
            .unwrap_or_else(|| source.slug.clone());
        let derived = derive_id(&mut id_map, candidate);
        if derived.is_empty() {
            continue;
        }
        if let Some(existing) = &target.explicit_id {
            if existing == &derived {
                continue;
            }
            if let Some(attr_range) = heading_attribute_range(translation, &target.range) {
                edits.push((attr_range, format!("{{#{derived}}}")));
            }
            continue;
        }
        if let Some(position) = heading_insertion_position(translation, &target.range) {
            edits.push((position..position, format!("{{#{derived}}}")));
        }
    }
    if edits.is_empty() {
        return translation.to_string();
    }
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    let mut out = String::with_capacity(translation.len() + edits.len() * 12);
    let mut cursor = 0usize;
    for (range, replacement) in edits {
        if range.start < cursor {
            continue;
        }
        out.push_str(&translation[cursor..range.start]);
        out.push_str(&replacement);
        cursor = range.end;
    }
    out.push_str(&translation[cursor..]);
    out
}

fn heading_attribute_range(source: &str, range: &Range<usize>) -> Option<Range<usize>> {
    let slice = source.get(range.clone())?;
    let trimmed = slice.trim_end_matches(['\n', '\r', ' ', '\t']);
    let end = range.start + trimmed.len();
    let open = source.get(range.start..end)?.rfind("{#")?;
    let close = source.get(range.start + open..end)?.find('}')?;
    let start = range.start + open;
    let finish = start + close + 1;
    Some(start..finish)
}

fn heading_insertion_position(source: &str, range: &Range<usize>) -> Option<usize> {
    let slice = source.get(range.clone())?;
    let trimmed = slice.trim_end_matches(['\n', '\r']);
    let last_line = trimmed.rsplit('\n').next().unwrap_or(trimmed);
    if is_setext_underline(last_line) {
        // Insert at the end of the last content line, before the underline.
        let newline = trimmed.rfind('\n')?;
        let insert = if newline > 0 && trimmed.as_bytes()[newline - 1] == b'\r' {
            newline - 1
        } else {
            newline
        };
        Some(range.start + insert)
    } else {
        // ATX heading, possibly inside a list or block quote.
        Some(range.start + trimmed.len())
    }
}

fn is_setext_underline(line: &str) -> bool {
    let stripped = line.trim_start_matches([' ', '\t', '>']).trim_end();
    !stripped.is_empty()
        && (stripped.chars().all(|ch| ch == '=') || stripped.chars().all(|ch| ch == '-'))
}

fn scan_reference_definitions(source: &str) -> Vec<(Range<usize>, SlotKind)> {
    let lines: Vec<(usize, &str)> = {
        let mut lines = Vec::new();
        let mut offset = 0;
        for line in source.split_inclusive('\n') {
            lines.push((offset, line));
            offset += line.len();
        }
        lines
    };
    let mut ranges = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let (line_start, line) = lines[index];
        let trimmed = line.trim_start();
        let candidate = if let Some(rest) = trimmed.strip_prefix('[') {
            rest.find("]:").and_then(|close| {
                let label = &rest[..close];
                (!label.is_empty() && !label.starts_with('^')).then_some(close)
            })
        } else {
            None
        };
        if candidate.is_none() {
            index += 1;
            continue;
        }
        let mut end = line_start + line.len();
        let mut next = index + 1;
        while next < lines.len() {
            let (next_start, next_line) = lines[next];
            if next_line.trim().is_empty()
                || !(next_line.starts_with(' ') || next_line.starts_with('\t'))
            {
                break;
            }
            end = next_start + next_line.len();
            next += 1;
        }
        ranges.push((line_start..end, SlotKind::Block));
        index = next;
    }
    ranges
}

fn scan_heading_attributes(source: &str) -> Vec<(Range<usize>, SlotKind)> {
    let mut ranges = Vec::new();
    let mut cursor = 0;
    while let Some(relative) = source[cursor..].find("{#") {
        let start = cursor + relative;
        let Some(relative_end) = source[start..].find('}') else {
            break;
        };
        let end = start + relative_end + 1;
        ranges.push((start..end, SlotKind::Inline));
        cursor = end;
    }
    ranges
}

fn scan_unresolved_shortcut_links(
    source: &str,
    occupied: &[(Range<usize>, SlotKind)],
) -> Vec<(Range<usize>, SlotKind)> {
    let bytes = source.as_bytes();
    let mut ranges = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if let Some((range, _)) = occupied
            .iter()
            .find(|(range, _)| range.start <= i && i < range.end)
        {
            i = range.end;
            continue;
        }
        match bytes[i] {
            b'\\' => {
                i += 2;
                continue;
            }
            b'[' => {
                if bytes.get(i + 1) != Some(&b'^') {
                    stack.push(i);
                }
            }
            b']' => {
                if let Some(open) = stack.pop()
                    && open + 1 < i
                {
                    ranges.push((open..i + 1, SlotKind::Link));
                }
            }
            _ => {}
        }
        i += 1;
    }
    ranges
}

const HTML_CONTAINER_TAGS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "details",
    "dialog",
    "div",
    "dl",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "main",
    "menu",
    "nav",
    "ol",
    "p",
    "pre",
    "script",
    "section",
    "style",
    "summary",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "tr",
    "ul",
];

fn scan_html_containers(source: &str, skip: &[Range<usize>]) -> Vec<(Range<usize>, SlotKind)> {
    let mut ranges = Vec::new();
    let bytes = source.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if source[i..].starts_with("<!--") {
            if let Some(close) = source[i + 4..].find("-->") {
                i += 4 + close + 3;
            } else {
                break;
            }
            continue;
        }
        if skip.iter().any(|range| range.start <= i && i < range.end) {
            i += 1;
            continue;
        }
        let Some((name, tag_end, closing, self_closing)) = parse_html_tag(source, i) else {
            i += 1;
            continue;
        };
        if closing || self_closing || !HTML_CONTAINER_TAGS.contains(&name.as_str()) {
            i = tag_end;
            continue;
        }
        if let Some(close_end) = find_matching_html_close(source, tag_end, &name) {
            let mut end = close_end;
            if source[end..].starts_with("\r\n") {
                end += 2;
            } else if source[end..].starts_with('\n') {
                end += 1;
            }
            ranges.push((i..end, SlotKind::Block));
            i = end;
        } else {
            i = tag_end;
        }
    }
    ranges
}

/// Returns (lowercase tag name, end offset after `>`, is closing, self-closing).
fn parse_html_tag(source: &str, start: usize) -> Option<(String, usize, bool, bool)> {
    let bytes = source.as_bytes();
    let mut i = start + 1;
    let closing = bytes.get(i) == Some(&b'/');
    if closing {
        i += 1;
    }
    if i >= bytes.len() || !bytes[i].is_ascii_alphabetic() {
        return None;
    }
    let name_start = i;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
        i += 1;
    }
    let name = source[name_start..i].to_ascii_lowercase();
    let mut quote: Option<u8> = None;
    let mut last_non_ws = b' ';
    while i < bytes.len() {
        let byte = bytes[i];
        if let Some(active) = quote {
            if byte == active {
                quote = None;
            }
        } else if byte == b'"' || byte == b'\'' {
            quote = Some(byte);
        } else if byte == b'>' {
            let self_closing = last_non_ws == b'/';
            return Some((name, i + 1, closing, self_closing));
        } else if !byte.is_ascii_whitespace() {
            last_non_ws = byte;
        }
        i += 1;
    }
    None
}

fn find_matching_html_close(source: &str, mut i: usize, name: &str) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut depth = 1usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if source[i..].starts_with("<!--") {
            if let Some(close) = source[i + 4..].find("-->") {
                i += 4 + close + 3;
                continue;
            }
            return None;
        }
        let Some((tag_name, tag_end, closing, self_closing)) = parse_html_tag(source, i) else {
            i += 1;
            continue;
        };
        if tag_name == name {
            if closing {
                depth -= 1;
                if depth == 0 {
                    return Some(tag_end);
                }
            } else if !self_closing {
                depth += 1;
            }
        }
        i = tag_end;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_inline_code_is_expanded() {
        let masked = mask("If the cursor is pointing at a `Ident`, returns it.");
        assert_eq!(masked.slots.len(), 1);
        assert_eq!(masked.slots[0].kind, SlotKind::InlineCode);

        let placeholder = &masked.slots[0].placeholder;
        let translated = format!("如果光标指向一个{placeholder}，则返回该{placeholder}。");
        let unmasked = unmask(&translated, &masked.slots).expect("inline repeats are allowed");
        assert_eq!(unmasked, "如果光标指向一个`Ident`，则返回该`Ident`。");
    }

    #[test]
    fn repeated_block_is_rejected() {
        let masked = mask("Example:\n\n```rust\nlet value = 1;\n```\n");
        assert_eq!(masked.slots.len(), 1);
        assert_eq!(masked.slots[0].kind, SlotKind::Block);

        let placeholder = &masked.slots[0].placeholder;
        let translated = format!("示例：\n\n{placeholder}\n\n{placeholder}\n");
        let error = unmask(&translated, &masked.slots).expect_err("block repeats are rejected");
        assert!(error.contains("appears more than once"), "{error}");
    }

    #[test]
    fn missing_inline_code_is_rejected() {
        let masked = mask("Returns a `Span`.");
        assert_eq!(masked.slots.len(), 1);
        let error =
            unmask("返回一个范围。", &masked.slots).expect_err("missing slots are rejected");
        assert!(error.contains("is missing"), "{error}");
    }

    #[test]
    fn autolinks_are_protected_whole() {
        let masked = mask("See <https://example.com/a> and https://example.com/b.");
        let originals: Vec<&str> = masked
            .slots
            .iter()
            .map(|slot| slot.original.as_str())
            .collect();
        assert_eq!(
            originals,
            ["<https://example.com/a>", "https://example.com/b"]
        );
        assert_eq!(masked.text, "See ⟦RD0⟧ and ⟦RD1⟧.");
    }

    #[test]
    fn bare_url_stops_at_fullwidth_punctuation() {
        let masked = mask("参见 https://example.com/a。");
        assert_eq!(masked.slots.len(), 1);
        assert_eq!(masked.slots[0].original, "https://example.com/a");
        assert_eq!(masked.text, "参见 ⟦RD0⟧。");
    }

    #[test]
    fn unresolved_shortcut_links_are_protected_whole() {
        let masked = mask("See [`Vec`] and [Foo].");
        let originals: Vec<&str> = masked
            .slots
            .iter()
            .map(|slot| slot.original.as_str())
            .collect();
        assert_eq!(originals, ["[`Vec`]", "[Foo]"]);
        assert_eq!(masked.text, "See ⟦RD0⟧ and ⟦RD1⟧.");
    }

    #[test]
    fn html_container_spanning_a_blank_line_is_protected_whole() {
        let source = "<div class=\"warning\">\n\nDo not translate **this**.\n\n</div>\n";
        let masked = mask(source);
        assert_eq!(masked.slots.len(), 1);
        assert_eq!(masked.slots[0].kind, SlotKind::Block);
        assert_eq!(masked.slots[0].original, source);
    }

    #[test]
    fn footnote_definition_marker_is_protected_but_body_is_not() {
        let masked = mask("See[^1].\n\n[^1]: First line body.\n    continuation line.\n");
        assert!(masked.text.contains("First line body."), "{}", masked.text);
        assert!(
            masked.text.contains("continuation line."),
            "{}",
            masked.text
        );
        assert!(
            masked.slots.iter().any(|slot| slot.original == "[^1]:"),
            "{:?}",
            masked.slots
        );
    }

    #[test]
    fn ensure_heading_anchors_restores_source_slugs() {
        let source = "# Supported Rust versions\n\n## Example\n\n## Example\n\nSetext\n======\n";
        let translation = "# 支持的 Rust 版本\n\n## 示例\n\n## 示例\n\n集异\n======\n";
        let fixed = ensure_heading_anchors(source, translation);
        assert_eq!(
            fixed,
            "# 支持的 Rust 版本{#supported-rust-versions}\n\n## 示例{#example}\n\n## 示例{#example-1}\n\n集异{#setext}\n======\n"
        );
        assert_eq!(ensure_heading_anchors(source, &fixed), fixed);
    }

    #[test]
    fn ensure_heading_anchors_replaces_mismatched_attributes() {
        let source = "# Example\n";
        let translation = "# 示例 {#wrong}\n";
        assert_eq!(
            ensure_heading_anchors(source, translation),
            "# 示例 {#example}\n"
        );
    }

    #[test]
    fn ensure_heading_anchors_skips_mismatched_heading_structure() {
        let source = "# Example\n";
        let translation = "# 示例\n\n## 额外\n";
        assert_eq!(ensure_heading_anchors(source, translation), translation);
    }

    #[test]
    fn heading_anchors_support_setext_and_container_prefixes() {
        let source =
            "> # Quoted heading\n>\n> text\n\n- # List heading\n\nSetext heading\n==============\n";
        let masked = mask(source);
        let unmasked = unmask(&masked.text, &masked.slots).unwrap();
        assert_eq!(
            unmasked,
            "> # Quoted heading{#quoted-heading}\n>\n> text\n\n- # List heading{#list-heading}\n\nSetext heading{#setext-heading}\n==============\n"
        );
    }

    #[test]
    fn heading_anchors_follow_rustdoc_slug_and_dedup_rules() {
        let masked = mask("# Example\n\n# Example\n\n# Search\n\n## Title {#custom}\n");
        let anchors: Vec<&str> = masked
            .slots
            .iter()
            .filter(|slot| slot.kind == SlotKind::Anchor)
            .map(|slot| slot.original.as_str())
            .collect();
        assert_eq!(anchors, ["{#example}", "{#example-1}", "{#search-1}"]);
    }

    #[test]
    fn multiline_reference_definition_is_protected_whole() {
        let source = "[a]:\n  https://example.com\n  \"Title\"\n\nSee [a].\n";
        let masked = mask(source);
        assert_eq!(masked.slots.len(), 2);
        assert_eq!(
            masked.slots[0].original,
            "[a]:\n  https://example.com\n  \"Title\"\n"
        );
        assert_eq!(masked.slots[0].kind, SlotKind::Block);
        assert_eq!(masked.slots[1].original, "[a]");
        assert_eq!(masked.slots[1].kind, SlotKind::Link);
        assert_eq!(masked.text, "⟦RD0⟧\nSee ⟦RD1⟧.\n");
    }
}
