use std::collections::BTreeMap;
use xtask::{EVENTS, Report, Runner, bench, fixture, median, slower};

#[test]
fn median_of_50_per_event() {
    let dir = tempfile::tempdir().unwrap();
    let report = bench(&Runner::Shell("cat >/dev/null".into()), 50, EVENTS, dir.path()).unwrap();
    assert_eq!(report.runs, 50);
    assert_eq!(report.medians.keys().map(String::as_str).collect::<Vec<_>>(), {
        let mut e = EVENTS.to_vec();
        e.sort();
        e
    });
    assert!(report.medians.values().all(|ms| *ms > 0.0));
    assert_eq!(median(&mut [3.0, 1.0, 2.0]), 2.0);
    assert_eq!(median(&mut [4.0, 1.0, 2.0, 3.0]), 2.5);
}

#[test]
fn slower_median_fails() {
    let report = |pairs: &[(&str, f64)]| Report { runs: 50, medians: pairs.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect::<BTreeMap<_, _>>() };
    let baseline = report(&[("pre-edit", 10.0), ("pre-bash", 10.0)]);
    assert!(slower(&baseline, &report(&[("pre-edit", 9.0), ("pre-bash", 10.0)])).is_empty());
    assert_eq!(slower(&baseline, &report(&[("pre-edit", 12.0), ("pre-bash", 1.0)])), vec!["pre-edit: 12.0 ms > 10.0 ms"]);
    assert_eq!(Report::from_json(&baseline.to_json()), Some(baseline));
}

#[test]
fn fixture_has_an_accepted_plan_and_deploy_command() {
    let dir = tempfile::tempdir().unwrap();
    let root = fixture(dir.path()).unwrap();
    assert!(std::fs::read_to_string(root.join("sdlc/feat/plan.md")).unwrap().contains("Status: accepted"));
    assert!(std::fs::read_to_string(root.join(".sdlc.toml")).unwrap().contains("./deploy.sh {env}"));
}

#[test]
fn graph_build_within_post_commit_budget() {
    let root = xtask::repo_root();
    let built = std::process::Command::new(env!("CARGO")).args(["build", "-q", "--release", "-p", "sdlc"]).current_dir(&root).status().unwrap();
    assert!(built.success());
    let baseline = Report::from_json(&serde_json::from_str(&std::fs::read_to_string(root.join("xtask/bench-python.json")).unwrap()).unwrap()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let report = bench(&Runner::Bin(root.join("target/release/sdlc")), 5, EVENTS, dir.path()).unwrap();
    assert!(slower(&baseline, &report).is_empty(), "{:?}", slower(&baseline, &report));
    // Since 1.3 the post-commit hook refreshes nothing (the bundle refreshes at stage boundaries), so the graph build is
    // timed through the command that now runs it: a median of 5 cold refreshes (graph and bundle removed before each),
    // with the same environment the hook bench gives each event.
    let fixture = dir.path().join("fixture");
    let bundle = fixture.join("sdlc/knowledge");
    let mut samples = vec![];
    for _ in 0..5 {
        for out in [fixture.join(".sdlc"), bundle.clone()] {
            if out.exists() {
                std::fs::remove_dir_all(&out).unwrap();
            }
        }
        let start = std::time::Instant::now();
        let out = std::process::Command::new(root.join("target/release/sdlc"))
            .args(["knowledge", "refresh"])
            .current_dir(&fixture)
            .env("CLAUDE_PLUGIN_ROOT", root.join("plugin"))
            .env("CLAUDE_PROJECT_DIR", &fixture)
            .env("SDLC_CHECKPOINT", "off")
            .env_remove("GIT_DIR")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    }
    let ms = median(&mut samples);
    let budget = baseline.medians["post-commit"];
    assert!(ms < budget, "refresh median {ms:.1} ms over {samples:?}, more than the Python post-commit's {budget:.1} ms");
    let graph = std::fs::read_to_string(fixture.join(".sdlc/graph.json")).expect("the refresh built the graph");
    assert!(graph.contains("src_app_core_run"), "the graph names the fixture's code");
}
