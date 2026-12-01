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

mod bash;
pub use bash::*;

pub const EVENTS: &[&str] = &["pre-edit", "pre-bash", "post-edit", "post-bash", "session-start", "post-commit"];
const ADVISORY: &str = "the hook only asks; `deploy.check` is the gate, so run `sdlc deploy check <env>` first";
static HEREDOC: LazyLock<Regex> = LazyLock::new(|| project::regex(r#"<<-?\s*(?:'(\w+)'|"(\w+)"|(\w+))"#));
static UNSAFE: LazyLock<Regex> = LazyLock::new(|| project::regex(r"[^A-Za-z0-9_-]"));
/// `>`, `>>`, `2>`, `&>`, `>|`: the operator, with the target either attached (captured) or in the next token; an operator
/// attached to a preceding word is split off first (`detach_redirects`).
static REDIRECT: LazyLock<Regex> = LazyLock::new(|| project::regex(r"^(?:\d+|&)?>[>|]?(.*)$"));
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| project::regex(r"^[A-Za-z_][A-Za-z0-9_]*="));
const APPROVAL: &str =
    "`sdlc build accept` is the user's one approval of intent.md, spec.md and plan.md; only the user may give it, so confirm they approved the plan";
/// Substrings a Bash command must contain before pre-bash parses it: a release, a write, or the approval.
/// A command that names a binary-owned or pinned file (build::BINARY_OWNED, build::PINNED) is parsed too.
const BASH_TRIGGERS: &[&str] = &["deploy", ">", "sed", "tee", "cp", "mv", "rm", "unlink", "truncate", "git", "sdlc", "claude_plugin_root", "eval"];

/// A PreToolUse permission decision: refuse the tool call, or ask the user first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Permission {
    Deny,
    Ask,
}

fn decide(decision: Permission, reason: &str) -> Value {
    let decision = match decision {
        Permission::Deny => "deny",
        Permission::Ask => "ask",
    };
    json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": decision, "permissionDecisionReason": reason}})
}

fn deny(reason: &str) -> Value {
    decide(Permission::Deny, reason)
}

fn context(text: &str, event: &str) -> Value {
    json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": text}})
}

fn tool_input<'a>(payload: &'a Value, key: &str) -> &'a str {
    project::s(payload, &["tool_input", key])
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
    rel_of(raw_path(payload), root)
}

/// The edited file as the tool names it: `file_path`, or `notebook_path` for NotebookEdit.
fn raw_path(payload: &Value) -> &str {
    let raw = tool_input(payload, "file_path");
    if raw.is_empty() { tool_input(payload, "notebook_path") } else { raw }
}

/// Every name `raw` (absolute, or relative to `base`) has inside the project `root`: as written (symlinks kept), and as
/// resolved (symlinks followed), so a link to a protected file and a protected file reached through a linked directory are
/// both judged. Empty when it leaves the project.
fn rels_of(raw: &str, base: &Path, root: &Path) -> Vec<String> {
    if raw.is_empty() {
        return vec![];
    }
    let path = lexical(Path::new(raw), base);
    let mut out = vec![];
    if let Ok(rel) = path.strip_prefix(lexical(root, root)) {
        out.push(rel.to_string_lossy().into_owned());
    }
    if let (Some(real), Ok(real_base)) = (resolved(&path), root.canonicalize()) {
        if let Ok(rel) = real.strip_prefix(&real_base) {
            let rel = rel.to_string_lossy().into_owned();
            if !out.contains(&rel) {
                out.push(rel);
            }
        }
    }
    out
}

/// `raw` (absolute, or relative to `root`) as a path inside the project; None when it leaves the project.
fn rel_of(raw: &str, root: &Path) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let (path, base) = (lexical(Path::new(raw), root), lexical(root, root));
    if let Ok(rel) = path.strip_prefix(&base) {
        return Some(rel.to_string_lossy().into_owned());
    }
    let (real, real_base) = (resolved(&root.join(raw))?, root.canonicalize().ok()?);
    real.strip_prefix(&real_base).ok().map(|r| r.to_string_lossy().into_owned())
}

/// Python's non-strict `Path.resolve()`: the nearest existing ancestor canonicalized, the missing tail appended as is.
fn resolved(path: &Path) -> Option<PathBuf> {
    let mut tail = vec![];
    let mut at = path;
    loop {
        if let Ok(real) = at.canonicalize() {
            return Some(tail.iter().rev().fold(real, |p, part| p.join(part)));
        }
        tail.push(at.file_name()?);
        at = at.parent()?;
    }
}

/// The feature the last stage action recorded as active, else the most recently modified one.
fn active_feature(ctx: &Ctx) -> Option<PathBuf> {
    project::active(ctx).or_else(|| project::feature(ctx, None).ok())
}

/// The fix lock is on for the active feature; with none recorded, for any feature.
fn fix_locked(ctx: &Ctx) -> bool {
    match project::active(ctx) {
        Some(feature) => feature.join(".fix-lock").exists(),
        None => project::features(ctx).iter().any(|f| f.join(".fix-lock").exists()),
    }
}

/// The config, else the defaults plus a warning: an unreadable .sdlc.toml never switches the built-in guards off.
fn config_or_defaults(ctx: &Ctx) -> (std::sync::Arc<Value>, Option<String>) {
    match project::config(ctx) {
        Ok(conf) => (conf, None),
        Err(b) => (
            std::sync::Arc::new(project::defaults()),
            Some(format!("sdlc: {b}; the built-in guards still apply, but build.protected_paths and test_globs fall back to the defaults until it is fixed")),
        ),
    }
}

/// `(slug, name)` when `rel` is a file directly inside a feature directory of the SDLC home. The home and the name are
/// matched in any letter case (the name comes back lower-cased): on a case-insensitive filesystem `PLAN.md` is plan.md.
fn feature_file(ctx: &Ctx, rel: &str) -> Option<(String, String)> {
    let home = format!("{}/", project::home_rel(ctx)?);
    let rest = rel.get(..home.len()).filter(|head| head.eq_ignore_ascii_case(&home)).map(|_| &rel[home.len()..])?;
    let (slug, name) = rest.split_once('/')?;
    (!slug.is_empty() && !name.is_empty() && !name.contains('/')).then(|| (slug.to_owned(), name.to_ascii_lowercase()))
}

/// Why Claude may not write `rel`: a file only the binary writes, a protected path, or a test file under the fix lock.
fn guard(ctx: &Ctx, conf: &Value, rel: &str) -> Option<String> {
    if feature_file(ctx, rel).is_some_and(|(_, name)| build::BINARY_OWNED.contains(&name.as_str())) {
        return Some(format!("{rel} is written only by the sdlc binary; run the sdlc command that produces it instead of writing it"));
    }
    if a::matches(rel, &project::strings(project::get(conf, &["build", "protected_paths"]))) {
        return Some(format!("{rel} is a protected path (.sdlc.toml build.protected_paths); Claude never edits it"));
    }
    if a::matches(rel, &project::strings(project::get(conf, &["build", "test_globs"]))) && fix_locked(ctx) {
        return Some(format!("{rel} is a test file and the fix lock is on: fix the code, not the test (`build fix off` to release)"));
    }
    None
}

/// `text` with one Edit (`old_string` -> `new_string`, all occurrences with `replace_all`) applied.
fn apply_edit(text: &str, edit: &Value) -> String {
    let (old, new) = (project::s(edit, &["old_string"]), project::s(edit, &["new_string"]));
    if old.is_empty() {
        return text.to_owned();
    }
    if edit.get("replace_all") == Some(&Value::Bool(true)) { text.replace(old, new) } else { text.replacen(old, new, 1) }
}

/// Why an edit of intent.md, spec.md or plan.md is refused: it adds or changes the metadata `Status:` (the first one, as
/// `artifacts::status` reads it), which only `accept` sets; `Status:` in the body is prose.
/// A new artifact may be written at its template's status.
fn status_change(ctx: &Ctx, payload: &Value, rel: &str) -> Option<String> {
    let (_, name) = feature_file(ctx, rel)?;
    if !build::PINNED.contains(&name.as_str()) {
        return None;
    }
    // The stages read a missing Status as draft, so adding or dropping a draft Status is no change.
    let status = |text: &str| a::status(text).unwrap_or_else(|| "draft".into());
    let current = std::fs::read_to_string(ctx.root.join(rel)).ok();
    let before = match &current {
        Some(text) => status(text),
        None => status(&std::fs::read_to_string(ctx.templates().join(&name)).unwrap_or_default()),
    };
    let input = payload.get("tool_input")?;
    let after = if let Some(content) = input.get("content").and_then(Value::as_str) {
        content.to_owned()
    } else if let Some(edits) = input.get("edits").and_then(Value::as_array) {
        edits.iter().fold(current?, |text, edit| apply_edit(&text, edit))
    } else if input.get("old_string").is_some() {
        apply_edit(&current?, input)
    } else {
        return None;
    };
    let after = status(&after);
    (after != before)
        .then(|| format!("{rel}: the `Status:` line is set only by `sdlc <stage> accept` ({before} -> {after}); edit the body and leave the Status as it is"))
}

pub fn pre_edit(payload: &Value, ctx: &Ctx) -> Res<Option<Value>> {
    let rels = rels_of(raw_path(payload), &ctx.root, &ctx.root);
    if rels.is_empty() {
        return Ok(None);
    }
    let (conf, warning) = config_or_defaults(ctx);
    if let Some(why) = rels.iter().find_map(|rel| guard(ctx, &conf, rel).or_else(|| status_change(ctx, payload, rel))) {
        return Ok(Some(deny(&why)));
    }
    Ok(warning.map(|w| context(&w, "PreToolUse")))
}

/// Why Bash may not write `rel`: what `guard` refuses, and intent.md, spec.md and plan.md, whose `Status:` pin can only be
/// judged on the new text an Edit or Write shows.
fn bash_guard(ctx: &Ctx, conf: &Value, rel: &str) -> Option<String> {
    guard(ctx, conf, rel).or_else(|| {
        feature_file(ctx, rel)
            .filter(|(_, name)| build::PINNED.contains(&name.as_str()))
            .map(|_| format!("{rel} carries the `Status:` line only `sdlc <stage> accept` sets, and Bash cannot show the new text; edit it with Edit or Write"))
    })
}

/// `$CLAUDE_PLUGIN_ROOT`, `${CLAUDE_PLUGIN_ROOT}`, `$CLAUDE_PROJECT_DIR` and `$HOME` in `target` replaced by their values.
fn expand(ctx: &Ctx, target: &str) -> String {
    ["CLAUDE_PLUGIN_ROOT", "CLAUDE_PROJECT_DIR", "HOME"].iter().fold(target.to_owned(), |t, var| match ctx.env.nonempty(var) {
        Some(value) => t.replace(&format!("${{{var}}}"), value).replace(&format!("${var}"), value),
        None => t,
    })
}

/// The plugin's installed binaries, `$CLAUDE_PLUGIN_ROOT/bin`: the hooks that guard every tool call run from there.
fn plugin_bin(ctx: &Ctx) -> Option<PathBuf> {
    ctx.env.nonempty("CLAUDE_PLUGIN_ROOT").map(|root| lexical(&Path::new(root).join("bin"), Path::new("/")))
}

/// Names whose mention in a command an opaque writer (`opaque_writer`) is not trusted with: the SDLC home, the files only
/// the binary writes, the artifacts whose Status is pinned, and the plugin root.
fn sensitive_mention(ctx: &Ctx, cmd: &str) -> bool {
    let text = cmd.to_lowercase();
    let home = project::home_rel(ctx).map(|h| format!("{}/", h.to_lowercase()));
    let plugin = ctx.env.nonempty("CLAUDE_PLUGIN_ROOT").map(str::to_lowercase);
    build::BINARY_OWNED.iter().chain(build::PINNED).any(|name| text.contains(name))
        || text.contains("claude_plugin_root")
        || home.is_some_and(|h| text.contains(&h))
        || plugin.is_some_and(|p| text.contains(&p))
}

pub fn pre_bash(payload: &Value, ctx: &Ctx) -> Res<Option<Value>> {
    let cmd = tool_input(payload, "command");
    if cmd.trim().is_empty() {
        return Ok(None);
    }
    let (conf, warning) = config_or_defaults(ctx);
    // Relative targets are relative to the directory the command runs in, not the project root.
    let cwd = payload.get("cwd").and_then(Value::as_str).filter(|c| !c.is_empty()).map_or_else(|| ctx.root.clone(), PathBuf::from);
    let bin = plugin_bin(ctx);
    for (target, base) in write_targets(cmd, &cwd) {
        let expanded = expand(ctx, &target);
        if let Some(bin) = bin.as_ref().filter(|bin| lexical(Path::new(&expanded), &base).starts_with(bin)) {
            let why = format!("{} holds the sdlc binary the hooks run; only the plugin's launcher installs it", bin.display());
            return Ok(Some(deny(&format!("this command writes {target}: {why}"))));
        }
        if let Some(why) = rels_of(&expanded, &base, &ctx.root).iter().find_map(|rel| bash_guard(ctx, &conf, rel)) {
            return Ok(Some(deny(&format!("this command writes {target}: {why}"))));
        }
    }
    if approval_hit(cmd) {
        return Ok(Some(decide(Permission::Ask, APPROVAL)));
    }
    if let Some(program) = opaque_writer(cmd, &cwd).filter(|_| sensitive_mention(ctx, cmd)) {
        return Ok(Some(decide(
            Permission::Ask,
            &format!(
                "`{program}` can write files the hook cannot follow, and this command names sdlc evidence or approved artifacts; only the sdlc binary writes approved.json, tdd.jsonl, test-report.json, deploy.json and .fix-lock, and intent.md, spec.md and plan.md are edited with Edit or Write"
            ),
        )));
    }
    let deploy = project::get(&conf, &["deploy"]).cloned().unwrap_or_default();
    if let Some(h) = release_hit(cmd, project::s(&deploy, &["command"]), &deploy::gated(&deploy)) {
        return Ok(Some(decide(Permission::Ask, &format!("`{h}` looks like a release to a gated environment; {ADVISORY}"))));
    }
    Ok(warning.map(|w| context(&w, "PreToolUse")))
}

/// Whether the feature is past build and test (or finished under 1.2): its plan no longer says which files an edit may touch.
fn ready_to_deploy(ctx: &Ctx, feature: &Path) -> Res<bool> {
    deploy::loop_complete(ctx, feature)
}

pub fn post_edit(payload: &Value, ctx: &Ctx) -> Res<Option<Value>> {
    let Some(rel) = rel_path(payload, &ctx.root) else { return Ok(None) };
    if build::is_sdlc_owned(ctx, &rel) {
        return Ok(None);
    }
    let Some(feature) = active_feature(ctx) else { return Ok(None) };
    let mut notes: Vec<(String, String)> = vec![];
    let planned = build::planned_files(&feature)?;
    if !planned.is_empty() && !build::is_planned(&planned, &rel) && !ready_to_deploy(ctx, &feature)? {
        let name = project::file_name(&feature);
        notes.push(("plan".into(), format!("{rel} is not listed in {name}/plan.md 'Files that change'; update plan.md in the same commit")));
    }
    let concepts = knowledge::concepts_for(ctx, &rel)?;
    if !concepts.is_empty() {
        let text = format!("knowledge concepts describing this file (regenerated at the next stage boundary): {}", concepts.join(", "));
        notes.push((format!("concepts:{text}"), text));
    }
    let notes = unsaid(&ctx.root, payload.get("session_id").and_then(Value::as_str), &rel, notes);
    Ok((!notes.is_empty()).then(|| context(&notes.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n"), "PostToolUse")))
}

/// The worktree of this repository that holds the edited file, else `root`: an edit is judged by the plan and the
/// repo-relative path of the worktree the file is in, not by the session's.
pub fn checkout(payload: &Value, root: &Path) -> PathBuf {
    let raw = raw_path(payload);
    if raw.is_empty() {
        return root.to_path_buf();
    }
    let path = lexical(Path::new(raw), root);
    for folder in path.ancestors().skip(1) {
        if folder.join(".git").exists() {
            return if project::common_dir(folder) == project::common_dir(root) { folder.to_path_buf() } else { root.to_path_buf() };
        }
    }
    root.to_path_buf()
}

/// The notes not yet said for `rel` this session, recorded as said; everything when there is no session or state.
/// The state lives in the git dir, not the SDLC home, so a checkpoint never commits it.
fn unsaid(root: &Path, session: Option<&str>, rel: &str, notes: Vec<(String, String)>) -> Vec<(String, String)> {
    let (Some(session), false) = (session.filter(|s| !s.is_empty()), notes.is_empty()) else { return notes };
    let Some(base) = project::git_dir(root) else { return notes };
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

/// After a commit: nothing about the knowledge layer. The bundle refreshes at the next stage boundary and the graph is
/// rebuilt on demand, so an index behind HEAD between boundaries is expected and never worth a note.
pub fn post_bash(_payload: &Value, _ctx: &Ctx) -> Res<Option<Value>> {
    Ok(None)
}

/// Session report: the workflow env merge, the Gortex skill overrides, then the knowledge bootstrap (check-only unless
/// [knowledge] auto_install).
pub fn session_start(payload: &Value, ctx: &Ctx) -> Res<Option<Value>> {
    let mut fields = Map::new();
    if crate::gortex::enabled(ctx).unwrap_or(false) {
        fields.insert("gortex_wired".into(), crate::gortex::wired(ctx).into());
    }
    let text = |key: &str| payload.get(key).and_then(Value::as_str);
    project::start_session(ctx, text("session_id"), text("source"), fields);
    let notes: Vec<String> =
        [config_note(ctx), workflow_note(ctx), crate::gortex::skill_note(ctx), knowledge::session_note(ctx)?].into_iter().flatten().collect();
    Ok((!notes.is_empty()).then(|| context(&notes.join(" "), "SessionStart")))
}

/// The `.sdlc.toml` keys sdlc does not know or no longer reads, once per session.
fn config_note(ctx: &Ctx) -> Option<String> {
    let keys: Vec<String> = project::config_warnings(ctx).into_iter().map(|w| format!("config: {w}")).collect();
    let warnings: Vec<String> = project::say_once(ctx, &keys).into_iter().map(|k| k.strip_prefix("config: ").unwrap_or(&k).to_owned()).collect();
    (!warnings.is_empty()).then(|| format!("sdlc config: {}.", warnings.join("; ")))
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

/// The hook for `event` on a parsed payload, at `session_root` moved to the worktree holding the edited file. A config or
/// state problem is context; a pre-tool hook never denies on it.
pub fn run(event: &str, input: &str, ctx: &Ctx) -> Option<String> {
    let _probes = crate::gortex::remember();
    let payload: Value = if event == "post-commit" { json!({}) } else { serde_json::from_str(input).ok()? };
    let root = session_root(event, &payload, ctx);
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

/// The project root (`project::discover_root`) from the payload's cwd, else `project_dir`.
fn session_root(event: &str, payload: &Value, ctx: &Ctx) -> PathBuf {
    payload.get("cwd").and_then(Value::as_str).filter(|s| !s.is_empty()).map_or_else(|| project_dir(event, ctx), |cwd| project::discover_root(Path::new(cwd)))
}

/// The project root (`project::discover_root`) from CLAUDE_PROJECT_DIR, else from the process cwd; post-commit always
/// starts from the process cwd, the checkout git committed in.
fn project_dir(event: &str, ctx: &Ctx) -> PathBuf {
    match ctx.env.nonempty("CLAUDE_PROJECT_DIR") {
        Some(dir) if event != "post-commit" => project::discover_root(Path::new(dir)),
        _ => project::discover_root(&ctx.root),
    }
}

/// Whether a pre-bash payload's command could release, write a file or approve: it names one of BASH_TRIGGERS.
fn bash_triggered(input: &str) -> bool {
    let parsed: Option<Value> = serde_json::from_str(input).ok();
    let cmd = parsed.as_ref().map_or(input, |p| tool_input(p, "command")).to_lowercase();
    BASH_TRIGGERS.iter().chain(build::BINARY_OWNED).chain(build::PINNED).any(|t| cmd.contains(t))
}

/// The cheap exits first (no .sdlc.toml; pre-bash whose command names no release, write or approval and no configured
/// release command; post-bash without `commit`), then the hook.
pub fn entry_for(event: &str, input: &str, ctx: &Ctx) -> Option<String> {
    let project_dir = project_dir(event, ctx);
    if !project_dir.join(project::CONFIG_NAME).exists() {
        return None;
    }
    match event {
        "pre-bash" if !bash_triggered(input) => {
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
    let ctx = Ctx::new(project::discover_root(&std::env::current_dir().unwrap_or_default()), project::Env::process());
    if let Some(out) = entry_for(event, &input, &ctx) {
        println!("{out}");
    }
    0
}
