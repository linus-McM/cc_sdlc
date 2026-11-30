//! Knowledge refresh at stage boundaries: no post-commit refresh, no self-staleness, no-op refreshes write nothing.
mod common;

use common::{Repo, seed_sources};
use sdlc::knowledge as k;
use serde_json::{Value, json};

const LEGACY_BLOCK: &str = "# sdlc-knowledge-start\n# Rebuilds the code graph and the OKF bundle after each commit. Installed by: sdlc knowledge bootstrap\n\"/old/plugin/bin/sdlc\" hook post-commit >/dev/null 2>&1 &\n# sdlc-knowledge-end\n";

fn subjects(repo: &Repo) -> Vec<String> {
    repo.git(&["log", "--format=%s"]).lines().map(str::to_owned).collect()
}

fn files_in(repo: &Repo, rev: &str) -> Vec<String> {
    repo.git(&["show", "--name-only", "--format=", rev]).split_whitespace().map(str::to_owned).collect()
}

/// Commit whatever the run left uncommitted (the checkpoint may already have committed it all).
fn settle(repo: &Repo, message: &str) {
    if !repo.git(&["status", "--porcelain"]).is_empty() {
        repo.commit_all(message);
    }
}

fn bash(c: &str) -> Value {
    json!({"tool_name": "Bash", "tool_input": {"command": c}})
}

/// Knowledge and checkpoints on, plan accepted, sources seeded, bootstrapped and refreshed, everything committed.
fn committed() -> Repo {
    let mut repo = Repo::new();
    repo.knowledge();
    repo.on("SDLC_CHECKPOINT");
    repo.accepted_plan();
    seed_sources(&repo);
    assert_eq!(repo.run(&["knowledge", "bootstrap"])["ok"], true);
    repo.run(&["knowledge", "refresh"]);
    settle(&repo, "bootstrap output");
    repo
}

#[test]
fn ten_step_build_makes_no_refresh_commit_and_no_staleness_note() {
    let mut repo = Repo::new();
    repo.knowledge();
    repo.on("SDLC_CHECKPOINT");
    repo.accepted_plan();
    repo.write(".git/hooks/post-commit", &format!("#!/bin/sh\n{LEGACY_BLOCK}"));
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert_eq!((out["ok"].clone(), out["removed_post_commit"].clone()), (json!(true), json!(true)), "{out}");
    assert!(!repo.read(".git/hooks/post-commit").contains("sdlc-knowledge-start"));
    settle(&repo, "bootstrap output");
    for n in 1..=10 {
        repo.commands(&[("test", "exit 1")]);
        assert_eq!(repo.run(&["build", "red", &format!("{n}: step")])["ok"], true);
        repo.write("src/feat.py", &format!("def f():\n    return {n}\n"));
        repo.commands(&[("test", "exit 0")]);
        let out = repo.run(&["build", "green", &format!("{n}: step")]);
        assert_eq!(out["commit"]["committed"], true, "{out}");
        assert!(sdlc::hooks::post_bash(&bash("git commit -m step"), &repo.ctx).unwrap().is_none(), "step {n}");
    }
    let subjects = subjects(&repo);
    assert_eq!(subjects.iter().filter(|s| s.starts_with("build(feat): ") && s.ends_with(": step")).count(), 10, "{subjects:?}");
    assert!(!subjects.iter().any(|s| s.starts_with("knowledge: refresh")), "{subjects:?}");
}

#[test]
fn bundle_own_commits_never_make_it_behind() {
    let repo = committed();
    for i in 0..3 {
        repo.write("sdlc/knowledge/log.md", &format!("# log {i}\n"));
        repo.write("sdlc/metrics.jsonl", &format!("{{\"metric\": \"m\", \"value\": {i}.0, \"ts\": \"2026-09-08\"}}\n"));
        repo.write(".sdlc.toml", &format!("# {i}\n"));
        repo.commit_all(&format!("knowledge: refresh {i}"));
    }
    let out = repo.run(&["knowledge", "status"]);
    assert_eq!((out["bundle"]["behind"].clone(), out["graph"]["behind"].clone()), (json!(0), json!(0)), "{out}");
    assert!(k::exempt_paths(&repo.ctx).unwrap().iter().any(|p| p == "sdlc/knowledge/"));
}

#[test]
fn refresh_stays_incremental_across_commits() {
    let repo = committed();
    for i in 0..2 {
        repo.write("src/app/util.py", &format!("def helper():\n    return {i}\n"));
        repo.commit_all(&format!("code {i}"));
    }
    assert_eq!(repo.run(&["knowledge", "status"])["rebuild"], "incremental");
    let out = repo.run(&["knowledge", "refresh"]);
    assert_eq!((out["ok"].clone(), out["rebuild"].clone()), (json!(true), json!("incremental")), "{out}");
}

#[test]
fn noop_refresh_writes_nothing() {
    let repo = committed();
    repo.run(&["knowledge", "refresh"]);
    settle(&repo, "settle");
    let metrics = repo.path(".sdlc/knowledge-metrics.jsonl");
    let rows = std::fs::read_to_string(&metrics).unwrap_or_default();
    assert!(rows.contains("knowledge_nodes"), "knowledge metrics live under .sdlc/");
    assert!(!repo.read("sdlc/metrics.jsonl").contains("knowledge_"), "the maintain metrics file stays the user's");
    let out = repo.run(&["knowledge", "refresh"]);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(repo.git(&["status", "--porcelain"]), "", "a no-op refresh writes nothing tracked");
    assert_eq!(std::fs::read_to_string(&metrics).unwrap_or_default(), rows, "and no metrics rows");
    repo.write("README.md", "y\n");
    repo.commit_all("docs");
    repo.run(&["knowledge", "refresh"]);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    assert_eq!(repo.run(&["knowledge", "status"])["bundle"]["behind"], 0, "a no-op refresh still counts as caught up");
}

#[test]
fn refresh_commit_carries_only_the_bundle() {
    let repo = committed();
    repo.write("sdlc/feat/notes.md", "unrelated\n");
    repo.write("sdlc/lessons.md", &(repo.read("sdlc/lessons.md") + "- 2026-09-09: a new lesson\n"));
    let out = repo.run(&["knowledge", "refresh"]);
    assert_eq!(out["checkpoint"]["committed"], true, "{out}");
    let files = files_in(&repo, "HEAD");
    assert!(!files.is_empty() && files.iter().all(|f| f.starts_with("sdlc/knowledge/")), "{files:?}");
    let pending = repo.git(&["status", "--porcelain"]);
    assert!(pending.contains("sdlc/feat/notes.md") && pending.contains("sdlc/lessons.md"), "{pending}");
}

#[test]
fn boundary_refresh_rides_the_checkpoint_commit() {
    let repo = committed();
    let before = subjects(&repo).len();
    let out = repo.run(&["maintain", "lesson", "rehearse in a worktree"]);
    assert_eq!(out["refresh"]["ok"], true, "{out}");
    assert_eq!(subjects(&repo).len(), before + 1, "one commit: the boundary's");
    let files = files_in(&repo, "HEAD");
    assert!(files.contains(&"sdlc/lessons.md".to_owned()) && files.iter().any(|f| f.starts_with("sdlc/knowledge/lessons/")), "{files:?}");
}

#[test]
fn review_and_record_refresh_into_their_checkpoint_commit() {
    let repo = committed();
    repo.fill("sdlc/feat/plan.md", &[("Proof", "done")]);
    repo.write("sdlc/feat/test-report.json", "{\"ok\": true, \"passed\": [\"test\"]}");
    repo.write("sdlc/feat/review.md", common::REVIEW_OK);
    for (n, argv) in [["test", "review", ""], ["deploy", "record", "dev"]].iter().enumerate() {
        let lessons = repo.read("sdlc/lessons.md");
        repo.write("sdlc/lessons.md", &format!("{lessons}- 2026-09-0{n}: lesson before {}\n", argv[0]));
        let argv: Vec<&str> = argv.iter().copied().filter(|a| !a.is_empty()).collect();
        let out = repo.run(&argv);
        assert_eq!((out["ok"].clone(), out["refresh"]["ok"].clone()), (json!(true), json!(true)), "{argv:?}: {out}");
        assert_eq!(out["checkpoint"]["committed"], true, "{argv:?}: {out}");
        let files = files_in(&repo, "HEAD");
        assert!(files.iter().any(|f| f.starts_with("sdlc/knowledge/lessons/")), "{argv:?}: {files:?}");
    }
}

#[test]
fn accept_refreshes_once() {
    let mut repo = Repo::new();
    repo.knowledge();
    repo.on("SDLC_CHECKPOINT");
    repo.accepted_intent();
    assert_eq!(repo.run(&["knowledge", "bootstrap"])["ok"], true);
    settle(&repo, "bootstrap output");
    repo.run(&["design", "new"]);
    repo.fill("sdlc/feat/spec.md", common::SPEC_BODY);
    let before = subjects(&repo).len();
    let out = repo.run(&["design", "accept"]);
    assert!(out["ok"] == true && out["knowledge"]["ok"] == true && out.get("refresh").is_none(), "{out}");
    assert_eq!(subjects(&repo).len(), before + 1);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[test]
fn post_commit_hook_is_a_no_op_that_removes_the_old_block() {
    let repo = committed();
    repo.write(".git/hooks/post-commit", &format!("#!/bin/sh\necho mine\n{LEGACY_BLOCK}"));
    repo.write("src/a.py", "def a():\n    return 1\n");
    repo.commit_all("code");
    let before = subjects(&repo);
    k::post_commit(&repo.ctx).unwrap();
    assert_eq!(subjects(&repo), before, "no refresh commit");
    assert_eq!(repo.read(".git/hooks/post-commit"), "#!/bin/sh\necho mine\n");
}

#[test]
fn unhook_honours_global_hooks_path() {
    let mut repo = Repo::new();
    repo.knowledge();
    let hooks = repo.tmp.path().join("global-hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    std::fs::write(hooks.join("post-commit"), format!("#!/bin/sh\n{LEGACY_BLOCK}")).unwrap();
    let global = repo.tmp.path().join("gitconfig");
    std::fs::write(&global, format!("[core]\n\thooksPath = {}\n", hooks.display())).unwrap();
    repo.ctx.env.set("GIT_CONFIG_GLOBAL", global.to_string_lossy());
    assert_eq!(k::hooks_dir(&repo.ctx).canonicalize().unwrap(), hooks.canonicalize().unwrap());
    let out = repo.run(&["knowledge", "unhook"]);
    assert_eq!(out["removed"], true, "{out}");
    assert_eq!(std::fs::read_to_string(hooks.join("post-commit")).unwrap(), "#!/bin/sh\n");
}

#[test]
fn refresh_takes_an_exclusive_lock() {
    let repo = committed();
    let lock = repo.path(".git/sdlc/refresh.lock");
    repo.write(".git/sdlc/refresh.lock", "12345\n");
    let out = repo.run(&["knowledge", "refresh"]);
    assert!(out["ok"] == false && out["reason"].as_str().unwrap().contains("refresh.lock"), "{out}");
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::options().write(true).open(&lock).unwrap().set_modified(old).unwrap();
    assert_eq!(repo.run(&["knowledge", "refresh"])["ok"], true, "a stale lock is taken over");
    assert!(!lock.exists(), "the lock is released");
}

#[test]
fn graph_is_built_from_head_not_the_working_tree() {
    let repo = Repo::new();
    repo.commit_files("code", &[("src/a.py", "def committed():\n    return 1\n")]);
    repo.write("src/a.py", "def uncommitted():\n    return 2\n");
    sdlc::graph::write(&repo.ctx, &[]).unwrap();
    let text = repo.read(".sdlc/graph.json");
    assert!(text.contains("committed") && !text.contains("uncommitted"), "{text}");
    assert_eq!(sdlc::graph::built_at(&text), Some(repo.head()));
}
