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
