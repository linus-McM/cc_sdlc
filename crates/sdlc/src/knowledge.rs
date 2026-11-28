//! The knowledge layer: the code graph plus the OKF v0.2 bundle under sdlc/knowledge/.

use crate::project::{self, Ctx, Res, Verdict, fail, verdict};
use regex::Regex;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::LazyLock;

pub fn skipped() -> Verdict {
    verdict(json!({"ok": true, "skipped": "knowledge disabled"}))
}

pub fn enabled(ctx: &Ctx) -> Res<bool> {
    Ok(!ctx.env.off("SDLC_KNOWLEDGE") && project::truthy(project::get(&project::config(ctx)?, &["knowledge", "enabled"])))
}

pub fn bootstrap(ctx: &Ctx, check: bool, update: bool) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    let _ = (check, update);
    unimplemented!("knowledge::bootstrap")
}

/// A bootstrap verdict with its step list collapsed when every step is present or skipped: nothing there to act on.
pub fn brief(mut v: Verdict) -> Verdict {
    let quiet = v
        .get("steps")
        .and_then(Value::as_array)
        .is_some_and(|steps| !steps.is_empty() && steps.iter().all(|s| s["state"] == "present" || s["state"] == "skipped"));
    if quiet {
        v.insert("steps".into(), "all present".into());
    }
    v
}

/// Append a verification event to the feature's concept; only a human: actor (the approval at `build accept`) promotes it to stable.
pub fn publish(ctx: &Ctx, feature: &Path, actor: &str) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    let _ = (feature, actor);
    unimplemented!("knowledge::publish")
}

/// The OKF conformance and policy check of the bundle.
pub fn check(ctx: &Ctx) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    unimplemented!("knowledge::check")
}

static BUNDLE_OK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._][A-Za-z0-9._/-]*$").expect("valid"));

/// The [knowledge] table; `bundle` is validated here because it becomes a path, a grep pattern and CLAUDE.md text.
pub fn cfg(ctx: &Ctx) -> Res<Value> {
    let conf = project::get(&project::config(ctx)?, &["knowledge"]).cloned().unwrap_or_default();
    let bundle = project::s(&conf, &["bundle"]);
    if !BUNDLE_OK.is_match(bundle) || bundle.split('/').any(|p| p == "..") || bundle.ends_with('/') {
        return fail(format!(
            "[knowledge] bundle {} must be a relative path made of letters, digits, `.`, `_`, `-` and `/`, without `..`",
            crate::pyjson::repr(bundle)
        ));
    }
    Ok(conf)
}

/// Bundle concepts that describe `rel` (its module and hubs), for the post-edit note.
pub fn concepts_for(ctx: &Ctx, rel: &str) -> Res<Vec<String>> {
    if !enabled(ctx)? {
        return Ok(vec![]);
    }
    let _ = rel;
    unimplemented!("knowledge::concepts_for")
}

/// How far the graph and the bundle are behind HEAD.
pub fn status(ctx: &Ctx) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    unimplemented!("knowledge::status")
}

/// The session-start line about the knowledge tools; None when the layer is off.
pub fn session_note(ctx: &Ctx) -> Res<Option<String>> {
    if !enabled(ctx)? {
        return Ok(None);
    }
    unimplemented!("knowledge::session_note")
}

/// The post-commit work: rebuild the graph, refresh the bundle, commit it silently.
pub fn post_commit(ctx: &Ctx) -> Res<()> {
    if !enabled(ctx)? {
        return Ok(());
    }
    unimplemented!("knowledge::post_commit")
}
