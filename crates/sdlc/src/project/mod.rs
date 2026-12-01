//! Project-level state: config schema, artifact home, git and JSONL helpers, the Blocked verdict.

use crate::pyjson;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod config;
mod process;
mod time;
pub use config::*;
pub use process::*;
pub use time::*;

pub const CONFIG_NAME: &str = ".sdlc.toml";
pub const DEFAULT_CONFIG: &str = include_str!("../default_config.toml");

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

/// A bytes regex, for the patterns matched over file contents that need not be UTF-8; compile it once in a `LazyLock`.
pub fn bytes_regex(pattern: &str) -> regex::bytes::Regex {
    regex::bytes::Regex::new(pattern).expect("a valid pattern")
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
