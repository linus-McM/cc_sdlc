//! The red/green TDD log: recording a step, where the build stands, the simplify pass and the step commit.

use super::*;
use crate::checkpoint;
use crate::project::{self, Ctx, Res, Verdict, fail, fail_with, verdict};
use regex::Regex;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::LazyLock;

/// Output that says no test ran, or the runner itself is broken: a red for the wrong reason.
pub(super) static WRONG_RED: LazyLock<Regex> = LazyLock::new(|| {
    project::regex(
        r"(?im)no test files found|no tests ran|no tests found|collected 0 items|timed out waiting .*webserver|executable doesn't exist|command not found",
    )
});
/// mocha's `0 passing` is a wrong-reason red only when no test failed either: `0 passing` with `1 failing` is a real red.
pub(super) static NONE_PASSING: LazyLock<Regex> = LazyLock::new(|| project::regex(r"(?im)(?:^|\s)0 passing\b"));
pub(super) static SOME_FAILING: LazyLock<Regex> = LazyLock::new(|| project::regex(r"(?im)(?:^|\s)[1-9]\d* failing\b"));
/// Exit codes of a shell that never ran the tests: timeout, not executable, not found.
pub(super) const WRONG_EXITS: &[(i64, &str)] = &[(124, "timed out"), (126, "not executable"), (127, "command not found")];

/// Whether the log's last red or green for `key` is a red: the step's test is written and waits for its green.
pub(super) fn open_red(log: &[Value], key: &str) -> bool {
    log.iter().rev().filter(|e| matches!(Phase::of(e), Some(Phase::Red | Phase::Green)) && step_key(project::s(e, &["step"])) == key).find_map(Phase::of)
        == Some(Phase::Red)
}

/// The step name with its label filled from plan.md: `4` and `step 4` become `4: <text>`. A number plan.md does not
/// have is refused; a name without a number passes unchanged.
pub(super) fn resolve_step(feature: &Path, step: &str) -> Res<String> {
    let Some(m) = STEP.captures(step.trim()) else { return Ok(step.to_owned()) };
    let n = m[1].to_owned();
    let plan = Plan::load(feature)?;
    let Some(text) = plan.step(&n) else {
        let have: Vec<String> = plan.steps.iter().map(|(k, _)| k.to_string()).collect();
        return fail_with(format!("step {n} is not in plan.md Order of work (steps {}); add it to plan.md first", have.join(", ")), json!({"steps": have}));
    };
    let label = step.trim()[m.get(0).expect("whole match").end()..].trim_start_matches([':', '.', ')', '-', ' ']).trim();
    Ok(if label.is_empty() { format!("{n}: {text}") } else { step.to_owned() })
}

/// Where the build stands: the first plan step without a green (and whether its red is written), the steps done and
/// remaining, and the one `next` instruction.
pub fn position(ctx: &Ctx, feature: &Path, log: &[Value]) -> Res<Verdict> {
    let plan = Plan::read(feature)?;
    let missing = plan.missing(log);
    let done: Vec<String> = plan.steps.iter().map(|(n, _)| n.to_string()).filter(|n| !missing.contains(n)).collect();
    let mut out = verdict(json!({"done": done, "remaining": missing}));
    let Some((n, text)) = missing.first().and_then(|m| plan.steps.iter().find(|(k, _)| k.to_string() == *m)) else {
        let next = if simplify_required(ctx)? && !simplified(log) {
            "every plan step is green: run /simplify over the branch diff, then `sdlc build simplify`"
        } else {
            "/sdlc:test"
        };
        out.extend(verdict(json!({"step": null, "next": next})));
        return Ok(out);
    };
    let (phase, next) = if open_red(log, &n.to_string()) {
        ("green", format!("make step {n} pass with the smallest change, then `sdlc build green {n}`"))
    } else {
        ("red", format!("step {n}: {text} — write its test, then `sdlc build red {n}`"))
    };
    out.extend(verdict(json!({"step": n, "text": text, "phase": phase, "next": next})));
    Ok(out)
}

/// `build resume`: the next unfinished plan step from plan.md and tdd.jsonl, and what to do about it.
pub fn resume(ctx: &Ctx, feature: &Path) -> Res {
    let log = project::read_jsonl(&feature.join("tdd.jsonl"))?;
    let mut out = verdict(json!({"ok": true, "slug": project::file_name(feature)}));
    out.extend(position(ctx, feature, &log)?);
    Ok(out)
}

/// Record a red or green run. With `selector` and `[commands] test_one`, red runs that one test, and green runs it
/// first and the full suite only once it passes. A passing green also runs plan sync and commits the step.
pub fn tdd(ctx: &Ctx, feature: &Path, phase: Phase, step: &str, selector: Option<&str>) -> Res {
    let conf = project::config(ctx)?;
    let full = project::s(&conf, &["commands", "test"]).to_owned();
    let one = scoped(ctx, selector)?;
    let log_path = feature.join("tdd.jsonl");
    let mut log = project::read_jsonl(&log_path)?;
    let given = step;
    let step = resolve_step(feature, given)?;
    let step = step.as_str();
    let key = step_key(step);
    if phase == Phase::Green && !log.iter().any(|e| Phase::of(e) == Some(Phase::Red) && step_key(project::s(e, &["step"])) == key) {
        return fail(format!("no red run recorded for step '{given}'; run `build red {given}` first"));
    }
    let cmd = one.clone().unwrap_or_else(|| full.clone());
    let mut result = run_test(ctx, &cmd);
    let exit = |r: &Verdict| r["exit"].as_i64().unwrap_or(-1);
    if phase == Phase::Red && exit(&result) == 0 {
        return Err(project::blocked(format!("tests passed; a red step must fail first ({cmd})"), Value::Object(result)));
    }
    if phase == Phase::Red {
        if let Some(why) = wrong_red(exit(&result), result["tail"].as_str().unwrap_or("")) {
            return Err(project::blocked(
                format!("wrong-reason red: {why}; a red must fail on the step's new assertion, not because no test ran or the runner is broken ({cmd})"),
                Value::Object(result),
            ));
        }
    }
    if phase == Phase::Green {
        if exit(&result) != 0 {
            return Err(project::blocked("tests still failing; fix the code, not the tests", Value::Object(result)));
        }
        if one.is_some() {
            result = run_test(ctx, &full);
            if exit(&result) != 0 {
                return Err(project::blocked("the step's test passes but the full suite fails; fix the code, not the tests", Value::Object(result)));
            }
        }
        let checks = run_checks(ctx, &conf, &["typecheck", "lint"]);
        let failed: Vec<&str> = checks.iter().filter(|r| r["exit"] != 0).filter_map(|r| r["name"].as_str()).collect();
        if !failed.is_empty() {
            return fail_with(
                format!("tests pass but {} failed; fix the code, then `sdlc build green {key}` again", failed.join(" and ")),
                json!({"failed": failed, "results": checks}),
            );
        }
    }
    let entry = json!({"phase": phase.name(), "step": step, "exit": result["exit"], "ts": project::today()});
    project::append_jsonl(&log_path, &entry)?;
    log.push(entry);
    let mut out = verdict(json!({"ok": true, "phase": phase.name(), "step": step, "cycles": cycles(&log)}));
    if selector.is_some() {
        out.insert("scoped".into(), one.is_some().into());
    }
    out.insert("next".into(), position(ctx, feature, &log)?["next"].clone());
    if phase == Phase::Red {
        out.insert("tail".into(), result["tail"].clone());
        handover(ctx, feature, &format!("red {key}"), &mut out);
        return Ok(out);
    }
    let synced = project::attempt(|| sync(ctx, feature));
    let ok = synced["ok"] == true;
    if !ok {
        let unplanned: Vec<String> = project::strings(synced.get("unplanned")).iter().map(|p| project::shell_quote(p)).collect();
        out.insert("next".into(), format!("`sdlc plan files add {}` (or revert them), then `sdlc build sync` and commit the step", unplanned.join(" ")).into());
    }
    out.insert("sync".into(), Value::Object(synced));
    handover(ctx, feature, &format!("green {key}"), &mut out);
    if ok {
        out.insert("commit".into(), Value::Object(project::attempt(|| commit_step(ctx, feature, step))));
    }
    Ok(out)
}

/// Rewrite HANDOVER.md after a red or green, before the step commit takes it along; the verdict reports it as `handover`.
pub(super) fn handover(ctx: &Ctx, feature: &Path, action: &str, out: &mut Verdict) {
    if !crate::handover::enabled(ctx).unwrap_or(false) {
        return;
    }
    let next = out.get("next").and_then(Value::as_str).unwrap_or("sdlc build resume").to_owned();
    let written = crate::handover::write_for(ctx, feature, "build", action, &feature.join("plan.md"), &next);
    out.insert("handover".into(), written.map_or_else(|b| Value::Object(b.verdict), Value::String));
}

/// HANDOVER.md's `## Progress` block from plan.md and tdd.jsonl; None before plan.md has numbered steps.
pub fn progress(feature: &Path) -> Res<Option<String>> {
    let plan = Plan::load(feature)?;
    if plan.steps.is_empty() {
        return Ok(None);
    }
    let log = project::read_jsonl(&feature.join("tdd.jsonl"))?;
    let missing = plan.missing(&log);
    let remaining = if missing.is_empty() { "none".to_owned() } else { missing.join(", ") };
    let mut lines = vec![format!("Steps green: {} of {}; remaining: {remaining}", plan.steps.len() - missing.len(), plan.steps.len())];
    for (phase, label) in [(Phase::Red, "Last red"), (Phase::Green, "Last green")] {
        if let Some(e) = log.iter().rev().find(|e| Phase::of(e) == Some(phase)) {
            lines.push(format!("{label}: {} ({})", project::s(e, &["step"]), project::s(e, &["ts"])));
        }
    }
    Ok(Some(format!("## Progress\n{}\n", lines.join("\n"))))
}

/// Why a failing run is not a real red: a shell exit that never ran the tests, or output that says none ran.
pub fn wrong_red(exit: i64, tail: &str) -> Option<String> {
    if let Some((code, what)) = WRONG_EXITS.iter().find(|(c, _)| *c == exit) {
        return Some(format!("exit {code} ({what})"));
    }
    let none_ran = WRONG_RED.find(tail).or_else(|| NONE_PASSING.find(tail).filter(|_| !SOME_FAILING.is_match(tail)));
    none_ran.map(|m| format!("the output says `{}`", m.as_str().trim()))
}

/// Commit everything the step changed as `build(<slug>): <step>`; plan sync has passed, so every changed file is planned or SDLC-owned.
pub fn commit_step(ctx: &Ctx, feature: &Path, step: &str) -> Res {
    let conf = project::config(ctx)?;
    if !(project::truthy(project::get(&conf, &["build", "commit_steps"])) && checkpoint::enabled(ctx)?) {
        return Ok(verdict(
            json!({"ok": true, "committed": false, "skipped": "step commits disabled", "next": "step commits are off: commit the step by hand"}),
        ));
    }
    if let Some(skip) = checkpoint::deferred(ctx) {
        return Ok(skip);
    }
    let files = project::changed_files(ctx, &[]);
    if files.is_empty() {
        return Ok(verdict(json!({"ok": true, "committed": false, "reason": "nothing to commit"})));
    }
    let message = format!("build({}): {step}", project::file_name(feature));
    checkpoint::commit_files(ctx, &files, &message, checkpoint::Commit { hooks: true, env: &[], stdout_fallback: true })?;
    Ok(verdict(json!({"ok": true, "committed": true, "message": message, "files": files.len()})))
}

pub fn simplify_required(ctx: &Ctx) -> Res<bool> {
    project::layer_on(ctx, "SDLC_SIMPLIFY", &["build", "require_simplify"])
}

/// A simplify pass is recorded and no step went green after it.
pub fn simplified(log: &[Value]) -> bool {
    log.iter().rev().filter_map(Phase::of).find(|p| *p != Phase::Red) == Some(Phase::Simplify)
}

/// Record the `/simplify` pass over the finished build: the test and lint commands pass, plan sync passes, and the
/// result is committed as `build(<slug>): simplify`; `test run` is refused without one since the last green.
pub fn simplify(ctx: &Ctx, feature: &Path) -> Res {
    let conf = project::config(ctx)?;
    let results = run_checks(ctx, &conf, &["test", "lint"]);
    let failed: Vec<&Value> = results.iter().filter(|r| r["exit"] != 0).map(|r| &r["name"]).collect();
    if !failed.is_empty() {
        return fail_with("checks failed after /simplify: fix the simplification or revert it, never the tests", json!({"failed": failed, "results": results}));
    }
    sync(ctx, feature)?;
    let commit = project::attempt(|| commit_step(ctx, feature, "simplify"));
    project::append_jsonl(&feature.join("tdd.jsonl"), &json!({"phase": Phase::Simplify.name(), "step": "simplify", "exit": 0, "ts": project::today()}))?;
    Ok(verdict(json!({"ok": true, "phase": Phase::Simplify.name(), "commit": commit, "next": "/sdlc:test"})))
}
