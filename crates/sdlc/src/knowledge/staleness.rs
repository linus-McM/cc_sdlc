//! How far the graph and the bundle are behind HEAD, and `knowledge status`.

use super::*;
use crate::project::{self, Ctx, Res, verdict};
use crate::pyjson::str_of as text_of;
use crate::{docs, gortex, graph};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

pub fn graph_commit(ctx: &Ctx) -> Option<String> {
    graph::built_at(&std::fs::read_to_string(graph_path(ctx)).ok()?)
}

pub(super) fn verified_events(front: &Map<String, Value>) -> Vec<Value> {
    match front.get("verified") {
        Some(Value::Object(e)) => vec![Value::Object(e.clone())],
        Some(Value::Array(list)) => list.iter().filter(|e| e.is_object()).cloned().collect(),
        _ => vec![],
    }
}

pub(super) fn is_stale(front: &Map<String, Value>, now: &str) -> bool {
    front.get("stale_after").map_or_else(|| "9".to_owned(), text_of).as_str() < now
}

/// Commits from `since` to HEAD, leaving out those that touch only `ignore` paths; None when git cannot resolve `since`.
pub(super) fn behind(ctx: &Ctx, since: Option<&str>, ignore: &[String]) -> Option<i64> {
    let Some(since) = since.filter(|s| !s.is_empty()) else { return Some(0) };
    let range = format!("{since}..HEAD");
    let excludes: Vec<String> = ignore.iter().map(|p| format!(":(exclude){p}")).collect();
    let mut args = vec!["rev-list", "--count", range.as_str()];
    if !ignore.is_empty() {
        args.extend(["--", "."]);
        args.extend(excludes.iter().map(String::as_str));
    }
    let out = project::run_git(ctx, &args);
    (out.code == 0).then(|| out.stdout.trim().parse().unwrap_or(0))
}

/// Paths whose commits never make the graph or the bundle stale, because sdlc writes them itself: the bundle, `.sdlc/`,
/// the `[maintain] metrics` file, the SDLC home and `[checkpoint] paths`. Shared by `status` and the packs.
pub fn exempt_paths(ctx: &Ctx) -> Res<Vec<String>> {
    let conf = project::config(ctx)?;
    let mut out = vec![format!("{}/", bundle_name(&cfg(ctx)?)), format!("{}/", graph::OUT_DIR)];
    out.extend(in_repo(ctx, project::s(&conf, &["maintain", "metrics"])));
    if let Some(home) = in_repo(ctx, &project::home(ctx).to_string_lossy()) {
        out.push(format!("{}/", home.trim_end_matches('/')));
    }
    out.extend(project::strings(project::get(&conf, &["checkpoint", "paths"])).iter().filter_map(|p| in_repo(ctx, p)));
    Ok(out)
}

/// `path` relative to the repository root, or None when it is empty or lies outside it (git refuses such a pathspec).
pub(super) fn in_repo(ctx: &Ctx, path: &str) -> Option<String> {
    let path = Path::new(path);
    let rel = if path.is_absolute() { path.strip_prefix(&ctx.root).ok()? } else { path };
    if rel.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return None;
    }
    let rel = rel.to_string_lossy().into_owned();
    (!rel.is_empty()).then_some(rel)
}

/// The cheap part of status: how far each index is behind HEAD (commits touching only `exempt_paths` left out), and,
/// apart from that, why a clean rebuild is due (`clean`: unknown history, unreadable state, the clean_every cadence).
/// Being behind is the normal state between stage boundaries, so it never forces a clean rebuild.
pub(super) fn staleness(ctx: &Ctx, conf: &Value, state: &Map<String, Value>) -> Res<Map<String, Value>> {
    let gcommit = graph_commit(ctx);
    let exempt = exempt_paths(ctx)?;
    let bundle_commit = state.get("commit").and_then(Value::as_str).map(str::to_owned);
    let graph_behind = behind(ctx, gcommit.as_deref(), &exempt);
    let bundle_behind = behind(ctx, bundle_commit.as_deref(), &exempt);
    let updates = state.get("updates").and_then(Value::as_i64).unwrap_or(0);
    let (max_behind, clean_every) = (conf_i64(conf, "max_behind"), conf_i64(conf, "clean_every"));
    let bundle = bundle_name(conf);
    let unknown = |commit: &str, what: &str, fix: &str| {
        format!(
            "recorded commit {} is not in this repository's history (shallow clone, rebase or a {what} from another history); run `{fix}`",
            commit.chars().take(12).collect::<String>()
        )
    };
    let (mut reasons, mut clean): (Vec<String>, Vec<String>) = (vec![], vec![]);
    match (&gcommit, graph_behind) {
        (None, _) => reasons.push(format!("{GRAPH_JSON} missing or without built_at_commit; run `sdlc knowledge bootstrap`")),
        (Some(c), None) => reasons.push(unknown(c, "graph", "sdlc knowledge refresh")),
        (Some(_), Some(n)) if n > max_behind => {
            reasons.push(format!("graph is {n} commits behind HEAD (max_behind {max_behind}); run `sdlc knowledge refresh` to rebuild {GRAPH_JSON}"))
        }
        _ => {}
    }
    if let Some(err) = state.get("_error") {
        clean.push(format!("{bundle}/.state.json unreadable ({}); run `sdlc knowledge refresh` to rewrite it", text_of(err)));
    } else {
        match (&bundle_commit, bundle_behind) {
            (None, _) => reasons.push(format!("{bundle} has no .state.json; run `sdlc knowledge refresh`")),
            (Some(c), None) => clean.push(unknown(c, "bundle", "sdlc knowledge refresh")),
            (Some(_), Some(n)) if n > max_behind => {
                reasons.push(format!("bundle is {n} commits behind HEAD (max_behind {max_behind}); run `sdlc knowledge refresh`"))
            }
            _ => {}
        }
    }
    if updates >= clean_every {
        clean.push(format!("{updates} refreshes since the last clean rebuild (clean_every {clean_every}); the next refresh rewrites every concept"));
    }
    reasons.extend(clean.iter().cloned());
    Ok(verdict(json!({
        "graph_commit": gcommit, "graph_behind": graph_behind, "bundle_commit": bundle_commit, "bundle_behind": bundle_behind,
        "updates": updates, "reasons": reasons, "clean": clean,
    })))
}

pub(super) fn bundle_counts(files: &[PathBuf], now: &str) -> Value {
    let (mut concepts, mut stale, mut unverified, mut draft) = (0, 0, 0, 0);
    for path in files {
        let (front, _) = split_document(&std::fs::read_to_string(path).unwrap_or_default());
        concepts += 1;
        stale += usize::from(is_stale(&front, now));
        unverified += usize::from(verified_events(&front).is_empty());
        draft += usize::from(front.get("status") == Some(&json!("draft")));
    }
    json!({"concepts": concepts, "stale": stale, "unverified": unverified, "draft": draft})
}

pub fn status(ctx: &Ctx) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    let conf = cfg(ctx)?;
    let st = staleness(ctx, &conf, &read_state(ctx)?)?;
    let reasons: Vec<Value> = st["reasons"].as_array().cloned().unwrap_or_default();
    let mut bundle = verdict(json!({"commit": st["bundle_commit"], "behind": st["bundle_behind"], "updates": st["updates"]}));
    if let Value::Object(counts) = bundle_counts(&concept_files(ctx)?, &project::now_iso()) {
        bundle.extend(counts);
    }
    let present = docs::installed(ctx);
    let min_version = text_of(&project::get(&*project::config(ctx)?, &["docs", "min_version"]).cloned().unwrap_or(json!("")));
    let version = if present { docs::version(ctx) } else { None };
    let mut notes: Vec<String> = vec![];
    if present && docs::version_tuple(version.as_deref()) < docs::version_tuple(Some(&min_version)) {
        notes.push(format!("archify {} is older than [docs] min_version {min_version}", version.clone().unwrap_or_else(|| "of unknown version".into())));
    }
    let gortex_state = gortex::status(ctx)?;
    if let Some((_, extra)) = &gortex_state {
        notes.extend(extra.iter().cloned());
    }
    let mut out = verdict(json!({
        "ok": reasons.is_empty(),
        "graph": {"commit": st["graph_commit"], "behind": st["graph_behind"]},
        "bundle": bundle,
        "archify": {"installed": present, "version": version, "min_version": min_version},
        "rebuild": if st["clean"].as_array().is_none_or(Vec::is_empty) { "incremental" } else { "clean" },
        "reasons": reasons,
        "notes": notes,
    }));
    if let Some((state, _)) = gortex_state {
        out.insert("gortex".into(), state);
    }
    if !reasons.is_empty() {
        out.insert("reason".into(), reasons.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ").into());
    }
    Ok(out)
}
