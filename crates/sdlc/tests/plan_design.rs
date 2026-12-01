mod common;

use common::{INTENT_BODY, REVIEW_OK, Repo, SPEC_BODY};
use sdlc::cli;
use sdlc::project::{self, Ctx, Env};
use serde_json::json;
use std::path::Path;

#[test]
fn config_defaults_merge_toml() {
    let repo = Repo::new();
    repo.write(".sdlc.toml", "[commands]\ntest = \"x\"\n[deploy.environments]\nqa = \"free\"\n");
    let conf = project::config(&repo.ctx).unwrap();
    assert_eq!(conf["commands"]["test"], "x");
    assert_eq!(conf["commands"]["lint"], "");
    assert_eq!(conf["deploy"]["environments"], json!({"dev": "free", "staging": "ask", "production": "gate", "qa": "free"}));
    assert_eq!(conf["knowledge"]["pack_stage_tokens"]["plan"], 20000);
    assert_eq!(conf["workflows"]["run"]["build"], true);
}

/// One line, Python's separators, and since verdicts are read by Claude rather than diffed, no ASCII escaping (files on
/// disk keep `ensure_ascii`).
#[test]
fn verdict_is_one_json_line() {
    let verdict = project::verdict(json!({"ok": true, "reason": "caf\u{e9} \u{1f600} \u{2014}", "n": [1, 2], "o": {}}));
    assert_eq!(cli::render(&verdict, false), "{\"ok\": true, \"reason\": \"caf\u{e9} \u{1f600} \u{2014}\", \"n\": [1, 2], \"o\": {}}");
    assert_eq!(sdlc::pyjson::dumps(&json!("\u{2014}")), r#""\u2014""#, "files stay ensure_ascii");
    let repo = Repo::new();
    let printed = cli::render(&cli::main(&["build", "sync"], &repo.ctx).unwrap(), false);
    assert!(!printed.contains('\n'), "{printed}");
}

/// A passing verdict drops what Claude does not need (command tails, plan sync's file lists); a failing one, or --verbose,
/// keeps everything.
#[test]
fn passing_verdicts_print_compact() {
    let full = project::verdict(json!({
        "ok": true,
        "tail": "300 lines",
        "results": [{"name": "test", "exit": 0, "tail": "ok"}],
        "sync": {"ok": true, "unplanned": [], "planned": ["a.py"]},
        "commit": {"ok": false, "reason": "git commit failed", "tail": "hook output"},
        "next": "x"
    }));
    let compact: serde_json::Value = serde_json::from_str(&cli::render(&full, false)).unwrap();
    assert_eq!(
        compact,
        json!({"ok": true, "results": [{"name": "test", "exit": 0}], "sync": {"ok": true}, "commit": {"ok": false, "reason": "git commit failed", "tail": "hook output"}, "next": "x"})
    );
    let verbose: serde_json::Value = serde_json::from_str(&cli::render(&full, true)).unwrap();
    assert_eq!(verbose, serde_json::Value::Object(full.clone()));
    let mut failed = full.clone();
    failed.insert("ok".into(), false.into());
    let kept: serde_json::Value = serde_json::from_str(&cli::render(&failed, false)).unwrap();
    assert_eq!(kept, serde_json::Value::Object(failed));
    assert!(cli::parse(&["build", "sync", "--verbose"]).unwrap().verbose);
}

/// Text Claude reads says what a missing value is, not Python's None/True.
#[test]
fn messages_carry_no_python_literals() {
    let mut repo = Repo::new();
    repo.on("SDLC_DOCS");
    repo.enable("docs", "enabled");
    for argv in [&["workflows", "gate"][..], &["knowledge", "facts"], &["docs", "check"]] {
        let reason = repo.run(argv)["reason"].as_str().unwrap_or("").to_owned();
        assert!(!reason.contains("None") && reason.contains("no stage given"), "{argv:?}: {reason}");
    }
}

#[test]
fn blocked_only_caught_in_main() {
    let repo = Repo::new();
    let verdict = repo.run(&["build", "sync"]);
    assert_eq!(verdict, json!({"ok": false, "reason": "no feature found; run /sdlc:plan new first", "stage": "build"}));
    let side = project::attempt(|| project::fail_with("nope", json!({"extra": 1})));
    assert_eq!(serde_json::Value::Object(side), json!({"ok": false, "reason": "nope", "extra": 1}));
}

#[test]
fn plugin_root_from_env_and_exe() {
    let mut env = Env::default();
    env.set("CLAUDE_PLUGIN_ROOT", "/opt/plugin");
    assert_eq!(Ctx::new("/r", env).plugin_root(), Path::new("/opt/plugin"));
    assert_eq!(project::plugin_root_of(Path::new("/cache/sdlc/1.0.0/bin/sdlc")), Path::new("/cache/sdlc/1.0.0"));
}

#[test]
fn plan_new_creates_intent_from_template() {
    let repo = Repo::new();
    let out = repo.run(&["plan", "new", "Claims status self-service"]);
    assert_eq!(out["ok"], true);
    assert_eq!(out["slug"], "claims-status-self-service");
    let text = repo.read("sdlc/claims-status-self-service/intent.md");
    assert!(text.starts_with("# Intent: Claims status self-service"));
    for h in ["Problem", "Proposed outcome", "Affected users and systems", "Constraints", "Open questions"] {
        assert!(text.contains(&format!("## {h}")), "{h}");
    }
    assert!(text.contains("Author: t. Status: draft."));
    assert!(repo.path(".sdlc.toml").exists());
    assert_eq!(out["knowledge"], json!({"ok": true, "skipped": "knowledge disabled"}));
    assert_eq!(
        out["workflow"],
        json!({"name": "sdlc:intent-scout", "run": false, "reason": "workflows are off", "args": {"slug": "claims-status-self-service", "base": "main"}})
    );
}

#[test]
fn plan_new_refuses_duplicate() {
    let repo = Repo::new();
    repo.run(&["plan", "new", "Dup"]);
    // An untouched template is rewritten (WP3 G6); a filled intent.md is what a duplicate refuses.
    repo.fill("sdlc/dup/intent.md", INTENT_BODY);
    let out = repo.run(&["plan", "new", "Dup"]);
    assert_eq!(out["ok"], false);
    assert_eq!(out["slug"], "dup");
    assert!(out["reason"].as_str().unwrap().ends_with("sdlc/dup/intent.md already exists"), "{out}");
    assert_eq!(repo.run(&["plan", "new"])["reason"], "plan new needs a title");
}

#[test]
fn plan_check_fails_on_placeholders_then_passes() {
    let repo = Repo::new();
    repo.run(&["plan", "new", "Feat"]);
    let out = repo.run(&["plan", "check"]);
    assert_eq!(out["ok"], false);
    assert_eq!(
        out["problems"],
        json!([
            "unfilled section: Problem",
            "unfilled section: Proposed outcome",
            "unfilled section: Affected users and systems",
            "unfilled section: Constraints",
            "unfilled section: Open questions"
        ])
    );
    assert_eq!(out["reason"], out["problems"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect::<Vec<_>>().join("; "));
    repo.fill("sdlc/feat/intent.md", INTENT_BODY);
    assert_eq!(repo.run(&["plan", "check"])["ok"], true);
}

#[test]
fn plan_accept_requires_valid_intent_and_sets_status() {
    let repo = Repo::new();
    repo.run(&["plan", "new", "Feat"]);
    assert_eq!(repo.run(&["plan", "accept"])["ok"], false);
    repo.fill("sdlc/feat/intent.md", INTENT_BODY);
    let out = repo.run(&["plan", "accept"]);
    assert_eq!(out["ok"], true);
    assert_eq!(out["next"], "/sdlc:design");
    assert_eq!(out["status"], "accepted");
    assert_eq!(out["pack"], json!({"ok": true, "skipped": "knowledge disabled"}));
    assert_eq!(
        out["checkpoint"],
        json!({"ok": true, "committed": false, "skipped": "checkpoints disabled", "next": "checkpoints are off: commit the stage's output by hand (git add sdlc/ .sdlc.toml, then git commit)"})
    );
    assert_eq!(out["handover"], "sdlc/feat/HANDOVER.md");
    assert!(repo.read("sdlc/feat/intent.md").contains("Status: accepted"));
}

#[test]
fn design_gate_blocks_until_intent_accepted() {
    let repo = Repo::new();
    repo.accepted_intent();
    assert_eq!(repo.run(&["design", "new"])["ok"], true);
    let spec = repo.read("sdlc/feat/spec.md");
    for h in ["Requirements", "Design", "Concerns", "Open questions", "Proof"] {
        assert!(spec.contains(&format!("## {h}")), "{h}");
    }
    assert!(spec.starts_with("# Spec: Feat\nFrom: intent.md ("));
}

#[test]
fn design_new_blocked_without_accepted_intent() {
    let repo = Repo::new();
    repo.run(&["plan", "new", "Feat"]);
    let out = repo.run(&["design", "new"]);
    assert_eq!(out["ok"], false);
    assert_eq!(out["reason"], "intent.md is not accepted; run `sdlc plan accept` before this stage");
}

#[test]
fn design_accept_flow() {
    let repo = Repo::new();
    repo.accepted_intent();
    repo.run(&["design", "new"]);
    assert_eq!(repo.run(&["design", "accept"])["ok"], false);
    repo.fill(
        "sdlc/feat/spec.md",
        &[("Requirements", "r"), ("Design", "d"), ("Concerns", "none"), ("Open questions", "none"), ("Proof", "tests/test_feat.py")],
    );
    let out = repo.run(&["design", "accept"]);
    assert_eq!(out["ok"], false);
    assert_eq!(out["reason"], "Requirements must be a numbered list (`1. ...`): plan.md and review.md cite each one as R1, R2, ...");
    repo.fill("sdlc/feat/spec.md", &[("Requirements", "1. r\n2. another")]);
    let out = repo.run(&["design", "accept"]);
    assert_eq!(out["ok"], true);
    assert_eq!(out["next"], "/sdlc:build");
    assert!(out.get("pack").is_none(), "design is not a pack-gated stage");
}

#[test]
fn build_check_traces_requirements_to_steps() {
    let repo = Repo::new();
    repo.accepted_spec();
    repo.fill("sdlc/feat/spec.md", &[("Requirements", "1. r\n2. s")]);
    repo.run(&["build", "new"]);
    repo.fill("sdlc/feat/plan.md", &[("Files that change", "- a.py"), ("Order of work", "do it (R1)"), ("Risks", "none"), ("Proof", "p")]);
    let out = repo.run(&["build", "check"]);
    assert_eq!(
        out["problems"],
        json!([
            "Order of work must be numbered steps (`1. ...`): `build red|green <n>` records each one",
            "no Order of work step delivers R2; cite each spec.md requirement in the step that builds it"
        ])
    );
    repo.fill("sdlc/feat/plan.md", &[("Order of work", "1. do it (R1, R2, R7)")]);
    assert_eq!(repo.run(&["build", "check"])["problems"], json!(["Order of work cites R7, which spec.md does not define"]));
    repo.fill("sdlc/feat/plan.md", &[("Order of work", "1. do it (R1, R2)")]);
    let out = repo.run(&["build", "accept"]);
    assert_eq!(out["approved"]["files"], 1);
    assert_eq!(out["approved"]["steps"], 1);
    assert_eq!(out["next"], "sdlc build resume", "the approval leads into the build, not past it (WP3)");
    let approved: serde_json::Value = serde_json::from_str(&repo.read("sdlc/feat/approved.json")).unwrap();
    assert_eq!(approved["files"], json!(["a.py"]));
    assert_eq!(approved["steps"], json!({"1": "do it (R1, R2)"}));
    assert_eq!(approved["base"], repo.git(&["rev-parse", "HEAD"]));
}

#[test]
fn status_reports_stage_progress() {
    let repo = Repo::new();
    repo.accepted_intent();
    let out = repo.run(&["status"]);
    assert_eq!(out["slug"], "feat");
    assert_eq!(out["artifacts"]["intent.md"], "accepted");
    assert_eq!(out["artifacts"]["spec.md"], "missing");
    assert_eq!(out["artifacts"]["review.md"], "missing");
    assert_eq!(out["next"], "/sdlc:design");
}

#[test]
fn status_next_points_at_first_unaccepted_stage() {
    let repo = Repo::new();
    repo.accepted_intent();
    assert_eq!(repo.run(&["status"])["next"], "/sdlc:design");
    repo.run(&["design", "new"]);
    let out = repo.run(&["status"]);
    assert_eq!(out["next"], "/sdlc:design");
    assert_eq!(out["artifacts"]["spec.md"], "draft");
}

#[test]
fn status_next_before_any_acceptance() {
    let repo = Repo::new();
    repo.run(&["plan", "new", "Feat"]);
    assert_eq!(repo.run(&["status"])["next"], "/sdlc:plan");
}

#[test]
fn status_next_after_spec() {
    let repo = Repo::new();
    repo.accepted_spec();
    assert_eq!(repo.run(&["status"])["next"], "/sdlc:build");
}

#[test]
fn artifacts_carry_no_risk_field() {
    let repo = Repo::new();
    repo.accepted_spec();
    repo.run(&["build", "new"]);
    for name in ["intent.md", "spec.md", "plan.md"] {
        assert!(!repo.read(&format!("sdlc/feat/{name}")).contains("Risk:"), "{name}");
    }
    repo.fill("sdlc/feat/intent.md", &[("Problem", "Users re-enter payment details after every schema migration")]);
    let out = repo.run(&["plan", "check"]);
    assert_eq!(out["ok"], true);
    assert!(out.get("risk_hint").is_none() && out.get("risk").is_none());
}

#[test]
fn every_python_command_is_dispatched() {
    let pairs: &[&[&str]] = &[
        &["plan", "new", "T"],
        &["plan", "check"],
        &["plan", "accept"],
        &["design", "new"],
        &["design", "check"],
        &["design", "accept"],
        &["build", "new"],
        &["build", "check"],
        &["build", "accept"],
        &["build", "red", "1"],
        &["build", "green", "1"],
        &["build", "resume"],
        &["build", "sync"],
        &["build", "simplify"],
        &["build", "fix", "on"],
        &["test", "run"],
        &["test", "review"],
        &["test", "merge", "code-review", "--from", "-"],
        &["plan", "files", "add", "a.py", "b.py"],
        &["build", "amend", "--step", "1", "--text", "x"],
        &["test", "evals"],
        &["deploy", "check", "dev"],
        &["deploy", "rehearse"],
        &["deploy", "record", "dev"],
        &["deploy", "pr"],
        &["maintain", "watch", "m"],
        &["maintain", "propose", "m"],
        &["maintain", "ingest", "m", "--value", "-1.5"],
        &["maintain", "lesson", "x"],
        &["docs", "draft", "plan"],
        &["docs", "render", "plan"],
        &["docs", "check", "plan"],
        &["docs", "open", "plan"],
        &["knowledge", "bootstrap"],
        &["knowledge", "status"],
        &["knowledge", "refresh"],
        &["knowledge", "check"],
        &["knowledge", "unhook"],
        &["knowledge", "pack", "plan", "--max-tokens", "10"],
        &["knowledge", "facts", "build", "--slug", "x"],
        &["workflows", "list"],
        &["workflows", "env"],
        &["workflows", "gate", "plan"],
        &["status", "--slug", "x"],
    ];
    assert_eq!(pairs.len(), sdlc::cli::COMMANDS.len());
    for argv in pairs {
        let ns = cli::parse(argv).unwrap_or_else(|e| panic!("{argv:?}: {e}"));
        assert!(cli::COMMANDS.iter().any(|c| c.stage == ns.stage && c.action == ns.action.as_deref()), "{argv:?}");
        assert!(cli::handled(&ns.stage, ns.action.as_deref()), "{argv:?} has no mechanic");
    }
    assert_eq!(cli::parse(&["maintain", "ingest", "m", "--value", "-1.5"]).unwrap().value, Some(-1.5));
    assert!(cli::parse(&["plan", "nope"]).is_err());
    // Stray words are refused, not dropped: only `plan files` takes more than one positional.
    for argv in [&["plan", "new", "My", "idea"][..], &["build", "red", "3", "extra", "words"]] {
        assert!(cli::parse(argv).is_err(), "{argv:?}");
    }
    assert_eq!(cli::parse(&["plan", "files", "add", "a.rs", "b.rs"]).unwrap().more, ["a.rs", "b.rs"]);
    let _ = SPEC_BODY;
}

#[test]
fn status_next_ends_at_the_test_stage() {
    let repo = Repo::new();
    repo.accepted_plan();
    // The build comes first while a plan step lacks its green (WP3); then the test stage.
    assert_eq!(repo.run(&["status"])["next"], "/sdlc:build");
    repo.tested();
    assert_eq!(repo.run(&["status"])["next"], "/sdlc:test");
    repo.write("sdlc/feat/review.md", REVIEW_OK);
    assert_eq!(repo.run(&["status"])["next"], "/sdlc:test", "complete only once `test review` records the review");
    assert_eq!(repo.run(&["test", "review"])["ok"], true);
    let out = repo.run(&["status"]);
    assert_eq!(out["next"], "complete");
    assert_eq!(out["optional"], "/sdlc:deploy");
    repo.write("sdlc/feat/deploy.json", "{\"deployments\": [{\"env\": \"staging\"}]}");
    assert_eq!(repo.run(&["status"])["optional"], "/sdlc:deploy");
    repo.write("sdlc/feat/deploy.json", "{\"deployments\": [{\"env\": \"staging\"}, {\"env\": \"production\"}]}");
    assert_eq!(repo.run(&["status"])["optional"], "/sdlc:maintain");
}

#[test]
fn status_next_agrees_with_deploy_gate_on_failed_report() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.cycle("1");
    repo.write("sdlc/feat/test-report.json", "{\"passed\": false}");
    repo.write("sdlc/feat/review.md", "# Review\n## Bugs\n- none\n## Security\n- none\n## Compliance\n- none\n");
    assert_eq!(repo.run(&["status"])["next"], "/sdlc:test");
}

#[test]
fn status_reports_corrupt_json_as_verdict_not_traceback() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.cycle("1");
    repo.write("sdlc/feat/test-report.json", "{\"passed\": tr");
    let out = repo.run(&["status"]);
    assert_eq!(out["ok"], false);
    assert!(out["reason"].as_str().unwrap().starts_with("test-report.json is not valid JSON"), "{out}");
}

/// A process the tool started that keeps its stdout open (a server a rollback rehearsal leaves running, a daemon that
/// inherits stdio) never holds the verdict past a short grace once the tool has exited, and the tool's own exit code stands.
#[test]
fn a_child_that_leaves_its_pipe_open_keeps_its_exit_code() {
    let repo = common::Repo::new();
    let opts = sdlc::project::Opts { timeout: Some(std::time::Duration::from_secs(2)), ..Default::default() };
    let start = std::time::Instant::now();
    let out = sdlc::project::run_cmd(&repo.ctx, &["sh", "-c", "sleep 6 & echo ok"], opts);
    assert!(start.elapsed() < std::time::Duration::from_millis(1900), "returned after {:?}", start.elapsed());
    assert_eq!((out.code, out.stdout.as_str()), (0, "ok\n"), "{}", out.stderr);
}

/// A timeout bounds the whole call, like Python's `subprocess.run(timeout=...)`, and keeps what the child said.
#[test]
fn timeout_bounds_a_child_that_holds_its_pipe_open() {
    let repo = common::Repo::new();
    let opts = sdlc::project::Opts { timeout: Some(std::time::Duration::from_secs(1)), ..Default::default() };
    let start = std::time::Instant::now();
    let out = sdlc::project::run_cmd(&repo.ctx, &["sh", "-c", "echo started; sleep 6"], opts);
    assert!(start.elapsed() < std::time::Duration::from_secs(3), "returned after {:?}", start.elapsed());
    assert_eq!((out.code, out.stdout.as_str()), (124, "started\n"), "{}", out.stderr);
}

#[test]
fn stage_table_lookups_are_errors_not_panics() {
    use sdlc::stages::{self, Stage};
    assert_eq!(stages::artifact("design").unwrap(), "spec.md");
    assert!(stages::artifact("test").is_err());
    assert!(stages::artifact("nope").is_err());
    assert_eq!(stages::next_command("deploy").unwrap(), "/sdlc:maintain");
    let last = stages::next_command("maintain").unwrap_err();
    assert!(last.verdict["reason"].as_str().unwrap().contains("maintain"), "{:?}", last.verdict);
    assert!(stages::next_command("nope").is_err());
    assert_eq!(Stage::parse("build"), Some(Stage::Build));
    assert_eq!(Stage::Build.next(), Some(Stage::Test));
    assert_eq!(Stage::Plan.artifact(), Some("intent.md"));
    assert_eq!(Stage::Design.prerequisite(), Some("intent.md"));
    assert_eq!(Stage::Plan.prerequisite(), None);
}
