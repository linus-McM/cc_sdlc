//! Stage workflows: the catalog of plugin Workflow scripts and the env that turns the Workflow tool on.

use crate::project::{self, Ctx, Res, fail, verdict};
use serde_json::json;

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
