//! The review flow as mechanics: origin/HEAD made resolvable for the built-in reviews, review.md written from the review
//! workflow's findings, and built-in skill findings merged by the binary.
mod common;

use common::{Repo, sh};
use serde_json::{Value, json};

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

/// What the review workflow returns: kept findings per pass and the Compliance pass's verdict per requirement.
fn workflow_output() -> Value {
    json!({
        "passes": {
            "Bugs": [{"severity": "Important", "problem": "off by one in parse", "path": "src/feat.py", "line": 3}],
            "Security": [],
            "Compliance": [{"severity": "Nit", "problem": "name differs from spec", "path": "src/feat.py", "line": 1}]
        },
        "requirements": [{"id": "R1", "met": true, "evidence": "tests/test_feat.py::test_parse\npasses"}],
        "omitted_nits": 2
    })
}

fn piped(repo: &mut Repo, input: &Value) {
    repo.ctx.stdin = Some(input.to_string());
}

#[test]
fn review_from_stdin_writes_review_md() {
    let mut repo = Repo::new();
    repo.accepted_plan();
    piped(&mut repo, &workflow_output());
    let out = repo.run(&["test", "review", "--from", "-"]);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!((out["important"].clone(), out["nits"].clone()), (json!(1), json!(1)));
    assert!(out.get("path").is_none() && out.get("checkpoint").is_none(), "writing review.md is not the review boundary: {out}");
    assert!(out["next"].as_str().unwrap().contains("sdlc test merge"), "{out}");
    let text = repo.read("sdlc/feat/review.md");
    assert_eq!(
        text,
        "# Review: Feat\n\n## Bugs\n- Important: off by one in parse (src/feat.py:3)\n\n## Security\n- none\n\n## Compliance\n- R1: met, tests/test_feat.py::test_parse passes\n- Nit: name differs from spec (src/feat.py:1)\n\n2 more nit(s) not listed.\n"
    );
}

/// `R1/R2` is two requirements, each with its own verdict line.
#[test]
fn review_from_splits_a_combined_requirement_id() {
    let mut repo = Repo::new();
    repo.accepted_plan();
    let input = json!({"passes": {"Bugs": [], "Security": [], "Compliance": []}, "requirements": [{"id": "R1/R2", "met": false, "evidence": "no test"}]});
    piped(&mut repo, &input);
    assert_eq!(repo.run(&["test", "review", "--from", "-"])["ok"], true);
    let text = repo.read("sdlc/feat/review.md");
    assert!(text.contains("- Important: R1 not delivered: no test (sdlc/feat/spec.md:1)\n- Important: R2 not delivered: no test"), "{text}");
}

/// A Nit that names an undelivered requirement never stands in for its `Important: ... not delivered` line.
#[test]
fn review_from_keeps_an_undelivered_requirement_named_by_a_nit() {
    let mut repo = Repo::new();
    repo.accepted_plan();
    let input = json!({
        "passes": {"Bugs": [], "Security": [], "Compliance": [{"severity": "nit", "problem": "R1 wording could be clearer"}]},
        "requirements": [{"id": "R1", "met": false, "evidence": "no test"}]
    });
    piped(&mut repo, &input);
    let out = repo.run(&["test", "review", "--from", "-"]);
    assert_eq!(out["important"], 1, "{out}");
    let text = repo.read("sdlc/feat/review.md");
    assert!(text.contains("- Important: R1 not delivered: no test (sdlc/feat/spec.md:1)\n- Nit: R1 wording could be clearer"), "{text}");
}

#[test]
fn review_from_a_file_and_bad_input() {
    let mut repo = Repo::new();
    repo.accepted_plan();
    repo.write("findings.json", &workflow_output().to_string());
    assert_eq!(repo.run(&["test", "review", "--from", "findings.json"])["ok"], true);
    piped(&mut repo, &json!("not findings"));
    let out = repo.run(&["test", "review", "--from", "-"]);
    assert_eq!(out["ok"], false);
    assert!(out["reason"].as_str().unwrap().contains("passes"), "{out}");
}

/// A re-run of the workflow keeps the built-in review record.
#[test]
fn review_from_keeps_the_builtin_review_section() {
    let mut repo = Repo::new();
    repo.accepted_plan();
    piped(&mut repo, &workflow_output());
    repo.run(&["test", "review", "--from", "-"]);
    repo.write("sdlc/feat/review.md", &(repo.read("sdlc/feat/review.md") + "\n## Built-in review\n- /code-review: none\n"));
    repo.run(&["test", "review", "--from", "-"]);
    assert!(repo.read("sdlc/feat/review.md").ends_with("## Built-in review\n- /code-review: none\n"));
}

/// A re-run of the workflow keeps the merged built-in findings (and how each was resolved) with the record that names them,
/// so the record never vouches for findings that are gone.
#[test]
fn review_from_keeps_merged_builtin_findings() {
    let mut repo = Repo::new();
    reviewed(&mut repo);
    piped(
        &mut repo,
        &json!([
            {"severity": "Important", "problem": "token logged", "path": "src/feat.py", "line": 9, "pass": "Security"},
            {"severity": "Important", "problem": "race in cache", "path": "src/feat.py", "line": 5}
        ]),
    );
    assert_eq!(repo.run(&["test", "merge", "code-review"])["ok"], true);
    let review = "sdlc/feat/review.md";
    repo.write(review, &repo.read(review).replace("race in cache (src/feat.py:5) (code-review)", "race in cache (src/feat.py:5) (code-review) fixed: abc123"));
    piped(&mut repo, &workflow_output());
    assert_eq!(repo.run(&["test", "review", "--from", "-"])["ok"], true);
    let text = repo.read(review);
    assert!(text.contains("## Security\n- Important: token logged (src/feat.py:9) (code-review)\n"), "{text}");
    assert!(
        text.contains("- Important: off by one in parse (src/feat.py:3)\n- Important: race in cache (src/feat.py:5) (code-review) fixed: abc123\n"),
        "{text}"
    );
    assert!(text.ends_with("## Built-in review\n- /code-review: 2 findings, merged\n"), "{text}");
}

fn reviewed(repo: &mut Repo) {
    repo.accepted_plan();
    piped(repo, &workflow_output());
    assert_eq!(repo.run(&["test", "review", "--from", "-"])["ok"], true);
}

#[test]
fn merge_writes_a_skills_findings_and_its_record_line() {
    let mut repo = Repo::new();
    reviewed(&mut repo);
    piped(
        &mut repo,
        &json!({"findings": [
            {"severity": "Important", "problem": "token logged", "path": "src/feat.py", "line": 9, "pass": "Security"},
            {"severity": "Important", "problem": "off by one in parse, again", "path": "src/feat.py", "line": 3},
            {"severity": "Nit", "problem": "unused import", "path": "src/feat.py", "line": 2}
        ]}),
    );
    let out = repo.run(&["test", "merge", "code-review"]);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!((out["merged"].clone(), out["duplicates"].clone()), (json!(2), json!(1)), "{out}");
    let text = repo.read("sdlc/feat/review.md");
    assert!(text.contains("## Security\n- Important: token logged (src/feat.py:9) (code-review)\n"), "{text}");
    assert!(text.contains("- Nit: unused import (src/feat.py:2) (code-review)"), "{text}");
    assert!(text.ends_with("## Built-in review\n- /code-review: 2 findings, merged\n"), "{text}");
    piped(&mut repo, &json!([]));
    assert_eq!(repo.run(&["test", "merge", "security-review"])["ok"], true);
    assert!(repo.read("sdlc/feat/review.md").ends_with("- /code-review: 2 findings, merged\n- /security-review: none\n"));
}

#[test]
fn merge_refuses_a_skipped_claude_code_review_but_records_a_skipped_gortex_one() {
    let mut repo = Repo::new();
    reviewed(&mut repo);
    piped(&mut repo, &json!({"skipped": "ambiguous argument 'origin/HEAD...'"}));
    let out = repo.run(&["test", "merge", "security-review"]);
    assert_eq!(out["ok"], false);
    assert!(out["reason"].as_str().unwrap().contains("can always run"), "{out}");
    let out = repo.run(&["test", "merge", "gortex-pr-review"]);
    assert_eq!(out["ok"], true, "{out}");
    assert!(repo.read("sdlc/feat/review.md").contains("- /gortex-pr-review: skipped, ambiguous argument 'origin/HEAD...'\n"));
}

/// Gortex's review is advisory: a BLOCK from its risk score with no rule findings, and any finding without a rule, never
/// becomes an Important line.
#[test]
fn merge_never_turns_a_gortex_risk_score_into_an_important_finding() {
    let mut repo = Repo::new();
    reviewed(&mut repo);
    piped(
        &mut repo,
        &json!({"verdict": "BLOCK", "risk": "CRITICAL", "findings": [
            {"severity": "Important", "problem": "actionRoute has no tests", "path": "src/routes.ts", "line": 4},
            {"severity": "Important", "problem": "raw SQL", "path": "src/db.ts", "line": 7, "rule": "sql-injection"}
        ]}),
    );
    let out = repo.run(&["test", "merge", "gortex-pr-review"]);
    assert_eq!((out["important"].clone(), out["nits"].clone()), (json!(1), json!(1)), "{out}");
    let text = repo.read("sdlc/feat/review.md");
    assert!(text.contains("- Nit: actionRoute has no tests (src/routes.ts:4) (gortex-pr-review)"), "{text}");
    assert!(text.contains("- Important: raw SQL (src/db.ts:7) (gortex-pr-review)"), "{text}");
}

#[test]
fn merge_needs_review_md_first() {
    let mut repo = Repo::new();
    repo.accepted_plan();
    piped(&mut repo, &json!([]));
    let out = repo.run(&["test", "merge", "code-review"]);
    assert_eq!(out["ok"], false);
    assert!(out["reason"].as_str().unwrap().contains("test review --from"), "{out}");
}
