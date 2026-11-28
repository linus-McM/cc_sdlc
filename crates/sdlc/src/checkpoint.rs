//! Stage-boundary checkpoints: `cli::main` commits the SDLC home directory and `[checkpoint] paths` after each boundary.

use crate::project::{self, Ctx, Res, Verdict, verdict};
use serde_json::json;
use std::path::Path;

pub fn skipped() -> Verdict {
    verdict(json!({"ok": true, "committed": false, "skipped": "checkpoints disabled"}))
}

pub fn enabled(ctx: &Ctx) -> Res<bool> {
    Ok(!ctx.env.off("SDLC_CHECKPOINT") && project::truthy(project::get(&project::config(ctx)?, &["checkpoint", "enabled"])))
}

/// Commit what the boundary produced plus anything generated since the last one.
pub fn commit(ctx: &Ctx, stage: &str, action: &str, produced: &Path, silent: bool) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    let _ = (stage, action, produced, silent);
    unimplemented!("checkpoint::commit")
}
