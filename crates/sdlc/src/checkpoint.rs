//! Stage-boundary checkpoints: `cli::main` commits the SDLC home directory and `[checkpoint] paths` after each boundary.
//! The commit carries a pathspec, so source code stays out and work already staged in the index survives.

use crate::knowledge;
use crate::project::{self, Ctx, Opts, Res, Verdict, fail_with, verdict};
use serde_json::json;
use std::path::Path;

const IN_PROGRESS: &[&str] = &["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "rebase-merge", "rebase-apply"];

/// The checkpoint is off: Claude commits the stage's output itself.
pub const BY_HAND: &str = "checkpoints are off: commit the stage's output by hand (git add sdlc/ .sdlc.toml, then git commit)";

pub fn skipped() -> Verdict {
    verdict(json!({"ok": true, "committed": false, "skipped": "checkpoints disabled", "next": BY_HAND}))
}

pub fn enabled(ctx: &Ctx) -> Res<bool> {
    project::layer_on(ctx, "SDLC_CHECKPOINT", &["checkpoint", "enabled"])
}

/// Changed files under the SDLC home directory, the knowledge bundle (while that layer is on) or `[checkpoint] paths`;
/// git-ignored files never appear.
pub fn pending(ctx: &Ctx) -> Res<Vec<String>> {
    let home = project::rel(ctx, &project::home(ctx));
    let mut paths = vec![home];
    if let (true, Ok(bundle)) = (knowledge::enabled(ctx)?, knowledge::bundle_dir(ctx)) {
        paths.push(project::rel(ctx, &bundle));
    }
    paths.extend(project::strings(project::get(&*project::config(ctx)?, &["checkpoint", "paths"])));
    changed_under(ctx, &paths)
}

/// Changed files under `paths` only.
pub fn changed_under(ctx: &Ctx, paths: &[String]) -> Res<Vec<String>> {
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    Ok(project::changed_files(ctx, &refs))
}

/// Files committed between `since` and HEAD that are code: everything outside the SDLC home, the SDLC-owned files
/// (`.sdlc.toml`, CLAUDE.md, REVIEW.md), `[checkpoint] paths` (what checkpoint commits write), and the generated
/// `[knowledge] bundle` and `[maintain] metrics` (what boundary refreshes commit). Err names why the range cannot be read (an unknown or missing commit).
pub fn code_since(ctx: &Ctx, since: &str) -> Res<Vec<String>> {
    if since.is_empty() {
        return crate::project::fail("no commit recorded");
    }
    let diff = project::run_git(ctx, &["diff", "--name-only", "--relative", since, "HEAD", "--"]);
    if diff.code != 0 {
        let short: String = since.chars().take(12).collect();
        return crate::project::fail(format!("commit {short} is not in this repository (a rebase?)"));
    }
    let conf = project::config(ctx)?;
    let mut exempt: Vec<String> = project::home_rel(ctx).into_iter().collect();
    exempt.extend(crate::build::SDLC_OWNED.iter().map(|p| (*p).to_owned()));
    exempt.extend(project::strings(project::get(&conf, &["checkpoint", "paths"])));
    for generated in [&["knowledge", "bundle"][..], &["maintain", "metrics"]] {
        let path = project::s(&conf, generated).trim_start_matches("./").trim_end_matches('/');
        if !path.is_empty() {
            exempt.push(path.to_owned());
        }
    }
    Ok(diff.stdout.lines().filter(|f| !f.is_empty() && !exempt.iter().any(|p| *f == p || f.starts_with(&format!("{p}/")))).map(str::to_owned).collect())
}

/// A merge, rebase, cherry-pick or revert is in progress (per worktree, so a linked worktree's rebase is seen). The git
/// dir is read from the nearest `.git` at or above the root (`project::enclosing_git_dir`), without spawning git.
pub fn busy(ctx: &Ctx) -> bool {
    project::enclosing_git_dir(&ctx.root).is_some_and(|git_dir| IN_PROGRESS.iter().any(|m| git_dir.join(m).exists()))
}

/// `<stage>(<slug>): <action> — <file>` for a feature's artifact, `<stage>: ...` for one directly under the home directory;
/// a produced directory (the knowledge bundle) is named by its path and everything outside it is an extra.
pub fn subject(ctx: &Ctx, stage: &str, action: &str, produced: &Path, files: &[String]) -> String {
    let parent = produced.parent().unwrap_or(produced);
    let scope = if parent != project::home(ctx) { project::file_name(parent) } else { String::new() };
    let rel = project::rel(ctx, produced);
    let (name, extras) = if produced.is_dir() {
        (rel.clone(), files.iter().filter(|f| !f.starts_with(&format!("{rel}/"))).count())
    } else {
        (project::file_name(produced), files.len() - usize::from(files.contains(&rel)))
    };
    let tail = if extras > 0 { format!(" (+{extras} file{})", if extras > 1 { "s" } else { "" }) } else { String::new() };
    let scope = if scope.is_empty() { String::new() } else { format!("({scope})") };
    format!("{stage}{scope}: {action} — {name}{tail}")
}

/// Commit what the boundary produced plus anything generated since the last one (`pending`), or, with `only`, just the
/// changes under those paths (a knowledge refresh commits its bundle and nothing else). Nothing changed is a success, not a refusal.
pub fn commit(ctx: &Ctx, stage: &str, action: &str, produced: &Path, only: Option<&[String]>) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    if let Some(skip) = deferred(ctx) {
        return Ok(skip);
    }
    let files = match only {
        Some(paths) if paths.is_empty() || paths.iter().any(|p| p.trim_matches(['/', '.']).is_empty()) => {
            return fail_with("a scoped checkpoint names no paths; refusing to commit the whole working tree", json!({"committed": false}));
        }
        Some(paths) => changed_under(ctx, paths)?,
        None => pending(ctx)?,
    };
    if files.is_empty() {
        return Ok(verdict(json!({"ok": true, "committed": false, "reason": "nothing to checkpoint"})));
    }
    let message = subject(ctx, stage, action, produced, &files);
    commit_files(ctx, &files, &message, Commit { hooks: false, env: &[], stdout_fallback: false })?;
    Ok(verdict(json!({"ok": true, "committed": true, "message": message, "files": files})))
}

/// The skipped verdict while a merge, rebase, cherry-pick or revert is in progress; None when a commit may run.
pub fn deferred(ctx: &Ctx) -> Option<Verdict> {
    busy(ctx).then(|| {
        verdict(json!({
            "ok": true,
            "committed": false,
            "reason": "a merge, rebase, cherry-pick or revert is in progress",
            "next": "finish or abort it, then commit by hand"
        }))
    })
}

/// How a pathspec commit runs: with the project's own commit hooks or not, extra env, and whether a failure's last line
/// may come from stdout when stderr is empty.
pub struct Commit<'a> {
    pub hooks: bool,
    pub env: &'a [(&'a str, &'a str)],
    pub stdout_fallback: bool,
}

/// `git add -- files` then `git commit -m message -- files`; a failure is a refusal naming the git step and its last line.
pub fn commit_files(ctx: &Ctx, files: &[String], message: &str, how: Commit) -> Res<()> {
    let names: Vec<&str> = files.iter().map(String::as_str).collect();
    let verify: &[&str] = if how.hooks { &[] } else { &["--no-verify"] };
    for argv in [[&["git", "add", "--"][..], &names].concat(), [&["git", "commit"][..], verify, &["-m", message, "--"], &names].concat()] {
        let out = project::run_cmd(ctx, &argv, Opts { env: how.env, ..Opts::long() });
        if out.code != 0 {
            let text = if how.stdout_fallback && out.stderr.trim().is_empty() { out.stdout.trim() } else { out.stderr.trim() };
            let last = text.lines().last().unwrap_or("no output");
            return fail_with(format!("git {} failed: {last}", argv[1]), json!({"committed": false, "message": message}));
        }
    }
    Ok(())
}
