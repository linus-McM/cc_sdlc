//! Deploy-stage mechanics: per-environment tiers, rollback rehearsal, release record, PR body.

use crate::artifacts as a;
use crate::project::{self, Ctx, Res, fail, fail_with, verdict};
use crate::{build, docs, knowledge, pyjson, stages, testing};
use serde_json::{Map, Value, json};
use std::path::Path;

pub const TIERS: &[&str] = &["free", "ask", "gate"];

pub fn state(feature: &Path) -> Res<Value> {
    project::read_json(&feature.join("deploy.json"), json!({"deployments": []}))
}

/// The feature's production deployments, oldest first.
pub fn production(feature: &Path) -> Res<Vec<Value>> {
    let st = state(feature)?;
    Ok(st["deployments"].as_array().into_iter().flatten().filter(|d| d["env"] == "production").cloned().collect())
}

pub fn released(feature: &Path) -> Res<bool> {
    Ok(!production(feature)?.is_empty())
}

/// Reasons the feature is not ready for any environment; empty when ready.
pub fn readiness(feature: &Path) -> Res<Vec<String>> {
    let mut reasons = vec![];
    match testing::report(feature)? {
        None => reasons.push("test-report.json missing; run `test run`".to_owned()),
        Some(rep) if !project::truthy(rep.get("passed")) => reasons.push("test-report.json shows failures".to_owned()),
        Some(_) => {}
    }
    match testing::findings(feature) {
        Ok((_, open)) if !open.is_empty() => reasons.push("review.md has open Important findings; resolve them, then `test review`".to_owned()),
        Ok(_) => {}
        Err(_) => reasons.push("review.md missing or incomplete; run `test review`".to_owned()),
    }
    Ok(reasons)
}

/// Environments at the `gate` tier in a `[deploy]` config table.
pub fn gated(deploy: &Value) -> Vec<String> {
    deploy["environments"].as_object().into_iter().flatten().filter(|(_, t)| *t == "gate").map(|(e, _)| e.clone()).collect()
}

pub fn check(ctx: &Ctx, feature: &Path, env: &str) -> Res {
    let cfg = project::get(&project::config(ctx)?, &["deploy"]).cloned().unwrap_or_default();
    let tier = cfg["environments"].get(env).and_then(Value::as_str).filter(|t| TIERS.contains(t));
    let Some(tier) = tier else {
        let mut known: Vec<&String> = cfg["environments"].as_object().map(|m| m.keys().collect()).unwrap_or_default();
        known.sort();
        return fail(format!("unknown environment {}; known: {}", pyjson::repr(env), pyjson::repr_list(&known)));
    };
    let mut reasons = readiness(feature)?;
    if tier == "gate" {
        if project::s(&cfg, &["rollback"]).is_empty() {
            reasons.push("no rollback command in .sdlc.toml deploy.rollback".into());
        } else if state(feature)?.get("rollback").is_none() {
            reasons.push("rollback not rehearsed; run `deploy rehearse` in staging first".into());
        }
    }
    if !reasons.is_empty() {
        return fail_with(reasons.join("; "), json!({"env": env, "tier": tier, "decision": "blocked", "reasons": reasons}));
    }
    Ok(verdict(json!({"ok": true, "env": env, "tier": tier, "decision": if tier == "free" { "allow" } else { "ask" }})))
}

/// A fresh directory name per call: the pid, a per-process counter and the time, so parallel rehearsals never collide.
fn scratch_dir() -> std::path::PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!("sdlc-rehearsal-{}-{n}-{nanos}", std::process::id()))
}

/// Run deploy.rollback in a throwaway detached worktree of HEAD; the checkout itself is never touched.
pub fn rehearse(ctx: &Ctx, feature: &Path) -> Res {
    let cmd = project::s(&project::config(ctx)?, &["deploy", "rollback"]).to_owned();
    if cmd.is_empty() {
        return fail("no rollback command in .sdlc.toml deploy.rollback");
    }
    let prefix = project::git(ctx, &["rev-parse", "--show-prefix"]);
    let tmp = scratch_dir();
    std::fs::create_dir_all(&tmp).or_else(|e| fail(format!("cannot create {}: {e}", tmp.display())))?;
    let tmp_s = tmp.to_string_lossy().into_owned();
    let added = project::run_git(ctx, &["worktree", "add", "--detach", &tmp_s, "HEAD"]);
    if added.code != 0 {
        let _ = std::fs::remove_dir_all(&tmp);
        return fail(format!("rollback rehearsal could not create a worktree: {}", added.stderr.trim()));
    }
    let cwd = tmp.join(&prefix);
    let missing = !cwd.is_dir();
    let mut result = if missing { None } else { Some(build::run_cmd(&Ctx::new(&cwd, ctx.env.clone()), &cmd)) };
    let removed = project::run_git(ctx, &["worktree", "remove", "--force", &tmp_s]);
    let _ = std::fs::remove_dir_all(&tmp);
    let Some(result) = result.as_mut() else {
        return fail(format!("project path {} does not exist at HEAD; commit it before rehearsing", if prefix.is_empty() { "." } else { prefix.as_str() }));
    };
    if removed.code != 0 {
        result.insert("leftover".into(), format!("worktree entry not removed ({}); run `git worktree prune`", removed.stderr.trim()).into());
    }
    let mut st = state(feature)?;
    let mut rollback = result.clone();
    rollback.insert("ts".into(), project::today().into());
    st["rollback"] = Value::Object(rollback);
    project::write_json(&feature.join("deploy.json"), &st)?;
    if result["exit"] != 0 {
        return fail_with("rollback rehearsal failed", Value::Object(result.clone()));
    }
    if let Some(leftover) = result.get("leftover").and_then(Value::as_str) {
        return fail_with(format!("rollback rehearsed, but the {leftover}"), Value::Object(result.clone()));
    }
    let mut out = verdict(json!({"ok": true}));
    out.extend(result.clone());
    Ok(out)
}

pub fn record(ctx: &Ctx, feature: &Path, env: &str) -> Res {
    check(ctx, feature, env)?;
    let mut data = state(feature)?;
    let entry = json!({"env": env, "ts": project::today(), "sha": project::head_commit(ctx)});
    if let Some(list) = data["deployments"].as_array_mut() {
        list.push(entry.clone());
    }
    project::write_json(&feature.join("deploy.json"), &data)?;
    let mut out = verdict(json!({"ok": true}));
    out.extend(entry.as_object().cloned().unwrap_or_default());
    out.insert("path".into(), json!(feature.join("deploy.json")));
    out.insert("next".into(), if env == "production" { "/sdlc:maintain" } else { "deploy to the next environment" }.into());
    Ok(out)
}

/// `git diff --stat main...HEAD` for the OKF bundle, so reviewers see what the change taught the knowledge base.
pub fn knowledge_diff(ctx: &Ctx) -> Res<String> {
    if !knowledge::enabled(ctx)? {
        return Ok("knowledge layer off".into());
    }
    let bundle = project::s(&knowledge::cfg(ctx)?, &["bundle"]).to_owned();
    let result = project::run_git(ctx, &["diff", "--stat", "main...HEAD", "--", &bundle]);
    if result.code != 0 {
        let why = result.stderr.trim().lines().last().unwrap_or("git diff failed").to_owned();
        return Ok(format!("diff unavailable: {why}"));
    }
    let stat = result.stdout.trim();
    Ok(if stat.is_empty() { format!("no knowledge changes under {bundle} against main") } else { format!("```\n{stat}\n```") })
}

fn shown(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

pub fn pr_body(ctx: &Ctx, feature: &Path) -> Res {
    let intent = project::read_text(&feature.join("intent.md"))?;
    let rep = testing::report(feature)?.unwrap_or_else(|| json!({}));
    let (important, nits) = match testing::findings(feature) {
        Ok((counts, _)) => (shown(&counts["important"]), shown(&counts["nits"])),
        Err(_) => ("?".into(), "?".into()),
    };
    let deviations: Map<String, Value> = build::deviations(feature)?;
    let mut dev_lines: Vec<String> = deviations
        .iter()
        .map(|(kind, items)| format!("- {}: {}", kind.replace('_', " "), items.as_array().into_iter().flatten().map(shown).collect::<Vec<_>>().join(", ")))
        .collect();
    if dev_lines.is_empty() {
        dev_lines.push("- none".into());
    }
    let mut documents = docs::documents(ctx, feature)?;
    if documents.is_empty() {
        documents.push("- none".into());
    }
    let passed = if project::truthy(rep.get("passed")) { "passed" } else { "missing/failed" };
    let cycles = rep.get("cycles").map_or("0".into(), shown);
    let plan = project::read_text(&feature.join("plan.md"))?;
    let mut lines: Vec<String> = vec![
        format!("## {}", a::title(&intent)),
        String::new(),
        "### Why".into(),
        a::section(&intent, "Problem").unwrap_or_default(),
        String::new(),
        "### Artifacts".into(),
        format!("- sdlc/{}/intent.md, spec.md, plan.md (accepted)", stages::name(feature)),
        format!("- test-report: {passed}, tdd cycles: {cycles}"),
        format!("- review: Important: {important}, Nit: {nits}"),
        String::new(),
        "### Proof".into(),
        a::section(&plan, "Proof").unwrap_or_default(),
        String::new(),
        "### Deviations from the approved plan".into(),
    ];
    lines.extend(dev_lines);
    lines.extend([String::new(), "### Knowledge".into(), knowledge_diff(ctx)?, String::new(), "### Documents".into()]);
    lines.extend(documents);
    lines.push(String::new());
    let path = feature.join("pr-body.md");
    project::write_text(&path, &lines.join("\n"))?;
    Ok(verdict(json!({"ok": true, "path": path, "next": format!("gh pr create --body-file {}", path.display())})))
}
