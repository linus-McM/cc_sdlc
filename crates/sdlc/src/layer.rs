//! The knowledge layer's switch, its [knowledge] table and the paths it owns. A leaf module, so the bootstrap step
//! providers (`packs` reads the graph and the exempt paths) never depend on `knowledge`, which lists their steps.

use crate::graph;
use crate::project::{self, Ctx, Res, Verdict, verdict};
use crate::pyjson::str_of as text_of;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub fn skipped() -> Verdict {
    verdict(json!({"ok": true, "skipped": "knowledge disabled"}))
}

pub fn enabled(ctx: &Ctx) -> Res<bool> {
    project::layer_on(ctx, "SDLC_KNOWLEDGE", &["knowledge", "enabled"])
}

/// The [knowledge] table; `bundle` is validated here because it becomes a path, a grep pattern and CLAUDE.md text.
pub fn cfg(ctx: &Ctx) -> Res<Value> {
    let conf = project::get(&*project::config(ctx)?, &["knowledge"]).cloned().unwrap_or_default();
    project::relative_dir("[knowledge] bundle", &text_of(&conf["bundle"]))?;
    Ok(conf)
}

pub(crate) fn bundle_name(conf: &Value) -> String {
    text_of(&conf["bundle"])
}

/// `.sdlc/graph.json`, the code graph `graph` writes.
pub fn graph_path(ctx: &Ctx) -> PathBuf {
    ctx.root.join(graph::GRAPH_JSON)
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
fn in_repo(ctx: &Ctx, path: &str) -> Option<String> {
    let path = Path::new(path);
    let rel = if path.is_absolute() { path.strip_prefix(&ctx.root).ok()? } else { path };
    if rel.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return None;
    }
    let rel = rel.to_string_lossy().into_owned();
    (!rel.is_empty()).then_some(rel)
}
