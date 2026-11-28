mod common;

use common::Repo;
use sdlc::maintain as m;
use serde_json::json;

const BASE: [f64; 10] = [10.0, 11.0, 9.0, 10.0, 11.0, 9.0, 10.0, 10.0, 11.0, 9.0];

fn with(tail: &[f64]) -> Vec<f64> {
    BASE.iter().chain(tail).copied().collect()
}

fn series(repo: &Repo, name: &str, values: &[f64]) {
    let lines: Vec<String> =
        values.iter().enumerate().map(|(i, v)| json!({"metric": name, "value": v, "ts": format!("2026-09-{:02}", i + 1)}).to_string()).collect();
    repo.write("sdlc/metrics.jsonl", &(lines.join("\n") + "\n"));
}

fn high_cases() -> Vec<(Vec<f64>, u8)> {
    vec![
        (with(&[10.0]), 0),
        (with(&[20.0]), 3),
        (with(&[12.0, 10.0, 12.0]), 2),
        (with(&[11.5, 11.5, 10.0, 11.5, 11.5]), 1),
        (with(&[10.1; 8]), 1),
        ([vec![10.0; 6], vec![11.0]].concat(), 3),
    ]
}

#[test]
fn western_electric_rules_classify_tiers() {
    for (values, expected) in high_cases() {
        assert_eq!(m::tier(&values, 30, "both"), expected, "{values:?}");
    }
}

#[test]
fn tier_needs_enough_history() {
    assert_eq!(m::tier(&[1.0, 2.0], 30, "both"), 0);
}

#[test]
#[should_panic(expected = "unknown band side")]
fn tier_rejects_unknown_side() {
    m::tier(&with(&[1.0]), 30, "sideways");
}

#[test]
fn tier_one_sided_bands_ignore_the_good_side() {
    for (values, expected) in high_cases() {
        assert_eq!(m::tier(&values, 30, "high"), expected, "{values:?}");
        assert_eq!(m::tier(&values, 30, "low"), 0, "{values:?}");
    }
    assert_eq!(m::tier(&with(&[0.0]), 30, "low"), 3);
    assert_eq!(m::tier(&with(&[0.0]), 30, "high"), 0);
}

#[test]
fn watch_reads_bad_side_and_rejects_unknown() {
    let repo = Repo::new();
    series(&repo, "tests_passed", &with(&[20.0]));
    repo.write("sdlc/bands.toml", "[metrics.tests_passed]\nbad = \"low\"\n");
    let out = repo.run(&["maintain", "watch", "tests_passed"]);
    assert_eq!(out["metrics"][0]["tier"], 0);
    repo.write("sdlc/bands.toml", "[metrics.tests_passed]\nbad = \"sideways\"\n");
    let out = repo.run(&["maintain", "watch", "tests_passed"]);
    assert_eq!(out["reason"], "bands.toml metrics.tests_passed.bad must be one of ['both', 'high', 'low'], not 'sideways'");
}

#[test]
fn watch_reads_bands_and_reports_actions() {
    let repo = Repo::new();
    series(&repo, "ci_test_failure_rate", &with(&[20.0]));
    for v in with(&[10.0]) {
        repo.run(&["maintain", "ingest", "p95_ms", "--value", &v.to_string()]);
    }
    let out = repo.run(&["maintain", "watch"]);
    assert_eq!(out["metrics"][0], json!({"metric": "ci_test_failure_rate", "tier": 3, "action": "propose", "latest": 20.0, "n": 11}));
    assert_eq!((out["metrics"][1]["tier"].clone(), out["metrics"][1]["action"].clone()), (json!(0), json!("none")));
    assert_eq!(out["breaches"], json!(["ci_test_failure_rate"]));
    assert_eq!(out["workflow"]["name"], "sdlc:diagnose");
}

#[test]
fn watch_honours_custom_bands() {
    let repo = Repo::new();
    series(&repo, "m", &with(&[12.0, 10.0, 12.0]));
    repo.write("sdlc/bands.toml", "[metrics.m]\nwindow = 10\ntiers = [\"log\", \"propose\", \"propose\"]\n");
    let out = repo.run(&["maintain", "watch", "m"]);
    assert_eq!((out["metrics"][0]["tier"].clone(), out["metrics"][0]["action"].clone()), (json!(2), json!("propose")));
}

#[test]
fn propose_writes_intent_and_closes_loop() {
    let repo = Repo::new();
    series(&repo, "ci_test_failure_rate", &with(&[20.0]));
    let out = repo.run(&["maintain", "propose", "ci_test_failure_rate"]);
    assert_eq!(out["next"], "/sdlc:plan");
    let intent = repo.read(&format!("sdlc/{}/intent.md", out["slug"].as_str().unwrap()));
    assert!(intent.starts_with("# Intent: Incident: ci_test_failure_rate"));
    assert!(intent.contains("Control band breach: ci_test_failure_rate at tier 3, latest=20.0 over n=11 readings."));
    assert!(!intent.contains("Risk:"));
    assert_eq!(repo.run(&["plan", "check"])["ok"], false);
}

#[test]
fn propose_refuses_below_threshold() {
    let repo = Repo::new();
    series(&repo, "m", &with(&[10.0]));
    assert_eq!(repo.run(&["maintain", "propose", "m"])["reason"], "m is at tier 0 (none); propose needs the propose tier");
    assert_eq!(repo.run(&["maintain", "propose", "nope"])["reason"], "no readings for metric 'nope'");
}

#[test]
fn propose_commits_the_next_intent() {
    let mut repo = Repo::new();
    repo.on("SDLC_CHECKPOINT");
    series(&repo, "ci_test_failure_rate", &with(&[20.0]));
    let out = repo.run(&["maintain", "propose", "ci_test_failure_rate"]);
    let slug = out["slug"].as_str().unwrap();
    assert!(repo.git(&["log", "-1", "--format=%s"]).starts_with(&format!("maintain({slug}): propose — intent.md")));
}

#[test]
fn ingest_appends_metric() {
    let repo = Repo::new();
    assert_eq!(repo.run(&["maintain", "ingest", "m", "--value", "4.5"]), json!({"ok": true, "metric": "m", "value": 4.5, "stage": "maintain"}));
    let line: serde_json::Value = serde_json::from_str(repo.read("sdlc/metrics.jsonl").lines().last().unwrap()).unwrap();
    assert_eq!((line["metric"].clone(), line["value"].clone()), (json!("m"), json!(4.5)));
}

#[test]
fn lesson_appends_to_lessons_md() {
    let repo = Repo::new();
    assert_eq!(repo.run(&["maintain", "lesson", "cache the claims endpoint"])["ok"], true);
    let text = repo.read("sdlc/lessons.md");
    assert!(text.starts_with("# Lessons") && text.contains("cache the claims endpoint"));
}
