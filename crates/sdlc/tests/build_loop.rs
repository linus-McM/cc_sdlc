//! The build loop: `new` never clobbers work, steps keyed by plan.md number, `build resume`, typecheck on green,
//! plan path hygiene, and a HANDOVER.md that carries progress and the agent's notes across sessions.

mod common;

use common::{INTENT_BODY, PLAN_BODY, Repo, SPEC_BODY};
use serde_json::{Value, json};

const HANDOVER: &str = "sdlc/feat/HANDOVER.md";
const STEPS: &str = "1. tests/test_feat.py::test_a fails, then add a() (R1)\n2. tests/test_feat.py::test_b fails, then add b() (R1)\n3. tests/test_feat.py::test_c fails, then add c() (R1)";

/// An accepted plan with three numbered steps.
fn three_steps(repo: &Repo) {
    repo.accepted_spec();
    repo.run(&["build", "new"]);
    repo.fill("sdlc/feat/plan.md", PLAN_BODY);
    repo.fill("sdlc/feat/plan.md", &[("Order of work", STEPS)]);
    let out = repo.run(&["build", "accept"]);
    assert_eq!(out["ok"], true, "{out}");
}

fn log(repo: &Repo) -> Vec<Value> {
    repo.read("sdlc/feat/tdd.jsonl").lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

// 1. `new` refuses to clobber an edited or accepted artifact.

#[test]
fn new_overwrites_an_untouched_template_but_refuses_an_edited_one() {
    let repo = Repo::new();
    repo.accepted_intent();
    assert_eq!(repo.run(&["design", "new"])["ok"], true);
    assert_eq!(repo.run(&["design", "new"])["ok"], true, "an untouched template is rewritten");
    repo.fill("sdlc/feat/spec.md", &[("Design", "my design")]);
    let out = repo.run(&["design", "new"]);
    assert_eq!(out["ok"], false, "{out}");
    assert!(out["reason"].as_str().unwrap().ends_with("sdlc/feat/spec.md already exists"), "{out}");
    assert!(repo.read("sdlc/feat/spec.md").contains("my design"));
}

#[test]
fn new_never_overwrites_an_accepted_artifact() {
    let repo = Repo::new();
    repo.accepted_plan();
    let before = repo.read("sdlc/feat/plan.md");
    let out = repo.run(&["build", "new"]);
    assert_eq!(out["ok"], false);
    assert!(out["reason"].as_str().unwrap().starts_with("plan.md is accepted"), "{out}");
    assert_eq!(out["next"], "sdlc build resume");
    assert_eq!(repo.read("sdlc/feat/plan.md"), before);
    let out = repo.run(&["design", "new"]);
    assert_eq!(out["ok"], false);
    assert!(out["reason"].as_str().unwrap().starts_with("spec.md is accepted"), "{out}");
}

#[test]
fn plan_new_over_an_untouched_intent_overwrites() {
    let repo = Repo::new();
    repo.run(&["plan", "new", "Feat"]);
    let out = repo.run(&["plan", "new", "Feat"]);
    assert_eq!(out["ok"], true, "{out}");
    repo.fill("sdlc/feat/intent.md", INTENT_BODY);
    let out = repo.run(&["plan", "new", "Feat"]);
    assert_eq!(out["ok"], false);
    assert!(out["reason"].as_str().unwrap().ends_with("sdlc/feat/intent.md already exists"), "{out}");
}

// 3. Steps keyed by number.

#[test]
fn a_bare_step_number_takes_its_label_from_plan_md() {
    let repo = Repo::new();
    three_steps(&repo);
    repo.commands(&[("test", "exit 1")]);
    let out = repo.run(&["build", "red", "2"]);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["step"], "2: tests/test_feat.py::test_b fails, then add b() (R1)");
    assert_eq!(log(&repo)[0]["step"], out["step"]);
}

#[test]
fn a_step_number_not_in_plan_md_is_refused() {
    let repo = Repo::new();
    three_steps(&repo);
    repo.commands(&[("test", "exit 1")]);
    let out = repo.run(&["build", "red", "7: extra"]);
    assert_eq!(out["ok"], false);
    assert_eq!(out["reason"], "step 7 is not in plan.md Order of work (steps 1, 2, 3); add it to plan.md first");
    assert!(!repo.path("sdlc/feat/tdd.jsonl").exists());
}

#[test]
fn red_and_green_with_different_labels_are_the_same_step() {
    let repo = Repo::new();
    three_steps(&repo);
    repo.commands(&[("test", "exit 1")]);
    assert_eq!(repo.run(&["build", "red", "1: x"])["ok"], true);
    repo.commands(&[("test", "exit 0")]);
    let out = repo.run(&["build", "green", "1: x y"]);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["cycles"], 1);
    assert!(sdlc::build::missing_steps(&repo.path("sdlc/feat"), &log(&repo)).unwrap() == vec!["2", "3"]);
}

// 2. `build resume` and `next` on red/green.

#[test]
fn resume_names_the_next_unfinished_step() {
    let mut repo = Repo::new();
    repo.on("SDLC_SIMPLIFY");
    three_steps(&repo);
    let out = repo.run(&["build", "resume"]);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["step"], 1);
    assert_eq!(out["phase"], "red");
    assert_eq!(out["text"], "tests/test_feat.py::test_a fails, then add a() (R1)");
    assert_eq!(out["done"], json!([]));
    assert_eq!(out["remaining"], json!(["1", "2", "3"]));
    assert_eq!(out["next"], "step 1: tests/test_feat.py::test_a fails, then add a() (R1) — write its test, then `sdlc build red 1`");
    repo.commands(&[("test", "exit 1")]);
    let red = repo.run(&["build", "red", "1"]);
    assert_eq!(red["next"], "make step 1 pass with the smallest change, then `sdlc build green 1`");
    let out = repo.run(&["build", "resume"]);
    assert_eq!((out["step"].clone(), out["phase"].clone()), (json!(1), json!("green")));
    assert_eq!(out["next"], red["next"]);
    repo.commands(&[("test", "exit 0")]);
    let green = repo.run(&["build", "green", "1"]);
    assert_eq!(green["next"], "step 2: tests/test_feat.py::test_b fails, then add b() (R1) — write its test, then `sdlc build red 2`");
    assert_eq!(repo.run(&["build", "resume"])["next"], green["next"]);
    repo.cycle("2");
    repo.commands(&[("test", "exit 1")]);
    repo.run(&["build", "red", "3"]);
    repo.commands(&[("test", "exit 0")]);
    let last = repo.run(&["build", "green", "3"]);
    assert_eq!(last["next"], "every plan step is green: run /simplify over the branch diff, then `sdlc build simplify`");
    let out = repo.run(&["build", "resume"]);
    assert_eq!(out["step"], Value::Null);
    assert_eq!(out["remaining"], json!([]));
    assert_eq!(out["next"], last["next"]);
    repo.build_out();
    assert_eq!(repo.run(&["build", "simplify"])["ok"], true);
    assert_eq!(repo.run(&["build", "resume"])["next"], "/sdlc:test");
}

#[test]
fn resume_waits_for_the_approved_plan() {
    let repo = Repo::new();
    repo.accepted_spec();
    repo.run(&["build", "new"]);
    assert_eq!(repo.run(&["build", "resume"])["reason"], "plan.md is not accepted; run `sdlc build accept` before this stage");
}

// 4. typecheck and lint gate a green.

#[test]
fn green_runs_typecheck_and_lint_before_the_step_commit() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.commands(&[("test", "exit 1")]);
    repo.run(&["build", "red", "1"]);
    repo.commands(&[("test", "exit 0"), ("typecheck", "echo type error; exit 2"), ("lint", "exit 0")]);
    let out = repo.run(&["build", "green", "1"]);
    assert_eq!(out["ok"], false, "{out}");
    assert_eq!(out["failed"], json!(["typecheck"]));
    assert!(out["reason"].as_str().unwrap().starts_with("tests pass but typecheck failed"), "{out}");
    assert_eq!(out["results"][0]["tail"], "type error");
    repo.commands(&[("test", "exit 0"), ("typecheck", "exit 0"), ("lint", "exit 1")]);
    assert_eq!(repo.run(&["build", "green", "1"])["failed"], json!(["lint"]));
    assert_eq!(log(&repo).len(), 1, "a refused green is not recorded");
    repo.commands(&[("test", "exit 0"), ("typecheck", "exit 0")]);
    assert_eq!(repo.run(&["build", "green", "1"])["ok"], true);
}

#[test]
fn typecheck_is_a_default_config_key() {
    let repo = Repo::new();
    repo.run(&["plan", "new", "Feat"]);
    assert!(repo.read(".sdlc.toml").contains("\ntypecheck = \"\""), "{}", repo.read(".sdlc.toml"));
}

// 5. Plan path hygiene.

#[test]
fn plan_paths_are_normalised_and_malformed_ones_refused() {
    let repo = Repo::new();
    repo.accepted_spec();
    repo.run(&["build", "new"]);
    repo.fill("sdlc/feat/plan.md", PLAN_BODY);
    repo.fill(
        "sdlc/feat/plan.md",
        &[("Files that change", "- ./src//feat.py (new)\n- `tests/test_feat.py`\n- ../outside.py\n- /abs/path.py\n- src/two words.py")],
    );
    let out = repo.run(&["build", "check"]);
    assert_eq!(out["ok"], false);
    assert_eq!(
        out["problems"],
        json!([
            "Files that change has malformed paths: ../outside.py, /abs/path.py, src/two words.py; list one repo-relative path per line, notes in parentheses"
        ])
    );
    repo.fill("sdlc/feat/plan.md", &[("Files that change", "- ./src//feat.py (new)\n- `tests/test_feat.py`")]);
    assert_eq!(repo.run(&["build", "accept"])["ok"], true);
    assert_eq!(repo.json("sdlc/feat/approved.json")["files"], json!(["src/feat.py", "tests/test_feat.py"]));
    repo.write("src/feat.py", "x\n");
    assert_eq!(repo.run(&["build", "sync"])["ok"], true);
}

#[test]
fn plan_files_match_case_insensitively_on_macos() {
    let repo = Repo::new();
    repo.accepted_spec();
    repo.run(&["build", "new"]);
    repo.fill("sdlc/feat/plan.md", PLAN_BODY);
    repo.fill("sdlc/feat/plan.md", &[("Files that change", "- SRC/Feat.py\n- tests/test_feat.py")]);
    assert_eq!(repo.run(&["build", "accept"])["ok"], true);
    repo.write("src/feat.py", "x\n");
    assert_eq!(repo.run(&["build", "sync"])["ok"], cfg!(target_os = "macos"));
    assert_eq!(sdlc::artifacts::matches("Tests/Test_X.py", &["tests/**".to_owned()]), cfg!(target_os = "macos"));
}

// 6. HANDOVER.md progress and notes; status points at the build while steps remain.

#[test]
fn handover_tracks_progress_and_keeps_the_notes() {
    let repo = Repo::new();
    three_steps(&repo);
    let text = repo.read(HANDOVER);
    assert!(text.contains("Next: sdlc build resume"), "{text}");
    assert!(text.contains("## Progress\nSteps green: 0 of 3; remaining: 1, 2, 3\n"), "{text}");
    repo.write(HANDOVER, &format!("{text}\n## Notes\n- the parser lives in src/feat.py\n  keep this verbatim\n"));
    repo.cycle("1");
    let text = repo.read(HANDOVER);
    assert!(text.contains("Done: build green 1"), "{text}");
    assert!(text.contains("Next: step 2: tests/test_feat.py::test_b fails, then add b() (R1) — write its test, then `sdlc build red 2`"), "{text}");
    assert!(text.contains("Steps green: 1 of 3; remaining: 2, 3\nLast red: 1: tests/test_feat.py::test_a fails"), "{text}");
    assert!(text.contains("Last green: 1: tests/test_feat.py::test_a fails"), "{text}");
    assert!(text.ends_with("\n## Notes\n- the parser lives in src/feat.py\n  keep this verbatim\n"), "{text}");
    assert_eq!(text.matches("## Notes").count(), 1);
}

#[test]
fn status_says_build_while_a_plan_step_lacks_a_green() {
    let repo = Repo::new();
    three_steps(&repo);
    assert_eq!(repo.run(&["status"])["next"], "/sdlc:build");
    repo.cycle("1");
    repo.cycle("2");
    assert_eq!(repo.run(&["status"])["next"], "/sdlc:build");
    repo.cycle("3");
    assert_eq!(repo.run(&["status"])["next"], "/sdlc:test");
    repo.toml_config(&[("build", &[("require_tdd", json!(false))])]);
    std::fs::remove_file(repo.path("sdlc/feat/tdd.jsonl")).unwrap();
    assert_eq!(repo.run(&["status"])["next"], "/sdlc:test", "without require_tdd the log does not hold the loop back");
}

// 7. build.md follows `resume`.

#[test]
fn build_command_resumes_through_the_binary() {
    let text = std::fs::read_to_string(common::plugin_dir().join("commands/build.md")).unwrap();
    assert!(text.contains("sdlc build resume"));
    assert!(text.contains("follow `next`"));
    assert!(text.contains("Never run `sdlc build new` once plan.md is accepted"));
}

// Acceptance: a session started from /clear mid-build resumes on the right step with no hand edits.

#[test]
fn a_fresh_session_resumes_mid_build_on_the_right_step() {
    let mut repo = Repo::new();
    repo.on("SDLC_CHECKPOINT");
    three_steps(&repo);
    repo.commands(&[("test", "test -f src/feat.py")]);
    repo.run(&["build", "red", "1"]);
    repo.write("src/feat.py", "a\n");
    assert_eq!(repo.run(&["build", "green", "1"])["commit"]["committed"], true);
    repo.commands(&[("test", "grep -q b src/feat.py")]);
    assert_eq!(repo.run(&["build", "red", "2"])["ok"], true);
    // /clear: the new session knows nothing but the repo.
    let handover = repo.read(HANDOVER);
    assert!(handover.contains("Steps green: 1 of 3; remaining: 2, 3"), "{handover}");
    let out = repo.run(&["build", "resume"]);
    assert_eq!((out["step"].clone(), out["phase"].clone()), (json!(2), json!("green")), "{out}");
    repo.write("src/feat.py", "a\nb\n");
    let out = repo.run(&["build", "green", &out["step"].to_string()]);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(repo.run(&["build", "resume"])["step"], 3);
    assert!(repo.read("sdlc/feat/plan.md").contains(STEPS));
    let _ = (SPEC_BODY, INTENT_BODY);
}

// Performance: plan.md is parsed once into a `Plan` that every plan reader shares.

#[test]
fn plan_parses_files_and_steps_once_in_document_order() {
    let text = "# Plan: Feat\nStatus: draft.\n\n## Files that change\n- `src/a.py`\n- ./src//b.py (new)\n\n## Order of work\n1. one (R1)\n2. two\n10. ten\n\n## Risks\nnone\n";
    let plan = sdlc::build::Plan::parse(text);
    assert_eq!(plan.files, ["src/a.py", "src/b.py"]);
    assert_eq!(plan.steps.iter().map(|(n, _)| *n).collect::<Vec<_>>(), [1, 2, 10]);
    assert_eq!(plan.step("10"), Some("ten"));
    assert_eq!(plan.step("3"), None);
    assert_eq!(plan.state(), json!({"files": ["src/a.py", "src/b.py"], "steps": {"1": "one (R1)", "2": "two", "10": "ten"}}));
    let log = [json!({"phase": "red", "step": "2: two"}), json!({"phase": "green", "step": "2"})];
    assert_eq!(plan.missing(&log), ["1", "10"]);
    assert_eq!(sdlc::build::Plan::parse(""), sdlc::build::Plan::default());
}

#[test]
fn plan_load_reads_the_feature_plan_or_nothing() {
    let repo = Repo::new();
    three_steps(&repo);
    let feature = repo.path("sdlc/feat");
    let plan = sdlc::build::Plan::load(&feature).unwrap();
    assert_eq!(plan.steps.len(), 3);
    assert_eq!(plan.files, sdlc::build::planned_files(&feature).unwrap());
    assert_eq!(plan.missing(&[]), sdlc::build::missing_steps(&feature, &[]).unwrap());
    assert_eq!(sdlc::build::Plan::load(&repo.path("sdlc/none")).unwrap(), sdlc::build::Plan::default());
}
