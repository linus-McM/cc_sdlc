//! The knowledge layer: the code graph plus the OKF v0.2 bundle under sdlc/knowledge/.

use crate::project::{self, Ctx, Res, Verdict, verdict};
use serde_json::{Value, json};
use std::path::Path;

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
