//! Gortex, the code-intelligence daemon Claude asks code questions: bootstrap installs the pinned release (checked against
//! bin/GORTEX_SHA256SUMS), wires it into Claude Code for the user (`gortex install`, never `gortex init`) and tracks the
//! project from its primary checkout. Every call is a subprocess and nothing here is a gate: a missing or failed step is
//! reported and the stage goes on.

use crate::project::{self, Ctx, Opts, Res};
use crate::step::{Presence, Step, Stop};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

mod facts;
pub use facts::*;

/// The pinned release: `# gortex <version>` then `<sha256>  <asset>` lines, written by `xtask gortex-pin`.
pub const SUMS: &str = "GORTEX_SHA256SUMS";
pub const RELEASES: &str = "https://github.com/zzet/gortex/releases/download";
pub const HOOK_MODES: &[&str] = &["deny", "enrich", "consult-unlock", "nudge"];
const DISABLED: &str = "gortex disabled";
/// curl's `--max-time` for the release download, inside the call's LONG_TIMEOUT.
const CURL_MAX_TIME: &str = "280";
const NO_BINARY: &str = "gortex binary missing";
const WORKTREE_TRACK: &str = "linked worktree: Gortex serves it through its primary checkout; run `sdlc knowledge bootstrap` there";

static VERSION: LazyLock<Regex> = LazyLock::new(|| project::regex(r"gortex v?(\d+\.\d+\.\d+)"));
static PINNED: LazyLock<Regex> = LazyLock::new(|| project::regex(r"(?m)^# gortex (\d+\.\d+\.\d+)\s*$"));
static HOOK_MODE: LazyLock<Regex> = LazyLock::new(|| project::regex(r"gortex hook(?: --mode=([a-z-]+))?"));

/// Seconds a Gortex probe (version, repos, daemon status) may take before Gortex counts as not ready.
const PROBE_SECS: u64 = 10;

/// Options for a probe: PROBE_SECS, or `SDLC_PROBE_TIMEOUT` seconds.
fn probe() -> Opts<'static> {
    Opts { timeout: Some(std::time::Duration::from_secs(PROBE_SECS)), ..Opts::default() }
}

fn probe_for(ctx: &Ctx) -> Opts<'static> {
    match ctx.env.get("SDLC_PROBE_TIMEOUT").and_then(|s| s.parse::<f64>().ok()).filter(|s| *s > 0.0) {
        Some(secs) => Opts { timeout: Some(std::time::Duration::from_secs_f64(secs)), ..Opts::default() },
        None => probe(),
    }
}

/// Gortex binaries that timed out in this process: asked nothing more, so a hung Gortex costs a stage entry one probe.
static HUNG: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);

/// Whether `bin` timed out earlier in this process.
pub fn hung(bin: &Path) -> bool {
    HUNG.lock().is_ok_and(|h| h.contains(bin))
}

fn hung_reason(bin: &Path) -> String {
    format!("{} did not answer in time earlier in this run", bin.display())
}

/// The read-only questions whose answers one sdlc call shares (see `remember`).
const PROBES: &[&[&str]] = &[&["version"], &["repos", "--json"], &["daemon", "status"]];

/// A probe's answer is keyed by the binary's path, mtime and size (a reinstall asks again) and the probe.
type ProbeKey = (PathBuf, Option<std::time::SystemTime>, u64, String);

thread_local! {
    /// Probe answers of the current call on this thread; None outside a `remember` scope.
    static MEMO: std::cell::RefCell<Option<std::collections::HashMap<ProbeKey, project::Output>>> = const { std::cell::RefCell::new(None) };
}

/// While alive, the Gortex probes (version, repos, daemon status) are asked once and their answers shared: one stage entry
/// asks for facts, readiness and the bootstrap check, which would otherwise probe each two or three times. `cli::main` and
/// the hooks hold one for the whole call, so in the binary it lasts the process; a nested scope reuses the outer one.
pub struct Remembered {
    outer: bool,
}

pub fn remember() -> Remembered {
    let outer = MEMO.with(|m| {
        let mut m = m.borrow_mut();
        let outer = m.is_some();
        if !outer {
            *m = Some(std::collections::HashMap::new());
        }
        outer
    });
    Remembered { outer }
}

impl Drop for Remembered {
    fn drop(&mut self) {
        if !self.outer {
            MEMO.with(|m| *m.borrow_mut() = None);
        }
    }
}

fn probe_key(bin: &Path, args: &[&str]) -> Option<ProbeKey> {
    if !PROBES.contains(&args) {
        return None;
    }
    let meta = std::fs::metadata(bin).ok();
    Some((bin.to_path_buf(), meta.as_ref().and_then(|m| m.modified().ok()), meta.map_or(0, |m| m.len()), args.join(" ")))
}

/// Drop the remembered answers for `bin`: a step that changed Gortex's state (track, install) checks it afresh.
fn forget(bin: &Path) {
    MEMO.with(|m| {
        if let Some(memo) = m.borrow_mut().as_mut() {
            memo.retain(|(path, ..), _| path != bin);
        }
    });
}

/// `gortex <args>` bounded by `opts`; a time-out marks the binary hung and a hung binary is not run again. A probe is
/// answered from the current call's memo when it was asked already.
fn call(ctx: &Ctx, bin: &Path, args: &[&str], opts: Opts) -> project::Output {
    if hung(bin) {
        return project::Output { code: 124, stdout: String::new(), stderr: hung_reason(bin) };
    }
    let key = probe_key(bin, args);
    if let Some(hit) = key.as_ref().and_then(|k| MEMO.with(|m| m.borrow().as_ref().and_then(|memo| memo.get(k).cloned()))) {
        return hit;
    }
    let bin_s = bin.to_string_lossy();
    let argv: Vec<&str> = [&[bin_s.as_ref()][..], args].concat();
    let out = project::run_cmd(ctx, &argv, opts);
    if out.code == 124 && out.stderr.starts_with("timed out after") {
        if let Ok(mut h) = HUNG.lock() {
            h.insert(bin.to_path_buf());
        }
    }
    if let Some(key) = key {
        MEMO.with(|m| {
            if let Some(memo) = m.borrow_mut().as_mut() {
                memo.insert(key, out.clone());
            }
        });
    }
    out
}

pub fn enabled(ctx: &Ctx) -> Res<bool> {
    project::layer_on(ctx, "SDLC_GORTEX", &["gortex", "enabled"])
}

fn conf(ctx: &Ctx) -> Res<Value> {
    Ok(project::get(&*project::config(ctx)?, &["gortex"]).cloned().unwrap_or_default())
}

/// The release asset for this host, `gortex_<os>_<arch>.tar.gz`; None where Gortex ships no tarball.
pub fn asset() -> Option<String> {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "linux" => "linux",
        _ => return None,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        _ => return None,
    };
    Some(format!("gortex_{os}_{arch}.tar.gz"))
}

/// The pinned version and this host's checksum from the plugin's bin/GORTEX_SHA256SUMS.
fn pinned(ctx: &Ctx, asset: &str) -> Step<(String, String)> {
    let path = ctx.plugin_root().join("bin").join(SUMS);
    let text = std::fs::read_to_string(&path).map_err(|e| Stop::Failed(format!("cannot read {}: {e}", path.display())))?;
    let version =
        PINNED.captures(&text).map(|c| c[1].to_owned()).ok_or_else(|| Stop::Failed(format!("{} names no `# gortex <version>` line", path.display())))?;
    let sha = text
        .lines()
        .find_map(|l| l.strip_suffix(&format!("  {asset}")).map(str::to_owned))
        .ok_or_else(|| Stop::Failed(format!("{} has no checksum for {asset}", path.display())))?;
    Ok((version, sha))
}

fn install_dir(ctx: &Ctx, conf: &Value) -> PathBuf {
    let dir = conf.get("install_dir").and_then(Value::as_str).unwrap_or("~/.local/bin");
    dir.strip_prefix("~/").map_or_else(|| PathBuf::from(dir), |rest| ctx.home_dir().join(rest))
}

/// The version a gortex binary reports, e.g. "0.64.11".
fn version_of(ctx: &Ctx, bin: &Path) -> Option<String> {
    let out = call(ctx, bin, &["version"], probe_for(ctx));
    (out.code == 0).then(|| VERSION.captures(&out.stdout).map(|c| c[1].to_owned())).flatten()
}

fn at_least(have: &str, want: &str) -> bool {
    crate::docs::version_tuple(Some(have)) >= crate::docs::version_tuple(Some(want))
}

/// Every gortex this project can find, PATH first, then the install dir.
fn paths(ctx: &Ctx, conf: &Value) -> Vec<PathBuf> {
    let local = install_dir(ctx, conf).join("gortex");
    let mut found: Vec<PathBuf> = project::which(ctx, "gortex").into_iter().collect();
    if local.is_file() && !found.contains(&local) {
        found.push(local);
    }
    found
}

/// Of `paths`, every gortex that runs, in order, with the version each reports.
fn candidates(ctx: &Ctx, paths: &[PathBuf]) -> Vec<(PathBuf, String)> {
    paths.iter().filter_map(|p| version_of(ctx, p).map(|v| (p.clone(), v))).collect()
}

/// The gortex to run: the only one there is, or of several the first at the pinned version or newer, else the first that
/// runs. Versions are asked for only when there is a choice to make.
pub fn binary(ctx: &Ctx) -> Option<PathBuf> {
    let conf = conf(ctx).ok()?;
    let mut paths = paths(ctx, &conf);
    if paths.len() < 2 {
        return paths.pop();
    }
    let found = candidates(ctx, &paths);
    let want = asset().and_then(|a| pinned(ctx, &a).ok()).map(|(v, _)| v);
    found.iter().find(|(_, v)| want.as_deref().is_none_or(|w| at_least(v, w))).or(found.first()).map(|(p, _)| p.clone())
}

fn guard(ctx: &Ctx) -> Step<()> {
    if !enabled(ctx)? {
        return Err(Stop::Skipped(DISABLED.into()));
    }
    Ok(())
}

fn need_binary(ctx: &Ctx) -> Step<PathBuf> {
    guard(ctx)?;
    let bin = binary(ctx).ok_or_else(|| Stop::Skipped(NO_BINARY.into()))?;
    if hung(&bin) {
        return Err(Stop::Failed(hung_reason(&bin)));
    }
    Ok(bin)
}

// --- bootstrap step: the binary ---

pub fn binary_present(ctx: &Ctx, _: &Value) -> Step<Presence> {
    guard(ctx)?;
    let Some(asset) = asset() else { return Err(Stop::Skipped("Gortex publishes no release for this platform".into())) };
    let (want, _) = pinned(ctx, &asset)?;
    let conf = conf(ctx)?;
    let paths = paths(ctx, &conf);
    let found = candidates(ctx, &paths);
    if found.is_empty()
        && let Some(stuck) = paths.iter().find(|p| hung(p))
    {
        return Err(Stop::Failed(format!("{}; not reinstalling it", hung_reason(stuck))));
    }
    if let Some((path, v)) = found.iter().find(|(_, v)| at_least(v, &want)) {
        return Ok(Presence::Yes(Some(format!("gortex {v} at {}", path.display()))));
    }
    Ok(match found.first() {
        Some((path, v)) => Presence::Stale(format!("gortex {v} at {} is older than the pinned {want}", path.display())),
        None => Presence::No,
    })
}

/// Download the pinned tarball, install its `gortex` only when the checksum matches, and say what PATH finds afterwards.
pub fn install_binary(ctx: &Ctx, _: &Value) -> Step<String> {
    guard(ctx)?;
    let Some(asset) = asset() else { return Err(Stop::Skipped("Gortex publishes no release for this platform".into())) };
    let (version, sha) = pinned(ctx, &asset)?;
    let dir = install_dir(ctx, &conf(ctx)?);
    project::make_dir(&dir)?;
    let download = dir.join(format!(".{asset}.download"));
    let url = format!("{RELEASES}/v{version}/{asset}");
    let fetched = fetch_and_check(ctx, &url, &download, &sha).and_then(|()| extract(ctx, &download, &dir));
    let _ = std::fs::remove_file(&download);
    fetched?;
    let installed = dir.join("gortex");
    forget(&installed);
    let got = version_of(ctx, &installed).ok_or_else(|| Stop::Failed(format!("{} does not run", installed.display())))?;
    let mut detail = format!("gortex {got} installed to {}", installed.display());
    match project::which(ctx, "gortex") {
        None => detail.push_str(&format!("; {} is not on PATH, sdlc and Claude Code use the full path", dir.display())),
        Some(first) if first != installed => {
            let theirs = version_of(ctx, &first).unwrap_or_else(|| "unknown".into());
            detail.push_str(&format!("; PATH finds {} ({theirs}) first", first.display()));
        }
        Some(_) => {}
    }
    Ok(detail)
}

fn fetch_and_check(ctx: &Ctx, url: &str, to: &Path, sha: &str) -> Step<()> {
    let path = to.to_string_lossy();
    let out = project::run_cmd(ctx, &["curl", "-fsSL", "--retry", "2", "--max-time", CURL_MAX_TIME, "-o", &path, url], Opts::long());
    if out.code != 0 {
        return Err(Stop::Failed(format!("download of {url} failed: {}", project::tail(out.stderr.trim(), 200))));
    }
    let bytes = std::fs::read(to).map_err(|e| Stop::Failed(format!("cannot read {path}: {e}")))?;
    let got = crate::docs::sha256(&bytes);
    if got != sha {
        return Err(Stop::Failed(format!("checksum mismatch for {url}: got {got}, GORTEX_SHA256SUMS pins {sha}; nothing installed")));
    }
    Ok(())
}

fn extract(ctx: &Ctx, tarball: &Path, dir: &Path) -> Step<()> {
    let out = project::run_cmd(ctx, &["tar", "-xzf", &tarball.to_string_lossy(), "-C", &dir.to_string_lossy(), "gortex"], Opts::long());
    if out.code != 0 {
        return Err(Stop::Failed(format!("cannot unpack {}: {}", tarball.display(), project::tail(out.stderr.trim(), 200))));
    }
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir.join("gortex"), std::fs::Permissions::from_mode(0o755)).map_err(|e| Stop::Failed(format!("cannot chmod gortex: {e}")))
}

// --- bootstrap step: Claude Code wiring ---

/// The hook posture of the Gortex hooks in Claude Code's user settings; None when there are none.
pub fn hook_mode(ctx: &Ctx) -> Option<String> {
    let text = std::fs::read_to_string(ctx.claude_dir().join("settings.json")).ok()?;
    HOOK_MODE.captures(&text).map(|c| c.get(1).map_or("deny", |m| m.as_str()).to_owned())
}

fn deny_note(mode: &str) -> Option<String> {
    (mode == "deny").then(|| {
        "Gortex hooks run in deny mode, which blocks the sdlc reviewer and verifier from reading source until the session queries Gortex: rerun `gortex install --hook-mode consult-unlock`".to_owned()
    })
}

/// Project settings files that can register Gortex hooks for this project, relative to the root.
const PROJECT_SETTINGS: &[&str] = &[".claude/settings.json", ".claude/settings.local.json"];

/// Where Gortex hooks are registered for this project, user-level first, with each one's mode.
fn hook_sources(ctx: &Ctx) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = hook_mode(ctx).map(|m| (ctx.claude_dir().join("settings.json").display().to_string(), m)).into_iter().collect();
    for rel in PROJECT_SETTINGS {
        if let Some(c) = std::fs::read_to_string(ctx.root.join(rel)).ok().as_deref().and_then(|t| HOOK_MODE.captures(t)) {
            out.push(((*rel).to_owned(), c.get(1).map_or("deny", |m| m.as_str()).to_owned()));
        }
    }
    out
}

/// Whether Claude Code has Gortex hooks for this project, user-level or in the project's settings.
pub fn wired(ctx: &Ctx) -> bool {
    !hook_sources(ctx).is_empty()
}

/// Present when Gortex hooks are registered anywhere Claude Code reads them for this project, so they are never
/// registered twice.
pub fn setup_present(ctx: &Ctx, _: &Value) -> Step<Presence> {
    need_binary(ctx)?;
    let Some((source, mode)) = hook_sources(ctx).into_iter().next() else { return Ok(Presence::No) };
    let place = if source.starts_with(".claude/") { format!(" in {source}") } else { String::new() };
    Ok(Presence::Yes(Some(match deny_note(&mode) {
        Some(note) => format!("Claude Code wired{place} (hook mode {mode}); {note}"),
        None => format!("Claude Code wired{place} (hook mode {mode})"),
    })))
}

/// `gortex install` for Claude Code only, user-level: MCP server, hooks, skills, commands, agents and a started daemon.
pub fn install_setup(ctx: &Ctx, _: &Value) -> Step<String> {
    let bin = need_binary(ctx)?;
    let mode = conf(ctx)?.get("hook_mode").and_then(Value::as_str).unwrap_or("consult-unlock").to_owned();
    if !HOOK_MODES.contains(&mode.as_str()) {
        return Err(Stop::Failed(format!("[gortex] hook_mode {mode:?} is not one of {}", HOOK_MODES.join(", "))));
    }
    let claude = ctx.claude_dir().to_string_lossy().into_owned();
    let argv = [
        bin.to_string_lossy().as_ref(),
        "install",
        "--yes",
        "--agents",
        "claude-code",
        "--hook-mode",
        &mode,
        "--no-claude-md",
        "--no-telemetry",
        "--start",
        "--claude-config-dir",
        &claude,
    ]
    .map(str::to_owned);
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    crate::step::ran(ctx, &argv, || {
        forget(&bin);
        hook_mode(ctx).is_some()
    })?;
    Ok(format!("Claude Code wired (hook mode {mode}): MCP server, hooks, skills, commands and agents"))
}

// --- bootstrap step: tracking ---

/// The checkout Gortex tracks for this project: the primary one, also from a linked worktree.
fn primary_root(ctx: &Ctx) -> PathBuf {
    let root = ctx.root.canonicalize().unwrap_or_else(|_| ctx.root.clone());
    if !project::is_linked_worktree(&ctx.root) {
        return root;
    }
    project::common_dir(&ctx.root).and_then(|d| d.parent().map(Path::to_path_buf)).unwrap_or(root)
}

/// The `gortex repos --json` entry for the primary checkout, when Gortex tracks it.
fn repo_entry(ctx: &Ctx, bin: &Path) -> Option<Value> {
    let out = call(ctx, bin, &["repos", "--json"], probe_for(ctx));
    let want = primary_root(ctx);
    let repos: Value = serde_json::from_str(&out.stdout).ok()?;
    repos.as_array()?.iter().find(|r| r["path"].as_str().is_some_and(|p| Path::new(p).canonicalize().is_ok_and(|p| p == want))).cloned()
}

/// Whether `gortex repos --json` lists the primary checkout.
pub fn tracked(ctx: &Ctx, bin: &Path) -> bool {
    repo_entry(ctx, bin).is_some()
}

pub fn track_present(ctx: &Ctx, _: &Value) -> Step<Presence> {
    let bin = need_binary(ctx)?;
    if !project::truthy(conf(ctx)?.get("track")) {
        return Err(Stop::Skipped("[gortex] track = false".into()));
    }
    let linked = project::is_linked_worktree(&ctx.root);
    Ok(match (tracked(ctx, &bin), linked) {
        (true, true) => Presence::Yes(Some(format!("tracked through the primary checkout {}", primary_root(ctx).display()))),
        (true, false) => Presence::Yes(None),
        (false, true) => return Err(Stop::Skipped(WORKTREE_TRACK.into())),
        (false, false) => Presence::No,
    })
}

pub fn install_track(ctx: &Ctx, _: &Value) -> Step<String> {
    let bin = need_binary(ctx)?;
    let root = primary_root(ctx).to_string_lossy().into_owned();
    crate::step::ran(ctx, &[&bin.to_string_lossy(), "track", &root], || {
        forget(&bin);
        tracked(ctx, &bin)
    })?;
    Ok(format!("tracked {root}"))
}

// --- session start: skills that compete with Gortex ---

pub const SKILL_STATES: &[&str] = &["on", "name-only", "user-invocable-only", "off"];

/// Merge `[gortex.skill_overrides]` into the local settings' `skillOverrides`, never over a value the user set; the session
/// note, or None when nothing was written or Gortex is off.
pub fn skill_note(ctx: &Ctx) -> Option<String> {
    let outcome = (|| -> Res<Vec<String>> {
        if !enabled(ctx)? || !ctx.root.join(project::CONFIG_NAME).exists() {
            return Ok(vec![]);
        }
        let wanted: Vec<(String, Value)> =
            conf(ctx)?.get("skill_overrides").and_then(Value::as_object).into_iter().flatten().map(|(k, v)| (k.clone(), v.clone())).collect();
        if let Some((name, state)) = wanted.iter().find(|(_, v)| !v.as_str().is_some_and(|s| SKILL_STATES.contains(&s))) {
            return project::fail(format!("[gortex.skill_overrides] {name} = {state} is not one of {}", SKILL_STATES.join(", ")));
        }
        let (merged, written, _) = crate::workflows::merge_settings(ctx, "skillOverrides", &wanted)?;
        Ok(written.iter().map(|k| format!("{k}={}", crate::pyjson::scalar_text(&merged[k]))).collect())
    })();
    match outcome {
        Ok(written) if written.is_empty() => None,
        Ok(written) => Some(format!(
            "sdlc gortex: set skillOverrides {} in {} so Claude asks Gortex for code questions (a skill set to user-invocable-only still runs when you type it).",
            written.join(", "),
            crate::workflows::SETTINGS
        )),
        Err(b) => Some(format!("sdlc gortex: {}.", b.verdict["reason"].as_str().unwrap_or(""))),
    }
}

// --- what the stages and `knowledge status` report ---

/// Why the Gortex daemon cannot answer (`gortex daemon status` failed or timed out); None when it answers.
fn daemon_problem(ctx: &Ctx, bin: &Path) -> Option<String> {
    let out = call(ctx, bin, &["daemon", "status"], probe_for(ctx));
    (out.code != 0).then(|| {
        let why = out.said();
        format!("`gortex daemon status` failed: {}", project::tail(why, 120))
    })
}

/// The command that wires Gortex into Claude Code for this project, for the user to run in a terminal.
pub fn install_command(ctx: &Ctx) -> String {
    let bin = ctx.plugin_root().join("bin").join("sdlc");
    format!("cd {} && {} knowledge bootstrap --install", project::shell_quote(&ctx.root.to_string_lossy()), project::shell_quote(&bin.to_string_lossy()))
}

/// `{"ready": true}` when this session can ask Gortex about this project: the binary is there, the daemon answers, the
/// project is tracked and Gortex was wired into Claude Code before this session started (its MCP tools and hooks load
/// only at session start). Else `{"ready": false, "reason": ...}`; None when off. A probe that hangs counts as not ready.
pub fn readiness(ctx: &Ctx) -> Option<Value> {
    if !enabled(ctx).unwrap_or(false) {
        return None;
    }
    const FALLBACK: &str = "until then use Grep and Read";
    let reason = match binary(ctx) {
        None => format!("gortex is not installed: run `sdlc knowledge bootstrap`; {FALLBACK}"),
        Some(bin) => match daemon_problem(ctx, &bin) {
            Some(why) => format!("the Gortex daemon is not answering ({why}): run `gortex daemon start`; {FALLBACK}"),
            None if !tracked(ctx, &bin) => format!("this project is not tracked by Gortex: run `sdlc knowledge bootstrap`; {FALLBACK}"),
            None if !wired(ctx) => {
                format!("Gortex is not wired into Claude Code: run `{}` in a terminal, then restart Claude Code; {FALLBACK}", install_command(ctx))
            }
            None if project::session(ctx).is_some_and(|s| s.get("gortex_wired") == Some(&Value::Bool(false))) => {
                format!("Gortex was wired into Claude Code after this session started, so its tools are not loaded: restart Claude Code; {FALLBACK}")
            }
            None => return Some(json!({"ready": true})),
        },
    };
    Some(json!({"ready": false, "reason": reason}))
}

/// The `gortex` object of `knowledge status` and the notes that go with it.
pub fn status(ctx: &Ctx) -> Res<Option<(Value, Vec<String>)>> {
    if !enabled(ctx)? {
        return Ok(None);
    }
    let bin = binary(ctx);
    let pin = asset().and_then(|a| pinned(ctx, &a).ok()).map(|(v, _)| v);
    let mode = hook_mode(ctx);
    let mut notes: Vec<String> = mode.as_deref().and_then(deny_note).into_iter().collect();
    if committable_project_hooks(ctx) {
        notes.push(".claude/settings.local.json holds Gortex hooks and git does not ignore it: the next checkpoint would commit them and they fire beside the user-level ones; rerun `gortex init --no-hooks` or ignore the file".into());
    }
    let state = json!({
        "installed": bin.is_some(),
        "version": bin.as_deref().and_then(|b| version_of(ctx, b)),
        "pinned": pin,
        "hook_mode": mode,
        "tracked": bin.as_deref().is_some_and(|b| tracked(ctx, b)),
    });
    Ok(Some((state, notes)))
}

fn committable_project_hooks(ctx: &Ctx) -> bool {
    let rel = ".claude/settings.local.json";
    std::fs::read_to_string(ctx.root.join(rel)).is_ok_and(|t| HOOK_MODE.is_match(&t)) && project::run_git(ctx, &["check-ignore", "-q", rel]).code != 0
}
