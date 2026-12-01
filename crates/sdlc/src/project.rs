//! Project-level state: config schema, artifact home, git and JSONL helpers, the Blocked verdict.

use crate::pyjson;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const CONFIG_NAME: &str = ".sdlc.toml";
pub const DEFAULT_CONFIG: &str = include_str!("default_config.toml");

/// A verdict: the JSON object one CLI call prints.
pub type Verdict = Map<String, Value>;

/// A gate refused; `verdict` is the JSON object the CLI prints.
#[derive(Debug, Clone, PartialEq)]
pub struct Blocked {
    pub verdict: Verdict,
}

impl std::fmt::Display for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.verdict.get("reason").and_then(Value::as_str).unwrap_or("blocked"))
    }
}

impl std::error::Error for Blocked {}

pub type Res<T = Verdict> = Result<T, Blocked>;

/// The verdict `{ok: false, reason, ...extra}`; `extra` is a JSON object (or null).
pub fn blocked(reason: impl Into<String>, extra: Value) -> Blocked {
    let mut verdict = Map::new();
    verdict.insert("ok".into(), Value::Bool(false));
    verdict.insert("reason".into(), Value::String(reason.into()));
    if let Value::Object(more) = extra {
        verdict.extend(more);
    }
    Blocked { verdict }
}

pub fn fail<T>(reason: impl Into<String>) -> Res<T> {
    Err(blocked(reason, Value::Null))
}

pub fn fail_with<T>(reason: impl Into<String>, extra: Value) -> Res<T> {
    Err(blocked(reason, extra))
}

/// Run a side mechanic without letting it decide the caller's verdict: a Blocked becomes its reported verdict.
pub fn attempt(mechanic: impl FnOnce() -> Res) -> Verdict {
    mechanic().unwrap_or_else(|b| b.verdict)
}

/// A verdict object from `json!({...})`.
pub fn verdict(value: Value) -> Verdict {
    match value {
        Value::Object(map) => map,
        other => panic!("a verdict is a JSON object, not {other}"),
    }
}

/// The environment every mechanic reads: the process env in the binary, an explicit value in tests.
#[derive(Debug, Clone, Default)]
pub struct Env(BTreeMap<String, String>);

impl Env {
    pub fn process() -> Self {
        Self(std::env::vars().collect())
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    /// The value when set and non-empty (Python's `os.environ.get(k) or ...`).
    pub fn nonempty(&self, key: &str) -> Option<&str> {
        self.get(key).filter(|v| !v.is_empty())
    }

    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.0.insert(key.into(), value.into());
    }

    pub fn remove(&mut self, key: &str) {
        self.0.remove(key);
    }

    /// `SDLC_<NAME>=off` switches a layer off.
    pub fn off(&self, key: &str) -> bool {
        self.get(key) == Some("off")
    }

    pub fn vars(&self) -> impl Iterator<Item = (&String, &String)> {
        self.0.iter()
    }
}

/// The project root and the environment: what every mechanic receives.
#[derive(Debug, Clone)]
pub struct Ctx {
    pub root: PathBuf,
    pub env: Env,
    /// What `--from -` reads: None reads the process stdin; tests set it, as they set `env`.
    pub stdin: Option<String>,
}

impl Ctx {
    pub fn new(root: impl Into<PathBuf>, env: Env) -> Self {
        Self { root: root.into(), env, stdin: None }
    }

    /// The text `--from <source>` names: `-` is stdin, anything else a file relative to the root.
    pub fn input(&self, source: &str) -> Res<String> {
        if source != "-" {
            return read_text(&self.root.join(source));
        }
        if let Some(text) = &self.stdin {
            return Ok(text.clone());
        }
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text).or_else(|e| fail(format!("cannot read stdin: {e}")))?;
        Ok(text)
    }

    /// The plugin directory: `CLAUDE_PLUGIN_ROOT`, else the directory above the binary's own (`plugin/bin/sdlc`).
    pub fn plugin_root(&self) -> PathBuf {
        if let Some(dir) = self.env.nonempty("CLAUDE_PLUGIN_ROOT") {
            return PathBuf::from(dir);
        }
        plugin_root_of(&std::env::current_exe().unwrap_or_default())
    }

    pub fn templates(&self) -> PathBuf {
        self.plugin_root().join("templates")
    }

    /// Where Claude Code keeps skills: CLAUDE_CONFIG_DIR, else ~/.claude.
    pub fn claude_dir(&self) -> PathBuf {
        match self.env.nonempty("CLAUDE_CONFIG_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => self.home_dir().join(".claude"),
        }
    }

    pub fn home_dir(&self) -> PathBuf {
        PathBuf::from(self.env.get("HOME").unwrap_or("/"))
    }
}

/// The plugin directory for a binary at `<plugin>/bin/sdlc`.
pub fn plugin_root_of(exe: &Path) -> PathBuf {
    exe.parent().and_then(Path::parent).map(Path::to_path_buf).unwrap_or_default()
}

pub fn merge(base: &Value, over: &Value) -> Value {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            let mut out = b.clone();
            for (key, value) in o {
                let merged = match out.get(key) {
                    Some(existing @ Value::Object(_)) if value.is_object() => merge(existing, value),
                    _ => value.clone(),
                };
                out.insert(key.clone(), merged);
            }
            Value::Object(out)
        }
        _ => over.clone(),
    }
}

pub fn parse_toml(text: &str, name: &str) -> Res<Value> {
    let table: toml::Table = text.parse().or_else(|e: toml::de::Error| fail(format!("{name} is not valid TOML: {}", e.message())))?;
    Ok(serde_json::to_value(table).expect("TOML values are JSON values"))
}

static DEFAULTS: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| parse_toml(DEFAULT_CONFIG, "DEFAULT_CONFIG").expect("DEFAULT_CONFIG is valid TOML"));
/// A config file version: its path, mtime and size.
type ConfigKey = (PathBuf, Option<SystemTime>, u64);
/// Parsed configs by file version: a hook reads the config many times per call, the file once, and every read shares
/// the one parsed value.
static CONFIGS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<ConfigKey, std::sync::Arc<Value>>>> = std::sync::LazyLock::new(Default::default);

/// DEFAULT_CONFIG deep-merged with .sdlc.toml, so every key is always present; parsed once per file version and shared
/// (no deep clone per call).
pub fn config(ctx: &Ctx) -> Res<std::sync::Arc<Value>> {
    let path = ctx.root.join(CONFIG_NAME);
    let meta = fs::metadata(&path).ok();
    let key = (path.clone(), meta.as_ref().and_then(|m| m.modified().ok()), meta.as_ref().map_or(0, std::fs::Metadata::len));
    if let Some(hit) = CONFIGS.lock().ok().and_then(|c| c.get(&key).cloned()) {
        return Ok(hit);
    }
    let user = match meta.and_then(|_| fs::read_to_string(&path).ok()) {
        Some(text) => parse_toml(&text, CONFIG_NAME)?,
        None => json!({}),
    };
    let merged = std::sync::Arc::new(merge(&DEFAULTS, &user));
    if let Ok(mut cache) = CONFIGS.lock() {
        cache.insert(key, merged.clone());
    }
    Ok(merged)
}

/// Tables whose keys are the user's own: any key is valid there.
const OPEN_TABLES: &[&str] = &["deploy.environments", "workflows.env", "gortex.skill_overrides", "knowledge.pack_stage_tokens"];
/// Keys an older version read, with when they went and what replaces them. `artifact_skew_seconds` is the one
/// Graphify-era key a release shipped; the rest of that era changed values, not keys.
const REMOVED_KEYS: &[(&str, &str, &str)] = &[
    ("workflows.min_risk", "0.11.0", "[workflows.run] switches each stage's workflow on"),
    ("knowledge.artifact_skew_seconds", "1.0.0", "sdlc builds its own graph"),
];

/// One line per `.sdlc.toml` key DEFAULT_CONFIG does not have: a removed key says when it went and to delete it, any
/// other is named as unknown. Empty when the file is missing or does not parse (the parse error is reported on its own).
pub fn config_warnings(ctx: &Ctx) -> Vec<String> {
    let Some(user) = fs::read_to_string(ctx.root.join(CONFIG_NAME)).ok().and_then(|t| parse_toml(&t, CONFIG_NAME).ok()) else { return vec![] };
    let mut out = vec![];
    unknown_keys(&user, &DEFAULTS, "", &mut out);
    out
}

fn unknown_keys(user: &Value, known: &Value, prefix: &str, out: &mut Vec<String>) {
    let Some(table) = user.as_object() else { return };
    for (key, value) in table {
        let path = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
        let name = match path.rsplit_once('.') {
            _ if value.is_object() => format!("[{path}]"),
            Some((table, key)) => format!("[{table}] {key}"),
            None => path.clone(),
        };
        if let Some((_, version, why)) = REMOVED_KEYS.iter().find(|(k, _, _)| *k == path) {
            out.push(format!("{name} was removed in {version} ({why}); delete it"));
            continue;
        }
        match known.get(key) {
            None => {
                let what = if value.is_object() { "table" } else { "key" };
                out.push(format!("{name} is not a known {CONFIG_NAME} {what}; check the spelling (sdlc ignores it)"));
            }
            Some(sub) if sub.is_object() != value.is_object() => {
                let (is, wants) = if value.is_object() { ("table", "value") } else { ("value", "table") };
                out.push(format!("{name} is a {is}; {CONFIG_NAME} expects a {wants} there (sdlc ignores it)"));
            }
            Some(sub) if sub.is_object() && !OPEN_TABLES.contains(&path.as_str()) => unknown_keys(value, sub, &path, out),
            Some(_) => {}
        }
    }
}

/// DEFAULT_CONFIG alone: what a hook falls back to when .sdlc.toml does not parse, so the built-in guards still apply.
pub fn defaults() -> Value {
    DEFAULTS.clone()
}

/// The project root for a call that started in `start`: the nearest directory up from it holding `.sdlc.toml` or `.git`
/// (the git top level, found without spawning git), else `start`. The search stops at the checkout's top level, so a
/// linked worktree inside another checkout (`.claude/worktrees/<name>`) never resolves to that checkout.
pub fn discover_root(start: &Path) -> PathBuf {
    start.ancestors().find(|d| d.join(CONFIG_NAME).exists() || d.join(".git").exists()).map_or_else(|| start.to_path_buf(), Path::to_path_buf)
}

/// A marker file, the toolchain it names and that toolchain's `[commands]`.
type Toolchain = (&'static str, &'static str, &'static [(&'static str, &'static str)]);

/// The toolchain a project's files name and the `[commands]` it implies: package.json (the lockfile picks bun, pnpm,
/// yarn or npm; its scripts give test, lint plus any typecheck or `tsc` script, and build), Cargo.toml, go.mod, then
/// pyproject.toml. None when no file names one.
pub fn detect_commands(root: &Path) -> Option<(&'static str, Vec<(&'static str, String)>)> {
    let has = |name: &str| root.join(name).exists();
    if has("package.json") {
        return Some(node_commands(root));
    }
    let fixed: &[Toolchain] = &[
        (
            "Cargo.toml",
            "cargo",
            &[("test", "cargo test"), ("lint", "cargo clippy --all-targets -- -D warnings"), ("build", "cargo build"), ("test_one", "cargo test {selector}")],
        ),
        ("go.mod", "go", &[("test", "go test ./..."), ("lint", "go vet ./..."), ("build", "go build ./..."), ("test_one", "go test ./... -run {selector}")]),
        ("pyproject.toml", "pyproject", &[("test", "pytest -q"), ("lint", "ruff check ."), ("test_one", "pytest -q {selector}")]),
    ];
    fixed.iter().find(|(file, _, _)| has(file)).map(|(_, name, cmds)| (*name, cmds.iter().map(|(k, v)| (*k, (*v).to_owned())).collect()))
}

fn node_commands(root: &Path) -> (&'static str, Vec<(&'static str, String)>) {
    let pm = [("bun.lock", "bun"), ("bun.lockb", "bun"), ("pnpm-lock.yaml", "pnpm"), ("yarn.lock", "yarn")]
        .iter()
        .find(|(lock, _)| root.join(lock).exists())
        .map_or("npm", |(_, pm)| *pm);
    let pkg: Value = fs::read_to_string(root.join("package.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let scripts: Vec<(String, String)> =
        pkg["scripts"].as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect();
    let script = |name: &str| scripts.iter().any(|(k, v)| k == name && !v.contains("no test specified"));
    let run = |name: &str| format!("{pm} run {name}");
    let mut out: Vec<(&'static str, String)> = vec![];
    if script("test") {
        out.push(("test", run("test")));
        out.push(("test_one", if pm == "npm" { "npm run test -- {selector}".to_owned() } else { format!("{pm} run test {{selector}}") }));
    } else if pm == "bun" {
        out.push(("test", "bun test".into()));
        out.push(("test_one", "bun test {selector}".into()));
    } else {
        out.push(("test", String::new()));
    }
    let typecheck = ["typecheck", "type-check", "types", "tsc"]
        .into_iter()
        .find(|n| script(n))
        .map(str::to_owned)
        .or_else(|| scripts.iter().find(|(k, v)| k != "build" && k != "lint" && v.trim_start().starts_with("tsc")).map(|(k, _)| k.clone()));
    let lint: Vec<String> = script("lint").then(|| run("lint")).into_iter().chain(typecheck.map(|t| run(&t))).collect();
    out.push(("lint", lint.join(" && ")));
    out.push(("build", if script("build") { run("build") } else { String::new() }));
    (pm, out)
}

/// DEFAULT_CONFIG with the `[commands]` values replaced; each line keeps its comment.
fn config_with(commands: &[(&str, String)]) -> String {
    let mut in_commands = false;
    let lines: Vec<String> = DEFAULT_CONFIG
        .lines()
        .map(|line| {
            if line.starts_with('[') {
                in_commands = line.trim_end().starts_with("[commands]");
                return line.to_owned();
            }
            let Some((key, rest)) = line.split_once('=').filter(|_| in_commands) else { return line.to_owned() };
            let Some((_, value)) = commands.iter().find(|(k, _)| *k == key.trim()) else { return line.to_owned() };
            let comment = rest.find('#').map(|i| format!("   {}", &rest[i..])).unwrap_or_default();
            format!("{} = {}{comment}", key.trim(), toml::Value::String(value.clone()))
        })
        .collect();
    lines.join("\n") + "\n"
}

/// Write .sdlc.toml when there is none, with `[commands]` filled from `detect_commands`; the toolchain detected
/// (`Some(None)` when nothing was), or None when a config already existed.
pub fn ensure_config(ctx: &Ctx) -> Res<Option<Option<&'static str>>> {
    let path = ctx.root.join(CONFIG_NAME);
    if path.exists() {
        return Ok(None);
    }
    let detected = detect_commands(&ctx.root);
    let text = detected.as_ref().map_or_else(|| DEFAULT_CONFIG.to_owned(), |(_, cmds)| config_with(cmds));
    write_text(&path, &text)?;
    Ok(Some(detected.map(|(name, _)| name)))
}

pub fn home(ctx: &Ctx) -> PathBuf {
    ctx.root.join(ctx.env.get("SDLC_HOME").unwrap_or("sdlc"))
}

/// The SDLC home relative to the root (`sdlc` unless SDLC_HOME says otherwise); None when it lies outside the project.
pub fn home_rel(ctx: &Ctx) -> Option<String> {
    let home = home(ctx);
    let rel = home.strip_prefix(&ctx.root).ok()?.to_string_lossy().trim_end_matches('/').to_owned();
    (!rel.is_empty()).then_some(rel)
}

/// Where the active feature's slug is recorded: per worktree, in the git dir, so no checkpoint ever commits it.
fn active_file(ctx: &Ctx) -> Option<PathBuf> {
    git_dir(&ctx.root).map(|d| d.join("sdlc").join("active"))
}

/// Record `slug` as the feature the last stage action ran for; best effort (no git dir, no record).
pub fn record_active(ctx: &Ctx, slug: &str) {
    if let Some(path) = active_file(ctx) {
        if !fs::read_to_string(&path).is_ok_and(|t| t.trim() == slug) {
            let _ = write_whole(&path, &format!("{slug}\n"));
        }
    }
}

/// The feature the last stage action ran for, when one was recorded and still exists.
pub fn active(ctx: &Ctx) -> Option<PathBuf> {
    let text = fs::read_to_string(active_file(ctx)?).ok()?;
    let slug = text.trim();
    let dir = home(ctx).join(slug);
    (!slug.is_empty() && !slug.contains('/') && dir.join("intent.md").exists()).then_some(dir)
}

/// Every feature directory (one holding an intent.md), sorted by name.
pub fn features(ctx: &Ctx) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(home(ctx)) else {
        return vec![];
    };
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|d| d.join("intent.md").exists()).collect();
    dirs.sort();
    dirs
}

fn mtime(path: &Path) -> SystemTime {
    fs::metadata(path).and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH)
}

/// The named feature directory, or the most recently modified one; Blocked when none exists.
pub fn feature(ctx: &Ctx, slug: Option<&str>) -> Res<PathBuf> {
    match slug {
        Some(slug) => {
            let target = home(ctx).join(slug);
            if target.join("intent.md").exists() {
                return Ok(target);
            }
        }
        None => {
            let mut best: Option<(SystemTime, PathBuf)> = None;
            for dir in features(ctx) {
                let t = mtime(&dir);
                if best.as_ref().is_none_or(|(bt, _)| t > *bt) {
                    best = Some((t, dir));
                }
            }
            if let Some((_, dir)) = best {
                return Ok(dir);
            }
        }
    }
    fail("no feature found; run /sdlc:plan new first")
}

/// A finished external command: Python's `subprocess.CompletedProcess`.
#[derive(Debug, Clone, Default)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    /// What the command said: its stderr, or its stdout when stderr is empty, trimmed.
    pub fn said(&self) -> &str {
        let err = self.stderr.trim();
        if err.is_empty() { self.stdout.trim() } else { err }
    }
}

/// The bound on an external call unless the caller names another: a hung tool never holds a verdict.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// Installs, downloads, pack builds, document renders and commits that run the project's own hooks.
pub const LONG_TIMEOUT: Duration = Duration::from_secs(300);

/// Options for `run_cmd`: extra env, a timeout (DEFAULT_TIMEOUT unless set; None waits for ever), stdin text, and
/// whether the child runs in its own process group, which is killed when the child exits or times out.
#[derive(Debug, Clone)]
pub struct Opts<'a> {
    pub env: &'a [(&'a str, &'a str)],
    pub timeout: Option<Duration>,
    pub input: Option<&'a str>,
    pub group: bool,
}

impl Default for Opts<'_> {
    fn default() -> Self {
        Self { env: &[], timeout: Some(DEFAULT_TIMEOUT), input: None, group: false }
    }
}

impl Opts<'_> {
    /// The defaults with LONG_TIMEOUT.
    pub fn long() -> Self {
        Self { timeout: Some(LONG_TIMEOUT), ..Self::default() }
    }
}

/// A timeout in seconds from config: 0 (or less) is none, a missing value is `default`.
pub fn timeout_of(value: Option<&Value>, default: u64) -> Option<Duration> {
    let secs = value.and_then(Value::as_f64).unwrap_or(default as f64);
    (secs > 0.0).then(|| Duration::from_secs_f64(secs))
}

/// The env var a child reads its bound from: whole seconds, absent when it may run for ever.
pub const CALL_TIMEOUT_VAR: &str = "SDLC_CALL_TIMEOUT";

/// Run an external tool without a shell; never fails on a non-zero exit. A timeout is exit 124 with the reason in stderr.
/// The child sees its bound in CALL_TIMEOUT_VAR (and the hooks it runs, e.g. git's, see it too).
pub fn run_cmd(ctx: &Ctx, argv: &[&str], opts: Opts) -> Output {
    let mut cmd = Command::new(argv[0]);
    cmd.args(&argv[1..]).current_dir(&ctx.root).env_clear().envs(ctx.env.vars()).env_remove(CALL_TIMEOUT_VAR).envs(opts.env.iter().copied());
    if let Some(t) = opts.timeout {
        cmd.env(CALL_TIMEOUT_VAR, t.as_secs_f64().ceil().to_string());
    }
    spawn(cmd, argv[0], opts)
}

/// Run a `[commands]` string from .sdlc.toml through `sh -c`.
pub fn run_shell(ctx: &Ctx, line: &str, opts: Opts) -> Output {
    run_cmd(ctx, &["sh", "-c", line], opts)
}

fn spawn(mut cmd: Command, name: &str, opts: Opts) -> Output {
    if opts.group {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.stdin(if opts.input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Output { code: 127, stdout: String::new(), stderr: format!("{name} not found on PATH") };
        }
        Err(e) => {
            return Output { code: 126, stdout: String::new(), stderr: e.to_string() };
        }
    };
    if let (Some(text), Some(mut stdin)) = (opts.input, child.stdin.take()) {
        let text = text.to_owned();
        std::thread::spawn(move || stdin.write_all(text.as_bytes()));
    }
    let pipe = |r: Option<Box<dyn Read + Send>>| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut buf);
            }
            let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
        });
        rx
    };
    let out = pipe(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = pipe(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let deadline = opts.timeout.map(|t| Instant::now() + t);
    let status = loop {
        // In a group the child is left unreaped until its group is killed: its pid, and so the group id, cannot be
        // reused by another process before the kill.
        let done = if opts.group { exited(child.id()) } else { child.try_wait().map(|s| s.is_some()) };
        match done {
            Ok(true) => {
                if opts.group {
                    // Whatever the command left running (a dev server, a watcher) goes with it, and lets go of the pipes.
                    kill_group(child.id());
                }
                break child.wait().ok();
            }
            Ok(false) if deadline.is_some_and(|d| Instant::now() >= d) => {
                if opts.group {
                    kill_group(child.id());
                }
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(false) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => break None,
        }
    };
    // A process the child started can hold the pipes open after the child exits; the deadline bounds the reads too.
    let drain = |rx: std::sync::mpsc::Receiver<String>| match deadline {
        Some(d) => rx.recv_timeout(d.saturating_duration_since(Instant::now())).ok(),
        None => rx.recv().ok(),
    };
    let (stdout, stderr) = (drain(out), drain(err));
    let timed_out = || format!("timed out after {}s", opts.timeout.map_or(0.0, |t| t.as_secs_f64()));
    match (status, stdout, stderr) {
        (Some(status), Some(stdout), Some(stderr)) => Output { code: status.code().unwrap_or(-1), stdout, stderr },
        (_, stdout, _) => Output { code: 124, stdout: stdout.unwrap_or_default(), stderr: timed_out() },
    }
}

/// Whether the child `pid` has exited, without reaping it (`waitid` with `WNOWAIT`).
fn exited(pid: u32) -> std::io::Result<bool> {
    let id = libc::id_t::from(pid);
    // SAFETY: an all-zero siginfo_t is a valid value for waitid(2) to fill in.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: waitid(2) writes only into `info`, which lives for the call.
    let r = unsafe { libc::waitid(libc::P_PID, id, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) };
    if r != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: waitid(2) filled `info` (or left it zeroed when the child has not exited).
    Ok(unsafe { info.si_pid() } != 0)
}

/// SIGKILL to every process in the group `pgid` leads: a child spawned with `process_group(0)` and what it started.
fn kill_group(pgid: u32) {
    if let Ok(pgid) = i32::try_from(pgid) {
        // SAFETY: kill(2) with a negative pid signals a process group; it reads and writes no memory of ours.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
}

/// The first executable called `name` on the env's PATH (Python's `shutil.which`).
pub fn which(ctx: &Ctx, name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    ctx.env
        .get("PATH")
        .unwrap_or("")
        .split(':')
        .filter(|d| !d.is_empty())
        .map(|d| Path::new(d).join(name))
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

pub fn run_git(ctx: &Ctx, args: &[&str]) -> Output {
    run_git_with(ctx, args, Opts::default())
}

/// `git <args>` with `opts`: Opts::long() for a checkout or a commit, which run the project's git hooks.
pub fn run_git_with(ctx: &Ctx, args: &[&str], opts: Opts) -> Output {
    let mut argv = vec!["git"];
    argv.extend_from_slice(args);
    run_cmd(ctx, &argv, opts)
}

/// `git <args>` stdout without its trailing newlines.
pub fn git(ctx: &Ctx, args: &[&str]) -> String {
    run_git(ctx, args).stdout.trim_end_matches('\n').to_owned()
}

pub fn head_commit(ctx: &Ctx) -> String {
    git(ctx, &["rev-parse", "HEAD"])
}

pub fn author(ctx: &Ctx) -> String {
    let name = git(ctx, &["config", "user.name"]);
    if !name.is_empty() {
        return name;
    }
    ctx.env.get("USER").unwrap_or("unknown").to_owned()
}

/// Staged, unstaged and untracked paths in one git call, limited to `paths` when given.
pub fn changed_files(ctx: &Ctx, paths: &[&str]) -> Vec<String> {
    let mut args = vec!["status", "--porcelain", "--untracked-files=all"];
    if !paths.is_empty() {
        args.push("--");
        args.extend_from_slice(paths);
    }
    let mut out: Vec<String> = git(ctx, &args).lines().filter(|l| l.len() > 3).map(|l| l[3..].rsplit(" -> ").next().unwrap_or("").to_owned()).collect();
    out.sort();
    out
}

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from((m + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Seconds since the epoch for `YYYY-MM-DDTHH:MM:SSZ`; None for anything else.
pub fn parse_iso(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || b[19] != b'Z' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let days = days_from_civil(n(0..4)?, u32::try_from(n(5..7)?).ok()?, u32::try_from(n(8..10)?).ok()?);
    Some(days * 86_400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?)
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn iso(secs: i64) -> String {
    let (y, m, d) = civil(secs.div_euclid(86_400));
    let s = secs.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

pub fn now_iso() -> String {
    iso(now_secs())
}

pub fn today() -> String {
    now_iso()[..10].to_owned()
}

pub fn read_text(path: &Path) -> Res<String> {
    fs::read_to_string(path).or_else(|e| fail(format!("cannot read {}: {e}", path.display())))
}

/// `mkdir -p`, as a verdict on failure.
pub fn make_dir(dir: &Path) -> Res<()> {
    fs::create_dir_all(dir).or_else(|e| fail(format!("cannot create {}: {e}", dir.display())))
}

pub fn write_text(path: &Path, text: &str) -> Res<()> {
    if let Some(dir) = path.parent() {
        make_dir(dir)?;
    }
    fs::write(path, text).or_else(|e| fail(format!("cannot write {}: {e}", path.display())))
}

pub fn read_jsonl(path: &Path) -> Res<Vec<Value>> {
    let Ok(text) = fs::read_to_string(path) else {
        return Ok(vec![]);
    };
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).or_else(|e| fail_with(format!("{} is not valid JSON lines ({e})", file_name(path)), json!({"path": path}))))
        .collect()
}

pub fn append_jsonl(path: &Path, row: &Value) -> Res<()> {
    if let Some(dir) = path.parent() {
        make_dir(dir)?;
    }
    let mut fh = fs::OpenOptions::new().create(true).append(true).open(path).or_else(|e| fail(format!("cannot write {}: {e}", path.display())))?;
    writeln!(fh, "{}", pyjson::dumps(row)).or_else(|e| fail(format!("cannot write {}: {e}", path.display())))
}

/// A path's last component as a string (empty for none).
pub fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The parsed file, or `default` when it is missing; Blocked when it is not JSON.
pub fn read_json(path: &Path, default: Value) -> Res<Value> {
    let Ok(text) = fs::read_to_string(path) else {
        return Ok(default);
    };
    serde_json::from_str(&text).or_else(|e| {
        fail_with(format!("{} is not valid JSON ({} at line {}); rewrite or delete it", file_name(path), msg(&e), e.line()), json!({"path": path}))
    })
}

fn msg(e: &serde_json::Error) -> String {
    let text = e.to_string();
    text.split(" at line ").next().unwrap_or(&text).to_owned()
}

/// Written to a sibling temp file, then renamed into place: a reader never sees half a file.
/// `dir`, created with a `*` .gitignore (git) and .ignore (Gortex, ripgrep) on first use, so nothing in it is committed,
/// indexed or searched.
pub fn private_dir(dir: &Path) -> Res<()> {
    for name in [".gitignore", ".ignore"] {
        let path = dir.join(name);
        if !path.exists() {
            write_text(&path, "*\n")?;
        }
    }
    Ok(())
}

/// What session start recorded for the session now running, under `.sdlc/` (never committed): its id, what was true
/// when it started, and the notes already said in it.
pub fn session_path(ctx: &Ctx) -> PathBuf {
    ctx.root.join(".sdlc").join("session.json")
}

/// Start a session record: `fields` (e.g. whether Gortex was wired) plus the id. The said notes start empty, except on a
/// compaction or resume (`source`) of the same session, which keeps them. A compaction or /clear runs in the Claude Code
/// process that already started, which loaded its hooks and MCP servers then: the `fields` recorded at its start stay.
/// Best effort.
pub fn start_session(ctx: &Ctx, id: Option<&str>, source: Option<&str>, fields: Map<String, Value>) {
    // A compaction or resume keeps the conversation: what was said in it stays said. A startup or /clear starts afresh.
    let same = id.is_some() && matches!(source, Some("compact" | "resume"));
    let previous = session(ctx);
    let said = previous
        .as_ref()
        .filter(|r| same && r.get("session_id").and_then(Value::as_str) == id)
        .and_then(|r| r.get("said").cloned())
        .unwrap_or_else(|| json!([]));
    let same_process = matches!(source, Some("compact" | "clear"));
    let mut record = Map::new();
    record.insert("session_id".into(), id.map_or(Value::Null, Value::from));
    for (key, value) in fields {
        let kept = previous.as_ref().filter(|_| same_process).and_then(|r| r.get(&key).cloned());
        record.insert(key, kept.unwrap_or(value));
    }
    record.insert("said".into(), said);
    let dir = ctx.root.join(".sdlc");
    let _ = private_dir(&dir).and_then(|()| write_json(&session_path(ctx), &Value::Object(record)));
}

/// The current session record; None when session start never wrote one here.
pub fn session(ctx: &Ctx) -> Option<Map<String, Value>> {
    match read_json(&session_path(ctx), Value::Null) {
        Ok(Value::Object(m)) => Some(m),
        _ => None,
    }
}

/// The `keys` not yet said in this session, now recorded as said (with no session record, everything, every time).
pub fn say_once(ctx: &Ctx, keys: &[String]) -> Vec<String> {
    let Some(mut record) = session(ctx) else { return keys.to_vec() };
    let said: Vec<String> = strings(record.get("said"));
    let fresh: Vec<String> = keys.iter().filter(|k| !said.contains(k)).cloned().collect();
    if !fresh.is_empty() {
        record.insert("said".into(), json!(said.iter().chain(&fresh).collect::<Vec<_>>()));
        let _ = write_json(&session_path(ctx), &Value::Object(record));
    }
    fresh
}

pub fn write_json(path: &Path, data: &Value) -> Res<()> {
    write_whole(path, &(pyjson::dumps_pretty(data) + "\n"))
}

/// Write `text` to a temp file unique to this process and write, then rename it over `path`: readers see the old file or
/// the new one, and two writers (two backgrounded post-commit runs) never share a temp file.
pub fn write_whole(path: &Path, text: &str) -> Res<()> {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{}.{}-{n}.tmp", file_name(path), std::process::id()));
    write_text(&tmp, text)?;
    fs::rename(&tmp, path).or_else(|e| {
        let _ = fs::remove_file(&tmp);
        fail(format!("cannot write {}: {e}", path.display()))
    })
}

/// `path` relative to the root, as a string.
pub fn rel(ctx: &Ctx, path: &Path) -> String {
    path.strip_prefix(&ctx.root).unwrap_or(path).to_string_lossy().into_owned()
}

/// A config value as a string (empty when missing or not a string).
pub fn s<'a>(v: &'a Value, path: &[&str]) -> &'a str {
    get(v, path).and_then(Value::as_str).unwrap_or("")
}

pub fn get<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |v, k| v.get(k))
}

/// Python truthiness of a config value.
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// A config list of strings.
pub fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()).unwrap_or_default()
}

/// Every `SDLC_<NAME>=off` switch; the tests and the xtask parity walk run with all of them off unless a test turns one on.
pub const OFF_SWITCHES: &[&str] =
    &["SDLC_KNOWLEDGE", "SDLC_DOCS", "SDLC_WORKFLOWS", "SDLC_CHECKPOINT", "SDLC_PACKS", "SDLC_SIMPLIFY", "SDLC_BUILTIN_REVIEW", "SDLC_GORTEX"];

/// A layer is on unless its `SDLC_<NAME>=off` switch is set or its config key (`[section] key`) is false.
pub fn layer_on(ctx: &Ctx, switch: &str, key: &[&str]) -> Res<bool> {
    Ok(!ctx.env.off(switch) && truthy(get(&*config(ctx)?, key)))
}

/// The last `n` characters of `text`.
pub fn tail(text: &str, n: usize) -> String {
    let skip = text.chars().count().saturating_sub(n);
    text.chars().skip(skip).collect()
}

/// A regex compiled once per process: the hooks and the graph match the same patterns over many files.
pub fn regex(pattern: &str) -> regex::Regex {
    static CACHE: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, regex::Regex>>> = std::sync::LazyLock::new(Default::default);
    let mut cache = CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.entry(pattern.to_owned()).or_insert_with(|| regex::Regex::new(pattern).expect("a valid pattern")).clone()
}

/// Python's `shlex.quote`.
pub fn shell_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".into();
    }
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c)) {
        return s.to_owned();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

/// The per-worktree git dir, read from `.git` without spawning git (hooks run on every edit).
pub fn git_dir(root: &Path) -> Option<PathBuf> {
    let dot = root.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    let text = fs::read_to_string(&dot).ok()?;
    let line = text.trim().strip_prefix("gitdir:")?;
    root.join(line.trim()).canonicalize().ok()
}

/// The git dir of the repository enclosing `root`: the nearest ancestor with a `.git` (a project rooted below the git
/// top level by a nested `.sdlc.toml` has none of its own), found without spawning git, like `git rev-parse --git-dir`.
pub fn enclosing_git_dir(root: &Path) -> Option<PathBuf> {
    root.ancestors().find(|dir| dir.join(".git").exists()).and_then(git_dir)
}

/// Whether `root` is a linked worktree: its `.git` is a file naming the git dir, not the directory itself.
pub fn is_linked_worktree(root: &Path) -> bool {
    root.join(".git").is_file()
}

/// The git dir shared by every worktree of the repository checked out at `root`.
pub fn common_dir(root: &Path) -> Option<PathBuf> {
    let base = git_dir(root)?;
    let dir = fs::read_to_string(base.join("commondir")).map_or_else(|_| base.clone(), |t| base.join(t.trim()));
    dir.canonicalize().ok()
}

/// A config value that becomes a path under the project: letters, digits, `.`, `_`, `-` and `/`, no `..`, no trailing `/`.
pub fn relative_dir(label: &str, value: &str) -> Res<()> {
    let ok = regex(r"^[A-Za-z0-9._][A-Za-z0-9._/-]*$").is_match(value) && !value.split('/').any(|p| p == "..") && !value.ends_with('/');
    if ok {
        return Ok(());
    }
    fail(format!("{label} {} must be a relative path made of letters, digits, `.`, `_`, `-` and `/`, without `..`", crate::pyjson::repr(value)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_matches_known_dates() {
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(1_764_288_000), "2025-11-28T00:00:00Z");
        assert_eq!(iso(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(parse_iso("2000-02-29T00:00:00Z"), Some(951_782_400));
        assert_eq!(parse_iso("2026-11-28"), None);
    }
}
