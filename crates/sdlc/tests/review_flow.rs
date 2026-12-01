//! The review flow as mechanics: origin/HEAD made resolvable for the built-in reviews, review.md written from the review
//! workflow's findings, and built-in skill findings merged by the binary.
mod common;

use common::{Repo, sh};

/// No `origin` remote: `test run` points refs/remotes/origin/HEAD at the local base branch, so `git log origin/HEAD...` works.
#[test]
fn test_run_makes_origin_head_resolve_without_a_remote() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.cycle("1");
    repo.build_out();
    repo.commit_all("build");
    let out = repo.run(&["test", "run"]);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["base_ref"], "no origin remote: pointed refs/remotes/origin/HEAD at refs/heads/main");
    assert_eq!(repo.git(&["rev-parse", "origin/HEAD"]), repo.git(&["rev-parse", "main"]));
    assert_eq!(repo.run(&["test", "run"])["base_ref"], "origin/HEAD resolves");
}

/// An `origin` remote without a HEAD ref (a clone made with --no-checkout, or a remote added by hand): `git remote set-head`.
#[test]
fn test_run_sets_the_remote_head_when_origin_has_none() {
    let repo = Repo::new();
    let bare = repo.tmp.path().join("origin.git");
    sh(repo.tmp.path(), &["git", "init", "-q", "--bare", bare.to_str().unwrap()]);
    repo.git(&["remote", "add", "origin", bare.to_str().unwrap()]);
    repo.git(&["push", "-q", "origin", "main"]);
    assert!(std::process::Command::new("git").args(["rev-parse", "--verify", "-q", "origin/HEAD"]).current_dir(&repo.root).status().unwrap().code() != Some(0));
    repo.accepted_plan();
    repo.cycle("1");
    repo.build_out();
    repo.commit_all("build");
    let out = repo.run(&["test", "run"]);
    assert_eq!(out["base_ref"], "set origin/HEAD to origin/main (git remote set-head origin main)", "{out}");
    assert_eq!(repo.git(&["symbolic-ref", "refs/remotes/origin/HEAD"]), "refs/remotes/origin/main");
}

/// The base comes from `[knowledge] pack_base`, and a base branch that does not exist is reported, never invented.
#[test]
fn test_run_reports_a_missing_base_branch() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.cycle("1");
    repo.build_out();
    let conf = repo.read(".sdlc.toml");
    repo.write(".sdlc.toml", &(conf + "\n[knowledge]\npack_base = \"trunk\"\n"));
    repo.commit_all("build");
    let out = repo.run(&["test", "run"]);
    assert_eq!(out["ok"], true, "{out}");
    assert!(out["base_ref"].as_str().unwrap().starts_with("origin/HEAD does not resolve and there is no branch trunk"), "{out}");
}
