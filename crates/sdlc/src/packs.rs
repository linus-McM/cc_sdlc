//! Graph-selected Repomix context packs under graphify-out/packs/.

use crate::knowledge;
use crate::project::{Ctx, Res, Verdict, verdict};
use serde_json::json;
use std::path::Path;

/// Stages whose exit builds and reports a pack.
pub const GATED: &[&str] = &["plan", "test"];

/// The visible skip verdict when packs do not apply: the knowledge layer is off, or SDLC_PACKS=off.
pub fn off(ctx: &Ctx) -> Res<Option<Verdict>> {
    if !knowledge::enabled(ctx)? {
        return Ok(Some(knowledge::skipped()));
    }
    Ok(ctx.env.off("SDLC_PACKS").then(|| verdict(json!({"ok": true, "skipped": "packs disabled (SDLC_PACKS=off)"}))))
}

/// The gate for a stage in GATED: ok (visibly skipped) when packs are off; otherwise a pack at HEAD.
pub fn require(ctx: &Ctx, feature: &Path, stage: &str) -> Res {
    if let Some(skipped) = off(ctx)? {
        return Ok(skipped);
    }
    let _ = (feature, stage);
    unimplemented!("packs::require")
}

pub const REPOMIX_INSTALL: &[&str] = &["npm", "i", "-g", "repomix"];

pub fn repomix_on_path(ctx: &Ctx) -> bool {
    crate::project::which(ctx, "repomix").is_some()
}

/// The knowledge bootstrap's `repomix` step.
pub fn repomix_present(ctx: &Ctx, _: &serde_json::Value) -> crate::knowledge::Step<crate::knowledge::Presence> {
    use crate::knowledge::{Presence, Stop};
    if ctx.env.off("SDLC_PACKS") {
        return Err(Stop::Skipped("packs disabled (SDLC_PACKS=off)".into()));
    }
    Ok(if repomix_on_path(ctx) { Presence::Yes(None) } else { Presence::No })
}

pub fn install_repomix(ctx: &Ctx, _: &serde_json::Value) -> crate::knowledge::Step<String> {
    crate::knowledge::ran(ctx, REPOMIX_INSTALL, || repomix_on_path(ctx))
}

pub fn update_repomix(ctx: &Ctx, _: &serde_json::Value) -> crate::knowledge::Step<String> {
    crate::knowledge::ran(ctx, &["npm", "update", "-g", "repomix"], || repomix_on_path(ctx))
}
