//! Build-stage mechanics: the approved plan, the red/green TDD log, plan sync in both directions, fix lock.

use crate::artifacts as a;
use crate::checkpoint;
use crate::project::{self, Ctx, Opts, Res, Verdict, fail, fail_with, verdict};
use crate::stages;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;

/// REVIEW.md: `test run` copies the template in.
pub const SDLC_OWNED: &[&str] = &["sdlc/", ".sdlc.toml", "CLAUDE.md", "REVIEW.md"];
/// What the user approved at `build accept`: the plan's files and steps, and the commit the build starts from.
pub const APPROVED: &str = "approved.json";
/// `2`, `2: parse`, `step 2`: the plan step a TDD log entry belongs to.
static STEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:step[\s-]*)?(\d+)\b").expect("valid"));

/// A configured shell command's outcome: the command, its exit and the last 20 lines of its output.
pub fn run_cmd(ctx: &Ctx, cmd: &str) -> Verdict {
    let out = project::run_shell(ctx, cmd, Opts::default());
    let both = format!("{}{}", out.stdout, out.stderr);
    let lines: Vec<&str> = both.trim().lines().collect();
    let tail = lines[lines.len().saturating_sub(20)..].join("\n");
    verdict(json!({"cmd": cmd, "exit": out.code, "tail": tail}))
}

fn field<'a>(entry: &'a Value, key: &str) -> &'a str {
    entry.get(key).and_then(Value::as_str).unwrap_or("")
}

/// The step name of every completed red->green pair, matched per step name in order.
pub fn completed(log: &[Value]) -> Vec<String> {
    let mut done = vec![];
    let mut open: BTreeSet<&str> = BTreeSet::new();
    for entry in log {
        match field(entry, "phase") {
            "red" => {
                open.insert(field(entry, "step"));
            }
            "green" if open.remove(field(entry, "step")) => done.push(field(entry, "step").to_owned()),
            _ => {}
        }
    }
    done
}

pub fn cycles(log: &[Value]) -> usize {
    completed(log).len()
}

/// What an approval pins: plan.md's files and its numbered steps.
pub fn plan_state(feature: &Path) -> Res<Value> {
    let text = project::read_text(&feature.join("plan.md"))?;
    let files = a::list_items(&a::section(&text, "Files that change").unwrap_or_default());
    let steps: Map<String, Value> =
        a::numbered(&a::section(&text, "Order of work").unwrap_or_default()).into_iter().map(|(n, t)| (n.to_string(), t.into())).collect();
    Ok(json!({"files": files, "steps": steps}))
}

/// Record the plan as approved. A later approval keeps the first one's base commit: the build is measured from where it started.
pub fn approve(ctx: &Ctx, feature: &Path) -> Res<Verdict> {
    let path = feature.join(APPROVED);
    let earlier = project::read_json(&path, json!({}))?;
    let base = earlier.get("base").and_then(Value::as_str).filter(|b| !b.is_empty()).map_or_else(|| project::head_commit(ctx), str::to_owned);
    let state = plan_state(feature)?;
    let data = json!({"base": base, "ts": project::today(), "files": state["files"], "steps": state["steps"]});
    project::write_json(&path, &data)?;
    let short: String = base.chars().take(12).collect();
    Ok(verdict(
        json!({"path": path, "base": short, "files": state["files"].as_array().map_or(0, Vec::len), "steps": state["steps"].as_object().map_or(0, Map::len)}),
    ))
}

fn approved(feature: &Path) -> Res<Option<Value>> {
    let data = project::read_json(&feature.join(APPROVED), Value::Null)?;
    Ok(project::truthy(Some(&data)).then_some(data))
}

fn strings(v: &Value) -> BTreeSet<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_owned)).collect()
}

/// How plan.md differs now from the plan the user approved; empty when it does not, or when nothing was approved.
pub fn deviations(feature: &Path) -> Res<Verdict> {
    let Some(approved) = approved(feature)? else { return Ok(Verdict::new()) };
    let now = plan_state(feature)?;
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

/// Numbered plan.md steps with no completed red->green cycle. A log step belongs to the plan step whose number it starts with.
pub fn missing_steps(feature: &Path, log: &[Value]) -> Res<Vec<String>> {
    let done: BTreeSet<String> = completed(log).iter().filter_map(|s| STEP.captures(s.trim()).map(|m| m[1].to_owned())).collect();
    let state = plan_state(feature)?;
    Ok(state["steps"].as_object().into_iter().flatten().map(|(n, _)| n.clone()).filter(|n| !done.contains(n)).collect())
}

/// Planned files the build never changed since the approval's base commit; empty when there is no approval or the base is gone (a rebase).
pub fn untouched(ctx: &Ctx, feature: &Path) -> Res<Vec<String>> {
    let Some(approved) = approved(feature)? else { return Ok(vec![]) };
    let diff = project::run_git(ctx, &["diff", "--name-only", "--relative", approved["base"].as_str().unwrap_or(""), "--"]);
    if diff.code != 0 {
        return Ok(vec![]);
    }
    let mut touched: BTreeSet<String> = diff.stdout.lines().map(str::to_owned).collect();
    touched.extend(project::changed_files(ctx, &[]));
    Ok(planned_files(feature)?.into_iter().filter(|f| !touched.contains(f)).collect())
}

/// Python's `shlex.quote`.
pub fn shell_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".into();
    }
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c)) {
        return s.to_owned();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

/// `[commands] test_one` rendered for `selector` (shell-quoted), or None when either is missing.
pub fn scoped(ctx: &Ctx, selector: Option<&str>) -> Res<Option<String>> {
    let conf = project::config(ctx)?;
    let template = project::s(&conf, &["commands", "test_one"]);
    Ok(selector.filter(|s| !s.is_empty() && template.contains("{selector}")).map(|s| template.replace("{selector}", &shell_quote(s))))
}

fn with(mut base: Verdict, extra: &Verdict) -> Value {
    base.extend(extra.clone());
    Value::Object(base)
}

/// Record a red or green run. With `selector` and `[commands] test_one`, red runs that one test, and green runs it
/// first and the full suite only once it passes. A passing green also runs plan sync and commits the step.
pub fn tdd(ctx: &Ctx, feature: &Path, phase: &str, step: &str, selector: Option<&str>) -> Res {
    let full = project::s(&project::config(ctx)?, &["commands", "test"]).to_owned();
    let one = scoped(ctx, selector)?;
    let log_path = feature.join("tdd.jsonl");
    let mut log = project::read_jsonl(&log_path)?;
    if phase == "green" && !log.iter().any(|e| field(e, "phase") == "red" && field(e, "step") == step) {
        return fail(format!("no red run recorded for step '{step}'; run `build red {step}` first"));
    }
    let cmd = one.clone().unwrap_or_else(|| full.clone());
    let mut result = run_cmd(ctx, &cmd);
    let exit = |r: &Verdict| r["exit"].as_i64().unwrap_or(-1);
    if phase == "red" && exit(&result) == 0 {
        return Err(project::blocked(format!("tests passed; a red step must fail first ({cmd})"), Value::Object(result)));
    }
    if phase == "green" {
        if exit(&result) != 0 {
            return Err(project::blocked("tests still failing; fix the code, not the tests", Value::Object(result)));
        }
        if one.is_some() {
            result = run_cmd(ctx, &full);
            if exit(&result) != 0 {
                return Err(project::blocked("the step's test passes but the full suite fails; fix the code, not the tests", Value::Object(result)));
            }
        }
    }
    let entry = json!({"phase": phase, "step": step, "exit": result["exit"], "ts": project::today()});
    project::append_jsonl(&log_path, &entry)?;
    log.push(entry);
    let mut out = verdict(json!({"ok": true, "phase": phase, "step": step, "cycles": cycles(&log)}));
    if selector.is_some() {
        out.insert("scoped".into(), one.is_some().into());
    }
    if phase == "red" {
        out.insert("tail".into(), result["tail"].clone());
        return Ok(out);
    }
    let synced = project::attempt(|| sync(ctx, feature));
    let ok = synced["ok"] == true;
    out.insert("sync".into(), Value::Object(synced));
    if ok {
        out.insert("commit".into(), Value::Object(project::attempt(|| commit_step(ctx, feature, step))));
    } else {
        out.insert("next".into(), "list the unplanned files in plan.md 'Files that change' or revert them, then `build sync` and commit the step".into());
    }
    Ok(out)
}

/// Commit everything the step changed as `build(<slug>): <step>`; plan sync has passed, so every changed file is planned or SDLC-owned.
pub fn commit_step(ctx: &Ctx, feature: &Path, step: &str) -> Res {
    let conf = project::config(ctx)?;
    if !(project::truthy(project::get(&conf, &["build", "commit_steps"])) && checkpoint::enabled(ctx)?) {
        return Ok(verdict(json!({"ok": true, "committed": false, "skipped": "step commits disabled"})));
    }
    if checkpoint::busy(ctx) {
        return Ok(verdict(json!({"ok": true, "committed": false, "reason": "a merge, rebase, cherry-pick or revert is in progress"})));
    }
    let files = project::changed_files(ctx, &[]);
    if files.is_empty() {
        return Ok(verdict(json!({"ok": true, "committed": false, "reason": "nothing to commit"})));
    }
    let message = format!("build({}): {step}", stages::name(feature));
    let names: Vec<&str> = files.iter().map(String::as_str).collect();
    for argv in [[&["add", "--"][..], &names].concat(), [&["commit", "-m", message.as_str(), "--"][..], &names].concat()] {
        let out = project::run_git(ctx, &argv);
        if out.code != 0 {
            let text = if out.stderr.trim().is_empty() { out.stdout.trim().to_owned() } else { out.stderr.trim().to_owned() };
            let last = text.lines().last().unwrap_or("no output").to_owned();
            return fail_with(format!("git {} failed: {last}", argv[0]), json!({"committed": false, "message": message}));
        }
    }
    Ok(verdict(json!({"ok": true, "committed": true, "message": message, "files": files.len()})))
}

pub fn simplify_required(ctx: &Ctx) -> Res<bool> {
    Ok(!ctx.env.off("SDLC_SIMPLIFY") && project::truthy(project::get(&project::config(ctx)?, &["build", "require_simplify"])))
}

/// A simplify pass is recorded and no step went green after it.
pub fn simplified(log: &[Value]) -> bool {
    log.iter().rev().map(|e| field(e, "phase")).find(|p| *p == "green" || *p == "simplify") == Some("simplify")
}

/// Record the `/simplify` pass over the finished build: the test and lint commands pass, plan sync passes, and the
/// result is committed as `build(<slug>): simplify`; `test run` is refused without one since the last green.
pub fn simplify(ctx: &Ctx, feature: &Path) -> Res {
    let conf = project::config(ctx)?;
    let mut results = vec![];
    for name in ["test", "lint"] {
        let cmd = project::s(&conf, &["commands", name]);
        if !cmd.is_empty() {
            results.push(with(verdict(json!({"name": name})), &run_cmd(ctx, cmd)));
        }
    }
    let failed: Vec<&Value> = results.iter().filter(|r| r["exit"] != 0).map(|r| &r["name"]).collect();
    if !failed.is_empty() {
        return fail_with("checks failed after /simplify: fix the simplification or revert it, never the tests", json!({"failed": failed, "results": results}));
    }
    sync(ctx, feature)?;
    let commit = project::attempt(|| commit_step(ctx, feature, "simplify"));
    project::append_jsonl(&feature.join("tdd.jsonl"), &json!({"phase": "simplify", "step": "simplify", "exit": 0, "ts": project::today()}))?;
    Ok(verdict(json!({"ok": true, "phase": "simplify", "commit": commit, "next": "/sdlc:test"})))
}

pub fn planned_files(feature: &Path) -> Res<Vec<String>> {
    let plan = feature.join("plan.md");
    if !plan.exists() {
        return Ok(vec![]);
    }
    Ok(a::list_items(&a::section(&project::read_text(&plan)?, "Files that change").unwrap_or_default()))
}

pub fn is_sdlc_owned(rel: &str) -> bool {
    SDLC_OWNED.iter().any(|p| rel.starts_with(p))
}

pub fn sync(ctx: &Ctx, feature: &Path) -> Res {
    let planned = planned_files(feature)?;
    let unplanned: Vec<String> = project::changed_files(ctx, &[]).into_iter().filter(|f| !planned.contains(f) && !is_sdlc_owned(f)).collect();
    if !unplanned.is_empty() {
        return fail_with("changed files not listed in plan.md; add them in the same commit", json!({"unplanned": unplanned, "planned": planned}));
    }
    Ok(verdict(json!({"ok": true, "unplanned": []})))
}

pub fn fix(feature: &Path, state: &str) -> Res {
    let lock = feature.join(".fix-lock");
    let on = state == "on";
    if on {
        project::write_text(&lock, "")?;
    } else {
        let _ = std::fs::remove_file(&lock);
    }
    Ok(verdict(json!({"ok": true, "fix_lock": on, "next": if on { "test files are read-only while the lock is on" } else { "/sdlc:test" }})))
}
