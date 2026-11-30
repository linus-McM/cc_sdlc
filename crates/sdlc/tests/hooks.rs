mod common;

use common::{REVIEW_OK, Repo};
use sdlc::hooks;
use sdlc::project::Ctx;
use serde_json::{Value, json};
use std::path::Path;

fn edit(path: &Path) -> Value {
    json!({"tool_name": "Edit", "tool_input": {"file_path": path}})
}

fn bash(cmd: &str) -> Value {
    json!({"tool_name": "Bash", "tool_input": {"command": cmd}})
}

/// A release to a gated environment is put to the user, never denied: `deploy.check` is the gate.
fn asks(out: Option<Value>) -> bool {
    out.is_some_and(|o| o["hookSpecificOutput"]["permissionDecision"] == "ask")
}

fn pre_edit(repo: &Repo, path: &Path) -> Option<Value> {
    hooks::pre_edit(&edit(path), &repo.ctx).unwrap()
}

fn post_edit(repo: &Repo, payload: &Value) -> Option<Value> {
    hooks::post_edit(payload, &repo.ctx).unwrap()
}

fn pre_bash(repo: &Repo, cmd: &str) -> Option<Value> {
    hooks::pre_bash(&bash(cmd), &repo.ctx).unwrap()
}

fn context(out: &Option<Value>) -> String {
    out.as_ref().map(|o| o["hookSpecificOutput"]["additionalContext"].as_str().unwrap_or("").to_owned()).unwrap_or_default()
}

#[test]
fn pre_edit_allows_ordinary_file() {
    let repo = Repo::new();
    assert!(pre_edit(&repo, &repo.path("src/x.py")).is_none());
}

#[test]
fn hooks_ignore_paths_outside_root() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.toml_config(&[("build", &[("protected_paths", json!(["**"]))])]);
    let outside = repo.root.parent().unwrap().join("elsewhere.py");
    assert!(pre_edit(&repo, &outside).is_none());
    assert!(post_edit(&repo, &edit(&outside)).is_none());
    assert!(pre_edit(&repo, &repo.path("inside.py")).is_some());
    assert!(pre_edit(&repo, &repo.path("src/../inside.py")).is_some());
    assert!(pre_edit(&repo, &repo.path("src/../../elsewhere.py")).is_none());
}

#[test]
fn hooks_judge_symlinks_by_their_in_repo_name() {
    let repo = Repo::new();
    repo.toml_config(&[("build", &[("protected_paths", json!(["linked.py"]))])]);
    let secret = repo.root.parent().unwrap().join("outside_secret.py");
    std::fs::write(&secret, "x").unwrap();
    std::os::unix::fs::symlink(&secret, repo.path("linked.py")).unwrap();
    let out = pre_edit(&repo, &repo.path("linked.py")).unwrap();
    assert!(out["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap().contains("linked.py"));
}

#[test]
fn pre_edit_blocks_protected_path() {
    let repo = Repo::new();
    repo.toml_config(&[("build", &[("protected_paths", json!(["src/gen/**"]))])]);
    let out = pre_edit(&repo, &repo.path("src/gen/a.py")).unwrap();
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
    assert_eq!(
        out["hookSpecificOutput"]["permissionDecisionReason"],
        "src/gen/a.py is a protected path (.sdlc.toml build.protected_paths); Claude never edits it"
    );
}

#[test]
fn pre_edit_blocks_tests_only_while_fix_lock() {
    let repo = Repo::new();
    repo.accepted_plan();
    let test_file = repo.path("tests/test_feat.py");
    assert!(pre_edit(&repo, &test_file).is_none());
    repo.run(&["build", "fix", "on"]);
    assert_eq!(pre_edit(&repo, &test_file).unwrap()["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(pre_edit(&repo, &repo.path("src/feat.py")).is_none());
}

#[test]
fn pre_bash_production_gate() {
    let mut repo = Repo::new();
    assert!(asks(pre_bash(&repo, "make deploy ENV=production")));
    repo.ctx.env.set("RELEASE_APPROVAL", "release-manager");
    assert!(asks(pre_bash(&repo, "make deploy ENV=production")));
    assert!(pre_bash(&repo, "make deploy ENV=staging").is_none());
}

#[test]
fn pre_bash_ignores_prose_and_heredocs() {
    let repo = Repo::new();
    assert!(pre_bash(&repo, "cat > sdlc/x/intent.md <<'EOF'\n# Intent\nwe deploy to production when it's ready\nEOF").is_none());
    assert!(pre_bash(&repo, "git commit -m \"deploy(x): ship production gate\"").is_none());
    assert!(pre_bash(&repo, "node - <<'EOF'\nconsole.log(\"deploy production\")\nEOF").is_none());
    assert!(pre_bash(&repo, "cat <<A\ndeploy production\nA\ncat <<-'B'\n./deploy.sh production\n\tB\necho done").is_none());
}

#[test]
fn pre_bash_scans_every_command_line_outside_heredocs() {
    let repo = Repo::new();
    for cmd in [
        "./deploy.sh \\\n  production",
        "set -e\n./deploy.sh production",
        "cargo test -q\nsdlc deploy check production",
        "./deploy.sh production;",
        "bin/deploy production/",
        "cat <<EOF\nnotes\nEOF\n./deploy.sh production",
    ] {
        assert!(asks(pre_bash(&repo, cmd)), "{cmd}");
    }
}

#[test]
fn pre_bash_fallback_matches_tokens_not_text() {
    let repo = Repo::new();
    for cmd in ["./deploy.sh production", "sdlc deploy record production", "make deploy ENV=Production", "deploy it's production"] {
        assert!(asks(pre_bash(&repo, cmd)), "{cmd}");
    }
    for cmd in ["./deploy.sh staging", "bin/deploy prod", "echo production", "deployment-notes production", "ls deploy production.txt", "\n\n"] {
        assert!(pre_bash(&repo, cmd).is_none(), "{cmd}");
    }
    let out = pre_bash(&repo, "./deploy.sh production").unwrap();
    let reason = out["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap();
    assert_eq!(
        reason,
        "`./deploy.sh ... production` looks like a release to a gated environment; the hook only asks; `deploy.check` is the gate, so run `sdlc deploy check <env>` first"
    );
}

#[test]
fn pre_bash_asks_about_a_configured_release_command() {
    let repo = Repo::new();
    repo.toml_config(&[("deploy", &[("command", json!("./release.sh {env}"))])]);
    assert!(asks(pre_bash(&repo, "./release.sh production && echo done")));
    assert!(pre_bash(&repo, "./release.sh staging").is_none());
    assert!(pre_bash(&repo, "git commit -m \"./release.sh production\"").is_none());
    assert!(pre_bash(&repo, "cat <<EOF\n./release.sh production\nEOF").is_none());
    assert!(asks(pre_bash(&repo, "./deploy.sh --force production")));
    assert!(asks(pre_bash(&repo, "make deploy production")));
}

#[test]
fn pre_bash_gated_names_come_from_config_only() {
    let repo = Repo::new();
    repo.toml_config(&[("deploy.environments", &[("prod", json!("gate")), ("production", json!("free"))])]);
    assert!(asks(pre_bash(&repo, "bin/deploy prod")));
    assert!(pre_bash(&repo, "bin/deploy production").is_none());
}

#[test]
fn pre_bash_survives_bad_release_command_config() {
    let repo = Repo::new();
    repo.toml_config(&[("deploy", &[("command", json!("./deploy.sh \"{env}"))])]);
    assert!(pre_bash(&repo, "ls -la").is_none());
    assert!(asks(pre_bash(&repo, "./deploy.sh \"production")));
    repo.toml_config(&[("deploy", &[("command", json!("   "))])]);
    assert!(pre_bash(&repo, "ls -la").is_none());
    assert!(asks(pre_bash(&repo, "./deploy.sh production")));
}

#[test]
fn post_edit_warns_when_file_not_in_plan() {
    let repo = Repo::new();
    repo.accepted_plan();
    let out = post_edit(&repo, &edit(&repo.path("rogue.py")));
    assert_eq!(context(&out), "rogue.py is not listed in feat/plan.md 'Files that change'; update plan.md in the same commit");
    assert_eq!(out.unwrap()["hookSpecificOutput"]["hookEventName"], "PostToolUse");
    assert!(post_edit(&repo, &edit(&repo.path("src/feat.py"))).is_none());
    assert!(post_edit(&repo, &edit(&repo.path("sdlc/feat/plan.md"))).is_none());
}

#[test]
fn post_edit_drops_the_plan_note_once_the_feature_is_ready_to_deploy() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.tested();
    assert!(context(&post_edit(&repo, &edit(&repo.path("rogue.py")))).contains("plan.md"));
    repo.write("sdlc/feat/review.md", REVIEW_OK);
    assert!(context(&post_edit(&repo, &edit(&repo.path("rogue.py")))).contains("plan.md"), "not ready until `test review` records it");
    assert_eq!(repo.run(&["test", "review"])["ok"], true);
    assert!(post_edit(&repo, &edit(&repo.path("rogue.py"))).is_none());
}

#[test]
fn run_judges_an_edit_by_the_worktree_that_holds_the_file() {
    let repo = Repo::new();
    repo.accepted_plan();
    let linked = repo.path(".claude/worktrees/other");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "plan"]);
    repo.git(&["worktree", "add", "-q", "-b", "other", linked.to_str().unwrap()]);
    let said = |path: &Path| hooks::run("post-edit", &edit(path).to_string(), &repo.ctx).unwrap_or_default();
    assert_eq!(said(&linked.join("src/feat.py")), "");
    assert!(said(&linked.join("rogue.py")).contains("\"rogue.py is not listed"));
}

#[test]
fn checkout_keeps_the_session_root_for_another_repository() {
    let repo = Repo::new();
    let other = repo.tmp.path().join("another");
    std::fs::create_dir_all(other.join(".git")).unwrap();
    assert_eq!(hooks::checkout(&edit(&other.join("x.py")), &repo.root), repo.root);
    assert_eq!(hooks::checkout(&edit(&repo.path("src/x.py")), &repo.root), repo.root);
    assert_eq!(hooks::checkout(&bash("ls"), &repo.root), repo.root);
}

#[test]
fn post_edit_says_each_note_once_per_file_per_session() {
    let repo = Repo::new();
    repo.accepted_plan();
    let with = |p: &str, s: Option<&str>| {
        let mut v = edit(&repo.path(p));
        if let Some(s) = s {
            v["session_id"] = s.into();
        }
        v
    };
    assert!(context(&post_edit(&repo, &with("rogue.py", Some("s1")))).contains("plan.md"));
    assert!(post_edit(&repo, &with("rogue.py", Some("s1"))).is_none());
    assert!(post_edit(&repo, &with("other.py", Some("s1"))).is_some());
    assert!(post_edit(&repo, &with("rogue.py", Some("s2"))).is_some());
    assert!(post_edit(&repo, &with("rogue.py", None)).is_some());
    assert!(repo.path(".git/sdlc/hook-notes-s1.json").exists());
}

#[test]
fn post_edit_dedupe_survives_a_corrupt_state_file() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.write(".git/sdlc/hook-notes-s1.json", "{not json");
    let mut payload = edit(&repo.path("rogue.py"));
    payload["session_id"] = "s1".into();
    assert!(context(&post_edit(&repo, &payload)).contains("plan.md"));
}

#[test]
fn run_reads_the_payload_and_prints_json() {
    let repo = Repo::new();
    repo.toml_config(&[("build", &[("protected_paths", json!(["frozen/**"]))])]);
    let printed: Value = serde_json::from_str(&hooks::run("pre-edit", &edit(&repo.path("frozen/a.py")).to_string(), &repo.ctx).unwrap()).unwrap();
    assert_eq!(printed["hookSpecificOutput"]["permissionDecision"], "deny");
}

#[test]
fn cheap_exit_without_sdlc_toml() {
    let mut repo = Repo::new();
    repo.ctx.env.set("CLAUDE_PROJECT_DIR", repo.root.to_string_lossy());
    let frozen = edit(&repo.path("frozen/a.py")).to_string();
    repo.toml_config(&[("build", &[("protected_paths", json!(["frozen/**"]))])]);
    assert!(hooks::entry_for("pre-edit", &frozen, &repo.ctx).is_some());
    std::fs::remove_file(repo.path(".sdlc.toml")).unwrap();
    for event in ["pre-edit", "pre-bash", "post-edit", "post-bash", "session-start"] {
        assert!(hooks::entry_for(event, "not even json", &repo.ctx).is_none(), "{event}");
    }
}

#[test]
fn pre_bash_skips_without_deploy_or_command() {
    let mut repo = Repo::new();
    repo.ctx.env.set("CLAUDE_PROJECT_DIR", repo.root.to_string_lossy());
    repo.write(".sdlc.toml", "");
    assert!(hooks::entry_for("pre-bash", "{broken", &repo.ctx).is_none(), "no deploy and no command: the payload is never parsed");
    assert!(hooks::entry_for("pre-bash", &bash("./DEPLOY.sh production").to_string(), &repo.ctx).is_some());
    repo.write(".sdlc.toml", "[deploy]\ncommand = \"\"   # none\n");
    assert!(hooks::entry_for("pre-bash", "{broken", &repo.ctx).is_none());
    repo.write(".sdlc.toml", "[deploy]\ncommand = \"./ship {env}\"\n");
    assert!(hooks::entry_for("pre-bash", &bash("./ship production").to_string(), &repo.ctx).is_some());
}

#[test]
fn post_bash_skips_without_commit() {
    let mut repo = Repo::new();
    repo.ctx.env.set("CLAUDE_PROJECT_DIR", repo.root.to_string_lossy());
    repo.write(".sdlc.toml", "");
    assert!(hooks::entry_for("post-bash", "{broken", &repo.ctx).is_none());
    assert!(hooks::entry_for("post-bash", &bash("git commit -m x").to_string(), &repo.ctx).is_none(), "knowledge off: silent");
}

#[test]
fn a_config_problem_is_context_never_a_denial() {
    let mut repo = Repo::new();
    repo.on("SDLC_KNOWLEDGE");
    repo.write("sdlc/feat/intent.md", "# Intent: F\n");
    repo.write(".sdlc.toml", "[build\n");
    // Since G13 the pre-edit hook says so (the built-in guards still apply), but an ordinary file is never denied.
    let pre: Value = serde_json::from_str(&hooks::run("pre-edit", &edit(&repo.path("a.py")).to_string(), &repo.ctx).unwrap()).unwrap();
    assert!(pre["hookSpecificOutput"].get("permissionDecision").is_none(), "{pre}");
    assert!(pre["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains(".sdlc.toml is not valid TOML"), "{pre}");
    let out: Value = serde_json::from_str(&hooks::run("post-edit", &edit(&repo.path("a.py")).to_string(), &repo.ctx).unwrap()).unwrap();
    assert!(out["hookSpecificOutput"]["additionalContext"].as_str().unwrap().starts_with("sdlc hook post-edit: .sdlc.toml is not valid TOML"));
}

#[test]
fn session_start_silent_when_disabled() {
    let repo = Repo::new();
    assert!(hooks::session_start(&json!({"cwd": repo.root}), &repo.ctx).unwrap().is_none());
}

fn workflows_on() -> Repo {
    let mut repo = Repo::new();
    repo.on("SDLC_WORKFLOWS");
    repo.write(".sdlc.toml", "");
    repo
}

#[test]
fn session_start_sets_workflow_env_once() {
    let repo = workflows_on();
    let out = hooks::session_start(&json!({"cwd": repo.root}), &repo.ctx).unwrap().unwrap();
    let text = out["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
    assert_eq!(out["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert!(text.contains("CLAUDE_CODE_WORKFLOWS") && text.contains(".claude/settings.local.json"));
    assert_eq!(repo.json(".claude/settings.local.json")["env"]["CLAUDE_CODE_WORKFLOWS"], "1");
    assert!(hooks::session_start(&json!({"cwd": repo.root}), &repo.ctx).unwrap().is_none());
}

#[test]
fn env_leaves_projects_without_sdlc_config_alone() {
    let repo = workflows_on();
    std::fs::remove_file(repo.path(".sdlc.toml")).unwrap();
    assert!(hooks::session_start(&json!({"cwd": repo.root}), &repo.ctx).unwrap().is_none());
    assert!(!repo.path(".claude/settings.local.json").exists());
}

#[test]
fn session_start_reports_unreadable_settings_without_failing() {
    let repo = workflows_on();
    repo.write(".claude/settings.local.json", "[]");
    let out = hooks::session_start(&json!({"cwd": repo.root}), &repo.ctx).unwrap().unwrap();
    assert!(out["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains("settings.local.json"));
}

#[test]
fn hook_root_comes_from_payload_then_project_dir() {
    let mut repo = Repo::new();
    repo.toml_config(&[("build", &[("protected_paths", json!(["frozen/**"]))])]);
    let elsewhere = Ctx::new(repo.tmp.path(), repo.ctx.env.clone());
    let mut payload = edit(&repo.path("frozen/a.py"));
    payload["cwd"] = json!(repo.root);
    assert!(hooks::run("pre-edit", &payload.to_string(), &elsewhere).is_some());
    repo.ctx.env.set("CLAUDE_PROJECT_DIR", repo.root.to_string_lossy());
    let via_env = Ctx::new(repo.tmp.path(), repo.ctx.env.clone());
    assert!(hooks::run("pre-edit", &edit(&repo.path("frozen/a.py")).to_string(), &via_env).is_some());
}

/// A Write that creates a protected file, named through the other side of a symlinked root, is still denied.
#[test]
fn pre_edit_blocks_a_new_protected_file_through_a_symlinked_root() {
    let repo = Repo::new();
    repo.toml_config(&[("build", &[("protected_paths", json!(["src/gen/**"]))])]);
    std::fs::create_dir_all(repo.path("src/gen")).unwrap();
    let link = repo.root.parent().unwrap().join("linked-root");
    std::os::unix::fs::symlink(&repo.root, &link).unwrap();
    let via_link = Ctx::new(&link, repo.ctx.env.clone());
    let payload = json!({"tool_name": "Write", "tool_input": {"file_path": repo.path("src/gen/new.rs")}});
    let out = hooks::pre_edit(&payload, &via_link).unwrap().expect("a new protected file is denied");
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
}
