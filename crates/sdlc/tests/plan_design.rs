mod common;

use common::Repo;
use sdlc::cli;
use sdlc::project::{self, Ctx, Env};
use serde_json::json;
use std::path::Path;

#[test]
fn config_defaults_merge_toml() {
    let repo = Repo::new();
    repo.write(".sdlc.toml", "[commands]\ntest = \"x\"\n[deploy.environments]\nqa = \"free\"\n");
    let conf = project::config(&repo.ctx).unwrap();
    assert_eq!(conf["commands"]["test"], "x");
    assert_eq!(conf["commands"]["lint"], "");
    assert_eq!(conf["deploy"]["environments"], json!({"dev": "free", "staging": "ask", "production": "gate", "qa": "free"}));
    assert_eq!(conf["knowledge"]["pack_stage_tokens"]["plan"], 20000);
    assert_eq!(conf["workflows"]["run"]["build"], true);
}

#[test]
fn verdict_is_one_json_line() {
    let verdict = project::verdict(json!({"ok": true, "reason": "caf\u{e9} \u{1f600}", "n": [1, 2], "o": {}}));
    assert_eq!(cli::render(&verdict), r#"{"ok": true, "reason": "caf\u00e9 \ud83d\ude00", "n": [1, 2], "o": {}}"#);
    let repo = Repo::new();
    let printed = cli::render(&cli::main(&["build", "sync"], &repo.ctx).unwrap());
    assert!(!printed.contains('\n'), "{printed}");
}

#[test]
fn blocked_only_caught_in_main() {
    let repo = Repo::new();
    let verdict = repo.run(&["build", "sync"]);
    assert_eq!(verdict, json!({"ok": false, "reason": "no feature found; run /sdlc:plan new first", "stage": "build"}));
    let side = project::attempt(|| project::fail_with("nope", json!({"extra": 1})));
    assert_eq!(serde_json::Value::Object(side), json!({"ok": false, "reason": "nope", "extra": 1}));
}

#[test]
fn plugin_root_from_env_and_exe() {
    let mut env = Env::default();
    env.set("CLAUDE_PLUGIN_ROOT", "/opt/plugin");
    assert_eq!(Ctx::new("/r", env).plugin_root(), Path::new("/opt/plugin"));
    assert_eq!(project::plugin_root_of(Path::new("/cache/sdlc/1.0.0/bin/sdlc")), Path::new("/cache/sdlc/1.0.0"));
}
