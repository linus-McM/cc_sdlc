//! Stage-boundary checkpoints: `cli::main` commits the SDLC home directory and `[checkpoint] paths` after each boundary.
//! The commit carries a pathspec, so source code stays out and work already staged in the index survives.

use crate::project::{self, Ctx, Opts, Res, Verdict, fail_with, verdict};
use serde_json::json;
use std::path::Path;

const IN_PROGRESS: &[&str] = &["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "rebase-merge", "rebase-apply"];

pub fn skipped() -> Verdict {
    verdict(json!({"ok": true, "committed": false, "skipped": "checkpoints disabled"}))
}

pub fn enabled(ctx: &Ctx) -> Res<bool> {
    Ok(!ctx.env.off("SDLC_CHECKPOINT") && project::truthy(project::get(&project::config(ctx)?, &["checkpoint", "enabled"])))
}

/// Changed files under the SDLC home directory or `[checkpoint] paths`; git-ignored files never appear.
pub fn pending(ctx: &Ctx) -> Res<Vec<String>> {
    let home = project::rel(ctx, &project::home(ctx));
    let mut paths = vec![home];
    paths.extend(project::strings(project::get(&project::config(ctx)?, &["checkpoint", "paths"])));
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    Ok(project::changed_files(ctx, &refs))
}

/// A merge, rebase, cherry-pick or revert is in progress (per worktree, so a linked worktree's rebase is seen).
pub fn busy(ctx: &Ctx) -> bool {
    let git_dir = ctx.root.join(project::git(ctx, &["rev-parse", "--git-dir"]));
    IN_PROGRESS.iter().any(|m| git_dir.join(m).exists())
}

/// `<stage>(<slug>): <action> — <file>` for a feature's artifact, `<stage>: ...` for one directly under the home directory;
/// a produced directory (the knowledge bundle) is named by its path and everything outside it is an extra.
pub fn subject(ctx: &Ctx, stage: &str, action: &str, produced: &Path, files: &[String]) -> String {
    let parent = produced.parent().unwrap_or(produced);
    let scope = if parent != project::home(ctx) { parent.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() } else { String::new() };
    let rel = project::rel(ctx, produced);
    let (name, extras) = if produced.is_dir() {
        (rel.clone(), files.iter().filter(|f| !f.starts_with(&format!("{rel}/"))).count())
    } else {
        (produced.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), files.len() - usize::from(files.contains(&rel)))
    };
    let tail = if extras > 0 { format!(" (+{extras} file{})", if extras > 1 { "s" } else { "" }) } else { String::new() };
    let scope = if scope.is_empty() { String::new() } else { format!("({scope})") };
    format!("{stage}{scope}: {action} — {name}{tail}")
}

/// Commit what the boundary produced plus anything generated since the last one. Nothing changed is a success, not a refusal.
/// `silent` skips the post-commit hooks (the knowledge refresh), for a commit that is itself their output.
pub fn commit(ctx: &Ctx, stage: &str, action: &str, produced: &Path, silent: bool) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    if busy(ctx) {
        return Ok(verdict(json!({"ok": true, "committed": false, "reason": "a merge, rebase, cherry-pick or revert is in progress"})));
    }
    let files = pending(ctx)?;
    if files.is_empty() {
        return Ok(verdict(json!({"ok": true, "committed": false, "reason": "nothing to checkpoint"})));
    }
    let message = subject(ctx, stage, action, produced, &files);
    let env: &[(&str, &str)] = if silent { &[("SDLC_SKIP_HOOK", "1"), ("GRAPHIFY_SKIP_HOOK", "1")] } else { &[] };
    let names: Vec<&str> = files.iter().map(String::as_str).collect();
    for argv in [[&["git", "add", "--"][..], &names].concat(), [&["git", "commit", "--no-verify", "-m", message.as_str(), "--"][..], &names].concat()] {
        let out = project::run_cmd(ctx, &argv, Opts { env, ..Opts::default() });
        if out.code != 0 {
            let last = out.stderr.trim().lines().last().unwrap_or("no output").to_owned();
            return fail_with(format!("git {} failed: {last}", argv[1]), json!({"committed": false, "message": message}));
        }
    }
    Ok(verdict(json!({"ok": true, "committed": true, "message": message, "files": files})))
}
