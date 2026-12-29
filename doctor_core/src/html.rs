//! HTML-level validation for rustdoc output.
//!
//! The checker scans generated pages for duplicate IDs, unresolved internal
//! fragments, and missing relative link targets. Script and style contents are
//! ignored because they contain JavaScript template literals and CSS, not
//! navigable anchors.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlIssue {
    pub file: PathBuf,
    pub check: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Default)]
pub struct HtmlReport {
    pub files: usize,
    pub links: usize,
    pub redirects: usize,
    pub issues: Vec<HtmlIssue>,
}

/// Options for validating a generated documentation site.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HtmlCheckOptions {
    /// Optional GitHub Pages project base path such as `/rustdocs-zh/`.
    ///
    /// When set, root-absolute links must start with this prefix; the prefix
    /// is stripped before resolving the target under the site root.
    pub base_path: Option<String>,
}

impl HtmlReport {
    pub fn passed(&self) -> bool {
        self.issues.is_empty()
    }
}

pub fn check_dir(root: &Path) -> Result<HtmlReport, String> {
    check_dir_with_options(root, &HtmlCheckOptions::default())
}

/// Validate the whole site rooted at `root` using an optional Pages base path.
pub fn check_site(root: &Path, base_path: Option<&str>) -> Result<HtmlReport, String> {
    check_dir_with_options(
        root,
        &HtmlCheckOptions {
            base_path: base_path.map(str::to_string),
        },
    )
}

pub fn check_dir_with_options(
    root: &Path,
    options: &HtmlCheckOptions,
) -> Result<HtmlReport, String> {
    let base_path = normalize_base_path(options.base_path.as_deref());
    let mut files = Vec::new();
    collect_html_files(root, &mut files)?;
    files.sort();

    let mut pages: HashMap<PathBuf, HashSet<String>> = HashMap::new();
    let mut issues = Vec::new();

    for file in &files {
        let canonical =
            fs::canonicalize(file).map_err(|error| format!("{}: {error}", file.display()))?;
        let text =
            fs::read_to_string(file).map_err(|error| format!("{}: {error}", file.display()))?;
        let scan = scan_html(&text);
        let mut seen = HashSet::new();
        let mut ids = HashSet::new();
        for id in scan.ids {
            if seen.insert(id.clone()) {
                ids.insert(id);
            } else {
                issues.push(HtmlIssue {
                    file: file.clone(),
                    check: "duplicate_id",
                    message: format!("duplicate id {id:?}"),
                });
            }
        }
        pages.insert(canonical, ids);
    }

    let mut links = 0usize;
    let mut redirects = 0usize;
    for file in &files {
        let canonical =
            fs::canonicalize(file).map_err(|error| format!("{}: {error}", file.display()))?;
        let text =
            fs::read_to_string(file).map_err(|error| format!("{}: {error}", file.display()))?;
        let scan = scan_html(&text);
        let current_ids = pages.get(&canonical);

        for raw_href in scan.links {
            match check_link(
                root,
                file,
                &canonical,
                current_ids,
                &pages,
                base_path.as_deref(),
                &raw_href,
                false,
            ) {
                LinkOutcome::Skipped => {}
                LinkOutcome::Ok => links += 1,
                LinkOutcome::Issue(issue) => {
                    links += 1;
                    issues.push(issue);
                }
            }
        }
        for raw_redirect in scan.redirects {
            match check_link(
                root,
                file,
                &canonical,
                current_ids,
                &pages,
                base_path.as_deref(),
                &raw_redirect,
                true,
            ) {
                LinkOutcome::Skipped => {}
                LinkOutcome::Ok => redirects += 1,
                LinkOutcome::Issue(issue) => {
                    redirects += 1;
                    issues.push(issue);
                }
            }
        }
    }

    issues.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then_with(|| a.check.cmp(b.check))
            .then_with(|| a.message.cmp(&b.message))
    });
    issues.dedup();
    Ok(HtmlReport {
        files: files.len(),
        links,
        redirects,
        issues,
    })
}

enum LinkOutcome {
    Skipped,
    Ok,
    Issue(HtmlIssue),
}

fn normalize_base_path(base_path: Option<&str>) -> Option<String> {
    let trimmed = base_path?.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return None;
    }
    let mut out = String::with_capacity(trimmed.len() + 2);
    if !trimmed.starts_with('/') {
        out.push('/');
    }
    out.push_str(trimmed.trim_end_matches('/'));
    out.push('/');
    Some(out)
}

#[allow(clippy::too_many_arguments)]
fn check_link(
    root: &Path,
    file: &Path,
    canonical: &Path,
    current_ids: Option<&HashSet<String>>,
    pages: &HashMap<PathBuf, HashSet<String>>,
    base_path: Option<&str>,
    raw_href: &str,
    is_redirect: bool,
) -> LinkOutcome {
    let href = raw_href.trim();
    if href.is_empty()
        || href == "#"
        || is_external_href(href)
        || href.contains("${")
        || href.contains("{{")
    {
        return LinkOutcome::Skipped;
    }
    let (before_fragment, fragment) = match href.split_once('#') {
        Some((before, fragment)) => (before, Some(fragment)),
        None => (href, None),
    };
    let path_part = before_fragment
        .split_once('?')
        .map_or(before_fragment, |(path, _)| path);

    let (target_path, display_target) = if path_part.is_empty() {
        (canonical.to_path_buf(), file.to_path_buf())
    } else {
        let decoded = percent_decode(path_part);
        let mut candidate = if let Some(base) = base_path
            && decoded.starts_with('/')
        {
            let stripped = if let Some(rest) = decoded.strip_prefix(base) {
                rest
            } else if decoded == base.trim_end_matches('/') {
                ""
            } else {
                return LinkOutcome::Issue(HtmlIssue {
                    file: file.to_path_buf(),
                    check: "missing_base_path",
                    message: format!(
                        "root-absolute link {href:?} does not start with base path {base:?}"
                    ),
                });
            };
            root.join(stripped)
        } else if let Some(relative) = decoded.strip_prefix('/') {
            root.join(relative)
        } else {
            canonical
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(&decoded)
        };
        if decoded.ends_with('/')
            || candidate.is_dir()
            || (path_part.starts_with('/') && path_part.ends_with('/'))
        {
            candidate = candidate.join("index.html");
        }
        match fs::canonicalize(&candidate) {
            Ok(path) => {
                let display = candidate;
                (path, display)
            }
            Err(_) => {
                if !is_optional_rustdoc_root_index(root, file, &decoded) {
                    let (check, prefix) = if is_redirect {
                        ("missing_redirect", "missing redirect target")
                    } else {
                        ("missing_link", "missing link target")
                    };
                    return LinkOutcome::Issue(HtmlIssue {
                        file: file.to_path_buf(),
                        check,
                        message: format!("{prefix} {href:?}"),
                    });
                }
                return LinkOutcome::Ok;
            }
        }
    };

    let Some(fragment) = fragment else {
        return LinkOutcome::Ok;
    };
    if fragment.is_empty() {
        return LinkOutcome::Ok;
    }
    let decoded_fragment = percent_decode(fragment);
    let target_ids = if target_path == canonical {
        current_ids
    } else {
        pages.get(&target_path)
    };
    let Some(target_ids) = target_ids else {
        return LinkOutcome::Issue(HtmlIssue {
            file: file.to_path_buf(),
            check: "missing_fragment",
            message: format!(
                "missing fragment #{decoded_fragment} in {} (href {href:?})",
                display_target.display()
            ),
        });
    };
    if has_fragment(target_ids, fragment, &decoded_fragment) {
        return LinkOutcome::Ok;
    }
    if is_source_line_range(&decoded_fragment, target_ids) {
        return LinkOutcome::Ok;
    }
    LinkOutcome::Issue(HtmlIssue {
        file: file.to_path_buf(),
        check: "missing_fragment",
        message: format!(
            "missing fragment #{decoded_fragment} in {} (href {href:?})",
            display_target.display()
        ),
    })
}

pub(crate) fn collect_html_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let metadata = fs::metadata(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    if !metadata.is_dir() {
        return Err(format!("{}: not a directory", dir.display()));
    }
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|error| format!("{}: {error}", dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("{}: {error}", dir.display()))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|error| format!("{}: {error}", path.display()))?;
        if file_type.is_dir() {
            collect_html_files(&path, out)?;
        } else if file_type.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("html"))
        {
            out.push(path);
        }
    }
    Ok(())
}

/// Single-crate rustdoc output has no root `index.html` unless
/// `--enable-index-page` is passed, but its fixed `help.html` and
/// `settings.html` pages always link back to `./index.html`.
fn is_optional_rustdoc_root_index(root: &Path, file: &Path, target: &str) -> bool {
    if target != "./index.html" && target != "index.html" {
        return false;
    }
    let Some(file_name) = file.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if !matches!(file_name, "help.html" | "settings.html") {
        return false;
    }
    let (Ok(root), Ok(file)) = (fs::canonicalize(root), fs::canonicalize(file)) else {
        return false;
    };
    file.parent() == Some(root.as_path())
}

fn has_fragment(ids: &HashSet<String>, raw: &str, decoded: &str) -> bool {
    if ids.contains(raw) || ids.contains(decoded) {
        return true;
    }
    ids.iter().any(|id| percent_decode(id) == decoded)
}

/// Returns whether `fragment` resolves on a page with the given IDs, using the
/// same rules as `check-html` (percent decoding and source line ranges).
pub(crate) fn fragment_matches(ids: &HashSet<String>, fragment: &str) -> bool {
    if fragment.is_empty() {
        return true;
    }
    let decoded = percent_decode(fragment);
    has_fragment(ids, fragment, &decoded) || is_source_line_range(&decoded, ids)
}

fn is_external_href(href: &str) -> bool {
    let lower = href.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("//")
        || lower.starts_with("mailto:")
        || lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("tel:")
}

fn is_source_line_range(fragment: &str, ids: &HashSet<String>) -> bool {
    let Some((start, end)) = fragment.split_once('-') else {
        return false;
    };
    !start.is_empty()
        && !end.is_empty()
        && start.bytes().all(|byte| byte.is_ascii_digit())
        && end.bytes().all(|byte| byte.is_ascii_digit())
        && ids.contains(start)
        && ids.contains(end)
}

#[derive(Default)]
struct PageScan {
    ids: Vec<String>,
    links: Vec<String>,
    redirects: Vec<String>,
}

pub(crate) fn scan_page_ids(html: &str) -> Vec<String> {
    scan_html(html).ids
}

pub(crate) enum HrefAction {
    Keep,
    Set(String),
    Remove,
}

/// Rewrites `href` attribute values on real HTML tags while leaving script,
/// style, comments, and all other bytes untouched.
pub(crate) fn rewrite_hrefs<F>(html: &str, mut action: F) -> Result<String, String>
where
    F: FnMut(&str, &str) -> Result<HrefAction, String>,
{
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut edits: Vec<(usize, usize, Option<String>)> = Vec::new();
    let mut i = 0usize;

    while i < len {
        let Some(relative) = html[i..].find('<') else {
            break;
        };
        i += relative;
        if html[i..].starts_with("<!--") {
            if let Some(end) = html[i + 4..].find("-->") {
                i += 4 + end + 3;
            } else {
                break;
            }
            continue;
        }
        if html[i..].starts_with("<!") || html[i..].starts_with("<?") {
            if let Some(end) = html[i..].find('>') {
                i += end + 1;
            } else {
                break;
            }
            continue;
        }
        let mut j = i + 1;
        if j < len && bytes[j] == b'/' {
            if let Some(end) = html[i..].find('>') {
                i += end + 1;
            } else {
                break;
            }
            continue;
        }
        if j >= len || !bytes[j].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let name_start = j;
        while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-' || bytes[j] == b':')
        {
            j += 1;
        }
        let tag_name = html[name_start..j].to_ascii_lowercase();
        let mut tag_edits: Vec<(usize, usize, Option<String>)> = Vec::new();

        while j < len {
            let ws_start = j;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= len {
                break;
            }
            if bytes[j] == b'>' {
                j += 1;
                break;
            }
            if bytes[j] == b'/' {
                j += 1;
                continue;
            }
            let attr_start = j;
            while j < len
                && !bytes[j].is_ascii_whitespace()
                && !matches!(bytes[j], b'=' | b'>' | b'/')
            {
                j += 1;
            }
            if j == attr_start {
                j += 1;
                continue;
            }
            let attr_name = html[attr_start..j].to_ascii_lowercase();
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let mut value_range: Option<(usize, usize, Option<u8>)> = None;
            if j < len && bytes[j] == b'=' {
                j += 1;
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < len {
                    if bytes[j] == b'"' || bytes[j] == b'\'' {
                        let quote = bytes[j];
                        j += 1;
                        let start = j;
                        while j < len && bytes[j] != quote {
                            j += 1;
                        }
                        let end = j;
                        if j < len {
                            j += 1;
                        }
                        value_range = Some((start, end, Some(quote)));
                    } else {
                        let start = j;
                        while j < len
                            && !bytes[j].is_ascii_whitespace()
                            && bytes[j] != b'>'
                            && bytes[j] != b'/'
                        {
                            j += 1;
                        }
                        value_range = Some((start, j, None));
                    }
                }
            }
            if attr_name == "href"
                && let Some((start, end, quote)) = value_range
            {
                let decoded = decode_entities(&html[start..end]);
                match action(&tag_name, &decoded)? {
                    HrefAction::Keep => {}
                    HrefAction::Set(value) => {
                        tag_edits.push((start, end, Some(escape_attr_value(&value, quote))));
                    }
                    HrefAction::Remove => {
                        let attr_end = if quote.is_some() && end < len {
                            end + 1
                        } else {
                            end
                        };
                        tag_edits.push((ws_start, attr_end, None));
                    }
                }
            }
        }

        edits.extend(tag_edits);
        if tag_name == "script" || tag_name == "style" {
            let closing = format!("</{tag_name}");
            if let Some(close) = find_closing_tag(html, &closing, j) {
                if let Some(end) = html[close..].find('>') {
                    i = close + end + 1;
                } else {
                    break;
                }
            } else {
                break;
            }
        } else {
            i = j;
        }
    }

    if edits.is_empty() {
        return Ok(html.to_string());
    }
    edits.sort_by_key(|(start, _, _)| *start);
    let mut out = String::with_capacity(html.len());
    let mut cursor = 0usize;
    for (start, end, replacement) in edits {
        if start < cursor || end > html.len() {
            continue;
        }
        out.push_str(&html[cursor..start]);
        if let Some(replacement) = replacement {
            out.push_str(&replacement);
        }
        cursor = end;
    }
    out.push_str(&html[cursor..]);
    Ok(out)
}

fn escape_attr_value(value: &str, quote: Option<u8>) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if quote == Some(b'"') => out.push_str("&quot;"),
            '\'' if quote == Some(b'\'') => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn scan_html(html: &str) -> PageScan {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut scan = PageScan::default();
    let mut i = 0usize;

    while i < len {
        let Some(relative) = html[i..].find('<') else {
            break;
        };
        i += relative;
        if html[i..].starts_with("<!--") {
            if let Some(end) = html[i + 4..].find("-->") {
                i += 4 + end + 3;
            } else {
                break;
            }
            continue;
        }
        if html[i..].starts_with("<!") || html[i..].starts_with("<?") {
            if let Some(end) = html[i..].find('>') {
                i += end + 1;
            } else {
                break;
            }
            continue;
        }
        let mut j = i + 1;
        if j < len && bytes[j] == b'/' {
            if let Some(end) = html[i..].find('>') {
                i += end + 1;
            } else {
                break;
            }
            continue;
        }
        if j >= len || !bytes[j].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let name_start = j;
        while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-' || bytes[j] == b':')
        {
            j += 1;
        }
        let tag_name = html[name_start..j].to_ascii_lowercase();
        let mut attr_id: Option<String> = None;
        let mut attr_href: Option<String> = None;
        let mut attr_http_equiv: Option<String> = None;
        let mut attr_content: Option<String> = None;

        while j < len {
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= len {
                break;
            }
            if bytes[j] == b'>' {
                j += 1;
                break;
            }
            if bytes[j] == b'/' {
                j += 1;
                continue;
            }
            let attr_start = j;
            while j < len
                && !bytes[j].is_ascii_whitespace()
                && !matches!(bytes[j], b'=' | b'>' | b'/')
            {
                j += 1;
            }
            if j == attr_start {
                j += 1;
                continue;
            }
            let attr_name = html[attr_start..j].to_ascii_lowercase();
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let mut value = None;
            if j < len && bytes[j] == b'=' {
                j += 1;
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < len {
                    if bytes[j] == b'"' || bytes[j] == b'\'' {
                        let quote = bytes[j];
                        j += 1;
                        let value_start = j;
                        while j < len && bytes[j] != quote {
                            j += 1;
                        }
                        value = Some(decode_entities(&html[value_start..j]));
                        if j < len {
                            j += 1;
                        }
                    } else {
                        let value_start = j;
                        while j < len && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>' {
                            j += 1;
                        }
                        value = Some(decode_entities(&html[value_start..j]));
                    }
                }
            }
            if let Some(value) = value {
                if attr_name == "id" && attr_id.is_none() {
                    attr_id = Some(value);
                } else if attr_name == "href" && attr_href.is_none() {
                    attr_href = Some(value);
                } else if attr_name == "http-equiv" && attr_http_equiv.is_none() {
                    attr_http_equiv = Some(value);
                } else if attr_name == "content" && attr_content.is_none() {
                    attr_content = Some(value);
                }
            }
        }

        if tag_name == "script" || tag_name == "style" {
            let closing = format!("</{tag_name}");
            if let Some(close) = find_closing_tag(html, &closing, j) {
                if let Some(end) = html[close..].find('>') {
                    i = close + end + 1;
                } else {
                    break;
                }
            } else {
                break;
            }
            continue;
        }
        if let Some(id) = attr_id
            && !id.is_empty()
        {
            scan.ids.push(id);
        }
        if let Some(href) = attr_href {
            scan.links.push(href);
        }
        if tag_name == "meta"
            && attr_http_equiv
                .as_deref()
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("refresh"))
            && let Some(content) = attr_content
            && let Some(url) = meta_refresh_url(&content)
        {
            scan.redirects.push(url);
        }
        i = j;
    }
    scan
}

fn meta_refresh_url(content: &str) -> Option<String> {
    let trimmed = content.trim();
    let lower = trimmed.to_ascii_lowercase();
    let position = lower.find("url")?;
    let rest = trimmed[position + 3..].trim_start();
    let rest = rest.strip_prefix('=')?.trim();
    let url = rest
        .trim_matches(|ch| matches!(ch, '"' | '\''))
        .trim()
        .to_string();
    if url.is_empty() { None } else { Some(url) }
}

fn find_closing_tag(html: &str, needle: &str, start: usize) -> Option<usize> {
    let haystack = html.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() {
        return Some(start);
    }
    let mut i = start;
    while i + needle.len() <= haystack.len() {
        if haystack[i..i + needle.len()]
            .iter()
            .zip(needle)
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            let after = i + needle.len();
            if after == haystack.len()
                || haystack[after].is_ascii_whitespace()
                || matches!(haystack[after], b'>' | b'/')
            {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

pub(crate) fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(position) = rest.find('&') {
        out.push_str(&rest[..position]);
        let after = &rest[position..];
        if let Some(semicolon) = after.find(';') {
            let entity = &after[1..semicolon];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => {
                    if let Some(hex) = entity
                        .strip_prefix("#x")
                        .or_else(|| entity.strip_prefix("#X"))
                    {
                        u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                    } else if let Some(decimal) = entity.strip_prefix('#') {
                        decimal.parse::<u32>().ok().and_then(char::from_u32)
                    } else {
                        None
                    }
                }
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semicolon + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &after[1..];
    }
    out.push_str(rest);
    out
}

pub(crate) fn percent_decode(input: &str) -> String {
    if !input.contains('%') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2]))
        {
            out.push(high * 16 + low);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn write(dir: &Path, relative: &str, content: &str) {
        let path = dir.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    #[test]
    fn skips_script_style_and_template_literals() {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "index.html",
            r##"<!DOCTYPE html><html><head>
<style>.x { background: url(#missing); }</style>
<script>const f = `<link href="./static.files/${f}">`;</script>
</head><body>
<div id="ok"></div><a href="#ok">ok</a>
<a href="javascript:void(0)">js</a>
</body></html>"##,
        );
        let report = check_dir(dir.path()).unwrap();
        assert_eq!(report.files, 1);
        assert_eq!(report.links, 1);
        assert!(report.passed(), "{:?}", report.issues);
    }

    #[test]
    fn resolves_source_line_ranges_percent_fragments_and_cross_page_links() {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "demo/index.html",
            r##"<div id="译example"></div>
<div id="impl-Borrow%3CT%3E-for-T"></div>
<a href="../src/demo/lib.rs.html#1-2">source</a>
<a href="#%E8%AF%91example">heading</a>
<a href="#impl-Borrow%3CT%3E-for-T">encoded</a>
<a href="detail/index.html#details">detail</a>
"##,
        );
        write(
            dir.path(),
            "src/demo/lib.rs.html",
            r#"<a href=#1 id=1></a><a href=#2 id=2></a>"#,
        );
        write(
            dir.path(),
            "demo/detail/index.html",
            r#"<h2 id="details">Details</h2>"#,
        );
        let report = check_dir(dir.path()).unwrap();
        assert_eq!(report.files, 3);
        assert_eq!(report.links, 6);
        assert!(report.passed(), "{:?}", report.issues);

        write(
            dir.path(),
            "demo/detail/index.html",
            r#"<h2 id="other">Details</h2>"#,
        );
        let report = check_dir(dir.path()).unwrap();
        assert!(
            report.issues.iter().any(
                |issue| issue.check == "missing_fragment" && issue.message.contains("#details")
            ),
            "{:?}",
            report.issues
        );
    }

    #[test]
    fn allows_missing_root_index_only_from_rustdoc_help_and_settings() {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "help.html",
            r#"<a href="./index.html">back</a>"#,
        );
        write(
            dir.path(),
            "settings.html",
            r#"<a href="./index.html">back</a>"#,
        );
        write(
            dir.path(),
            "other.html",
            r#"<a href="./index.html">bad</a>"#,
        );
        let report = check_dir(dir.path()).unwrap();
        assert_eq!(report.issues.len(), 1, "{:?}", report.issues);
        assert_eq!(report.issues[0].check, "missing_link");
        assert!(
            report.issues[0].file.ends_with("other.html"),
            "{:?}",
            report.issues
        );
    }

    #[test]
    fn reports_duplicate_ids_and_missing_targets() {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "index.html",
            r##"<div id="same"></div><div id="same"></div><a href="missing.html#x">x</a><a href="missing.html#x">again</a>"##,
        );
        let report = check_dir(dir.path()).unwrap();
        assert_eq!(report.issues.len(), 2, "{:?}", report.issues);
        assert!(
            report
                .issues
                .iter()
                .any(|issue| issue.check == "duplicate_id")
        );
        assert!(
            report
                .issues
                .iter()
                .any(|issue| issue.check == "missing_link")
        );
    }

    #[test]
    fn base_path_accepts_prefixed_root_links_and_rejects_unprefixed_ones() {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "index.html",
            r##"<a href="docs/demo/index.html#intro">rel</a>
<a href="/repo/docs/demo/index.html#intro">abs</a>
<a href="/repo/">root</a>"##,
        );
        write(
            dir.path(),
            "docs/demo/index.html",
            r##"<h2 id="intro">Intro</h2><a href="../../index.html">up</a>"##,
        );
        let report = check_site(dir.path(), Some("/repo/")).unwrap();
        assert_eq!(report.files, 2);
        assert!(report.passed(), "{:?}", report.issues);

        let report = check_site(dir.path(), Some("/repo")).unwrap();
        assert!(report.passed(), "{:?}", report.issues);

        write(
            dir.path(),
            "index.html",
            r##"<a href="/other/docs/demo/index.html">wrong</a>"##,
        );
        let report = check_site(dir.path(), Some("/repo/")).unwrap();
        assert_eq!(report.issues.len(), 1, "{:?}", report.issues);
        assert_eq!(report.issues[0].check, "missing_base_path");
        assert!(report.issues[0].message.contains("/other/"));
    }

    #[test]
    fn checks_meta_refresh_redirects_and_fragments() {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "index.html",
            r##"<a href="docs/demo/index.html">demo</a>"##,
        );
        write(
            dir.path(),
            "docs/demo/index.html",
            r##"<meta http-equiv="refresh" content="0; url=1.0.0/index.html">"##,
        );
        write(
            dir.path(),
            "docs/demo/1.0.0/index.html",
            r##"<meta http-equiv="refresh" content="0; url=demo/index.html#top">
<a href="demo/fn.f.html#missing">bad fragment</a>"##,
        );
        write(
            dir.path(),
            "docs/demo/1.0.0/demo/index.html",
            r##"<h2 id="top">Top</h2><a href="../index.html">back</a>"##,
        );
        let report = check_site(dir.path(), None).unwrap();
        assert_eq!(report.files, 4);
        assert_eq!(report.redirects, 2);
        assert_eq!(report.issues.len(), 1, "{:?}", report.issues);
        assert_eq!(report.issues[0].check, "missing_link");
        assert!(report.issues[0].message.contains("fn.f.html"));

        write(
            dir.path(),
            "broken.html",
            r##"<meta http-equiv="refresh" content="0; url=missing/index.html">"##,
        );
        let report = check_site(dir.path(), None).unwrap();
        assert!(
            report
                .issues
                .iter()
                .any(|issue| issue.check == "missing_redirect"),
            "{:?}",
            report.issues
        );
    }
}
