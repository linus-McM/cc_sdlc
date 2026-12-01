//! The types every bootstrap step shares. A leaf module, so the step providers (`docs`, `gortex`, `packs`) never
//! depend on `knowledge`, which lists their steps.

use crate::project;

/// Whether a bootstrap step's result is already in place.
pub enum Presence {
    /// Present; the detail replaces the step's default one when given.
    Yes(Option<String>),
    No,
    /// Present but out of date: install mode rewrites it in place.
    Stale(String),
}

/// Why a step stopped: it does not apply here, it failed, or a gate refused (which ends the bootstrap).
pub enum Stop {
    Skipped(String),
    Failed(String),
    Blocked(project::Blocked),
}

impl From<project::Blocked> for Stop {
    fn from(b: project::Blocked) -> Self {
        Stop::Blocked(b)
    }
}

pub type Step<T> = Result<T, Stop>;

/// Run an install command; Failed with its stderr tail when it exits non-zero or `ok()` is false afterwards.
pub fn ran(ctx: &project::Ctx, argv: &[&str], ok: impl Fn() -> bool) -> Step<String> {
    let out = project::run_cmd(ctx, argv, project::Opts::long());
    if out.code != 0 || !ok() {
        let err = out.stderr.trim();
        let tail = project::tail(err, 200);
        return Err(Stop::Failed(format!("{} exited {}: {}", argv.join(" "), out.code, if tail.is_empty() { "expected result missing" } else { &tail })));
    }
    Ok(argv.join(" "))
}
