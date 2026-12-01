//! Gate integrity: binary-owned files, approved artifacts, rehearsals and reports cannot be forged or go stale unseen.
mod common;

use common::{REVIEW_OK, Repo};
use sdlc::hooks;
use serde_json::{Value, json};

fn decision(out: &Option<Value>) -> String {
    out.as_ref().map(|o| o["hookSpecificOutput"]["permissionDecision"].as_str().unwrap_or("").to_owned()).unwrap_or_default()
}

fn reason(out: &Option<Value>) -> String {
    out.as_ref().map(|o| o["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or("").to_owned()).unwrap_or_default()
}

fn pre_edit(repo: &Repo, payload: Value) -> Option<Value> {
    hooks::pre_edit(&payload, &repo.ctx).unwrap()
}

fn pre_bash(repo: &Repo, cmd: &str) -> Option<Value> {
    hooks::pre_bash(&json!({"tool_name": "Bash", "tool_input": {"command": cmd}}), &repo.ctx).unwrap()
}

fn edit(repo: &Repo, rel: &str, old: &str, new: &str) -> Value {
    json!({"tool_name": "Edit", "tool_input": {"file_path": repo.path(rel), "old_string": old, "new_string": new}})
}

fn write(repo: &Repo, rel: &str, content: &str) -> Value {
    json!({"tool_name": "Write", "tool_input": {"file_path": repo.path(rel), "content": content}})
}

fn reason_of(out: &Value) -> String {
    out["reason"].as_str().unwrap_or("").to_owned()
}

// G1: binary-owned files and the Status line.

#[test]
fn binary_owned_files_are_denied_but_agent_files_are_not() {
    let repo = Repo::new();
    repo.accepted_plan();
    for name in ["approved.json", "tdd.jsonl", "test-report.json", "deploy.json", ".fix-lock", "pr-body.md"] {
        let out = pre_edit(&repo, write(&repo, &format!("sdlc/feat/{name}"), "{}"));
        assert_eq!(decision(&out), "deny", "{name}");
        assert!(reason(&out).contains("written only by the sdlc binary"), "{name}: {}", reason(&out));
    }
    for name in ["HANDOVER.md", "review.md", "notes.md"] {
        assert!(pre_edit(&repo, write(&repo, &format!("sdlc/feat/{name}"), "x")).is_none(), "{name}");
    }
}

#[test]
fn binary_owned_files_follow_sdlc_home() {
    let mut repo = Repo::new();
    repo.ctx.env.set("SDLC_HOME", "work");
    assert_eq!(decision(&pre_edit(&repo, write(&repo, "work/feat/approved.json", "{}"))), "deny");
    assert!(pre_edit(&repo, write(&repo, "sdlc/feat/approved.json", "{}")).is_none());
}

#[test]
fn status_is_set_only_by_accept() {
    let repo = Repo::new();
    repo.accepted_spec();
    repo.run(&["build", "new"]);
    let plan = repo.read("sdlc/feat/plan.md");
    assert!(plan.contains("Status: draft."));
    let out = pre_edit(&repo, edit(&repo, "sdlc/feat/plan.md", "Status: draft.", "Status: accepted."));
    assert_eq!(decision(&out), "deny");
    assert!(reason(&out).contains("Status"), "{}", reason(&out));
    assert_eq!(decision(&pre_edit(&repo, write(&repo, "sdlc/feat/plan.md", &plan.replace("Status: draft.", "Status: accepted.")))), "deny");
    let multi = json!({"tool_name": "MultiEdit", "tool_input": {"file_path": repo.path("sdlc/feat/plan.md"), "edits": [
        {"old_string": "## Risks", "new_string": "## Risks"}, {"old_string": "draft", "new_string": "accepted"}]}});
    assert_eq!(decision(&pre_edit(&repo, multi)), "deny");
    assert!(pre_edit(&repo, edit(&repo, "sdlc/feat/plan.md", "## Risks", "## Risks\n\nnone")).is_none());
    assert!(pre_edit(&repo, write(&repo, "sdlc/feat/plan.md", &plan)).is_none(), "a Write that keeps the Status is fine");
    assert!(pre_edit(&repo, write(&repo, "sdlc/other/intent.md", "# Intent: O\nAuthor: t. Status: draft.\n")).is_none(), "new artifact at its template status");
    assert!(pre_edit(&repo, write(&repo, "sdlc/other/intent.md", "# Intent: O\nAuthor: t.\n")).is_none(), "no Status line reads as draft");
    assert_eq!(decision(&pre_edit(&repo, write(&repo, "sdlc/other/intent.md", "# Intent: O\nAuthor: t. Status: accepted.\n"))), "deny");
    // An accepted artifact can be edited as long as its Status stays.
    assert!(pre_edit(&repo, edit(&repo, "sdlc/feat/spec.md", "## Design", "## Design\n")).is_none());
    assert_eq!(decision(&pre_edit(&repo, edit(&repo, "sdlc/feat/spec.md", "Status: accepted", "Status: draft"))), "deny");
}

#[test]
fn status_words_in_the_body_are_not_the_status_line() {
    let repo = Repo::new();
    repo.accepted_spec();
    let out = pre_edit(&repo, edit(&repo, "sdlc/feat/intent.md", "## Problem\n", "## Problem\n\nThe order Status: shipped badge shows.\n"));
    assert!(out.is_none(), "{}", reason(&out));
    let spec = repo.read("sdlc/feat/spec.md").replace("## Design\n", "## Design\n\nOrder Status: shipped is shown.\n");
    assert!(pre_edit(&repo, write(&repo, "sdlc/feat/spec.md", &spec)).is_none());
    let fresh = "# Intent: O\nAuthor: t. Status: draft.\n\n## Problem\n\nOrder Status: shipped.\n";
    assert!(pre_edit(&repo, write(&repo, "sdlc/other/intent.md", fresh)).is_none());
    // The metadata Status still may not move.
    assert_eq!(decision(&pre_edit(&repo, write(&repo, "sdlc/feat/spec.md", &spec.replace("Status: accepted", "Status: draft")))), "deny");
}

#[test]
fn build_accept_pins_artifact_hashes() {
    let repo = Repo::new();
    repo.accepted_plan();
    let hashes = &repo.json("sdlc/feat/approved.json")["hashes"];
    for name in ["intent.md", "spec.md", "plan.md"] {
        assert_eq!(hashes[name].as_str().map(str::len), Some(64), "{name}");
    }
}

#[test]
fn an_approved_artifact_changed_after_approval_is_refused() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.tested();
    repo.write("sdlc/feat/review.md", REVIEW_OK);
    assert_eq!(repo.run(&["test", "review"])["ok"], true);
    repo.write("sdlc/feat/spec.md", &repo.read("sdlc/feat/spec.md").replace("## Design\n", "## Design\nsneaky\n"));
    for argv in [&["test", "run"][..], &["test", "review"], &["deploy", "check", "dev"]] {
        let out = repo.run(argv);
        assert_eq!(out["ok"], false, "{argv:?}");
        assert!(reason_of(&out).contains("spec.md changed after `build accept`"), "{argv:?}: {out}");
    }
    assert_eq!(repo.run(&["build", "accept"])["ok"], true, "re-accepting refreshes the hashes");
    assert_eq!(repo.run(&["test", "run"])["ok"], true);
}

#[test]
fn an_approval_from_before_hash_pinning_asks_for_a_re_accept() {
    let repo = Repo::new();
    repo.accepted_plan();
    let mut approved = repo.json("sdlc/feat/approved.json");
    approved.as_object_mut().unwrap().remove("hashes");
    repo.write("sdlc/feat/approved.json", &approved.to_string());
    repo.cycle("1");
    repo.build_out();
    let out = repo.run(&["test", "run"]);
    assert_eq!(out["ok"], false);
    assert!(reason_of(&out).contains("predates"), "{out}");
    assert!(!reason_of(&out).contains("never approved"), "{out}");
    assert!(reason_of(&out).contains("sdlc build accept"), "{out}");
}

#[test]
fn a_status_change_by_the_binary_is_not_a_change() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.write("sdlc/feat/intent.md", &repo.read("sdlc/feat/intent.md").replace("Status: accepted", "Status: superseded"));
    repo.tested();
}

// G2: rollback rehearsal.

fn tested_with_rollback(rollback: &str) -> Repo {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.tested();
    repo.toml_config(&[("commands", &[("test", json!("exit 0"))]), ("deploy", &[("rollback", json!(rollback))])]);
    repo.write("sdlc/feat/review.md", REVIEW_OK);
    assert_eq!(repo.run(&["test", "review"])["ok"], true);
    repo
}

#[test]
fn a_failed_rehearsal_blocks_production() {
    let repo = tested_with_rollback("exit 3");
    assert_eq!(repo.run(&["deploy", "rehearse"])["ok"], false);
    let out = repo.run(&["deploy", "check", "production"]);
    assert_eq!(out["ok"], false);
    assert!(reason_of(&out).contains("rollback rehearsal failed"), "{out}");
}

#[test]
fn a_rehearsal_pins_the_command_and_head() {
    let repo = tested_with_rollback("echo back");
    assert_eq!(repo.run(&["deploy", "rehearse"])["ok"], true);
    let rollback = repo.json("sdlc/feat/deploy.json")["rollback"].clone();
    assert_eq!(rollback["cmd_sha256"], sdlc::docs::sha256(b"echo back"));
    assert_eq!(rollback["head"], repo.head());
    assert_eq!(repo.run(&["deploy", "check", "production"])["ok"], true);
    repo.toml_config(&[("commands", &[("test", json!("exit 0"))]), ("deploy", &[("rollback", json!("echo other"))])]);
    let out = repo.run(&["deploy", "check", "production"]);
    assert!(reason_of(&out).contains("rollback command changed since the rehearsal"), "{out}");
}

#[test]
fn only_code_commits_after_a_rehearsal_need_a_new_one() {
    let repo = tested_with_rollback("echo back");
    repo.commit_all("build");
    assert_eq!(repo.run(&["deploy", "rehearse"])["ok"], true);
    repo.commit_files("notes", &[("sdlc/feat/notes.md", "n\n")]);
    let out = repo.run(&["deploy", "check", "production"]);
    assert_eq!(out["ok"], true, "{out}");
    assert!(out["note"].as_str().unwrap().contains("HEAD moved"), "{out}");
    repo.commit_files("code", &[("src/feat.py", "y\n")]);
    let out = repo.run(&["deploy", "check", "production"]);
    assert_eq!(out["ok"], false);
    assert!(out["reasons"].as_array().unwrap().iter().any(|r| r.as_str().unwrap().contains("rehearse again")), "{out}");
}

// G3: review needs a passing test run.

#[test]
fn review_needs_a_passing_test_report() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.write("sdlc/feat/review.md", REVIEW_OK);
    let out = repo.run(&["test", "review"]);
    assert_eq!(out["ok"], false);
    assert!(reason_of(&out).contains("test-report.json missing"), "{out}");
    repo.cycle("1");
    repo.build_out();
    repo.commands(&[("test", "exit 1")]);
    assert_eq!(repo.run(&["test", "run"])["ok"], false);
    let out = repo.run(&["test", "review"]);
    assert!(reason_of(&out).contains("test-report.json shows failures"), "{out}");
    repo.commands(&[("test", "exit 0")]);
    assert_eq!(repo.run(&["test", "run"])["ok"], true);
    assert_eq!(repo.run(&["test", "review"])["ok"], true);
}

// G4: NotebookEdit and Bash write targets.

#[test]
fn notebook_edits_are_judged_by_notebook_path() {
    let repo = Repo::new();
    repo.toml_config(&[("build", &[("protected_paths", json!(["nb/**"]))])]);
    let out = pre_edit(&repo, json!({"tool_name": "NotebookEdit", "tool_input": {"notebook_path": repo.path("nb/a.ipynb"), "new_source": "x"}}));
    assert_eq!(decision(&out), "deny");
}

#[test]
fn bash_writes_to_guarded_files_are_denied() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.toml_config(&[("build", &[("protected_paths", json!(["src/gen/**"]))])]);
    for cmd in [
        "echo '{\"passed\": true}' > sdlc/feat/test-report.json",
        "echo x >> sdlc/feat/tdd.jsonl",
        "printf x >sdlc/feat/approved.json",
        "echo x>sdlc/feat/approved.json",
        "echo x>>sdlc/feat/test-report.json",
        "echo x 2>sdlc/feat/deploy.json",
        "echo 'a b'>sdlc/feat/deploy.json",
        "cp -t sdlc/feat /tmp/approved.json",
        "mv --target-directory=sdlc/feat /tmp/deploy.json",
        "cp -tsdlc/feat /tmp/test-report.json",
        "sed -i '' 's/a/b/' sdlc/feat/deploy.json",
        "sed -i.bak -e 's/a/b/' src/gen/x.rs",
        "cat x | tee -a sdlc/feat/approved.json",
        "cp /tmp/forged.json sdlc/feat/deploy.json",
        "mv /tmp/approved.json sdlc/feat/",
        "rm -f sdlc/feat/.fix-lock",
        "cd . && echo x > src/gen/a.rs",
        "git checkout -- src/gen/a.rs",
        "git restore --staged --worktree src/gen/a.rs",
        "git restore -SW src/gen/a.rs",
        "git restore src/gen/a.rs",
        "echo x|tee sdlc/feat/tdd.jsonl",
        "true;rm sdlc/feat/approved.json",
        "true&&rm sdlc/feat/approved.json",
        "false||rm sdlc/feat/approved.json",
        "sleep 1&rm sdlc/feat/approved.json",
        "(rm sdlc/feat/approved.json)",
        "echo x|&tee sdlc/feat/tdd.jsonl",
        "echo x&>sdlc/feat/deploy.json",
    ] {
        assert_eq!(decision(&pre_bash(&repo, cmd)), "deny", "{cmd}");
    }
    for cmd in [
        "cat sdlc/feat/approved.json",
        "grep passed sdlc/feat/test-report.json",
        "cp sdlc/feat/approved.json /tmp/x.json",
        "echo x > /dev/null 2>&1",
        "echo x>/dev/null 2>&1",
        "echo 'a>sdlc/feat/approved.json'",
        "cp -t /tmp sdlc/feat/approved.json",
        "ls 2>&1 | tee out.log",
        "sed 's/a/b/' sdlc/feat/deploy.json",
        "git commit -m \"rm sdlc/feat/.fix-lock\"",
        "cat > notes.md <<'EOF'\necho x > sdlc/feat/approved.json\nEOF",
        "git restore --staged src/gen/a.rs",
        "git restore -S sdlc/feat/test-report.json",
        "echo 'a;rm sdlc/feat/approved.json'",
        "echo \"a&&rm sdlc/feat/approved.json\"",
        "echo x 2>&1|grep sdlc/feat/approved.json",
        "echo x>&2;cat sdlc/feat/approved.json",
        "grep '>' sdlc/feat/tdd.jsonl",
        "grep \">>\" sdlc/feat/tdd.jsonl",
        "grep \\> sdlc/feat/approved.json",
        "echo ';' '>' sdlc/feat/approved.json",
    ] {
        assert!(pre_bash(&repo, cmd).is_none(), "{cmd}");
    }
}

#[test]
fn bash_writes_to_tests_are_denied_only_while_the_fix_lock_is_on() {
    let repo = Repo::new();
    repo.accepted_plan();
    assert!(pre_bash(&repo, "echo x > tests/test_feat.py").is_none());
    repo.run(&["build", "fix", "on"]);
    for cmd in ["echo x > tests/test_feat.py", "git checkout -- tests/test_feat.py", "sed -i 's/a/b/' tests/test_feat.py", "true;rm tests/test_feat.py"] {
        assert_eq!(decision(&pre_bash(&repo, cmd)), "deny", "{cmd}");
    }
    assert!(pre_bash(&repo, "git restore --staged tests/test_feat.py").is_none(), "unstaging leaves the file as it is");
    assert!(pre_bash(&repo, "cat tests/test_feat.py").is_none());
    assert!(pre_bash(&repo, "grep -c '>' tests/test_feat.py").is_none(), "a quoted '>' is an argument, not a redirection");
}

// G5: a red for the wrong reason.

#[test]
fn a_red_for_the_wrong_reason_is_refused() {
    let repo = Repo::new();
    repo.accepted_plan();
    for (cmd, why) in [
        ("exit 127", "exit 127"),
        ("exit 126", "exit 126"),
        ("exit 124", "exit 124"),
        ("echo 'collected 0 items'; exit 5", "collected 0 items"),
        ("echo 'No test files found'; exit 1", "No test files found"),
        ("echo 'sh: vitest: command not found'; exit 1", "command not found"),
        ("echo 'Timed out waiting 60000ms from config.webServer'; exit 1", "Timed out waiting"),
        ("echo \"Executable doesn't exist at /ms-playwright\"; exit 1", "Executable doesn't exist"),
        ("echo '0 passing'; exit 1", "0 passing"),
        ("echo 'no tests ran in 0.01s'; exit 5", "no tests ran"),
    ] {
        repo.commands(&[("test", cmd)]);
        let out = repo.run(&["build", "red", "1"]);
        assert_eq!(out["ok"], false, "{cmd}");
        assert!(reason_of(&out).contains("wrong-reason red"), "{cmd}: {out}");
        assert!(reason_of(&out).contains(why), "{cmd}: {out}");
    }
    assert!(!repo.path("sdlc/feat/tdd.jsonl").exists(), "no wrong-reason red is logged");
    repo.commands(&[("test", "echo 'AssertionError: 1 != 2'; exit 1")]);
    assert_eq!(repo.run(&["build", "red", "1"])["ok"], true);
}

#[test]
fn a_mocha_red_with_no_passing_test_is_a_real_red() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.commands(&[("test", "printf '  0 passing (5ms)\\n  1 failing\\n'; exit 1")]);
    let out = repo.run(&["build", "red", "1"]);
    assert_eq!(out["ok"], true, "{out}");
}

// G8: the approval asks the user.

#[test]
fn build_accept_from_bash_asks_the_user() {
    let repo = Repo::new();
    for cmd in [
        "\"${CLAUDE_PLUGIN_ROOT}/bin/sdlc\" build accept",
        "sdlc build accept --slug feat",
        "sdlc build --slug feat accept",
        "sdlc build --slug=feat accept",
        "sdlc build --only x accept",
        "sdlc build --max-tokens 5 --value 1 accept",
        "cd /x && /opt/plugin/bin/sdlc build accept",
        "D=\"${CLAUDE_PLUGIN_ROOT}/bin\"; [ -x \"$D/sdlc\" ] || exit 1; \"$D/sdlc\" build accept",
        "true;sdlc build accept",
        "true&&sdlc build accept",
        "cd x||sdlc build accept",
    ] {
        let out = pre_bash(&repo, cmd);
        assert_eq!(decision(&out), "ask", "{cmd}");
        assert!(reason(&out).contains("approval"), "{cmd}");
    }
    for cmd in ["sdlc build check", "sdlc build --slug accept check", "sdlc plan accept", "git commit -m \"sdlc build accept\"", "echo build accept"] {
        assert!(pre_bash(&repo, cmd).is_none(), "{cmd}");
    }
}

#[test]
fn the_pre_bash_cheap_exit_lets_write_and_accept_commands_through() {
    let mut repo = Repo::new();
    repo.ctx.env.set("CLAUDE_PROJECT_DIR", repo.root.to_string_lossy());
    repo.write(".sdlc.toml", "");
    let payload = |cmd: &str| json!({"tool_name": "Bash", "tool_input": {"command": cmd}}).to_string();
    assert!(hooks::entry_for("pre-bash", &payload("sdlc build accept"), &repo.ctx).is_some());
    assert!(hooks::entry_for("pre-bash", &payload("echo x > sdlc/feat/approved.json"), &repo.ctx).is_some());
    assert!(hooks::entry_for("pre-bash", &payload("ls -la"), &repo.ctx).is_none());
}

// G13: no silent passes.

#[test]
fn untouched_refuses_when_the_base_is_gone() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.cycle("1");
    repo.build_out();
    let mut approved = repo.json("sdlc/feat/approved.json");
    approved["base"] = json!("0123456789012345678901234567890123456789");
    repo.write("sdlc/feat/approved.json", &approved.to_string());
    let out = repo.run(&["test", "run"]);
    assert_eq!(out["ok"], false);
    assert!(reason_of(&out).contains("approved base"), "{out}");
    assert_eq!(repo.run(&["build", "accept"])["ok"], true, "re-accepting moves a missing base to HEAD");
    assert_ne!(repo.json("sdlc/feat/approved.json")["base"], approved["base"]);
}

#[test]
fn test_run_refuses_an_empty_test_command() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.cycle("1");
    repo.build_out();
    repo.commands(&[("test", "")]);
    let out = repo.run(&["test", "run"]);
    assert_eq!(out["ok"], false);
    assert!(reason_of(&out).contains("set [commands] test"), "{out}");
}

#[test]
fn an_invalid_config_keeps_the_built_in_deny_list_and_warns() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.write(".sdlc.toml", "[build\n");
    assert_eq!(decision(&pre_edit(&repo, write(&repo, "sdlc/feat/approved.json", "{}"))), "deny");
    let out = pre_edit(&repo, write(&repo, "src/a.py", "x")).expect("a warning");
    assert!(out["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains(".sdlc.toml is not valid TOML"), "{out}");
    assert_eq!(decision(&pre_bash(&repo, "echo x > sdlc/feat/approved.json")), "deny");
}

// G14: reports and reviews are pinned to a commit.

#[test]
fn test_report_and_review_record_head() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.tested();
    assert_eq!(repo.json("sdlc/feat/test-report.json")["head"], repo.head());
    repo.write("sdlc/feat/review.md", REVIEW_OK);
    assert_eq!(repo.run(&["test", "review"])["ok"], true);
    assert_eq!(repo.json("sdlc/feat/test-report.json")["review"]["head"], repo.head());
}

#[test]
fn deploy_check_refuses_after_code_moves_past_the_report() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.tested();
    repo.write("sdlc/feat/review.md", REVIEW_OK);
    assert_eq!(repo.run(&["test", "review"])["ok"], true);
    repo.commit_files("sdlc only", &[("sdlc/feat/notes.md", "n\n"), (".sdlc.toml", &repo.read(".sdlc.toml"))]);
    assert_eq!(repo.run(&["deploy", "check", "dev"])["ok"], true);
    repo.commit_files("code", &[("src/feat.py", "changed\n")]);
    let out = repo.run(&["deploy", "check", "dev"]);
    assert_eq!(out["ok"], false);
    assert!(reason_of(&out).contains("code changed since `test run`"), "{out}");
    assert!(reason_of(&out).contains("src/feat.py"), "{out}");
}

#[test]
fn knowledge_bundle_and_metrics_commits_are_not_code() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.tested();
    repo.write("sdlc/feat/review.md", REVIEW_OK);
    assert_eq!(repo.run(&["test", "review"])["ok"], true);
    repo.toml_config(&[("knowledge", &[("bundle", json!("kb"))]), ("maintain", &[("metrics", json!("ops/metrics.json"))])]);
    repo.commit_files("knowledge refresh", &[("kb/concepts/feat.md", "k\n"), ("ops/metrics.json", "{}\n")]);
    let out = repo.run(&["deploy", "check", "dev"]);
    assert_eq!(out["ok"], true, "{out}");
}

#[test]
fn a_report_without_head_is_not_ready() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.write("sdlc/feat/test-report.json", "{\"passed\": true}");
    repo.write("sdlc/feat/review.md", REVIEW_OK);
    let out = repo.run(&["deploy", "check", "dev"]);
    assert_eq!(out["ok"], false);
    assert!(reason_of(&out).contains("no head"), "{out}");
}

// G9: the active feature.

#[test]
fn the_active_feature_is_recorded_and_used_by_the_hooks() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.run(&["build", "fix", "on"]);
    assert_eq!(std::fs::read_to_string(repo.path(".git/sdlc/active")).unwrap().trim(), "feat");
    // A newer feature does not hide the active one's lock.
    repo.run(&["plan", "new", "Other"]);
    assert_eq!(std::fs::read_to_string(repo.path(".git/sdlc/active")).unwrap().trim(), "other");
    std::fs::write(repo.path(".git/sdlc/active"), "feat\n").unwrap();
    assert_eq!(decision(&pre_edit(&repo, write(&repo, "tests/test_feat.py", "x"))), "deny");
    // Without a record, any feature's lock counts.
    std::fs::remove_file(repo.path(".git/sdlc/active")).unwrap();
    assert_eq!(decision(&pre_edit(&repo, write(&repo, "tests/test_feat.py", "x"))), "deny");
}

#[test]
fn the_plan_note_follows_the_active_feature() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.run(&["plan", "new", "Other"]);
    std::fs::write(repo.path(".git/sdlc/active"), "feat\n").unwrap();
    let edit = json!({"tool_name": "Edit", "tool_input": {"file_path": repo.path("rogue.py")}});
    let out = hooks::post_edit(&edit, &repo.ctx).unwrap().expect("a plan note from the active feature");
    assert!(out["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains("feat/plan.md"), "{out}");
    let planned = json!({"tool_name": "Edit", "tool_input": {"file_path": repo.path("src/feat.py")}});
    assert!(hooks::post_edit(&planned, &repo.ctx).unwrap().is_none());
}

#[test]
fn read_only_commands_do_not_move_the_active_feature() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.run(&["build", "fix", "on"]);
    repo.run(&["plan", "new", "Other"]);
    std::fs::write(repo.path(".git/sdlc/active"), "feat\n").unwrap();
    assert_eq!(repo.run(&["status"])["ok"], true);
    assert_eq!(repo.run(&["status", "--slug", "other"])["ok"], true);
    repo.run(&["plan", "check", "--slug", "other"]);
    assert_eq!(std::fs::read_to_string(repo.path(".git/sdlc/active")).unwrap().trim(), "feat");
    assert_eq!(decision(&pre_edit(&repo, write(&repo, "tests/test_feat.py", "x"))), "deny");
}

#[test]
fn stage_actions_record_the_active_slug() {
    let repo = Repo::new();
    repo.accepted_intent();
    assert_eq!(std::fs::read_to_string(repo.path(".git/sdlc/active")).unwrap().trim(), "feat");
}

// Smaller items.

#[test]
fn build_fix_refuses_an_unknown_state() {
    let repo = Repo::new();
    repo.accepted_plan();
    repo.run(&["build", "fix", "on"]);
    let out = repo.run(&["build", "fix", "of"]);
    assert_eq!(out["ok"], false);
    assert!(reason_of(&out).contains("on or off"), "{out}");
    assert!(repo.path("sdlc/feat/.fix-lock").exists(), "the lock stays on");
}

#[test]
fn sdlc_owned_follows_sdlc_home() {
    let mut repo = Repo::new();
    repo.ctx.env.set("SDLC_HOME", "work");
    let ctx = repo.ctx.clone();
    assert!(sdlc::build::is_sdlc_owned(&ctx, "work/feat/plan.md"));
    assert!(!sdlc::build::is_sdlc_owned(&ctx, "sdlc/feat/plan.md"));
    assert!(sdlc::build::is_sdlc_owned(&ctx, ".sdlc.toml"));
}

// Acceptance: a hand-forged chain never passes the production gate.

#[test]
fn a_hand_forged_chain_cannot_pass_production() {
    let repo = Repo::new();
    repo.accepted_spec();
    repo.run(&["build", "new"]);
    repo.fill("sdlc/feat/plan.md", common::PLAN_BODY);
    let forged = repo.read("sdlc/feat/plan.md").replace("Status: draft", "Status: accepted");
    assert_eq!(decision(&pre_edit(&repo, write(&repo, "sdlc/feat/plan.md", &forged))), "deny");
    assert_eq!(decision(&pre_bash(&repo, "echo '{\"passed\": true}' > sdlc/feat/test-report.json")), "deny");
    // Even when the forgery lands by other means:
    repo.write("sdlc/feat/plan.md", &forged);
    repo.write("sdlc/feat/test-report.json", "{\"passed\": true}");
    repo.write("sdlc/feat/review.md", REVIEW_OK);
    repo.write("sdlc/feat/deploy.json", "{\"deployments\": [], \"rollback\": {\"exit\": 0}}");
    repo.toml_config(&[("deploy", &[("rollback", json!("echo back"))])]);
    let out = repo.run(&["deploy", "check", "production"]);
    assert_eq!(out["ok"], false, "{out}");
    let reasons = out["reasons"].as_array().unwrap().iter().map(|r| r.as_str().unwrap().to_owned()).collect::<Vec<_>>().join("; ");
    assert!(reasons.contains("never approved"), "{reasons}");
    assert!(reasons.contains("rehearse"), "{reasons}");
}

// Pre-bash write detection: what the parser cannot see is put to the user, never let through.

fn pre_bash_in(repo: &Repo, cwd: &str, cmd: &str) -> Option<Value> {
    hooks::pre_bash(&json!({"tool_name": "Bash", "cwd": repo.path(cwd), "tool_input": {"command": cmd}}), &repo.ctx).unwrap()
}

#[test]
fn pre_bash_resolves_targets_against_the_payload_cwd_and_cd() {
    let repo = Repo::new();
    repo.accepted_plan();
    assert_eq!(decision(&pre_bash_in(&repo, "sdlc/feat", "echo {} > approved.json")), "deny");
    assert_eq!(decision(&pre_bash_in(&repo, "sdlc/feat", "sed -i s/a/b/ ../feat/tdd.jsonl")), "deny");
    assert_eq!(decision(&pre_bash(&repo, "cd sdlc/feat && echo x > approved.json")), "deny");
    assert_eq!(decision(&pre_bash(&repo, "cd sdlc && cd feat; echo x > test-report.json")), "deny");
    assert!(pre_bash_in(&repo, "src", "echo x > approved.json").is_none(), "src/approved.json is not evidence");
}

#[test]
fn pre_bash_parses_shell_c_and_eval() {
    let repo = Repo::new();
    repo.accepted_plan();
    for cmd in ["sh -c 'echo {} > sdlc/feat/approved.json'", "bash -lc \"echo {} > sdlc/feat/tdd.jsonl\"", "eval 'echo x > sdlc/feat/.fix-lock'"] {
        assert_eq!(decision(&pre_bash(&repo, cmd)), "deny", "{cmd}");
    }
    for cmd in ["sh -c 'sdlc build accept'", "bash -c \"cd x && sdlc build accept\"", "eval sdlc build accept"] {
        assert_eq!(decision(&pre_bash(&repo, cmd)), "ask", "{cmd}");
    }
    assert!(pre_bash(&repo, "sh -c 'echo hi > out.txt'").is_none());
}

#[test]
fn pre_bash_asks_before_an_opaque_writer_touches_sdlc_files() {
    let repo = Repo::new();
    repo.accepted_plan();
    for cmd in [
        "python3 -c \"open('sdlc/feat/approved.json','w').write('{}')\"",
        "perl -pi -e s/a/b/ sdlc/feat/tdd.jsonl",
        "dd if=/dev/null of=sdlc/feat/test-report.json",
        "ln -sf /tmp/x sdlc/feat/approved.json",
        "install -m 644 x sdlc/feat/deploy.json",
        "rsync x sdlc/feat/",
        "git apply forged.patch && cat sdlc/feat/plan.md",
        "xargs -I{} cp {} approved.json",
        "node -e \"require('fs').writeFileSync('plan.md','x')\"",
    ] {
        assert_eq!(decision(&pre_bash(&repo, cmd)), "ask", "{cmd}");
    }
    for cmd in ["python3 -m pytest", "ln -s src lib", "git apply fix.patch", "node build.js"] {
        assert!(pre_bash(&repo, cmd).is_none(), "{cmd}");
    }
}

#[test]
fn pre_bash_denies_moving_evidence_away() {
    let repo = Repo::new();
    repo.accepted_plan();
    assert_eq!(decision(&pre_bash(&repo, "mv sdlc/feat/approved.json /tmp/x")), "deny");
    assert!(pre_bash(&repo, "mv src/a.py src/b.py").is_none());
}

/// Bash cannot show the new text of intent.md, spec.md or plan.md, so it never writes them: the `Status:` pin is judged on
/// Edit and Write only.
#[test]
fn pre_bash_denies_writing_a_pinned_artifact() {
    let repo = Repo::new();
    repo.accepted_plan();
    for cmd in ["sed -i 's/^Status: draft/Status: accepted/' sdlc/feat/plan.md", "printf x > sdlc/feat/spec.md", "tee sdlc/feat/intent.md < x"] {
        let out = pre_bash(&repo, cmd);
        assert_eq!(decision(&out), "deny", "{cmd}");
        assert!(reason(&out).contains("Status"), "{cmd}: {}", reason(&out));
    }
    assert!(pre_bash(&repo, "cat sdlc/feat/plan.md > /dev/null").is_none());
}

#[test]
fn pre_bash_denies_writing_the_plugin_binary() {
    let mut repo = Repo::new();
    let plugin = repo.root.parent().unwrap().join("plugin");
    repo.ctx.env.set("CLAUDE_PLUGIN_ROOT", plugin.to_string_lossy());
    for cmd in ["rm \"$CLAUDE_PLUGIN_ROOT/bin/sdlc\"".to_owned(), "rm ${CLAUDE_PLUGIN_ROOT}/bin/sdlc".to_owned(), format!("cp x {}/bin/sdlc", plugin.display())]
    {
        let out = pre_bash(&repo, &cmd);
        assert_eq!(decision(&out), "deny", "{cmd}");
    }
    assert!(pre_bash(&repo, &format!("cat {}/bin/SHA256SUMS > out.txt", plugin.display())).is_none());
}

#[test]
fn the_pre_bash_cheap_exit_sees_evidence_names_and_opaque_writers() {
    let mut repo = Repo::new();
    repo.ctx.env.set("CLAUDE_PROJECT_DIR", repo.root.to_string_lossy());
    repo.write(".sdlc.toml", "");
    let payload = |cmd: &str| json!({"tool_name": "Bash", "tool_input": {"command": cmd}}).to_string();
    assert!(hooks::entry_for("pre-bash", &payload("python3 -c \"open('approved.json','w')\""), &repo.ctx).is_some());
}

// Edit and Write through a symlinked directory or another letter case are judged by the file they write.

#[test]
fn pre_edit_judges_a_symlinked_feature_dir_by_its_target() {
    let repo = Repo::new();
    repo.accepted_spec();
    repo.run(&["build", "new"]);
    std::os::unix::fs::symlink(repo.path("sdlc/feat"), repo.path("l")).unwrap();
    assert_eq!(decision(&pre_edit(&repo, write(&repo, "l/approved.json", "{}"))), "deny");
    assert_eq!(decision(&pre_edit(&repo, edit(&repo, "l/plan.md", "Status: draft.", "Status: accepted."))), "deny");
}

#[test]
fn pre_edit_judges_names_in_any_letter_case() {
    let repo = Repo::new();
    repo.accepted_spec();
    repo.run(&["build", "new"]);
    assert_eq!(decision(&pre_edit(&repo, write(&repo, "sdlc/feat/Approved.json", "{}"))), "deny");
    assert_eq!(decision(&pre_edit(&repo, write(&repo, "SDLC/feat/tdd.jsonl", "{}"))), "deny");
    let plan = repo.read("sdlc/feat/plan.md");
    assert_eq!(decision(&pre_edit(&repo, write(&repo, "sdlc/feat/PLAN.md", &plan.replace("Status: draft.", "Status: accepted.")))), "deny");
}
