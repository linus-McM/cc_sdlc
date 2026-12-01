mod common;

use common::{REVIEW_OK, Repo};
use sdlc::cli;
use sdlc::project::Ctx;
use serde_json::{Value, json};

/// Feature with a green TDD cycle, passing test-report and review.md.
fn tested() -> Repo {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.toml_config(&[("commands", &[("test", json!("exit 1"))]), ("deploy", &[("rollback", json!("echo rolled-back"))])]);
    repo.run(&["build", "red", "1"]);
    repo.toml_config(&[("commands", &[("test", json!("exit 0"))]), ("deploy", &[("rollback", json!("echo rolled-back"))])]);
    repo.run(&["build", "green", "1"]);
    repo.build_out();
    assert_eq!(repo.run(&["test", "run"])["ok"], true);
    repo.write("sdlc/feat/review.md", REVIEW_OK);
    assert_eq!(repo.run(&["test", "review"])["ok"], true);
    repo
}

#[test]
fn deploy_check_blocks_without_test_report() {
    let repo = Repo::new();
    repo.accepted_plan();
    let out = repo.run(&["deploy", "check", "dev"]);
    assert_eq!(out["ok"], false);
    assert_eq!(out["reasons"], json!(["test-report.json missing; run `test run`", "review.md missing or incomplete; run `test review`"]));
    assert_eq!(out["decision"], "blocked");
}

#[test]
fn deploy_check_dev_is_free() {
    let repo = tested();
    assert_eq!(repo.run(&["deploy", "check", "dev"]), json!({"ok": true, "env": "dev", "tier": "free", "decision": "allow", "stage": "deploy"}));
}

#[test]
fn deploy_check_staging_asks() {
    let repo = tested();
    assert_eq!(repo.run(&["deploy", "check", "staging"])["decision"], "ask");
}

#[test]
fn deploy_check_production_gate() {
    let mut repo = tested();
    repo.ctx.env.set("RELEASE_APPROVAL", "rm");
    let out = repo.run(&["deploy", "check", "production"]);
    assert_eq!(out["decision"], "blocked");
    assert_eq!(out["reasons"], json!(["rollback not rehearsed; run `deploy rehearse` in staging first"]));
    assert_eq!(repo.run(&["deploy", "rehearse"])["ok"], true);
    let out = repo.run(&["deploy", "check", "production"]);
    assert_eq!((out["ok"].clone(), out["tier"].clone(), out["decision"].clone()), (json!(true), json!("gate"), json!("ask")));
    assert!(out.get("approver").is_none());
}

#[test]
fn deploy_check_blocks_on_an_open_important_finding() {
    let repo = tested();
    let review = repo.read("sdlc/feat/review.md").replace("## Security\n- none", "## Security\n- Important: token logged (src/feat.py:1)");
    repo.write("sdlc/feat/review.md", &review);
    let out = repo.run(&["deploy", "check", "dev"]);
    assert!(out["reason"].as_str().unwrap().contains("open Important findings"));
    assert_eq!(repo.run(&["status"])["next"], "/sdlc:test");
}

#[test]
fn deploy_rehearse_records_rollback() {
    let repo = tested();
    let out = repo.run(&["deploy", "rehearse"]);
    assert_eq!(out["ok"], true);
    assert_eq!(out["tail"], "rolled-back");
    assert_eq!(repo.json("sdlc/feat/deploy.json")["rollback"]["exit"], 0);
}

#[test]
fn deploy_rehearse_runs_in_throwaway_worktree() {
    let repo = tested();
    repo.toml_config(&[("commands", &[("test", json!("exit 0"))]), ("deploy", &[("rollback", json!("git revert --no-edit HEAD"))])]);
    let (head, status) = (repo.git(&["rev-parse", "HEAD"]), repo.git(&["status", "--porcelain"]));
    let out = repo.run(&["deploy", "rehearse"]);
    assert_eq!(out["exit"], 0, "{out}");
    assert!(out["tail"].as_str().unwrap().contains("Revert"));
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(repo.git(&["status", "--porcelain"]), status);
    assert_eq!(repo.git(&["worktree", "list"]).lines().count(), 1);
}

#[test]
fn deploy_rehearse_needs_git() {
    let repo = tested();
    std::fs::remove_dir_all(repo.path(".git")).unwrap();
    let out = repo.run(&["deploy", "rehearse"]);
    assert_eq!(out["ok"], false);
    assert!(out["reason"].as_str().unwrap().contains("not a git repository"), "{out}");
}

#[test]
fn deploy_rehearse_reports_leftover_worktree() {
    let repo = tested();
    repo.toml_config(&[("commands", &[("test", json!("exit 0"))]), ("deploy", &[("rollback", json!("echo rolled-back; git worktree lock \"$(pwd)\""))])]);
    let out = repo.run(&["deploy", "rehearse"]);
    assert_eq!(out["ok"], false);
    let reason = out["reason"].as_str().unwrap();
    assert!(reason.contains("locked") && reason.contains("git worktree prune"), "{reason}");
    let rollback = &repo.json("sdlc/feat/deploy.json")["rollback"];
    assert_eq!(rollback["exit"], 0);
    assert!(rollback["leftover"].as_str().unwrap().contains("git worktree prune"));
}

#[test]
fn deploy_rehearse_runs_at_project_path() {
    let repo = tested();
    repo.toml_config(&[("commands", &[("test", json!("exit 0"))]), ("deploy", &[("rollback", json!("pwd"))])]);
    std::fs::create_dir_all(repo.path("app")).unwrap();
    for name in [".sdlc.toml", "sdlc"] {
        std::fs::rename(repo.path(name), repo.path(&format!("app/{name}"))).unwrap();
    }
    repo.git(&["add", "-A"]);
    let app = Ctx::new(repo.path("app"), repo.ctx.env.clone());
    let out = Value::Object(cli::main(&["deploy", "rehearse"], &app).unwrap());
    assert_eq!(out["ok"], false);
    assert_eq!(out["reason"], "project path app/ does not exist at HEAD; commit it before rehearsing");
    assert_eq!(repo.git(&["worktree", "list"]).lines().count(), 1);
    repo.git(&["commit", "-qm", "move project under app/"]);
    let out = Value::Object(cli::main(&["deploy", "rehearse"], &app).unwrap());
    assert_eq!(out["ok"], true, "{out}");
    assert!(out["tail"].as_str().unwrap().ends_with("/app"), "{out}");
}

#[test]
fn deploy_rehearse_fails_when_no_rollback_configured() {
    let repo = tested();
    repo.commands(&[("test", "exit 0")]);
    assert_eq!(repo.run(&["deploy", "rehearse"])["reason"], "no rollback command in .sdlc.toml deploy.rollback");
}

#[test]
fn deploy_record_appends_history() {
    let repo = tested();
    repo.run(&["deploy", "rehearse"]);
    let out = repo.run(&["deploy", "record", "production"]);
    assert_eq!(out["ok"], true);
    assert_eq!(out["next"], "/sdlc:maintain");
    let history = &repo.json("sdlc/feat/deploy.json")["deployments"];
    assert_eq!(history[0].as_object().unwrap().keys().collect::<Vec<_>>(), vec!["env", "ts", "sha"]);
    assert_eq!(history[0]["env"], "production");
    assert_eq!(history[0]["sha"].as_str().unwrap().len(), 40);
    assert_eq!(repo.run(&["deploy", "record", "dev"])["next"], "deploy to the next environment");
}

#[test]
fn deploy_pr_writes_body_from_artifacts() {
    let repo = tested();
    let out = repo.run(&["deploy", "pr"]);
    assert!(out["path"].as_str().unwrap().ends_with("pr-body.md"));
    assert!(out["next"].as_str().unwrap().starts_with("gh pr create --body-file "));
    assert_eq!(out["workflow"]["name"], "sdlc:release-readiness");
    let body = repo.read("sdlc/feat/pr-body.md");
    for token in [
        "## Feat\n\n### Why\np\n",
        "intent.md",
        "spec.md",
        "plan.md",
        "test-report: passed, tdd cycles: 1",
        "Important: 0, Nit: 0",
        "### Deviations from the approved plan\n- none",
        "### Knowledge\nknowledge layer off",
        "### Documents\n- none",
    ] {
        assert!(body.contains(token), "{token} not in {body}");
    }
    let plan = repo.read("sdlc/feat/plan.md").replace("- tests/test_feat.py (new)\n", "");
    repo.write("sdlc/feat/plan.md", &plan);
    repo.run(&["deploy", "pr"]);
    assert!(repo.read("sdlc/feat/pr-body.md").contains("- files removed: tests/test_feat.py"));
}

#[test]
fn deploy_unknown_env_rejected() {
    let repo = tested();
    assert_eq!(repo.run(&["deploy", "check", "moon"])["reason"], "unknown environment 'moon'; known: ['dev', 'production', 'staging']");
}

#[test]
fn deploy_and_maintain_are_boundaries() {
    let mut repo = Repo::new();
    repo.on("SDLC_CHECKPOINT");
    repo.accepted_plan();
    repo.tested();
    repo.write("sdlc/feat/review.md", REVIEW_OK);
    assert_eq!(repo.run(&["test", "review"])["ok"], true);
    repo.write("sdlc/feat/notes.md", "n\n");
    assert_eq!(repo.run(&["deploy", "record", "dev"])["ok"], true);
    let subject = |r: &Repo| r.git(&["log", "-1", "--format=%s"]);
    assert_eq!(subject(&repo), "deploy(feat): record dev — deploy.json (+2 files)");
    let out = repo.run(&["maintain", "lesson", "cache bug"]);
    assert!(out.get("handover").is_none());
    assert_eq!(subject(&repo), "maintain: lesson — lessons.md");
}

#[test]
fn templates_and_config_carry_evals_and_no_knowledge_bands() {
    let plugin = common::plugin_dir();
    let read = |p: &std::path::Path| std::fs::read_to_string(p).unwrap();
    let bands: toml::Table = read(&plugin.join("templates/bands.toml")).parse().unwrap();
    let metrics = bands["metrics"].as_table().unwrap();
    assert!(metrics.keys().all(|k| !k.starts_with("knowledge_")), "knowledge readings live in .sdlc/, which maintain never reads: {metrics:?}");
    let evals: Value = serde_json::from_str(&read(&plugin.join("templates/evals/knowledge-questions.json"))).unwrap();
    assert_eq!(evals["questions"].as_array().unwrap().len(), 5);
    let repo = plugin.parent().unwrap();
    let ignored = read(&repo.join(".gitignore"));
    assert!(ignored.lines().any(|l| l == ".sdlc/"));
    let conf: toml::Table = read(&repo.join(".sdlc.toml")).parse().unwrap();
    let package_only = ignored.lines().any(|l| l == "/sdlc/");
    assert_eq!(conf["knowledge"]["enabled"].as_bool(), Some(!package_only));
    assert!(conf["commands"]["build"].as_str().unwrap().starts_with("claude plugin validate --strict plugin"));
    let version: Value = serde_json::from_str(&read(&plugin.join(".claude-plugin/plugin.json"))).unwrap();
    let market: Value = serde_json::from_str(&read(&repo.join(".claude-plugin/marketplace.json"))).unwrap();
    assert_eq!(market["plugins"][0]["version"], version["version"]);
    assert_eq!(
        market["plugins"][0]["source"],
        json!({"source": "git-subdir", "url": "https://github.com/linus-McM/cc_sdlc.git", "path": "plugin", "ref": "main"})
    );
}

/// The rehearsal's `git worktree add` is a full checkout that runs the project's checkout hooks: a long call (300 s).
#[test]
fn deploy_rehearse_checkout_gets_the_long_timeout() {
    let repo = tested();
    repo.write(".git/hooks/post-checkout", "#!/bin/sh\necho \"${SDLC_CALL_TIMEOUT:-none}\" > \"$(git rev-parse --git-common-dir)/hook.timeout\"\n");
    std::process::Command::new("chmod").args(["755", repo.path(".git/hooks/post-checkout").to_str().unwrap()]).status().unwrap();
    assert_eq!(repo.run(&["deploy", "rehearse"])["ok"], true);
    assert_eq!(repo.read(".git/hook.timeout").trim(), "300");
}
