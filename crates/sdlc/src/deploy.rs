//! Deploy-stage mechanics: per-environment tiers, rollback rehearsal, release record, PR body.

use crate::artifacts as a;
use crate::project::{self, Ctx, Res, fail, fail_with, verdict};
use crate::{build, checkpoint, docs, knowledge, pyjson, testing};
use serde_json::{Map, Value, json};
use std::path::Path;

/// How an environment releases: `free` records, `ask` asks the user first, `gate` also needs a passing rollback rehearsal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Free,
    Ask,
    Gate,
}

impl Tier {
    pub fn name(self) -> &'static str {
        match self {
            Tier::Free => "free",
            Tier::Ask => "ask",
            Tier::Gate => "gate",
        }
    }

    pub fn parse(name: &str) -> Option<Tier> {
        [Tier::Free, Tier::Ask, Tier::Gate].into_iter().find(|t| t.name() == name)
    }

    /// The decision `deploy check` reports once nothing blocks the release.
    pub fn decision(self) -> Decision {
        if self == Tier::Free { Decision::Allow } else { Decision::Ask }
    }
}

/// What `deploy check` decides for an environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask,
    Blocked,
}

impl Decision {
    pub fn name(self) -> &'static str {
        match self {
            Decision::Allow => "allow",
            Decision::Ask => "ask",
            Decision::Blocked => "blocked",
        }
    }
}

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

/// Reasons the feature is not ready for any environment; empty when ready. The approved artifacts must be unchanged, the
/// test report must pass at a commit the code has not moved past, and `test review` must have recorded the review there.
pub fn readiness(ctx: &Ctx, feature: &Path) -> Res<Vec<String>> {
    let mut reasons = build::tampered(feature)?;
    let report = testing::report_problems(ctx, feature)?;
    let report_ok = report.is_empty();
    reasons.extend(report);
    match testing::findings(feature) {
        Ok((_, open)) if !open.is_empty() => reasons.push("review.md has open Important findings; resolve them, then `test review`".to_owned()),
        Ok(_) if report_ok => reasons.extend(testing::review_problems(ctx, feature)?),
        Ok(_) => {}
        Err(_) => reasons.push("review.md missing or incomplete; run `test review`".to_owned()),
    }
    Ok(reasons)
}

/// Whether the feature finished under sdlc 1.2, before the gates pinned hashes and recorded heads: an approval without
/// hashes, a passing test-report.json with no head and no review record, and a review.md with no open Important finding.
/// Such a feature still reads as complete (status, the post-edit plan note), as it did under 1.2; `deploy check` keeps
/// the full `readiness`, so releasing it again needs `build accept`, `test run` and `test review`.
pub fn finished_before_gates(feature: &Path) -> Res<bool> {
    if !build::approved_before_pinning(feature)? {
        return Ok(false);
    }
    let Some(rep) = testing::report(feature)? else { return Ok(false) };
    let legacy_report = project::truthy(rep.get("passed")) && rep.get("head").is_none() && rep.get("review").is_none();
    Ok(legacy_report && matches!(testing::findings(feature), Ok((_, open)) if open.is_empty()))
}

/// Whether the test stage is done: ready to deploy, or finished before the gates existed (`finished_before_gates`).
pub fn loop_complete(ctx: &Ctx, feature: &Path) -> Res<bool> {
    Ok(readiness(ctx, feature)?.is_empty() || finished_before_gates(feature)?)
}

/// Why the recorded rollback rehearsal does not cover `cmd` at the current code, plus a note when HEAD moved by SDLC-only
/// commits since (no new rehearsal needed).
fn rehearsal(ctx: &Ctx, feature: &Path, cmd: &str) -> Res<(Vec<String>, Option<String>)> {
    let st = state(feature)?;
    let Some(rollback) = st.get("rollback") else {
        return Ok((vec!["rollback not rehearsed; run `deploy rehearse` in staging first".into()], None));
    };
    if rollback.get("exit").and_then(Value::as_i64) != Some(0) {
        let exit = rollback.get("exit").map_or_else(|| "none".to_owned(), pyjson::str_of);
        return Ok((vec![format!("rollback rehearsal failed (exit {exit}); fix deploy.rollback, then `deploy rehearse` again")], None));
    }
    if project::s(rollback, &["cmd_sha256"]) != docs::sha256(cmd.as_bytes()) {
        return Ok((vec!["rollback command changed since the rehearsal; rehearse again with `deploy rehearse`".into()], None));
    }
    let head = project::s(rollback, &["head"]);
    Ok(match checkpoint::code_since(ctx, head) {
        Ok(files) if files.is_empty() => {
            let note = (head != project::head_commit(ctx))
                .then(|| "HEAD moved since the rollback rehearsal, by SDLC-only commits; the rehearsal still stands".to_owned());
            (vec![], note)
        }
        Ok(files) => (vec![format!("code changed since the rollback rehearsal ({}); rehearse again with `deploy rehearse`", files.join(", "))], None),
        Err(b) => (vec![format!("rollback rehearsal: {b}; rehearse again with `deploy rehearse`")], None),
    })
}

/// Environments at the `gate` tier in a `[deploy]` config table.
pub fn gated(deploy: &Value) -> Vec<String> {
    deploy["environments"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, t)| t.as_str().and_then(Tier::parse) == Some(Tier::Gate))
        .map(|(e, _)| e.clone())
        .collect()
}

pub fn check(ctx: &Ctx, feature: &Path, env: &str) -> Res {
    let cfg = project::get(&*project::config(ctx)?, &["deploy"]).cloned().unwrap_or_default();
    let tier = cfg["environments"].get(env).and_then(Value::as_str).and_then(Tier::parse);
    let Some(tier) = tier else {
        let mut known: Vec<&String> = cfg["environments"].as_object().map(|m| m.keys().collect()).unwrap_or_default();
        known.sort();
        return fail(format!("unknown environment {}; known: {}", pyjson::repr(env), pyjson::repr_list(&known)));
    };
    let mut reasons = readiness(ctx, feature)?;
    let mut note = None;
    if tier == Tier::Gate {
        let cmd = project::s(&cfg, &["rollback"]);
        if cmd.is_empty() {
            reasons.push("no rollback command in .sdlc.toml deploy.rollback".into());
        } else {
            let (more, said) = rehearsal(ctx, feature, cmd)?;
            reasons.extend(more);
            note = said;
        }
    }
    if !reasons.is_empty() {
        return fail_with(reasons.join("; "), json!({"env": env, "tier": tier.name(), "decision": Decision::Blocked.name(), "reasons": reasons}));
    }
    let mut out = verdict(json!({"ok": true, "env": env, "tier": tier.name(), "decision": tier.decision().name()}));
    if let Some(note) = note {
        out.insert("note".into(), note.into());
    }
    Ok(out)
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
    let cmd = project::s(&*project::config(ctx)?, &["deploy", "rollback"]).to_owned();
    if cmd.is_empty() {
        return fail("no rollback command in .sdlc.toml deploy.rollback");
    }
    let prefix = project::git(ctx, &["rev-parse", "--show-prefix"]);
    let tmp = scratch_dir();
    project::make_dir(&tmp)?;
    let tmp_s = tmp.to_string_lossy().into_owned();
    // A full checkout that runs the project's checkout hooks (and LFS smudge): a long call.
    let added = project::run_git_with(ctx, &["worktree", "add", "--detach", &tmp_s, "HEAD"], project::Opts::long());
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
    rollback.insert("cmd_sha256".into(), docs::sha256(cmd.as_bytes()).into());
    rollback.insert("head".into(), project::head_commit(ctx).into());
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

/// `git diff --stat <pack_base>...HEAD` for the OKF bundle (`[knowledge] pack_base`), so reviewers see what the change
/// taught the knowledge base.
pub fn knowledge_diff(ctx: &Ctx) -> Res<String> {
    if !knowledge::enabled(ctx)? {
        return Ok("knowledge layer off".into());
    }
    let bundle = project::s(&knowledge::cfg(ctx)?, &["bundle"]).to_owned();
    let base = testing::base(ctx)?;
    let result = project::run_git(ctx, &["diff", "--stat", &format!("{base}...HEAD"), "--", &bundle]);
    if result.code != 0 {
        let why = result.stderr.trim().lines().last().unwrap_or("git diff failed").to_owned();
        return Ok(format!("diff unavailable: {why}"));
    }
    let stat = result.stdout.trim();
    Ok(if stat.is_empty() { format!("no knowledge changes under {bundle} against {base}") } else { format!("```\n{stat}\n```") })
}

pub fn pr_body(ctx: &Ctx, feature: &Path) -> Res {
    let intent = project::read_text(&feature.join("intent.md"))?;
    let rep = testing::report(feature)?.unwrap_or_else(|| json!({}));
    let (important, nits) = match testing::findings(feature) {
        Ok((counts, _)) => (pyjson::str_of(&counts["important"]), pyjson::str_of(&counts["nits"])),
        Err(_) => ("?".into(), "?".into()),
    };
    let deviations: Map<String, Value> = build::deviations(feature)?;
    let mut dev_lines: Vec<String> = deviations
        .iter()
        .map(|(kind, items)| {
            format!("- {}: {}", kind.replace('_', " "), items.as_array().into_iter().flatten().map(pyjson::str_of).collect::<Vec<_>>().join(", "))
        })
        .collect();
    if dev_lines.is_empty() {
        dev_lines.push("- none".into());
    }
    let mut documents = docs::documents(ctx, feature)?;
    if documents.is_empty() {
        documents.push("- none".into());
    }
    let passed = if project::truthy(rep.get("passed")) { "passed" } else { "missing/failed" };
    let cycles = rep.get("cycles").map_or("0".into(), pyjson::str_of);
    let plan = project::read_text(&feature.join("plan.md"))?;
    let mut lines: Vec<String> = vec![
        format!("## {}", a::title(&intent)),
        String::new(),
        "### Why".into(),
        a::section(&intent, "Problem").unwrap_or_default(),
        String::new(),
        "### Artifacts".into(),
        format!("- sdlc/{}/intent.md, spec.md, plan.md (accepted)", project::file_name(feature)),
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
