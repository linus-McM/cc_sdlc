//! Archify stage documents: draft, render, check and open, plus the archify bootstrap step.

use crate::project::{self, Ctx, Res, Verdict, fail, verdict};
use regex::Regex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

static DIR_OK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._][A-Za-z0-9._/-]*$").expect("valid"));
static VALIDATION_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+/\d+ [a-z]+, \d+ errors, \d+ warnings$").expect("valid"));

pub fn skipped() -> Verdict {
    verdict(json!({"ok": true, "skipped": "docs disabled"}))
}

/// The raw switch: the off switch wins before `dir` is validated.
pub fn enabled(ctx: &Ctx) -> Res<bool> {
    Ok(!ctx.env.off("SDLC_DOCS") && project::truthy(project::get(&project::config(ctx)?, &["docs", "enabled"])))
}

/// The [docs] table; `dir` is validated here because it becomes a path under the feature directory.
pub fn cfg(ctx: &Ctx) -> Res<Value> {
    let conf = project::get(&project::config(ctx)?, &["docs"]).cloned().unwrap_or_default();
    let folder = match &conf["dir"] {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    if !DIR_OK.is_match(&folder) || folder.split('/').any(|p| p == "..") || folder.ends_with('/') {
        return fail(format!(
            "[docs] dir {} must be a relative path made of letters, digits, `.`, `_`, `-` and `/`, without `..`",
            crate::pyjson::repr(&folder)
        ));
    }
    Ok(conf)
}

pub fn docs_dir(ctx: &Ctx, owner: &Path) -> Res<PathBuf> {
    Ok(owner.join(project::s(&cfg(ctx)?, &["dir"])))
}

/// The stage document is current; with docs off the gates get the skipped verdict instead.
pub fn check(ctx: &Ctx, owner: &Path, stage: &str) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    let _ = (owner, stage);
    unimplemented!("docs::check")
}

/// One bullet per delivered stage document, with its receipt's validation line; empty when none.
pub fn documents(ctx: &Ctx, owner: &Path) -> Res<Vec<String>> {
    let folder = docs_dir(ctx, owner)?;
    let Ok(entries) = std::fs::read_dir(&folder) else { return Ok(vec![]) };
    let mut pages: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "html")).collect();
    pages.sort();
    Ok(pages
        .iter()
        .map(|html| {
            let receipt = project::read_json(&html.with_extension("receipt.json"), json!({})).unwrap_or_default();
            let line = receipt.get("validation").and_then(Value::as_str).filter(|l| VALIDATION_LINE.is_match(l)).unwrap_or("unrecognised receipt");
            let stem = html.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            format!("- {stem}: {} ({line})", project::rel(ctx, html))
        })
        .collect())
}
