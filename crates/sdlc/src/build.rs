//! Build-stage mechanics: the approved plan, the red/green TDD log, plan sync in both directions, fix lock.

use crate::artifacts as a;
use crate::project::{self, Ctx, Res, Verdict, verdict};
use serde_json::{Map, Value, json};
use std::path::Path;

/// What the user approved at `build accept`: the plan's files and steps, and the commit the build starts from.
pub const APPROVED: &str = "approved.json";

/// What an approval pins: plan.md's files and its numbered steps.
pub fn plan_state(feature: &Path) -> Res<Value> {
    let text = project::read_text(&feature.join("plan.md"))?;
    let files = a::list_items(&a::section(&text, "Files that change").unwrap_or_default());
    let steps: Map<String, Value> =
        a::numbered(&a::section(&text, "Order of work").unwrap_or_default()).into_iter().map(|(n, t)| (n.to_string(), t.into())).collect();
    Ok(json!({"files": files, "steps": steps}))
}

/// Record the plan as approved. A later approval keeps the first one's base commit: the build is measured from where it started.
pub fn approve(ctx: &Ctx, feature: &Path) -> Res<Verdict> {
    let path = feature.join(APPROVED);
    let earlier = project::read_json(&path, json!({}))?;
    let base = earlier.get("base").and_then(Value::as_str).filter(|b| !b.is_empty()).map_or_else(|| project::head_commit(ctx), str::to_owned);
    let state = plan_state(feature)?;
    let data = json!({"base": base, "ts": project::today(), "files": state["files"], "steps": state["steps"]});
    project::write_json(&path, &data)?;
    let short: String = base.chars().take(12).collect();
    Ok(verdict(
        json!({"path": path, "base": short, "files": state["files"].as_array().map_or(0, Vec::len), "steps": state["steps"].as_object().map_or(0, Map::len)}),
    ))
}
