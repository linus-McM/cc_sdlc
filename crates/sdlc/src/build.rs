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

/// REVIEW.md: `test run` copies the template in. The SDLC home (`sdlc/` unless SDLC_HOME moves it) is owned too.
pub const SDLC_OWNED: &[&str] = &[".sdlc.toml", "CLAUDE.md", "REVIEW.md"];
/// Files in a feature directory that only the binary writes: the hooks deny Claude's edits to them.
pub const BINARY_OWNED: &[&str] = &[APPROVED, "tdd.jsonl", "test-report.json", "deploy.json", ".fix-lock", "pr-body.md"];
/// The artifacts `build accept` pins by hash; their `Status:` line is the binary's to change.
pub const PINNED: &[&str] = &["intent.md", "spec.md", "plan.md"];
/// What the user approved at `build accept`: the plan's files and steps, and the commit the build starts from.
pub const APPROVED: &str = "approved.json";
/// `2`, `2: parse`, `step 2`: the plan step a TDD log entry belongs to.
static STEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:step[\s-]*)?(\d+)\b").expect("valid"));
/// Output that says no test ran, or the runner itself is broken: a red for the wrong reason.
static WRONG_RED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?im)no test files found|no tests ran|no tests found|collected 0 items|timed out waiting .*webserver|executable doesn't exist|command not found",
    )
    .expect("valid")
});
/// mocha's `0 passing` is a wrong-reason red only when no test failed either: `0 passing` with `1 failing` is a real red.
static NONE_PASSING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?im)(?:^|\s)0 passing\b").expect("valid"));
static SOME_FAILING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?im)(?:^|\s)[1-9]\d* failing\b").expect("valid"));
/// Exit codes of a shell that never ran the tests: timeout, not executable, not found.
const WRONG_EXITS: &[(i64, &str)] = &[(124, "timed out"), (126, "not executable"), (127, "command not found")];

/// Seconds a `[commands]` line may run unless `[commands] timeout` says otherwise.
pub const COMMAND_TIMEOUT: u64 = 300;

/// A configured shell command's outcome: the command, its exit and the last 20 lines of its output. Whatever it starts
/// in the background (a server a deploy or rollback brings up) keeps running.
pub fn run_cmd(ctx: &Ctx, cmd: &str) -> Verdict {
    run_configured(ctx, cmd, false)
}

/// `run_cmd` for a test command: it runs in its own process group, killed when it exits or times out, so a dev server
/// or watcher the tests started never outlives them.
pub fn run_test(ctx: &Ctx, cmd: &str) -> Verdict {
    run_configured(ctx, cmd, true)
}

fn run_configured(ctx: &Ctx, cmd: &str, group: bool) -> Verdict {
    let limit = project::config(ctx).ok().and_then(|c| project::get(&c, &["commands", "timeout"]).cloned());
    let timeout = project::timeout_of(limit.as_ref(), COMMAND_TIMEOUT);
    let out = project::run_shell(ctx, cmd, Opts { timeout, group, ..Opts::default() });
    let both = format!("{}{}", out.stdout, out.stderr);
    let lines: Vec<&str> = both.trim().lines().collect();
    let tail = lines[lines.len().saturating_sub(20)..].join("\n");
    verdict(json!({"cmd": cmd, "exit": out.code, "tail": tail}))
}

fn field<'a>(entry: &'a Value, key: &str) -> &'a str {
    project::s(entry, &[key])
}

/// The plan step number a step name names: `3`, `step 3` and `3: parse` all name "3".
pub fn step_number(step: &str) -> Option<String> {
    STEP.captures(step.trim()).map(|m| m[1].to_owned())
}

/// What a TDD log entry is matched by: its step number, else the name itself; `13: x` and `13: x y` are one step.
pub fn step_key(step: &str) -> String {
    step_number(step).unwrap_or_else(|| step.trim().to_owned())
}

/// The step name of every completed red->green pair, matched per step (`step_key`) in order.
pub fn completed(log: &[Value]) -> Vec<String> {
    let mut done = vec![];
    let mut open: BTreeSet<String> = BTreeSet::new();
    for entry in log {
        let step = field(entry, "step");
        match field(entry, "phase") {
            "red" => {
                open.insert(step_key(step));
            }
            "green" if open.remove(&step_key(step)) => done.push(step.to_owned()),
            _ => {}
        }
    }
    done
}

thread_local! {
    static PLAN_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times this thread read and parsed a plan.md since the last call, which resets the count. Tests use it to
/// hold a gate to one parse per call.
#[doc(hidden)]
pub fn take_plan_reads() -> usize {
    PLAN_READS.with(|n| n.replace(0))
}

/// plan.md parsed once: its "Files that change" paths and its numbered "Order of work" steps, both in document order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub files: Vec<String>,
    pub steps: Vec<(u64, String)>,
}

impl Plan {
    pub fn parse(text: &str) -> Self {
        Self {
            files: a::paths(&a::section(text, "Files that change").unwrap_or_default()),
            steps: a::numbered(&a::section(text, "Order of work").unwrap_or_default()),
        }
    }

    /// The feature's plan.md; empty when there is none.
    pub fn load(feature: &Path) -> Res<Self> {
        let path = feature.join("plan.md");
        if !path.exists() {
            return Ok(Self::default());
        }
        Self::read(feature)
    }

    /// The feature's plan.md; a missing file is an error.
    pub fn read(feature: &Path) -> Res<Self> {
        PLAN_READS.with(|n| n.set(n.get() + 1));
        Ok(Self::parse(&project::read_text(&feature.join("plan.md"))?))
    }

    /// Step `n`'s text.
    pub fn step(&self, n: &str) -> Option<&str> {
        self.steps.iter().find(|(k, _)| k.to_string() == n).map(|(_, t)| t.as_str())
    }

    /// What an approval pins: `{"files": [...], "steps": {"<n>": "<text>"}}`.
    pub fn state(&self) -> Value {
        let steps: Map<String, Value> = self.steps.iter().map(|(n, t)| (n.to_string(), t.as_str().into())).collect();
        json!({"files": self.files, "steps": steps})
    }

    /// Step numbers with no completed red->green cycle in `log`, in plan order. A log step belongs to the plan step whose
    /// number it starts with.
    pub fn missing(&self, log: &[Value]) -> Vec<String> {
        let done: BTreeSet<String> = completed(log).iter().filter_map(|s| step_number(s)).collect();
        self.steps.iter().map(|(n, _)| n.to_string()).filter(|n| !done.contains(n)).collect()
    }
}

/// plan.md's numbered Order of work steps, in document order.
pub fn plan_steps(feature: &Path) -> Res<Vec<(u64, String)>> {
    Ok(Plan::load(feature)?.steps)
}

/// Whether the log's last red or green for `key` is a red: the step's test is written and waits for its green.
fn open_red(log: &[Value], key: &str) -> bool {
    log.iter().rev().filter(|e| matches!(field(e, "phase"), "red" | "green") && step_key(field(e, "step")) == key).map(|e| field(e, "phase")).next()
        == Some("red")
}

/// The step name with its label filled from plan.md: `4` and `step 4` become `4: <text>`. A number plan.md does not
/// have is refused; a name without a number passes unchanged.
fn resolve_step(feature: &Path, step: &str) -> Res<String> {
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
    let mut out = verdict(json!({"ok": true, "slug": stages::name(feature)}));
    out.extend(position(ctx, feature, &log)?);
    Ok(out)
}

pub fn cycles(log: &[Value]) -> usize {
    completed(log).len()
}

/// What an approval pins: plan.md's files and its numbered steps.
pub fn plan_state(feature: &Path) -> Res<Value> {
    Ok(Plan::read(feature)?.state())
}

/// sha256 of an artifact with its `Status:` value masked: the binary's status changes never count as an edit.
pub fn artifact_hash(text: &str) -> String {
    crate::docs::sha256(a::set_meta(text, "Status", "-").as_bytes())
}

fn hashes(feature: &Path) -> Res<Map<String, Value>> {
    let mut out = Map::new();
    for name in PINNED {
        let path = feature.join(name);
        if path.exists() {
            out.insert((*name).into(), artifact_hash(&project::read_text(&path)?).into());
        }
    }
    Ok(out)
}

fn is_commit(ctx: &Ctx, sha: &str) -> bool {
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

fn approved(feature: &Path) -> Res<Option<Value>> {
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

fn strings(v: &Value) -> BTreeSet<String> {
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

/// `[commands] test_one` rendered for `selector` (shell-quoted), or None when either is missing.
pub fn scoped(ctx: &Ctx, selector: Option<&str>) -> Res<Option<String>> {
    let conf = project::config(ctx)?;
    let template = project::s(&conf, &["commands", "test_one"]);
    Ok(selector.filter(|s| !s.is_empty() && template.contains("{selector}")).map(|s| template.replace("{selector}", &project::shell_quote(s))))
}

/// Each configured `[commands] <name>` run in turn, as `{name, cmd, exit, tail}` rows; empty commands are skipped.
pub fn run_checks(ctx: &Ctx, conf: &Value, names: &[&str]) -> Vec<Value> {
    let mut rows = vec![];
    for name in names {
        let cmd = project::s(conf, &["commands", name]);
        if !cmd.is_empty() {
            let mut row = verdict(json!({"name": name}));
            row.extend(if *name == "test" { run_test(ctx, cmd) } else { run_cmd(ctx, cmd) });
            rows.push(Value::Object(row));
        }
    }
    rows
}

/// Record a red or green run. With `selector` and `[commands] test_one`, red runs that one test, and green runs it
/// first and the full suite only once it passes. A passing green also runs plan sync and commits the step.
pub fn tdd(ctx: &Ctx, feature: &Path, phase: &str, step: &str, selector: Option<&str>) -> Res {
    let conf = project::config(ctx)?;
    let full = project::s(&conf, &["commands", "test"]).to_owned();
    let one = scoped(ctx, selector)?;
    let log_path = feature.join("tdd.jsonl");
    let mut log = project::read_jsonl(&log_path)?;
    let given = step;
    let step = resolve_step(feature, given)?;
    let step = step.as_str();
    let key = step_key(step);
    if phase == "green" && !log.iter().any(|e| field(e, "phase") == "red" && step_key(field(e, "step")) == key) {
        return fail(format!("no red run recorded for step '{given}'; run `build red {given}` first"));
    }
    let cmd = one.clone().unwrap_or_else(|| full.clone());
    let mut result = run_test(ctx, &cmd);
    let exit = |r: &Verdict| r["exit"].as_i64().unwrap_or(-1);
    if phase == "red" && exit(&result) == 0 {
        return Err(project::blocked(format!("tests passed; a red step must fail first ({cmd})"), Value::Object(result)));
    }
    if phase == "red" {
        if let Some(why) = wrong_red(exit(&result), result["tail"].as_str().unwrap_or("")) {
            return Err(project::blocked(
                format!("wrong-reason red: {why}; a red must fail on the step's new assertion, not because no test ran or the runner is broken ({cmd})"),
                Value::Object(result),
            ));
        }
    }
    if phase == "green" {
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
    let entry = json!({"phase": phase, "step": step, "exit": result["exit"], "ts": project::today()});
    project::append_jsonl(&log_path, &entry)?;
    log.push(entry);
    let mut out = verdict(json!({"ok": true, "phase": phase, "step": step, "cycles": cycles(&log)}));
    if selector.is_some() {
        out.insert("scoped".into(), one.is_some().into());
    }
    out.insert("next".into(), position(ctx, feature, &log)?["next"].clone());
    if phase == "red" {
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
fn handover(ctx: &Ctx, feature: &Path, action: &str, out: &mut Verdict) {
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
    for (phase, label) in [("red", "Last red"), ("green", "Last green")] {
        if let Some(e) = log.iter().rev().find(|e| field(e, "phase") == phase) {
            lines.push(format!("{label}: {} ({})", field(e, "step"), field(e, "ts")));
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
    let message = format!("build({}): {step}", stages::name(feature));
    checkpoint::commit_files(ctx, &files, &message, checkpoint::Commit { hooks: true, env: &[], stdout_fallback: true })?;
    Ok(verdict(json!({"ok": true, "committed": true, "message": message, "files": files.len()})))
}

pub fn simplify_required(ctx: &Ctx) -> Res<bool> {
    project::layer_on(ctx, "SDLC_SIMPLIFY", &["build", "require_simplify"])
}

/// A simplify pass is recorded and no step went green after it.
pub fn simplified(log: &[Value]) -> bool {
    log.iter().rev().map(|e| field(e, "phase")).find(|p| *p == "green" || *p == "simplify") == Some("simplify")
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
    project::append_jsonl(&feature.join("tdd.jsonl"), &json!({"phase": "simplify", "step": "simplify", "exit": 0, "ts": project::today()}))?;
    Ok(verdict(json!({"ok": true, "phase": "simplify", "commit": commit, "next": "/sdlc:test"})))
}

pub fn planned_files(feature: &Path) -> Res<Vec<String>> {
    Ok(Plan::load(feature)?.files)
}

/// Files the plan never lists: the SDLC home (wherever SDLC_HOME puts it) and the fixed SDLC_OWNED names.
pub fn is_sdlc_owned(ctx: &Ctx, rel: &str) -> bool {
    project::home_rel(ctx).is_some_and(|home| rel.starts_with(&format!("{home}/"))) || SDLC_OWNED.iter().any(|p| rel.starts_with(p))
}

/// `rel` is one of the planned files (`a::same_path`).
pub fn is_planned(planned: &[String], rel: &str) -> bool {
    planned.iter().any(|p| a::same_path(p, rel))
}

pub fn sync(ctx: &Ctx, feature: &Path) -> Res {
    let planned = planned_files(feature)?;
    let unplanned: Vec<String> = project::changed_files(ctx, &[]).into_iter().filter(|f| !is_planned(&planned, f) && !is_sdlc_owned(ctx, f)).collect();
    if !unplanned.is_empty() {
        return fail_with("changed files not listed in plan.md; add them in the same commit", json!({"unplanned": unplanned, "planned": planned}));
    }
    Ok(verdict(json!({"ok": true, "unplanned": []})))
}

/// plan.md of the feature, for a structured edit: the feature dir, the text, and the `next` after the edit (an accepted plan
/// needs the user's approval again).
fn plan_for_edit(ctx: &Ctx, slug: Option<&str>) -> Res<(std::path::PathBuf, String, &'static str)> {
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
fn filled(body: &str) -> Option<&str> {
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
