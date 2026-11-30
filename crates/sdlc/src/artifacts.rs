//! Markdown artifact helpers: intent.md, spec.md, plan.md, review.md share one shape.
//!
//! A document is a `# Kind: Title` line, a metadata line (`Author: x. Status: draft.`), then `## Section`
//! blocks. A section holding only `<placeholder>` text counts as unfilled.

use crate::project::{self, Res, fail};
use regex::Regex;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*<[^>]*>\s*$"));
static HEADING: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^## (.+?)\s*$"));
static BULLET: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:[-*]|\d+\.)\s+"));
static NUMBERED: LazyLock<Regex> = LazyLock::new(|| re(r"^(\d+)[.)]\s+(.*\S)\s*$"));
static REQUIREMENT: LazyLock<Regex> = LazyLock::new(|| re(r"\bR(\d+)\b"));
static PARENS: LazyLock<Regex> = LazyLock::new(|| re(r"\([^)]*\)"));
static NON_SLUG: LazyLock<Regex> = LazyLock::new(|| re(r"[^a-z0-9]+"));

pub const REQUIRED: &[(&str, &[&str])] = &[
    ("intent.md", &["Problem", "Proposed outcome", "Affected users and systems", "Constraints", "Open questions"]),
    ("spec.md", &["Requirements", "Design", "Concerns", "Open questions", "Proof"]),
    ("plan.md", &["Files that change", "Order of work", "Risks", "Proof"]),
    ("review.md", &["Bugs", "Security", "Compliance"]),
];

pub fn required(artifact: &str) -> &'static [&'static str] {
    REQUIRED.iter().find(|(name, _)| *name == artifact).map_or(&[], |(_, r)| r)
}

pub fn slugify(title: &str) -> String {
    NON_SLUG.replace_all(&title.to_lowercase(), "-").trim_matches('-').to_owned()
}

/// `# Intent: Claims status` -> `Claims status`.
pub fn title(md: &str) -> String {
    let first = md.lines().next().unwrap_or("").trim_start_matches(['#', ' ']);
    first.split_once(':').map_or(first, |(_, rest)| rest).trim().to_owned()
}

/// Upsert keeping the first position, as a Python dict does.
fn upsert<K: PartialEq, V>(out: &mut Vec<(K, V)>, key: K, value: V) {
    match out.iter_mut().find(|(k, _)| *k == key) {
        Some(slot) => slot.1 = value,
        None => out.push((key, value)),
    }
}

/// Section bodies by heading, in document order; a repeated heading keeps its first place and its last body.
pub fn sections(md: &str) -> Vec<(String, String)> {
    let found: Vec<_> = HEADING.captures_iter(md).collect();
    let mut out = vec![];
    for (i, cap) in found.iter().enumerate() {
        let start = cap.get(0).expect("whole match").end();
        let end = found.get(i + 1).map_or(md.len(), |next| next.get(0).expect("whole match").start());
        upsert(&mut out, cap[1].to_owned(), md[start..end].trim().to_owned());
    }
    out
}

pub fn section(md: &str, heading: &str) -> Option<String> {
    sections(md).into_iter().find(|(h, _)| h == heading).map(|(_, b)| b)
}

/// The top-level numbered items of a section body: `2. text` -> (2, "text").
pub fn numbered(body: &str) -> Vec<(u64, String)> {
    let mut out = vec![];
    for line in body.lines() {
        if let Some(m) = NUMBERED.captures(line) {
            if let Ok(n) = m[1].parse() {
                upsert(&mut out, n, m[2].to_owned());
            }
        }
    }
    out
}

/// The numbers of spec.md's numbered Requirements; item n is cited elsewhere as `R<n>`.
pub fn requirement_ids(spec: &str) -> Vec<u64> {
    let mut ids: Vec<u64> = numbered(&section(spec, "Requirements").unwrap_or_default()).into_iter().map(|(n, _)| n).collect();
    ids.sort_unstable();
    ids
}

/// Requirement numbers a section body cites as `R<n>`.
pub fn cited(body: &str) -> BTreeSet<u64> {
    REQUIREMENT.captures_iter(body).filter_map(|c| c[1].parse().ok()).collect()
}

/// The first `## <heading>` section's body replaced; the document is unchanged when there is none.
pub fn set_section(md: &str, heading: &str, body: &str) -> String {
    let head = project::regex(&format!(r"(?m)^## {}\s*\n", regex::escape(heading)));
    let Some(m) = head.find(md) else { return md.to_owned() };
    let rest = &md[m.end()..];
    let end = project::regex(r"(?m)^## ").find(rest).map_or(md.len(), |n| m.end() + n.start());
    format!("{}{}\n\n{}", &md[..m.end()], body.trim_end(), &md[end..])
}

fn meta_re(field: &str) -> Regex {
    project::regex(&format!(r"\b{}:\s*([A-Za-z-]+)", regex::escape(field)))
}

pub fn meta(md: &str, field: &str) -> Option<String> {
    meta_re(field).captures(md).map(|c| c[1].to_lowercase())
}

pub fn set_meta(md: &str, field: &str, value: &str) -> String {
    meta_re(field).replacen(md, 1, regex::NoExpand(&format!("{field}: {value}"))).into_owned()
}

pub fn status(md: &str) -> Option<String> {
    meta(md, "Status")
}

/// The list marker a line starts with removed.
pub fn strip_bullet(line: &str) -> String {
    BULLET.replace(line, "").into_owned()
}

pub fn placeholder(line: &str) -> bool {
    PLACEHOLDER.is_match(line)
}

/// Problems with the document; empty when every required section exists and is filled.
pub fn validate(md: &str, required: &[&str]) -> Vec<String> {
    let found = sections(md);
    let mut problems = vec![];
    for heading in required {
        match found.iter().find(|(h, _)| h == heading) {
            None => problems.push(format!("missing section: {heading}")),
            Some((_, body)) if !body.is_empty() && body.lines().all(placeholder) => problems.push(format!("unfilled section: {heading}")),
            Some(_) => {}
        }
    }
    problems
}

/// The first filled line of a section body, skipping template placeholders.
pub fn first_line(body: &str) -> String {
    body.lines().find(|l| !l.trim().is_empty() && !placeholder(l)).map_or(String::new(), |l| l.trim().to_owned())
}

/// Paths from a bulleted or comma-separated section body, annotations stripped.
pub fn list_items(body: &str) -> Vec<String> {
    let mut items = vec![];
    for line in body.lines() {
        let stripped = PARENS.replace_all(line, "");
        let line = BULLET.replace(stripped.trim(), "");
        items.extend(line.trim().split(',').map(str::trim).filter(|p| !p.is_empty()).map(str::to_owned));
    }
    items
}

/// A plan path as git prints it: surrounding backticks dropped, `//` collapsed, leading and inner `./` segments removed.
pub fn normalise_path(path: &str) -> String {
    let path = path.trim().trim_matches('`');
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    let joined = parts.join("/");
    if path.starts_with('/') { format!("/{joined}") } else { joined }
}

/// A path `build sync` could never match: absolute, climbing out with `..`, holding whitespace or a backslash.
pub fn malformed(path: &str) -> bool {
    path.is_empty() || path.starts_with('/') || path.split('/').any(|p| p == "..") || path.contains(char::is_whitespace) || path.contains('\\')
}

/// The normalised paths of a "Files that change" body.
pub fn paths(body: &str) -> Vec<String> {
    list_items(body).iter().map(|p| normalise_path(p)).collect()
}

/// Two repo paths name the same file: case-insensitively on macOS, whose default file system ignores case.
pub fn same_path(a: &str, b: &str) -> bool {
    if cfg!(target_os = "macos") { a.to_lowercase() == b.to_lowercase() } else { a == b }
}

/// Python's `str.format(**fields)` for plain `{name}` fields: `{{` and `}}` are literal braces.
pub fn format_fields(template: &str, fields: &[(&str, &str)]) -> Res<String> {
    let mut out = String::with_capacity(template.len());
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                out.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                out.push('}');
            }
            '{' => {
                let name: String = chars.by_ref().take_while(|c| *c != '}').collect();
                match fields.iter().find(|(k, _)| *k == name) {
                    Some((_, v)) => out.push_str(v),
                    None => return fail(format!("template field {{{name}}} has no value")),
                }
            }
            c => out.push(c),
        }
    }
    Ok(out)
}

pub fn render(template: &Path, fields: &[(&str, &str)]) -> Res<String> {
    format_fields(&project::read_text(template)?, fields)
}

/// gitignore-style (case-insensitive on macOS, like its file system): `**` spans directories, `*` stays in one segment, a bare name matches at any depth.
pub fn glob_regex(pattern: &str) -> Regex {
    let pattern = pattern.strip_prefix("**/").unwrap_or(pattern);
    let body = regex::escape(pattern).replace(r"\*\*/", "(?:.*/)?").replace(r"\*\*", ".*").replace(r"\*", "[^/]*");
    let prefix = if pattern.contains('/') { "" } else { "(?:.*/)?" };
    let case = if cfg!(target_os = "macos") { "(?i)" } else { "" };
    project::regex(&format!("{case}^{prefix}{body}$"))
}

pub fn matches(rel: &str, globs: &[String]) -> bool {
    globs.iter().any(|g| glob_regex(g).is_match(rel))
}

/// Python's `fnmatch.fnmatch` (case-sensitive): `*` and `?` cross `/`, `[...]` is a class.
pub fn fnmatch(name: &str, pattern: &str) -> bool {
    let mut out = String::from("(?s)^");
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' => out.push_str(".*"),
            '?' => out.push('.'),
            '[' => {
                let class: String = chars.by_ref().take_while(|c| *c != ']').collect();
                let class = class.strip_prefix('!').map_or_else(|| class.clone(), |rest| format!("^{rest}"));
                out.push_str(&format!("[{}]", class.replace('\\', "\\\\")));
            }
            c => out.push_str(&regex::escape(&c.to_string())),
        }
    }
    out.push('$');
    project::regex(&out).is_match(name)
}

/// A path the `[knowledge] ignore` list leaves out: a directory pattern (`dir/`) covers everything under it.
pub fn ignored(path: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|p| if p.ends_with('/') { fnmatch(path, &format!("{p}*")) } else { path == p })
}
