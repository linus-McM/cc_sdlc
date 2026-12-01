//! Continuous evals: run each evals/*.json prompt non-interactively, then its deterministic checks.

use crate::project::{self, Ctx, Opts, Res, Verdict, fail, fail_with, verdict};
use crate::{build, pyjson};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Seconds one `claude -p` eval may run unless `[evals] timeout` says otherwise.
pub const AGENT_TIMEOUT: u64 = 900;

pub fn run_eval(ctx: &Ctx, path: &Path) -> Res<Value> {
    let spec = project::read_json(path, json!({}))?;
    let bin = ctx.env.nonempty("SDLC_CLAUDE_BIN").unwrap_or("claude").to_owned();
    let prompt = spec["prompt"].as_str().unwrap_or("").to_owned();
    let mut argv = vec![bin, "-p".into(), prompt, "--output-format".into(), "json".into()];
    let tools: Vec<&str> = spec["allowed_tools"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if !tools.is_empty() {
        argv.extend(["--allowedTools".into(), tools.join(",")]);
    }
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let timeout = project::timeout_of(project::get(&*project::config(ctx)?, &["evals", "timeout"]), AGENT_TIMEOUT);
    let agent = project::run_cmd(ctx, &refs, Opts { timeout, ..Opts::default() });
    let checks: Vec<Verdict> = spec["checks"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|c| build::run_cmd(ctx, c)).collect();
    let passed = agent.code == 0 && checks.iter().all(|c| c["exit"] == 0);
    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(json!({"name": name, "passed": passed, "agent_exit": agent.code, "checks": checks}))
}

/// Copies of the agent-evals workflow made before the Rust port still call the Python launcher.
fn legacy(ctx: &Ctx) -> Option<Value> {
    let dir = ctx.root.join(".github/workflows");
    let mut found: Vec<String> = std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "yml" || x == "yaml"))
        .filter(|p| std::fs::read_to_string(p).is_ok_and(|t| t.contains("scripts/sdlc.py")))
        .map(|p| project::rel(ctx, &p))
        .collect();
    found.sort();
    (!found.is_empty()).then(|| json!({"workflows": found, "next": "replace the Python call with the plugin launcher from templates/agent-evals.yml"}))
}

pub fn run(ctx: &Ctx) -> Res {
    let mut suite: Vec<PathBuf> = std::fs::read_dir(ctx.root.join("evals"))
        .map(|d| d.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect())
        .unwrap_or_default();
    suite.sort();
    if suite.is_empty() {
        return fail("no evals/*.json found; write one per real task with its prompt and checks");
    }
    let results: Vec<Value> = suite.iter().map(|e| run_eval(ctx, e)).collect::<Res<_>>()?;
    let rate = results.iter().filter(|r| r["passed"] == true).count() as f64 / results.len() as f64;
    let threshold = project::get(&*project::config(ctx)?, &["evals", "threshold"]).cloned().unwrap_or(json!(1.0));
    let mut report = verdict(json!({"pass_rate": rate, "threshold": threshold, "results": results, "ts": project::today()}));
    project::write_json(&project::home(ctx).join("evals-report.json"), &Value::Object(report.clone()))?;
    if let Some(old) = legacy(ctx) {
        report.insert("legacy".into(), old);
    }
    if rate < threshold.as_f64().unwrap_or(1.0) {
        return fail_with(format!("pass rate {rate:.2} below threshold {}", pyjson::number(&threshold)), Value::Object(report));
    }
    let mut out = verdict(json!({"ok": true}));
    out.extend(report);
    Ok(out)
}
