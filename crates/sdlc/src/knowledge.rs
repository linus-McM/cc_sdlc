//! The knowledge layer: the code graph (graphify-out/graph.json, built by `graph`) plus an OKF v0.2 bundle (sdlc/knowledge/).
//!
//! Public mechanics: bootstrap, status, refresh, check, publish, unhook. Every one is a no-op verdict when the layer is
//! off (`[knowledge] enabled = false` or SDLC_KNOWLEDGE=off). Nothing here calls an LLM.

use crate::artifacts as a;
use crate::project::{self, Ctx, Opts, Res, Verdict, fail, fail_with, verdict};
use crate::{build, cli, deploy, docs, graph, maintain, packs, pyjson, testing};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub const POINTER_START: &str = "<!-- sdlc-knowledge-start -->";
pub const POINTER_END: &str = "<!-- sdlc-knowledge-end -->";
const FENCE: &str = "---";
pub const GRAPH_JSON: &str = graph::GRAPH_JSON;
const BLOCK_START: &str = "# sdlc-knowledge-start";
const BLOCK_END: &str = "# sdlc-knowledge-end";
const WORKTREE_HOOK: &str = "linked worktree: the shared post-commit hook is owned by the primary checkout; run `sdlc knowledge bootstrap` there";
/// Graphify's own post-commit block, left by plugin versions before 1.0; the binary never installs or runs it.
const LEGACY_GRAPHIFY_MARKER: &str = "# graphify-hook-start";
const LEGACY_GRAPHIFY_NOTE: &str = "Graphify's own post-commit block is still installed and no longer used: run `graphify hook uninstall`";
/// The recommended keys, written first.
const HEAD_KEYS: &[&str] = &["type", "title", "description", "resource", "tags"];
const DIRS: &[&str] = &["features", "modules", "hubs", "lessons", "bands"];
/// Entries per section in the top index; the sub-index lists the rest.
pub const INDEX_ENTRIES: usize = 15;
/// Characters of each description in the top index, cut on a word boundary.
pub const INDEX_DESCRIPTION: usize = 90;
/// Concepts whose existence is a graph property, tombstoned as soon as the graph stops producing them.
const DERIVED: &[&str] = &["hubs"];

fn re(p: &str) -> Regex {
    Regex::new(p).expect("a valid pattern")
}

static BAD: LazyLock<Regex> = LazyLock::new(|| re(r#"[:#\[\]{}",']|^\s|\s$|^[-?&*!|>%@`]"#));
static NUMBERISH: LazyLock<Regex> = LazyLock::new(|| re(r"^[-+]?(\d[\d_]*\.?\d*([eE][-+]?\d+)?|\.\d+)$"));
static INT: LazyLock<Regex> = LazyLock::new(|| re(r"^[-+]?\d+$"));
static TYPE_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^type:\s*(.+)$"));
static BUNDLE_OK: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9._][A-Za-z0-9._/-]*$"));
static BLOCK_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)\n?# sdlc-knowledge-start.*?# sdlc-knowledge-end\n"));
static HOOKS_PATH: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^\s*hooksPath\s*=\s*(.+)$"));
static LESSON_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^- (\d{4}-\d{2}-\d{2}): (.+)$"));
static SENTENCE: LazyLock<Regex> = LazyLock::new(|| re(r"[;.]\s|\s—\s"));
static ISO_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"^\d{4}-\d{2}-\d{2}T[\d:]+[+-Z][\d:]*$"));
static ACTOR: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:(human|process):\S+|\S+/\S+)$"));

pub fn skipped() -> Verdict {
    verdict(json!({"ok": true, "skipped": "knowledge disabled"}))
}

pub fn enabled(ctx: &Ctx) -> Res<bool> {
    Ok(!ctx.env.off("SDLC_KNOWLEDGE") && project::truthy(project::get(&project::config(ctx)?, &["knowledge", "enabled"])))
}

// --- YAML subset: scalars, flat lists, {k: v} maps and lists of maps; everything OKF emits ---

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::Null => "None".into(),
        other => pyjson::number(other),
    }
}

fn scalar(v: &Value) -> String {
    match v {
        Value::Bool(b) => if *b { "true" } else { "false" }.into(),
        Value::Number(n) if !n.is_f64() => n.to_string(),
        _ => {
            let text = text_of(v);
            let plain = !text.is_empty() && !BAD.is_match(&text) && !NUMBERISH.is_match(&text) && !["true", "false", "null"].contains(&text.as_str());
            if plain { text } else { pyjson::dumps(&Value::String(text)) }
        }
    }
}

fn flow(v: &Value) -> String {
    match v {
        Value::Object(m) => format!("{{ {} }}", m.iter().map(|(k, v)| format!("{k}: {}", scalar(v))).collect::<Vec<_>>().join(", ")),
        Value::Array(items) => format!("[{}]", items.iter().map(flow).collect::<Vec<_>>().join(", ")),
        other => scalar(other),
    }
}

pub fn dump_frontmatter(data: &Map<String, Value>) -> String {
    let mut lines = vec![FENCE.to_owned()];
    for (key, value) in data {
        match value {
            Value::Array(items) if !items.is_empty() && items.iter().all(Value::is_object) => {
                lines.push(format!("{key}:"));
                lines.extend(items.iter().map(|v| format!("  - {}", flow(v))));
            }
            _ => lines.push(format!("{key}: {}", flow(value))),
        }
    }
    lines.push(FENCE.to_owned());
    lines.join("\n") + "\n"
}

struct Unparseable;

fn read_scalar(text: &str) -> Result<Value, Unparseable> {
    let text = text.trim();
    if text.starts_with('"') {
        return serde_json::from_str(text).map_err(|_| Unparseable);
    }
    if text.len() >= 2 && text.starts_with('\'') && text.ends_with('\'') {
        return Ok(Value::String(text[1..text.len() - 1].to_owned()));
    }
    if text == "true" || text == "false" {
        return Ok(Value::Bool(text == "true"));
    }
    if INT.is_match(text) {
        if let Ok(n) = text.parse::<i64>() {
            return Ok(json!(n));
        }
    }
    Ok(Value::String(text.to_owned()))
}

/// Top-level comma split that respects quotes and nested brackets.
fn split_flow(text: &str) -> Vec<String> {
    let (mut parts, mut depth, mut quote, mut start) = (vec![], 0i32, None, 0);
    for (i, ch) in text.char_indices() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch == '[' || ch == '{' {
            depth += 1;
        } else if ch == ']' || ch == '}' {
            depth -= 1;
        } else if ch == ',' && depth == 0 {
            parts.push(text[start..i].to_owned());
            start = i + 1;
        }
    }
    parts.push(text[start..].to_owned());
    parts.into_iter().map(|p| p.trim().to_owned()).filter(|p| !p.is_empty()).collect()
}

fn read_flow(text: &str) -> Result<Value, Unparseable> {
    let text = text.trim();
    if text.starts_with('{') && text.ends_with('}') {
        let mut out = Map::new();
        for item in split_flow(&text[1..text.len() - 1]) {
            let (key, value) = item.split_once(':').ok_or(Unparseable)?;
            out.insert(key.trim().to_owned(), read_flow(value)?);
        }
        return Ok(Value::Object(out));
    }
    if text.starts_with('[') && text.ends_with(']') {
        return split_flow(&text[1..text.len() - 1]).iter().map(|i| read_flow(i)).collect::<Result<Vec<_>, _>>().map(Value::Array);
    }
    if text.starts_with('[') || text.starts_with('{') {
        return Err(Unparseable);
    }
    read_scalar(text)
}

fn parse_lines(block: &str) -> Result<Map<String, Value>, Unparseable> {
    let mut out = Map::new();
    let mut key: Option<String> = None;
    for line in block.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if let (Some(rest), Some(k)) = (line.strip_prefix("  - "), key.as_ref()) {
            let item = read_flow(rest)?;
            match out.entry(k.clone()).or_insert_with(|| json!([])) {
                Value::Array(list) => list.push(item),
                _ => return Err(Unparseable),
            }
            continue;
        }
        let (name, value) = line.split_once(':').ok_or(Unparseable)?;
        if name.is_empty() || name != name.trim() {
            return Err(Unparseable);
        }
        key = Some(name.to_owned());
        out.insert(name.to_owned(), if value.trim().is_empty() { json!([]) } else { read_flow(value)? });
    }
    Ok(out)
}

/// The subset reader; on any line it cannot read, `_raw` holds the block and `type` survives if present.
pub fn parse_frontmatter(block: &str) -> Map<String, Value> {
    parse_lines(block).unwrap_or_else(|Unparseable| {
        let mut out = Map::new();
        out.insert("_raw".into(), block.into());
        if let Some(t) = TYPE_LINE.captures(block).and_then(|c| read_scalar(&c[1]).ok()) {
            out.insert("type".into(), t);
        }
        out
    })
}

pub fn split_document(text: &str) -> (Map<String, Value>, String) {
    let open = format!("{FENCE}\n");
    if !text.starts_with(&open) {
        return (Map::new(), text.to_owned());
    }
    let Some(end) = text[FENCE.len()..].find(&format!("\n{FENCE}\n")).map(|e| e + FENCE.len()) else { return (Map::new(), text.to_owned()) };
    let body = &text[end + FENCE.len() + 2..];
    (parse_frontmatter(&text[FENCE.len() + 1..end + 1]), body.strip_prefix('\n').unwrap_or(body).to_owned())
}

// --- paths and small helpers ---

/// The [knowledge] table; `bundle` is validated here because it becomes a path, a grep pattern and CLAUDE.md text.
pub fn cfg(ctx: &Ctx) -> Res<Value> {
    let conf = project::get(&project::config(ctx)?, &["knowledge"]).cloned().unwrap_or_default();
    let bundle = text_of(&conf["bundle"]);
    if !BUNDLE_OK.is_match(&bundle) || bundle.split('/').any(|p| p == "..") || bundle.ends_with('/') {
        return fail(format!(
            "[knowledge] bundle {} must be a relative path made of letters, digits, `.`, `_`, `-` and `/`, without `..`",
            pyjson::repr(&bundle)
        ));
    }
    Ok(conf)
}

/// `text` as one double-quoted POSIX shell word: backslash, double quote, dollar and backtick escaped.
pub fn shell_word(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        if matches!(c, '\\' | '"' | '$' | '`') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn bundle_name(conf: &Value) -> String {
    text_of(&conf["bundle"])
}

pub fn bundle_dir(ctx: &Ctx) -> Res<PathBuf> {
    Ok(ctx.root.join(bundle_name(&cfg(ctx)?)))
}

pub fn graph_path(ctx: &Ctx) -> PathBuf {
    ctx.root.join(GRAPH_JSON)
}

fn state_path(ctx: &Ctx) -> Res<PathBuf> {
    Ok(bundle_dir(ctx)?.join(".state.json"))
}

/// `.state.json`, or `{"_error": reason}` when it exists but cannot be read: never a failure in a hook.
fn read_state(ctx: &Ctx) -> Res<Map<String, Value>> {
    let path = state_path(ctx)?;
    Ok(match project::read_json(&path, json!({})) {
        Ok(Value::Object(m)) => m,
        Ok(_) => Map::new(),
        Err(b) => project::verdict(json!({"_error": b.verdict["reason"]})),
    })
}

fn write_state(ctx: &Ctx, fields: Map<String, Value>) -> Res<()> {
    let mut state = read_state(ctx)?;
    state.remove("_error");
    state.extend(fields);
    project::write_json(&state_path(ctx)?, &Value::Object(state))
}

fn git_dir_of(root: &Path) -> PathBuf {
    let dot = root.join(".git");
    let mut git_dir = dot.clone();
    if dot.is_file() {
        let text = std::fs::read_to_string(&dot).unwrap_or_default();
        let target = text.split_once(':').map_or("", |(_, p)| p.trim());
        git_dir = root.join(target).canonicalize().unwrap_or_else(|_| root.join(target));
    }
    git_dir
}

/// Git's hooks directory without spawning git: .git or the worktree's common dir, honouring core.hooksPath.
pub fn hooks_dir(ctx: &Ctx) -> PathBuf {
    let mut git_dir = git_dir_of(&ctx.root);
    if let Ok(common) = std::fs::read_to_string(git_dir.join("commondir")) {
        git_dir = git_dir.join(common.trim()).canonicalize().unwrap_or(git_dir);
    }
    if let Some(m) = std::fs::read_to_string(git_dir.join("config")).ok().and_then(|c| HOOKS_PATH.captures(&c).map(|m| m[1].trim().to_owned())) {
        let path = m.strip_prefix("~/").map_or_else(|| PathBuf::from(&m), |rest| ctx.home_dir().join(rest));
        return ctx.root.join(path);
    }
    git_dir.join("hooks")
}

fn post_commit_path(ctx: &Ctx) -> PathBuf {
    hooks_dir(ctx).join("post-commit")
}

/// A `git worktree` checkout: `.git` is a file pointing at the primary's git dir, whose hooks are shared.
fn linked_worktree(ctx: &Ctx) -> bool {
    ctx.root.join(".git").is_file()
}

// --- the git post-commit block ---

/// The sdlc block: one line that runs the plugin binary in the background; its rules live in `post_commit`.
pub fn hook_block(ctx: &Ctx) -> String {
    let bin = shell_word(&ctx.plugin_root().join("bin").join("sdlc").to_string_lossy());
    format!(
        "{BLOCK_START}\n# Rebuilds the code graph and the OKF bundle after each commit. Installed by: sdlc knowledge bootstrap\n{bin} hook post-commit >/dev/null 2>&1 &\n{BLOCK_END}\n"
    )
}

/// Idempotent: replaces an existing sdlc block (this version's or an older one), otherwise appends after everything else.
/// Never from a linked worktree.
pub fn install_hook(ctx: &Ctx) -> Res {
    if linked_worktree(ctx) {
        return fail(WORKTREE_HOOK);
    }
    let hook = post_commit_path(ctx);
    let text = std::fs::read_to_string(&hook).map_or_else(|_| "#!/bin/sh\n".to_owned(), |t| BLOCK_RE.replace_all(&t, "\n").into_owned());
    project::write_text(&hook, &(text.trim_end_matches('\n').to_owned() + "\n" + &hook_block(ctx)))?;
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&hook).map(|m| m.permissions().mode()).unwrap_or(0o644);
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(mode | 0o755)).or_else(|e| fail(format!("cannot chmod {}: {e}", hook.display())))?;
    Ok(verdict(json!({"ok": true, "path": hook})))
}

/// Rewrite an sdlc block that names another plugin path (moved, upgraded, or the Python-era block) to this one; no
/// subprocess, so safe even check-only. Never adds a block the project did not opt into, never touches a linked worktree's shared hook.
pub fn repoint_hook(ctx: &Ctx) -> Res<bool> {
    let hook = post_commit_path(ctx);
    let Ok(text) = std::fs::read_to_string(&hook) else { return Ok(false) };
    if linked_worktree(ctx) || !text.contains(BLOCK_START) || text.contains(&hook_block(ctx)) {
        return Ok(false);
    }
    install_hook(ctx)?;
    Ok(true)
}

pub fn unhook(ctx: &Ctx) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    let hook = post_commit_path(ctx);
    let mut removed = false;
    if let Ok(text) = std::fs::read_to_string(&hook) {
        if text.contains(BLOCK_START) {
            let left = BLOCK_RE.replace_all(&text, "\n").into_owned();
            project::write_text(&hook, &(left.trim_end_matches('\n').to_owned() + "\n"))?;
            removed = true;
        }
    }
    Ok(verdict(
        json!({"ok": true, "removed": removed, "path": hook, "next": format!("the sdlc post-commit block is gone; {LEGACY_GRAPHIFY_NOTE} if one is left")}),
    ))
}

// --- bootstrap: check and, unless `check`, install what is missing, in a fixed order ---

/// Whether a bootstrap step's result is already in place.
pub enum Presence {
    /// Present; the detail replaces the step's default one when given.
    Yes(Option<String>),
    No,
    /// Present but out of date: install mode rewrites it in place.
    Stale(String),
}

/// Why a step stopped: it does not apply here, it failed, or a gate refused (which ends the bootstrap).
pub enum Stop {
    Skipped(String),
    Failed(String),
    Blocked(project::Blocked),
}

impl From<project::Blocked> for Stop {
    fn from(b: project::Blocked) -> Self {
        Stop::Blocked(b)
    }
}

pub type Step<T> = Result<T, Stop>;

/// Run an install command; Failed with its stderr tail when it exits non-zero or `ok()` is false afterwards.
pub fn ran(ctx: &Ctx, argv: &[&str], ok: impl Fn() -> bool) -> Step<String> {
    let out = project::run_cmd(ctx, argv, Opts::default());
    if out.code != 0 || !ok() {
        let err = out.stderr.trim();
        let tail: String = err.chars().rev().take(200).collect::<Vec<_>>().into_iter().rev().collect();
        return Err(Stop::Failed(format!("{} exited {}: {}", argv.join(" "), out.code, if tail.is_empty() { "expected result missing" } else { &tail })));
    }
    Ok(argv.join(" "))
}

fn hooks_present(ctx: &Ctx, _: &Value) -> Step<Presence> {
    let Ok(text) = std::fs::read_to_string(post_commit_path(ctx)) else { return Ok(Presence::No) };
    let ours = if linked_worktree(ctx) { text.contains(BLOCK_START) } else { text.contains(&hook_block(ctx)) };
    if !ours {
        return Ok(Presence::No);
    }
    Ok(Presence::Yes(text.contains(LEGACY_GRAPHIFY_MARKER).then(|| format!("git post-commit hook; {LEGACY_GRAPHIFY_NOTE}"))))
}

fn install_hooks(ctx: &Ctx, _: &Value) -> Step<String> {
    if linked_worktree(ctx) {
        return Err(Stop::Skipped(WORKTREE_HOOK.into()));
    }
    install_hook(ctx)?;
    let legacy = std::fs::read_to_string(post_commit_path(ctx)).is_ok_and(|t| t.contains(LEGACY_GRAPHIFY_MARKER));
    Ok(if legacy { format!("sdlc block appended to post-commit; {LEGACY_GRAPHIFY_NOTE}") } else { "sdlc block appended to post-commit".into() })
}

fn ignore_list(conf: &Value) -> Vec<String> {
    project::strings(conf.get("ignore"))
}

fn graph_present(ctx: &Ctx, _: &Value) -> Step<Presence> {
    Ok(if graph_path(ctx).exists() { Presence::Yes(None) } else { Presence::No })
}

fn build_graph(ctx: &Ctx, conf: &Value) -> Step<String> {
    let out = graph::write(ctx, &ignore_list(conf))?;
    Ok(format!("{GRAPH_JSON} built at {}", out["commit"].as_str().unwrap_or("").chars().take(12).collect::<String>()))
}

fn bundle_present(ctx: &Ctx, _: &Value) -> Step<Presence> {
    let built =
        bundle_dir(ctx)?.join("index.md").exists() && read_state(ctx)?.get("graph_commit").and_then(Value::as_str).map(str::to_owned) == graph_commit(ctx);
    Ok(if built { Presence::Yes(None) } else { Presence::No })
}

fn build_bundle(ctx: &Ctx, conf: &Value) -> Step<String> {
    refresh(ctx)?;
    Ok(bundle_name(conf))
}

fn pointer_block(ctx: &Ctx, conf: &Value) -> Res<String> {
    a::render(&ctx.templates().join("knowledge").join("claude-pointer.md"), &[("bundle", &bundle_name(conf))])
}

fn pointer_present(ctx: &Ctx, conf: &Value) -> Step<Presence> {
    if !project::truthy(conf.get("claude_md_pointer")) {
        return Err(Stop::Skipped("[knowledge] claude_md_pointer = false".into()));
    }
    let Ok(text) = std::fs::read_to_string(ctx.root.join("CLAUDE.md")) else { return Ok(Presence::No) };
    if !text.contains(POINTER_START) {
        return Ok(Presence::No);
    }
    Ok(if text.contains(&pointer_block(ctx, conf)?) {
        Presence::Yes(None)
    } else {
        Presence::Stale("CLAUDE.md pointer block from an older plugin version".into())
    })
}

fn write_pointer(ctx: &Ctx, conf: &Value) -> Step<String> {
    let path = ctx.root.join("CLAUDE.md");
    let block = pointer_block(ctx, conf)?;
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let new = match (text.find(POINTER_START), text.find(POINTER_END)) {
        (Some(start), Some(end)) if end > start => {
            let mut stop = end + POINTER_END.len();
            if text[stop..].starts_with('\n') {
                stop += 1;
            }
            format!("{}{block}{}", &text[..start], &text[stop..])
        }
        _ => text.clone() + if !text.is_empty() && !text.ends_with('\n') { "\n" } else { "" } + &block,
    };
    project::write_text(&path, &new)?;
    Ok("CLAUDE.md pointer block".into())
}

type Probe = fn(&Ctx, &Value) -> Step<Presence>;
type Install = fn(&Ctx, &Value) -> Step<String>;

/// One bootstrap step: how to tell it is in place, how to install it, the state and detail it reports, and how to update a present tool.
struct StepDef {
    name: &'static str,
    present: Probe,
    install: Install,
    done: &'static str,
    detail: &'static str,
    update: Option<Install>,
}

const STEPS: &[StepDef] = &[
    StepDef {
        name: "archify",
        present: docs::archify_present,
        install: docs::install_archify,
        done: "installed",
        detail: "Archify skill; install: npx -y skills add tt-a1i/archify --skill archify --agent claude-code --global --copy --yes",
        update: None,
    },
    StepDef { name: "hooks", present: hooks_present, install: install_hooks, done: "installed", detail: "git post-commit hook", update: None },
    StepDef { name: "graph", present: graph_present, install: build_graph, done: "built", detail: GRAPH_JSON, update: None },
    StepDef {
        name: "repomix",
        present: packs::repomix_present,
        install: packs::install_repomix,
        done: "installed",
        detail: "repomix on PATH",
        update: Some(packs::update_repomix),
    },
    StepDef { name: "bundle", present: bundle_present, install: build_bundle, done: "built", detail: "OKF bundle", update: None },
    StepDef { name: "claude_md", present: pointer_present, install: write_pointer, done: "built", detail: "CLAUDE.md pointer", update: None },
];
/// Documents and packs are layers on top; the graph and bundle never wait for them.
const OPTIONAL: &[&str] = &["archify", "repomix"];

pub fn bootstrap(ctx: &Ctx, check: bool, update: bool) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    let conf = cfg(ctx)?;
    let mut steps: Vec<Value> = vec![];
    let mut failed = false;
    for StepDef { name, present, install, done: done_state, detail: default, update: refresh_tool } in STEPS {
        if failed {
            steps.push(json!({"name": name, "state": "skipped", "detail": "earlier step failed"}));
            continue;
        }
        let outcome: Step<(String, String)> = (|| {
            Ok(match present(ctx, &conf)? {
                Presence::Yes(_) if update && !check && refresh_tool.is_some() => ("updated".into(), refresh_tool.expect("checked")(ctx, &conf)?),
                Presence::Yes(detail) => ("present".into(), detail.unwrap_or_else(|| (*default).to_owned())),
                Presence::No | Presence::Stale(_) if check => ("missing".into(), (*default).to_owned()),
                Presence::Stale(_) => ("updated".into(), install(ctx, &conf)?),
                Presence::No => ((*done_state).to_owned(), install(ctx, &conf)?),
            })
        })();
        let (state, detail) = match outcome {
            Ok(pair) => pair,
            Err(Stop::Skipped(why)) => ("skipped".into(), why),
            Err(Stop::Failed(why)) => {
                failed = failed || !OPTIONAL.contains(name);
                ("failed".into(), why)
            }
            Err(Stop::Blocked(b)) => return Err(b),
        };
        steps.push(json!({"name": name, "state": state, "detail": detail}));
    }
    let names = |state: &str| steps.iter().filter(|s| s["state"] == state).map(|s| s["name"].as_str().unwrap_or("").to_owned()).collect::<Vec<_>>();
    let (missing, broken) = (names("missing"), names("failed"));
    let mut out = verdict(json!({"ok": missing.is_empty() && broken.is_empty(), "mode": if check { "check" } else { "install" }, "steps": steps}));
    if !broken.is_empty() {
        let lines: Vec<String> = steps
            .iter()
            .filter(|s| s["state"] == "failed")
            .map(|s| format!("bootstrap step {} failed: {}", s["name"].as_str().unwrap_or(""), s["detail"].as_str().unwrap_or("")))
            .collect();
        out.insert("reason".into(), lines.join("; ").into());
    } else if !missing.is_empty() {
        out.insert("reason".into(), format!("missing: {} (run `sdlc knowledge bootstrap` to install)", missing.join(", ")).into());
    }
    Ok(out)
}

/// A bootstrap verdict with its step list collapsed when every step is present or skipped: nothing there to act on.
pub fn brief(mut v: Verdict) -> Verdict {
    let quiet = v
        .get("steps")
        .and_then(Value::as_array)
        .is_some_and(|steps| !steps.is_empty() && steps.iter().all(|s| s["state"] == "present" || s["state"] == "skipped"));
    if quiet {
        v.insert("steps".into(), "all present".into());
    }
    v
}

// --- staleness and status ---

pub fn graph_commit(ctx: &Ctx) -> Option<String> {
    graph::built_at(&std::fs::read_to_string(graph_path(ctx)).ok()?)
}

fn verified_events(front: &Map<String, Value>) -> Vec<Value> {
    match front.get("verified") {
        Some(Value::Object(e)) => vec![Value::Object(e.clone())],
        Some(Value::Array(list)) => list.iter().filter(|e| e.is_object()).cloned().collect(),
        _ => vec![],
    }
}

fn is_stale(front: &Map<String, Value>, now: &str) -> bool {
    front.get("stale_after").map_or_else(|| "9".to_owned(), text_of).as_str() < now
}

/// Commits from `since` to HEAD, leaving out those that touch only `ignore` paths; None when git cannot resolve `since`.
fn behind(ctx: &Ctx, since: Option<&str>, ignore: &[String]) -> Option<i64> {
    let Some(since) = since.filter(|s| !s.is_empty()) else { return Some(0) };
    let range = format!("{since}..HEAD");
    let excludes: Vec<String> = ignore.iter().map(|p| format!(":(exclude){p}")).collect();
    let mut args = vec!["rev-list", "--count", range.as_str()];
    if !ignore.is_empty() {
        args.extend(["--", "."]);
        args.extend(excludes.iter().map(String::as_str));
    }
    let out = project::run_git(ctx, &args);
    (out.code == 0).then(|| out.stdout.trim().parse().unwrap_or(0))
}

fn conf_i64(conf: &Value, key: &str) -> i64 {
    conf.get(key).and_then(Value::as_i64).unwrap_or(0)
}

/// The cheap part of status: how far each index is behind HEAD and why a clean rebuild would be due.
fn staleness(ctx: &Ctx, conf: &Value, state: &Map<String, Value>) -> Res<Map<String, Value>> {
    let gcommit = graph_commit(ctx);
    let metrics = project::s(&project::config(ctx)?, &["maintain", "metrics"]).to_owned();
    let outputs = ["graphify-out".to_owned(), bundle_name(conf), metrics];
    let bundle_commit = state.get("commit").and_then(Value::as_str).map(str::to_owned);
    let graph_behind = behind(ctx, gcommit.as_deref(), &outputs);
    let bundle_behind = behind(ctx, bundle_commit.as_deref(), &[]);
    let updates = state.get("updates").and_then(Value::as_i64).unwrap_or(0);
    let (max_behind, clean_every) = (conf_i64(conf, "max_behind"), conf_i64(conf, "clean_every"));
    let bundle = bundle_name(conf);
    let unknown = |commit: &str, what: &str, fix: &str| {
        format!(
            "recorded commit {} is not in this repository's history (shallow clone, rebase or a {what} from another history); run `{fix}`",
            commit.chars().take(12).collect::<String>()
        )
    };
    let mut reasons: Vec<String> = vec![];
    match (&gcommit, graph_behind) {
        (None, _) => reasons.push(format!("{GRAPH_JSON} missing or without built_at_commit; run `sdlc knowledge bootstrap`")),
        (Some(c), None) => reasons.push(unknown(c, "graph", "sdlc knowledge refresh")),
        (Some(_), Some(n)) if n > max_behind => {
            reasons.push(format!("graph is {n} commits behind HEAD (max_behind {max_behind}); run `sdlc knowledge refresh` to rebuild {GRAPH_JSON}"))
        }
        _ => {}
    }
    if let Some(err) = state.get("_error") {
        reasons.push(format!("{bundle}/.state.json unreadable ({}); run `sdlc knowledge refresh` to rewrite it", text_of(err)));
    } else {
        match (&bundle_commit, bundle_behind) {
            (None, _) => reasons.push(format!("{bundle} has no .state.json; run `sdlc knowledge refresh`")),
            (Some(c), None) => reasons.push(unknown(c, "bundle", "sdlc knowledge refresh")),
            (Some(_), Some(n)) if n > max_behind => {
                reasons.push(format!("bundle is {n} commits behind HEAD (max_behind {max_behind}); run `sdlc knowledge refresh`"))
            }
            _ => {}
        }
    }
    if updates >= clean_every {
        reasons.push(format!("{updates} refreshes since the last clean rebuild (clean_every {clean_every}); the next refresh rewrites every concept"));
    }
    Ok(verdict(
        json!({"graph_commit": gcommit, "graph_behind": graph_behind, "bundle_commit": bundle_commit, "bundle_behind": bundle_behind, "updates": updates, "reasons": reasons}),
    ))
}

fn bundle_counts(files: &[PathBuf], now: &str) -> Value {
    let (mut concepts, mut stale, mut unverified, mut draft) = (0, 0, 0, 0);
    for path in files {
        let (front, _) = split_document(&std::fs::read_to_string(path).unwrap_or_default());
        concepts += 1;
        stale += usize::from(is_stale(&front, now));
        unverified += usize::from(verified_events(&front).is_empty());
        draft += usize::from(front.get("status") == Some(&json!("draft")));
    }
    json!({"concepts": concepts, "stale": stale, "unverified": unverified, "draft": draft})
}

pub fn status(ctx: &Ctx) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    let conf = cfg(ctx)?;
    let st = staleness(ctx, &conf, &read_state(ctx)?)?;
    let reasons: Vec<Value> = st["reasons"].as_array().cloned().unwrap_or_default();
    let mut bundle = verdict(json!({"commit": st["bundle_commit"], "behind": st["bundle_behind"], "updates": st["updates"]}));
    if let Value::Object(counts) = bundle_counts(&concept_files(ctx)?, &project::now_iso()) {
        bundle.extend(counts);
    }
    let present = docs::installed(ctx);
    let min_version = text_of(&project::get(&project::config(ctx)?, &["docs", "min_version"]).cloned().unwrap_or(json!("")));
    let version = if present { docs::version(ctx) } else { None };
    let mut notes: Vec<String> = vec![];
    if present && docs::version_tuple(version.as_deref()) < docs::version_tuple(Some(&min_version)) {
        notes.push(format!("archify {} is older than [docs] min_version {min_version}", version.clone().unwrap_or_else(|| "None".into())));
    }
    let mut out = verdict(json!({
        "ok": reasons.is_empty(),
        "graph": {"commit": st["graph_commit"], "behind": st["graph_behind"]},
        "bundle": bundle,
        "archify": {"installed": present, "version": version, "min_version": min_version},
        "rebuild": if reasons.is_empty() { "incremental" } else { "clean" },
        "reasons": reasons,
        "notes": notes,
    }));
    if !reasons.is_empty() {
        out.insert("reason".into(), reasons.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ").into());
    }
    Ok(out)
}

// --- refresh: graph.json + sdlc artifacts -> OKF bundle ---

/// One generated concept: its bundle path, frontmatter, the source files it describes and its body.
#[derive(Debug, Clone)]
pub struct Concept {
    pub path: String,
    pub front: Map<String, Value>,
    pub sources: Vec<String>,
    pub body: String,
}

impl Concept {
    #[allow(clippy::too_many_arguments)]
    fn new(
        path: String,
        kind: &str,
        title: &str,
        description: &str,
        resource: &str,
        tags: &[&str],
        sources: Vec<String>,
        body: &str,
        extra: Map<String, Value>,
    ) -> Self {
        let mut front = verdict(
            json!({"type": kind, "title": title.trim_end(), "description": description.chars().take(200).collect::<String>().trim_end(), "resource": resource, "tags": tags}),
        );
        front.extend(extra);
        let body = body.trim_end_matches('\n').lines().map(str::trim_end).collect::<Vec<_>>().join("\n") + "\n";
        Self { path, front, sources, body }
    }

    /// A concept with only a title and description, for index tests.
    pub fn bare(path: &str, title: &str, description: &str) -> Self {
        Self { path: path.into(), front: verdict(json!({"title": title, "description": description})), sources: vec![], body: String::new() }
    }

    fn title(&self) -> String {
        text_of(&self.front["title"])
    }

    fn link(&self) -> String {
        format!("[{}](/{})", self.title(), self.path)
    }
}

pub fn plugin_version(ctx: &Ctx) -> String {
    let data = project::read_json(&ctx.plugin_root().join(".claude-plugin").join("plugin.json"), json!({})).unwrap_or_default();
    data.get("version").map_or_else(|| "0".to_owned(), text_of)
}

fn load_graph(ctx: &Ctx) -> Res<Value> {
    project::read_json(&graph_path(ctx), json!({"nodes": [], "links": []}))
}

fn nodes(g: &Value) -> &[Value] {
    g["nodes"].as_array().map_or(&[], Vec::as_slice)
}

fn links(g: &Value) -> &[Value] {
    g["links"].as_array().map_or(&[], Vec::as_slice)
}

/// Only code nodes make Module concepts and hubs.
fn is_code(node: &Value) -> bool {
    match node.get("file_type") {
        Some(t) => t == "code",
        None => node.get("_origin") == Some(&json!("ast")),
    }
}

struct Community {
    cid: i64,
    name: String,
    slug: String,
    files: Vec<String>,
    nodes: Vec<Value>,
}

/// Code communities big enough for a Module concept, with a stable slug each.
fn communities(g: &Value, conf: &Value) -> Vec<Community> {
    let mut groups: BTreeMap<i64, Vec<Value>> = BTreeMap::new();
    let mut labels: HashMap<i64, String> = HashMap::new();
    for node in nodes(g) {
        let (Some(cid), Some(_)) = (node.get("community").and_then(Value::as_i64), node.get("source_file").and_then(Value::as_str)) else { continue };
        groups.entry(cid).or_default().push(node.clone());
        if let Some(name) = node.get("community_name").and_then(Value::as_str).filter(|n| !n.is_empty()) {
            labels.entry(cid).or_insert_with(|| name.to_owned());
        }
    }
    let min = conf_i64(conf, "min_community_nodes");
    let mut out = vec![];
    let mut taken = BTreeSet::new();
    for (cid, members) in groups {
        if (members.iter().filter(|n| is_code(n)).count() as i64) < min {
            continue;
        }
        let name = labels.get(&cid).cloned().unwrap_or_else(|| format!("Community {cid}"));
        let base = Some(a::slugify(&name)).filter(|s| !s.is_empty()).unwrap_or_else(|| format!("community-{cid}"));
        let slug = if taken.contains(&base) { format!("{base}-{cid}") } else { base };
        taken.insert(slug.clone());
        let files: BTreeSet<String> = members.iter().filter_map(|n| n["source_file"].as_str().map(str::to_owned)).collect();
        out.push(Community { cid, name, slug, files: files.into_iter().collect(), nodes: members });
    }
    out
}

/// The most connected code nodes by degree.
fn god_nodes(g: &Value, top: usize) -> Vec<(String, String, i64)> {
    let mut degree: HashMap<String, i64> = HashMap::new();
    for edge in links(g) {
        for end in ["source", "target"] {
            *degree.entry(text_of(&edge[end])).or_default() += 1;
        }
    }
    let code: HashMap<String, String> =
        nodes(g).iter().filter(|n| is_code(n)).map(|n| (text_of(&n["id"]), n.get("label").map_or_else(|| text_of(&n["id"]), text_of))).collect();
    let mut ranked: Vec<(i64, String)> = degree.into_iter().filter(|(i, d)| *d > 1 && code.contains_key(i)).map(|(i, d)| (d, i)).collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    ranked.into_iter().take(top).map(|(d, i)| (code[&i].clone(), i, d)).collect()
}

fn section(heading: &str, lines: &[String], empty: &str) -> String {
    format!("# {heading}\n{}\n\n", if lines.is_empty() { format!("- {empty}") } else { lines.join("\n") })
}

/// `front` with the recommended keys first, then `overrides` in order, then everything else.
fn head_first(front: &Map<String, Value>, overrides: Vec<(&str, Value)>) -> Map<String, Value> {
    let mut out = Map::new();
    for k in HEAD_KEYS {
        if let Some(v) = front.get(*k) {
            out.insert((*k).into(), v.clone());
        }
    }
    for (k, v) in &overrides {
        out.insert((*k).into(), v.clone());
    }
    for (k, v) in front {
        if !HEAD_KEYS.contains(&k.as_str()) && !overrides.iter().any(|(o, _)| o == k) {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

/// `file:location`, or the file alone for a file-level node whose location is null.
fn location(file: &str, node: &Value) -> String {
    match node.get("source_location") {
        Some(v) if project::truthy(Some(v)) => format!("{file}:{}", text_of(v)),
        _ => file.to_owned(),
    }
}

fn common_path(files: &[String]) -> String {
    if files.len() == 1 {
        return Path::new(&files[0]).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    }
    let split: Vec<Vec<&str>> = files.iter().map(|f| f.split('/').collect()).collect();
    let mut common = split[0].clone();
    for parts in &split[1..] {
        let n = common.iter().zip(parts).take_while(|(a, b)| a == b).count();
        common.truncate(n);
    }
    common.join("/")
}

type Plans = Vec<(PathBuf, BTreeSet<String>)>;

fn module_concepts(g: &Value, comms: &[Community], plans: &Plans, titles: &HashMap<PathBuf, String>) -> (Vec<Concept>, HashMap<String, Concept>) {
    let by_node: HashMap<String, usize> = comms.iter().enumerate().flat_map(|(i, c)| c.nodes.iter().map(move |n| (text_of(&n["id"]), i))).collect();
    let module_link: Vec<String> = comms.iter().map(|c| format!("[{}](/modules/{}.md)", c.name, c.slug)).collect();
    let mut edges: Vec<(BTreeSet<usize>, BTreeSet<usize>)> = vec![(BTreeSet::new(), BTreeSet::new()); comms.len()];
    for edge in links(g) {
        if let (Some(&s), Some(&d)) = (by_node.get(&text_of(&edge["source"])), by_node.get(&text_of(&edge["target"]))) {
            if s != d {
                let extracted = edge.get("confidence").is_none_or(|c| c == "EXTRACTED");
                if extracted {
                    edges[s].0.insert(d)
                } else {
                    edges[s].1.insert(d)
                };
            }
        }
    }
    let sorted_links = |set: &BTreeSet<usize>| {
        let mut slugs: Vec<(String, String)> = set.iter().map(|i| (comms[*i].slug.clone(), module_link[*i].clone())).collect();
        slugs.sort();
        slugs.into_iter().map(|(_, l)| format!("- {l}")).collect::<Vec<_>>()
    };
    let mut out = vec![];
    for (i, c) in comms.iter().enumerate() {
        let mut symbols = c.nodes.clone();
        symbols.sort_by_key(|n| (text_of(&n["source_file"]), n.get("source_location").filter(|v| project::truthy(Some(v))).map_or_else(String::new, text_of)));
        let files: BTreeSet<&String> = c.files.iter().collect();
        let backlinks: Vec<String> = plans
            .iter()
            .filter(|(_, f)| f.iter().any(|x| files.contains(x)))
            .map(|(d, _)| format!("- [{}](/features/{}.md)", titles[d], crate::stages::name(d)))
            .collect();
        let body = section("Files", &c.files.iter().map(|f| format!("- `{f}`")).collect::<Vec<_>>(), "none")
            + &section(
                "Symbols",
                &symbols.iter().map(|n| format!("- {} ({})", text_of(&n["label"]), location(&text_of(&n["source_file"]), n))).collect::<Vec<_>>(),
                "none",
            )
            + &section("Depends on", &sorted_links(&edges[i].0), "no EXTRACTED edges to other modules")
            + &section("Inferred", &sorted_links(&edges[i].1), "no INFERRED edges; treat any that appear as hints")
            + &section("Features", &backlinks, "no feature plan names these files");
        out.push(Concept::new(
            format!("modules/{}.md", c.slug),
            "Module",
            &c.name,
            &format!("Code community {}: {}", c.cid, c.files.join(", ")),
            &common_path(&c.files),
            &["module", "graph"],
            c.files.clone(),
            &body,
            Map::new(),
        ));
    }
    let mut module_of = HashMap::new();
    for (c, concept) in comms.iter().zip(&out) {
        for f in &c.files {
            module_of.insert(f.clone(), concept.clone());
        }
    }
    (out, module_of)
}

fn review_counts(feature: &Path) -> String {
    match std::fs::read_to_string(feature.join("review.md")) {
        Ok(text) => format!("Important: {}, Nit: {}", testing::count(&text, "Important"), testing::count(&text, "Nit")),
        Err(_) => "no review yet".into(),
    }
}

fn feature_status(feature: &Path) -> Res<Vec<String>> {
    let mut lines = vec![];
    for name in ["intent.md", "spec.md", "plan.md"] {
        let state = std::fs::read_to_string(feature.join(name)).map_or_else(|_| "missing".to_owned(), |t| a::status(&t).unwrap_or_else(|| "draft".into()));
        lines.push(format!("- {name}: {state}"));
    }
    let passed = testing::report(feature)?.is_some_and(|r| project::truthy(r.get("passed")));
    lines.push(format!("- test-report: {}", if passed { "passed" } else { "missing or failed" }));
    let envs: BTreeSet<String> = deploy::state(feature)?["deployments"].as_array().into_iter().flatten().map(|d| text_of(&d["env"])).collect();
    lines.push(format!("- deployed: {}", if envs.is_empty() { "nowhere".into() } else { envs.into_iter().collect::<Vec<_>>().join(", ") }));
    Ok(lines)
}

fn feature_concepts(ctx: &Ctx, plans: &Plans, titles: &HashMap<PathBuf, String>, module_of: &HashMap<String, Concept>) -> Res<Vec<Concept>> {
    let mut out = vec![];
    for (d, files) in plans {
        let intent = project::read_text(&d.join("intent.md"))?;
        let spec = std::fs::read_to_string(d.join("spec.md")).unwrap_or_default();
        let get = |h: &str| a::section(&intent, h).unwrap_or_default();
        let file_lines: Vec<String> =
            files.iter().map(|f| format!("- `{f}`{}", module_of.get(f).map_or_else(String::new, |m| format!(" in {}", m.link())))).collect();
        let rel = project::rel(ctx, d);
        let sources: Vec<String> =
            ["intent.md", "spec.md", "plan.md", "review.md"].iter().filter(|n| d.join(n).exists()).map(|n| format!("{rel}/{n}")).collect();
        let status = a::status(&intent).unwrap_or_else(|| "draft".into());
        let requirements = if spec.is_empty() { vec![] } else { vec![a::section(&spec, "Requirements").unwrap_or_default()] };
        let body = section("Problem", &[get("Problem")], "none")
            + &section("Outcome", &[get("Proposed outcome")], "none")
            + &section("Requirements", &requirements, "spec.md not written yet")
            + &section("Files", &file_lines, "plan.md not written yet")
            + &section("Review", &[format!("- {}", review_counts(d))], "none")
            + &section("Status", &feature_status(d)?, "none")
            + &section("Documents", &docs::documents(ctx, d)?, "none");
        let title = &titles[d];
        let first = a::first_line(&get("Problem"));
        out.push(Concept::new(
            format!("features/{}.md", crate::stages::name(d)),
            "Feature",
            title,
            if first.is_empty() { title } else { &first },
            &rel,
            &["feature", &status],
            sources,
            &body,
            Map::new(),
        ));
    }
    Ok(out)
}

fn hub_concepts(g: &Value, comms: &[Community], conf: &Value) -> Vec<Concept> {
    let all: HashMap<String, &Value> = nodes(g).iter().map(|n| (text_of(&n["id"]), n)).collect();
    let by_node: HashMap<String, &Community> = comms.iter().flat_map(|c| c.nodes.iter().map(move |n| (text_of(&n["id"]), c))).collect();
    let mut out = vec![];
    let mut taken: BTreeSet<String> = BTreeSet::new();
    let top = usize::try_from(conf_i64(conf, "god_nodes")).unwrap_or(0);
    for (label, id, degree) in god_nodes(g, top) {
        let empty = json!({});
        let node = all.get(&id).copied().unwrap_or(&empty);
        let base = Some(a::slugify(&label)).filter(|s| !s.is_empty()).unwrap_or_else(|| "hub".into());
        let slug = if taken.contains(&base) { format!("{base}-{}", taken.len()) } else { base };
        taken.insert(slug.clone());
        let module = by_node.get(&id);
        let src = node.get("source_file").map_or_else(String::new, text_of);
        let resource = if src.is_empty() { GRAPH_JSON.to_owned() } else { src.clone() };
        let body = section("Where", &[if src.is_empty() { "- not in the current graph".into() } else { format!("- `{}`", location(&src, node)) }], "none")
            + &section(
                "Module",
                &module.map(|m| vec![format!("- [{}](/modules/{}.md)", m.name, m.slug)]).unwrap_or_default(),
                "no module concept covers this node",
            )
            + &section("Why it matters", &[format!("- degree {degree}: many modules reach this symbol; changes here have a wide blast radius")], "none");
        let description = format!("God node with degree {degree}{}", if src.is_empty() { String::new() } else { format!(" in {src}") });
        out.push(Concept::new(format!("hubs/{slug}.md"), "Hub", &label, &description, &resource, &["hub", "graph"], vec![resource.clone()], &body, Map::new()));
    }
    out
}

fn first_sentence(text: &str) -> String {
    SENTENCE.split(text).next().unwrap_or(text).to_owned()
}

fn lesson_concepts(ctx: &Ctx) -> Res<Vec<Concept>> {
    let path = project::home(ctx).join("lessons.md");
    let Ok(text) = std::fs::read_to_string(&path) else { return Ok(vec![]) };
    let mut rows: Vec<(String, usize, String)> = vec![];
    let mut per_day: HashMap<String, usize> = HashMap::new();
    for c in LESSON_LINE.captures_iter(&text) {
        let n = per_day.entry(c[1].to_owned()).or_default();
        *n += 1;
        rows.push((c[1].to_owned(), *n, c[2].trim().to_owned()));
    }
    let rel = project::rel(ctx, &path);
    let firsts: Vec<String> = rows.iter().map(|(_, _, t)| first_sentence(t)).collect();
    let repo_name = ctx.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut out = vec![];
    for (i, (date, n, text)) in rows.iter().enumerate() {
        let older: Vec<usize> = (0..i).filter(|j| firsts[*j].chars().count() >= 20 && text.contains(&firsts[*j])).collect();
        let mut extra = Map::new();
        if let Some(j) = older.last() {
            extra.insert("supersedes".into(), format!("/lessons/{}-{}.md", rows[*j].0, rows[*j].1).into());
        }
        let body = section("Lesson", &[format!("- {date}: {text}")], "none")
            + &section("Scope", &[format!("- repository `{repo_name}`; recorded by the maintain stage")], "none");
        let title: String = firsts[i].chars().take(80).collect();
        out.push(Concept::new(format!("lessons/{date}-{n}.md"), "Lesson", &title, text, &rel, &["lesson", date], vec![rel.clone()], &body, extra));
    }
    Ok(out)
}

fn band_concepts(ctx: &Ctx) -> Res<Vec<Concept>> {
    let readings = maintain::readings(ctx, None)?;
    let rel = project::rel(ctx, &project::home(ctx).join("bands.toml"));
    let mut out = vec![];
    for (metric, band) in maintain::bands(ctx)? {
        let mut merged = verdict(json!({"window": 30, "tiers": ["log", "diagnose", "propose"], "bad": "both"}));
        if let Value::Object(b) = band {
            merged.extend(b);
        }
        let window = pyjson::number(&merged["window"]);
        let bad = text_of(&merged["bad"]);
        let tiers: Vec<String> = merged["tiers"].as_array().into_iter().flatten().map(text_of).collect();
        let latest: Vec<String> =
            readings.iter().find(|(n, _)| *n == metric).and_then(|(_, v)| v.last()).map(|v| vec![format!("- {}", pyjson::float(*v))]).unwrap_or_default();
        let body = section("Band", &[format!("- window: {window}"), format!("- tiers: {}", tiers.join(", ")), format!("- bad side: {bad}")], "none")
            + &section("Latest reading", &latest, "no readings yet");
        out.push(Concept::new(
            format!("bands/{}.md", a::slugify(&metric)),
            "Control Band",
            &metric,
            &format!("Western Electric band on {metric}; bad side {bad}, window {window}"),
            &rel,
            &["band", "maintain"],
            vec![rel.clone()],
            &body,
            Map::new(),
        ));
    }
    Ok(out)
}

/// Written by the run (the volatile frontmatter plus provenance), never part of a concept's content identity.
const RUN_KEYS: &[&str] = &["status", "generated", "verified", "stale_after", "source_commit", "sources", "_raw"];

fn content_keys(new: &Map<String, Value>, existing: Option<&Map<String, Value>>) -> Vec<String> {
    let mut keys: BTreeSet<String> = new.keys().cloned().collect();
    if let Some(e) = existing {
        keys.extend(e.keys().cloned());
    }
    keys.into_iter().filter(|k| !RUN_KEYS.contains(&k.as_str())).collect()
}

/// Content identity: the builder's keys (present on either side) plus the body; run-written fields never count.
fn signature(front: &Map<String, Value>, body: &str, keys: &[String]) -> String {
    let picked: BTreeMap<&String, Value> = keys.iter().map(|k| (k, front.get(k).cloned().unwrap_or(Value::Null))).collect();
    serde_json::to_string(&picked).unwrap_or_default() + body.trim_start_matches('\n')
}

/// Last commit date per source path from one `git log --name-only` over all of them; uncommitted paths fall back to now.
fn last_modified(ctx: &Ctx, sources: &[String]) -> HashMap<String, String> {
    let mut args = vec!["log", "--format=%cI", "--name-only", "--"];
    args.extend(sources.iter().map(String::as_str));
    let out = project::run_git(ctx, &args);
    let now = project::now_iso();
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut stamp = now.clone();
    if out.code == 0 {
        for line in out.stdout.lines().map(str::trim) {
            if ISO_LINE.is_match(line) {
                stamp = line.to_owned();
            } else if !line.is_empty() {
                seen.entry(line.to_owned()).or_insert_with(|| stamp.clone());
            }
        }
    }
    sources.iter().map(|s| (s.clone(), seen.get(s).cloned().unwrap_or_else(|| now.clone()))).collect()
}

/// sha256 prefix per repo-relative source path, hashed at most once per refresh; None when the file is gone.
struct Digests<'a> {
    root: &'a Path,
    seen: HashMap<String, Option<String>>,
}

impl Digests<'_> {
    fn get(&mut self, rel: &str) -> Option<String> {
        let root = self.root;
        self.seen
            .entry(rel.to_owned())
            .or_insert_with(|| {
                let path = root.join(rel);
                path.is_file().then(|| docs::sha256(&std::fs::read(&path).unwrap_or_default()).chars().take(16).collect())
            })
            .clone()
    }
}

fn sources_changed(front: &Map<String, Value>, sources: &[String], digests: &mut Digests) -> bool {
    let recorded: HashMap<String, Value> = front
        .get("sources")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|s| s.is_object())
        .map(|s| (text_of(&s["resource"]), s["digest"].clone()))
        .collect();
    sources.iter().any(|rel| recorded.get(rel).cloned().unwrap_or(Value::Null) != digests.get(rel).map_or(Value::Null, Value::String))
}

struct Run {
    commit: String,
    stamp: String,
    by: String,
    stale_after: String,
    modified: HashMap<String, String>,
}

/// Frontmatter plus body; `reset` (a source changed) drops the concept back to draft, a body-only change keeps its status.
fn render_concept(c: &Concept, existing: Option<&Map<String, Value>>, run: &Run, digests: &mut Digests, reset: bool) -> String {
    let status = if reset || existing.is_none() { json!("draft") } else { existing.and_then(|e| e.get("status")).cloned().unwrap_or(json!("draft")) };
    let mut overrides = vec![("status", status), ("generated", json!({"by": run.by, "at": run.stamp}))];
    if let Some(v) = existing.and_then(|e| e.get("verified")).filter(|v| project::truthy(Some(v))) {
        overrides.push(("verified", v.clone()));
    }
    let sources: Vec<Value> = c
        .sources
        .iter()
        .map(|src| {
            let stem = Path::new(src).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            json!({"id": stem, "resource": src, "last_modified": run.modified.get(src).cloned().unwrap_or_default(), "digest": digests.get(src).unwrap_or_else(|| "missing".into())})
        })
        .collect();
    overrides.extend([("stale_after", json!(run.stale_after)), ("source_commit", json!(run.commit)), ("sources", Value::Array(sources))]);
    dump_frontmatter(&head_first(&c.front, overrides)) + "\n" + &c.body
}

/// `text` cut to at most `limit` characters on a word boundary, with "…" appended when cut.
fn shorten(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let head: String = text.chars().take(limit + 1).collect();
    let cut = if head.contains(' ') { head.rsplit_once(' ').map_or(head.as_str(), |(h, _)| h).to_owned() } else { text.chars().take(limit).collect() };
    cut.trim_end().to_owned() + "…"
}

fn index_lines(entries: &[&Concept], basename: bool, top: &str) -> String {
    let mut ordered: Vec<&&Concept> = entries.iter().collect();
    ordered.sort_by_key(|e| e.title().to_lowercase());
    let shown: Vec<&&Concept> = if top.is_empty() { ordered.clone() } else { ordered.iter().take(INDEX_ENTRIES).copied().collect() };
    let mut lines: Vec<String> = shown
        .iter()
        .map(|e| {
            let target = if basename { Path::new(&e.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() } else { e.path.clone() };
            let description = text_of(&e.front["description"]);
            format!("* [{}]({target}) - {}", e.title(), if top.is_empty() { description } else { shorten(&description, INDEX_DESCRIPTION) })
        })
        .collect();
    if ordered.len() > shown.len() {
        lines.push(format!("* … {} more in [{top}/index.md]({top}/index.md)", ordered.len() - shown.len()));
    }
    if lines.is_empty() { "* none yet".into() } else { lines.join("\n") }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().collect::<String>() + c.as_str())
}

pub fn write_indexes(ctx: &Ctx, home: &Path, concepts: &[Concept]) -> Res<()> {
    let grouped = |d: &str| concepts.iter().filter(|c| c.path.split('/').next() == Some(d)).collect::<Vec<_>>();
    let mut parts = vec![];
    for d in DIRS {
        let group = grouped(d);
        project::write_text(&home.join(d).join("index.md"), &format!("# {}\n\n{}\n", capitalize(d), index_lines(&group, true, "")))?;
        parts.push(format!("# {}\n{}", capitalize(d), index_lines(&group, false, d)));
    }
    let title = format!("{} knowledge", ctx.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let text = a::render(&ctx.templates().join("knowledge").join("index.md"), &[("title", &title), ("sections", &parts.join("\n\n"))])?;
    project::write_text(&home.join("index.md"), &text)
}

fn append_log(ctx: &Ctx, entries: &[String]) -> Res<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let path = bundle_dir(ctx)?.join("log.md");
    let today = project::today();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(_) => a::render(&ctx.templates().join("knowledge").join("log.md"), &[("date", &today)])?,
    };
    let block = entries.iter().map(|e| format!("* {e}")).collect::<Vec<_>>().join("\n");
    let heading = format!("## {today}\n");
    let new = if text.contains(&heading) {
        text.replacen(&heading, &format!("{heading}{block}\n"), 1)
    } else {
        let (title, rest) = text.split_once('\n').unwrap_or((&text, ""));
        format!("{title}\n\n{heading}{block}\n{}", if rest.trim().is_empty() { String::new() } else { format!("\n{}", rest.trim_start_matches('\n')) })
    };
    project::write_text(&path, &new)
}

/// Concept files nothing generated any more: tombstone when every source is confirmed gone, else keep and report.
fn reconcile(ctx: &Ctx, home: &Path, concepts: &[Concept], run: &Run, log: &mut Vec<String>) -> Res<(usize, Vec<String>)> {
    let generated: BTreeSet<&String> = concepts.iter().map(|c| &c.path).collect();
    let titles: HashMap<String, &Concept> = concepts.iter().map(|c| (c.title(), c)).collect();
    let (mut tombstoned, mut unresolved) = (0, vec![]);
    let mut files: Vec<PathBuf> = DIRS
        .iter()
        .flat_map(|d| std::fs::read_dir(home.join(d)).into_iter().flatten().flatten().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        .collect();
    files.sort();
    for path in files {
        let rel = path.strip_prefix(home).unwrap_or(&path).to_string_lossy().into_owned();
        if path.file_name().is_some_and(|n| n == "index.md") || generated.contains(&rel) {
            continue;
        }
        let (mut front, _) = split_document(&project::read_text(&path)?);
        if front.get("status") == Some(&json!("deprecated")) {
            continue;
        }
        let sources: Vec<String> = front
            .get("sources")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|s| s.get("resource").and_then(Value::as_str).map(str::to_owned))
            .collect();
        let inside: Vec<&String> = sources.iter().filter(|s| !s.starts_with('/') && !s.split('/').any(|p| p == "..")).collect();
        let dir = path.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let derived = DERIVED.contains(&dir.as_str());
        if !derived && (inside.is_empty() || inside.len() != sources.len() || inside.iter().any(|s| ctx.root.join(s).exists())) {
            unresolved.push(rel);
            continue;
        }
        let replacement = front.get("title").map(text_of).and_then(|t| titles.get(&t).copied());
        front.remove("stale_after");
        let tomb = head_first(
            &front,
            vec![("status", json!("deprecated")), ("generated", json!({"by": run.by, "at": run.stamp})), ("source_commit", json!(run.commit))],
        );
        let short: String = run.commit.chars().take(12).collect();
        let body = section(
            "Deprecated",
            &[
                format!("- sources removed by commit `{short}`: {}", inside.iter().map(|s| format!("`{s}`")).collect::<Vec<_>>().join(", ")),
                replacement.map_or_else(|| "- no replacement concept; kept so incoming links still resolve".into(), |r| format!("- replacement: {}", r.link())),
            ],
            "none",
        );
        project::write_text(&path, &(dump_frontmatter(&tomb) + "\n" + &body))?;
        let title = front.get("title").map_or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(), text_of);
        log.push(format!("**Deprecation**: [{title}](/{rel})."));
        tombstoned += 1;
    }
    Ok((tombstoned, unresolved))
}

/// A concept the refresh rewrites: its frontmatter on disk, whether a source changed (reset to draft) and whether the log says so.
struct Todo<'a> {
    concept: &'a Concept,
    existing: Option<Map<String, Value>>,
    changed: bool,
    noteworthy: bool,
}

pub fn refresh(ctx: &Ctx) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    let conf = cfg(ctx)?;
    let home = bundle_dir(ctx)?;
    std::fs::create_dir_all(&home).or_else(|e| fail(format!("cannot create {}: {e}", home.display())))?;
    let previous = read_state(ctx)?;
    let commit = project::head_commit(ctx);
    let st = staleness(ctx, &conf, &previous)?;
    let clean = previous.get("commit").is_some_and(|c| !c.is_null()) && st["reasons"].as_array().is_some_and(|r| !r.is_empty());
    if st["graph_commit"].as_str() != Some(commit.as_str()) {
        graph::write(ctx, &ignore_list(&conf))?;
    }
    let g = load_graph(ctx)?;
    let comms = communities(&g, &conf);
    let mut plans: Plans = vec![];
    let mut titles: HashMap<PathBuf, String> = HashMap::new();
    for d in project::features(ctx) {
        plans.push((d.clone(), build::planned_files(&d)?.into_iter().collect()));
        titles.insert(d.clone(), a::title(&project::read_text(&d.join("intent.md"))?));
    }
    let (modules, module_of) = module_concepts(&g, &comms, &plans, &titles);
    let mut concepts = feature_concepts(ctx, &plans, &titles, &module_of)?;
    concepts.extend(modules.iter().cloned());
    concepts.extend(hub_concepts(&g, &comms, &conf));
    concepts.extend(lesson_concepts(ctx)?);
    concepts.extend(band_concepts(ctx)?);
    let stamp = project::now_iso();
    let days = conf_i64(&conf, "stale_after_days");
    let stale_after = project::iso(project::parse_iso(&stamp).unwrap_or(0) + days * 86_400);
    let mut run = Run { commit: commit.clone(), stamp: stamp.clone(), by: format!("sdlc/{}", plugin_version(ctx)), stale_after, modified: HashMap::new() };
    let mut digests = Digests { root: &ctx.root, seen: HashMap::new() };
    let mut todo: Vec<Todo> = vec![];
    for c in &concepts {
        let existing = std::fs::read_to_string(home.join(&c.path)).ok().map(|t| split_document(&t));
        let keys = content_keys(&c.front, existing.as_ref().map(|e| &e.0));
        let same = existing.as_ref().is_some_and(|(f, b)| !f.contains_key("_raw") && signature(f, b, &keys) == signature(&c.front, &c.body, &keys));
        let changed = existing.as_ref().is_none_or(|(f, _)| sources_changed(f, &c.sources, &mut digests));
        if !(same && !changed && !clean) {
            let noteworthy = existing.is_none() || changed || !same;
            todo.push(Todo { concept: c, existing: existing.map(|e| e.0), changed, noteworthy });
        }
    }
    if !todo.is_empty() {
        let all: BTreeSet<String> = todo.iter().flat_map(|t| t.concept.sources.iter().cloned()).collect();
        run.modified = last_modified(ctx, &all.into_iter().collect::<Vec<_>>());
    }
    let (mut created, mut updated, mut log) = (0, 0, vec![]);
    for Todo { concept: c, existing, changed, noteworthy } in &todo {
        project::write_text(&home.join(&c.path), &render_concept(c, existing.as_ref(), &run, &mut digests, *changed))?;
        if *noteworthy {
            log.push(format!("**{}**: {}.", if existing.is_some() { "Update" } else { "Creation" }, c.link()));
            if existing.is_some() {
                updated += 1
            } else {
                created += 1
            };
        }
    }
    let (tombstoned, unresolved) = reconcile(ctx, &home, &concepts, &run, &mut log)?;
    write_indexes(ctx, &home, &concepts)?;
    append_log(ctx, &log)?;
    let counts = bundle_counts(&concept_files(ctx)?, &stamp);
    let consumed = g.get("built_at_commit").cloned().unwrap_or(Value::Null);
    let fresh_graph = consumed != previous.get("graph_commit").cloned().unwrap_or(Value::Null);
    let mut files: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (c, m) in comms.iter().zip(&modules) {
        for rel in &c.files {
            files.entry(rel.clone()).or_default().push(m.path.clone());
        }
    }
    let updates = if clean { 1 } else { previous.get("updates").and_then(Value::as_i64).unwrap_or(0) + i64::from(fresh_graph) };
    write_state(ctx, verdict(json!({"commit": commit, "graph_commit": consumed, "updates": updates, "ts": stamp, "files": files})))?;
    let communities_seen: BTreeSet<String> = nodes(&g).iter().filter_map(|n| n.get("community").filter(|c| !c.is_null()).map(|c| c.to_string())).collect();
    let behind_now = st["bundle_behind"].as_i64().unwrap_or(-1);
    for (name, value) in [
        ("knowledge_nodes", nodes(&g).len() as f64),
        ("knowledge_communities", communities_seen.len() as f64),
        ("knowledge_stale", counts["stale"].as_f64().unwrap_or(0.0)),
        ("knowledge_unverified", counts["unverified"].as_f64().unwrap_or(0.0)),
        ("knowledge_behind", behind_now as f64),
    ] {
        maintain::ingest(ctx, Some(name), Some(value))?;
    }
    Ok(verdict(json!({
        "ok": true, "concepts": concepts.len(), "created": created, "updated": updated, "tombstoned": tombstoned, "unresolved": unresolved,
        "source_commit": commit, "bundle": project::rel(ctx, &home), "path": home, "rebuild": if clean { "clean" } else { "incremental" },
    })))
}

// --- consumers: concept lookup, conformance check, publish ---

pub fn concept_files(ctx: &Ctx) -> Res<Vec<PathBuf>> {
    let home = bundle_dir(ctx)?;
    let mut out = vec![];
    let mut stack = vec![home];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "md") && p.file_name().is_some_and(|n| n != "index.md" && n != "log.md") {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Project-relative module concept paths describing `rel`, from the file map the last refresh recorded (one small read).
pub fn concepts_for(ctx: &Ctx, rel: &str) -> Res<Vec<String>> {
    if !enabled(ctx)? {
        return Ok(vec![]);
    }
    let bundle = bundle_name(&cfg(ctx)?);
    let state = read_state(ctx)?;
    Ok(state.get("files").and_then(|f| f.get(rel)).and_then(Value::as_array).into_iter().flatten().map(|c| format!("{bundle}/{}", text_of(c))).collect())
}

/// Three separate lists: official OKF v0.2 conformance (the only one that fails), organisational policy, trust tiers.
pub fn check(ctx: &Ctx) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    let home = bundle_dir(ctx)?;
    let files = concept_files(ctx)?;
    let (mut conformance, mut policy) = (vec![], vec![]);
    let mut tiers = verdict(json!({"unverified": 0, "machine-confirmed": 0, "human-reviewed": 0}));
    let now = project::now_iso();
    for path in &files {
        let rel = path.strip_prefix(&home).unwrap_or(path).to_string_lossy().into_owned();
        let (front, _) = split_document(&project::read_text(path)?);
        if front.is_empty() {
            conformance.push(format!("{rel}: no parseable YAML frontmatter block"));
            continue;
        }
        if front.contains_key("_raw") && !front.contains_key("type") {
            conformance.push(format!("{rel}: frontmatter is not parseable YAML"));
            continue;
        }
        if !front.get("type").and_then(Value::as_str).is_some_and(|t| !t.trim().is_empty()) {
            conformance.push(format!("{rel}: missing or empty `type`"));
            continue;
        }
        let actors: Vec<String> = verified_events(&front).iter().map(|e| e.get("by").map_or_else(String::new, text_of)).collect();
        let tier = if actors.iter().any(|x| x.starts_with("human:")) {
            "human-reviewed"
        } else if actors.is_empty() {
            "unverified"
        } else {
            "machine-confirmed"
        };
        tiers[tier] = json!(tiers[tier].as_i64().unwrap_or(0) + 1);
        policy.extend(policy_findings(&front, &actors, &now).into_iter().map(|f| format!("{rel}: {f}")));
    }
    let mut out = verdict(json!({"ok": conformance.is_empty(), "conformance": conformance, "policy": policy, "trust": tiers, "concepts": files.len()}));
    if !conformance.is_empty() {
        let first: Vec<&String> = conformance.iter().take(3).collect();
        out.insert(
            "reason".into(),
            format!(
                "{} conformance finding(s) (OKF v0.2 SPEC.md section 11): {}",
                conformance.len(),
                first.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("; ")
            )
            .into(),
        );
    }
    Ok(out)
}

/// Organisational rules, stricter than the spec and reported apart from it.
fn policy_findings(front: &Map<String, Value>, actors: &[String], now: &str) -> Vec<String> {
    let mut out: Vec<String> =
        ["title", "generated", "source_commit"].iter().filter(|k| !project::truthy(front.get(**k))).map(|k| format!("missing `{k}` (policy)")).collect();
    let status = front.get("status").map_or_else(|| "stable".to_owned(), text_of);
    if status == "draft" && actors.iter().any(|x| x.starts_with("human:")) {
        out.push("draft concept carries a human: verified event; only an accept may write one (policy)".into());
    }
    if status == "stable" && is_stale(front, now) {
        out.push(format!("stable concept past stale_after {} (policy)", front.get("stale_after").map_or_else(|| "None".into(), text_of)));
    }
    for actor in actors {
        if !ACTOR.is_match(actor) {
            out.push(format!("verified.by {} does not follow the actor convention (policy)", pyjson::repr(actor)));
        }
    }
    out
}

/// OKF actor convention: human:<id>, process:<id> or <producer>/<version>; a bare name is a human.
pub fn as_actor(name: &str) -> String {
    if name.starts_with("human:") || name.starts_with("process:") || name.contains('/') { name.to_owned() } else { format!("human:{}", a::slugify(name)) }
}

/// Append a verification event to the feature's concept; only a human: actor (the approval at `build accept`) promotes it to stable.
pub fn publish(ctx: &Ctx, feature: &Path, actor: &str) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    let rel = format!("features/{}.md", crate::stages::name(feature));
    let path = bundle_dir(ctx)?.join(&rel);
    refresh(ctx)?;
    if !path.exists() {
        return fail_with(format!("no concept generated for {}; run `sdlc knowledge refresh`", crate::stages::name(feature)), json!({"concept": rel}));
    }
    let (mut front, body) = split_document(&project::read_text(&path)?);
    let who = as_actor(actor);
    let mut events = verified_events(&front);
    events.push(json!({"by": who, "at": project::now_iso()}));
    let status = if who.starts_with("human:") { json!("stable") } else { front.get("status").cloned().unwrap_or(json!("draft")) };
    front.insert("status".into(), status.clone());
    front.insert("verified".into(), Value::Array(events));
    project::write_text(&path, &(dump_frontmatter(&front) + "\n" + &body))?;
    let title = front.get("title").map_or_else(|| crate::stages::name(feature), text_of);
    append_log(ctx, &[format!("**Update**: [{title}](/{rel}) verified by {who}.")])?;
    Ok(verdict(json!({"ok": true, "concept": rel, "actor": who, "status": status})))
}

// --- session start and the post-commit work ---

/// The session-start line about the knowledge layer; None when the layer is off.
pub fn session_note(ctx: &Ctx) -> Res<Option<String>> {
    if !enabled(ctx)? {
        return Ok(None);
    }
    let conf = cfg(ctx)?;
    let repointed = repoint_hook(ctx)?;
    let v = bootstrap(ctx, !project::truthy(conf.get("auto_install")), false)?;
    let steps: Vec<Value> = v["steps"].as_array().cloned().unwrap_or_default();
    let bundle = bundle_name(&conf);
    let quiet = steps.iter().all(|s| s["state"] == "present" || s["state"] == "skipped");
    let mut text = if quiet {
        format!("sdlc knowledge: all present; read {bundle}/index.md first.")
    } else {
        let lines: Vec<String> = steps
            .iter()
            .map(|s| {
                let (name, state, detail) = (text_of(&s["name"]), text_of(&s["state"]), text_of(&s["detail"]));
                if state != "present" && state != "skipped" && !detail.is_empty() { format!("{name}: {state} ({detail})") } else { format!("{name}: {state}") }
            })
            .collect();
        let mut t = format!("sdlc knowledge bootstrap ({}): {}", text_of(&v["mode"]), lines.join("; "));
        if let Some(reason) = v.get("reason").and_then(Value::as_str) {
            t.push_str(&format!(". {reason}"));
        }
        if v["ok"] == true {
            t.push_str(&format!(" Read {bundle}/index.md first."));
        }
        t
    };
    if repointed {
        text.push_str(" post-commit block repointed at this plugin's path.");
    }
    Ok(Some(text + " `sdlc knowledge status` reports how far each index is behind HEAD."))
}

fn git_dirs(ctx: &Ctx) -> Option<(PathBuf, PathBuf)> {
    let git = project::git(ctx, &["rev-parse", "--absolute-git-dir"]);
    let common = project::git(ctx, &["rev-parse", "--git-common-dir"]);
    if git.is_empty() || common.is_empty() {
        return None;
    }
    let common = ctx.root.join(common);
    Some((PathBuf::from(&git).canonicalize().ok()?, common.canonicalize().ok()?))
}

fn pending_path(ctx: &Ctx) -> Option<PathBuf> {
    git_dirs(ctx).map(|(git, _)| git.join("sdlc").join("refresh-pending"))
}

/// A newer commit's post-commit run has taken over: the pending marker names another commit.
pub fn superseded(ctx: &Ctx, head: &str) -> bool {
    pending_path(ctx).and_then(|p| std::fs::read_to_string(p).ok()).is_some_and(|t| t.trim() != head)
}

fn log_line(ctx: &Ctx, line: &str) {
    let path = ctx.home_dir().join(".cache").join("sdlc-knowledge.log");
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let _ = project::write_text(&path, &format!("{old}[sdlc knowledge] {line}\n"));
}

/// The post-commit work, run in the background by the one-line hook block: skipped for a checkpoint's own commit
/// (SDLC_SKIP_HOOK), a linked worktree, a rebase or merge, and a commit that changed only the bundle or the graph;
/// otherwise the graph is rebuilt, the run gives way to a newer commit's, and the bundle is refreshed and committed.
pub fn post_commit(ctx: &Ctx) -> Res<()> {
    if !enabled(ctx)? || ctx.env.get("SDLC_SKIP_HOOK") == Some("1") || ctx.env.get("GRAPHIFY_SKIP_HOOK") == Some("1") {
        return Ok(());
    }
    let Some((git, common)) = git_dirs(ctx) else { return Ok(()) };
    if git != common || ["rebase-merge", "rebase-apply", "MERGE_HEAD"].iter().any(|m| git.join(m).exists()) {
        return Ok(());
    }
    let conf = cfg(ctx)?;
    let bundle = format!("{}/", bundle_name(&conf));
    let diff = project::run_git(ctx, &["diff", "--name-only", "HEAD~1", "HEAD"]);
    let changed = if diff.code == 0 { diff.stdout } else { project::git(ctx, &["show", "--name-only", "--format=", "HEAD"]) };
    let lines: Vec<&str> = changed.lines().collect();
    if !lines.is_empty() && lines.iter().all(|l| l.starts_with(&bundle) || l.starts_with("graphify-out/")) {
        return Ok(());
    }
    let head = project::head_commit(ctx);
    project::write_text(&git.join("sdlc").join("refresh-pending"), &format!("{head}\n"))?;
    log_line(ctx, &format!("{} refresh after {head}", project::now_iso()));
    graph::write(ctx, &ignore_list(&conf))?;
    if superseded(ctx, &head) {
        log_line(ctx, &format!("refresh after {head} superseded by a newer commit"));
        return Ok(());
    }
    let result = cli::main(&["knowledge", "refresh"], ctx).map_err(|e| project::blocked(e.to_string(), Value::Null))?;
    if result.get("ok") != Some(&Value::Bool(true)) {
        log_line(ctx, &format!("refresh after {head} failed: {}", result.get("reason").map_or_else(String::new, text_of)));
    }
    Ok(())
}
