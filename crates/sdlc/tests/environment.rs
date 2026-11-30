//! Environment and config: timeouts, process groups, root discovery, toolchain detection and config warnings.
mod common;

use common::Repo;
use sdlc::project;
use serde_json::json;
use std::time::{Duration, Instant};

/// Every external call is bounded unless the caller says otherwise: a hung tool never holds a verdict for ever.
#[test]
fn opts_default_has_a_timeout() {
    assert_eq!(project::Opts::default().timeout, Some(Duration::from_secs(30)));
    assert_eq!(project::LONG_TIMEOUT, Duration::from_secs(300));
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill").args(["-0", pid]).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success())
}

/// A test command that leaves a server running in the background (a dev server, a watcher) does not leave it behind:
/// the command runs in its own process group and the group is killed when the command exits.
#[test]
fn test_commands_leave_no_processes_behind() {
    let repo = Repo::new();
    let out = sdlc::build::run_cmd(&repo.ctx, "sleep 30 >/dev/null 2>&1 & echo $! > server.pid; echo started");
    assert_eq!(out["exit"], 0, "{out:?}");
    let pid = repo.read("server.pid").trim().to_owned();
    let deadline = Instant::now() + Duration::from_secs(3);
    while alive(&pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(&pid), "the background server {pid} outlived its test command");
}

/// `[commands] timeout` bounds a configured command; the whole group goes with it.
#[test]
fn configured_commands_time_out() {
    let repo = Repo::new();
    repo.toml_config(&[("commands", &[("timeout", json!(1))])]);
    let start = Instant::now();
    let out = sdlc::build::run_cmd(&repo.ctx, "sleep 20 & echo $! > server.pid; sleep 20");
    assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());
    assert_eq!(out["exit"], 124, "{out:?}");
    let pid = repo.read("server.pid").trim().to_owned();
    std::thread::sleep(Duration::from_millis(200));
    assert!(!alive(&pid), "the timed-out command's child {pid} is still running");
}

/// `claude -p` for an eval is bounded by `[evals] timeout`.
#[test]
fn eval_agent_times_out() {
    let mut repo = Repo::new();
    repo.write("bin/claude", "#!/bin/sh\nsleep 20\n");
    std::process::Command::new("chmod").args(["755", repo.path("bin/claude").to_str().unwrap()]).status().unwrap();
    let bin = repo.path("bin/claude").to_string_lossy().into_owned();
    repo.ctx.env.set("SDLC_CLAUDE_BIN", bin);
    repo.write("evals/a.json", &json!({"prompt": "p", "checks": ["true"]}).to_string());
    repo.toml_config(&[("evals", &[("timeout", json!(1))])]);
    let start = Instant::now();
    let out = repo.run(&["test", "evals"]);
    assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());
    assert_eq!(out["results"][0]["agent_exit"], 124, "{out}");
}

fn commands_after_plan_new(files: &[(&str, &str)]) -> (serde_json::Value, serde_json::Value) {
    let repo = Repo::new();
    for (rel, text) in files {
        repo.write(rel, text);
    }
    let out = repo.run(&["plan", "new", "Feat"]);
    assert_eq!(out["ok"], true, "{out}");
    (project::config(&repo.ctx).unwrap()["commands"].clone(), out)
}

/// A fresh Bun project gets commands that run in it with no edits: the lockfile names the package manager, the scripts
/// name the commands, and a typecheck script joins the lint line.
#[test]
fn new_config_detects_a_bun_project() {
    let pkg = json!({"scripts": {"test": "bun test", "lint": "eslint .", "build": "vite build", "typecheck": "tsc --noEmit"}}).to_string();
    let (commands, out) = commands_after_plan_new(&[("package.json", &pkg), ("bun.lock", "{}")]);
    assert_eq!(commands["test"], "bun run test");
    assert_eq!(commands["lint"], "bun run lint && bun run typecheck");
    assert_eq!(commands["build"], "bun run build");
    assert_eq!(commands["test_one"], "bun run test {selector}");
    assert_eq!(out["config"], json!({"written": ".sdlc.toml", "toolchain": "bun"}), "{out}");
}

#[test]
fn new_config_picks_the_package_manager_from_the_lockfile() {
    let pkg = json!({"scripts": {"test": "vitest run", "check": "tsc -p ."}}).to_string();
    for (lock, pm) in [("pnpm-lock.yaml", "pnpm"), ("yarn.lock", "yarn"), ("bun.lockb", "bun"), ("package-lock.json", "npm")] {
        let (commands, _) = commands_after_plan_new(&[("package.json", &pkg), (lock, "x")]);
        assert_eq!(commands["test"], format!("{pm} run test"), "{lock}");
        assert_eq!(commands["lint"], format!("{pm} run check"), "a tsc script is the typecheck: {lock}");
        assert_eq!(commands["build"], "", "{lock}");
    }
    let (commands, _) = commands_after_plan_new(&[("package.json", &pkg)]);
    assert_eq!((commands["test"].clone(), commands["test_one"].clone()), (json!("npm run test"), json!("npm run test -- {selector}")));
    let stub = json!({"scripts": {"test": "echo \"Error: no test specified\" && exit 1"}}).to_string();
    let (commands, _) = commands_after_plan_new(&[("package.json", &stub), ("bun.lock", "{}")]);
    assert_eq!(commands["test"], "bun test", "npm's placeholder is no test script; Bun has its own runner");
}

#[test]
fn new_config_detects_rust_go_and_python() {
    let (commands, out) = commands_after_plan_new(&[("Cargo.toml", "[package]\nname = \"x\"\n")]);
    assert_eq!(
        (commands["test"].clone(), commands["lint"].clone(), commands["build"].clone()),
        (json!("cargo test"), json!("cargo clippy --all-targets -- -D warnings"), json!("cargo build"))
    );
    assert_eq!(out["config"]["toolchain"], "cargo");
    let (commands, _) = commands_after_plan_new(&[("go.mod", "module x\n")]);
    assert_eq!((commands["test"].clone(), commands["lint"].clone()), (json!("go test ./..."), json!("go vet ./...")));
    let (commands, _) = commands_after_plan_new(&[("pyproject.toml", "[project]\nname = \"x\"\n")]);
    assert_eq!((commands["test"].clone(), commands["lint"].clone()), (json!("pytest -q"), json!("ruff check .")));
    let (commands, out) = commands_after_plan_new(&[]);
    assert_eq!(commands["test"], "pytest -q", "nothing detected: the defaults");
    assert_eq!(out["config"], json!({"written": ".sdlc.toml", "toolchain": null}));
}

/// Detection only fills a new .sdlc.toml; an existing one is never rewritten.
#[test]
fn existing_config_is_left_alone() {
    let repo = Repo::new();
    repo.commands(&[("test", "make check")]);
    repo.write("Cargo.toml", "[package]\nname = \"x\"\n");
    let out = repo.run(&["plan", "new", "Feat"]);
    assert!(out.get("config").is_none(), "{out}");
    assert_eq!(repo.read(".sdlc.toml"), "[commands]\ntest = \"make check\"\n");
}

const STALE_CONFIG: &str = r#"top = 1
[commands]
tset = "x"
[knowledge]
artifact_skew_seconds = 300
[workflows.min_risk]
plan = "low"
[deploy.environments]
qa = "ask"
[workflows.env]
CLAUDE_CODE_WORKFLOWS_X = "1"
[nope]
a = 1
"#;

/// Keys sdlc does not know are named, not silently ignored; keys an older version used say when they went and to delete
/// them. Tables whose keys are the user's own (environments, env vars, skill overrides, per-stage budgets) take any key.
#[test]
fn unknown_and_removed_keys_are_warned_about() {
    let repo = Repo::new();
    repo.write(".sdlc.toml", STALE_CONFIG);
    let warnings = project::config_warnings(&repo.ctx);
    assert_eq!(
        warnings,
        vec![
            "top is not a known .sdlc.toml key; check the spelling (sdlc ignores it)",
            "[commands] tset is not a known .sdlc.toml key; check the spelling (sdlc ignores it)",
            "[knowledge] artifact_skew_seconds was removed in 1.0.0 (sdlc builds its own graph); delete it",
            "[workflows.min_risk] was removed in 0.11.0 ([workflows.run] switches each stage's workflow on); delete it",
            "[nope] is not a known .sdlc.toml table; check the spelling (sdlc ignores it)",
        ]
    );
    let out = repo.run(&["plan", "new", "Feat"]);
    assert_eq!(out["config_warnings"].as_array().map(Vec::len), Some(5), "{out}");
    repo.write(".sdlc.toml", "[commands]\ntest = \"cargo test\"\n[deploy.environments]\nqa = \"ask\"\n");
    assert!(project::config_warnings(&repo.ctx).is_empty());
    assert!(repo.run(&["design", "new"]).get("config_warnings").is_none());
}

#[test]
fn session_start_names_config_warnings() {
    let repo = Repo::new();
    repo.write(".sdlc.toml", STALE_CONFIG);
    let out = sdlc::hooks::session_start(&json!({"cwd": repo.root}), &repo.ctx).unwrap().unwrap();
    let text = out["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
    assert!(text.contains("sdlc config: ") && text.contains("[workflows.min_risk] was removed") && text.contains("[nope]"), "{text}");
}

/// A missing optional tool is named on the first stage entry of a session, not on every one; a new session names it again.
/// A missing required step (the graph, the bundle) is named every time.
#[test]
fn missing_optional_tools_are_reported_once_per_session() {
    let mut repo = Repo::new();
    repo.accepted_intent();
    repo.knowledge();
    repo.on("SDLC_PACKS");
    let start = |id: &str| sdlc::hooks::session_start(&json!({"cwd": repo.root, "session_id": id}), &repo.ctx).unwrap();
    start("s1");
    let out = repo.run(&["design", "new"]);
    assert!(out["knowledge"]["reason"].as_str().unwrap().contains("graph"), "required steps first: {out}");
    let out = repo.run(&["design", "new"]);
    assert!(out["knowledge"]["reason"].as_str().unwrap().contains("graph"), "still missing, still said: {out}");
    repo.run(&["knowledge", "bootstrap"]);
    let out = repo.run(&["design", "new"]);
    assert!(out["knowledge"]["reason"].as_str().unwrap().contains("repomix"), "{out}");
    assert!(repo.run(&["design", "new"]).get("knowledge").is_none(), "said once this session");
    start("s2");
    let out = repo.run(&["design", "new"]);
    assert!(out["knowledge"]["reason"].as_str().unwrap().contains("repomix"), "a new session hears it again: {out}");
}

/// The project root is the nearest directory holding `.sdlc.toml`, else the git top level, else where the call started.
#[test]
fn root_is_discovered_from_a_subdirectory() {
    let repo = Repo::new();
    let deep = repo.path("src/app/deep");
    std::fs::create_dir_all(&deep).unwrap();
    assert_eq!(project::discover_root(&deep), repo.root, "no .sdlc.toml: the git top level");
    repo.write(".sdlc.toml", "");
    assert_eq!(project::discover_root(&deep), repo.root);
    repo.write("src/.sdlc.toml", "");
    assert_eq!(project::discover_root(&deep), repo.path("src"), "the nearest .sdlc.toml wins");
    let loose = repo.tmp.path().join("loose/dir");
    std::fs::create_dir_all(&loose).unwrap();
    assert_eq!(project::discover_root(&loose), loose, "neither: where the call started");
}

/// A hook whose session started in a subdirectory still guards the project: the protected path is judged from the root.
#[test]
fn hooks_find_the_root_from_a_subdirectory_cwd() {
    let mut repo = Repo::new();
    repo.toml_config(&[("build", &[("protected_paths", json!(["frozen/**"]))])]);
    let sub = repo.path("src/app");
    std::fs::create_dir_all(&sub).unwrap();
    repo.ctx.env.set("CLAUDE_PROJECT_DIR", sub.to_string_lossy());
    let payload = json!({"tool_name": "Edit", "cwd": sub, "tool_input": {"file_path": repo.path("frozen/a.py")}}).to_string();
    let out = sdlc::hooks::entry_for("pre-edit", &payload, &repo.ctx).expect("the hook runs from a subdirectory");
    assert!(out.contains("\"deny\""), "{out}");
}
