mod common;

use common::{INTENT_BODY, Repo, SPEC_BODY};
use serde_json::json;

const HANDOVER: &str = "sdlc/feat/HANDOVER.md";
const RESUME: &str = "To resume in a fresh session, read this file and the artifact above.";

#[test]
fn accept_writes_the_handover() {
    let repo = Repo::new();
    repo.run(&["plan", "new", "Feat"]);
    repo.fill("sdlc/feat/intent.md", INTENT_BODY);
    assert_eq!(repo.run(&["plan", "accept"])["handover"], HANDOVER);
    let text = repo.read(HANDOVER);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "# Handover: Feat");
    assert!(lines.iter().any(|l| l.contains("plan accept")));
    assert!(lines.contains(&"Artifact: sdlc/feat/intent.md"));
    assert!(lines.contains(&"Next: /sdlc:design"));
    assert!(lines.contains(&"- none"));
    assert_eq!(*lines.last().unwrap(), RESUME);
    assert!(lines.len() < 25);
}

#[test]
fn open_items_come_from_spec_concerns() {
    let repo = Repo::new();
    repo.accepted_intent();
    repo.run(&["design", "new"]);
    repo.fill("sdlc/feat/spec.md", SPEC_BODY);
    repo.fill("sdlc/feat/spec.md", &[("Concerns", "- PII in logs: redacted at the logger")]);
    assert_eq!(repo.run(&["design", "accept"])["ok"], true);
    let text = repo.read(HANDOVER);
    assert!(text.contains("\n- PII in logs: redacted at the logger\n"));
    assert!(text.contains("/sdlc:build"));
}

#[test]
fn review_overwrites_with_findings() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.tested();
    repo.write("sdlc/feat/review.md", "# Review\n\n## Bugs\n- none\n\n## Security\n- none\n\n## Compliance\n- R1: met, tests/test_feat.py\n- Nit: name\n");
    assert_eq!(repo.run(&["test", "review"])["handover"], HANDOVER);
    let text = repo.read(HANDOVER);
    assert!(text.contains("test review") && !text.contains("plan accept"));
    assert!(text.contains("- Compliance: Nit: name"));
    assert!(text.contains("complete: the feature is built, tested and reviewed") && text.contains("/sdlc:deploy is optional"));
}

#[test]
fn handover_lands_in_the_checkpoint_commit() {
    let mut repo = Repo::new();
    repo.on("SDLC_CHECKPOINT");
    repo.accepted_intent();
    assert!(repo.git(&["show", "--name-only", "--format=", "HEAD"]).split_whitespace().any(|f| f == HANDOVER));
}

#[test]
fn handover_can_be_turned_off() {
    let repo = Repo::new();
    repo.toml_config(&[("checkpoint", &[("handover", json!(false))])]);
    repo.run(&["plan", "new", "Feat"]);
    repo.fill("sdlc/feat/intent.md", INTENT_BODY);
    let out = repo.run(&["plan", "accept"]);
    assert_eq!(out["ok"], true);
    assert!(out.get("handover").is_none());
    assert!(!repo.path(HANDOVER).exists());
}

#[test]
fn a_failed_handover_does_not_fail_the_boundary() {
    let repo = Repo::new();
    repo.run(&["plan", "new", "Feat"]);
    repo.fill("sdlc/feat/intent.md", INTENT_BODY);
    std::fs::create_dir_all(repo.path(HANDOVER)).unwrap();
    let out = repo.run(&["plan", "accept"]);
    assert_eq!(out["ok"], true);
    assert_eq!(out["handover"]["ok"], false);
    assert!(out["handover"]["reason"].as_str().unwrap().starts_with("handover not written: "));
}

#[test]
fn handover_boundaries_come_from_the_command_table() {
    use sdlc::{cli, handover};
    for (stage, action) in [("plan", "accept"), ("design", "accept"), ("build", "accept"), ("test", "review"), ("deploy", "record")] {
        assert!(handover::boundary(stage, Some(action)), "{stage} {action}");
        assert!(cli::boundary(stage, Some(action)).is_some(), "{stage} {action}");
    }
    for (stage, action) in [("maintain", "propose"), ("maintain", "lesson"), ("knowledge", "refresh"), ("build", "red"), ("plan", "new")] {
        assert!(!handover::boundary(stage, Some(action)), "{stage} {action}");
    }
    let refreshing: Vec<(&str, Option<&str>)> = cli::COMMANDS.iter().filter(|c| c.refresh).map(|c| (c.stage, c.action)).collect();
    assert_eq!(refreshing, [("test", Some("review")), ("deploy", Some("record")), ("maintain", Some("lesson"))]);
    assert!(cli::COMMANDS.iter().all(|c| c.boundary.is_some() || !(c.handover || c.refresh)));
}
