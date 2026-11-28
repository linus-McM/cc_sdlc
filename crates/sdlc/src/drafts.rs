//! Mechanical stage-document sources: the build, deploy and maintain documents are a direct mapping of a list or a
//! TOML table, so the runtime writes their Archify JSON and no model authors them. `docs::draft` calls `source`; the
//! plan, design and test documents are a reading of prose and stay with the recipe.

use crate::artifacts as a;
use crate::project::{self, Ctx, Res, fail};
use crate::{maintain, pyjson, stages};
use serde_json::{Value, json};
use std::path::Path;

pub const STAGES: &[&str] = &["build", "deploy", "maintain"];
/// First provenance item of a mechanical draft; `docs draft` redrafts a source that still carries it.
pub const MARK: &str = "Drafted by sdlc from";
/// Node columns the fixed workflow layout holds without overlap.
fn columns(n: usize) -> &'static [u64] {
    match n {
        1 => &[5],
        2 => &[0, 5],
        3 => &[0, 2, 5],
        _ => &[0, 2, 3, 5],
    }
}
const MAX_NODES: usize = 4;

fn tier_state(tier: &str) -> Option<(&'static str, &'static str)> {
    match tier {
        "free" => Some(("active", "record")),
        "ask" => Some(("decision", "AskUserQuestion")),
        "gate" => Some(("waiting", "rehearsed + asked")),
        _ => None,
    }
}

/// One line, cut on a word boundary at `limit` characters.
pub fn clip(text: &str, limit: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= limit {
        return text;
    }
    let head: String = text.chars().take(limit).collect();
    let cut = head.rsplit_once(' ').map_or(head.as_str(), |(h, _)| h).trim_end_matches([' ', ',', ';', ':', '-']);
    if cut.is_empty() { head.clone() } else { cut.to_owned() }
}

fn provenance(ctx: &Ctx, stage: &str, digest: &str, paths: &[&Path]) -> Value {
    let names: Vec<String> = paths.iter().map(|p| project::rel(ctx, p)).collect();
    json!({
        "dot": "slate",
        "title": "Provenance",
        "items": [format!("{MARK} {stage} sources @ {}; a mechanical draft, the acceptor decides", &digest[..digest.len().min(12)]), format!("Source: {}", names.join(", "))],
    })
}

fn listed(items: &[String], limit: usize, more: &str) -> Vec<String> {
    let mut shown: Vec<String> = items.iter().take(limit).map(|i| clip(i, 64)).collect();
    if items.len() > limit {
        shown.push(format!("{} more {more}", items.len() - limit));
    }
    shown
}

/// The list items of plan.md's Order of work, markers stripped.
fn steps(plan: &str) -> Vec<String> {
    let body = a::section(plan, "Order of work").unwrap_or_default();
    body.lines().map(str::trim).filter(|l| a::strip_bullet(l) != *l).map(|l| a::strip_bullet(l).trim().to_owned()).collect()
}

/// Workflow: the Order of work as one rail (grouped to four nodes at most), and the red, green, sync + commit loop every step runs.
fn build(ctx: &Ctx, owner: &Path, digest: &str) -> Res<Value> {
    let plan_path = owner.join("plan.md");
    let plan = std::fs::read_to_string(&plan_path).unwrap_or_default();
    let todo = steps(&plan);
    if todo.is_empty() {
        return fail("plan.md 'Order of work' has no list items to draft the build document from; write the steps as a list");
    }
    let size = todo.len().div_ceil(MAX_NODES);
    let groups: Vec<&[String]> = todo.chunks(size).collect();
    let cols = columns(groups.len());
    let mut nodes = vec![];
    for (i, group) in groups.iter().enumerate() {
        let first = i * size + 1;
        let label = if group.len() == 1 { format!("Step {first}") } else { format!("Steps {first}-{}", first + group.len() - 1) };
        nodes.push(json!({"id": format!("s{}", i + 1), "lane": "work", "col": cols[i], "type": "backend", "label": label, "sublabel": clip(&group[0], 20)}));
    }
    let ids: Vec<String> = nodes.iter().map(|n| n["id"].as_str().unwrap_or("").to_owned()).collect();
    let lp = [
        json!({"id": "red", "lane": "loop", "col": 0, "type": "security", "label": "build red", "sublabel": "test fails first"}),
        json!({"id": "green", "lane": "loop", "col": 2, "type": "backend", "label": "build green", "sublabel": "smallest change"}),
        json!({"id": "commit", "lane": "loop", "col": 5, "type": "database", "label": "sync + commit", "sublabel": "plan.md in step"}),
    ];
    let mut edges: Vec<Value> = ids.windows(2).map(|w| json!({"from": w[0], "to": w[1]})).collect();
    edges.push(json!({"from": ids[ids.len() - 1], "to": "commit", "label": "all green", "route": "drop", "fromSide": "bottom", "toSide": "top", "variant": "emphasis"}));
    edges.push(json!({"from": "red", "to": "green", "label": "fix", "variant": "security"}));
    let title = a::title(&plan);
    let mut main_path = ids.clone();
    main_path.push("commit".into());
    nodes.extend(lp);
    Ok(json!({
        "schema_version": 1,
        "diagram_type": "workflow",
        "meta": {
            "title": clip(&format!("{title}: build order"), 60),
            "views": [
                {"id": "order", "label": "Order of work", "focus": ids, "note": clip(&format!("{} steps from plan.md, in order; each names the failing test written first.", todo.len()), 140)},
                {"id": "loop", "label": "Red to green", "focus": ["red", "green", "commit"], "note": "Every step: failing test, build red, smallest change, build green, plan sync, commit."},
            ],
        },
        "lanes": [{"id": "work", "label": "Order of work"}, {"id": "loop", "label": "Per step", "variant": "exception"}],
        "mainPath": main_path,
        "nodes": nodes,
        "edges": edges,
        "cards": [provenance(ctx, "build", digest, &[&plan_path]), {"dot": "emerald", "title": "Order of work", "items": listed(&todo, 6, "steps in plan.md")}],
    }))
}

/// Lifecycle: one state per environment tier from `[deploy.environments]`, the approval gate, and the rehearsed rollback.
fn deploy(ctx: &Ctx, owner: &Path, digest: &str) -> Res<Value> {
    let conf = project::get(&project::config(ctx)?, &["deploy"]).cloned().unwrap_or_default();
    let envs: Vec<(String, Value)> = conf["environments"].as_object().map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
    if !(1..=3).contains(&envs.len()) {
        return fail(format!("the deploy draft lays out one to three environments, not {}; author the document by the recipe", envs.len()));
    }
    let unknown: Vec<String> = envs
        .iter()
        .filter(|(_, t)| t.as_str().and_then(tier_state).is_none())
        .map(|(e, t)| format!("{e} = {}", t.as_str().map_or_else(|| t.to_string(), pyjson::repr)))
        .collect();
    if !unknown.is_empty() {
        return fail(format!("unknown tier in [deploy.environments]: {}", unknown.join(", ")));
    }
    let tier = |t: &Value| t.as_str().unwrap_or("").to_owned();
    let mut rail =
        vec![json!({"id": "pr", "type": "start", "label": "PR open", "sublabel": "review + CI", "lane": "main", "col": 0, "step": "01", "tag": "babysit"})];
    for (i, (env, t)) in envs.iter().enumerate() {
        let i = i + 1;
        let (kind, tag) = tier_state(&tier(t)).expect("validated above");
        rail.push(json!({"id": format!("env{i}"), "type": kind, "label": clip(env, 14), "sublabel": format!("tier {}", tier(t)), "lane": "main", "col": i, "step": format!("{:02}", i + 1), "tag": tag}));
    }
    rail.push(json!({"id": "live", "type": "success", "label": "Live", "sublabel": "maintain watches", "lane": "main", "col": 4, "step": format!("{:02}", envs.len() + 2), "tag": "/sdlc:maintain"}));
    let gates: Vec<usize> = envs.iter().enumerate().filter(|(_, (_, t))| tier(t) == "gate").map(|(i, _)| i + 1).collect();
    if gates.first() == Some(&1) {
        return fail(format!("the deploy draft has no layout for a gate on the first environment ({}); author the document by the recipe", envs[0].0));
    }
    let before = gates.first().map_or_else(|| format!("env{}", envs.len()), |g| format!("env{}", g - 1));
    let mut side = vec![
        json!({"id": "rehearsal", "type": "active", "label": "Rehearsal", "sublabel": "throwaway worktree", "lane": "recovery", "col": 0, "tag": "deploy rehearse"}),
        json!({"id": "rollback", "type": "active", "label": "Rolling back", "sublabel": "same command, live", "lane": "recovery", "col": 2, "tag": "3-sigma breach"}),
        json!({"id": "restored", "type": "success", "label": "Restored", "sublabel": "previous release", "lane": "terminal", "col": 2, "tag": "terminal"}),
    ];
    let mut moves = vec![
        json!({"from": before, "to": "rehearsal", "variant": "emphasis"}),
        json!({"from": "live", "to": "rollback", "variant": "dashed"}),
        json!({"from": "rollback", "to": "restored", "variant": "emphasis"}),
    ];
    if let Some(first) = gates.first() {
        side.push(json!({"id": "approval", "type": "waiting", "label": "Approval", "sublabel": "the user confirms", "lane": "waiting", "col": 1, "tag": "hook + gate"}));
        side.push(json!({"id": "failed", "type": "failure", "label": "Blocked", "sublabel": "reasons quoted", "lane": "terminal", "col": 1, "tag": "never worked around"}));
        moves.push(json!({"from": format!("env{first}"), "to": "approval", "variant": "security"}));
        moves.push(json!({"from": "approval", "to": "failed", "variant": "security"}));
    }
    let body = owner.join("pr-body.md");
    let text = std::fs::read_to_string(&body).unwrap_or_default();
    let title = if text.trim().is_empty() { stages::name(owner) } else { text.lines().next().unwrap_or("").trim_start_matches(['#', ' ']).trim().to_owned() };
    let rollback = project::s(&conf, &["rollback"]);
    let mut release = vec![clip(&title, 64), if rollback.is_empty() { "rollback: not configured".into() } else { format!("rollback: {}", clip(rollback, 50)) }];
    release.extend(envs.iter().filter(|(_, t)| tier(t) == "gate").map(|(e, _)| format!("{e} asks first, after a rehearsed rollback")));
    let focus: Vec<Value> = rail.iter().map(|s| s["id"].clone()).collect();
    let note = envs.iter().map(|(e, t)| format!("{e} is {}", tier(t))).collect::<Vec<_>>().join("; ") + "; every deploy is recorded in deploy.json.";
    rail.extend(side);
    Ok(json!({
        "schema_version": 1,
        "diagram_type": "lifecycle",
        "meta": {
            "title": clip(&format!("{title}: deploy lifecycle"), 60),
            "viewBox": [980, 680],
            "views": [
                {"id": "tiers", "label": "Environment tiers", "focus": focus, "note": clip(&note, 140)},
                {
                    "id": "rollback",
                    "label": "Rehearsed rollback",
                    "focus": [before, "rehearsal", "live", "rollback", "restored"],
                    "note": "The rollback is proven in a throwaway worktree before production; maintain calls the same command on a 3-sigma breach.",
                },
            ],
        },
        "lanes": [{"id": "main", "label": "Release rail"}, {"id": "waiting", "label": "Gates + waits"}, {"id": "recovery", "label": "Rollback"}, {"id": "terminal", "label": "Terminal exits"}],
        "states": rail,
        "transitions": moves,
        "cards": [provenance(ctx, "deploy", digest, &[&body]), {"dot": "emerald", "title": "This release", "items": release}],
    }))
}

/// Lifecycle: the fixed reading-to-action rail, with the metrics `sdlc/bands.toml` watches on a card.
fn maintain_doc(ctx: &Ctx, owner: &Path, digest: &str) -> Res<Value> {
    let metrics = maintain::bands(ctx)?;
    let watched: Vec<String> = metrics
        .iter()
        .map(|(name, band)| {
            format!(
                "{name} (bad = {}, window {})",
                band.get("bad").and_then(Value::as_str).unwrap_or("both"),
                band.get("window").map_or("30".into(), pyjson::number)
            )
        })
        .collect();
    let mut items = listed(&watched, 6, "metrics in bands.toml");
    if items.is_empty() {
        items.push("no metrics in sdlc/bands.toml yet".into());
    }
    let down = |extra: Value| {
        let mut v = extra;
        for (k, x) in [("route", "straight"), ("fromSide", "bottom"), ("toSide", "top")] {
            v[k] = x.into();
        }
        v
    };
    Ok(json!({
        "schema_version": 1,
        "diagram_type": "lifecycle",
        "meta": {
            "title": "Maintain: control bands",
            "viewBox": [980, 680],
            "views": [
                {"id": "rail", "label": "Reading to action", "focus": ["ingest", "baseline", "watch", "diagnose", "propose"], "note": "Every reading in metrics.jsonl is scored against a rolling baseline; the tier decides the action, never a model."},
                {"id": "tiers", "label": "Tiers", "focus": ["watch", "log", "diagnose", "sitrep", "propose"], "note": "1-sigma logs, 2-sigma diagnoses read-only with a three-line SITREP, 3-sigma proposes."},
                {"id": "loop", "label": "Closing the loop", "focus": ["propose", "intent", "rollback"], "note": "propose writes the next intent.md and returns to /sdlc:plan; the rehearsed rollback runs only inside a breach window."},
            ],
        },
        "lanes": [{"id": "main", "label": "Watch rail"}, {"id": "waiting", "label": "Tier actions"}, {"id": "terminal", "label": "Outcomes"}],
        "states": [
            {"id": "ingest", "type": "start", "label": "Reading", "sublabel": "metrics.jsonl", "lane": "main", "col": 0, "step": "01", "tag": "ingest / refresh"},
            {"id": "baseline", "type": "active", "label": "Baseline", "sublabel": "rolling window", "lane": "main", "col": 1, "step": "02", "tag": "bands.toml"},
            {"id": "watch", "type": "decision", "label": "Watch", "sublabel": "Western Electric", "lane": "main", "col": 2, "step": "03", "tag": "deterministic"},
            {"id": "diagnose", "type": "waiting", "label": "Diagnose", "sublabel": "2-sigma, read-only", "lane": "main", "col": 3, "step": "04", "tag": "lessons.md first"},
            {"id": "propose", "type": "active", "label": "Propose", "sublabel": "3-sigma", "lane": "main", "col": 4, "step": "05", "tag": "next intent.md"},
            {"id": "log", "type": "neutral", "label": "Log", "sublabel": "1-sigma, do nothing", "lane": "waiting", "col": 0, "tag": "note"},
            {"id": "intent", "type": "external", "label": "Next intent.md", "sublabel": "evidence attached", "lane": "waiting", "col": 2, "tag": "/sdlc:plan"},
            {"id": "sitrep", "type": "neutral", "label": "SITREP", "sublabel": "three lines, no change", "lane": "terminal", "col": 1, "tag": "read, then decide"},
            {"id": "rollback", "type": "success", "label": "Rolled back", "sublabel": "rehearsed command", "lane": "terminal", "col": 2, "tag": "breach window only"},
        ],
        "transitions": [
            down(json!({"from": "watch", "to": "log", "variant": "dashed"})),
            down(json!({"from": "diagnose", "to": "sitrep", "variant": "default"})),
            down(json!({"from": "propose", "to": "intent", "variant": "emphasis"})),
            down(json!({"from": "intent", "to": "rollback", "variant": "security"})),
        ],
        "cards": [provenance(ctx, "maintain", digest, &[&owner.join("bands.toml")]), {"dot": "cyan", "title": "Bands watched here", "items": items}],
    }))
}

/// The Archify JSON source for a drafted stage, carrying the configured quality profile.
pub fn source(ctx: &Ctx, owner: &Path, stage: &str, digest: &str, quality: &str) -> Res<Value> {
    let mut data = match stage {
        "build" => build(ctx, owner, digest)?,
        "deploy" => deploy(ctx, owner, digest)?,
        _ => maintain_doc(ctx, owner, digest)?,
    };
    data["meta"]["quality_profile"] = quality.into();
    Ok(data)
}
