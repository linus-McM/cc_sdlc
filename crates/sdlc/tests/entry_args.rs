//! Stage entry verdicts carry `workflow.args` ready to pass: the slug, the review base, and the facts and pack paths the
//! binary built (each left out, silently, when its tool is off or missing or the stage's seeds hold no code).
mod common;

use common::{INTENT_BODY, PLAN_BODY, Repo, SOURCES};
use serde_json::json;

#[test]
fn entry_args_carry_the_slug_and_base_without_tools() {
    let repo = Repo::new();
    let out = repo.run(&["plan", "new", "Feat"]);
    assert_eq!(out["workflow"]["args"], json!({"slug": "feat", "base": "main"}), "{out}");
    repo.write(".sdlc.toml", &(repo.read(".sdlc.toml").replace("pack_base = \"main\"", "pack_base = \"trunk\"")));
    repo.fill("sdlc/feat/intent.md", INTENT_BODY);
    assert_eq!(repo.run(&["plan", "accept"])["ok"], true);
    let out = repo.run(&["design", "new"]);
    assert_eq!(out["workflow"]["args"], json!({"slug": "feat", "base": "trunk"}), "{out}");
}

#[test]
fn test_run_entry_args_name_the_feature() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.cycle("1");
    repo.build_out();
    repo.commit_all("build");
    let out = repo.run(&["test", "run"]);
    assert_eq!(out["workflow"]["args"], json!({"slug": "feat", "base": "main"}), "{out}");
}

/// maintain has no feature of its own: the args name the last released feature, and none when nothing was released.
#[test]
fn maintain_entry_args_name_the_last_released_feature() {
    let repo = Repo::new();
    repo.write("sdlc/metrics.jsonl", "{\"metric\": \"m\", \"value\": 1}\n");
    assert_eq!(repo.run(&["maintain", "watch"])["workflow"]["args"], json!({"base": "main"}));
    repo.write("sdlc/shipped/intent.md", "# Intent: shipped\n");
    repo.write("sdlc/shipped/deploy.json", &json!({"deployments": [{"env": "production", "ts": "2026-11-01", "sha": "abc"}]}).to_string());
    assert_eq!(repo.run(&["maintain", "watch"])["workflow"]["args"], json!({"slug": "shipped", "base": "main"}));
}

/// With Repomix (faked), the test entry builds the branch-diff pack and passes its path.
#[test]
fn test_entry_args_carry_the_pack() {
    let mut repo = Repo::new();
    repo.accepted_plan();
    repo.packs();
    repo.write(".git/info/exclude", ".sdlc/\n");
    repo.commit_files("sources", SOURCES);
    repo.git(&["checkout", "-qb", "feat"]);
    repo.commit_files("change", &[("src/web/api.py", "a = 2\n")]);
    repo.place_graph();
    let args = sdlc::cli::workflow_args(&repo.ctx, "test", Some("feat")).unwrap();
    assert!(args["pack"].as_str().is_some_and(|p| p.ends_with(".xml")), "{args:?}");
    assert_eq!((args["slug"].clone(), args["base"].clone()), (json!("feat"), json!("main")));
    assert!(args.get("facts").is_none(), "gortex is off: no facts");
    // build's seeds are plan.md's files; with none committed there is nothing to pack, and that is silent.
    let empty = Repo::new();
    assert!(sdlc::cli::workflow_args(&empty.ctx, "build", None).unwrap().get("pack").is_none());
}

/// The plan critic runs on the filled plan, so a passing `build check` carries the build workflow and its args too.
#[test]
fn build_check_carries_the_plan_critic_and_its_args() {
    let mut repo = Repo::new();
    repo.on("SDLC_WORKFLOWS");
    repo.accepted_spec();
    repo.run(&["build", "new"]);
    repo.fill("sdlc/feat/plan.md", PLAN_BODY);
    let out = repo.run(&["build", "check"]);
    assert_eq!(out["workflow"]["name"], "sdlc:plan-critic", "{out}");
    assert_eq!(out["workflow"]["args"], json!({"slug": "feat", "base": "main"}));
    assert!(repo.run(&["design", "check"]).get("workflow").is_none());
}

/// With Gortex (faked) tracking the repo, the build and test entries write the stage's facts and pass their path.
#[test]
fn entry_args_carry_the_facts_with_gortex() {
    let mut repo = Repo::new();
    repo.gortex();
    repo.accepted_plan();
    repo.commit_files("feat", &[("src/feat.py", "def f():\n    return 1\n")]);
    assert_eq!(repo.run(&["knowledge", "bootstrap"])["ok"], true);
    for stage in ["build", "test"] {
        let args = sdlc::cli::workflow_args(&repo.ctx, stage, Some("feat")).unwrap();
        assert!(args["facts"].as_str().is_some_and(|p| p.ends_with(&format!(".sdlc/facts/feat/{stage}.json"))), "{stage}: {args:?}");
    }
}

/// One unreadable deploy.json does not stop maintain watch: the last released feature is best-effort metadata.
#[test]
fn maintain_watch_survives_a_malformed_deploy_json() {
    let repo = Repo::new();
    repo.write("sdlc/metrics.jsonl", "{\"metric\": \"m\", \"value\": 1}\n");
    repo.write("sdlc/shipped/intent.md", "# Intent: shipped\n");
    repo.write("sdlc/shipped/deploy.json", &json!({"deployments": [{"env": "production", "ts": "2026-11-01", "sha": "abc"}]}).to_string());
    repo.write("sdlc/broken/intent.md", "# Intent: broken\n");
    repo.write("sdlc/broken/deploy.json", "{not json");
    let out = repo.run(&["maintain", "watch"]);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["slug"], "shipped", "{out}");
}

/// With the build workflow off, a passing `build check` builds no facts or pack: the args would only be thrown away.
#[test]
fn build_check_builds_no_args_when_the_plan_critic_is_off() {
    let mut repo = Repo::new();
    repo.gortex();
    repo.accepted_spec();
    assert_eq!(repo.run(&["knowledge", "bootstrap"])["ok"], true);
    repo.run(&["build", "new"]);
    repo.fill("sdlc/feat/plan.md", PLAN_BODY);
    let facts = repo.path(".sdlc/facts/feat/build.json");
    let _ = std::fs::remove_file(&facts);
    let out = repo.run(&["build", "check"]);
    assert_eq!(out["ok"], true, "{out}");
    assert!(out.get("workflow").is_none(), "{out}");
    assert!(!facts.exists(), "build check wrote facts for a workflow that does not run");
}
