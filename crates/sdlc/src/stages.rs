//! The ordered stage table, and the new/check/accept lifecycle shared by intent.md, spec.md, plan.md.

use crate::project::{self, Ctx, Res};
use std::path::PathBuf;

/// The feature directory, provided `artifact` (if any) has been accepted.
pub fn gated(ctx: &Ctx, slug: Option<&str>, artifact: Option<&str>) -> Res<PathBuf> {
    let feature = project::feature(ctx, slug)?;
    if artifact.is_some() {
        unimplemented!("stages::gated artifact check");
    }
    Ok(feature)
}
