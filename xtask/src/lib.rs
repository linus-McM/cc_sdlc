//! Dev and CI tasks. `bench-hooks` times each hook event on a fixture repo; `capture-fixtures` records what the
//! Python runtime writes, so the Rust port can be checked against it after Python is gone.

use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

/// The timed events: the four tool-use hooks and the post-commit knowledge refresh.
pub const EVENTS: &[&str] = &["pre-edit", "pre-bash", "post-edit", "post-bash", "post-commit"];

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("xtask sits in the workspace root").to_path_buf()
}

fn run(dir: &Path, argv: &[&str]) -> io::Result<String> {
    let out = Command::new(argv[0]).args(&argv[1..]).current_dir(dir).env_remove("GIT_DIR").env_remove("GIT_INDEX_FILE").output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!("{argv:?} exited {}: {}", out.status, String::from_utf8_lossy(&out.stderr))));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn put(path: &Path, text: &str) -> io::Result<()> {
    fs::create_dir_all(path.parent().expect("a file has a parent"))?;
    fs::write(path, text)
}

const FIXTURE_SOURCES: &[(&str, &str)] = &[
    ("src/app/core.py", "from app.util import helper\n\n\ndef run():\n    return helper()\n"),
    ("src/app/util.py", "def helper():\n    return 1\n"),
    ("src/web/api.py", "from app.core import run\n\n\ndef get():\n    return run()\n"),
    ("src/web/views.py", "from web.api import get\n\n\ndef page():\n    return get()\n"),
    ("docs/guide.md", "# Guide\n"),
];

const ACCEPTED: &[(&str, &str)] = &[
    (
        "intent.md",
        "# Intent: Feat\nAuthor: t. Status: accepted.\n\n## Problem\np\n\n## Proposed outcome\no\n\n## Affected users and systems\nu\n\n## Constraints\nc\n\n## Open questions\nnone\n",
    ),
    (
        "spec.md",
        "# Spec: Feat\nFrom: intent.md (2026-11-28). Status: accepted.\n\n## Requirements\n1. r\n\n## Design\nd\n\n## Concerns\nnone\n\n## Open questions\nnone\n\n## Proof\ntests/test_feat.py\n",
    ),
    (
        "plan.md",
        "# Plan: Feat\nFrom: spec.md (2026-11-28). Status: accepted.\n\n## Files that change\n- src/feat.py (new)\n- tests/test_feat.py (new)\n\n## Order of work\n1. failing test, then implement (R1)\n\n## Risks\nnone\n\n## Proof\ntests/test_feat.py passes\n",
    ),
];

/// A git repo with sources, a deploy command (so pre-bash reaches the gate) and an accepted plan (so post-edit runs plan sync).
/// Written directly, not through either runtime, so the fixture is the same before and after the port.
pub fn fixture(dir: &Path) -> io::Result<PathBuf> {
    let root = dir.join("fixture");
    fs::create_dir_all(&root)?;
    run(&root, &["git", "init", "-q", "-b", "main"])?;
    run(&root, &["git", "config", "user.email", "t@t"])?;
    run(&root, &["git", "config", "user.name", "t"])?;
    for (rel, text) in FIXTURE_SOURCES {
        put(&root.join(rel), text)?;
    }
    put(&root.join(".sdlc.toml"), "[commands]\ntest = \"true\"\n\n[deploy]\ncommand = \"./deploy.sh {env}\"\n\n[checkpoint]\nenabled = false\n")?;
    for (name, text) in ACCEPTED {
        put(&root.join("sdlc/feat").join(name), text)?;
    }
    run(&root, &["git", "add", "-A"])?;
    run(&root, &["git", "commit", "-qm", "fixture"])?;
    let base = run(&root, &["git", "rev-parse", "HEAD"])?;
    let approved =
        json!({"base": base.trim(), "ts": "2026-11-28", "files": ["src/feat.py", "tests/test_feat.py"], "steps": {"1": "failing test, then implement (R1)"}});
    put(&root.join("sdlc/feat/approved.json"), &format!("{approved:#}\n"))?;
    Ok(root)
}

/// What one event's run receives on stdin.
pub fn payload(root: &Path, event: &str) -> Value {
    let file = root.join("src/app/core.py").to_string_lossy().into_owned();
    let cwd = root.to_string_lossy().into_owned();
    match event {
        "pre-edit" => json!({"hook_event_name": "PreToolUse", "tool_name": "Edit", "tool_input": {"file_path": file}, "cwd": cwd}),
        "post-edit" => json!({"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_input": {"file_path": file}, "cwd": cwd}),
        "pre-bash" => json!({"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": {"command": "./deploy.sh production"}, "cwd": cwd}),
        "post-bash" => json!({"hook_event_name": "PostToolUse", "tool_name": "Bash", "tool_input": {"command": "git commit -m x"}, "cwd": cwd}),
        _ => json!({"cwd": cwd}),
    }
}

/// How each event is started.
#[derive(Debug, Clone)]
pub enum Runner {
    /// The commands in a hooks.json, run through `sh -c` as Claude Code runs them; post-commit is the Python
    /// post-commit work (Graphify's rebuild, then `sdlc knowledge refresh`).
    Hooks { hooks: PathBuf, plugin: PathBuf },
    /// The Rust binary: `<bin> hook <event>`.
    Bin(PathBuf),
    /// A shell line with `{event}` substituted (tests).
    Shell(String),
}

const MATCHERS: &[(&str, &str, &str)] = &[
    ("pre-edit", "PreToolUse", "Edit|Write|MultiEdit"),
    ("pre-bash", "PreToolUse", "Bash"),
    ("post-edit", "PostToolUse", "Edit|Write|MultiEdit"),
    ("post-bash", "PostToolUse", "Bash"),
];

impl Runner {
    fn line(&self, event: &str) -> io::Result<String> {
        match self {
            Runner::Shell(line) => Ok(line.replace("{event}", event)),
            Runner::Bin(bin) => Ok(format!("'{}' hook {event}", bin.display())),
            Runner::Hooks { plugin, .. } if event == "post-commit" => {
                Ok(format!("graphify update . >/dev/null && uv run --no-project '{}/scripts/sdlc.py' knowledge refresh", plugin.display()))
            }
            Runner::Hooks { hooks, .. } => {
                let doc: Value = serde_json::from_str(&fs::read_to_string(hooks)?).map_err(io::Error::other)?;
                let (_, kind, matcher) = MATCHERS.iter().find(|(e, _, _)| *e == event).ok_or_else(|| io::Error::other(format!("unknown event {event}")))?;
                doc["hooks"][kind]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|entry| entry["matcher"] == *matcher)
                    .and_then(|entry| entry["hooks"][0]["command"].as_str())
                    .map(str::to_owned)
                    .ok_or_else(|| io::Error::other(format!("{} has no {kind} {matcher} hook", hooks.display())))
            }
        }
    }

    fn plugin(&self) -> PathBuf {
        match self {
            Runner::Hooks { plugin, .. } => plugin.clone(),
            _ => repo_root().join("plugin"),
        }
    }
}

/// Wall time of one run in milliseconds; the event must exit 0.
fn time_once(runner: &Runner, root: &Path, event: &str) -> io::Result<f64> {
    let line = runner.line(event)?;
    let input = payload(root, event).to_string();
    let start = Instant::now();
    let mut child = Command::new("sh")
        .args(["-c", &line])
        .current_dir(root)
        .env("CLAUDE_PLUGIN_ROOT", runner.plugin())
        .env("CLAUDE_PROJECT_DIR", root)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    child.stdin.take().expect("piped").write_all(input.as_bytes())?;
    let out = child.wait_with_output()?;
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    if !out.status.success() {
        return Err(io::Error::other(format!("{event} exited {}: {}", out.status, String::from_utf8_lossy(&out.stderr))));
    }
    Ok(ms)
}

pub fn median(samples: &mut [f64]) -> f64 {
    samples.sort_by(f64::total_cmp);
    let n = samples.len();
    if n == 0 {
        return 0.0;
    }
    if n % 2 == 1 { samples[n / 2] } else { (samples[n / 2 - 1] + samples[n / 2]) / 2.0 }
}

/// Median milliseconds per event over `runs` runs, plus how many runs each median is from.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub runs: usize,
    pub medians: BTreeMap<String, f64>,
}

impl Report {
    pub fn to_json(&self) -> Value {
        json!({"runs": self.runs, "median_ms": self.medians})
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let medians = v["median_ms"].as_object()?.iter().map(|(k, v)| Some((k.clone(), v.as_f64()?))).collect::<Option<_>>()?;
        Some(Self { runs: v["runs"].as_u64()? as usize, medians })
    }
}

pub fn bench(runner: &Runner, runs: usize, events: &[&str], scratch: &Path) -> io::Result<Report> {
    let root = fixture(scratch)?;
    let mut medians = BTreeMap::new();
    for event in events {
        let mut samples = Vec::with_capacity(runs);
        for i in 0..runs {
            if *event == "post-commit" {
                fs::write(root.join("src/app/util.py"), format!("def helper():\n    return {i}\n"))?;
                run(&root, &["git", "commit", "-qam", &format!("bench {i}")])?;
            }
            samples.push(time_once(runner, &root, event)?);
        }
        medians.insert((*event).to_owned(), median(&mut samples));
    }
    Ok(Report { runs, medians })
}

/// Events whose current median is slower than the baseline's, as `event: current ms > baseline ms`.
pub fn slower(baseline: &Report, current: &Report) -> Vec<String> {
    current
        .medians
        .iter()
        .filter_map(|(event, now)| baseline.medians.get(event).filter(|base| now > base).map(|base| format!("{event}: {now:.1} ms > {base:.1} ms")))
        .collect()
}

pub fn table(baseline: Option<&Report>, current: &Report) -> String {
    let mut out = String::from("| event | baseline median ms | current median ms |\n|---|---|---|\n");
    for (event, now) in &current.medians {
        let base = baseline.and_then(|b| b.medians.get(event)).map_or("-".to_owned(), |b| format!("{b:.1}"));
        out.push_str(&format!("| {event} | {base} | {now:.1} |\n"));
    }
    out
}

// --- capture-fixtures: the Python runtime's output, kept for the compat tests ---

const FAKE_UV: &str = r##"#!/bin/sh
echo "uv $*" >> "$(dirname "$0")/calls.log"
if [ "$1 $2 $3" = "tool install graphifyy" ]; then cp "$(dirname "$0")/graphify.hidden" "$(dirname "$0")/graphify"; fi"##;
const FAKE_GRAPHIFY: &str = r##"#!/bin/sh
BIN=$(dirname "$0")
echo "graphify $*" >> "$BIN/calls.log"
case "$1 $2" in
  "install --platform") mkdir -p "$CLAUDE_CONFIG_DIR/skills/graphify" && echo skill > "$CLAUDE_CONFIG_DIR/skills/graphify/SKILL.md" ;;
  "hook status") if grep -q graphify-hook-start .git/hooks/post-commit 2>/dev/null; then echo "post-commit: installed"; else echo "post-commit: not installed"; fi ;;
  "hook install") mkdir -p .git/hooks; printf '#!/bin/sh\n# graphify-hook-start\necho graphify\n# graphify-hook-end\n' >> .git/hooks/post-commit; chmod +x .git/hooks/post-commit; echo installed ;;
  "update .") mkdir -p graphify-out; sed "s/__COMMIT__/$(git rev-parse HEAD)/" "$BIN/graph.template.json" > graphify-out/graph.json; : > graphify-out/GRAPH_REPORT.md; : > graphify-out/graph.html; echo updated ;;
  "god-nodes --top") echo '[{"id": "src_app_core_run", "label": "run()", "degree": 3}, {"id": "src_web_api_get", "label": "get()", "degree": 2}]' ;;
  *) echo "fake graphify: $*" >&2; exit 1 ;;
esac"##;

const BODIES: &[(&str, &[(&str, &str)])] = &[
    ("intent.md", &[("Problem", "p"), ("Proposed outcome", "o"), ("Affected users and systems", "u"), ("Constraints", "c"), ("Open questions", "none")]),
    ("spec.md", &[("Requirements", "1. r"), ("Design", "d"), ("Concerns", "none"), ("Open questions", "none"), ("Proof", "tests/test_feat.py")]),
    (
        "plan.md",
        &[
            ("Files that change", "- src/feat.py (new)\n- tests/test_feat.py (new)"),
            ("Order of work", "1. failing test, then implement (R1)"),
            ("Risks", "none"),
            ("Proof", "tests/test_feat.py passes"),
        ],
    ),
];

/// conftest.fill: each named section's body replaced.
pub fn fill(text: &str, sections: &[(&str, &str)]) -> String {
    let mut out = text.to_owned();
    for (heading, body) in sections {
        let re = Regex::new(&format!(r"(?ms)(^## {}\s*\n)(.*?)(^## |\z)", regex::escape(heading))).expect("valid");
        out = re.replace(&out, |c: &regex::Captures| format!("{}{}\n\n{}", &c[1], body.trim_end(), &c[3])).into_owned();
    }
    out
}

const REVIEW_OK: &str = "# Review\n\n## Bugs\n- none\n\n## Security\n- none\n\n## Compliance\n- R1: met, tests/test_feat.py\n";

/// A runtime to walk: the command prefix that runs `sdlc <stage> <action>`, and whether the knowledge layer is on.
pub struct Runtime {
    pub prefix: Vec<String>,
    pub knowledge: bool,
}

impl Runtime {
    /// The Python launcher, through uv (what the plugin ran before 1.0).
    pub fn python(knowledge: bool) -> io::Result<Self> {
        let uv = String::from_utf8_lossy(&Command::new("sh").args(["-c", "command -v uv"]).output()?.stdout).trim().to_owned();
        let script = repo_root().join("plugin/scripts/sdlc.py").to_string_lossy().into_owned();
        Ok(Self { prefix: vec![uv, "run".into(), "--no-project".into(), "--python".into(), ">=3.11".into(), script], knowledge })
    }

    /// The Rust binary.
    pub fn rust(bin: &Path, knowledge: bool) -> Self {
        Self { prefix: vec![bin.to_string_lossy().into_owned()], knowledge }
    }
}

struct Py<'a> {
    runtime: &'a Runtime,
    root: PathBuf,
    plugin: PathBuf,
    path: String,
    home: PathBuf,
    log: Vec<Value>,
}

impl Py<'_> {
    fn sdlc(&mut self, argv: &[&str]) -> io::Result<Value> {
        let mut cmd = Command::new(&self.runtime.prefix[0]);
        cmd.args(&self.runtime.prefix[1..]).args(argv).current_dir(&self.root);
        cmd.env("PATH", &self.path)
            .env("HOME", &self.home)
            .env("CLAUDE_CONFIG_DIR", self.home.join(".claude"))
            .env("GRAPHIFY_SKIP_HOOK", "1")
            .env("SDLC_SKIP_HOOK", "1");
        cmd.env("CLAUDE_PLUGIN_ROOT", &self.plugin);
        for key in ["SDLC_DOCS", "SDLC_WORKFLOWS", "SDLC_CHECKPOINT", "SDLC_PACKS", "SDLC_SIMPLIFY"] {
            cmd.env(key, "off");
        }
        if self.runtime.knowledge {
            cmd.env_remove("SDLC_KNOWLEDGE");
        } else {
            cmd.env("SDLC_KNOWLEDGE", "off");
        }
        cmd.env_remove("CLAUDE_ENV_FILE").env_remove("GIT_DIR").env_remove("GIT_INDEX_FILE");
        let out = cmd.output()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let verdict: Value =
            serde_json::from_str(text.trim()).map_err(|e| io::Error::other(format!("sdlc {argv:?}: {e}: {text}{}", String::from_utf8_lossy(&out.stderr))))?;
        let shown = serde_json::to_string(&verdict).unwrap_or_default().replace(&*self.root.to_string_lossy(), "<ROOT>");
        self.log.push(json!({"argv": argv, "verdict": serde_json::from_str::<Value>(&shown).unwrap_or(Value::Null)}));
        Ok(verdict)
    }

    fn fill(&self, name: &str) -> io::Result<()> {
        let path = self.root.join("sdlc/feat").join(name);
        let sections = BODIES.iter().find(|(n, _)| *n == name).map(|(_, s)| *s).unwrap_or_default();
        fs::write(&path, fill(&fs::read_to_string(&path)?, sections))
    }
}

fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir_all(&dest)?;
            copy_tree(&entry.path(), &dest)?;
        } else {
            put(&dest, &fs::read_to_string(entry.path())?)?;
        }
    }
    Ok(())
}

/// Walk a feature through every stage with `runtime` in a fresh repo under `scratch`; the repo root and every verdict.
pub fn walk(runtime: &Runtime, scratch: &Path) -> io::Result<(PathBuf, Vec<Value>)> {
    let root = scratch.join("walk");
    let bin = scratch.join("bin");
    let home = scratch.join("home");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(&home)?;
    let root = root.canonicalize()?;
    for (name, body) in [("uv", FAKE_UV), ("graphify.hidden", FAKE_GRAPHIFY)] {
        put(&bin.join(name), body)?;
        run(&bin, &["chmod", "755", name])?;
    }
    fs::copy(repo_root().join("crates/sdlc/tests/fixtures/graphify-graph.json"), bin.join("graph.template.json"))?;
    let git_dir = String::from_utf8_lossy(&Command::new("sh").args(["-c", "dirname \"$(command -v git)\""]).output()?.stdout).trim().to_owned();
    let mut py =
        Py { runtime, root: root.clone(), plugin: repo_root().join("plugin"), path: format!("{}:{git_dir}:/usr/bin:/bin", bin.display()), home, log: vec![] };
    run(&root, &["git", "init", "-q", "-b", "main"])?;
    run(&root, &["git", "config", "user.email", "t@t"])?;
    run(&root, &["git", "config", "user.name", "t"])?;
    for (rel, text) in FIXTURE_SOURCES {
        put(&root.join(rel), text)?;
    }
    put(&root.join(".git/info/exclude"), "bin/\nhome/\n")?;
    run(&root, &["git", "add", "-A"])?;
    run(&root, &["git", "commit", "-qm", "init"])?;
    py.sdlc(&["plan", "new", "Feat"])?;
    let toml = root.join(".sdlc.toml");
    let conf = fs::read_to_string(&toml)?.replace("test = \"pytest -q\"", "test = \"test ! -f red.flag\"");
    fs::write(&toml, conf)?;
    py.fill("intent.md")?;
    py.sdlc(&["plan", "check"])?;
    py.sdlc(&["plan", "accept"])?;
    py.sdlc(&["design", "new"])?;
    py.fill("spec.md")?;
    py.sdlc(&["design", "accept"])?;
    py.sdlc(&["build", "new"])?;
    py.fill("plan.md")?;
    py.sdlc(&["build", "check"])?;
    py.sdlc(&["build", "accept"])?;
    fs::write(root.join("red.flag"), "")?;
    py.sdlc(&["build", "red", "1: feat"])?;
    fs::remove_file(root.join("red.flag"))?;
    put(&root.join("src/feat.py"), "def feat():\n    return 1\n")?;
    put(&root.join("tests/test_feat.py"), "def test_feat():\n    pass\n")?;
    py.sdlc(&["build", "green", "1: feat"])?;
    py.sdlc(&["test", "run"])?;
    put(&root.join("sdlc/feat/review.md"), REVIEW_OK)?;
    py.sdlc(&["test", "review"])?;
    py.sdlc(&["deploy", "pr"])?;
    for v in ["10", "11", "9", "10", "11", "9", "10", "10", "11", "9"] {
        py.sdlc(&["maintain", "ingest", "latency", "--value", v])?;
    }
    py.sdlc(&["maintain", "watch", "latency"])?;
    py.sdlc(&["maintain", "lesson", "retry the flaky fetch once"])?;
    if runtime.knowledge {
        run(&root, &["git", "add", "-A"])?;
        run(&root, &["git", "commit", "-qm", "walk"])?;
        run(&root, &["sh", "-c", &format!("PATH='{}' graphify update .", py.path)])?;
        py.sdlc(&["knowledge", "refresh"])?;
        py.sdlc(&["knowledge", "status"])?;
    }
    py.sdlc(&["status"])?;
    Ok((root, py.log))
}

/// Walk a feature through every stage with the Python runtime (knowledge on, with the fake Graphify the Python tests use)
/// and write what it produced under `out`: the sdlc/ tree, .sdlc.toml and every verdict (paths as <ROOT>).
pub fn capture(scratch: &Path, out: &Path) -> io::Result<()> {
    let (root, log) = walk(&Runtime::python(true)?, scratch)?;
    let toml = root.join(".sdlc.toml");
    if out.exists() {
        fs::remove_dir_all(out)?;
    }
    copy_tree(&root.join("sdlc"), &out.join("sdlc"))?;
    put(&out.join(".sdlc.toml"), &fs::read_to_string(&toml)?)?;
    let lines: Vec<String> = log.iter().map(Value::to_string).collect();
    put(&out.join("verdicts.jsonl"), &(lines.join("\n") + "\n"))?;
    Ok(())
}

/// Comparing the two runtimes' verdicts on the same walk.
pub mod parity {
    use regex::Regex;
    use serde_json::Value;
    use std::path::Path;
    use std::sync::LazyLock;

    static SHA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{12}(?:[0-9a-f]{28})?$").expect("valid"));
    static TS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z").expect("valid"));
    static DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d{4}-\d{2}-\d{2}").expect("valid"));

    /// The verdict with what differs between any two runs removed: the repo root (either form of a temp path), commits, dates.
    pub fn normalize(v: &Value, root: &Path) -> Value {
        let root = root.to_string_lossy().into_owned();
        let bare = root.strip_prefix("/private").unwrap_or(&root).to_owned();
        match v {
            Value::String(s) => {
                if SHA.is_match(s) {
                    return Value::String("<SHA>".into());
                }
                let s = s.replace(&format!("/private{bare}"), "<ROOT>").replace(&bare, "<ROOT>");
                let s = TS.replace_all(&s, "<TS>");
                Value::String(DATE.replace_all(&s, "<DATE>").into_owned())
            }
            Value::Array(items) => Value::Array(items.iter().map(|x| normalize(x, Path::new(&root))).collect()),
            Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), normalize(x, Path::new(&root)))).collect()),
            other => other.clone(),
        }
    }

    fn label(step: &Value) -> String {
        step["argv"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")).unwrap_or_default()
    }

    /// One line per step whose verdicts differ (or that only one side ran), naming the keys that differ.
    pub fn diff(left: &[Value], right: &[Value]) -> Vec<String> {
        let mut out = vec![];
        for (i, l) in left.iter().enumerate() {
            let Some(r) = right.get(i) else {
                out.push(format!("{}: missing on the right", label(l)));
                continue;
            };
            let (lv, rv) = (&l["verdict"], &r["verdict"]);
            if lv == rv {
                continue;
            }
            let keys: std::collections::BTreeSet<&String> =
                lv.as_object().into_iter().flat_map(|m| m.keys()).chain(rv.as_object().into_iter().flat_map(|m| m.keys())).collect();
            let differing: Vec<String> = keys
                .into_iter()
                .filter(|k| lv.get(*k) != rv.get(*k))
                .map(|k| format!("{k}: {} vs {}", lv.get(k).unwrap_or(&Value::Null), rv.get(k).unwrap_or(&Value::Null)))
                .collect();
            out.push(format!("{}: {}", label(l), differing.join("; ")));
        }
        for r in right.iter().skip(left.len()) {
            out.push(format!("{}: missing on the left", label(r)));
        }
        out
    }
}

/// Bump the plugin version in every file that carries it (plugin.json is the source of truth).
///
/// `xtask bump --part patch|minor|major [--labels a,b] [--base <version> | --base-ref <git ref>] [--root <dir>]`: with a base (the version on
/// the target branch), bump only when head equals base, say so when head is already ahead, exit 1 when head is behind.
pub mod bump {
    use regex::Regex;
    use std::path::{Path, PathBuf};

    pub const PARTS: &[&str] = &["major", "minor", "patch"];

    fn parse(version: &str) -> Result<(u64, u64, u64), String> {
        let nums: Vec<&str> = version.split('.').collect();
        let bad = || format!("not a MAJOR.MINOR.PATCH version: '{version}'");
        if nums.len() != 3 || !nums.iter().all(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())) {
            return Err(bad());
        }
        let n = |i: usize| nums[i].parse::<u64>().map_err(|_| bad());
        Ok((n(0)?, n(1)?, n(2)?))
    }

    pub fn bump(version: &str, part: &str) -> Result<String, String> {
        let (major, minor, patch) = parse(version)?;
        Ok(match part {
            "major" => format!("{}.0.0", major + 1),
            "minor" => format!("{major}.{}.0", minor + 1),
            _ => format!("{major}.{minor}.{}", patch + 1),
        })
    }

    fn version_in(json: &str) -> Option<String> {
        Regex::new(r#""version"\s*:\s*"([^"]+)""#).ok()?.captures(json).map(|c| c[1].to_owned())
    }

    pub fn current(root: &Path) -> Result<String, String> {
        let path = root.join("plugin/.claude-plugin/plugin.json");
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        version_in(&text).ok_or_else(|| format!("{} has no version", path.display()))
    }

    fn rewrite(path: &Path, pattern: &str, version: &str, all: bool) -> Result<(), String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let re = Regex::new(pattern).map_err(|e| e.to_string())?;
        let limit = if all { 0 } else { 1 };
        let out = re.replacen(&text, limit, |c: &regex::Captures| format!("{}{version}{}", &c[1], &c[3]));
        std::fs::write(path, out.as_ref()).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Set `version` in plugin.json, marketplace.json, the workspace Cargo.toml and the workspace packages in Cargo.lock,
    /// keeping each file's formatting; Cargo.lock is edited in place so the bump needs no resolve.
    pub fn write(root: &Path, version: &str) -> Result<Vec<PathBuf>, String> {
        let json = r#"("version"\s*:\s*")([^"]+)(")"#;
        let files = [
            (root.join("plugin/.claude-plugin/plugin.json"), json, false),
            (root.join(".claude-plugin/marketplace.json"), json, true),
            (root.join("Cargo.toml"), r#"(\[workspace\.package\]\nversion\s*=\s*")([^"]+)(")"#, false),
            (root.join("Cargo.lock"), r#"(name = "(?:sdlc|xtask)"\nversion = ")([^"]+)(")"#, true),
        ];
        for (path, pattern, all) in &files {
            rewrite(path, pattern, version, *all)?;
        }
        Ok(files.into_iter().map(|(p, _, _)| p).collect())
    }

    pub fn part_from_labels(labels: &[&str]) -> &'static str {
        PARTS.iter().copied().find(|part| labels.contains(&format!("release:{part}").as_str())).unwrap_or("patch")
    }

    fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
        args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
    }

    fn base_from_ref(root: &Path, reference: &str) -> Result<String, String> {
        let out = std::process::Command::new("git")
            .args(["show", &format!("{reference}:plugin/.claude-plugin/plugin.json")])
            .current_dir(root)
            .output()
            .map_err(|e| e.to_string())?;
        version_in(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| format!("no plugin.json version at {reference}"))
    }

    /// The exit code and what was printed.
    pub fn main(args: &[String]) -> (i32, String) {
        let root = flag(args, "--root").map_or_else(super::repo_root, PathBuf::from);
        let labels: Vec<&str> = flag(args, "--labels").map(|l| l.split(',').collect()).unwrap_or_default();
        let part = flag(args, "--part").unwrap_or_else(|| part_from_labels(&labels));
        let run = || -> Result<(i32, String), String> {
            let head = current(&root)?;
            let base = match (flag(args, "--base"), flag(args, "--base-ref")) {
                (Some(v), _) => Some(v.to_owned()),
                (None, Some(r)) => Some(base_from_ref(&root, r)?),
                _ => None,
            };
            if let Some(base) = base {
                if parse(&head)? > parse(&base)? {
                    return Ok((0, format!("version already ahead of base: {head} > {base}; nothing to do\n")));
                }
                if parse(&head)? < parse(&base)? {
                    return Ok((1, format!("version behind base: {head} < {base}; rebase or merge the target branch first\n")));
                }
            }
            let new = bump(&head, part)?;
            let lines: Vec<String> =
                write(&root, &new)?.iter().map(|p| format!("{}: {head} -> {new}\n", p.strip_prefix(&root).unwrap_or(p).display())).collect();
            Ok((0, lines.concat()))
        };
        run().unwrap_or_else(|e| (1, format!("{e}\n")))
    }
}

/// Write the launcher lines for the plugin's version: every hooks.json command and the `Run every sdlc call` sentence of each
/// stage command. Run after every version bump, so the line, plugin.json and the release assets agree.
pub mod launcher {
    use regex::Regex;
    use serde_json::{Value, json};
    use std::path::{Path, PathBuf};

    const HOOKS: &[(&str, Option<&str>, &str, u64)] = &[
        ("SessionStart", None, "session-start", 60),
        ("PreToolUse", Some("Edit|Write|MultiEdit"), "pre-edit", 10),
        ("PreToolUse", Some("Bash"), "pre-bash", 10),
        ("PostToolUse", Some("Edit|Write|MultiEdit"), "post-edit", 10),
        ("PostToolUse", Some("Bash"), "post-bash", 10),
    ];
    const BINARY: &str = r#""${CLAUDE_PLUGIN_ROOT}/bin/sdlc""#;

    pub fn hooks_json(version: &str) -> Value {
        let mut out = serde_json::Map::new();
        for (kind, matcher, event, timeout) in HOOKS {
            let hook = json!([{"type": "command", "command": sdlc::launcher::hook(version, event), "timeout": timeout}]);
            let entry = match matcher {
                Some(m) => json!({"matcher": m, "hooks": hook}),
                None => json!({"hooks": hook}),
            };
            out.entry((*kind).to_owned()).or_insert_with(|| json!([])).as_array_mut().expect("an array").push(entry);
        }
        json!({"hooks": out})
    }

    /// The sentence each stage command opens with.
    pub fn run_sentence(version: &str) -> String {
        format!(
            "Run every `sdlc` call as `{BINARY} ...` from the project root (the SessionStart hook installs that binary; when it is missing, run `{} --version` once: it downloads this host's release binary, checks it against `bin/SHA256SUMS` and prints one refusal verdict when it cannot).",
            sdlc::launcher::command(version)
        )
    }

    pub fn write(root: &Path) -> Result<Vec<PathBuf>, String> {
        let version = super::bump::current(root)?;
        let hooks = root.join("plugin/hooks/hooks.json");
        std::fs::write(&hooks, format!("{:#}\n", hooks_json(&version))).map_err(|e| e.to_string())?;
        let mut written = vec![hooks];
        let sentence = Regex::new(r"Run every `sdlc` call as `[^\n]*? from the project root(?: \(the SessionStart hook installs that binary;[^\n]*?\))?\.")
            .expect("valid");
        let allowed = Regex::new(r"Bash\(uv run \*\)").expect("valid");
        let commands = root.join("plugin/commands");
        let mut files: Vec<PathBuf> =
            std::fs::read_dir(&commands).map_err(|e| e.to_string())?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "md")).collect();
        files.sort();
        let new = run_sentence(&version);
        for path in files {
            let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
            let out = sentence.replace(&text, regex::NoExpand(&new));
            let out = allowed.replace_all(&out, regex::NoExpand(&format!("Bash({BINARY} *)")));
            std::fs::write(&path, out.as_ref()).map_err(|e| e.to_string())?;
            written.push(path);
        }
        Ok(written)
    }
}
