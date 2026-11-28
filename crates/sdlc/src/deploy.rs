//! Deploy-stage mechanics: per-environment tiers, rollback rehearsal, release record, PR body.

use crate::project::Res;
use std::path::Path;

/// Reasons the feature is not ready for any environment; empty when ready.
pub fn readiness(feature: &Path) -> Res<Vec<String>> {
    let _ = feature;
    unimplemented!("deploy::readiness")
}

pub fn released(feature: &Path) -> Res<bool> {
    let _ = feature;
    unimplemented!("deploy::released")
}
