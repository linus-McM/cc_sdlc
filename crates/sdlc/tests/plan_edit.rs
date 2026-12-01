//! Structured plan.md edits: `plan files add` and `build amend`, and the approval summary `build check` carries.
mod common;

use common::{PLAN_BODY, Repo};
use serde_json::json;

fn drafted() -> Repo {
    let repo = Repo::new();
    repo.accepted_spec();
    repo.run(&["build", "new"]);
    repo.fill("sdlc/feat/plan.md", PLAN_BODY);
    repo
}

#[test]
fn files_add_lists_new_paths_once() {
    let repo = drafted();
    let out = repo.run(&["plan", "files", "add", "src/extra.py", "./src//feat.py", "`docs/x.md`"]);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["added"], json!(["src/extra.py", "docs/x.md"]));
    assert_eq!(out["already"], json!(["src/feat.py"]));
    assert_eq!(out["next"], "sdlc build check");
    let files = sdlc::build::planned_files(&repo.path("sdlc/feat")).unwrap();
    assert_eq!(files, ["src/feat.py", "tests/test_feat.py", "src/extra.py", "docs/x.md"]);
    assert_eq!(repo.run(&["build", "check"])["ok"], true);
}

#[test]
fn files_add_fills_an_untouched_section_and_refuses_bad_paths() {
    let repo = Repo::new();
    repo.accepted_spec();
    repo.run(&["build", "new"]);
    assert_eq!(repo.run(&["plan", "files", "add", "src/a.py"])["added"], json!(["src/a.py"]));
    let text = repo.read("sdlc/feat/plan.md");
    assert!(text.contains("## Files that change\n- src/a.py\n\n## Order of work"), "{text}");
    let out = repo.run(&["plan", "files", "add", "/etc/passwd", "../x"]);
    assert_eq!(out["ok"], false);
    assert_eq!(out["malformed"], json!(["/etc/passwd", "../x"]));
    assert_eq!(repo.run(&["plan", "files", "add"])["ok"], false);
    assert_eq!(repo.run(&["plan", "files", "remove", "x"])["ok"], false);
}

/// After `build accept` an edit is a plan change: the verdict says the user approves it again.
#[test]
fn files_add_after_approval_asks_for_a_new_approval() {
    let repo = Repo::new();
    repo.accepted_plan();
    let out = repo.run(&["plan", "files", "add", "src/extra.py"]);
    assert_eq!(out["ok"], true, "{out}");
    assert!(out["next"].as_str().unwrap().contains("sdlc build accept"), "{out}");
}

/// What the user approves, ready to quote: the outcome, the numbered requirements, the files, the steps and the risks.
#[test]
fn build_check_carries_the_approval_summary() {
    let repo = drafted();
    let out = repo.run(&["build", "check"]);
    assert_eq!(
        out["summary"],
        json!({
            "outcome": "o",
            "requirements": ["R1: r"],
            "files": ["src/feat.py", "tests/test_feat.py"],
            "steps": ["1. failing test, then implement (R1)"],
            "risks": "none"
        }),
        "{out}"
    );
    assert!(repo.run(&["design", "check"]).get("summary").is_none());
}

/// A green whose sync finds an unplanned file names the command that plans it.
#[test]
fn green_points_unplanned_files_at_files_add() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.commands(&[("test", "exit 1")]);
    repo.run(&["build", "red", "1"]);
    repo.commands(&[("test", "exit 0")]);
    repo.write("stray.txt", "x\n");
    let out = repo.run(&["build", "green", "1"]);
    assert_eq!(out["sync"]["ok"], false, "{out}");
    assert!(out["next"].as_str().unwrap().starts_with("`sdlc plan files add stray.txt` (or revert"), "{out}");
}

#[test]
fn amend_replaces_or_appends_a_step() {
    let repo = drafted();
    let out = repo.run(&["build", "amend", "--step", "1", "--text", "tests/test_feat.py::test_parse fails, then add parse() (R1)"]);
    assert_eq!((out["ok"].clone(), out["action"].clone()), (json!(true), json!("replaced")), "{out}");
    let out = repo.run(&["build", "amend", "--step", "2", "--text", "refactor parse, tests stay green (R1)"]);
    assert_eq!(out["action"], "added");
    let steps = sdlc::build::plan_steps(&repo.path("sdlc/feat")).unwrap();
    assert_eq!(steps, [(1, "tests/test_feat.py::test_parse fails, then add parse() (R1)".to_owned()), (2, "refactor parse, tests stay green (R1)".to_owned())]);
    assert_eq!(repo.run(&["build", "check"])["ok"], true);
    let out = repo.run(&["build", "amend", "--step", "5", "--text", "x"]);
    assert_eq!(out["reason"], "plan.md has steps 1-2; amend one of them or add step 3");
    assert_eq!(repo.run(&["build", "amend", "--step", "1"])["ok"], false);
    assert_eq!(repo.run(&["build", "amend", "--step", "1", "--text", "two\nlines"])["ok"], false);
}
