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
    let out = sdlc::build::run_test(&repo.ctx, "sleep 30 >/dev/null 2>&1 & echo $! > server.pid; echo started");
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
    let out = sdlc::build::run_test(&repo.ctx, "sleep 20 & echo $! > server.pid; sleep 20");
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
/// name the commands, and a typecheck script is `[commands] typecheck`, apart from lint.
#[test]
fn new_config_detects_a_bun_project() {
    let pkg = json!({"scripts": {"test": "bun test", "lint": "eslint .", "build": "vite build", "typecheck": "tsc --noEmit"}}).to_string();
    let (commands, out) = commands_after_plan_new(&[("package.json", &pkg), ("bun.lock", "{}")]);
    assert_eq!(commands["test"], "bun run test");
    assert_eq!(commands["lint"], "bun run lint");
    assert_eq!(commands["typecheck"], "bun run typecheck");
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
        assert_eq!(commands["typecheck"], format!("{pm} run check"), "a tsc script is the typecheck: {lock}");
        assert_eq!(commands["lint"], "", "{lock}");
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

/// Config warnings are said once a session: a compaction or resume of the same session does not repeat them, a new
/// session (or a cleared one) hears them again, and a key added since is named on its own.
#[test]
fn session_start_says_config_warnings_once() {
    let repo = Repo::new();
    repo.write(".sdlc.toml", "top = 1\n");
    let start = |id: &str, source: &str| {
        let out = sdlc::hooks::session_start(&json!({"cwd": repo.root, "session_id": id, "source": source}), &repo.ctx).unwrap();
        out.and_then(|o| o["hookSpecificOutput"]["additionalContext"].as_str().map(str::to_owned)).unwrap_or_default()
    };
    assert!(start("s1", "startup").contains("top is not"));
    assert!(!start("s1", "compact").contains("sdlc config"), "compaction is the same session");
    assert!(!start("s1", "resume").contains("sdlc config"), "a resume is the same session");
    repo.write(".sdlc.toml", "top = 1\nother = 2\n");
    let text = start("s1", "compact");
    assert!(text.contains("other is not") && !text.contains("top is not"), "{text}");
    assert!(start("s1", "clear").contains("top is not"), "a cleared context hears it again");
    assert!(start("s2", "startup").contains("top is not"), "a new session hears it again");
}

/// A table where sdlc expects a value, or a value where it expects a table, is named rather than silently ignored.
#[test]
fn a_table_in_place_of_a_value_is_warned_about() {
    let repo = Repo::new();
    repo.write(".sdlc.toml", "deploy = 1\n[commands.test]\nrun = \"x\"\n");
    assert_eq!(
        project::config_warnings(&repo.ctx),
        vec![
            "deploy is a value; .sdlc.toml expects a table there (sdlc ignores it)",
            "[commands.test] is a table; .sdlc.toml expects a value there (sdlc ignores it)",
        ]
    );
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

/// The project root is the nearest directory holding `.sdlc.toml` or `.git`, else where the call started.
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

/// The spec's bound for builds: `[commands]` lines get 300 s unless `[commands] timeout` says otherwise.
#[test]
fn commands_default_to_the_build_timeout() {
    assert_eq!(sdlc::build::COMMAND_TIMEOUT, 300);
    assert_eq!(project::get(&project::defaults(), &["commands", "timeout"]), Some(&json!(300)));
}

/// Only the test command runs in its own process group: a lint, build, eval check or rollback that starts a server
/// in the background leaves it running.
#[test]
fn only_test_commands_kill_their_process_group() {
    let repo = Repo::new();
    let bg = |file: &str| format!("sleep 30 >/dev/null 2>&1 & echo $! > {file}");
    repo.commands(&[("test", &bg("test.pid")), ("lint", &bg("lint.pid"))]);
    let conf = project::config(&repo.ctx).unwrap();
    let rows = sdlc::build::run_checks(&repo.ctx, &conf, &["test", "lint"]);
    assert_eq!(rows.len(), 2, "{rows:?}");
    let out = sdlc::build::run_cmd(&repo.ctx, &bg("other.pid"));
    assert_eq!(out["exit"], 0, "{out:?}");
    let (test, lint, other) = (repo.read("test.pid").trim().to_owned(), repo.read("lint.pid").trim().to_owned(), repo.read("other.pid").trim().to_owned());
    std::thread::sleep(Duration::from_millis(200));
    let (lint_alive, other_alive) = (alive(&lint), alive(&other));
    for pid in [&lint, &other] {
        let _ = std::process::Command::new("kill").arg(pid).status();
    }
    assert!(!alive(&test), "the test command's server {test} outlived it");
    assert!(lint_alive && other_alive, "a non-test command's background process was killed");
}

/// The binary finds the project root when started in a subdirectory.
#[test]
fn cli_finds_the_root_from_a_subdirectory() {
    let repo = Repo::new();
    repo.write(".sdlc.toml", "[commands]\ntest = \"true\"\n");
    let sub = repo.path("src/app");
    std::fs::create_dir_all(&sub).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_sdlc"))
        .args(["plan", "new", "Feat"])
        .current_dir(&sub)
        .env_clear()
        .envs(repo.ctx.env.vars())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(repo.path("sdlc/feat/intent.md").exists(), "the feature lands at the root");
    assert!(!sub.join("sdlc").exists() && !sub.join(".sdlc.toml").exists());
}

/// Compaction runs SessionStart again in the same session: a missing optional tool already named stays said; a fresh
/// session names it again.
#[test]
fn compaction_keeps_what_was_said() {
    let mut repo = Repo::new();
    repo.accepted_intent();
    repo.knowledge();
    repo.on("SDLC_PACKS");
    repo.run(&["knowledge", "bootstrap"]);
    let start = |id: &str, source: &str| sdlc::hooks::session_start(&json!({"cwd": repo.root, "session_id": id, "source": source}), &repo.ctx).unwrap();
    start("s1", "startup");
    assert!(repo.run(&["design", "new"])["knowledge"]["reason"].as_str().unwrap().contains("repomix"));
    start("s1", "compact");
    assert!(repo.run(&["design", "new"]).get("knowledge").is_none(), "compaction is the same session");
    start("s2", "startup");
    assert!(repo.run(&["design", "new"])["knowledge"]["reason"].as_str().unwrap().contains("repomix"), "a new session hears it again");
}

/// A child sees the bound it runs under in SDLC_CALL_TIMEOUT (seconds), so a test can tell which bound a call site chose.
#[test]
fn a_child_sees_its_timeout() {
    let repo = Repo::new();
    let seen = |opts: project::Opts| project::run_cmd(&repo.ctx, &["sh", "-c", "echo ${SDLC_CALL_TIMEOUT:-none}"], opts).stdout.trim().to_owned();
    assert_eq!(seen(project::Opts::default()), "30");
    assert_eq!(seen(project::Opts::long()), "300");
    assert_eq!(seen(project::Opts { timeout: None, ..project::Opts::default() }), "none");
}

/// A Claude Code linked worktree lives inside the main checkout (`.claude/worktrees/<name>`). Without its own
/// `.sdlc.toml` its root is its own top level, never the parent checkout that holds one.
#[test]
fn root_discovery_stops_at_the_checkout_boundary() {
    let repo = Repo::new();
    repo.write(".sdlc.toml", "[commands]\ntest = \"true\"\n");
    let wt = repo.path(".claude/worktrees/w");
    std::fs::create_dir_all(wt.join("src/app")).unwrap();
    std::fs::write(wt.join(".git"), "gitdir: /elsewhere\n").unwrap();
    assert_eq!(project::discover_root(&wt.join("src/app")), wt, "the worktree's own top level");
    assert_eq!(project::discover_root(&wt), wt);
    std::fs::write(wt.join(".sdlc.toml"), "").unwrap();
    assert_eq!(project::discover_root(&wt.join("src/app")), wt);
    assert_eq!(project::discover_root(&repo.path("src")), repo.root, "the main checkout still finds its own");
}

/// A missing Archify (stage documents on, Node present, no Archify skill) or a missing Gortex never blocks a stage: the stage goes on, the tool is named
/// on the first entry of a session only, and a new session names it again.
#[test]
fn missing_archify_and_gortex_never_block_a_stage() {
    let mut repo = Repo::new();
    repo.accepted_intent();
    let tools = repo.knowledge();
    tools.install("node", common::FAKE_NODE);
    repo.on("SDLC_DOCS");
    repo.on("SDLC_GORTEX");
    // Documents and Gortex are opt-in since 1.3.
    repo.enable("docs", "enabled");
    repo.enable("gortex", "enabled");
    repo.ctx.env.remove("CI");
    assert_eq!(repo.run(&["knowledge", "bootstrap"])["ok"], false, "archify and gortex are missing");
    let start = |id: &str| sdlc::hooks::session_start(&json!({"cwd": repo.root, "session_id": id}), &repo.ctx).unwrap();
    start("s1");
    let out = repo.run(&["design", "new"]);
    assert_eq!(out["ok"], true, "{out}");
    let reason = out["knowledge"]["reason"].as_str().unwrap();
    assert!(reason.starts_with("optional tools missing: ") && reason.contains("archify") && reason.contains("gortex"), "{out}");
    assert_eq!(out["gortex"]["ready"], false, "{out}");
    let out = repo.run(&["design", "new"]);
    assert_eq!(out["ok"], true, "{out}");
    assert!(out.get("knowledge").is_none(), "said once this session: {out}");
    start("s2");
    let out = repo.run(&["design", "new"]);
    assert!(out["ok"] == true && out["knowledge"]["reason"].as_str().unwrap().contains("archify"), "a new session hears it again: {out}");
}

/// A hook reads the config many times per call: every read of one file version shares one parsed value, and a changed
/// file is parsed again.
#[test]
fn config_reads_share_one_parsed_value() {
    let repo = Repo::new();
    repo.write(".sdlc.toml", "[commands]\ntest = \"true\"\n");
    let (first, second) = (project::config(&repo.ctx).unwrap(), project::config(&repo.ctx).unwrap());
    assert!(std::sync::Arc::ptr_eq(&first, &second), "a cached config is shared, not cloned");
    repo.write(".sdlc.toml", "[commands]\ntest = \"false\"\n");
    let third = project::config(&repo.ctx).unwrap();
    assert_eq!(project::s(&third, &["commands", "test"]), "false");
    assert_eq!(project::s(&first, &["commands", "test"]), "true");
}
