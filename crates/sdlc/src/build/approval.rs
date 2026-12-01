//! The approved plan: what `build accept` pins, how plan.md and the artifacts moved since, and what the build never touched.

use super::*;
use crate::artifacts as a;
use crate::project::{self, Ctx, Res, Verdict, fail_with, verdict};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::Path;

/// sha256 of an artifact with its `Status:` value masked: the binary's status changes never count as an edit.
pub fn artifact_hash(text: &str) -> String {
    crate::docs::sha256(a::set_meta(text, "Status", "-").as_bytes())
}

pub(super) fn hashes(feature: &Path) -> Res<Map<String, Value>> {
    let mut out = Map::new();
    for name in PINNED {
        let path = feature.join(name);
        if path.exists() {
            out.insert((*name).into(), artifact_hash(&project::read_text(&path)?).into());
        }
    }
    Ok(out)
}

pub(super) fn is_commit(ctx: &Ctx, sha: &str) -> bool {
    project::run_git(ctx, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).code == 0
}

/// Record the plan as approved, with the hash of each approved artifact. A later approval keeps the first one's base
/// commit while it still exists: the build is measured from where it started.
pub fn approve(ctx: &Ctx, feature: &Path) -> Res<Verdict> {
    let path = feature.join(APPROVED);
    let earlier = project::read_json(&path, json!({}))?;
    let base =
        earlier.get("base").and_then(Value::as_str).filter(|b| !b.is_empty() && is_commit(ctx, b)).map_or_else(|| project::head_commit(ctx), str::to_owned);
    let state = plan_state(feature)?;
    let data = json!({"base": base, "ts": project::today(), "files": state["files"], "steps": state["steps"], "hashes": hashes(feature)?});
    project::write_json(&path, &data)?;
    let short: String = base.chars().take(12).collect();
    Ok(verdict(
        json!({"path": path, "base": short, "files": state["files"].as_array().map_or(0, Vec::len), "steps": state["steps"].as_object().map_or(0, Map::len)}),
    ))
}

pub(super) fn approved(feature: &Path) -> Res<Option<Value>> {
    let data = project::read_json(&feature.join(APPROVED), Value::Null)?;
    Ok(project::truthy(Some(&data)).then_some(data))
}

/// Whether the approval predates hash pinning (sdlc 1.2 and earlier): approved.json exists without `hashes`.
pub fn approved_before_pinning(feature: &Path) -> Res<bool> {
    Ok(approved(feature)?.is_some_and(|a| a.get("hashes").is_none()))
}

/// Why the approved artifacts cannot be trusted: never approved, approved before hashes were pinned (sdlc 1.2 and
/// earlier), or one changed since `build accept`.
pub fn tampered(feature: &Path) -> Res<Vec<String>> {
    let Some(approval) = approved(feature)? else {
        return Ok(vec!["plan.md was never approved: run `sdlc build accept` (the user's one approval)".to_owned()]);
    };
    let Some(pinned) = approval.get("hashes").and_then(Value::as_object) else {
        return Ok(vec![
            "the approval predates hash pinning (approved.json has no hashes): run `sdlc build accept` again to re-approve intent.md, spec.md and plan.md (the user's one approval)".to_owned(),
        ]);
    };
    let now = hashes(feature)?;
    Ok(PINNED
        .iter()
        .filter(|name| pinned.get(**name) != now.get(**name))
        .map(|name| format!("{name} changed after `build accept`; run `sdlc build check`, then `sdlc build accept` again (the user approves the change)"))
        .collect())
}

/// `tampered` as a refusal.
pub fn require_untampered(feature: &Path) -> Res<()> {
    let reasons = tampered(feature)?;
    if reasons.is_empty() {
        return Ok(());
    }
    fail_with(reasons.join("; "), json!({"changed": reasons}))
}

pub(super) fn strings(v: &Value) -> BTreeSet<String> {
    project::strings(Some(v)).into_iter().collect()
}

/// How plan.md differs now from the plan the user approved; empty when it does not, or when nothing was approved.
pub fn deviations(feature: &Path) -> Res<Verdict> {
    if approved(feature)?.is_none() {
        return Ok(Verdict::new());
    }
    deviations_in(feature, &Plan::read(feature)?)
}

/// `deviations` against an already parsed `plan`.
pub fn deviations_in(feature: &Path, plan: &Plan) -> Res<Verdict> {
    let Some(approved) = approved(feature)? else { return Ok(Verdict::new()) };
    let now = plan.state();
    let (now_files, then_files) = (strings(&now["files"]), strings(&approved["files"]));
    let empty = Map::new();
    let (now_steps, then_steps) = (now["steps"].as_object().unwrap_or(&empty), approved["steps"].as_object().unwrap_or(&empty));
    let mut keys: Vec<&String> =
        now_steps.keys().chain(then_steps.keys()).collect::<BTreeSet<_>>().into_iter().filter(|k| now_steps.get(*k) != then_steps.get(*k)).collect();
    keys.sort_by_key(|k| k.parse::<i64>().unwrap_or(i64::MAX));
    let mut out = Verdict::new();
    let added: Vec<&String> = now_files.difference(&then_files).collect();
    let removed: Vec<&String> = then_files.difference(&now_files).collect();
    for (kind, items) in [("files_added", json!(added)), ("files_removed", json!(removed)), ("steps_changed", json!(keys))] {
        if items.as_array().is_some_and(|a| !a.is_empty()) {
            out.insert(kind.into(), items);
        }
    }
    Ok(out)
}

/// Numbered plan.md steps with no completed red->green cycle (`Plan::missing`).
pub fn missing_steps(feature: &Path, log: &[Value]) -> Res<Vec<String>> {
    Ok(Plan::read(feature)?.missing(log))
}

/// Planned files the build never changed since the approval's base commit; empty when there is no approval. A base git
/// cannot diff against (a rebase dropped it) is a refusal: re-accepting pins HEAD as the new base.
pub fn untouched(ctx: &Ctx, feature: &Path) -> Res<Vec<String>> {
    if approved(feature)?.is_none() {
        return Ok(vec![]);
    }
    untouched_in(ctx, feature, &Plan::load(feature)?)
}

/// `untouched` against an already parsed `plan`.
pub fn untouched_in(ctx: &Ctx, feature: &Path, plan: &Plan) -> Res<Vec<String>> {
    let Some(approved) = approved(feature)? else { return Ok(vec![]) };
    let base = approved["base"].as_str().unwrap_or("");
    let diff = project::run_git(ctx, &["diff", "--name-only", "--relative", base, "--"]);
    if diff.code != 0 {
        let short: String = base.chars().take(12).collect();
        return fail_with(
            format!("cannot diff against the approved base {short} (gone after a rebase?); run `sdlc build accept` again to pin HEAD as the base"),
            json!({"base": base, "git": diff.stderr.trim()}),
        );
    }
    let mut touched: BTreeSet<String> = diff.stdout.lines().map(str::to_owned).collect();
    touched.extend(project::changed_files(ctx, &[]));
    Ok(plan.files.iter().filter(|f| !touched.iter().any(|t| a::same_path(t, f))).cloned().collect())
}
