mod common;

use common::{PLAN_BODY, REVIEW_OK, Repo};
use serde_json::{Value, json};

fn phases(repo: &Repo) -> Vec<String> {
    repo.read("sdlc/feat/tdd.jsonl").lines().map(|l| serde_json::from_str::<Value>(l).unwrap()["phase"].as_str().unwrap().to_owned()).collect()
}

#[test]
fn build_new_gated_on_accepted_spec() {
    let repo = Repo::new();
    repo.accepted_intent();
    let out = repo.run(&["build", "new"]);
    assert_eq!(out["ok"], false);
    assert_eq!(out["reason"], "spec.md missing; run the previous stage first");
}

#[test]
fn build_new_then_accept() {
    let repo = Repo::new();
    repo.accepted_plan();
    assert!(repo.read("sdlc/feat/plan.md").contains("Status: accepted"));
}

#[test]
fn build_red_records_failing_run_and_rejects_passing() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.commands(&[("test", "exit 1")]);
    let out = repo.run(&["build", "red", "step1"]);
    assert_eq!(out["ok"], true);
    assert_eq!(out["phase"], "red");
    assert_eq!(out["cycles"], 0);
    repo.commands(&[("test", "exit 0")]);
    let out = repo.run(&["build", "red", "step1"]);
    assert_eq!(out["ok"], false);
    assert_eq!(out["reason"], "tests passed; a red step must fail first (exit 0)");
    assert_eq!(out["cmd"], "exit 0");
    assert_eq!(out["exit"], 0);
    assert_eq!(phases(&repo), vec!["red"]);
}

#[test]
fn build_green_requires_prior_red_and_passing_tests() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.commands(&[("test", "exit 0")]);
    assert_eq!(repo.run(&["build", "green", "step1"])["reason"], "no red run recorded for step 'step1'; run `build red step1` first");
    repo.commands(&[("test", "exit 1")]);
    repo.run(&["build", "red", "step1"]);
    assert_eq!(repo.run(&["build", "green", "step1"])["reason"], "tests still failing; fix the code, not the tests");
    repo.commands(&[("test", "exit 0")]);
    let out = repo.run(&["build", "green", "step1"]);
    assert_eq!(out["ok"], true);
    assert_eq!(out["cycles"], 1);
}

#[test]
fn build_sync_flags_unplanned_files() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.write("src/feat.py", "x");
    repo.write("rogue.py", "x");
    let out = repo.run(&["build", "sync"]);
    assert_eq!(out["ok"], false);
    assert_eq!(out["reason"], "changed files not listed in plan.md; add them in the same commit");
    assert_eq!(out["unplanned"], json!(["rogue.py"]));
    assert_eq!(out["planned"], json!(["src/feat.py", "tests/test_feat.py"]));
    std::fs::remove_file(repo.path("rogue.py")).unwrap();
    assert_eq!(repo.run(&["build", "sync"]), json!({"ok": true, "unplanned": [], "stage": "build"}));
}

#[test]
fn build_sync_ignores_sdlc_artifacts_and_config() {
    let repo = Repo::new();
    repo.accepted_plan();
    assert_eq!(repo.run(&["build", "sync"])["ok"], true);
}

#[test]
fn build_sync_keeps_unstaged_first_line_path_intact() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.write("README.md", "changed\n");
    assert_eq!(repo.run(&["build", "sync"])["unplanned"], json!(["README.md"]));
}

#[test]
fn build_fix_toggles_lock() {
    let repo = Repo::new();
    repo.accepted_plan();
    assert_eq!(
        repo.run(&["build", "fix", "on"]),
        json!({"ok": true, "fix_lock": true, "next": "test files are read-only while the lock is on", "stage": "build"})
    );
    assert!(repo.path("sdlc/feat/.fix-lock").exists());
    assert_eq!(repo.run(&["build", "fix", "off"])["next"], "/sdlc:test");
    assert!(!repo.path("sdlc/feat/.fix-lock").exists());
    repo.run(&["build", "fix"]);
    assert!(repo.path("sdlc/feat/.fix-lock").exists(), "fix with no state turns the lock on");
}

#[test]
fn test_run_gated_on_accepted_plan() {
    let repo = Repo::new();
    repo.accepted_spec();
    assert_eq!(repo.run(&["test", "run"])["ok"], false);
}

#[test]
fn test_run_requires_tdd_cycle() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.commands(&[("test", "exit 0")]);
    let out = repo.run(&["test", "run"]);
    assert_eq!(out["reason"], "no red->green cycle recorded; run `build red <step>` before implementing");
}

#[test]
fn test_run_writes_report() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.commands(&[("test", "exit 1")]);
    repo.run(&["build", "red", "1"]);
    repo.commands(&[("test", "echo ok"), ("lint", "echo lint")]);
    repo.run(&["build", "green", "1"]);
    repo.build_out();
    let out = repo.run(&["test", "run"]);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["results"], json!([{"name": "test", "exit": 0}, {"name": "lint", "exit": 0}]));
    // review.md comes from the review workflow's findings JSON, never from hand-written lines.
    let next = out["next"].as_str().unwrap();
    assert!(next.contains("sdlc test review --from -") && !next.contains("write sdlc/"), "{next}");
    let report = repo.json("sdlc/feat/test-report.json");
    assert_eq!(report["passed"], true);
    assert_eq!(report["cycles"], 1);
    assert_eq!(report["deviations"], json!({}));
    assert_eq!(report["results"][0], json!({"name": "test", "cmd": "echo ok", "exit": 0, "tail": "ok"}));
}

#[test]
fn test_run_failure_reported_not_hidden() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.cycle("1");
    repo.commands(&[("test", "echo boom; exit 3")]);
    repo.build_out();
    let out = repo.run(&["test", "run"]);
    assert_eq!(out["ok"], false);
    assert_eq!(out["reason"], "checks failed: fix the code, not the tests");
    assert_eq!(out["failed"], json!(["test"]));
    assert_eq!(out["results"][0]["tail"], "boom");
    assert_eq!(repo.json("sdlc/feat/test-report.json")["passed"], false);
}

#[test]
fn test_review_validates_findings_file() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.tested();
    assert_eq!(repo.run(&["test", "review"])["reason"], "review.md missing; run the review passes from REVIEW.md and write the findings");
    let review = "sdlc/feat/review.md";
    repo.write(
        review,
        "# Review\n\n## Bugs\n- none\n\n## Security\n- Important: PII in log (src/feat.py:3)\n\n## Compliance\n- R1: met, tests/test_feat.py\n- Nit: name\n",
    );
    let out = repo.run(&["test", "review"]);
    assert!(out["reason"].as_str().unwrap().starts_with("1 Important finding(s) still open in review.md;"), "{out}");
    assert_eq!(out["open"], json!(["- Important: PII in log (src/feat.py:3)"]));
    for unresolved in ["wontfix:", "fixed:", "accepted: Sam Lee, log is internal"] {
        repo.write(review, &repo.read(review).replace("(src/feat.py:3)", &format!("(src/feat.py:3) {unresolved}")));
        assert_eq!(repo.run(&["test", "review"])["ok"], false, "{unresolved}");
        repo.write(review, &repo.read(review).replace(&format!(" {unresolved}"), ""));
    }
    repo.write(review, &repo.read(review).replace("(src/feat.py:3)", "(src/feat.py:3) fixed: a1b2c3d"));
    let out = repo.run(&["test", "review"]);
    assert_eq!(out["ok"], true, "{out}");
    assert!(out.get("open").is_none());
    assert_eq!((out["important"].clone(), out["nits"].clone(), out["wontfix"].clone()), (json!(1), json!(1), json!(0)));
    assert_eq!(out["complete"], true);
    assert_eq!(out["next"], "complete: the feature is built, tested and reviewed. /sdlc:deploy is optional");
    assert_eq!(out["pack"], json!({"ok": true, "skipped": "knowledge disabled"}));
    assert_eq!(out["handover"], "sdlc/feat/HANDOVER.md");
    repo.write(review, &repo.read(review).replace("fixed: a1b2c3d", "wontfix: log is internal only until v2"));
    let out = repo.run(&["test", "review"]);
    assert_eq!(out["ok"], true);
    assert_eq!(out["wontfix"], 1);
}

#[test]
fn review_needs_a_verdict_on_every_requirement() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.tested();
    let review = "sdlc/feat/review.md";
    repo.write(review, "# Review\n\n## Bugs\n- none\n\n## Security\n- none\n\n## Compliance\n- none\n");
    let out = repo.run(&["test", "review"]);
    assert_eq!(out["missing"], json!(["R1"]));
    assert!(out["reason"].as_str().unwrap().contains("R<n>: met"));
    repo.write(
        review,
        &repo.read(review).replace("## Compliance\n- none", "## Compliance\n- Important: R1 not delivered, the endpoint is missing (src/feat.py:1)"),
    );
    assert_eq!(repo.run(&["test", "review"])["open"], json!(["- Important: R1 not delivered, the endpoint is missing (src/feat.py:1)"]));
    repo.write(review, &repo.read(review).replace("(src/feat.py:1)", "(src/feat.py:1) fixed: a1b2c3d"));
    assert_eq!(repo.run(&["test", "review"])["ok"], true);
}

#[test]
fn build_steps_wait_for_the_approved_plan() {
    let repo = Repo::new();
    repo.accepted_spec();
    repo.commands(&[("test", "exit 1")]);
    repo.run(&["build", "new"]);
    let out = repo.run(&["build", "red", "1"]);
    assert_eq!(out["reason"], "plan.md is not accepted; run `sdlc build accept` before this stage");
    repo.fill("sdlc/feat/plan.md", PLAN_BODY);
    assert_eq!(repo.run(&["build", "accept"])["ok"], true);
    assert_eq!(repo.run(&["build", "red", "1"])["ok"], true);
}

#[test]
fn test_run_needs_a_cycle_for_every_plan_step() {
    let repo = Repo::new();
    repo.accepted_spec();
    repo.run(&["build", "new"]);
    repo.fill("sdlc/feat/plan.md", PLAN_BODY);
    repo.fill("sdlc/feat/plan.md", &[("Order of work", "1. failing test (R1)\n2. second failing test (R1)\n3. third (R1)")]);
    assert_eq!(repo.run(&["build", "accept"])["ok"], true);
    repo.build_out();
    repo.cycle("1");
    repo.cycle("bugfix");
    let out = repo.run(&["test", "run"]);
    assert_eq!(out["missing"], json!(["2", "3"]));
    assert!(out["reason"].as_str().unwrap().contains("build red <n>"));
    repo.cycle("step 2: second failing test");
    repo.cycle("3");
    assert_eq!(repo.run(&["test", "run"])["ok"], true);
    repo.toml_config(&[("commands", &[("test", json!("exit 0"))]), ("build", &[("require_tdd", json!(false))])]);
    std::fs::remove_file(repo.path("sdlc/feat/tdd.jsonl")).unwrap();
    assert_eq!(repo.run(&["test", "run"])["ok"], true);
}

#[test]
fn test_run_refuses_planned_files_the_build_never_changed() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.cycle("1");
    repo.write("src/feat.py", "x\n");
    let out = repo.run(&["test", "run"]);
    assert_eq!(out["untouched"], json!(["tests/test_feat.py"]));
    assert!(out["reason"].as_str().unwrap().contains("never changed"));
    repo.commit_files("x", &[("tests/test_feat.py", "def test(): pass\n")]);
    assert_eq!(repo.run(&["test", "run"])["ok"], true);
}

#[test]
/// Since the approval pins artifact hashes (G1), a plan.md changed after `build accept` is refused until the user approves it
/// again; re-accepting refreshes the pinned files and steps, so no deviation is left to report.
fn plan_changes_after_approval_are_refused_until_approved_again() {
    let repo = Repo::new();
    repo.accepted_plan();
    let approved = repo.json("sdlc/feat/approved.json");
    assert_eq!(approved["files"], json!(["src/feat.py", "tests/test_feat.py"]));
    assert_eq!(approved["steps"], json!({"1": "failing test, then implement (R1)"}));
    assert_eq!(approved["base"].as_str().unwrap().len(), 40);
    repo.cycle("1");
    repo.build_out();
    assert!(repo.run(&["test", "run"]).get("deviations").is_none());
    repo.fill(
        "sdlc/feat/plan.md",
        &[("Files that change", "- src/feat.py (new)\n- src/extra.py (new)"), ("Order of work", "1. failing test, then implement differently (R1)")],
    );
    repo.write("src/extra.py", "x\n");
    let out = repo.run(&["test", "run"]);
    assert_eq!(out["ok"], false);
    assert!(out["reason"].as_str().unwrap().starts_with("plan.md changed after `build accept`"), "{out}");
    repo.commit_files("x", &[]);
    assert_eq!(repo.run(&["build", "accept"])["ok"], true);
    assert!(repo.run(&["test", "run"]).get("deviations").is_none());
    assert_eq!(repo.json("sdlc/feat/approved.json")["base"], approved["base"]);
}

#[test]
fn red_and_green_run_one_test_when_test_one_is_configured() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.commands(&[("test", "echo full >> runs.log"), ("test_one", "echo one {selector} >> runs.log; test -f pass")]);
    let red = repo.run(&["build", "red", "s", "--only", "tests/test_x.py::test a"]);
    assert_eq!(red["ok"], true);
    assert_eq!(red["scoped"], true);
    assert!(red.get("tail").is_some());
    assert_eq!(repo.read("runs.log"), "one tests/test_x.py::test a\n");
    repo.write("pass", "");
    let green = repo.run(&["build", "green", "s", "--only", "tests/test_x.py::test a"]);
    assert_eq!(green["ok"], true);
    assert_eq!(green["scoped"], true);
    assert!(green.get("tail").is_none());
    assert_eq!(repo.read("runs.log").lines().skip(1).collect::<Vec<_>>(), vec!["one tests/test_x.py::test a", "full"]);
}

#[test]
fn scoped_green_still_needs_the_full_suite() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.commands(&[("test", "exit 1"), ("test_one", "test -f pass # {selector}")]);
    assert_eq!(repo.run(&["build", "red", "s", "--only", "x"])["ok"], true);
    repo.write("pass", "");
    let out = repo.run(&["build", "green", "s", "--only", "x"]);
    assert_eq!(out["reason"], "the step's test passes but the full suite fails; fix the code, not the tests");
}

#[test]
fn only_without_test_one_runs_the_full_suite() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.commands(&[("test", "exit 1")]);
    let out = repo.run(&["build", "red", "s", "--only", "tests/test_x.py"]);
    assert_eq!(out["ok"], true);
    assert_eq!(out["scoped"], false);
}

#[test]
fn green_runs_plan_sync_and_reports_unplanned_files() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.commands(&[("test", "test -f rogue.py")]);
    repo.run(&["build", "red", "1"]);
    repo.write("rogue.py", "x");
    let out = repo.run(&["build", "green", "1"]);
    assert_eq!(out["ok"], true);
    assert_eq!(out["cycles"], 1);
    assert_eq!(out["sync"]["ok"], false);
    assert_eq!(out["sync"]["unplanned"], json!(["rogue.py"]));
    assert!(out.get("commit").is_none());
    assert!(out["next"].as_str().unwrap().contains("sdlc plan files add"));
}

#[test]
fn green_with_checkpoints_off_skips_the_step_commit() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.commands(&[("test", "test -f src/feat.py")]);
    repo.run(&["build", "red", "1"]);
    repo.write("src/feat.py", "x\n");
    let out = repo.run(&["build", "green", "1"]);
    assert_eq!(
        out["commit"],
        json!({"ok": true, "committed": false, "skipped": "step commits disabled", "next": "step commits are off: commit the step by hand"})
    );
}

#[test]
fn test_run_copies_the_review_template_once() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.cycle("1");
    repo.build_out();
    let first = repo.run(&["test", "run"]);
    assert_eq!(first["ok"], true);
    assert!(first["review_md"].as_str().unwrap().contains("REVIEW.md"));
    assert!(repo.read("REVIEW.md").contains("## Passes"));
    assert_eq!(first["results"], json!([{"name": "test", "exit": 0}]));
    assert!(repo.run(&["test", "run"]).get("review_md").is_none());
    assert_eq!(repo.run(&["build", "sync"])["ok"], true);
}

#[test]
fn test_run_waits_for_a_simplify_pass_after_the_last_green() {
    let mut repo = Repo::new();
    repo.on("SDLC_SIMPLIFY");
    repo.accepted_plan();
    repo.commands(&[("test", "exit 1")]);
    repo.run(&["build", "red", "1"]);
    repo.commands(&[("test", "exit 0"), ("lint", "test ! -f lint-broken")]);
    repo.run(&["build", "green", "1"]);
    repo.build_out();
    let out = repo.run(&["test", "run"]);
    assert!(out["reason"].as_str().unwrap().starts_with("/simplify has not run since the last green step;"));
    assert_eq!(out["next"], "sdlc build simplify");
    repo.write("lint-broken", "x");
    let out = repo.run(&["build", "simplify"]);
    assert_eq!(out["failed"], json!(["lint"]));
    assert!(out["reason"].as_str().unwrap().contains("never the tests"));
    assert_eq!(repo.run(&["test", "run"])["ok"], false);
    std::fs::remove_file(repo.path("lint-broken")).unwrap();
    let out = repo.run(&["build", "simplify"]);
    assert_eq!(out["ok"], true);
    assert_eq!(out["phase"], "simplify");
    assert_eq!(out["commit"]["committed"], false);
    assert_eq!(repo.run(&["test", "run"])["ok"], true);
    repo.commands(&[("test", "exit 1")]);
    repo.run(&["build", "red", "t"]);
    repo.commands(&[("test", "exit 0")]);
    assert_eq!(repo.run(&["build", "green", "t"])["cycles"], 2);
    assert_eq!(repo.run(&["test", "run"])["ok"], false);
    repo.toml_config(&[("commands", &[("test", json!("exit 0"))]), ("build", &[("require_simplify", json!(false))])]);
    assert_eq!(repo.run(&["test", "run"])["ok"], true);
}

const BUILTIN_REASON: &str = "review.md records no /code-review, /security-review pass; run each skill over the branch, merge its findings into Bugs and Security, and add one line per skill under `## Built-in review`: `- /<skill>: <count> findings, merged` or `- /<skill>: none`";

#[test]
fn review_waits_for_the_builtin_review_record() {
    let mut repo = Repo::new();
    repo.on("SDLC_BUILTIN_REVIEW");
    repo.accepted_plan();
    let defaults = repo.read(".sdlc.toml");
    repo.tested();
    repo.write(".sdlc.toml", &defaults.replace("pytest -q", "exit 0"));
    let review = "sdlc/feat/review.md";
    repo.write(review, &REVIEW_OK.replace("## Security\n- none", "## Security\n- Important: PII in log (src/feat.py:3)"));
    let out = repo.run(&["test", "review"]);
    assert_eq!(
        (out["ok"].clone(), out["reason"].clone(), out["missing"].clone()),
        (json!(false), json!(BUILTIN_REASON), json!(["/code-review", "/security-review"])),
        "{out}"
    );
    repo.write(review, &format!("{REVIEW_OK}\n## Built-in review\n- /code-review high: 2 findings, merged into Bugs\n"));
    let out = repo.run(&["test", "review"]);
    assert_eq!((out["ok"].clone(), out["missing"].clone()), (json!(false), json!(["/security-review"])), "{out}");
    assert!(out["reason"].as_str().unwrap().starts_with("review.md records no /security-review pass;"), "{out}");
    repo.write(review, &(repo.read(review) + "- /security-review: none\n"));
    assert_eq!(repo.run(&["test", "review"])["ok"], true);
    repo.write(review, REVIEW_OK);
    let conf = repo.read(".sdlc.toml");
    let line = conf.lines().find(|l| l.starts_with("builtin_review")).expect("the default config sets builtin_review").to_owned();
    repo.write(".sdlc.toml", &conf.replace(&line, "builtin_review = []"));
    assert_eq!(repo.run(&["test", "review"])["ok"], true);
    repo.write(".sdlc.toml", &conf);
    repo.ctx.env.set("SDLC_BUILTIN_REVIEW", "off");
    assert_eq!(repo.run(&["test", "review"])["ok"], true, "SDLC_BUILTIN_REVIEW=off skips the gate");
}

#[test]
fn builtin_review_default_config() {
    let repo = Repo::new();
    repo.run(&["plan", "new", "Feat"]);
    assert!(repo.read(".sdlc.toml").contains("[test]\nbuiltin_review = [\"code-review\", \"security-review\"]"), "{}", repo.read(".sdlc.toml"));
}

/// The Gortex review is advisory: not in the default list, and when a project opts in, it counts only while Gortex is on and
/// may be recorded as skipped.
#[test]
fn gortex_review_is_opt_in_and_required_only_while_gortex_is_on() {
    let mut repo = Repo::new();
    repo.on("SDLC_BUILTIN_REVIEW");
    repo.accepted_plan();
    repo.tested();
    let review = "sdlc/feat/review.md";
    repo.write(review, &format!("{REVIEW_OK}\n## Built-in review\n- /code-review high: none\n- /security-review: none\n"));
    assert_eq!(repo.run(&["test", "review"])["ok"], true, "gortex off: not asked for");
    // Gortex is opt-in since 1.3: the env switch alone leaves `[gortex] enabled = false`.
    repo.on("SDLC_GORTEX");
    repo.enable("gortex", "enabled");
    assert_eq!(repo.run(&["test", "review"])["ok"], true, "gortex on, default list: still not asked for");
    repo.toml_config(&[("test", &[("builtin_review", json!(["code-review", "security-review", "gortex-pr-review"]))])]);
    let out = repo.run(&["test", "review"]);
    assert_eq!((out["ok"].clone(), out["missing"].clone()), (json!(false), json!(["/gortex-pr-review"])), "{out}");
    repo.write(review, &(repo.read(review) + "- /gortex-pr-review: skipped, gortex.ready was false\n"));
    assert_eq!(repo.run(&["test", "review"])["ok"], true);
}

/// /code-review and /security-review can always run (`test run` makes origin/HEAD resolve), so `skipped` does not record them.
#[test]
fn a_skipped_claude_code_review_does_not_count() {
    let mut repo = Repo::new();
    repo.on("SDLC_BUILTIN_REVIEW");
    repo.accepted_plan();
    repo.tested();
    let review = "sdlc/feat/review.md";
    repo.write(
        review,
        &format!("{REVIEW_OK}\n## Built-in review\n- /code-review high: none\n- /security-review: skipped, ambiguous argument 'origin/HEAD...'\n"),
    );
    let out = repo.run(&["test", "review"]);
    assert_eq!((out["ok"].clone(), out["missing"].clone()), (json!(false), json!(["/security-review"])), "{out}");
    assert!(out["reason"].as_str().unwrap().contains("`skipped` counts only for /gortex-pr-review"), "{out}");
    repo.write(review, &format!("{REVIEW_OK}\n## Built-in review\n- /code-review: skipped\n- /security-review: none\n"));
    assert_eq!(repo.run(&["test", "review"])["missing"], json!(["/code-review"]));
    // Only `none` or `<n> findings` records a run, wherever a `skipped` sits on the line.
    for line in ["- /code-review (skipped: no origin/HEAD)", "- /code-review skipped", "- /code-review: not run, ambiguous argument"] {
        repo.write(review, &format!("{REVIEW_OK}\n## Built-in review\n{line}\n- /security-review: none\n"));
        assert_eq!(repo.run(&["test", "review"])["missing"], json!(["/code-review"]), "{line}");
    }
    // Hand-written lines from before `test merge` still record a run.
    for line in ["- /code-review: 0 issues", "- /code-review: clean", "- /code-review: no issues found"] {
        repo.write(review, &format!("{REVIEW_OK}\n## Built-in review\n{line}\n- /security-review: none\n"));
        assert_eq!(repo.run(&["test", "review"])["ok"], true, "{line}");
    }
}

#[test]
/// The `test run` gate reads and parses plan.md once and hands that one `Plan` to the step, file and deviation checks.
fn test_run_parses_plan_md_once() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.cycle("1");
    repo.build_out();
    sdlc::build::take_plan_reads();
    assert_eq!(repo.run(&["test", "run"])["ok"], true);
    assert_eq!(sdlc::build::take_plan_reads(), 1);
}
