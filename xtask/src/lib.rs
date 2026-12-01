//! Dev and CI tasks: `bench-hooks` times each hook event of a binary on a fixture repo, bare and through the hooks.json line, `parity` walks two binaries through
//! every stage and diffs their verdicts, `bump` and `gen-launcher` keep the version and the launcher line in step.

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

/// The timed events, from `sdlc::hooks::EVENTS`: the four tool-use hooks and post-commit (a no-op since 1.3, kept for
/// installs whose git hook still calls it); session start is not timed.
pub static EVENTS: std::sync::LazyLock<Vec<&'static str>> =
    std::sync::LazyLock::new(|| sdlc::hooks::EVENTS.iter().copied().filter(|e| *e != "session-start").collect());

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("xtask sits in the workspace root").to_path_buf()
}

/// The release `sdlc` binary cargo builds for `root`: under `CARGO_TARGET_DIR` when it is set (relative to `root`),
/// else `root/target`.
pub fn release_bin(root: &Path) -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), |dir| root.join(dir));
    target.join("release/sdlc")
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

/// The tool-use events hooks.json starts through the launcher line (post-commit is a git hook, not a hooks.json entry).
pub static LINE_EVENTS: std::sync::LazyLock<Vec<&'static str>> = std::sync::LazyLock::new(|| EVENTS.iter().copied().filter(|e| *e != "post-commit").collect());

/// The median the hooks.json pre-edit line should stay under, in milliseconds, net of [`SH_FLOOR`].
pub const LINE_TARGET_MS: f64 = 4.0;

/// The report key for `sh -c 'exec true'`: what any hooks.json line costs before it runs anything (about 4 ms where
/// `sh` is bash, as on macOS).
pub const SH_FLOOR: &str = "sh-floor";

/// How each event is started.
#[derive(Debug, Clone)]
pub enum Runner {
    /// The Rust binary: `<bin> hook <event>`.
    Bin(PathBuf),
    /// A shell line with `{event}` substituted (tests).
    Shell(String),
    /// The hooks.json command line (`sdlc::launcher::hook`) with CLAUDE_PLUGIN_ROOT at `plugin`, whose bin/sdlc is the
    /// binary under test; reported as `line:<event>`. With `verify`, the old tool-use line that installs or verifies the
    /// binary first (`sdlc::launcher::verifying_hook`), reported as `verify-line:<event>`.
    Line { plugin: PathBuf, verify: bool },
}

impl Runner {
    /// A line runner for `bin`: a plugin dir under `scratch` whose bin/sdlc links to it.
    pub fn line(bin: &Path, scratch: &Path) -> io::Result<Self> {
        Self::plugin(bin, scratch, false)
    }

    /// A runner for the old install-or-verify tool-use line, against the same kind of plugin dir as [`Runner::line`].
    pub fn verifying_line(bin: &Path, scratch: &Path) -> io::Result<Self> {
        Self::plugin(bin, scratch, true)
    }

    fn plugin(bin: &Path, scratch: &Path, verify: bool) -> io::Result<Self> {
        let plugin = scratch.join("line-plugin");
        fs::create_dir_all(plugin.join("bin"))?;
        let link = plugin.join("bin/sdlc");
        let _ = fs::remove_file(&link);
        std::os::unix::fs::symlink(fs::canonicalize(bin)?, &link)?;
        Ok(Runner::Line { plugin, verify })
    }

    fn command(&self, event: &str) -> String {
        match self {
            Runner::Shell(line) => line.replace("{event}", event),
            Runner::Bin(bin) => format!("'{}' hook {event}", bin.display()),
            Runner::Line { verify: false, .. } => sdlc::launcher::hook(env!("CARGO_PKG_VERSION"), event),
            Runner::Line { verify: true, .. } => sdlc::launcher::verifying_hook(env!("CARGO_PKG_VERSION"), event),
        }
    }

    fn plugin_root(&self) -> PathBuf {
        match self {
            Runner::Line { plugin, .. } => plugin.clone(),
            _ => repo_root().join("plugin"),
        }
    }

    fn key(&self, event: &str) -> String {
        match self {
            Runner::Line { verify: false, .. } => format!("line:{event}"),
            Runner::Line { verify: true, .. } => format!("verify-line:{event}"),
            _ => event.to_owned(),
        }
    }
}

/// Wall time of one run in milliseconds; the event must exit 0.
fn time_once(runner: &Runner, root: &Path, event: &str) -> io::Result<f64> {
    let line = runner.command(event);
    let input = payload(root, event).to_string();
    let start = Instant::now();
    let mut child = Command::new("sh")
        .args(["-c", &line])
        .current_dir(root)
        .env("CLAUDE_PLUGIN_ROOT", runner.plugin_root())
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

    /// Add `other`'s medians (e.g. the `line:` ones) to this report.
    pub fn merge(&mut self, other: &Report) {
        self.medians.extend(other.medians.iter().map(|(k, v)| (k.clone(), *v)));
    }
}

/// `line:pre-edit` when its median, less the shell's own start-up ([`SH_FLOOR`], when measured), is at or over
/// [`LINE_TARGET_MS`].
pub fn over_target(report: &Report) -> Option<String> {
    let floor = report.medians.get(SH_FLOOR).copied().unwrap_or(0.0);
    let ms = *report.medians.get("line:pre-edit")?;
    (ms - floor >= LINE_TARGET_MS).then(|| format!("line:pre-edit: {ms:.1} ms ({:.1} ms over the sh floor), target < {LINE_TARGET_MS:.1} ms", ms - floor))
}

/// What the spawn-free pre-edit line saves against the old install-or-verify line, when both were timed.
pub fn saving(report: &Report) -> Option<String> {
    let new = *report.medians.get("line:pre-edit")?;
    let old = *report.medians.get("verify-line:pre-edit")?;
    Some(format!("line:pre-edit {new:.1} ms against verify-line:pre-edit {old:.1} ms: {:.1} ms saved per tool call", old - new))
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
        medians.insert(runner.key(event), median(&mut samples));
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

/// Why the bench fails, each line labeled with its kind: events slower than `baseline` (when given), then a
/// [`over_target`] miss.
pub fn failures(baseline: Option<&Report>, current: &Report) -> Vec<String> {
    let mut out: Vec<String> = baseline.map(|b| slower(b, current)).unwrap_or_default().into_iter().map(|l| format!("slower than the baseline: {l}")).collect();
    out.extend(over_target(current).map(|l| format!("over the target: {l}")));
    out
}

pub fn table(baseline: Option<&Report>, current: &Report) -> String {
    let mut out = String::from("| event | baseline median ms | current median ms |\n|---|---|---|\n");
    for (event, now) in &current.medians {
        let base = baseline.and_then(|b| b.medians.get(event)).map_or("-".to_owned(), |b| format!("{b:.1}"));
        out.push_str(&format!("| {event} | {base} | {now:.1} |\n"));
    }
    out
}

// --- the stage walk the parity check runs against two binaries ---

const BODIES: &[(&str, &[(&str, &str)])] = &[
    ("intent.md", &[("Problem", "p"), ("Proposed outcome", "o"), ("Affected users and systems", "u"), ("Constraints", "c"), ("Open questions", "none")]),
    ("spec.md", &[("Requirements", "1. r"), ("Design", "d"), ("Concerns", "none"), ("Open questions", "none"), ("Proof", "tests/test_feat.rs")]),
    (
        "plan.md",
        &[
            ("Files that change", "- src/feat.rs (new)\n- tests/test_feat.rs (new)"),
            ("Order of work", "1. failing test, then implement (R1)"),
            ("Risks", "none"),
            ("Proof", "tests/test_feat.rs passes"),
        ],
    ),
];

/// Each named section's body replaced.
pub fn fill(text: &str, sections: &[(&str, &str)]) -> String {
    sections.iter().fold(text.to_owned(), |t, (heading, body)| sdlc::artifacts::set_section(&t, heading, body))
}

const REVIEW_OK: &str = "# Review\n\n## Bugs\n- none\n\n## Security\n- none\n\n## Compliance\n- R1: met, tests/test_feat.rs\n";

/// A runtime to walk: the binary that runs `sdlc <stage> <action>`.
pub struct Runtime {
    pub bin: PathBuf,
}

struct Walker<'a> {
    runtime: &'a Runtime,
    root: PathBuf,
    home: PathBuf,
    log: Vec<Value>,
}

impl Walker<'_> {
    fn sdlc(&mut self, argv: &[&str]) -> io::Result<Value> {
        let mut cmd = Command::new(&self.runtime.bin);
        cmd.args(argv).current_dir(&self.root).env("HOME", &self.home).env("CLAUDE_CONFIG_DIR", self.home.join(".claude"));
        cmd.env("CLAUDE_PLUGIN_ROOT", repo_root().join("plugin"));
        for key in sdlc::project::OFF_SWITCHES {
            cmd.env(key, "off");
        }
        cmd.env_remove("CLAUDE_ENV_FILE").env_remove("GIT_DIR").env_remove("GIT_INDEX_FILE");
        let out = cmd.output()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let verdict: Value =
            serde_json::from_str(text.trim()).map_err(|e| io::Error::other(format!("sdlc {argv:?}: {e}: {text}{}", String::from_utf8_lossy(&out.stderr))))?;
        self.log.push(json!({"argv": argv, "verdict": verdict}));
        Ok(verdict)
    }

    fn fill(&self, name: &str) -> io::Result<()> {
        let path = self.root.join("sdlc/feat").join(name);
        let sections = BODIES.iter().find(|(n, _)| *n == name).map(|(_, s)| *s).unwrap_or_default();
        fs::write(&path, fill(&fs::read_to_string(&path)?, sections))
    }
}

/// Walk a feature through every stage with `runtime` in a fresh repo under `scratch` (the knowledge layer off); the repo
/// root and every verdict.
pub fn walk(runtime: &Runtime, scratch: &Path) -> io::Result<(PathBuf, Vec<Value>)> {
    let root = scratch.join("walk");
    let home = scratch.join("home");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(&home)?;
    let root = root.canonicalize()?;
    let mut w = Walker { runtime, root: root.clone(), home, log: vec![] };
    run(&root, &["git", "init", "-q", "-b", "main"])?;
    run(&root, &["git", "config", "user.email", "t@t"])?;
    run(&root, &["git", "config", "user.name", "t"])?;
    for (rel, text) in FIXTURE_SOURCES {
        put(&root.join(rel), text)?;
    }
    run(&root, &["git", "add", "-A"])?;
    run(&root, &["git", "commit", "-qm", "init"])?;
    w.sdlc(&["plan", "new", "Feat"])?;
    let toml = root.join(".sdlc.toml");
    let default = fs::read_to_string(&toml)?;
    let conf = default.replace("test = \"pytest -q\"", "test = \"test ! -f red.flag\"");
    if conf == default {
        return Err(io::Error::other("the default .sdlc.toml no longer sets test = \"pytest -q\"; update the walk"));
    }
    fs::write(&toml, conf)?;
    w.fill("intent.md")?;
    w.sdlc(&["plan", "check"])?;
    w.sdlc(&["plan", "accept"])?;
    w.sdlc(&["design", "new"])?;
    w.fill("spec.md")?;
    w.sdlc(&["design", "accept"])?;
    w.sdlc(&["build", "new"])?;
    w.fill("plan.md")?;
    w.sdlc(&["build", "check"])?;
    w.sdlc(&["build", "accept"])?;
    fs::write(root.join("red.flag"), "")?;
    w.sdlc(&["build", "red", "1: feat"])?;
    fs::remove_file(root.join("red.flag"))?;
    put(&root.join("src/feat.rs"), "pub fn feat() -> u8 {\n    1\n}\n")?;
    put(&root.join("tests/test_feat.rs"), "#[test]\nfn feat() {}\n")?;
    w.sdlc(&["build", "green", "1: feat"])?;
    w.sdlc(&["test", "run"])?;
    put(&root.join("sdlc/feat/review.md"), REVIEW_OK)?;
    w.sdlc(&["test", "review"])?;
    w.sdlc(&["deploy", "pr"])?;
    for v in ["10", "11", "9", "10", "11", "9", "10", "10", "11", "9"] {
        w.sdlc(&["maintain", "ingest", "latency", "--value", v])?;
    }
    w.sdlc(&["maintain", "watch", "latency"])?;
    w.sdlc(&["maintain", "lesson", "retry the flaky fetch once"])?;
    w.sdlc(&["status"])?;
    Ok((root, w.log))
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
/// the target branch), set head to the part bump of base unless head is already at or past it, so a release label added
/// after an earlier bump raises it and removing one never lowers it; exit 1 when head is behind.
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
            let new = bump(base.as_deref().unwrap_or(&head), part)?;
            if let Some(base) = &base {
                let at = parse(&head)?;
                if at < parse(base)? {
                    return Ok((1, format!("version behind base: {head} < {base}; rebase or merge the target branch first\n")));
                }
                if at >= parse(&new)? {
                    return Ok((0, format!("version already at or past the {part} bump of {base}: {head} >= {new}; nothing to do\n")));
                }
            }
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
        ("PreToolUse", Some("Edit|Write|MultiEdit|NotebookEdit"), "pre-edit", 10),
        ("PreToolUse", Some("Bash"), "pre-bash", 10),
        ("PostToolUse", Some("Edit|Write|MultiEdit|NotebookEdit"), "post-edit", 10),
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
            "Run every `sdlc` call as `{BINARY} ...` from the project root (if that binary is missing, run `{} --version` once: it installs the checksummed release binary or prints one refusal verdict).",
            sdlc::launcher::command(version)
        )
    }

    pub fn write(root: &Path) -> Result<Vec<PathBuf>, String> {
        let version = super::bump::current(root)?;
        let hooks = root.join("plugin/hooks/hooks.json");
        std::fs::write(&hooks, format!("{:#}\n", hooks_json(&version))).map_err(|e| e.to_string())?;
        let mut written = vec![hooks];
        let sentence = Regex::new(r"Run every `sdlc` call as `[^\n]*? from the project root(?: \((?:the SessionStart hook installs that binary;|if that binary is missing,)[^\n]*?\))?\.")
            .expect("valid");
        let commands = root.join("plugin/commands");
        let mut files: Vec<PathBuf> =
            std::fs::read_dir(&commands).map_err(|e| e.to_string())?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "md")).collect();
        files.sort();
        let new = run_sentence(&version);
        for path in files {
            let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
            let out = sentence.replace(&text, regex::NoExpand(&new));
            std::fs::write(&path, out.as_ref()).map_err(|e| e.to_string())?;
            written.push(path);
        }
        Ok(written)
    }
}

/// `xtask gortex-pin [<version>] [--check]`: plugin/bin/GORTEX_SHA256SUMS, the Gortex release the plugin installs, from that
/// release's checksums.txt. The checksums file's cosign signature is verified whenever `cosign` is on PATH (CI installs it).
/// `--check` refetches the pinned version and fails when the committed file differs.
pub mod gortex_pin {
    use std::path::Path;
    use std::process::Command;

    /// The tarballs sdlc installs from, sorted: Linux and macOS, amd64 and arm64.
    pub const ASSETS: &[&str] = &["gortex_darwin_amd64.tar.gz", "gortex_darwin_arm64.tar.gz", "gortex_linux_amd64.tar.gz", "gortex_linux_arm64.tar.gz"];
    pub const PATH: &str = "plugin/bin/GORTEX_SHA256SUMS";
    const RELEASES: &str = "https://github.com/zzet/gortex/releases/download";
    const IDENTITY: &str = r"https://github\.com/zzet/gortex/\.github/workflows/.+@refs/tags/v.+";
    const ISSUER: &str = "https://token.actions.githubusercontent.com";

    /// `# gortex <version>` then one `<sha256>  <asset>` line per asset, in ASSETS order.
    pub fn render(version: &str, checksums: &str) -> Result<String, String> {
        let mut out = format!("# gortex {version}\n");
        for asset in ASSETS {
            let line = checksums.lines().find(|l| l.ends_with(&format!("  {asset}"))).ok_or(format!("checksums.txt for v{version} has no {asset}"))?;
            out.push_str(line.trim());
            out.push('\n');
        }
        Ok(out)
    }

    /// The version a GORTEX_SHA256SUMS text pins.
    pub fn current(text: &str) -> Option<String> {
        text.lines().next()?.strip_prefix("# gortex ").map(|v| v.trim().to_owned())
    }

    fn fetch(url: &str, to: &Path) -> Result<(), String> {
        let ok = Command::new("curl").args(["-fsSL", "--retry", "2", "-o"]).arg(to).arg(url).status().map_err(|e| format!("curl: {e}"))?.success();
        if ok { Ok(()) } else { Err(format!("download of {url} failed")) }
    }

    /// checksums.txt for `version`, signature-checked when cosign is available.
    fn checksums(version: &str) -> Result<String, String> {
        let dir = std::env::temp_dir().join(format!("sdlc-gortex-pin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let base = format!("{RELEASES}/v{version}");
        let result = (|| {
            for name in ["checksums.txt", "checksums.txt.sig", "checksums.txt.pem"] {
                fetch(&format!("{base}/{name}"), &dir.join(name))?;
            }
            if Command::new("cosign").arg("version").output().is_ok_and(|o| o.status.success()) {
                let verified = Command::new("cosign")
                    .args(["verify-blob", "--certificate"])
                    .arg(dir.join("checksums.txt.pem"))
                    .arg("--signature")
                    .arg(dir.join("checksums.txt.sig"))
                    .args(["--certificate-identity-regexp", IDENTITY, "--certificate-oidc-issuer", ISSUER])
                    .arg(dir.join("checksums.txt"))
                    .output()
                    .map_err(|e| format!("cosign: {e}"))?;
                if !verified.status.success() {
                    return Err(format!("cosign could not verify checksums.txt of v{version}: {}", String::from_utf8_lossy(&verified.stderr).trim()));
                }
                eprintln!("cosign: checksums.txt of v{version} verified");
            } else if std::env::var_os("CI").is_some() {
                return Err("cosign is not on PATH; CI verifies the Gortex checksums signature (sigstore/cosign-installer)".into());
            } else {
                eprintln!("cosign not on PATH: checksums.txt of v{version} is not signature-checked");
            }
            std::fs::read_to_string(dir.join("checksums.txt")).map_err(|e| e.to_string())
        })();
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    pub fn main(root: &Path, args: &[String]) -> Result<bool, String> {
        let path = root.join(PATH);
        let committed = std::fs::read_to_string(&path).unwrap_or_default();
        let check = args.iter().any(|a| a == "--check");
        let version = args.iter().find(|a| !a.starts_with("--")).map(|v| v.trim_start_matches('v').to_owned()).or_else(|| current(&committed));
        let Some(version) = version else { return Err(format!("usage: xtask gortex-pin <version> [--check]; {PATH} names none yet")) };
        let text = render(&version, &checksums(&version)?)?;
        if check {
            if text != committed {
                eprintln!("{PATH} does not match the v{version} release; run: cargo run -q -p xtask -- gortex-pin {version}");
                return Ok(false);
            }
            println!("{PATH} matches the v{version} release");
            return Ok(true);
        }
        std::fs::write(&path, &text).map_err(|e| format!("{PATH}: {e}"))?;
        println!("{PATH} pins gortex {version}");
        Ok(true)
    }
}

/// `xtask gortex-smoke [--bin <sdlc>]`: install Gortex for real into a throwaway HOME and Claude config, the way a user does
/// from a terminal (`sdlc knowledge bootstrap --install`; a stage command inside a session never wires it), then check the
/// next stage verdict says it is ready and a facts call answers. Downloads the pinned release;
/// stops the throwaway daemon at the end. CI runs it on every platform the pin covers.
pub mod gortex_smoke {
    use serde_json::Value;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    fn run(bin: &Path, args: &[&str], dir: &Path, env: &[(String, String)]) -> Result<Value, String> {
        let out =
            Command::new(bin).args(args).current_dir(dir).env_clear().envs(env.iter().cloned()).output().map_err(|e| format!("{}: {e}", bin.display()))?;
        serde_json::from_slice(&out.stdout)
            .map_err(|e| format!("sdlc {}: not JSON ({e}): {}{}", args.join(" "), String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }

    fn git(dir: &Path, args: &[&str]) -> Result<(), String> {
        let ok = Command::new("git")
            .args(["-c", "user.email=smoke@example.com", "-c", "user.name=smoke"])
            .args(args)
            .current_dir(dir)
            .status()
            .map_err(|e| e.to_string())?
            .success();
        if ok { Ok(()) } else { Err(format!("git {} failed", args.join(" "))) }
    }

    fn step<'a>(verdict: &'a Value, name: &str) -> &'a Value {
        verdict["steps"].as_array().and_then(|s| s.iter().find(|s| s["name"] == name)).unwrap_or(&Value::Null)
    }

    pub fn main(root: &Path, args: &[String]) -> Result<bool, String> {
        let bin = args.iter().position(|a| a == "--bin").and_then(|i| args.get(i + 1)).map_or_else(|| super::release_bin(root), PathBuf::from);
        let base = std::env::temp_dir().join(format!("sdlc-gortex-smoke-{}", std::process::id()));
        let (home, claude, project) = (base.join("home"), base.join("claude"), base.join("project"));
        for dir in [&home, &claude, &project.join("app")] {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let git_dir = String::from_utf8_lossy(&Command::new("sh").args(["-c", "command -v git"]).output().map_err(|e| e.to_string())?.stdout).trim().to_owned();
        let git_dir = Path::new(&git_dir).parent().map(|p| p.display().to_string()).unwrap_or_default();
        let env: Vec<(String, String)> = [
            ("HOME", home.display().to_string()),
            ("CLAUDE_CONFIG_DIR", claude.display().to_string()),
            ("CLAUDE_PLUGIN_ROOT", root.join("plugin").display().to_string()),
            ("PATH", format!("{git_dir}:/usr/bin:/bin:/usr/sbin:/sbin")),
            ("XDG_CONFIG_HOME", home.join(".config").display().to_string()),
            ("XDG_DATA_HOME", home.join(".local/share").display().to_string()),
            ("XDG_CACHE_HOME", home.join(".cache").display().to_string()),
            ("SDLC_CHECKPOINT", "off".into()),
            ("SDLC_DOCS", "off".into()),
            ("SDLC_PACKS", "off".into()),
            ("SDLC_WORKFLOWS", "off".into()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        std::fs::write(project.join("app/core.py"), "def run():\n    return helper()\n\n\ndef helper():\n    return 1\n").map_err(|e| e.to_string())?;
        git(&project, &["init", "-q", "-b", "main"])?;
        git(&project, &["add", "-A"])?;
        git(&project, &["commit", "-qm", "smoke"])?;
        let result = (|| -> Result<bool, String> {
            let boot = run(&bin, &["knowledge", "bootstrap", "--install"], &project, &env)?;
            println!(
                "gortex: {} | setup: {} | track: {}",
                step(&boot, "gortex")["detail"],
                step(&boot, "gortex_setup")["detail"],
                step(&boot, "gortex_track")["detail"]
            );
            let entry = run(&bin, &["plan", "new", "Smoke"], &project, &env)?;
            println!("plan new gortex: {}", entry["gortex"]);
            let facts = run(&bin, &["knowledge", "facts", "plan"], &project, &env)?;
            println!("knowledge facts plan: facts {} failed {}", facts["facts"], facts["failed"]);
            let installed = ["gortex", "gortex_setup", "gortex_track"].iter().all(|n| step(&boot, n)["state"] == "installed");
            Ok(installed && entry["gortex"]["ready"] == true && facts["ok"] == true && facts["path"].is_string())
        })();
        let daemon = home.join(".local/bin/gortex");
        let _ = Command::new(&daemon).args(["daemon", "stop"]).env_clear().envs(env.iter().cloned()).status();
        let _ = std::fs::remove_dir_all(&base);
        result
    }
}
