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
        // a flat baseline floors sigma at 5% of the mean: 11.6 is beyond 3 sigma, 11.0 is not
        ([vec![10.0; 6], vec![11.6]].concat(), 3),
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
    assert_eq!(
        out["metrics"][0],
        json!({"metric": "ci_test_failure_rate", "tier": 3, "action": "propose", "latest": 20.0, "n": 11, "next": "sdlc maintain propose ci_test_failure_rate"})
    );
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

#[test]
fn watch_names_the_last_released_feature() {
    let repo = Repo::new();
    series(&repo, "m", &with(&[10.0]));
    assert!(repo.run(&["maintain", "watch"]).get("slug").is_none());
    for (slug, ts) in [("old", "2026-09-01"), ("new", "2026-10-01"), ("never", "")] {
        repo.write(&format!("sdlc/{slug}/intent.md"), "# Intent: x\n");
        if !ts.is_empty() {
            let deploys = json!({"deployments": [{"env": "staging", "ts": "2026-12-01", "sha": "a"}, {"env": "production", "ts": ts, "sha": "b"}]});
            repo.write(&format!("sdlc/{slug}/deploy.json"), &deploys.to_string());
        }
    }
    assert_eq!(repo.run(&["maintain", "watch"])["slug"], "new");
}

#[test]
fn watch_gives_each_metric_its_next_step() {
    let repo = Repo::new();
    let mut lines = vec![];
    for (name, values) in [("calm", with(&[10.0])), ("hot", with(&[20.0])), ("warm", with(&[12.0, 10.0, 12.0]))] {
        lines.extend(values.iter().map(|v| json!({"metric": name, "value": v}).to_string()));
    }
    repo.write("sdlc/metrics.jsonl", &(lines.join("\n") + "\n"));
    let out = repo.run(&["maintain", "watch"]);
    let next = |i: usize| out["metrics"][i]["next"].as_str().unwrap_or("").to_owned();
    assert_eq!(next(0), "nothing to do");
    assert_eq!(next(1), "sdlc maintain propose hot");
    assert!(next(2).contains("sdlc:diagnose") && next(2).contains("warm"), "{}", next(2));
}

#[test]
fn ingest_requires_a_metric_and_a_finite_value() {
    let repo = Repo::new();
    assert_eq!(
        repo.run(&["maintain", "ingest", "--value", "1"])["reason"],
        "maintain ingest needs a metric name: `sdlc maintain ingest <metric> --value <number>`"
    );
    assert_eq!(repo.run(&["maintain", "ingest", "m"])["reason"], "maintain ingest needs a finite --value for m");
    for bad in ["NaN", "inf", "-1e999"] {
        assert_eq!(repo.run(&["maintain", "ingest", "m", "--value", bad])["ok"], false, "{bad}");
    }
    assert!(!repo.path("sdlc/metrics.jsonl").exists());
}

#[test]
fn readings_skip_values_that_are_not_finite_numbers() {
    let repo = Repo::new();
    let mut lines: Vec<String> = with(&[10.0]).iter().map(|v| json!({"metric": "m", "value": v}).to_string()).collect();
    lines.extend(["{\"metric\": \"m\", \"value\": null}".to_owned(), "{\"metric\": \"m\"}".to_owned(), "{\"metric\": \"m\", \"value\": \"x\"}".to_owned()]);
    repo.write("sdlc/metrics.jsonl", &(lines.join("\n") + "\n"));
    assert_eq!(m::readings(&repo.ctx, Some("m")).unwrap(), vec![("m".to_owned(), with(&[10.0]))]);
}

/// A flat baseline has no spread: sigma is floored at 5% of |mean| (1e-6 when the mean is 0), so one small blip is not a
/// 3-sigma breach.
#[test]
fn a_blip_on_a_flat_series_is_not_automatically_tier_three() {
    let flat = vec![10.0; 6];
    assert_eq!(m::tier(&[flat.clone(), vec![11.0]].concat(), 30, "both"), 0);
    assert_eq!(m::tier(&[flat.clone(), vec![11.6]].concat(), 30, "both"), 3);
    assert_eq!(m::tier(&[flat, vec![10.0]].concat(), 30, "both"), 0);
    assert_eq!(m::tier(&[vec![0.0; 6], vec![0.001]].concat(), 30, "both"), 3);
}

#[test]
fn propose_without_a_metric_takes_the_breached_one() {
    let repo = Repo::new();
    let mut lines: Vec<String> = with(&[10.0]).iter().map(|v| json!({"metric": "calm", "value": v}).to_string()).collect();
    lines.extend(with(&[20.0]).iter().map(|v| json!({"metric": "hot", "value": v}).to_string()));
    repo.write("sdlc/metrics.jsonl", &(lines.join("\n") + "\n"));
    let out = repo.run(&["maintain", "propose"]);
    assert_eq!(out["ok"], true, "{out}");
    assert!(repo.read(&format!("sdlc/{}/intent.md", out["slug"].as_str().unwrap())).starts_with("# Intent: Incident: hot breach"));
}

#[test]
fn a_second_breach_on_the_same_day_gets_its_own_intent() {
    let repo = Repo::new();
    series(&repo, "m", &with(&[20.0]));
    let first = repo.run(&["maintain", "propose", "m"]);
    let second = repo.run(&["maintain", "propose", "m"]);
    assert_eq!(second["ok"], true, "{second}");
    assert_ne!(first["slug"], second["slug"]);
    assert!(second["slug"].as_str().unwrap().ends_with("-2"));
}
