//! The retired git post-commit block: found, reported and removed, never installed.

use super::{enabled, skipped};
use crate::project::{self, Ctx, Res, verdict};
use regex::Regex;
use serde_json::json;
use std::path::PathBuf;
use std::sync::LazyLock;

/// The first line of the post-commit block versions before 1.3 installed; `remove_block` takes it out.
pub(super) const BLOCK_START: &str = "# sdlc-knowledge-start";
/// `gortex githook`'s block: it runs in the foreground on every commit, checkpoints included, and the daemon already keeps
/// the graph current, so sdlc never installs it and says so when it is there.
pub(super) const GORTEX_HOOK_MARKER: &str = "# gortex-managed:post-commit:begin";
pub(super) const GORTEX_HOOK_NOTE: &str = "a `gortex githook` post-commit block runs on every sdlc checkpoint commit and the Gortex daemon keeps its graph current without it: run `gortex githook uninstall post-commit`";

pub(super) fn re(p: &str) -> Regex {
    Regex::new(p).expect("a valid pattern")
}

pub(super) static BLOCK_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)\n?# sdlc-knowledge-start.*?# sdlc-knowledge-end\n"));

/// Git's hooks directory as git resolves it (`git rev-parse --git-path hooks`: core.hooksPath from any config level, the
/// common dir of a linked worktree); the common dir's `hooks` when git cannot say.
pub fn hooks_dir(ctx: &Ctx) -> PathBuf {
    let out = project::run_git(ctx, &["rev-parse", "--git-path", "hooks"]);
    let path = out.stdout.trim();
    if out.code == 0 && !path.is_empty() {
        return ctx.root.join(path);
    }
    project::common_dir(&ctx.root).unwrap_or_else(|| ctx.root.join(".git")).join("hooks")
}

pub(super) fn post_commit_path(ctx: &Ctx) -> PathBuf {
    hooks_dir(ctx).join("post-commit")
}

// --- the retired git post-commit block ---

/// Remove the sdlc block an older version installed in the post-commit hook, leaving everything else; true when one was
/// there. Written whole, so a hook script git is running right now keeps reading the old file; a symlinked hook (a
/// shared hooks repo) is written at its target, so the link stays.
pub fn remove_block(ctx: &Ctx) -> Res<bool> {
    let hook = post_commit_path(ctx);
    let hook = std::fs::canonicalize(&hook).unwrap_or(hook);
    let Ok(text) = std::fs::read_to_string(&hook) else { return Ok(false) };
    if !text.contains(BLOCK_START) {
        return Ok(false);
    }
    let left = BLOCK_RE.replace_all(&text, "\n").into_owned();
    if left == text {
        return Ok(false);
    }
    let mode = std::fs::metadata(&hook).map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions())).ok();
    project::write_whole(&hook, &(left.trim_end_matches('\n').to_owned() + "\n"))?;
    if let Some(mode) = mode {
        let _ = std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(mode));
    }
    Ok(true)
}

pub fn unhook(ctx: &Ctx) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    let removed = remove_block(ctx)?;
    Ok(verdict(json!({"ok": true, "removed": removed, "path": post_commit_path(ctx), "next": "the sdlc post-commit block is gone"})))
}

/// `sdlc hook post-commit`, which only an older install's git hook block still calls: the knowledge refresh runs at stage
/// boundaries now, so this removes that block and returns without touching the graph or the bundle.
pub fn post_commit(ctx: &Ctx) -> Res<()> {
    remove_block(ctx).map(|_| ())
}
