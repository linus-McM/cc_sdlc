//! Deploy-stage mechanics: per-environment tiers, rollback rehearsal, release record, PR body.

use crate::project::{self, Res};
use crate::testing;
use serde_json::{Value, json};
use std::path::Path;

pub fn state(feature: &Path) -> Res<Value> {
    project::read_json(&feature.join("deploy.json"), json!({"deployments": []}))
}

/// The feature's production deployments, oldest first.
pub fn production(feature: &Path) -> Res<Vec<Value>> {
    let st = state(feature)?;
    Ok(st["deployments"].as_array().into_iter().flatten().filter(|d| d["env"] == "production").cloned().collect())
}

pub fn released(feature: &Path) -> Res<bool> {
    Ok(!production(feature)?.is_empty())
}

/// Reasons the feature is not ready for any environment; empty when ready.
pub fn readiness(feature: &Path) -> Res<Vec<String>> {
    let mut reasons = vec![];
    match testing::report(feature)? {
        None => reasons.push("test-report.json missing; run `test run`".to_owned()),
        Some(rep) if !project::truthy(rep.get("passed")) => reasons.push("test-report.json shows failures".to_owned()),
        Some(_) => {}
    }
    match testing::findings(feature) {
        Ok((_, open)) if !open.is_empty() => reasons.push("review.md has open Important findings; resolve them, then `test review`".to_owned()),
        Ok(_) => {}
        Err(_) => reasons.push("review.md missing or incomplete; run `test review`".to_owned()),
    }
    Ok(reasons)
}
