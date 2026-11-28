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
    assert_eq!(serde_json::from_str::<Value>(&pr).unwrap(), python_verdict("deploy pr"), "deploy pr over the Python test-report, review and approved.json");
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

fn git(args: &[&str]) -> String {
    let out = std::process::Command::new("git").args(args).current_dir(repo_root()).output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Hits that are not a call: the graph output directory and fixture names, the recorded Python baseline, the markers that
/// recognise a pre-1.0 install, and the code graph's support for parsing a project's Python sources.
fn allowed(line: &str) -> bool {
    let word = regex::Regex::new(r"\b(uv|uvx|python3?|graphify|bandit)\b").unwrap();
    let stripped = line.replace("graphify-out", "").replace("graphify-graph", "").replace("bench-python", "").replace("tree-sitter-python", "");
    !word.is_match(&stripped) || line.contains("LEGACY_GRAPHIFY") || line.contains("GRAPHIFY_SKIP_HOOK") || line.starts_with("crates/sdlc/src/graph.rs:")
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
    let changelog = std::fs::read_to_string(root.join("CHANGELOG.md")).unwrap();
    let entry = changelog.split("\n## ").nth(1).unwrap_or("");
    assert!(entry.starts_with("1.0.0"), "{changelog}");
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
    let changelog = std::fs::read_to_string(root.join("CHANGELOG.md")).unwrap();
    let start = changelog.find("## 1.0.0\n").expect("a 1.0.0 entry") + 9;
    let entry = &changelog[start..changelog[start..].find("\n## ").map_or(changelog.len(), |i| start + i)];
    for needle in ["builtin_review", "SDLC_BUILTIN_REVIEW", "already released"] {
        assert!(entry.contains(needle), "the 1.0.0 entry names {needle}");
    }
}
