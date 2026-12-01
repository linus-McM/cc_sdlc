//! The secret scan every context pack passes before Repomix runs: a fixed rule set over every packed file, in every
//! language. A finding refuses the pack and names `path:line rule-id` only, never the matched text; a file that cannot be
//! read fails the scan closed. The rules are versioned with the binary, so a release cannot silently change what refuses a pack.

use crate::project::{Ctx, Res, fail_with};
use regex::Regex;
use serde_json::json;
use std::sync::LazyLock;

/// One finding: where it is and which rule fired; the matched text is never kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub path: String,
    pub line: usize,
    pub rule: &'static str,
}

/// SDLC-S001: a password-like name assigned (or passed) a non-empty string literal.
static PASSWORD: LazyLock<Regex> =
    LazyLock::new(|| crate::project::regex(r#"(?i)\b[a-z_]*(?:password|passwd|pwd|secret|token|api_?key|apikey)\b["']?\s*[:=]\s*["']([^"'\s]{4,})["']"#));
/// SDLC-S002: a PEM private key block.
static PRIVATE_KEY: LazyLock<Regex> = LazyLock::new(|| crate::project::regex(r"-----BEGIN (?:[A-Z]+ )*PRIVATE KEY(?: BLOCK)?-----"));
/// SDLC-S003: well-known credential formats.
static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    crate::project::regex(
        r"\b(?:AKIA[0-9A-Z]{16}|gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{22,}|xox[abprs]-[A-Za-z0-9-]{10,}|sk-ant-[A-Za-z0-9_-]{20,}|sk-[A-Za-z0-9]{32,}|AIza[0-9A-Za-z_-]{35}|sk_live_[0-9A-Za-z]{24,})",
    )
});
/// SDLC-S004 candidates: string literals of 32 or more characters.
static LITERAL: LazyLock<Regex> = LazyLock::new(|| crate::project::regex(r#"["']([^"'\s]{32,})["']"#));

/// Shannon entropy in bits per character.
fn entropy(s: &str) -> f64 {
    let mut counts = std::collections::HashMap::new();
    for c in s.chars() {
        *counts.entry(c).or_insert(0usize) += 1;
    }
    let n = s.chars().count() as f64;
    counts
        .values()
        .map(|&k| {
            let p = k as f64 / n;
            -p * p.log2()
        })
        .sum()
}

/// A high-entropy literal that is not a hex digest, a path or a URL.
fn random_literal(s: &str) -> bool {
    !s.chars().all(|c| c.is_ascii_hexdigit()) && !s.contains("://") && !s.starts_with('/') && !s.starts_with("./") && entropy(s) >= 4.0
}

pub fn scan_text(path: &str, text: &str) -> Vec<Finding> {
    let mut out = vec![];
    for (i, line) in text.lines().enumerate() {
        let rule = if PRIVATE_KEY.is_match(line) {
            Some("SDLC-S002")
        } else if TOKEN.is_match(line) {
            Some("SDLC-S003")
        } else if PASSWORD.is_match(line) {
            Some("SDLC-S001")
        } else if LITERAL.captures_iter(line).any(|c| random_literal(&c[1])) {
            Some("SDLC-S004")
        } else {
            None
        };
        if let Some(rule) = rule {
            out.push(Finding { path: path.to_owned(), line: i + 1, rule });
        }
    }
    out
}

/// Every file clean, or a refusal naming `path:line rule-id` per finding; a file that cannot be read fails closed.
pub fn require_clean(ctx: &Ctx, files: &[String]) -> Res<()> {
    let mut findings = vec![];
    for rel in files {
        let bytes = std::fs::read(ctx.root.join(rel))
            .or_else(|e| fail_with(format!("secret scan could not read {rel} ({e}); no pack written (the scan fails closed)"), json!({"path": rel})))?;
        findings.extend(scan_text(rel, &String::from_utf8_lossy(&bytes)).into_iter().map(|f| format!("{}:{} {}", f.path, f.line, f.rule)));
    }
    if findings.is_empty() {
        return Ok(());
    }
    fail_with("secret scan found possible secrets; no pack written. Move the secret out of the source", json!({"findings": findings}))
}
