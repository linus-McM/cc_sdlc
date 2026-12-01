//! Build-stage mechanics: the approved plan, the red/green TDD log, plan sync in both directions, fix lock.

mod approval;
mod edit;
mod tdd;

pub use approval::{
    approve, approved_before_pinning, artifact_hash, deviations, deviations_in, missing_steps, require_untampered, tampered, untouched, untouched_in,
};
pub use edit::{amend, files, fix};
pub use tdd::{commit_step, position, progress, resume, simplified, simplify, simplify_required, tdd, wrong_red};

use crate::artifacts as a;
use crate::project::{self, Ctx, Opts, Res, Verdict, fail_with, verdict};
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
pub(super) static STEP: LazyLock<Regex> = LazyLock::new(|| project::regex(r"(?i)^(?:step[\s-]*)?(\d+)\b"));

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

/// A TDD log entry's phase: a step's failing test, the change that makes it pass, or the `/simplify` pass at the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Red,
    Green,
    Simplify,
}

impl Phase {
    pub fn name(self) -> &'static str {
        match self {
            Phase::Red => "red",
            Phase::Green => "green",
            Phase::Simplify => "simplify",
        }
    }

    pub fn parse(name: &str) -> Option<Phase> {
        [Phase::Red, Phase::Green, Phase::Simplify].into_iter().find(|p| p.name() == name)
    }

    /// The phase a tdd.jsonl entry records; None for an entry without a known one.
    pub fn of(entry: &Value) -> Option<Phase> {
        Phase::parse(project::s(entry, &["phase"]))
    }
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
        let step = project::s(entry, &["step"]);
        match Phase::of(entry) {
            Some(Phase::Red) => {
                open.insert(step_key(step));
            }
            Some(Phase::Green) if open.remove(&step_key(step)) => done.push(step.to_owned()),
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

pub fn cycles(log: &[Value]) -> usize {
    completed(log).len()
}

/// What an approval pins: plan.md's files and its numbered steps.
pub fn plan_state(feature: &Path) -> Res<Value> {
    Ok(Plan::read(feature)?.state())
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
