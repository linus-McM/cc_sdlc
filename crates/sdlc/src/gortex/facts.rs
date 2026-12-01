//! Facts: what Gortex knows about a stage's files, fetched for its agents, and the impact closure packs add.

use super::*;

// --- facts: what Gortex knows about a stage's files, fetched for its agents ---

/// Characters of one call's JSON kept in a facts file; a longer answer is cut and marked `truncated`.
pub(super) const FACT_CHARS: usize = 20_000;
/// Seed files asked about per stage; the rest are named under `impact_skipped`.
pub(super) const IMPACT_FILES: usize = 10;

/// The binary and Gortex's repo prefix for this project (`name` in `gortex repos --json`); None until Gortex is ready.
pub(super) fn served(ctx: &Ctx) -> Option<(PathBuf, String)> {
    if !enabled(ctx).unwrap_or(false) {
        return None;
    }
    let bin = binary(ctx)?;
    daemon_problem(ctx, &bin).is_none().then_some(())?;
    let name = repo_entry(ctx, &bin)?["name"].as_str()?.to_owned();
    Some((bin, name))
}

/// Longest wait for a whole-graph analysis Gortex reports as still running before the one retry.
pub(super) const PENDING_WAIT_SECS: u64 = 15;

/// One Gortex call as JSON (`--format json` appended), whole, or `{"error": ...}`; never a failure. An answer saying the
/// analysis is still running is asked once more after the delay it names (at most PENDING_WAIT_SECS).
pub(super) fn ask_raw(ctx: &Ctx, bin: &Path, args: &[&str]) -> Value {
    let argv: Vec<&str> = [args, &["--format", "json"]].concat();
    let once = || {
        let out = call(ctx, bin, &argv, Opts { timeout: Some(std::time::Duration::from_secs(120)), ..Opts::default() });
        match serde_json::from_str::<Value>(&out.stdout) {
            Ok(v) if out.code == 0 => v,
            _ => {
                let why = out.said();
                json!({"error": project::tail(why, 300)})
            }
        }
    };
    let first = once();
    if first["status"] != "analysis_pending" {
        return first;
    }
    let wait = first["retry_after_seconds"].as_u64().unwrap_or(PENDING_WAIT_SECS).min(PENDING_WAIT_SECS);
    std::thread::sleep(std::time::Duration::from_secs(wait));
    once()
}

/// `ask_raw`, cut to FACT_CHARS for a facts file.
pub(super) fn ask(ctx: &Ctx, bin: &Path, args: &[&str]) -> Value {
    let v = ask_raw(ctx, bin, args);
    let text = v.to_string();
    if text.len() <= FACT_CHARS { v } else { json!({"truncated": true, "head": text.chars().take(FACT_CHARS).collect::<String>()}) }
}

/// Gortex's impact closure of `file`: the files that depend on it (this repo's only, prefix stripped) and its top symbols.
pub(super) fn impact(ctx: &Ctx, bin: &Path, prefix: &str, file: &str) -> Value {
    let target = json!({"file": format!("{prefix}/{file}")}).to_string();
    let answer = ask_raw(ctx, bin, &["analyze", "--kind", "impact", "--arg", &format!("target={target}"), "--limit", "200"]);
    let Some(symbols) = answer["symbols"].as_array() else { return json!({"file": file, "error": answer.get("error").cloned().unwrap_or(answer)}) };
    let own = format!("{prefix}/");
    let mut dependents: Vec<String> = vec![];
    for f in symbols.iter().filter_map(|s| s["file"].as_str()?.strip_prefix(&own)) {
        if f != file && !dependents.iter().any(|d| d == f) {
            dependents.push(f.to_owned());
        }
    }
    let top: Vec<Value> = symbols
        .iter()
        .filter(|s| s["file"].as_str() == Some(&format!("{own}{file}")))
        .take(5)
        .map(|s| json!({"name": s["name"], "kind": s["kind"], "line": s["line"], "fan_in": s["fan_in"], "reach_count": s["reach_count"], "risk": s["risk"]}))
        .collect();
    json!({"file": file, "dependents": dependents, "top": top})
}

/// Files that depend on `seeds` per Gortex's impact closure, for the context packs; empty until Gortex is ready.
pub fn impact_files(ctx: &Ctx, seeds: &[String]) -> Vec<String> {
    let Some((bin, prefix)) = served(ctx) else { return vec![] };
    let mut out: Vec<String> = vec![];
    for seed in seeds.iter().take(IMPACT_FILES) {
        for f in impact(ctx, &bin, &prefix, seed)["dependents"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if !seeds.iter().any(|s| s == f) && !out.iter().any(|o| o == f) {
                out.push(f.to_owned());
            }
        }
    }
    out
}

/// `knowledge facts <stage>`: ask Gortex the stage's questions about its files and write the answers to
/// .sdlc/facts/<slug>/<stage>.json for the stage's workflow (`args.facts`). Skipped until Gortex is ready; a failed call is
/// listed under `failed` and recorded as `{"error": ...}`.
pub fn facts(ctx: &Ctx, slug: Option<&str>, stage: Option<&str>) -> Res {
    let stages: Vec<&str> = crate::workflows::CATALOG.iter().map(|(s, _)| *s).collect();
    let Some(stage) = stage.filter(|s| stages.contains(s)) else {
        let shown = stage.map_or("no stage given".to_owned(), |s| format!("no Gortex facts for stage {}", crate::pyjson::repr(s)));
        return project::fail(format!("{shown}: one of {}", stages.join(", ")));
    };
    if !enabled(ctx)? {
        return Ok(project::verdict(json!({"ok": true, "skipped": DISABLED})));
    }
    let Some((bin, prefix)) = served(ctx) else {
        let why = readiness(ctx).and_then(|r| r["reason"].as_str().map(str::to_owned)).unwrap_or_else(|| "gortex is not ready".into());
        return Ok(project::verdict(json!({"ok": true, "skipped": why})));
    };
    let feature = project::feature(ctx, slug)?;
    let base = project::s(&*project::config(ctx)?, &["knowledge", "pack_base"]).to_owned();
    let mut facts = serde_json::Map::new();
    if matches!(stage, "plan" | "design" | "build") {
        let (seeds, _) = crate::packs::seeds(ctx, &feature, stage, None)?;
        let asked: Vec<Value> = seeds.iter().take(IMPACT_FILES).map(|f| impact(ctx, &bin, &prefix, f)).collect();
        facts.insert("impact".into(), Value::Array(asked));
        if seeds.len() > IMPACT_FILES {
            facts.insert("impact_skipped".into(), json!(seeds[IMPACT_FILES..]));
        }
    }
    let base_arg = format!("base={base}");
    let questions: &[(&str, &[&str])] = match stage {
        "plan" | "maintain" => &[("hotspots", &["analyze", "--kind", "hotspots", "--limit", "10"])],
        "design" => &[("contracts", &["call", "contracts", "--arg", "action=check"])],
        "test" => &[
            ("pr_risk", &["call", "pr_risk", "--arg", &base_arg]),
            ("contracts", &["call", "contracts", "--arg", "action=check"]),
            ("audit_agent_config", &["call", "audit_agent_config"]),
        ],
        "deploy" => &[("pr_risk", &["call", "pr_risk", "--arg", &base_arg]), ("suggest_reviewers", &["call", "suggest_reviewers", "--arg", &base_arg])],
        _ => &[],
    };
    for (name, args) in questions {
        facts.insert((*name).into(), ask(ctx, &bin, args));
    }
    let failed: Vec<&String> = facts
        .iter()
        .filter(|(_, v)| v.get("error").is_some() || v.as_array().is_some_and(|a| a.iter().any(|i| i.get("error").is_some())))
        .map(|(k, _)| k)
        .collect();
    let name = project::file_name(&feature);
    let path = ctx.root.join(crate::graph::OUT_DIR).join("facts").join(&name).join(format!("{stage}.json"));
    project::private_dir(&ctx.root.join(crate::graph::OUT_DIR))?;
    let head = project::head_commit(ctx);
    project::write_json(&path, &json!({"stage": stage, "slug": name, "head": head, "base": base, "facts": facts}))?;
    Ok(project::verdict(json!({"ok": true, "path": path, "facts": facts.keys().collect::<Vec<_>>(), "failed": failed})))
}
