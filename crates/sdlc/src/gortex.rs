//! Gortex, the code-intelligence daemon Claude asks code questions: bootstrap installs the pinned release (checked against
//! bin/GORTEX_SHA256SUMS), wires it into Claude Code for the user (`gortex install`, never `gortex init`) and tracks the
//! project from its primary checkout. Every call is a subprocess and nothing here is a gate: a missing or failed step is
//! reported and the stage goes on.

use crate::knowledge::{Presence, Step, Stop};
use crate::project::{self, Ctx, Opts, Res};
use regex::Regex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// The pinned release: `# gortex <version>` then `<sha256>  <asset>` lines, written by `xtask gortex-pin`.
pub const SUMS: &str = "GORTEX_SHA256SUMS";
pub const RELEASES: &str = "https://github.com/zzet/gortex/releases/download";
pub const HOOK_MODES: &[&str] = &["deny", "enrich", "consult-unlock", "nudge"];
const DISABLED: &str = "gortex disabled";
const NO_BINARY: &str = "gortex binary missing";
const WORKTREE_TRACK: &str = "linked worktree: Gortex serves it through its primary checkout; run `sdlc knowledge bootstrap` there";

static VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"gortex v?(\d+\.\d+\.\d+)").expect("valid"));
static PINNED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^# gortex (\d+\.\d+\.\d+)\s*$").expect("valid"));
static HOOK_MODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"gortex hook(?: --mode=([a-z-]+))?").expect("valid"));

pub fn enabled(ctx: &Ctx) -> Res<bool> {
    project::layer_on(ctx, "SDLC_GORTEX", &["gortex", "enabled"])
}

fn conf(ctx: &Ctx) -> Res<Value> {
    Ok(project::get(&project::config(ctx)?, &["gortex"]).cloned().unwrap_or_default())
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
    let out = project::run_cmd(ctx, &[&bin.to_string_lossy(), "version"], Opts::default());
    (out.code == 0).then(|| VERSION.captures(&out.stdout).map(|c| c[1].to_owned())).flatten()
}

fn at_least(have: &str, want: &str) -> bool {
    crate::docs::version_tuple(Some(have)) >= crate::docs::version_tuple(Some(want))
}

/// Every gortex this project can run, PATH first, then the install dir, with the version each reports.
fn candidates(ctx: &Ctx, conf: &Value) -> Vec<(PathBuf, String)> {
    let local = install_dir(ctx, conf).join("gortex");
    let mut found: Vec<PathBuf> = project::which(ctx, "gortex").into_iter().collect();
    if local.is_file() && !found.contains(&local) {
        found.push(local);
    }
    found.into_iter().filter_map(|p| version_of(ctx, &p).map(|v| (p, v))).collect()
}

/// The gortex to run: the only one there is, or of several the first at the pinned version or newer, else the first that
/// runs. Versions are asked for only when there is a choice to make.
pub fn binary(ctx: &Ctx) -> Option<PathBuf> {
    let conf = conf(ctx).ok()?;
    let local = install_dir(ctx, &conf).join("gortex");
    let mut paths: Vec<PathBuf> = project::which(ctx, "gortex").into_iter().collect();
    if local.is_file() && !paths.contains(&local) {
        paths.push(local);
    }
    if paths.len() < 2 {
        return paths.pop();
    }
    let found = candidates(ctx, &conf);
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
    binary(ctx).ok_or_else(|| Stop::Skipped(NO_BINARY.into()))
}

// --- bootstrap step: the binary ---

pub fn binary_present(ctx: &Ctx, _: &Value) -> Step<Presence> {
    guard(ctx)?;
    let Some(asset) = asset() else { return Err(Stop::Skipped("Gortex publishes no release for this platform".into())) };
    let (want, _) = pinned(ctx, &asset)?;
    let found = candidates(ctx, &conf(ctx)?);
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
    let out = project::run_cmd(ctx, &["curl", "-fsSL", "--retry", "2", "-o", &path, url], Opts::default());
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
    let out = project::run_cmd(ctx, &["tar", "-xzf", &tarball.to_string_lossy(), "-C", &dir.to_string_lossy(), "gortex"], Opts::default());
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

pub fn setup_present(ctx: &Ctx, _: &Value) -> Step<Presence> {
    need_binary(ctx)?;
    Ok(match hook_mode(ctx) {
        Some(mode) => Presence::Yes(Some(match deny_note(&mode) {
            Some(note) => format!("Claude Code wired (hook mode {mode}); {note}"),
            None => format!("Claude Code wired (hook mode {mode})"),
        })),
        None => Presence::No,
    })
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
    crate::knowledge::ran(ctx, &argv, || hook_mode(ctx).is_some())?;
    Ok(format!("Claude Code wired (hook mode {mode}): MCP server, hooks, skills, commands and agents"))
}

// --- bootstrap step: tracking ---

/// The checkout Gortex tracks for this project: the primary one, also from a linked worktree.
fn primary_root(ctx: &Ctx) -> PathBuf {
    let root = ctx.root.canonicalize().unwrap_or_else(|_| ctx.root.clone());
    if !ctx.root.join(".git").is_file() {
        return root;
    }
    project::common_dir(&ctx.root).and_then(|d| d.parent().map(Path::to_path_buf)).unwrap_or(root)
}

/// Whether `gortex repos --json` lists the primary checkout.
pub fn tracked(ctx: &Ctx, bin: &Path) -> bool {
    let out = project::run_cmd(ctx, &[&bin.to_string_lossy(), "repos", "--json"], Opts::default());
    let want = primary_root(ctx);
    let repos: Value = serde_json::from_str(&out.stdout).unwrap_or(Value::Null);
    repos.as_array().into_iter().flatten().filter_map(|r| r["path"].as_str()).any(|p| Path::new(p).canonicalize().is_ok_and(|p| p == want))
}

pub fn track_present(ctx: &Ctx, _: &Value) -> Step<Presence> {
    let bin = need_binary(ctx)?;
    if !project::truthy(conf(ctx)?.get("track")) {
        return Err(Stop::Skipped("[gortex] track = false".into()));
    }
    let linked = ctx.root.join(".git").is_file();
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
    crate::knowledge::ran(ctx, &[&bin.to_string_lossy(), "track", &root], || tracked(ctx, &bin))?;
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
        Ok(written.iter().map(|k| format!("{k}={}", crate::pyjson::str_of(&merged[k]))).collect())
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

/// `{"ready": true}` when Claude can ask Gortex about this project, else `{"ready": false, "reason": ...}`; None when off.
pub fn readiness(ctx: &Ctx) -> Option<Value> {
    if !enabled(ctx).unwrap_or(false) {
        return None;
    }
    let reason = match binary(ctx) {
        None => "gortex is not installed: run `sdlc knowledge bootstrap`; until then use Grep and Read".to_owned(),
        Some(bin) if !tracked(ctx, &bin) => "this project is not tracked by Gortex: run `sdlc knowledge bootstrap`; until then use Grep and Read".to_owned(),
        Some(_) => return Some(json!({"ready": true})),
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
