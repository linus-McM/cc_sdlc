mod common;

use common::{FAKE_GORTEX, Repo};
use serde_json::{Value, json};

fn step<'a>(out: &'a Value, name: &str) -> &'a Value {
    out["steps"].as_array().unwrap().iter().find(|s| s["name"] == name).unwrap_or_else(|| panic!("no step {name}: {out}"))
}

fn detail(out: &Value, name: &str) -> String {
    step(out, name)["detail"].as_str().unwrap().to_owned()
}

const STEPS: [&str; 3] = ["gortex", "gortex_setup", "gortex_track"];

#[test]
fn config_defaults() {
    let repo = Repo::new();
    let conf = sdlc::project::config(&repo.ctx).unwrap()["gortex"].clone();
    assert_eq!(
        conf,
        json!({"enabled": true, "hook_mode": "consult-unlock", "track": true, "install_dir": "~/.local/bin", "skill_overrides": {"graphify": "user-invocable-only"}})
    );
}

#[test]
fn off_switch_skips_every_step() {
    let mut repo = Repo::new();
    repo.knowledge();
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert_eq!(out["ok"], true, "{out}");
    for name in STEPS {
        assert_eq!((step(&out, name)["state"].clone(), detail(&out, name)), (json!("skipped"), "gortex disabled".to_owned()));
    }
}

/// No gortex anywhere: bootstrap downloads the pinned release, checks it, installs it to ~/.local/bin, wires Claude Code
/// user-level (never `gortex init`, never ~/.claude/CLAUDE.md) and tracks the project; a second run finds everything.
#[test]
fn bootstrap_installs_wires_and_tracks() {
    let mut repo = Repo::new();
    let tools = repo.gortex();
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(step(&out, "gortex")["state"], "installed");
    let bin = repo.ctx.home_dir().join(".local/bin/gortex");
    assert!(bin.exists() && detail(&out, "gortex").contains("gortex 0.64.11"), "{out}");
    assert!(!repo.ctx.home_dir().join(".local/bin").read_dir().unwrap().flatten().any(|e| e.file_name().to_string_lossy().ends_with(".download")));
    assert_eq!(step(&out, "gortex_setup")["state"], "installed");
    assert!(std::fs::read_to_string(tools.config_dir.join("settings.json")).unwrap().contains("gortex hook --mode=consult-unlock"));
    assert_eq!(step(&out, "gortex_track")["state"], "installed");
    let calls = repo.gortex_calls();
    let install = format!(
        "gortex install --yes --agents claude-code --hook-mode consult-unlock --no-claude-md --no-telemetry --start --claude-config-dir {}",
        tools.config_dir.display()
    );
    assert!(calls.contains(&install), "{calls}");
    assert!(calls.contains(&format!("gortex track {}", repo.root.display())), "{calls}");
    assert!(!calls.contains(" init"), "{calls}");
    let again = repo.run(&["knowledge", "bootstrap"]);
    for name in STEPS {
        assert_eq!(step(&again, name)["state"], "present", "{again}");
    }
    assert_eq!(repo.gortex_calls().matches("curl ").count(), 1);
}

#[test]
fn checksum_mismatch_installs_nothing() {
    let mut repo = Repo::new();
    repo.gortex();
    repo.pin_gortex(&"0".repeat(64));
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert_eq!((out["ok"].clone(), step(&out, "gortex")["state"].clone()), (json!(false), json!("failed")), "{out}");
    assert!(detail(&out, "gortex").contains("checksum"), "{out}");
    let dir = repo.ctx.home_dir().join(".local/bin");
    assert!(!dir.join("gortex").exists() && dir.read_dir().map_or(true, |mut d| d.next().is_none()), "nothing left behind");
    assert_eq!(step(&out, "graph")["state"], "built", "the graph never waits for Gortex");
    for name in ["gortex_setup", "gortex_track"] {
        assert_eq!((step(&out, name)["state"].clone(), detail(&out, name)), (json!("skipped"), "gortex binary missing".to_owned()));
    }
}

/// A gortex on PATH at the pinned version is used as is; an older one is replaced by the pinned release.
#[test]
fn binary_on_path_is_reused_unless_older() {
    let mut repo = Repo::new();
    let tools = repo.gortex();
    tools.install("gortex", FAKE_GORTEX);
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert_eq!(step(&out, "gortex")["state"], "present", "{out}");
    assert!(!repo.gortex_calls().contains("curl "));
    std::fs::write(tools.bin.join("gortex.version"), "0.60.0\n").unwrap();
    let check = repo.run(&["knowledge", "bootstrap", "check"]);
    assert_eq!(step(&check, "gortex")["state"], "missing", "{check}");
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert_eq!(step(&out, "gortex")["state"], "updated", "{out}");
    assert!(repo.gortex_calls().contains("curl ") && repo.ctx.home_dir().join(".local/bin/gortex").exists());
    assert!(detail(&out, "gortex").contains("0.60.0"), "PATH still finds the old one first: {out}");
    assert_eq!(step(&repo.run(&["knowledge", "bootstrap"]), "gortex")["state"], "present");
}

/// Gortex hooks already in Claude Code's settings are left alone; a `deny` posture is named, because it blocks the sdlc
/// agents' source reads.
#[test]
fn existing_wiring_is_kept_and_deny_is_reported() {
    let mut repo = Repo::new();
    let tools = repo.gortex();
    tools.install("gortex", FAKE_GORTEX);
    std::fs::write(
        tools.config_dir.join("settings.json"),
        r#"{"hooks": {"PreToolUse": [{"hooks": [{"type": "command", "command": "gortex hook --mode=deny"}]}]}}"#,
    )
    .unwrap();
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert_eq!(step(&out, "gortex_setup")["state"], "present", "{out}");
    assert!(detail(&out, "gortex_setup").contains("deny") && detail(&out, "gortex_setup").contains("consult-unlock"), "{out}");
    assert!(!repo.gortex_calls().contains("gortex install"), "{}", repo.gortex_calls());
    let status = repo.run(&["knowledge", "status"]);
    assert_eq!(status["gortex"]["hook_mode"], "deny", "{status}");
    assert!(status["notes"].to_string().contains("--hook-mode consult-unlock"), "{status}");
}

#[test]
fn bad_hook_mode_fails_the_setup_step() {
    let mut repo = Repo::new();
    let tools = repo.gortex();
    tools.install("gortex", FAKE_GORTEX);
    repo.toml_config(&[("gortex", &[("hook_mode", json!("loud"))])]);
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert_eq!(step(&out, "gortex_setup")["state"], "failed", "{out}");
    assert!(detail(&out, "gortex_setup").contains("deny, enrich, consult-unlock, nudge"), "{out}");
}

/// A linked worktree is served through its primary checkout: it is never tracked itself.
#[test]
fn linked_worktree_is_never_tracked() {
    let mut repo = Repo::new();
    let tools = repo.gortex();
    tools.install("gortex", FAKE_GORTEX);
    let wt = repo.tmp.path().join("wt");
    repo.git(&["worktree", "add", "-q", "--detach", wt.to_str().unwrap(), "HEAD"]);
    let ctx = sdlc::project::Ctx::new(wt.canonicalize().unwrap(), repo.ctx.env.clone());
    let out = Value::Object(sdlc::cli::main(&["knowledge", "bootstrap"], &ctx).unwrap());
    assert_eq!(step(&out, "gortex_track")["state"], "skipped", "{out}");
    assert!(detail(&out, "gortex_track").contains("primary checkout"), "{out}");
    assert!(!repo.gortex_calls().contains("gortex track"));
    repo.run(&["knowledge", "bootstrap"]);
    let out = Value::Object(sdlc::cli::main(&["knowledge", "bootstrap"], &ctx).unwrap());
    assert_eq!(step(&out, "gortex_track")["state"], "present", "the primary's tracking covers it: {out}");
}

/// A stage's first verdict says whether Gortex is ready, so the command reads one field instead of probing a tool. `plan
/// new` bootstraps first, so a fresh project is ready by the time the verdict comes back.
#[test]
fn entry_verdict_carries_gortex_ready() {
    let repo = Repo::new();
    assert!(repo.run(&["plan", "new", "Feat"]).get("gortex").is_none(), "off: nothing added");
    let mut untracked = Repo::new();
    untracked.gortex();
    untracked.toml_config(&[("gortex", &[("track", json!(false))])]);
    let out = untracked.run(&["plan", "new", "Feat"]);
    assert_eq!(out["gortex"]["ready"], false, "{out}");
    assert!(out["gortex"]["reason"].as_str().unwrap().contains("not tracked"), "{out}");
    let mut fresh = Repo::new();
    fresh.gortex();
    let out = fresh.run(&["plan", "new", "Feat"]);
    assert_eq!(out["gortex"], json!({"ready": true}), "{out}");
}

/// Gortex hooks in a project's settings.local.json that git does not ignore would be committed by the next checkpoint.
#[test]
fn status_notes_committable_project_hooks() {
    let mut repo = Repo::new();
    repo.gortex();
    repo.write(".claude/settings.local.json", r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "gortex hook --mode=deny"}]}]}}"#);
    let status = repo.run(&["knowledge", "status"]);
    assert!(status["notes"].to_string().contains("gortex init --no-hooks"), "{status}");
    repo.write(".gitignore", ".claude/settings.local.json\n");
    let status = repo.run(&["knowledge", "status"]);
    assert!(!status["notes"].to_string().contains("gortex init --no-hooks"), "{status}");
}

/// Session start keeps a skill that competes with Gortex from being chosen by Claude (`/graphify` still works when typed):
/// [gortex.skill_overrides] goes into .claude/settings.local.json once, and a value the user set there is kept.
#[test]
fn session_start_sets_skill_overrides_once() {
    let mut repo = Repo::new();
    repo.gortex();
    repo.write(".sdlc.toml", "");
    let out = sdlc::hooks::session_start(&json!({"cwd": repo.root}), &repo.ctx).unwrap().unwrap();
    let text = out["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
    assert!(text.contains("skillOverrides") && text.contains("graphify"), "{text}");
    assert_eq!(repo.json(".claude/settings.local.json")["skillOverrides"], json!({"graphify": "user-invocable-only"}));
    let again = sdlc::hooks::session_start(&json!({"cwd": repo.root}), &repo.ctx).unwrap().map(|v| v.to_string()).unwrap_or_default();
    assert!(!again.contains("skillOverrides"), "{again}");
    repo.write(".claude/settings.local.json", &json!({"skillOverrides": {"graphify": "on"}, "env": {"X": "1"}}).to_string());
    sdlc::hooks::session_start(&json!({"cwd": repo.root}), &repo.ctx).unwrap();
    let data = repo.json(".claude/settings.local.json");
    assert_eq!((data["skillOverrides"]["graphify"].clone(), data["env"]["X"].clone()), (json!("on"), json!("1")));
}

#[test]
fn skill_override_values_are_checked() {
    let mut repo = Repo::new();
    repo.gortex();
    repo.toml_config(&[("gortex.skill_overrides", &[("graphify", json!("loud"))])]);
    let out = sdlc::hooks::session_start(&json!({"cwd": repo.root}), &repo.ctx).unwrap().unwrap();
    let text = out["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
    assert!(text.contains("on, name-only, user-invocable-only, off"), "{text}");
    assert!(!repo.path(".claude/settings.local.json").exists());
}
