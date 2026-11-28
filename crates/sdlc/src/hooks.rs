//! Deterministic guardrails: `sdlc hook <event>` with the hook JSON on stdin.
//!
//! Events: pre-edit (protected paths, fix lock), pre-bash (asks before a release to a gate-tier environment;
//! `deploy.check` is the gate), post-edit (plan sync, knowledge concepts touched), post-bash (knowledge staleness after a
//! commit), session-start (workflow env merge, then the knowledge bootstrap, check-only unless auto_install). Each handler
//! returns the hook JSON to print, or None to stay silent. The cheap exits the shell used to do run first, in `entry_for`.

use crate::artifacts as a;
use crate::project::{self, Ctx, Res};
use crate::{build, deploy, knowledge, pyjson, workflows};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

pub const EVENTS: &[&str] = &["pre-edit", "pre-bash", "post-edit", "post-bash", "session-start", "post-commit"];
const ADVISORY: &str = "the hook only asks; `deploy.check` is the gate, so run `sdlc deploy check <env>` first";
static HEREDOC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<<-?\s*(?:'(\w+)'|"(\w+)"|(\w+))"#).expect("valid"));
static UNSAFE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^A-Za-z0-9_-]").expect("valid"));

fn decide(decision: &str, reason: &str) -> Value {
    json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": decision, "permissionDecisionReason": reason}})
}

fn deny(reason: &str) -> Value {
    decide("deny", reason)
}

fn context(text: &str, event: &str) -> Value {
    json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": text}})
}

fn tool_input<'a>(payload: &'a Value, key: &str) -> &'a str {
    payload.get("tool_input").and_then(|t| t.get(key)).and_then(Value::as_str).unwrap_or("")
}

/// `os.path.abspath`: absolute, `..` collapsed, symlinks kept.
fn lexical(path: &Path, base: &Path) -> PathBuf {
    let joined = if path.is_absolute() { path.to_path_buf() } else { base.join(path) };
    let mut out = PathBuf::from("/");
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(p) => out.push(p),
            _ => {}
        }
    }
    out
}

/// The edited file's path inside the project, judged by its name (symlinks kept) so a link to an outside file is
/// still the protected in-repo name; None for a path that leaves the project.
pub fn rel_path(payload: &Value, root: &Path) -> Option<String> {
    let raw = tool_input(payload, "file_path");
    if raw.is_empty() {
        return None;
    }
    let (path, base) = (lexical(Path::new(raw), root), lexical(root, root));
    if let Ok(rel) = path.strip_prefix(&base) {
        return Some(rel.to_string_lossy().into_owned());
    }
    let (real, real_base) = (Path::new(raw).canonicalize().ok()?, root.canonicalize().ok()?);
    real.strip_prefix(&real_base).ok().map(|r| r.to_string_lossy().into_owned())
}

fn active_feature(ctx: &Ctx) -> Option<PathBuf> {
    project::feature(ctx, None).ok()
}

pub fn pre_edit(payload: &Value, ctx: &Ctx) -> Res<Option<Value>> {
    let Some(rel) = rel_path(payload, &ctx.root) else { return Ok(None) };
    let conf = project::config(ctx)?;
    if a::matches(&rel, &project::strings(project::get(&conf, &["build", "protected_paths"]))) {
        return Ok(Some(deny(&format!("{rel} is a protected path (.sdlc.toml build.protected_paths); Claude never edits it"))));
    }
    if a::matches(&rel, &project::strings(project::get(&conf, &["build", "test_globs"]))) && active_feature(ctx).is_some_and(|f| f.join(".fix-lock").exists()) {
        return Ok(Some(deny(&format!("{rel} is a test file and the fix lock is on: fix the code, not the test (`build fix off` to release)"))));
    }
    Ok(None)
}

/// Logical command lines: backslash continuations joined, heredoc bodies dropped.
fn command_lines(cmd: &str) -> Vec<String> {
    let joined = cmd.replace("\\\n", " ");
    let mut lines = vec![];
    let mut terminator: Option<String> = None;
    for line in joined.lines() {
        if let Some(t) = &terminator {
            if line.trim() == t {
                terminator = None;
            }
        } else if !line.trim().is_empty() {
            lines.push(line.to_owned());
            if let Some(m) = HEREDOC.captures(line) {
                terminator = m.get(1).or(m.get(2)).or(m.get(3)).map(|x| x.as_str().to_owned());
            }
        }
    }
    lines
}

/// Shell tokens of every command line; quoted prose stays one token, unbalanced quotes fall back to whitespace.
pub fn tokens(text: &str) -> Vec<String> {
    command_lines(text).iter().flat_map(|line| shlex::split(line).unwrap_or_else(|| line.split_whitespace().map(str::to_owned).collect())).collect()
}

/// What in `cmd` looks like a release to a gated environment, or None.
///
/// Always: a token whose basename is `deploy` co-occurs with a token naming a gate-tier environment (the configured names
/// only), also matching the value after `=` and ignoring trailing punctuation. Additionally, when `template` (deploy.command) is
/// configured, its rendering for a gated env appearing as a contiguous token run.
pub fn release_hit(cmd: &str, template: &str, gated: &[String]) -> Option<String> {
    let toks = tokens(cmd);
    if !template.trim().is_empty() {
        for env in gated {
            let want = tokens(&template.replace("{env}", env));
            if !want.is_empty() && toks.windows(want.len()).any(|w| w == want.as_slice()) {
                return Some(want.join(" "));
            }
        }
    }
    let names: Vec<String> = gated.iter().map(|e| e.to_lowercase()).collect();
    let program = toks.iter().find(|t| Path::new(t.as_str()).file_stem().is_some_and(|s| s.to_string_lossy().to_lowercase() == "deploy"))?;
    let env = toks.iter().find(|t| names.contains(&t.rsplit('=').next().unwrap_or("").trim_matches([';', ',', '/']).to_lowercase()))?;
    Some(format!("{program} ... {env}"))
}

pub fn pre_bash(payload: &Value, ctx: &Ctx) -> Res<Option<Value>> {
    let cmd = tool_input(payload, "command");
    if cmd.trim().is_empty() {
        return Ok(None);
    }
    let conf = project::get(&project::config(ctx)?, &["deploy"]).cloned().unwrap_or_default();
    let hit = release_hit(cmd, project::s(&conf, &["command"]), &deploy::gated(&conf));
    Ok(hit.map(|h| decide("ask", &format!("`{h}` looks like a release to a gated environment; {ADVISORY}"))))
}

/// Whether the feature is past build and test: its plan no longer says which files an edit may touch.
fn ready_to_deploy(feature: &Path) -> Res<bool> {
    Ok(deploy::readiness(feature)?.is_empty())
}

pub fn post_edit(payload: &Value, ctx: &Ctx) -> Res<Option<Value>> {
    let Some(rel) = rel_path(payload, &ctx.root) else { return Ok(None) };
    if build::is_sdlc_owned(&rel) {
        return Ok(None);
    }
    let Some(feature) = active_feature(ctx) else { return Ok(None) };
    let mut notes: Vec<(String, String)> = vec![];
    let planned = build::planned_files(&feature)?;
    if !planned.is_empty() && !planned.contains(&rel) && !ready_to_deploy(&feature)? {
        let name = feature.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        notes.push(("plan".into(), format!("{rel} is not listed in {name}/plan.md 'Files that change'; update plan.md in the same commit")));
    }
    let concepts = knowledge::concepts_for(ctx, &rel)?;
    if !concepts.is_empty() {
        let text = format!("knowledge concepts describing this file (regenerated on commit): {}", concepts.join(", "));
        notes.push((format!("concepts:{text}"), text));
    }
    let notes = unsaid(&ctx.root, payload.get("session_id").and_then(Value::as_str), &rel, notes);
    Ok((!notes.is_empty()).then(|| context(&notes.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n"), "PostToolUse")))
}

/// The per-worktree git dir, read from `.git` without spawning git (this runs on every edit).
pub fn git_dir(root: &Path) -> Option<PathBuf> {
    let dot = root.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let line = text.trim().strip_prefix("gitdir:")?;
    root.join(line.trim()).canonicalize().ok()
}

/// The git dir shared by every worktree of the repository checked out at `root`.
fn common_dir(root: &Path) -> Option<PathBuf> {
    let base = git_dir(root)?;
    let link = base.join("commondir");
    let dir = std::fs::read_to_string(&link).map_or_else(|_| base.clone(), |t| base.join(t.trim()));
    dir.canonicalize().ok()
}

/// The worktree of this repository that holds the edited file, else `root`: an edit is judged by the plan and the
/// repo-relative path of the worktree the file is in, not by the session's.
pub fn checkout(payload: &Value, root: &Path) -> PathBuf {
    let raw = tool_input(payload, "file_path");
    if raw.is_empty() {
        return root.to_path_buf();
    }
    let path = lexical(Path::new(raw), root);
    for folder in path.ancestors().skip(1) {
        if folder.join(".git").exists() {
            return if common_dir(folder) == common_dir(root) { folder.to_path_buf() } else { root.to_path_buf() };
        }
    }
    root.to_path_buf()
}

/// The notes not yet said for `rel` this session, recorded as said; everything when there is no session or state.
/// The state lives in the git dir, not the SDLC home, so a checkpoint never commits it.
fn unsaid(root: &Path, session: Option<&str>, rel: &str, notes: Vec<(String, String)>) -> Vec<(String, String)> {
    let (Some(session), false) = (session.filter(|s| !s.is_empty()), notes.is_empty()) else { return notes };
    let Some(base) = git_dir(root) else { return notes };
    let path = base.join("sdlc").join(format!("hook-notes-{}.json", UNSAFE.replace_all(session, "_")));
    let said: Option<Map<String, Value>> = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<Value>(&text).ok().and_then(|v| v.as_object().cloned()),
        Err(_) => Some(Map::new()),
    };
    let Some(mut said) = said else { return notes };
    let known: std::collections::BTreeSet<String> =
        said.get(rel).and_then(Value::as_array).into_iter().flatten().filter_map(|k| k.as_str().map(str::to_owned)).collect();
    let fresh: Vec<(String, String)> = notes.into_iter().filter(|(k, _)| !known.contains(k)).collect();
    if !fresh.is_empty() {
        let mut all = known;
        all.extend(fresh.iter().map(|(k, _)| k.clone()));
        said.insert(rel.to_owned(), json!(all));
        let _ = project::write_json(&path, &Value::Object(said));
    }
    fresh
}

pub fn is_commit(cmd: &str) -> bool {
    let toks = tokens(cmd);
    toks.iter().position(|t| t == "git").is_some_and(|i| toks[i + 1..].iter().any(|t| t == "commit"))
}

/// After a commit: say when an index has fallen further behind than the configured tolerance.
pub fn post_bash(payload: &Value, ctx: &Ctx) -> Res<Option<Value>> {
    if !is_commit(tool_input(payload, "command")) || !knowledge::enabled(ctx)? {
        return Ok(None);
    }
    let v = knowledge::status(ctx)?;
    let reasons: Vec<&str> = v.get("reasons").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
    if v.get("ok").is_none_or(|ok| *ok == true) || reasons.is_empty() {
        return Ok(None);
    }
    Ok(Some(context(&format!("knowledge: {} (the post-commit hook may still be running; check `sdlc knowledge status`)", reasons.join("; ")), "PostToolUse")))
}

/// Session report: the workflow env merge, then the knowledge bootstrap (check-only unless [knowledge] auto_install).
pub fn session_start(_payload: &Value, ctx: &Ctx) -> Res<Option<Value>> {
    let notes: Vec<String> = [workflow_note(ctx), knowledge::session_note(ctx)?].into_iter().flatten().collect();
    Ok((!notes.is_empty()).then(|| context(&notes.join(" "), "SessionStart")))
}

fn workflow_note(ctx: &Ctx) -> Option<String> {
    let v = project::attempt(|| workflows::env(ctx));
    if v["ok"] != true {
        return Some(format!("sdlc workflows: {}.", v["reason"].as_str().unwrap_or("")));
    }
    let written: Vec<&str> = v["written"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    (!written.is_empty())
        .then(|| format!("sdlc workflows: set {} in {}; {}.", written.join(", "), v["settings"].as_str().unwrap_or(""), v["next"].as_str().unwrap_or("")))
}

fn handle(event: &str, payload: &Value, ctx: &Ctx) -> Res<Option<Value>> {
    match event {
        "pre-edit" => pre_edit(payload, ctx),
        "pre-bash" => pre_bash(payload, ctx),
        "post-edit" => post_edit(payload, ctx),
        "post-bash" => post_bash(payload, ctx),
        "session-start" => session_start(payload, ctx),
        "post-commit" => knowledge::post_commit(ctx).map(|_| None),
        _ => Ok(None),
    }
}

/// The hook for `event` on a parsed payload: the root is the payload's cwd, else CLAUDE_PROJECT_DIR, else the process cwd,
/// moved to the worktree holding the edited file. A config or state problem is context; a pre-tool hook never denies on it.
pub fn run(event: &str, input: &str, ctx: &Ctx) -> Option<String> {
    let payload: Value = if event == "post-commit" { json!({}) } else { serde_json::from_str(input).ok()? };
    let root = payload
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| ctx.env.nonempty("CLAUDE_PROJECT_DIR").map(PathBuf::from))
        .unwrap_or_else(|| ctx.root.clone());
    let here = Ctx::new(checkout(&payload, &root), ctx.env.clone());
    let out = match handle(event, &payload, &here) {
        Ok(out) => out,
        Err(_) if event.starts_with("pre-") => None,
        Err(b) => Some(context(
            &format!("sdlc hook {event}: {}", b.verdict["reason"].as_str().unwrap_or("")),
            if event == "session-start" { "SessionStart" } else { "PostToolUse" },
        )),
    };
    out.map(|v| pyjson::dumps(&v))
}

/// The cheap exits first (no .sdlc.toml; pre-bash with no `deploy` in the input and no configured release command;
/// post-bash without `commit`), then the hook.
pub fn entry_for(event: &str, input: &str, ctx: &Ctx) -> Option<String> {
    let project_dir = ctx.env.nonempty("CLAUDE_PROJECT_DIR").map_or_else(|| ctx.root.clone(), PathBuf::from);
    if !project_dir.join(project::CONFIG_NAME).exists() {
        return None;
    }
    match event {
        "pre-bash" if !input.to_lowercase().contains("deploy") => {
            let probe = Ctx::new(&project_dir, ctx.env.clone());
            let configured = project::config(&probe).map_or(true, |c| !project::s(&c, &["deploy", "command"]).trim().is_empty());
            if !configured {
                return None;
            }
        }
        "post-bash" if !input.contains("commit") => return None,
        _ => {}
    }
    run(event, input, ctx)
}

/// `sdlc hook <event>`: read stdin, print the hook JSON (if any), exit 0.
pub fn entry(event: &str) -> i32 {
    use std::io::Read;
    if !EVENTS.contains(&event) {
        eprintln!("sdlc hook: unknown event {event:?}; one of {}", EVENTS.join(", "));
        return 2;
    }
    let mut input = String::new();
    if event != "post-commit" {
        let _ = std::io::stdin().read_to_string(&mut input);
    }
    let ctx = Ctx::new(std::env::current_dir().unwrap_or_default(), project::Env::process());
    if let Some(out) = entry_for(event, &input, &ctx) {
        println!("{out}");
    }
    0
}
