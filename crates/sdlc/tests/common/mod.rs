//! Test harness: a fresh git repo per test, the CLI driven in-process, every layer off by default.
#![allow(dead_code)]

use sdlc::project::{Ctx, Env};
use sdlc::{artifacts, cli};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use tempfile::TempDir;

/// Layers the tests switch off unless a test turns one back on (conftest.py's defaults).
pub const OFF: &[&str] = sdlc::project::OFF_SWITCHES;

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
    /// Default-off `[table] key` switches a helper turned on: `run` keeps them true in .sdlc.toml (written from the
    /// defaults when missing) until a test sets the key itself with `toml_config`.
    pub switches: std::cell::RefCell<Vec<(String, String)>>,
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
        Self { tmp, root, ctx, switches: Default::default() }
    }

    /// Invoke the CLI in-process; the verdict as JSON.
    pub fn run(&self, argv: &[&str]) -> Value {
        self.apply_switches();
        Value::Object(cli::main(argv, &self.ctx).unwrap_or_else(|e| panic!("bad argv {argv:?}: {e}")))
    }

    /// Turn a default-off `[table] key` on for every later `run`.
    pub fn enable(&self, table: &str, key: &str) {
        let mut switches = self.switches.borrow_mut();
        if !switches.iter().any(|(t, k)| t == table && k == key) {
            switches.push((table.to_owned(), key.to_owned()));
        }
        drop(switches);
        self.apply_switches();
    }

    /// Write the switches into .sdlc.toml, from the default config when there is none yet; an unparseable file stays.
    pub fn apply_switches(&self) {
        let switches = self.switches.borrow();
        if switches.is_empty() {
            return;
        }
        let path = self.path(".sdlc.toml");
        let text = fs::read_to_string(&path).unwrap_or_else(|_| sdlc::project::DEFAULT_CONFIG.to_owned());
        let Ok(mut doc) = text.parse::<toml::Table>() else { return };
        let mut changed = !path.exists();
        for (table, key) in switches.iter() {
            let entry = doc.entry(table.clone()).or_insert_with(|| toml::Value::Table(toml::Table::new()));
            if let toml::Value::Table(t) = entry {
                if t.get(key) != Some(&toml::Value::Boolean(true)) {
                    t.insert(key.clone(), toml::Value::Boolean(true));
                    changed = true;
                }
            }
        }
        if changed {
            fs::write(&path, toml::to_string(&doc).unwrap()).unwrap();
        }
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
                // The test sets this key itself: the switch no longer overrides it.
                self.switches.borrow_mut().retain(|(t, key)| !(t == table && key == k));
            }
        }
        let switches: Vec<(String, String)> = self.switches.borrow().clone();
        for (table, key) in switches {
            if let Some(i) = lines.iter().position(|l| *l == format!("[{table}]")) {
                lines.insert(i + 1, format!("{key} = true"));
            } else {
                lines.extend([format!("[{table}]"), format!("{key} = true")]);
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

    /// The build done and committed, then a passing `test run`: what `test review` and the deploy gates need.
    pub fn tested(&self) {
        self.cycle("1");
        self.build_out();
        self.commit_all("build");
        let out = self.run(&["test", "run"]);
        assert_eq!(out["ok"], true, "{out}");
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

/// Tools the plugin looks for; only the fakes provide them.
pub const PROBED: &[&str] = &["node", "npm", "npx", "uv", "uvx", "graphify", "repomix", "bandit", "archify", "curl", "gortex"];

/// Symlinks to the system tools (git and the system dirs) minus PROBED, made once per test process.
pub fn system_bin() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let out = std::env::temp_dir().join(format!("sdlc-system-bin-{}", std::process::id()));
        fs::create_dir_all(&out).unwrap();
        let git = String::from_utf8_lossy(&Command::new("sh").args(["-c", "command -v git"]).output().unwrap().stdout).trim().to_owned();
        let git_dir = PathBuf::from(git).parent().unwrap().to_path_buf();
        for dir in [git_dir, PathBuf::from("/usr/bin"), PathBuf::from("/bin")] {
            for exe in fs::read_dir(&dir).into_iter().flatten().flatten() {
                let name = exe.file_name();
                let link = out.join(&name);
                if !PROBED.contains(&name.to_string_lossy().as_ref()) && fs::symlink_metadata(&link).is_err() {
                    let _ = std::os::unix::fs::symlink(exe.path(), &link);
                }
            }
        }
        out
    })
}

/// The sandbox: `bin/` holds the fake tools and their call log, `config_dir` is CLAUDE_CONFIG_DIR.
pub struct FakeTools {
    pub bin: PathBuf,
    pub config_dir: PathBuf,
}

impl FakeTools {
    pub fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.bin.join("calls.log")).map(|t| t.lines().map(str::to_owned).collect()).unwrap_or_default()
    }

    pub fn skill_dir(&self) -> PathBuf {
        self.config_dir.join("skills/archify")
    }

    pub fn install(&self, name: &str, body: &str) {
        let path = self.bin.join(name);
        fs::write(&path, body).unwrap();
        Command::new("chmod").args(["755", path.to_str().unwrap()]).status().unwrap();
    }

    pub fn uninstall(&self, name: &str) {
        if name == "archify" {
            let _ = fs::remove_dir_all(self.skill_dir());
        } else {
            let _ = fs::remove_file(self.bin.join(name));
        }
    }
}

pub const FAKE_NODE: &str = r#"#!/bin/sh
BIN=$(dirname "$0")
case "$1" in
  --version) echo v20.11.0; exit 0 ;;
esac
SCRIPT=$(basename "$1"); shift
echo "node $SCRIPT $* update_check=${ARCHIFY_UPDATE_CHECK_DISABLED:-unset}" >> "$BIN/calls.log"
echo "${SDLC_CALL_TIMEOUT:-none}" > "$BIN/node-$1.timeout"
case "$SCRIPT $1" in
  "archify.mjs deliver")
    IN=$3; OUT=$4
    if grep -q '"fail": true' "$IN"; then echo "composition error: node budget" >&2; exit 1; fi
    printf '<!doctype html><title>fake</title>' > "$OUT"
    SIN=$(shasum -a 256 "$IN" | cut -d' ' -f1); SOUT=$(shasum -a 256 "$OUT" | cut -d' ' -f1)
    echo "delivering $2"
    printf '{\n  "schemaVersion": 1,\n  "ok": true,\n  "command": "deliver",\n  "specification": {\n    "sha256": "%s",\n    "bytes": %s\n  },\n  "artifact": {\n    "sha256": "%s",\n    "bytes": %s\n  },\n  "validation": {\n    "checksPassed": 9,\n    "checkCount": 9,\n    "compositionProfile": "showcase",\n    "compositionStatus": "pass",\n    "errors": 0,\n    "warnings": 0\n  }\n}\n' "$SIN" "$(wc -c < "$IN" | tr -d ' ')" "$SOUT" "$(wc -c < "$OUT" | tr -d ' ')" ;;
  "open-artifact.mjs "*) exit 0 ;;
  *) echo "fake node: $SCRIPT $*" >&2; exit 1 ;;
esac
"#;

pub const FAKE_NPX: &str = r#"#!/bin/sh
echo "npx $*" >> "$(dirname "$0")/calls.log"
case "$*" in
  *"skills add tt-a1i/archify"*) mkdir -p "$CLAUDE_CONFIG_DIR/skills/archify/bin"; echo "// fake" > "$CLAUDE_CONFIG_DIR/skills/archify/bin/archify.mjs"; echo '{"version": "2.17.0-dev.1"}' > "$CLAUDE_CONFIG_DIR/skills/archify/skill-release.json" ;;
  *) echo "fake npx: $*" >&2; exit 1 ;;
esac
"#;

impl Repo {
    /// A bare PATH (a temp `bin/` plus the system tools minus PROBED), temp HOME and CLAUDE_CONFIG_DIR.
    pub fn sandbox(&mut self) -> FakeTools {
        let base = self.tmp.path();
        let (bin, home, config_dir) = (base.join("bin"), base.join("home"), base.join("claude"));
        for d in [&bin, &home, &config_dir] {
            fs::create_dir_all(d).unwrap();
        }
        self.ctx.env.set("PATH", format!("{}:{}", bin.display(), system_bin().display()));
        self.ctx.env.set("HOME", home.to_string_lossy());
        self.ctx.env.set("CLAUDE_CONFIG_DIR", config_dir.to_string_lossy());
        FakeTools { bin, config_dir }
    }

    /// Stage documents on, with fake `node` and `npx` in the sandbox and a fake Archify skill installed.
    pub fn docs_tools(&mut self) -> FakeTools {
        self.on("SDLC_DOCS");
        self.enable("docs", "enabled");
        self.ctx.env.remove("CI");
        let tools = self.sandbox();
        tools.install("node", FAKE_NODE);
        tools.install("npx", FAKE_NPX);
        install_fake_archify(&tools.config_dir);
        tools
    }
}

pub fn install_fake_archify(config_dir: &Path) -> PathBuf {
    let skill = config_dir.join("skills/archify");
    fs::create_dir_all(skill.join("bin")).unwrap();
    fs::write(skill.join("bin/archify.mjs"), "// fake\n").unwrap();
    fs::write(skill.join("bin/open-artifact.mjs"), "// fake\n").unwrap();
    fs::write(skill.join("skill-release.json"), "{\"version\": \"2.17.0-dev.1\"}\n").unwrap();
    skill
}

pub fn sha256(chunks: &[&[u8]]) -> String {
    use std::io::Write as _;
    let mut child = Command::new("shasum").args(["-a", "256"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for c in chunks {
            stdin.write_all(c).unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap().to_owned()
}

/// Code files the fixture graph names, plus lessons, bands and one metric reading.
pub fn seed_sources(repo: &Repo) {
    for rel in ["src/app/core.py", "src/app/util.py", "src/web/api.py", "src/web/views.py"] {
        repo.write(rel, &format!("# {rel}\n"));
    }
    repo.write(
        "sdlc/lessons.md",
        "# Lessons\n\n- 2026-09-07: rollback rehearsal ran in the working checkout; rehearse in a worktree\n- 2026-09-08: rollback rehearsal ran in the working checkout; now fixed by rehearsing in a worktree per deploy.rehearse\n- 2026-09-08: write one step's failing test, green it, then the next\n",
    );
    repo.write("sdlc/bands.toml", "[metrics.tests_passed]\nwindow = 30\ntiers = [\"log\", \"diagnose\", \"propose\"]\nbad = \"low\"\n");
    repo.write("sdlc/metrics.jsonl", "{\"metric\": \"tests_passed\", \"value\": 76.0, \"ts\": \"2026-09-08\"}\n");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "seed"]);
}

/// The fake `gortex`: calls go to $HOME/gortex.log; `version` prints the version in a `gortex.version` file beside it
/// (else 0.64.11); `install` writes settings.json with one hook in the requested mode; `track` and `repos --json` keep the
/// tracked paths in $HOME/tracked; `analyze --kind impact` prints $HOME/impact.json (else no symbols), `analyze` of any other
/// kind an empty list, and `call <tool>` `{"tool": <tool>}` unless $HOME/fail-<tool> exists; `daemon status` fails when
/// $HOME/daemon-down exists and hangs when $HOME/daemon-hang does.
pub const FAKE_GORTEX: &str = r#"#!/bin/sh
echo "gortex $*" >> "$HOME/gortex.log"
echo "${SDLC_CALL_TIMEOUT:-none}" > "$HOME/gortex-$1.timeout"
[ -f "$HOME/gortex-hang" ] && sleep 60
[ -f "$HOME/gortex-hang-$1" ] && sleep 60
case "$1" in
  version) echo "gortex v$(cat "$(dirname "$0")/gortex.version" 2>/dev/null || echo 0.64.11)+c7abb9b"; echo "  commit:  c7abb9b" ;;
  install)
    MODE=deny; DIR=
    while [ $# -gt 0 ]; do case "$1" in --hook-mode) MODE=$2; shift ;; --claude-config-dir) DIR=$2; shift ;; esac; shift; done
    mkdir -p "$DIR"
    printf '{"hooks": {"PreToolUse": [{"hooks": [{"type": "command", "command": "gortex hook --mode=%s"}]}]}}\n' "$MODE" > "$DIR/settings.json" ;;
  repos)
    printf '['; SEP=
    [ -f "$HOME/tracked" ] && while read -r P; do printf '%s{"name": "x", "path": "%s"}' "$SEP" "$P"; SEP=,; done < "$HOME/tracked"
    echo ']' ;;
  track) echo "$2" >> "$HOME/tracked"; echo "tracked $2" ;;
  daemon)
    [ -f "$HOME/daemon-hang" ] && sleep 60
    [ -f "$HOME/daemon-down" ] && { echo "Error: daemon not running" >&2; exit 1; }
    echo " state     ready" ;;
  analyze)
    case "$*" in
      *"--kind impact"*) cat "$HOME/impact.json" 2>/dev/null || echo '{"symbols": []}' ;;
      *) if [ -f "$HOME/pending" ]; then rm "$HOME/pending"; echo '{"hotspots": [], "status": "analysis_pending", "retry_after_seconds": 1}'; else echo '{"hotspots": [{"name": "hot"}]}'; fi ;;
    esac ;;
  call)
    [ -f "$HOME/fail-$2" ] && { echo "Error: $2 failed" >&2; exit 1; }
    printf '{"tool": "%s"}\n' "$2" ;;
  *) echo "fake gortex: $*" >&2; exit 1 ;;
esac
"#;

/// The fake `curl`: logs the call and writes the tarball named by FAKE_GORTEX_TARBALL to the `-o` path.
pub const FAKE_CURL: &str = r#"#!/bin/sh
echo "curl $*" >> "$HOME/gortex.log"
echo "${SDLC_CALL_TIMEOUT:-none}" > "$HOME/curl.timeout"
OUT=
while [ $# -gt 0 ]; do [ "$1" = "-o" ] && { OUT=$2; shift; }; shift; done
cp "$FAKE_GORTEX_TARBALL" "$OUT"
"#;

impl Repo {
    /// Gortex on, in the knowledge sandbox: a fake release tarball (holding FAKE_GORTEX) that the fake `curl` serves, and a
    /// plugin root whose bin/GORTEX_SHA256SUMS pins 0.64.11 at that tarball's checksum for this host.
    pub fn gortex(&mut self) -> FakeTools {
        let tools = self.knowledge();
        self.on("SDLC_GORTEX");
        self.enable("gortex", "enabled");
        tools.install("curl", FAKE_CURL);
        let base = self.tmp.path();
        let release = base.join("gortex-release");
        fs::create_dir_all(&release).unwrap();
        fs::write(release.join("gortex"), FAKE_GORTEX).unwrap();
        Command::new("chmod").args(["755", release.join("gortex").to_str().unwrap()]).status().unwrap();
        let tarball = base.join("gortex.tar.gz");
        sh(base, &["tar", "-czf", tarball.to_str().unwrap(), "-C", release.to_str().unwrap(), "gortex"]);
        let plugin = base.join("plugin");
        fs::create_dir_all(plugin.join("bin")).unwrap();
        for entry in fs::read_dir(plugin_dir()).unwrap().flatten() {
            if entry.file_name() != "bin" {
                std::os::unix::fs::symlink(entry.path(), plugin.join(entry.file_name())).unwrap();
            }
        }
        self.pin_gortex(&sdlc::docs::sha256(&fs::read(&tarball).unwrap()));
        self.ctx.env.set("CLAUDE_PLUGIN_ROOT", plugin.to_string_lossy());
        self.ctx.env.set("FAKE_GORTEX_TARBALL", tarball.to_string_lossy());
        tools
    }

    /// Rewrite the sandbox plugin's GORTEX_SHA256SUMS to pin 0.64.11 at `sha` for this host.
    pub fn pin_gortex(&self, sha: &str) {
        let line = format!("# gortex 0.64.11\n{sha}  {}\n", sdlc::gortex::asset().expect("a supported host"));
        fs::write(self.tmp.path().join("plugin/bin/GORTEX_SHA256SUMS"), line).unwrap();
    }

    /// What the fake gortex and curl were asked to do, one call per line.
    pub fn gortex_calls(&self) -> String {
        fs::read_to_string(self.ctx.home_dir().join("gortex.log")).unwrap_or_default()
    }

    /// The knowledge layer on, in a sandbox (no real tools on PATH).
    /// Knowledge on, Module and Hub concepts and the CLAUDE.md pointer too, in the sandbox.
    pub fn knowledge(&mut self) -> FakeTools {
        self.on("SDLC_KNOWLEDGE");
        for key in ["modules", "hubs", "claude_md_pointer"] {
            self.enable("knowledge", key);
        }
        self.sandbox()
    }

    /// The fixture code graph (19 nodes, 5 communities) stamped at HEAD, as the old Graphify fake wrote it.
    pub fn place_graph(&self) {
        let fixture = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/node-link-graph.json")).unwrap();
        self.write(".sdlc/graph.json", &fixture.replace("__COMMIT__", &self.git(&["rev-parse", "HEAD"])));
    }

    pub fn commit_all(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", message]);
    }

    pub fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }
}

pub const FAKE_REPOMIX: &str = r#"#!/bin/sh
BIN=$(dirname "$0")
if [ "$*" = "--version" ]; then echo 1.18.0; exit 0; fi
echo "repomix $*" >> "$BIN/calls.log"
echo "${SDLC_CALL_TIMEOUT:-none}" > "$BIN/repomix.timeout"
OUT=""; CONFIG=""; COMPRESS=0; PREV=""; TOP=5
for a in "$@"; do
  case "$PREV" in --output) OUT=$a ;; --config) CONFIG=$a ;; --top-files-len) TOP=$a ;; esac
  [ "$a" = "--compress" ] && COMPRESS=1
  PREV=$a
done
PARSABLE=0; DEFAULTS=1
case " $* " in *" --parsable-style "*) PARSABLE=1 ;; esac
if [ -n "$CONFIG" ]; then
  grep -q '"parsableStyle": *true' "$CONFIG" && PARSABLE=1
  grep -q '"useDefaultPatterns": *false' "$CONFIG" && DEFAULTS=0
fi
cat | grep -v '^$' > "$BIN/.paths"
cat "$BIN/.paths" >> "$BIN/stdin.log"
esc() { sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' -e 's/"/\&quot;/g' -e "s/'/\&#x27;/g"; }
TOKENS=0; NSUS=0; : > "$BIN/.sus"; : > "$BIN/.blocks"; : > "$BIN/.counts"
while IFS= read -r p; do
  base=$(basename "$p")
  if [ "$DEFAULTS" = 1 ]; then case "$base" in uv.lock|package-lock.json|yarn.lock|poetry.lock) continue ;; esac; fi
  if grep -q FAKE_SECRET "$p"; then NSUS=$((NSUS + 1)); echo "$p" >> "$BIN/.sus"; continue; fi
  grep -q FAKE_DROP "$p" && continue
  header=$(printf '%s' "$p" | esc)
  if [ "$PARSABLE" = 1 ]; then body=$(esc < "$p"); else body=$(cat "$p"); fi
  printf '<file path="%s">\n%s\n</file>\n' "$header" "$body" >> "$BIN/.blocks"
  T=$(wc -c < "$p" | tr -d ' '); [ "$COMPRESS" = 1 ] && T=$((T / 2))
  TOKENS=$((TOKENS + T)); echo "$T $p" >> "$BIN/.counts"
  grep -q FAKE_EXTRA "$p" && printf '<file path="unrequested.txt">\nx\n</file>\n' >> "$BIN/.blocks"
done < "$BIN/.paths"
{ echo "<files>"; cat "$BIN/.blocks"; echo "</files>"; } > "$OUT"
echo "Top $TOP Files by Token Count:"
i=0; while read -r T p; do i=$((i + 1)); [ $i -le "$TOP" ] && echo "$i.  $p ($T tokens, $T chars, 1%)"; done < "$BIN/.counts"
echo "Security Check:"
if [ "$NSUS" -gt 0 ]; then
  echo "$NSUS suspicious file(s) detected and excluded from the output:"
  i=0; while IFS= read -r p; do i=$((i + 1)); echo "$i. $p"; echo "   - 1 security issue detected"; done < "$BIN/.sus"
  echo ""
else
  echo "No suspicious files detected."
fi
echo "Pack Summary:"
echo " Total Tokens: $TOKENS tokens"
exit "${FAKE_REPOMIX_EXIT:-0}"
"#;

pub const FAKE_NPM: &str = r#"#!/bin/sh
BIN=$(dirname "$0")
echo "npm $*" >> "$BIN/calls.log"
echo "${SDLC_CALL_TIMEOUT:-none}" > "$BIN/npm.timeout"
if [ "$1 $2 $3" = "i -g repomix" ]; then cp "$BIN/repomix.hidden" "$BIN/repomix"; fi
exit "${FAKE_NPM_EXIT:-0}"
"#;

/// The fixture sources the fixture graph names.
pub const SOURCES: &[(&str, &str)] = &[
    ("src/app/core.py", "def run(): pass\n"),
    ("src/app/util.py", "u = 1\n"),
    ("src/web/api.py", "a = 1\n"),
    ("src/web/views.py", "v = 1\n"),
    ("docs/guide.md", "g\n"),
];

impl Repo {
    /// Context packs on (knowledge layer on too), with fake `repomix` and `npm` in the sandbox.
    pub fn packs(&mut self) -> FakeTools {
        let tools = self.knowledge();
        self.on("SDLC_PACKS");
        for (name, body) in [("repomix", FAKE_REPOMIX), ("repomix.hidden", FAKE_REPOMIX), ("npm", FAKE_NPM)] {
            tools.install(name, body);
        }
        tools
    }

    /// Commit `files`, then stamp the fixture graph at the new HEAD, as the post-commit rebuild would.
    pub fn regraph(&self, files: &[(&str, &str)]) {
        self.commit_files("x", files);
        self.place_graph();
    }
}
