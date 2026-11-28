//! Test harness: a fresh git repo per test, the CLI driven in-process, every layer off by default.
#![allow(dead_code)]

use sdlc::project::{Ctx, Env};
use sdlc::{artifacts, cli};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

/// Layers the tests switch off unless a test turns one back on (conftest.py's defaults).
pub const OFF: &[&str] = &["SDLC_KNOWLEDGE", "SDLC_DOCS", "SDLC_WORKFLOWS", "SDLC_CHECKPOINT", "SDLC_PACKS", "SDLC_SIMPLIFY"];

pub fn plugin_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugin").canonicalize().expect("plugin/ exists")
}

/// The process env minus anything that would leak a real session or repo into the test, plus the off switches.
pub fn base_env() -> Env {
    let mut env = Env::process();
    let leaked: Vec<String> =
        env.vars().map(|(k, _)| k.clone()).filter(|k| k.starts_with("GIT_") || k.starts_with("SDLC_") || k.starts_with("CLAUDE")).collect();
    for key in leaked {
        env.remove(&key);
    }
    for key in OFF {
        env.set(*key, "off");
    }
    env.set("CLAUDE_PLUGIN_ROOT", plugin_dir().to_string_lossy());
    env
}

pub fn sh(dir: &Path, argv: &[&str]) -> String {
    let out = Command::new(argv[0]).args(&argv[1..]).current_dir(dir).env_remove("GIT_DIR").env_remove("GIT_INDEX_FILE").output().expect("spawn");
    assert!(out.status.success(), "{argv:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim_end().to_owned()
}

/// A fresh git repo with one commit; `ctx` points every mechanic at it.
pub struct Repo {
    pub tmp: TempDir,
    pub root: PathBuf,
    pub ctx: Ctx,
}

impl Repo {
    pub fn new() -> Self {
        let tmp = TempDir::new().expect("temp dir");
        let root = tmp.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        sh(&root, &["git", "init", "-q", "-b", "main"]);
        sh(&root, &["git", "config", "user.email", "t@t"]);
        sh(&root, &["git", "config", "user.name", "t"]);
        fs::write(root.join("README.md"), "x\n").unwrap();
        sh(&root, &["git", "add", "-A"]);
        sh(&root, &["git", "commit", "-qm", "init"]);
        let ctx = Ctx::new(&root, base_env());
        Self { tmp, root, ctx }
    }

    /// Invoke the CLI in-process; the verdict as JSON.
    pub fn run(&self, argv: &[&str]) -> Value {
        Value::Object(cli::main(argv, &self.ctx).unwrap_or_else(|e| panic!("bad argv {argv:?}: {e}")))
    }

    pub fn on(&mut self, key: &str) -> &mut Self {
        self.ctx.env.remove(key);
        self
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    pub fn write(&self, rel: &str, text: &str) {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    pub fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.path(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
    }

    pub fn git(&self, args: &[&str]) -> String {
        let mut argv = vec!["git"];
        argv.extend_from_slice(args);
        sh(&self.root, &argv)
    }

    /// Write `files` and commit them; HEAD.
    pub fn commit_files(&self, message: &str, files: &[(&str, &str)]) -> String {
        for (rel, text) in files {
            self.write(rel, text);
        }
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// .sdlc.toml from (table, [(key, JSON value)]): JSON scalars and lists are valid TOML values.
    pub fn toml_config(&self, tables: &[(&str, &[(&str, Value)])]) {
        let mut lines = vec![];
        for (table, values) in tables {
            lines.push(format!("[{table}]"));
            for (k, v) in *values {
                lines.push(format!("{k} = {v}"));
            }
        }
        self.write(".sdlc.toml", &(lines.join("\n") + "\n"));
    }
}

pub const INTENT_BODY: &[(&str, &str)] =
    &[("Problem", "p"), ("Proposed outcome", "o"), ("Affected users and systems", "u"), ("Constraints", "c"), ("Open questions", "none")];
pub const SPEC_BODY: &[(&str, &str)] =
    &[("Requirements", "1. r"), ("Design", "d"), ("Concerns", "none"), ("Open questions", "none"), ("Proof", "tests/test_feat.py")];
pub const PLAN_BODY: &[(&str, &str)] = &[
    ("Files that change", "- src/feat.py (new)\n- tests/test_feat.py (new)"),
    ("Order of work", "1. failing test, then implement (R1)"),
    ("Risks", "none"),
    ("Proof", "tests/test_feat.py passes"),
];
/// Every SPEC_BODY requirement has its verdict.
pub const REVIEW_OK: &str = "# Review\n\n## Bugs\n- none\n\n## Security\n- none\n\n## Compliance\n- R1: met, tests/test_feat.py\n";

impl Repo {
    /// Replace placeholder bodies under named sections with real text.
    pub fn fill(&self, rel: &str, sections: &[(&str, &str)]) {
        let mut text = self.read(rel);
        for (heading, body) in sections {
            text = artifacts::set_section(&text, heading, body);
        }
        self.write(rel, &text);
    }

    pub fn accepted_intent(&self) -> &'static str {
        self.run(&["plan", "new", "Feat"]);
        self.fill("sdlc/feat/intent.md", INTENT_BODY);
        assert_eq!(self.run(&["plan", "accept"])["ok"], true);
        "feat"
    }

    pub fn accepted_spec(&self) -> &'static str {
        self.accepted_intent();
        self.run(&["design", "new"]);
        self.fill("sdlc/feat/spec.md", SPEC_BODY);
        assert_eq!(self.run(&["design", "accept"])["ok"], true);
        "feat"
    }

    pub fn accepted_plan(&self) -> &'static str {
        self.accepted_spec();
        self.run(&["build", "new"]);
        self.fill("sdlc/feat/plan.md", PLAN_BODY);
        let out = self.run(&["build", "accept"]);
        assert_eq!(out["ok"], true, "{out}");
        "feat"
    }

    /// Change the files PLAN_BODY plans, as the build would: `test run` refuses a planned file nobody touched.
    pub fn build_out(&self) {
        for rel in ["src/feat.py", "tests/test_feat.py"] {
            self.write(rel, "x\n");
        }
    }
}

impl Repo {
    /// .sdlc.toml with just a [commands] table.
    pub fn commands(&self, commands: &[(&str, &str)]) {
        let values: Vec<(&str, Value)> = commands.iter().map(|(k, v)| (*k, Value::from(*v))).collect();
        self.toml_config(&[("commands", &values)]);
    }

    pub fn json(&self, rel: &str) -> Value {
        serde_json::from_str(&self.read(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
    }

    /// A red then a green for `step` (the test command flips from failing to passing).
    pub fn cycle(&self, step: &str) {
        self.commands(&[("test", "exit 1")]);
        assert_eq!(self.run(&["build", "red", step])["ok"], true);
        self.commands(&[("test", "exit 0")]);
        let out = self.run(&["build", "green", step]);
        assert_eq!(out["ok"], true, "{out}");
    }
}
