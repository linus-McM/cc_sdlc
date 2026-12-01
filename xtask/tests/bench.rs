use std::collections::BTreeMap;
use xtask::{EVENTS, Report, Runner, bench, fixture, median, slower};

#[test]
fn median_of_50_per_event() {
    let dir = tempfile::tempdir().unwrap();
    let report = bench(&Runner::Shell("cat >/dev/null".into()), 50, &EVENTS, dir.path()).unwrap();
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
    let report = bench(&Runner::Bin(xtask::release_bin(&root)), 5, &EVENTS, dir.path()).unwrap();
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
        let out = std::process::Command::new(xtask::release_bin(&root))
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

/// The line runner times the exact hooks.json command through `sh -c`, with CLAUDE_PLUGIN_ROOT at a plugin dir whose
/// bin/sdlc is the binary under test; its medians are reported as `line:<event>` beside the bare binary's.
#[test]
fn line_runner_times_the_hooks_json_command() {
    let dir = tempfile::tempdir().unwrap();
    let fake = dir.path().join("fake-sdlc");
    std::fs::write(&fake, "#!/bin/sh\n[ \"$1 $2\" = \"hook pre-edit\" ] || exit 3\ncat >/dev/null\n").unwrap();
    std::process::Command::new("chmod").args(["755", fake.to_str().unwrap()]).status().unwrap();
    let runner = Runner::line(&fake, &dir.path().join("scratch")).unwrap();
    let report = bench(&runner, 5, &["pre-edit"], &dir.path().join("scratch")).unwrap();
    assert_eq!(report.medians.keys().collect::<Vec<_>>(), ["line:pre-edit"]);
    let mut both = Report { runs: 5, medians: [("pre-edit".to_owned(), 3.0)].into() };
    both.merge(&report);
    assert_eq!(both.medians.len(), 2);
    let fast = Report { runs: 5, medians: [("line:pre-edit".to_owned(), 3.9)].into() };
    assert_eq!(xtask::over_target(&fast), None);
    let slow = Report { runs: 5, medians: [("line:pre-edit".to_owned(), 4.2)].into() };
    assert_eq!(xtask::over_target(&slow).as_deref(), Some("line:pre-edit: 4.2 ms (4.2 ms over the sh floor), target < 4.0 ms"));
    // A host whose `sh -c` alone takes 4 ms (bash as sh on macOS) is judged on what the line adds to that floor.
    let floored = Report { runs: 5, medians: [("line:pre-edit".to_owned(), 5.0), (xtask::SH_FLOOR.to_owned(), 4.1)].into() };
    assert_eq!(xtask::over_target(&floored), None);
    let floor = bench(&Runner::Shell("exec true".into()), 3, &[xtask::SH_FLOOR], &dir.path().join("floor")).unwrap();
    assert!(floor.medians[xtask::SH_FLOOR] > 0.0);
}

/// The bench also times the tool-use line as it was before 1.3 (install or verify `sdlc --version` on every call, then
/// exec), reported as `verify-line:<event>`, so the report shows what the spawn-free line saves.
#[test]
fn verifying_line_times_the_old_tool_use_line() {
    let dir = tempfile::tempdir().unwrap();
    let fake = dir.path().join("fake-sdlc");
    let ran = dir.path().join("ran");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo 'sdlc {}'; exit 0; }}\n[ \"$1 $2\" = \"hook pre-edit\" ] || exit 3\ncat >/dev/null\ntouch '{}'\n",
            env!("CARGO_PKG_VERSION"),
            ran.display()
        ),
    )
    .unwrap();
    std::process::Command::new("chmod").args(["755", fake.to_str().unwrap()]).status().unwrap();
    let old = sdlc::launcher::verifying_hook(env!("CARGO_PKG_VERSION"), "pre-edit");
    assert!(old.contains("--version") && old.ends_with(r#"exec "$D/sdlc" hook pre-edit"#), "{old}");
    let runner = Runner::verifying_line(&fake, &dir.path().join("scratch")).unwrap();
    let report = bench(&runner, 3, &["pre-edit"], &dir.path().join("scratch")).unwrap();
    assert_eq!(report.medians.keys().collect::<Vec<_>>(), ["verify-line:pre-edit"]);
    assert!(ran.exists(), "the version matched, so the old line ran the hook without downloading");
    let both = Report { runs: 3, medians: [("line:pre-edit".to_owned(), 5.0), ("verify-line:pre-edit".to_owned(), 11.5)].into() };
    assert_eq!(xtask::saving(&both).as_deref(), Some("line:pre-edit 5.0 ms against verify-line:pre-edit 11.5 ms: 6.5 ms saved per tool call"));
    assert_eq!(xtask::saving(&report), None);
}

/// A target miss is reported as one, not as a baseline regression, and needs no baseline.
#[test]
fn failures_label_baseline_regressions_and_target_misses_apart() {
    let slow = Report { runs: 5, medians: [("line:pre-edit".to_owned(), 4.2), ("pre-edit".to_owned(), 3.0)].into() };
    assert_eq!(xtask::failures(None, &slow), ["over the target: line:pre-edit: 4.2 ms (4.2 ms over the sh floor), target < 4.0 ms"]);
    let base = Report { runs: 5, medians: [("pre-edit".to_owned(), 2.0)].into() };
    assert_eq!(
        xtask::failures(Some(&base), &slow),
        ["slower than the baseline: pre-edit: 3.0 ms > 2.0 ms", "over the target: line:pre-edit: 4.2 ms (4.2 ms over the sh floor), target < 4.0 ms"]
    );
}
