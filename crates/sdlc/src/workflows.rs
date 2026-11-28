//! Stage workflows: the catalog of plugin Workflow scripts and the env that turns the Workflow tool on.

use crate::build::shell_quote;
use crate::project::{self, Ctx, Res, fail, fail_with, verdict};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

pub const CATALOG: &[(&str, &str)] = &[
    ("plan", "intent-scout"),
    ("design", "design-panel"),
    ("build", "plan-critic"),
    ("test", "review"),
    ("deploy", "release-readiness"),
    ("maintain", "diagnose"),
];

pub fn enabled(ctx: &Ctx) -> Res<bool> {
    Ok(!ctx.env.off("SDLC_WORKFLOWS") && project::truthy(project::get(&project::config(ctx)?, &["workflows", "enabled"])))
}

/// Whether `stage` runs its workflow: `[workflows.run]` says so per stage, for every feature alike.
pub fn gate(ctx: &Ctx, stage: Option<&str>) -> Res {
    let Some((stage, name)) = CATALOG.iter().find(|(s, _)| Some(*s) == stage) else {
        let shown = stage.map_or("None".to_owned(), |s| format!("'{s}'"));
        return fail(format!("unknown stage {shown}; expected one of {}", CATALOG.iter().map(|(s, _)| *s).collect::<Vec<_>>().join(", ")));
    };
    let on = enabled(ctx)?;
    let wanted = project::truthy(project::get(&project::config(ctx)?, &["workflows", "run", stage]));
    let why = if !on {
        "workflows are off".to_owned()
    } else if wanted {
        format!("[workflows.run] {stage} is on")
    } else {
        format!("[workflows.run] {stage} is off: do the step inline")
    };
    Ok(verdict(json!({"ok": true, "stage": stage, "workflow": format!("sdlc:{name}"), "run": on && wanted, "reason": why})))
}

pub const SETTINGS: &str = ".claude/settings.local.json";
/// A checked-in .sdlc.toml must not reach PATH, NODE_OPTIONS or the shell.
static KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^CLAUDE_CODE_WORKFLOW[A-Z0-9_]*$").expect("valid"));
static META: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?ms)^export const meta = (\{.*?^\})").expect("valid"));

/// The script's `export const meta` literal (written as JSON so the runtime can read it); phases as titles.
pub fn meta(text: &str) -> Res<Value> {
    let Some(found) = META.captures(text) else { return fail("workflow script has no `export const meta = {...}` block") };
    let mut data: Value = serde_json::from_str(&found[1]).or_else(|e| fail(format!("workflow meta is not JSON: {e}")))?;
    let titles: Vec<Value> = data["phases"].as_array().into_iter().flatten().map(|p| p["title"].clone()).collect();
    data["phases"] = Value::Array(titles);
    Ok(data)
}

pub fn catalog(ctx: &Ctx) -> Res {
    let flows: Map<String, Value> = CATALOG.iter().map(|(s, n)| ((*s).to_owned(), format!("sdlc:{n}").into())).collect();
    Ok(verdict(json!({"ok": true, "enabled": enabled(ctx)?, "workflows": flows})))
}

/// Python's `str(value)` for a TOML value.
fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        other => crate::pyjson::number(other),
    }
}

/// Merge `[workflows.env]` into the local settings; report which keys were written and which the user kept.
pub fn env(ctx: &Ctx) -> Res {
    let conf = project::get(&project::config(ctx)?, &["workflows"]).cloned().unwrap_or_default();
    if !(enabled(ctx)? && project::truthy(conf.get("auto_env")) && ctx.root.join(project::CONFIG_NAME).exists()) {
        return Ok(verdict(json!({"ok": true, "written": [], "kept": [], "reason": "workflow env is off (or this is not an sdlc project)"})));
    }
    let wanted: Vec<(String, String)> = conf["env"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), text_of(v))).collect();
    let bad: Vec<&str> = wanted.iter().map(|(k, _)| k.as_str()).filter(|k| !KEY.is_match(k)).collect();
    if !bad.is_empty() {
        return fail(format!("[workflows.env] may only set CLAUDE_CODE_WORKFLOW* variables; refused: {}", bad.join(", ")));
    }
    let path = ctx.root.join(SETTINGS);
    let data = project::read_json(&path, json!({}))?;
    let current = match data.as_object().map(|d| d.get("env").cloned().unwrap_or_else(|| json!({}))) {
        Some(Value::Object(env)) => env,
        _ => {
            let names: Vec<&str> = wanted.iter().map(|(k, _)| k.as_str()).collect();
            return fail_with(
                format!("{SETTINGS} is not a JSON object with an `env` object; fix it or set {} yourself", names.join(", ")),
                json!({"path": path}),
            );
        }
    };
    let mut merged: Map<String, Value> = wanted.iter().map(|(k, v)| (k.clone(), Value::from(v.clone()))).collect();
    merged.extend(current.clone());
    let written: Vec<&str> = wanted.iter().filter(|(k, _)| !current.contains_key(k)).map(|(k, _)| k.as_str()).collect();
    let kept: Vec<&str> = wanted.iter().filter(|(k, v)| current.get(k).is_some_and(|c| text_of(c) != *v)).map(|(k, _)| k.as_str()).collect();
    if !written.is_empty() {
        let mut out = data.as_object().cloned().unwrap_or_default();
        out.insert("env".into(), Value::Object(merged.clone()));
        project::write_json(&path, &Value::Object(out))?;
    }
    export(ctx, &wanted.iter().map(|(k, _)| (k.clone(), text_of(&merged[k]))).collect::<Vec<_>>())?;
    let mut result = verdict(json!({"ok": true, "settings": SETTINGS, "written": written, "kept": kept}));
    if !written.is_empty() {
        result.insert("next".into(), "restart Claude Code so the new env reaches the Workflow tool".into());
    }
    Ok(result)
}

/// Append `export K=V` lines to the SessionStart env file, once each, so this session's Bash sees them.
pub fn export(ctx: &Ctx, values: &[(String, String)]) -> Res<()> {
    let Some(target) = ctx.env.nonempty("CLAUDE_ENV_FILE") else { return Ok(()) };
    let path = std::path::Path::new(target);
    let have = std::fs::read_to_string(path).unwrap_or_default();
    let missing: Vec<String> = values.iter().map(|(k, v)| format!("export {k}={}", shell_quote(v))).filter(|l| !have.lines().any(|h| h == l)).collect();
    if !missing.is_empty() {
        project::write_text(path, &(have + &missing.iter().map(|l| format!("{l}\n")).collect::<String>()))?;
    }
    Ok(())
}
