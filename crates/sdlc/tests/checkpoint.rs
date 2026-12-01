mod common;

use common::{INTENT_BODY, PLAN_BODY, Repo, SPEC_BODY};
use sdlc::{checkpoint, project};
use serde_json::json;

const REVIEW: &str = "# Review\n\n## Bugs\n- none\n\n## Security\n- none\n\n## Compliance\n- R1: met, tests/test_feat.py\n- Nit: name\n";

fn on() -> Repo {
    let mut repo = Repo::new();
    repo.on("SDLC_CHECKPOINT");
    repo
}

fn subjects(repo: &Repo) -> Vec<String> {
    repo.git(&["log", "--format=%s"]).lines().map(str::to_owned).collect()
}

fn files_in(repo: &Repo) -> Vec<String> {
    let mut files: Vec<String> = repo.git(&["show", "--name-only", "--format=", "HEAD"]).split_whitespace().map(str::to_owned).collect();
    files.sort();
    files
}

#[test]
fn plan_accept_commits_the_intent() {
    let repo = on();
    repo.accepted_intent();
    assert_eq!(subjects(&repo)[0], "plan(feat): accept — intent.md (+2 files)");
    assert_eq!(files_in(&repo), vec![".sdlc.toml", "sdlc/feat/HANDOVER.md", "sdlc/feat/intent.md"]);
    assert!(project::changed_files(&repo.ctx, &[]).is_empty());
}

#[test]
fn each_accept_is_its_own_commit() {
    let repo = on();
    repo.accepted_plan();
    assert_eq!(
        subjects(&repo)[..3],
        ["build(feat): accept — plan.md (+2 files)", "design(feat): accept — spec.md (+1 file)", "plan(feat): accept — intent.md (+2 files)"]
    );
}

#[test]
fn extra_generated_files_ride_along_and_are_counted() {
    let repo = on();
    repo.accepted_spec();
    repo.run(&["build", "new"]);
    repo.write("sdlc/feat/notes.md", "scratch\n");
    repo.fill("sdlc/feat/plan.md", PLAN_BODY);
    assert_eq!(repo.run(&["build", "accept"])["ok"], true);
    assert_eq!(subjects(&repo)[0], "build(feat): accept — plan.md (+3 files)");
    assert_eq!(files_in(&repo), vec!["sdlc/feat/HANDOVER.md", "sdlc/feat/approved.json", "sdlc/feat/notes.md", "sdlc/feat/plan.md"]);
}

#[test]
fn source_changes_are_never_swept_in() {
    let repo = on();
    repo.accepted_intent();
    repo.write("src.py", "half finished\n");
    repo.run(&["design", "new"]);
    repo.fill("sdlc/feat/spec.md", SPEC_BODY);
    assert_eq!(repo.run(&["design", "accept"])["ok"], true);
    assert_eq!(files_in(&repo), vec!["sdlc/feat/HANDOVER.md", "sdlc/feat/spec.md"]);
    assert_eq!(project::changed_files(&repo.ctx, &[]), vec!["src.py"]);
}

#[test]
fn staged_unrelated_work_stays_staged() {
    let repo = on();
    repo.accepted_intent();
    repo.write("src.py", "staged\n");
    repo.git(&["add", "src.py"]);
    repo.run(&["design", "new"]);
    repo.fill("sdlc/feat/spec.md", SPEC_BODY);
    assert_eq!(repo.run(&["design", "accept"])["ok"], true);
    assert_eq!(files_in(&repo), vec!["sdlc/feat/HANDOVER.md", "sdlc/feat/spec.md"]);
    assert_eq!(repo.git(&["diff", "--cached", "--name-only"]), "src.py");
}

#[test]
fn review_is_a_boundary() {
    let repo = on();
    repo.accepted_plan();
    repo.tested();
    repo.write("sdlc/feat/review.md", REVIEW);
    assert_eq!(repo.run(&["test", "review"])["ok"], true);
    assert_eq!(subjects(&repo)[0], "test(feat): review — review.md (+2 files)");
}

#[test]
fn nothing_to_commit_is_not_an_error() {
    let repo = on();
    let before = subjects(&repo);
    let out = checkpoint::commit(&repo.ctx, "plan", "accept", &repo.path("sdlc/feat/intent.md"), None).unwrap();
    assert_eq!(serde_json::Value::Object(out), json!({"ok": true, "committed": false, "reason": "nothing to checkpoint"}));
    assert_eq!(subjects(&repo), before);
}

#[test]
fn layer_off_never_commits() {
    let repo = Repo::new();
    repo.accepted_intent();
    assert_eq!(subjects(&repo), vec!["init"]);
    assert!(project::changed_files(&repo.ctx, &[]).contains(&"sdlc/feat/intent.md".to_owned()));
}

#[test]
fn config_can_disable_the_layer() {
    let repo = on();
    repo.toml_config(&[("checkpoint", &[("enabled", json!(false))])]);
    repo.run(&["plan", "new", "Feat"]);
    repo.fill("sdlc/feat/intent.md", INTENT_BODY);
    assert_eq!(repo.run(&["plan", "accept"])["ok"], true);
    assert_eq!(subjects(&repo), vec!["init"]);
}

#[test]
fn a_failed_commit_never_fails_the_stage() {
    let repo = on();
    repo.run(&["plan", "new", "Feat"]);
    repo.fill("sdlc/feat/intent.md", INTENT_BODY);
    repo.write(".git/index.lock", "");
    let out = repo.run(&["plan", "accept"]);
    assert_eq!(out["ok"], true);
    assert_eq!(out["status"], "accepted");
    assert_eq!(out["checkpoint"]["ok"], false);
    assert!(out["checkpoint"]["reason"].as_str().unwrap().starts_with("git add failed: "), "{out}");
    assert_eq!(out["checkpoint"]["committed"], false);
}

#[test]
fn a_merge_in_progress_defers_the_checkpoint() {
    let repo = on();
    repo.write("sdlc/feat/intent.md", "x\n");
    repo.write(".git/MERGE_HEAD", &(repo.git(&["rev-parse", "HEAD"]) + "\n"));
    let out = checkpoint::commit(&repo.ctx, "plan", "accept", &repo.path("sdlc/feat/intent.md"), None).unwrap();
    assert_eq!(out["committed"], false);
    assert!(out["reason"].as_str().unwrap().contains("in progress"));
    assert!(out["next"].as_str().unwrap().contains("commit by hand"), "{out:?}");
    assert_eq!(subjects(&repo), vec!["init"]);
}

/// A scoped commit (the knowledge refresh's) takes only its paths; the next boundary sweeps up the rest.
#[test]
fn scoped_commit_leaves_other_pending_files() {
    let repo = on();
    repo.write("sdlc/knowledge/index.md", "x\n");
    repo.write("sdlc/lessons.md", "x\n");
    let only = ["sdlc/knowledge".to_owned()];
    let out = checkpoint::commit(&repo.ctx, "knowledge", "refresh", &repo.path("sdlc/knowledge"), Some(&only)).unwrap();
    assert_eq!(out["message"], "knowledge: refresh — sdlc/knowledge");
    assert_eq!(files_in(&repo), vec!["sdlc/knowledge/index.md"]);
    checkpoint::commit(&repo.ctx, "maintain", "lesson", &repo.path("sdlc/lessons.md"), None).unwrap();
    assert_eq!(files_in(&repo), vec!["sdlc/lessons.md"]);
}

/// A scope with no paths, or with an empty path, is a refusal: a pathspec-less `git status` would commit the whole tree.
#[test]
fn empty_scope_commits_nothing() {
    let repo = on();
    repo.write("src/app.py", "x = 1\n");
    repo.write("sdlc/knowledge/index.md", "x\n");
    let before = subjects(&repo);
    for only in [vec![], vec![String::new()]] {
        let out = checkpoint::commit(&repo.ctx, "knowledge", "refresh", &repo.path("sdlc/knowledge"), Some(&only));
        let reason = out.map(|v| serde_json::Value::Object(v).to_string()).unwrap_or_else(|b| b.verdict["reason"].to_string());
        assert!(reason.contains("no paths"), "{only:?}: {reason}");
        assert_eq!(subjects(&repo), before, "{only:?}");
    }
}

#[test]
fn green_commits_the_step_once_sync_passes() {
    let repo = on();
    repo.accepted_plan();
    repo.commands(&[("test", "test -f src/feat.py")]);
    repo.run(&["build", "red", "first step"]);
    repo.write("src/feat.py", "x\n");
    let out = repo.run(&["build", "green", "first step"]);
    assert_eq!(out["sync"], json!({"ok": true, "unplanned": []}));
    assert_eq!(out["commit"]["committed"], true);
    assert_eq!(out["commit"]["message"], "build(feat): first step");
    assert_eq!(subjects(&repo)[0], "build(feat): first step");
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[test]
fn step_commits_can_be_switched_off() {
    let repo = on();
    repo.accepted_plan();
    repo.toml_config(&[("commands", &[("test", json!("test -f src/feat.py"))]), ("build", &[("commit_steps", json!(false))])]);
    repo.run(&["build", "red", "1"]);
    repo.write("src/feat.py", "x\n");
    assert_eq!(
        repo.run(&["build", "green", "1"])["commit"],
        json!({"ok": true, "committed": false, "skipped": "step commits disabled", "next": "step commits are off: commit the step by hand"})
    );
}

#[test]
fn simplify_commits_its_changes_and_refuses_unplanned_files() {
    let repo = on();
    repo.accepted_plan();
    repo.commands(&[("test", "test -f src/feat.py")]);
    repo.run(&["build", "red", "1"]);
    repo.write("src/feat.py", "x\n");
    repo.run(&["build", "green", "1"]);
    repo.write("rogue.py", "x");
    assert_eq!(repo.run(&["build", "simplify"])["unplanned"], json!(["rogue.py"]));
    std::fs::remove_file(repo.path("rogue.py")).unwrap();
    repo.write("src/feat.py", "simpler\n");
    let out = repo.run(&["build", "simplify"]);
    assert_eq!(out["commit"]["message"], "build(feat): simplify");
    assert_eq!(subjects(&repo)[0], "build(feat): simplify");
}

/// A checkpoint commit runs the project's commit hooks, so it is a long call: they see LONG_TIMEOUT (300 s).
#[test]
fn checkpoint_commits_get_the_long_timeout() {
    let repo = on();
    repo.write(".git/hooks/post-commit", "#!/bin/sh\necho \"${SDLC_CALL_TIMEOUT:-none}\" > \"$(git rev-parse --git-dir)/hook.timeout\"\n");
    std::process::Command::new("chmod").args(["755", repo.path(".git/hooks/post-commit").to_str().unwrap()]).status().unwrap();
    repo.accepted_intent();
    assert_eq!(subjects(&repo)[0], "plan(feat): accept — intent.md (+2 files)");
    assert_eq!(repo.read(".git/hook.timeout").trim(), "300");
}

/// `busy` reads the git dir from `.git` without spawning git (it runs before every checkpoint): it sees a merge with no
/// git on PATH, and a rebase in a linked worktree's own git dir.
#[test]
fn busy_reads_the_git_dir_without_git() {
    let mut repo = on();
    repo.write(".git/MERGE_HEAD", &(repo.git(&["rev-parse", "HEAD"]) + "\n"));
    let empty = repo.path("empty-bin");
    std::fs::create_dir_all(&empty).unwrap();
    repo.ctx.env.set("PATH", empty.to_string_lossy());
    assert!(checkpoint::busy(&repo.ctx), "a merge in progress, found without git");
    std::fs::remove_file(repo.path(".git/MERGE_HEAD")).unwrap();
    assert!(!checkpoint::busy(&repo.ctx));
    let linked = repo.path("linked");
    repo.git(&["worktree", "add", "-q", linked.to_str().unwrap()]);
    let ctx = project::Ctx::new(&linked, repo.ctx.env.clone());
    assert!(!checkpoint::busy(&ctx));
    std::fs::create_dir_all(project::git_dir(&linked).unwrap().join("rebase-merge")).unwrap();
    assert!(checkpoint::busy(&ctx), "the linked worktree's rebase");
    assert!(!checkpoint::busy(&repo.ctx), "the primary is not rebasing");
}

/// A project rooted below the git top level (a nested `.sdlc.toml`) has no `.git` of its own: `busy` walks up to the
/// enclosing repository's git dir, as `git rev-parse --git-dir` did.
#[test]
fn busy_finds_the_git_dir_above_a_nested_root() {
    let mut repo = on();
    repo.write("src/.sdlc.toml", "");
    let empty = repo.path("empty-bin");
    std::fs::create_dir_all(&empty).unwrap();
    repo.ctx.env.set("PATH", empty.to_string_lossy());
    let nested = project::Ctx::new(repo.path("src"), repo.ctx.env.clone());
    assert!(!checkpoint::busy(&nested));
    repo.write(".git/MERGE_HEAD", &(repo.git(&["rev-parse", "HEAD"]) + "\n"));
    assert!(checkpoint::busy(&nested), "the parent repository's merge");
}
