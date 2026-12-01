//! Structured plan.md edits (`plan files add`, `build amend`) and the fix lock.

use crate::artifacts as a;
use crate::project::{self, Ctx, Res, fail, fail_with, verdict};
use serde_json::json;
use std::path::Path;

/// plan.md of the feature, for a structured edit: the feature dir, the text, and the `next` after the edit (an accepted plan
/// needs the user's approval again).
pub(super) fn plan_for_edit(ctx: &Ctx, slug: Option<&str>) -> Res<(std::path::PathBuf, String, &'static str)> {
    let feature = project::feature(ctx, slug)?;
    let path = feature.join("plan.md");
    if !path.exists() {
        return fail("plan.md missing; run `sdlc build new` first");
    }
    let text = project::read_text(&path)?;
    let next = if a::status(&text).as_deref() == Some("accepted") {
        "plan.md changed after approval: `sdlc build check`, then the user approves it again with `sdlc build accept`"
    } else {
        "sdlc build check"
    };
    Ok((feature, text, next))
}

/// A section body with only template placeholders counts as empty.
pub(super) fn filled(body: &str) -> Option<&str> {
    let body = body.trim();
    (!body.is_empty() && !body.lines().all(a::placeholder)).then_some(body)
}

/// `plan files add <path>...`: list paths under plan.md "Files that change", normalised, each once; malformed paths refuse the edit.
pub fn files(ctx: &Ctx, slug: Option<&str>, op: Option<&str>, paths: &[String]) -> Res {
    if op != Some("add") || paths.is_empty() {
        return fail("usage: `sdlc plan files add <path>...` (repo-relative paths for plan.md \"Files that change\")");
    }
    let (feature, text, next) = plan_for_edit(ctx, slug)?;
    let wanted: Vec<String> = paths.iter().map(|p| a::normalise_path(p)).collect();
    let malformed: Vec<&String> = paths.iter().zip(&wanted).filter(|(_, p)| a::malformed(p)).map(|(given, _)| given).collect();
    if !malformed.is_empty() {
        return fail_with("refusing malformed paths: list repo-relative paths with no `..`, spaces or backslashes", json!({"malformed": malformed}));
    }
    let body = a::section(&text, "Files that change").unwrap_or_default();
    let mut have = a::paths(filled(&body).unwrap_or(""));
    let (mut added, mut already) = (vec![], vec![]);
    for path in wanted {
        if have.iter().any(|h| a::same_path(h, &path)) {
            already.push(path);
        } else {
            have.push(path.clone());
            added.push(path);
        }
    }
    if !added.is_empty() {
        let mut lines: Vec<String> = filled(&body).map(|b| b.lines().map(str::to_owned).collect()).unwrap_or_default();
        lines.extend(added.iter().map(|p| format!("- {p}")));
        project::write_text(&feature.join("plan.md"), &a::set_section(&text, "Files that change", &lines.join("\n")))?;
    }
    Ok(verdict(json!({"ok": true, "added": added, "already": already, "next": next})))
}

/// `build amend --step N --text "..."`: replace step N of plan.md "Order of work", or add it as the next step.
pub fn amend(ctx: &Ctx, slug: Option<&str>, step: Option<u64>, text: Option<&str>) -> Res {
    let (Some(n), Some(new)) = (step, text.map(str::trim).filter(|t| !t.is_empty())) else {
        return fail("usage: `sdlc build amend --step <n> --text \"<the step, naming its failing test and the R<n> it delivers>\"`");
    };
    if new.contains('\n') {
        return fail("a step is one line; split it into numbered steps");
    }
    let (feature, plan, next) = plan_for_edit(ctx, slug)?;
    let body = a::section(&plan, "Order of work").unwrap_or_default();
    let mut lines: Vec<String> = filled(&body).map(|b| b.lines().map(str::to_owned).collect()).unwrap_or_default();
    let numbered = a::numbered(&lines.join("\n"));
    let number = project::regex(r"^(\d+)[.)]\s+");
    let at = lines.iter().position(|l| number.captures(l).is_some_and(|c| c[1].parse::<u64>().ok() == Some(n)));
    let last = numbered.iter().map(|(k, _)| *k).max().unwrap_or(0);
    let action = match at {
        Some(i) => {
            lines[i] = format!("{n}. {new}");
            "replaced"
        }
        None if n == last + 1 => {
            lines.push(format!("{n}. {new}"));
            "added"
        }
        None if last == 0 => return fail("plan.md has no steps yet; add step 1"),
        None => return fail(format!("plan.md has steps 1-{last}; amend one of them or add step {}", last + 1)),
    };
    project::write_text(&feature.join("plan.md"), &a::set_section(&plan, "Order of work", &lines.join("\n")))?;
    Ok(verdict(json!({"ok": true, "step": n, "text": new, "action": action, "next": next})))
}

pub fn fix(feature: &Path, state: &str) -> Res {
    let lock = feature.join(".fix-lock");
    if !matches!(state, "on" | "off") {
        return fail(format!("build fix takes on or off, not {}; the lock is unchanged", crate::pyjson::repr(state)));
    }
    let on = state == "on";
    if on {
        project::write_text(&lock, "")?;
    } else {
        let _ = std::fs::remove_file(&lock);
    }
    Ok(verdict(json!({"ok": true, "fix_lock": on, "next": if on { "test files are read-only while the lock is on" } else { "/sdlc:test" }})))
}
