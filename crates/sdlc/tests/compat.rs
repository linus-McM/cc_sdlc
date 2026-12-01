//! What the Python runtime wrote (crates/sdlc/tests/fixtures/legacy, from `xtask capture-fixtures`) still parses.

mod common;

use common::Repo;
use sdlc::artifacts as a;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn legacy(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/legacy").join(rel)
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(legacy(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

#[test]
fn artifacts_legacy_parses() {
    for (name, required) in [("intent.md", "intent.md"), ("spec.md", "spec.md"), ("plan.md", "plan.md"), ("review.md", "review.md")] {
        let text = read(&format!("sdlc/feat/{name}"));
        assert!(a::validate(&text, a::required(required)).is_empty(), "{name}: {:?}", a::validate(&text, a::required(required)));
    }
    assert_eq!(a::status(&read("sdlc/feat/plan.md")).as_deref(), Some("accepted"));
    assert_eq!(a::title(&read("sdlc/feat/intent.md")), "Feat");
    assert_eq!(a::list_items(&a::section(&read("sdlc/feat/plan.md"), "Files that change").unwrap()), vec!["src/feat.py", "tests/test_feat.py"]);
    assert_eq!(a::requirement_ids(&read("sdlc/feat/spec.md")), vec![1]);
}

/// The Python run's tree, copied into a fresh repo, read by the Rust runtime with no migration step.
fn legacy_repo() -> Repo {
    let repo = Repo::new();
    let mut stack = vec![legacy("")];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let path = e.path();
            let rel = path.strip_prefix(legacy("")).unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                stack.push(path);
            } else if rel != "verdicts.jsonl" {
                repo.write(&rel, &std::fs::read_to_string(&path).unwrap());
            }
        }
    }
    repo
}

/// What the Python runtime printed for `argv` at the end of its walk.
fn python_verdict(argv: &str) -> Value {
    read("verdicts.jsonl")
        .lines()
        .rev()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|v| v["argv"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect::<Vec<_>>().join(" ") == argv)
        .unwrap_or_else(|| panic!("no Python verdict for {argv}"))["verdict"]
        .clone()
}

#[test]
fn legacy_tree_reads_without_migration() {
    let repo = legacy_repo();
    // A feature finished before hash pinning and head recording stays finished: status reads as it did.
    assert_eq!(repo.run(&["status"]), python_verdict("status"), "status over Python-era intent, spec, plan, test-report and review");
    let watch = repo.run(&["maintain", "watch", "latency"]);
    let python = python_verdict("maintain watch latency");
    for key in ["ok", "metric", "tier", "n", "mean", "sigma", "latest"] {
        assert_eq!(watch.get(key), python.get(key), "maintain watch {key} over the Python metrics.jsonl: {watch}");
    }
    let log = sdlc::project::read_jsonl(&repo.path("sdlc/feat/tdd.jsonl")).unwrap();
    let tdd = sdlc::build::missing_steps(&repo.path("sdlc/feat"), &log).unwrap();
    assert!(tdd.is_empty(), "the Python tdd.jsonl and approved.json record step 1's cycle: {tdd:?}");
    let root = repo.root.to_string_lossy().into_owned();
    let pr = serde_json::to_string(&repo.run(&["deploy", "pr"])).unwrap().replace(&root, "<ROOT>");
    let mut pr: Value = serde_json::from_str(&pr).unwrap();
    // The Python-era .sdlc.toml still sets a key 1.0.0 removed: since config warnings, the stage entry names it.
    let warnings = pr.as_object_mut().unwrap().remove("config_warnings");
    assert_eq!(warnings, Some(serde_json::json!(["[knowledge] artifact_skew_seconds was removed in 1.0.0 (sdlc builds its own graph); delete it"])));
    // Since entry verdicts pass the workflow its args, `workflow` carries them; the Python runtime had none.
    let args = pr["workflow"].as_object_mut().unwrap().remove("args");
    assert_eq!(args, Some(serde_json::json!({"slug": "feat", "base": "main"})));
    assert_eq!(pr, python_verdict("deploy pr"), "deploy pr over the Python test-report, review and approved.json");
    let state = repo.json("sdlc/knowledge/.state.json");
    assert!(state.get("graph_commit").is_some() && state.get("updates").is_some(), "{state}");
}

#[test]
fn bundle_frontmatter_bytes_match() {
    let home = legacy("sdlc/knowledge");
    let mut stack = vec![home.clone()];
    let mut checked = 0;
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let path = e.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|x| x == "md") && path.file_name().is_some_and(|n| n != "index.md" && n != "log.md") {
                let text = std::fs::read_to_string(&path).unwrap();
                let (front, body) = sdlc::knowledge::split_document(&text);
                assert!(!front.is_empty() && !front.contains_key("_raw"), "{}", path.display());
                assert_eq!(sdlc::knowledge::dump_frontmatter(&front) + "\n" + &body, text, "{}", path.display());
                checked += 1;
            }
        }
    }
    assert!(checked >= 7, "{checked}");
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// The text of CHANGELOG.md's `## <version>` entry, up to the next heading of the same level.
fn changelog_entry(version: &str) -> String {
    let changelog = std::fs::read_to_string(repo_root().join("CHANGELOG.md")).unwrap();
    changelog.split("\n## ").find(|e| e.starts_with(&format!("{version}\n"))).unwrap_or_else(|| panic!("no {version} entry")).to_owned()
}

fn git(args: &[&str]) -> String {
    let out = std::process::Command::new("git").args(args).current_dir(repo_root()).output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Hits that are not a call: the old graph directory the graph module retires, the recorded Python baseline, the code
/// graph's support for parsing a project's Python sources, the skill override that keeps Claude from choosing Graphify,
/// and the pre-bash hook naming interpreters it cannot follow.
fn allowed(line: &str) -> bool {
    let word = regex::Regex::new(r"\b(uv|uvx|python3?|graphify|bandit)\b").unwrap();
    let stripped = line.replace("graphify-out", "").replace("bench-python", "").replace("tree-sitter-python", "");
    !word.is_match(&stripped)
        || line.starts_with("crates/sdlc/src/graph.rs:")
        || line.starts_with("crates/sdlc/src/hooks/bash.rs:")
        || line.contains("\"user-invocable-only\"")
}

#[test]
fn no_python_or_shell_tracked() {
    assert_eq!(git(&["ls-files", "*.py", "*.sh"]).trim(), "", "Python and shell files are gone");
    let hits = git(&[
        "grep",
        "-nwE",
        "uv|uvx|python3?|graphify|bandit",
        "--",
        ":!sdlc",
        ":!CHANGELOG.md",
        ":!reports",
        ":!crates/sdlc/tests",
        ":!README.md",
        ":!CLAUDE.md",
        ":!AGENTS.md",
        ":!plugin/README.md",
        ":!diagrams",
    ]);
    let left: Vec<&str> = hits.lines().filter(|l| !allowed(l)).collect();
    assert!(left.is_empty(), "files still call the old tools:\n{}", left.join("\n"));
}

#[test]
fn docs_name_rust_not_python() {
    let root = repo_root();
    for rel in [
        "README.md",
        "plugin/README.md",
        "CLAUDE.md",
        "plugin/.claude-plugin/plugin.json",
        ".claude-plugin/marketplace.json",
        "diagrams/sdlc-commands.workflow.json",
        "diagrams/sdlc-commands.html",
    ] {
        let text = std::fs::read_to_string(root.join(rel)).unwrap();
        for word in [
            "uv run",
            "uv sync",
            "uv tool",
            "Python gate",
            "pure Python",
            "Gates are Python",
            "Python does",
            "Python 3",
            "python3",
            "uv run pytest",
            "ruff",
            "sdlc.py",
            "hook.py",
            "graphify query",
            "Bandit",
            "bandit",
            "graphifyy",
        ] {
            assert!(!text.contains(word), "{rel} still says {word:?}");
        }
    }
    let claude = std::fs::read_to_string(root.join("CLAUDE.md")).unwrap();
    assert!(claude.contains("cargo test --workspace") && claude.contains("crates/sdlc"), "CLAUDE.md names the Rust commands and crate");
    let entry = changelog_entry("1.0.0");
    for word in ["uv", "Python", "Graphify", "Bandit", "download"] {
        assert!(entry.contains(word), "the 1.0.0 entry names {word}");
    }
}

#[test]
fn docs_name_builtin_review() {
    let root = repo_root();
    for rel in ["README.md", "CLAUDE.md"] {
        let text = std::fs::read_to_string(root.join(rel)).unwrap();
        for needle in ["## Built-in review", "SDLC_BUILTIN_REVIEW", "already released"] {
            assert!(text.contains(needle), "{rel} names {needle}");
        }
    }
    let entry = changelog_entry("1.0.0");
    for needle in ["builtin_review", "SDLC_BUILTIN_REVIEW", "already released"] {
        assert!(entry.contains(needle), "the 1.0.0 entry names {needle}");
    }
}

#[test]
fn a_feature_finished_before_the_gates_gets_no_plan_note_but_must_re_verify_to_deploy() {
    let repo = legacy_repo();
    let edit = serde_json::json!({"tool_name": "Edit", "tool_input": {"file_path": repo.path("rogue.py")}});
    assert!(sdlc::hooks::post_edit(&edit, &repo.ctx).unwrap().is_none(), "no plan note for a finished legacy feature");
    let out = repo.run(&["deploy", "check", "dev"]);
    assert_ne!(out["ok"], true, "deploying still needs `build accept`, `test run` and `test review` again: {out}");
}
