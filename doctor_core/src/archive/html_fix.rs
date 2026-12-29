//! Repairs known post-generation link defects in rustdoc HTML.
//!
//! Rustdoc can leave unresolved intra-doc links as literal Rust paths when
//! documentation is inlined from a re-exported crate or when an optional
//! feature is disabled. It also emits stale method fragments (`tymethod.*`
//! versus `method.*`) and links to hidden trait methods, and relative links
//! inside inlined documentation occasionally point at the wrong module depth.
//!
//! The repair pass runs on each crate's rustdoc output before it enters the
//! site cache. It only rewrites links that can be mapped to a real page in the
//! same crate output or degrades links whose target does not exist at all.
//! The strict `check-html` validation still runs on the assembled site.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path};

use crate::html::{
    HrefAction, collect_html_files, fragment_matches, percent_decode, rewrite_hrefs, scan_page_ids,
};

/// Bump when the repair rules change so cached crate HTML is regenerated.
pub(crate) const HTML_FIX_VERSION: u32 = 1;

struct PageIndex {
    /// IDs for every HTML page in the crate output, keyed by normalized path
    /// relative to the crate output root (forward slashes).
    ids: HashMap<String, HashSet<String>>,
    /// HTML file names indexed by their directory relative to the output root.
    dir_entries: HashMap<String, Vec<String>>,
    /// Basenames that occur exactly once under the crate's documentation
    /// directory, mapped to their normalized relative path.
    unique_crate_basenames: HashMap<String, String>,
}

impl PageIndex {
    fn build(doc_root: &Path, crate_name: &str) -> Result<Self, String> {
        let mut files = Vec::new();
        collect_html_files(doc_root, &mut files)?;

        let mut ids = HashMap::new();
        let mut dir_entries: HashMap<String, Vec<String>> = HashMap::new();
        let mut basename_lists: HashMap<String, Vec<String>> = HashMap::new();
        let crate_prefix = format!("{crate_name}/");

        for file in files {
            let Some(rel) = relative_slash_path(doc_root, &file)? else {
                continue;
            };
            let text = fs::read_to_string(&file)
                .map_err(|error| format!("{}: {error}", file.display()))?;
            let page_ids: HashSet<String> = scan_page_ids(&text).into_iter().collect();
            ids.insert(rel.clone(), page_ids);

            let dir = parent_dir(&rel).to_string();
            if let Some(name) = rel.rsplit('/').next() {
                dir_entries.entry(dir).or_default().push(name.to_string());
            }
            if rel.starts_with(&crate_prefix)
                && let Some(name) = rel.rsplit('/').next()
            {
                basename_lists
                    .entry(name.to_string())
                    .or_default()
                    .push(rel.clone());
            }
        }

        let mut unique_crate_basenames = HashMap::new();
        for (name, mut paths) in basename_lists {
            if paths.len() == 1
                && let Some(path) = paths.pop()
            {
                unique_crate_basenames.insert(name, path);
            }
        }

        Ok(Self {
            ids,
            dir_entries,
            unique_crate_basenames,
        })
    }
}

pub(crate) fn repair_crate_html(doc_root: &Path, crate_name: &str) -> Result<(), String> {
    let crate_dir = doc_root.join(crate_name);
    if !crate_dir.is_dir() {
        return Ok(());
    }
    let index = PageIndex::build(doc_root, crate_name)?;
    let mut files = Vec::new();
    collect_html_files(&crate_dir, &mut files)?;

    for file in files {
        let Some(file_rel) = relative_slash_path(doc_root, &file)? else {
            continue;
        };
        let html =
            fs::read_to_string(&file).map_err(|error| format!("{}: {error}", file.display()))?;
        let current_dir = parent_dir(&file_rel).to_string();
        let repaired = rewrite_hrefs(&html, |tag, href| {
            if tag != "a" {
                return Ok(HrefAction::Keep);
            }
            Ok(fix_href(
                &index,
                doc_root,
                crate_name,
                &file_rel,
                &current_dir,
                href,
            ))
        })?;
        if repaired != html {
            fs::write(&file, repaired).map_err(|error| format!("{}: {error}", file.display()))?;
        }
    }
    Ok(())
}

fn fix_href(
    index: &PageIndex,
    doc_root: &Path,
    crate_name: &str,
    file_rel: &str,
    current_dir: &str,
    href: &str,
) -> HrefAction {
    let trimmed = href.trim();
    if trimmed.is_empty()
        || trimmed == "#"
        || is_external_href(trimmed)
        || trimmed.contains("${")
        || trimmed.contains("{{")
    {
        return HrefAction::Keep;
    }
    let parts = split_href(trimmed);

    if parts.path.is_empty() {
        return fix_fragment_link(index, doc_root, &parts, current_dir, file_rel, false);
    }
    if parts.path.starts_with('/') {
        return HrefAction::Keep;
    }
    let decoded_path = percent_decode(parts.path);

    if let Some(target) = resolve_relative_target(doc_root, current_dir, &decoded_path) {
        if !index.ids.contains_key(&target) {
            // Non-HTML targets (downloads, images, ...) are left alone.
            return HrefAction::Keep;
        }
        if parts.fragment.is_none() || fragment_is_valid(index, &target, parts.fragment) {
            return HrefAction::Keep;
        }
        return fix_fragment_link(index, doc_root, &parts, current_dir, &target, false);
    }

    if decoded_path.ends_with(".html") || decoded_path.contains(".html") {
        let basename = decoded_path.rsplit('/').next().unwrap_or("");
        if let Some(target) = index.unique_crate_basenames.get(basename)
            && index.ids.contains_key(target)
        {
            return fix_fragment_link(index, doc_root, &parts, current_dir, target, true);
        }
        // A relative HTML link with no target in this crate output cannot be
        // repaired locally (for example std re-export docs linking to a
        // `struct.Mutex.html` page that was never emitted).
        return HrefAction::Remove;
    }

    if let Some(symbolic) = parse_symbolic_path(&decoded_path, crate_name) {
        if let Some(target) = resolve_symbolic_target(index, crate_name, current_dir, &symbolic) {
            return fix_fragment_link(index, doc_root, &parts, current_dir, &target, true);
        }
        // Unresolved Rust paths come from disabled optional features or
        // documentation inlined from another crate; there is no local page.
        return HrefAction::Remove;
    }

    HrefAction::Keep
}

fn fix_fragment_link(
    index: &PageIndex,
    doc_root: &Path,
    parts: &HrefParts<'_>,
    current_dir: &str,
    target: &str,
    path_changed: bool,
) -> HrefAction {
    let base = if path_changed {
        relative_href(current_dir, target)
    } else {
        parts.path.to_string()
    };
    let Some(fragment) = parts.fragment else {
        return if path_changed {
            HrefAction::Set(compose_href(&base, parts.query, None))
        } else {
            HrefAction::Keep
        };
    };
    if fragment.is_empty() || fragment_is_valid(index, target, Some(fragment)) {
        return if path_changed {
            HrefAction::Set(compose_href(&base, parts.query, Some(fragment)))
        } else {
            HrefAction::Keep
        };
    }

    // Module index pages sometimes keep a `#fn.item`-style fragment from
    // inlined documentation even though the item lives in its own sibling page.
    if target.ends_with("/index.html") || target == "index.html" {
        let decoded = percent_decode(fragment);
        if is_simple_page_fragment(&decoded) {
            let target_dir = parent_dir(target);
            let sibling_rel = join_rel(target_dir, &format!("{decoded}.html"));
            if doc_root.join(&sibling_rel).is_file() && index.ids.contains_key(&sibling_rel) {
                let sibling_href = relative_href(current_dir, &sibling_rel);
                return HrefAction::Set(compose_href(&sibling_href, parts.query, None));
            }
        }
    }

    let decoded = percent_decode(fragment);
    if let Some(alias) = method_alias(&decoded)
        && fragment_is_valid(index, target, Some(&alias))
    {
        return HrefAction::Set(compose_href(&base, parts.query, Some(&alias)));
    }
    if decoded.starts_with("tymethod.") || decoded.starts_with("method.") {
        // Trait methods that rustdoc hides (doc(hidden)) have no anchor at all;
        // keep the link to the containing page and drop the dead fragment.
        let mut href = compose_href(&base, parts.query, None);
        if href.is_empty() {
            href.push('#');
        }
        return HrefAction::Set(href);
    }

    if path_changed {
        HrefAction::Set(compose_href(&base, parts.query, Some(fragment)))
    } else {
        HrefAction::Keep
    }
}

fn compose_href(path: &str, query: Option<&str>, fragment: Option<&str>) -> String {
    let mut href = String::from(path);
    if let Some(query) = query {
        href.push('?');
        href.push_str(query);
    }
    if let Some(fragment) = fragment
        && !fragment.is_empty()
    {
        href.push('#');
        href.push_str(fragment);
    }
    href
}

fn method_alias(fragment: &str) -> Option<String> {
    if let Some(rest) = fragment.strip_prefix("tymethod.") {
        return Some(format!("method.{rest}"));
    }
    let rest = fragment.strip_prefix("method.")?;
    Some(format!("tymethod.{rest}"))
}

fn is_simple_page_fragment(fragment: &str) -> bool {
    !fragment.is_empty()
        && !fragment.contains('/')
        && !fragment.contains('\\')
        && !fragment.contains("..")
}

fn fragment_is_valid(index: &PageIndex, target: &str, fragment: Option<&str>) -> bool {
    let Some(fragment) = fragment else {
        return true;
    };
    let Some(ids) = index.ids.get(target) else {
        return false;
    };
    fragment_matches(ids, fragment)
}

struct HrefParts<'a> {
    path: &'a str,
    query: Option<&'a str>,
    fragment: Option<&'a str>,
}

fn split_href(href: &str) -> HrefParts<'_> {
    let (before_fragment, fragment) = match href.split_once('#') {
        Some((before, fragment)) => (before, Some(fragment)),
        None => (href, None),
    };
    let (path, query) = match before_fragment.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (before_fragment, None),
    };
    HrefParts {
        path,
        query,
        fragment,
    }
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

fn resolve_relative_target(
    doc_root: &Path,
    current_dir: &str,
    decoded_path: &str,
) -> Option<String> {
    let trailing_slash = decoded_path.ends_with('/');
    let mut candidate = normalize_relative(current_dir, decoded_path)?;
    if trailing_slash || candidate.is_empty() || doc_root.join(&candidate).is_dir() {
        if !candidate.is_empty() {
            candidate.push('/');
        }
        candidate.push_str("index.html");
    }
    doc_root.join(&candidate).is_file().then_some(candidate)
}

fn normalize_relative(base_dir: &str, target: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    if !base_dir.is_empty() {
        for part in base_dir.split('/') {
            if !part.is_empty() {
                parts.push(part);
            }
        }
    }
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

fn relative_href(from_dir: &str, target: &str) -> String {
    let from: Vec<&str> = from_dir
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let to: Vec<&str> = target.split('/').filter(|part| !part.is_empty()).collect();
    let common = from
        .iter()
        .zip(&to)
        .take_while(|(left, right)| left == right)
        .count();
    let mut parts = Vec::new();
    for _ in common..from.len() {
        parts.push("..");
    }
    parts.extend_from_slice(&to[common..]);
    parts.join("/")
}

fn join_rel(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

fn parent_dir(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn relative_slash_path(root: &Path, file: &Path) -> Result<Option<String>, String> {
    let relative = file
        .strip_prefix(root)
        .map_err(|error| format!("{}: {error}", file.display()))?;
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(value) => parts.push(value.to_string_lossy().into_owned()),
            _ => return Ok(None),
        }
    }
    Ok(Some(parts.join("/")))
}

fn parse_symbolic_path(decoded_path: &str, crate_name: &str) -> Option<String> {
    let trimmed = decoded_path.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.contains('.') {
        return None;
    }
    if trimmed.contains('/') {
        let parts: Vec<&str> = trimmed.split('/').filter(|part| !part.is_empty()).collect();
        if parts.first().copied() != Some(crate_name)
            || !parts.iter().all(|part| is_rust_ident(part))
        {
            return None;
        }
        return Some(parts.join("::"));
    }
    if trimmed.contains("::") {
        let parts: Vec<&str> = trimmed.split("::").collect();
        if parts.iter().any(|part| !is_rust_ident(part)) {
            return None;
        }
        return Some(trimmed.to_string());
    }
    is_rust_ident(trimmed).then(|| trimmed.to_string())
}

fn is_rust_ident(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) if first == '_' || first.is_alphabetic() => {}
        _ => return false,
    }
    chars.all(|ch| ch == '_' || ch.is_alphanumeric())
}

fn resolve_symbolic_target(
    index: &PageIndex,
    crate_name: &str,
    current_dir: &str,
    path: &str,
) -> Option<String> {
    let segments: Vec<&str> = path.split("::").collect();
    let first = *segments.first()?;
    let (base, start, explicit) = if first == "crate" || first == crate_name {
        (crate_name.to_string(), 1, true)
    } else if first == "self" {
        (current_dir.to_string(), 1, true)
    } else if first == "super" {
        let mut base = current_dir.to_string();
        let mut start = 0;
        while segments.get(start).copied() == Some("super") {
            base = parent_module(&base, crate_name);
            start += 1;
        }
        (base, start, true)
    } else {
        (current_dir.to_string(), 0, false)
    };
    let rest = &segments[start..];
    if let Some(target) = resolve_from_module(index, &base, rest) {
        return Some(target);
    }
    if !explicit && base != crate_name {
        return resolve_from_module(index, crate_name, rest);
    }
    None
}

fn parent_module(dir: &str, crate_name: &str) -> String {
    if dir == crate_name {
        return crate_name.to_string();
    }
    match dir.rsplit_once('/') {
        Some((parent, _)) if !parent.is_empty() => parent.to_string(),
        _ => crate_name.to_string(),
    }
}

fn resolve_from_module(index: &PageIndex, base: &str, rest: &[&str]) -> Option<String> {
    if rest.is_empty() {
        let page = format!("{base}/index.html");
        return index.ids.contains_key(&page).then_some(page);
    }

    // Every segment names a child module.
    let mut module_dir = base.to_string();
    for segment in rest {
        module_dir.push('/');
        module_dir.push_str(segment);
    }
    let module_page = format!("{module_dir}/index.html");
    if index.ids.contains_key(&module_page) {
        return Some(module_page);
    }

    // The final segment names an item in the module described by the prefix.
    let (item, prefix) = rest.split_last()?;
    let mut item_dir = base.to_string();
    for segment in prefix {
        item_dir.push('/');
        item_dir.push_str(segment);
    }
    let entries = index.dir_entries.get(&item_dir)?;
    let suffix = format!(".{item}.html");
    let matches: Vec<&String> = entries
        .iter()
        .filter(|name| {
            name.strip_suffix(&suffix).is_some_and(|kind| {
                !kind.is_empty()
                    && !kind.contains('.')
                    && kind.chars().all(|ch| ch.is_ascii_lowercase())
            })
        })
        .collect();
    if matches.len() == 1 {
        return Some(format!("{item_dir}/{}", matches[0]));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::html::check_dir;
    use tempfile::tempdir;

    fn write(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    #[test]
    fn repairs_symbolic_links_fragments_and_missing_targets() {
        let root = tempdir().unwrap();
        write(
            root.path(),
            "demo/index.html",
            r##"<h2 id="recording-fields">Fields</h2>
<a href="super::span">span</a>
<a href="demo/#recording-fields">self crate</a>
<a href="DemoThing">item</a>
<a href="#fn.with_default">with_default</a>
<a href="sub/struct.Debug.html#tymethod.foo">method alias</a>
<a href="../missing/struct.Debug.html">unique basename</a>
<a href="../token/trait.Token.html#tymethod.peek">hidden method</a>
<a href="crate::missing">unresolved crate path</a>
<a href="std::fmt::Debug">std path</a>
"##,
        );
        write(
            root.path(),
            "demo/span/index.html",
            r#"<a href="super::field">field</a>"#,
        );
        write(root.path(), "demo/field/index.html", "<p>fields</p>");
        write(root.path(), "demo/struct.DemoThing.html", r#"<p>thing</p>"#);
        write(
            root.path(),
            "demo/fn.with_default.html",
            r#"<p>fn page</p>"#,
        );
        write(
            root.path(),
            "demo/sub/struct.Debug.html",
            r##"<div id="method.foo"></div>"##,
        );
        write(
            root.path(),
            "demo/token/trait.Token.html",
            r#"<p>token</p>"#,
        );

        repair_crate_html(root.path(), "demo").unwrap();
        let report = check_dir(root.path()).unwrap();
        assert!(report.passed(), "{:#?}", report.issues);

        let index = fs::read_to_string(root.path().join("demo/index.html")).unwrap();
        assert!(
            index.contains(r#"<a href="span/index.html">span</a>"#),
            "{index}"
        );
        assert!(
            index.contains(r#"<a href="index.html#recording-fields">self crate</a>"#),
            "{index}"
        );
        assert!(
            index.contains(r#"<a href="struct.DemoThing.html">item</a>"#),
            "{index}"
        );
        assert!(
            index.contains(r#"<a href="fn.with_default.html">with_default</a>"#),
            "{index}"
        );
        assert!(
            index.contains(r#"<a href="sub/struct.Debug.html#method.foo">method alias</a>"#),
            "{index}"
        );
        assert!(
            index.contains(r#"<a href="sub/struct.Debug.html">unique basename</a>"#),
            "{index}"
        );
        assert!(
            index.contains(r#"<a href="token/trait.Token.html">hidden method</a>"#),
            "{index}"
        );
        assert!(index.contains(r#"<a>unresolved crate path</a>"#), "{index}");
        assert!(index.contains(r#"<a>std path</a>"#), "{index}");

        let span = fs::read_to_string(root.path().join("demo/span/index.html")).unwrap();
        assert!(
            span.contains(r#"<a href="../field/index.html">field</a>"#),
            "{span}"
        );
    }

    #[test]
    fn leaves_unrecognized_missing_fragments_for_check_html() {
        let root = tempdir().unwrap();
        write(
            root.path(),
            "demo/index.html",
            r##"<h2 id="kept">kept</h2><a href="#missing-anchor">bad</a>"##,
        );
        repair_crate_html(root.path(), "demo").unwrap();
        let html = fs::read_to_string(root.path().join("demo/index.html")).unwrap();
        assert!(html.contains(r##"href="#missing-anchor""##), "{html}");
        let report = check_dir(root.path()).unwrap();
        assert!(
            report
                .issues
                .iter()
                .any(|issue| issue.check == "missing_fragment"
                    && issue.message.contains("#missing-anchor")),
            "{:#?}",
            report.issues
        );
    }
}
