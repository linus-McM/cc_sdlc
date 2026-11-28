mod common;

use common::Repo;
use serde_json::json;

fn fake_claude(repo: &mut Repo) {
    repo.write("bin/claude", "#!/bin/sh\necho \"$@\" > \"$CLAUDE_ARGS_LOG\"\necho '{\"result\": \"done\"}'\n");
    std::process::Command::new("chmod").args(["755", repo.path("bin/claude").to_str().unwrap()]).status().unwrap();
    let (bin, log) = (repo.path("bin/claude").to_string_lossy().into_owned(), repo.path("args.log").to_string_lossy().into_owned());
    repo.ctx.env.set("SDLC_CLAUDE_BIN", bin);
    repo.ctx.env.set("CLAUDE_ARGS_LOG", log);
}

fn write_eval(repo: &Repo, name: &str, check: &str) {
    repo.write(&format!("evals/{name}.json"), &json!({"prompt": format!("do {name}"), "allowed_tools": ["Read"], "checks": [check]}).to_string());
}

#[test]
fn evals_run_all_and_gate_on_threshold() {
    let mut repo = Repo::new();
    fake_claude(&mut repo);
    write_eval(&repo, "a", "true");
    write_eval(&repo, "b", "false");
    let out = repo.run(&["test", "evals"]);
    assert_eq!(out["ok"], false);
    assert_eq!(out["reason"], "pass rate 0.50 below threshold 1.0");
    assert_eq!(out["pass_rate"], 0.5);
    assert_eq!(out["results"].as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap()).collect::<Vec<_>>(), vec!["a", "b"]);
    assert!(repo.read("args.log").contains("--allowedTools Read"));
    assert_eq!(repo.json("sdlc/evals-report.json")["pass_rate"], 0.5);
}

#[test]
fn evals_pass_when_all_checks_green() {
    let mut repo = Repo::new();
    fake_claude(&mut repo);
    write_eval(&repo, "a", "true");
    let out = repo.run(&["test", "evals"]);
    assert_eq!(out["ok"], true);
    assert_eq!(out["pass_rate"], 1.0);
    assert!(out.get("legacy").is_none());
}

#[test]
fn evals_without_suite_is_a_clear_failure() {
    let repo = Repo::new();
    assert_eq!(repo.run(&["test", "evals"])["reason"], "no evals/*.json found; write one per real task with its prompt and checks");
}

#[test]
fn installed_legacy_workflow_reported() {
    let mut repo = Repo::new();
    fake_claude(&mut repo);
    write_eval(&repo, "a", "true");
    repo.write(".github/workflows/agent-evals.yml", "jobs:\n  evals:\n    steps:\n      - run: python3 \"$SDLC_PLUGIN/scripts/sdlc.py\" test evals\n");
    let out = repo.run(&["test", "evals"]);
    assert_eq!(out["ok"], true);
    assert_eq!(
        out["legacy"],
        json!({"workflows": [".github/workflows/agent-evals.yml"], "next": "replace the Python call with the plugin launcher from templates/agent-evals.yml"})
    );
}

#[test]
fn agent_evals_template_calls_binary() {
    let text = std::fs::read_to_string(common::plugin_dir().join("templates/agent-evals.yml")).unwrap();
    let run = text.lines().map(str::trim).find(|l| l.starts_with("run:") && l.contains("test evals")).expect("a run step for the evals");
    assert_eq!(run, r#"run: '"$SDLC_PLUGIN/bin/sdlc" test evals'"#, "the whole command is one single-quoted YAML scalar");
    assert!(!text.contains("python") && !text.contains("sdlc.py"));
}
