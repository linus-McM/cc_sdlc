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
        json!({"enabled": false, "hook_mode": "consult-unlock", "track": true, "install_dir": "~/.local/bin", "skill_overrides": {"graphify": "user-invocable-only"}})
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
    assert!(repo.gortex_calls().contains("curl -fsSL --retry 2 --max-time "), "{}", repo.gortex_calls());
    let timeout = |name: &str| std::fs::read_to_string(repo.ctx.home_dir().join(format!("{name}.timeout"))).unwrap().trim().to_owned();
    assert_eq!(timeout("curl"), "300", "the download is a long call");
    assert_eq!(timeout("gortex-install"), "300", "wiring is a long call");
    assert_eq!(timeout("gortex-track"), "300", "tracking is a long call");
    assert_eq!(timeout("gortex-version"), "10", "a probe");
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
    std::fs::copy(repo.path(".sdlc.toml"), wt.join(".sdlc.toml")).unwrap();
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
/// new` bootstraps first, but never wires Gortex into Claude Code mid-session (its tools load only at session start): a
/// fresh project is ready once the user ran `knowledge bootstrap --install` and started a new session.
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
    assert_eq!(out["gortex"]["ready"], false, "{out}");
    assert!(out["gortex"]["reason"].as_str().unwrap().contains("restart Claude Code"), "{out}");
    assert_eq!(out["knowledge"]["restart_needed"], true, "{out}");
    assert!(!fresh.gortex_calls().contains("gortex install"), "{}", fresh.gortex_calls());
    assert_eq!(fresh.run(&["knowledge", "bootstrap", "--install"])["ok"], true);
    sdlc::hooks::session_start(&json!({"cwd": fresh.root, "session_id": "s2"}), &fresh.ctx).unwrap();
    let out = fresh.run(&["plan", "new", "Other"]);
    assert_eq!(out["gortex"], json!({"ready": true}), "{out}");
}

/// Run by Claude (CLAUDECODE is set in its Bash tool), bootstrap installs and tracks Gortex but leaves the hooks and MCP
/// server alone: they would load only in the next session. It says so and names the command; `--install` does it.
#[test]
fn session_driven_bootstrap_defers_wiring() {
    let mut repo = Repo::new();
    let tools = repo.gortex();
    repo.ctx.env.set("CLAUDECODE", "1");
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(step(&out, "gortex")["state"], "installed", "{out}");
    assert_eq!(step(&out, "gortex_setup")["state"], "deferred", "{out}");
    assert_eq!(step(&out, "gortex_track")["state"], "installed", "{out}");
    assert_eq!(out["restart_needed"], true, "{out}");
    assert!(out["restart_command"].as_str().unwrap().ends_with("knowledge bootstrap --install"), "{out}");
    assert!(!repo.gortex_calls().contains("gortex install") && !tools.config_dir.join("settings.json").exists());
    let out = repo.run(&["knowledge", "bootstrap", "--install"]);
    assert_eq!(step(&out, "gortex_setup")["state"], "installed", "{out}");
    assert!(out.get("restart_needed").is_none(), "{out}");
}

/// Ready means this session can ask Gortex: the daemon answers, and the hooks were wired before the session started.
#[test]
fn readiness_needs_the_daemon_and_wiring_from_session_start() {
    let mut repo = Repo::new();
    repo.gortex();
    sdlc::hooks::session_start(&json!({"cwd": repo.root, "session_id": "s1"}), &repo.ctx).unwrap();
    assert_eq!(repo.run(&["knowledge", "bootstrap", "--install"])["ok"], true);
    let ready = sdlc::gortex::readiness(&repo.ctx).unwrap();
    assert_eq!(ready["ready"], false, "wired after this session started: {ready}");
    assert!(ready["reason"].as_str().unwrap().contains("after this session started"), "{ready}");
    sdlc::hooks::session_start(&json!({"cwd": repo.root, "session_id": "s2"}), &repo.ctx).unwrap();
    assert_eq!(sdlc::gortex::readiness(&repo.ctx).unwrap(), json!({"ready": true}));
    std::fs::write(repo.ctx.home_dir().join("daemon-down"), "").unwrap();
    let ready = sdlc::gortex::readiness(&repo.ctx).unwrap();
    assert!(ready["ready"] == false && ready["reason"].as_str().unwrap().contains("daemon"), "{ready}");
}

/// A hung Gortex never holds a stage: the probes time out and the verdict says Gortex is not ready.
#[test]
fn a_hung_daemon_never_blocks_a_stage() {
    let mut repo = Repo::new();
    repo.gortex();
    assert_eq!(repo.run(&["knowledge", "bootstrap", "--install"])["ok"], true);
    std::fs::write(repo.ctx.home_dir().join("daemon-hang"), "").unwrap();
    repo.ctx.env.set("SDLC_PROBE_TIMEOUT", "1");
    let start = std::time::Instant::now();
    let out = repo.run(&["plan", "new", "Feat"]);
    assert!(start.elapsed() < std::time::Duration::from_secs(8), "took {:?}", start.elapsed());
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["gortex"]["ready"], false, "{out}");
}

/// Gortex hooks already registered for the project are not registered a second time user-level.
#[test]
fn project_level_gortex_hooks_are_not_registered_again() {
    let mut repo = Repo::new();
    let tools = repo.gortex();
    tools.install("gortex", FAKE_GORTEX);
    repo.write(".claude/settings.local.json", r#"{"hooks": {"PreToolUse": [{"hooks": [{"type": "command", "command": "gortex hook --mode=nudge"}]}]}}"#);
    let out = repo.run(&["knowledge", "bootstrap", "--install"]);
    assert_eq!(step(&out, "gortex_setup")["state"], "present", "{out}");
    assert!(detail(&out, "gortex_setup").contains(".claude/settings.local.json"), "{out}");
    assert!(!repo.gortex_calls().contains("gortex install"), "{}", repo.gortex_calls());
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
    repo.toml_config(&[]);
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

/// A repo whose project Gortex tracks (the fake names it `x`), with the feature's plan accepted and its planned file committed.
fn tracked_with_plan() -> Repo {
    let mut repo = Repo::new();
    repo.gortex();
    repo.accepted_plan();
    repo.commit_files("feat", &[("src/feat.py", "def f():\n    return 1\n")]);
    assert_eq!(repo.run(&["knowledge", "bootstrap"])["ok"], true);
    repo
}

#[test]
fn facts_are_skipped_until_gortex_is_ready() {
    let repo = Repo::new();
    assert_eq!(repo.run(&["knowledge", "facts", "build"]), json!({"ok": true, "skipped": "gortex disabled", "stage": "knowledge"}));
    let mut untracked = Repo::new();
    let tools = untracked.gortex();
    tools.install("gortex", FAKE_GORTEX);
    untracked.toml_config(&[("gortex", &[("track", json!(false))])]);
    let out = untracked.run(&["knowledge", "facts", "build"]);
    assert!(out["ok"] == true && out["skipped"].as_str().unwrap().contains("not tracked"), "{out}");
    assert_eq!(untracked.run(&["knowledge", "facts", "lunch"])["ok"], false);
}

/// The mechanic asks Gortex a fixed set of questions per stage and writes the answers where the stage's workflow reads
/// them: impact of each seed file (other repos' files dropped, the prefix stripped), and diff-wide risk at test.
#[test]
fn facts_per_stage_are_written_for_the_workflow() {
    let repo = tracked_with_plan();
    let sym = |file: &str, name: &str| json!({"file": file, "name": name, "kind": "function", "line": 1, "fan_in": 2, "reach_count": 3, "risk": "LOW", "centrality": 1.0});
    let impact = json!({"symbols": [sym("x/src/feat.py", "f"), sym("x/src/caller.py", "g"), sym("other/elsewhere.py", "h")]});
    std::fs::write(repo.ctx.home_dir().join("impact.json"), impact.to_string()).unwrap();
    let out = repo.run(&["knowledge", "facts", "build"]);
    assert_eq!((out["ok"].clone(), out["failed"].clone()), (json!(true), json!([])), "{out}");
    assert!(out["path"].as_str().unwrap().ends_with(".sdlc/facts/feat/build.json"), "{out}");
    let data = repo.json(".sdlc/facts/feat/build.json");
    assert_eq!((data["stage"].clone(), data["head"].clone()), (json!("build"), json!(repo.head())));
    let first = &data["facts"]["impact"][0];
    assert_eq!((first["file"].clone(), first["dependents"].clone()), (json!("src/feat.py"), json!(["src/caller.py"])), "{data}");
    assert_eq!(first["top"][0], json!({"name": "f", "kind": "function", "line": 1, "fan_in": 2, "reach_count": 3, "risk": "LOW"}));
    assert!(
        repo.gortex_calls().contains(r#"gortex analyze --kind impact --arg target={"file":"x/src/feat.py"} --limit 200 --format json"#),
        "{}",
        repo.gortex_calls()
    );
    let test = repo.run(&["knowledge", "facts", "test"]);
    assert_eq!(test["ok"], true, "{test}");
    let keys: Vec<String> = repo.json(".sdlc/facts/feat/test.json")["facts"].as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["pr_risk", "contracts", "audit_agent_config"], "in the order they were asked");
    assert!(repo.gortex_calls().contains("gortex call pr_risk --arg base=main --format json"));
}

#[test]
fn a_failing_gortex_call_is_recorded_not_fatal() {
    let repo = tracked_with_plan();
    std::fs::write(repo.ctx.home_dir().join("fail-contracts"), "").unwrap();
    let out = repo.run(&["knowledge", "facts", "test"]);
    assert_eq!((out["ok"].clone(), out["failed"].clone()), (json!(true), json!(["contracts"])), "{out}");
    assert!(repo.json(".sdlc/facts/feat/test.json")["facts"]["contracts"]["error"].as_str().unwrap().contains("contracts failed"));
}

/// Real impact answers run far past the per-fact cap: the summary is built from the whole answer, and a first `hotspots`
/// call that finds the analysis still running is asked once more after the delay Gortex names.
#[test]
fn large_impact_answers_are_summarised_and_pending_analysis_is_retried() {
    let repo = tracked_with_plan();
    let filler: Vec<Value> =
        (0..400).map(|i| json!({"file": "x/src/feat.py", "name": format!("s{i}"), "kind": "function", "line": i, "note": "x".repeat(80)})).collect();
    let mut symbols = filler;
    symbols.push(json!({"file": "x/src/far.py", "name": "far"}));
    std::fs::write(repo.ctx.home_dir().join("impact.json"), json!({"symbols": symbols}).to_string()).unwrap();
    let out = repo.run(&["knowledge", "facts", "build"]);
    assert_eq!(out["failed"], json!([]), "{out}");
    let data = repo.json(".sdlc/facts/feat/build.json");
    assert_eq!(data["facts"]["impact"][0]["dependents"], json!(["src/far.py"]), "{data}");
    std::fs::write(repo.ctx.home_dir().join("pending"), "").unwrap();
    let plan = repo.run(&["knowledge", "facts", "plan"]);
    assert_eq!(plan["failed"], json!([]), "{plan}");
    assert_eq!(repo.json(".sdlc/facts/feat/plan.json")["facts"]["hotspots"], json!({"hotspots": [{"name": "hot"}]}));
}

/// A Gortex that hangs on every call (version, repos, daemon status) costs a stage entry one probe, not one per question:
/// after the first time-out the process treats that binary as hung, asks it nothing more and does not reinstall it.
fn fully_hung_entry(probe_secs: Option<&str>) -> (std::time::Duration, String) {
    let mut repo = Repo::new();
    repo.gortex();
    assert_eq!(repo.run(&["knowledge", "bootstrap", "--install"])["ok"], true);
    sdlc::hooks::session_start(&json!({"cwd": repo.root, "session_id": "s1"}), &repo.ctx).unwrap();
    std::fs::write(repo.ctx.home_dir().join("gortex-hang"), "").unwrap();
    std::fs::write(repo.ctx.home_dir().join("gortex.log"), "").unwrap();
    if let Some(secs) = probe_secs {
        repo.ctx.env.set("SDLC_PROBE_TIMEOUT", secs);
    }
    let start = std::time::Instant::now();
    let out = repo.run(&["plan", "new", "Feat"]);
    let took = start.elapsed();
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["gortex"]["ready"], false, "{out}");
    (took, repo.gortex_calls())
}

#[test]
fn a_fully_hung_gortex_costs_one_probe() {
    let (took, calls) = fully_hung_entry(Some("2"));
    assert!(took < std::time::Duration::from_secs(4), "more than one probe timed out: {took:?}\n{calls}");
    assert_eq!(calls.lines().count(), 1, "one call, then nothing more: {calls}");
    assert!(!calls.contains("curl") && !calls.contains("track"), "a hung binary is not reinstalled or tracked: {calls}");
}

/// At the real probe bound (10 s) a fully hung Gortex holds a stage entry for one probe only.
#[test]
fn a_fully_hung_gortex_at_the_default_bound_costs_one_probe() {
    let (took, calls) = fully_hung_entry(None);
    assert!(took < std::time::Duration::from_secs(15), "more than one probe timed out: {took:?}\n{calls}");
}

/// A Gortex that answers its probes but hangs on its questions (`analyze`, `call`) never holds a stage entry past a few
/// probe bounds: the facts a stage entry asks for share one budget, and the questions left when it is spent are skipped.
#[test]
fn a_gortex_hung_on_its_questions_holds_stage_entry_for_the_facts_budget_only() {
    let mut repo = tracked_with_plan();
    sdlc::hooks::session_start(&json!({"cwd": repo.root, "session_id": "s2"}), &repo.ctx).unwrap();
    for question in ["analyze", "call"] {
        std::fs::write(repo.ctx.home_dir().join(format!("gortex-hang-{question}")), "").unwrap();
    }
    repo.ctx.env.set("SDLC_PROBE_TIMEOUT", "1");
    let start = std::time::Instant::now();
    let out = repo.run(&["plan", "new", "Other"]);
    let took = start.elapsed();
    assert_eq!(out["ok"], true, "{out}");
    assert!(took < std::time::Duration::from_secs(8), "stage entry waited {took:?} on Gortex questions\n{}", repo.gortex_calls());
}

/// A compaction or /clear runs SessionStart again in the same Claude Code process, which loaded its hooks and MCP servers
/// at start. Wiring done since stays "after this session started" until a real new session (startup or resume).
#[test]
fn compaction_and_clear_keep_what_the_process_started_with() {
    let mut repo = Repo::new();
    repo.gortex();
    let start = |id: &str, source: &str| sdlc::hooks::session_start(&json!({"cwd": repo.root, "session_id": id, "source": source}), &repo.ctx).unwrap();
    start("s1", "startup");
    assert_eq!(repo.run(&["knowledge", "bootstrap", "--install"])["ok"], true);
    start("s1", "compact");
    assert_eq!(sdlc::gortex::readiness(&repo.ctx).unwrap()["ready"], false, "a compaction loads no tools");
    start("s1b", "clear");
    assert_eq!(sdlc::gortex::readiness(&repo.ctx).unwrap()["ready"], false, "a /clear loads no tools");
    start("s2", "startup");
    assert_eq!(sdlc::gortex::readiness(&repo.ctx).unwrap(), json!({"ready": true}));
}

/// One sdlc call asks Gortex each probe (version, repos, daemon status) at most once: readiness, facts and the pack's
/// impact closure share the answers. A tracking or wiring step forgets them, so its check sees the new state, and the
/// next call probes afresh.
#[test]
fn probes_are_asked_once_per_call() {
    let repo = tracked_with_plan();
    sdlc::hooks::session_start(&json!({"cwd": repo.root, "session_id": "s2"}), &repo.ctx).unwrap();
    let log = repo.ctx.home_dir().join("gortex.log");
    let count = |what: &str| std::fs::read_to_string(&log).unwrap_or_default().lines().filter(|l| *l == what).count();
    std::fs::write(&log, "").unwrap();
    // A stage entry asks for facts, readiness and the bootstrap check, each of which probes Gortex.
    let out = repo.run(&["plan", "new", "Other"]);
    assert_eq!(out["gortex"], json!({"ready": true}), "{out}");
    for probe in ["gortex daemon status", "gortex repos --json"] {
        assert_eq!(count(probe), 1, "{probe} once per call:\n{}", repo.gortex_calls());
    }
    assert!(sdlc::gortex::readiness(&repo.ctx).is_some());
    assert_eq!(count("gortex daemon status"), 2, "a new call probes afresh");
    let mut fresh = Repo::new();
    fresh.gortex();
    std::fs::write(fresh.ctx.home_dir().join("gortex.log"), "").unwrap();
    let out = fresh.run(&["knowledge", "bootstrap", "--install"]);
    assert_eq!(out["ok"], true, "the track step's check sees the tracking it just did: {out}");
}
