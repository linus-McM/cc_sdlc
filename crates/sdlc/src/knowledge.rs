//! The knowledge layer: the code graph (.sdlc/graph.json, built by `graph`) plus an OKF v0.2 bundle (sdlc/knowledge/).
//!
//! Public mechanics: bootstrap, status, refresh, check, publish, unhook. Every one is a no-op verdict when the layer is
//! off (`[knowledge] enabled = false` or SDLC_KNOWLEDGE=off). Nothing here calls an LLM.

use crate::artifacts as a;
use crate::project::{self, Ctx, Opts, Res, Verdict, fail, fail_with, verdict};
use crate::{build, deploy, docs, gortex, graph, maintain, packs, pyjson, testing};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub const POINTER_START: &str = "<!-- sdlc-knowledge-start -->";
pub const POINTER_END: &str = "<!-- sdlc-knowledge-end -->";
const FENCE: &str = "---";
pub const GRAPH_JSON: &str = graph::GRAPH_JSON;
/// The first line of the post-commit block versions before 1.3 installed; `remove_block` takes it out.
const BLOCK_START: &str = "# sdlc-knowledge-start";
/// `gortex githook`'s block: it runs in the foreground on every commit, checkpoints included, and the daemon already keeps
/// the graph current, so sdlc never installs it and says so when it is there.
const GORTEX_HOOK_MARKER: &str = "# gortex-managed:post-commit:begin";
const GORTEX_HOOK_NOTE: &str = "a `gortex githook` post-commit block runs on every sdlc checkpoint commit and the Gortex daemon keeps its graph current without it: run `gortex githook uninstall post-commit`";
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
static BLOCK_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)\n?# sdlc-knowledge-start.*?# sdlc-knowledge-end\n"));
static LESSON_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^- (\d{4}-\d{2}-\d{2}): (.+)$"));
static SENTENCE: LazyLock<Regex> = LazyLock::new(|| re(r"[;.]\s|\s—\s"));
static ISO_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"^\d{4}-\d{2}-\d{2}T[\d:]+[+-Z][\d:]*$"));
static ACTOR: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:(human|process):\S+|\S+/\S+)$"));

pub fn skipped() -> Verdict {
    verdict(json!({"ok": true, "skipped": "knowledge disabled"}))
}

pub fn enabled(ctx: &Ctx) -> Res<bool> {
    project::layer_on(ctx, "SDLC_KNOWLEDGE", &["knowledge", "enabled"])
}

// --- YAML subset: scalars, flat lists, {k: v} maps and lists of maps; everything OKF emits ---

use crate::pyjson::str_of as text_of;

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
    let conf = project::get(&*project::config(ctx)?, &["knowledge"]).cloned().unwrap_or_default();
    project::relative_dir("[knowledge] bundle", &text_of(&conf["bundle"]))?;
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

/// Where a refresh that changed nothing records the commit it checked: untracked (under `.sdlc/`), so it writes nothing
/// the checkpoint would commit. It applies only while `.state.json` still names the commit it was written against.
fn checked_path(ctx: &Ctx) -> PathBuf {
    ctx.root.join(graph::OUT_DIR).join("knowledge-checked.json")
}

/// `.state.json`, or `{"_error": reason}` when it exists but cannot be read: never a failure in a hook. A later no-op
/// refresh's `commit` and `graph_commit` (see `checked_path`) override the recorded ones.
fn read_state(ctx: &Ctx) -> Res<Map<String, Value>> {
    let path = state_path(ctx)?;
    let mut state = match project::read_json(&path, json!({})) {
        Ok(Value::Object(m)) => m,
        Ok(_) => Map::new(),
        Err(b) => return Ok(project::verdict(json!({"_error": b.verdict["reason"]}))),
    };
    if let Ok(Value::Object(checked)) = project::read_json(&checked_path(ctx), json!({})) {
        if state.get("commit").is_some_and(|c| !c.is_null()) && checked.get("state_commit") == state.get("commit") {
            for key in ["commit", "graph_commit"] {
                if let Some(v) = checked.get(key) {
                    state.insert(key.into(), v.clone());
                }
            }
        }
    }
    Ok(state)
}

fn write_state(ctx: &Ctx, fields: Map<String, Value>) -> Res<()> {
    let mut state = read_state(ctx)?;
    state.remove("_error");
    state.extend(fields);
    project::write_json(&state_path(ctx)?, &Value::Object(state))
}

/// Git's hooks directory as git resolves it (`git rev-parse --git-path hooks`: core.hooksPath from any config level, the
/// common dir of a linked worktree); the common dir's `hooks` when git cannot say.
pub fn hooks_dir(ctx: &Ctx) -> PathBuf {
    let out = project::run_git(ctx, &["rev-parse", "--git-path", "hooks"]);
    let path = out.stdout.trim();
    if out.code == 0 && !path.is_empty() {
        return ctx.root.join(path);
    }
    project::common_dir(&ctx.root).unwrap_or_else(|| ctx.root.join(".git")).join("hooks")
}

fn post_commit_path(ctx: &Ctx) -> PathBuf {
    hooks_dir(ctx).join("post-commit")
}

// --- the retired git post-commit block ---

/// Remove the sdlc block an older version installed in the post-commit hook, leaving everything else; true when one was
/// there. Written whole, so a hook script git is running right now keeps reading the old file; a symlinked hook (a
/// shared hooks repo) is written at its target, so the link stays.
pub fn remove_block(ctx: &Ctx) -> Res<bool> {
    let hook = post_commit_path(ctx);
    let hook = std::fs::canonicalize(&hook).unwrap_or(hook);
    let Ok(text) = std::fs::read_to_string(&hook) else { return Ok(false) };
    if !text.contains(BLOCK_START) {
        return Ok(false);
    }
    let left = BLOCK_RE.replace_all(&text, "\n").into_owned();
    if left == text {
        return Ok(false);
    }
    let mode = std::fs::metadata(&hook).map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions())).ok();
    project::write_whole(&hook, &(left.trim_end_matches('\n').to_owned() + "\n"))?;
    if let Some(mode) = mode {
        let _ = std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(mode));
    }
    Ok(true)
}

pub fn unhook(ctx: &Ctx) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    let removed = remove_block(ctx)?;
    Ok(verdict(json!({"ok": true, "removed": removed, "path": post_commit_path(ctx), "next": "the sdlc post-commit block is gone"})))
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
    let out = project::run_cmd(ctx, argv, Opts::long());
    if out.code != 0 || !ok() {
        let err = out.stderr.trim();
        let tail = project::tail(err, 200);
        return Err(Stop::Failed(format!("{} exited {}: {}", argv.join(" "), out.code, if tail.is_empty() { "expected result missing" } else { &tail })));
    }
    Ok(argv.join(" "))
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

/// Built when the index exists and was made from the current graph or an earlier one in its history: a pack rebuilds the
/// graph at HEAD on demand, which leaves the bundle behind (refreshed at the next boundary), not missing.
fn bundle_present(ctx: &Ctx, _: &Value) -> Step<Presence> {
    let consumed = read_state(ctx)?.get("graph_commit").and_then(Value::as_str).filter(|c| !c.is_empty()).map(str::to_owned);
    let from_this_graph = match (consumed, graph_commit(ctx)) {
        (Some(consumed), Some(graph)) => consumed == graph || project::run_git(ctx, &["merge-base", "--is-ancestor", &consumed, &graph]).code == 0,
        _ => false,
    };
    let built = bundle_dir(ctx)?.join("index.md").exists() && from_this_graph;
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
    /// Installs hooks or an MCP server, which Claude Code loads only at session start: deferred unless `wire`.
    wiring: bool,
}

const STEPS: &[StepDef] = &[
    StepDef {
        name: "archify",
        present: docs::archify_present,
        install: docs::install_archify,
        done: "installed",
        detail: "Archify skill; install: npx -y skills add tt-a1i/archify --skill archify --agent claude-code --global --copy --yes",
        update: None,
        wiring: false,
    },
    StepDef { name: "graph", present: graph_present, install: build_graph, done: "built", detail: GRAPH_JSON, update: None, wiring: false },
    StepDef {
        name: "repomix",
        present: packs::repomix_present,
        install: packs::install_repomix,
        done: "installed",
        detail: "repomix on PATH",
        update: Some(packs::update_repomix),
        wiring: false,
    },
    StepDef { name: "bundle", present: bundle_present, install: build_bundle, done: "built", detail: "OKF bundle", update: None, wiring: false },
    StepDef { name: "claude_md", present: pointer_present, install: write_pointer, done: "built", detail: "CLAUDE.md pointer", update: None, wiring: false },
    StepDef {
        name: "gortex",
        present: gortex::binary_present,
        install: gortex::install_binary,
        done: "installed",
        detail: "pinned gortex binary",
        update: None,
        wiring: false,
    },
    StepDef {
        name: "gortex_setup",
        present: gortex::setup_present,
        install: gortex::install_setup,
        done: "installed",
        detail: "Gortex wired into Claude Code (gortex install)",
        update: None,
        wiring: true,
    },
    StepDef {
        name: "gortex_track",
        present: gortex::track_present,
        install: gortex::install_track,
        done: "installed",
        detail: "project tracked by Gortex",
        update: None,
        wiring: false,
    },
];
/// Documents, packs and Gortex are layers on top; the graph and bundle never wait for them.
pub const OPTIONAL: &[&str] = &["archify", "repomix", "gortex", "gortex_setup", "gortex_track"];

/// Check every step and, unless `check`, install what is missing. `wire` lets a step that installs hooks or an MCP
/// server run; without it (any run inside a Claude Code session) that step is `deferred` and the verdict carries
/// `restart_needed` and the command for the user, because a session loads hooks and MCP servers only when it starts.
pub fn bootstrap(ctx: &Ctx, check: bool, update: bool, wire: bool) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    let conf = cfg(ctx)?;
    let mut steps: Vec<Value> = vec![];
    let mut failed = false;
    let mut deferred = false;
    for StepDef { name, present, install, done: done_state, detail: default, update: refresh_tool, wiring } in STEPS {
        if failed {
            steps.push(json!({"name": name, "state": "skipped", "detail": "earlier step failed"}));
            continue;
        }
        let outcome: Step<(String, String)> = (|| {
            Ok(match present(ctx, &conf)? {
                Presence::Yes(_) if update && !check && refresh_tool.is_some() => ("updated".into(), refresh_tool.expect("checked")(ctx, &conf)?),
                Presence::Yes(detail) => ("present".into(), detail.unwrap_or_else(|| (*default).to_owned())),
                Presence::No | Presence::Stale(_) if check => ("missing".into(), (*default).to_owned()),
                Presence::No | Presence::Stale(_) if *wiring && !wire => {
                    deferred = true;
                    ("deferred".into(), "not wired mid-session: Claude Code loads hooks and MCP servers only when a session starts".to_owned())
                }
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
    if deferred {
        out.insert("restart_needed".into(), true.into());
        out.insert("restart_command".into(), gortex::install_command(ctx).into());
        out.insert("next".into(), "ask the user to run restart_command in a terminal, then restart Claude Code".into());
    }
    let mut notes = vec![];
    if !check {
        let removed = remove_block(ctx).unwrap_or_else(|e| {
            notes.push(format!("could not remove the old sdlc block from {}: {e}", post_commit_path(ctx).display()));
            false
        });
        out.insert("removed_post_commit".into(), removed.into());
    }
    if std::fs::read_to_string(post_commit_path(ctx)).is_ok_and(|t| t.contains(GORTEX_HOOK_MARKER)) {
        notes.push(GORTEX_HOOK_NOTE.to_owned());
    }
    if !notes.is_empty() {
        out.insert("notes".into(), json!(notes));
    }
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

/// Paths whose commits never make the graph or the bundle stale, because sdlc writes them itself: the bundle, `.sdlc/`,
/// the `[maintain] metrics` file, the SDLC home and `[checkpoint] paths`. Shared by `status` and the packs.
pub fn exempt_paths(ctx: &Ctx) -> Res<Vec<String>> {
    let conf = project::config(ctx)?;
    let mut out = vec![format!("{}/", bundle_name(&cfg(ctx)?)), format!("{}/", graph::OUT_DIR)];
    out.extend(in_repo(ctx, project::s(&conf, &["maintain", "metrics"])));
    if let Some(home) = in_repo(ctx, &project::home(ctx).to_string_lossy()) {
        out.push(format!("{}/", home.trim_end_matches('/')));
    }
    out.extend(project::strings(project::get(&conf, &["checkpoint", "paths"])).iter().filter_map(|p| in_repo(ctx, p)));
    Ok(out)
}

/// `path` relative to the repository root, or None when it is empty or lies outside it (git refuses such a pathspec).
fn in_repo(ctx: &Ctx, path: &str) -> Option<String> {
    let path = Path::new(path);
    let rel = if path.is_absolute() { path.strip_prefix(&ctx.root).ok()? } else { path };
    if rel.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return None;
    }
    let rel = rel.to_string_lossy().into_owned();
    (!rel.is_empty()).then_some(rel)
}

/// The cheap part of status: how far each index is behind HEAD (commits touching only `exempt_paths` left out), and,
/// apart from that, why a clean rebuild is due (`clean`: unknown history, unreadable state, the clean_every cadence).
/// Being behind is the normal state between stage boundaries, so it never forces a clean rebuild.
fn staleness(ctx: &Ctx, conf: &Value, state: &Map<String, Value>) -> Res<Map<String, Value>> {
    let gcommit = graph_commit(ctx);
    let exempt = exempt_paths(ctx)?;
    let bundle_commit = state.get("commit").and_then(Value::as_str).map(str::to_owned);
    let graph_behind = behind(ctx, gcommit.as_deref(), &exempt);
    let bundle_behind = behind(ctx, bundle_commit.as_deref(), &exempt);
    let updates = state.get("updates").and_then(Value::as_i64).unwrap_or(0);
    let (max_behind, clean_every) = (conf_i64(conf, "max_behind"), conf_i64(conf, "clean_every"));
    let bundle = bundle_name(conf);
    let unknown = |commit: &str, what: &str, fix: &str| {
        format!(
            "recorded commit {} is not in this repository's history (shallow clone, rebase or a {what} from another history); run `{fix}`",
            commit.chars().take(12).collect::<String>()
        )
    };
    let (mut reasons, mut clean): (Vec<String>, Vec<String>) = (vec![], vec![]);
    match (&gcommit, graph_behind) {
        (None, _) => reasons.push(format!("{GRAPH_JSON} missing or without built_at_commit; run `sdlc knowledge bootstrap`")),
        (Some(c), None) => reasons.push(unknown(c, "graph", "sdlc knowledge refresh")),
        (Some(_), Some(n)) if n > max_behind => {
            reasons.push(format!("graph is {n} commits behind HEAD (max_behind {max_behind}); run `sdlc knowledge refresh` to rebuild {GRAPH_JSON}"))
        }
        _ => {}
    }
    if let Some(err) = state.get("_error") {
        clean.push(format!("{bundle}/.state.json unreadable ({}); run `sdlc knowledge refresh` to rewrite it", text_of(err)));
    } else {
        match (&bundle_commit, bundle_behind) {
            (None, _) => reasons.push(format!("{bundle} has no .state.json; run `sdlc knowledge refresh`")),
            (Some(c), None) => clean.push(unknown(c, "bundle", "sdlc knowledge refresh")),
            (Some(_), Some(n)) if n > max_behind => {
                reasons.push(format!("bundle is {n} commits behind HEAD (max_behind {max_behind}); run `sdlc knowledge refresh`"))
            }
            _ => {}
        }
    }
    if updates >= clean_every {
        clean.push(format!("{updates} refreshes since the last clean rebuild (clean_every {clean_every}); the next refresh rewrites every concept"));
    }
    reasons.extend(clean.iter().cloned());
    Ok(verdict(json!({
        "graph_commit": gcommit, "graph_behind": graph_behind, "bundle_commit": bundle_commit, "bundle_behind": bundle_behind,
        "updates": updates, "reasons": reasons, "clean": clean,
    })))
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
    let min_version = text_of(&project::get(&*project::config(ctx)?, &["docs", "min_version"]).cloned().unwrap_or(json!("")));
    let version = if present { docs::version(ctx) } else { None };
    let mut notes: Vec<String> = vec![];
    if present && docs::version_tuple(version.as_deref()) < docs::version_tuple(Some(&min_version)) {
        notes.push(format!("archify {} is older than [docs] min_version {min_version}", version.clone().unwrap_or_else(|| "of unknown version".into())));
    }
    let gortex_state = gortex::status(ctx)?;
    if let Some((_, extra)) = &gortex_state {
        notes.extend(extra.iter().cloned());
    }
    let mut out = verdict(json!({
        "ok": reasons.is_empty(),
        "graph": {"commit": st["graph_commit"], "behind": st["graph_behind"]},
        "bundle": bundle,
        "archify": {"installed": present, "version": version, "min_version": min_version},
        "rebuild": if st["clean"].as_array().is_none_or(Vec::is_empty) { "incremental" } else { "clean" },
        "reasons": reasons,
        "notes": notes,
    }));
    if let Some((state, _)) = gortex_state {
        out.insert("gortex".into(), state);
    }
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

fn module_concepts(g: &Value, comms: &[Community], plans: &Plans, titles: &HashMap<PathBuf, String>) -> (Vec<Concept>, HashMap<String, String>) {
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
            module_of.insert(f.clone(), concept.link());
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
        lines.push(format!("- {name}: {}", crate::stages::artifact_state(feature, name)));
    }
    let passed = testing::report(feature)?.is_some_and(|r| project::truthy(r.get("passed")));
    lines.push(format!("- test-report: {}", if passed { "passed" } else { "missing or failed" }));
    let envs: BTreeSet<String> = deploy::state(feature)?["deployments"].as_array().into_iter().flatten().map(|d| text_of(&d["env"])).collect();
    lines.push(format!("- deployed: {}", if envs.is_empty() { "nowhere".into() } else { envs.into_iter().collect::<Vec<_>>().join(", ") }));
    Ok(lines)
}

fn feature_concepts(ctx: &Ctx, plans: &Plans, titles: &HashMap<PathBuf, String>, module_of: &HashMap<String, String>) -> Res<Vec<Concept>> {
    let mut out = vec![];
    for (d, files) in plans {
        let intent = project::read_text(&d.join("intent.md"))?;
        let spec = std::fs::read_to_string(d.join("spec.md")).unwrap_or_default();
        let get = |h: &str| a::section(&intent, h).unwrap_or_default();
        let file_lines: Vec<String> =
            files.iter().map(|f| format!("- `{f}`{}", module_of.get(f).map_or_else(String::new, |link| format!(" in {link}")))).collect();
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
    let repo_name = project::file_name(&ctx.root);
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
        let merged = maintain::band(Some(&band));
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

/// Write the top index and one per directory; true when any of them changed.
pub fn write_indexes(ctx: &Ctx, home: &Path, concepts: &[Concept]) -> Res<bool> {
    let grouped = |d: &str| concepts.iter().filter(|c| c.path.split('/').next() == Some(d)).collect::<Vec<_>>();
    let mut parts = vec![];
    let mut changed = false;
    for d in DIRS {
        let group = grouped(d);
        changed |= put(&home.join(d).join("index.md"), &format!("# {}\n\n{}\n", capitalize(d), index_lines(&group, true, "")))?;
        parts.push(format!("# {}\n{}", capitalize(d), index_lines(&group, false, d)));
    }
    let title = format!("{} knowledge", project::file_name(&ctx.root));
    let text = a::render(&ctx.templates().join("knowledge").join("index.md"), &[("title", &title), ("sections", &parts.join("\n\n"))])?;
    Ok(put(&home.join("index.md"), &text)? || changed)
}

/// Replace `path` whole with `text` unless it already holds exactly that; true when it wrote.
fn put(path: &Path, text: &str) -> Res<bool> {
    if std::fs::read_to_string(path).is_ok_and(|t| t == text) {
        return Ok(false);
    }
    if let Some(dir) = path.parent() {
        project::make_dir(dir)?;
    }
    project::write_whole(path, text)?;
    Ok(true)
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
    project::write_whole(&path, &new)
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
        project::write_whole(&path, &(dump_frontmatter(&tomb) + "\n" + &body))?;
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
    let _lock = lock(ctx)?;
    project::make_dir(&home)?;
    let previous = read_state(ctx)?;
    let commit = project::head_commit(ctx);
    let st = staleness(ctx, &conf, &previous)?;
    let clean = previous.get("commit").is_some_and(|c| !c.is_null()) && st["clean"].as_array().is_some_and(|r| !r.is_empty());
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
    let module_paths: Vec<String> = modules.iter().map(|m| m.path.clone()).collect();
    concepts.extend(modules);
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
        put(&home.join(&c.path), &render_concept(c, existing.as_ref(), &run, &mut digests, *changed))?;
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
    let indexes_changed = write_indexes(ctx, &home, &concepts)?;
    append_log(ctx, &log)?;
    let consumed = g.get("built_at_commit").cloned().unwrap_or(Value::Null);
    let fresh_graph = consumed != previous.get("graph_commit").cloned().unwrap_or(Value::Null);
    let mut files: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (c, path) in comms.iter().zip(&module_paths) {
        for rel in &c.files {
            files.entry(rel.clone()).or_default().push(path.clone());
        }
    }
    let unrecorded = previous.contains_key("_error") || previous.get("commit").is_none_or(Value::is_null);
    let changed = clean || unrecorded || !todo.is_empty() || tombstoned > 0 || indexes_changed || previous.get("files") != Some(&json!(files));
    if changed {
        let updates = if clean { 1 } else { previous.get("updates").and_then(Value::as_i64).unwrap_or(0) + i64::from(fresh_graph) };
        write_state(ctx, verdict(json!({"commit": commit, "graph_commit": consumed, "updates": updates, "ts": stamp, "files": files})))?;
        let counts = bundle_counts(&concept_files(ctx)?, &stamp);
        let communities_seen: BTreeSet<String> = nodes(&g).iter().filter_map(|n| n.get("community").filter(|c| !c.is_null()).map(|c| c.to_string())).collect();
        let behind_now = st["bundle_behind"].as_i64().unwrap_or(-1);
        let metrics = ctx.root.join(KNOWLEDGE_METRICS);
        project::private_dir(&ctx.root.join(graph::OUT_DIR))?;
        for (name, value) in [
            ("knowledge_nodes", nodes(&g).len() as f64),
            ("knowledge_communities", communities_seen.len() as f64),
            ("knowledge_stale", counts["stale"].as_f64().unwrap_or(0.0)),
            ("knowledge_unverified", counts["unverified"].as_f64().unwrap_or(0.0)),
            ("knowledge_behind", behind_now as f64),
        ] {
            project::append_jsonl(&metrics, &json!({"metric": name, "value": value, "ts": project::today()}))?;
        }
    }
    let state_commit = if changed { json!(commit) } else { recorded_commit(ctx) };
    project::private_dir(&ctx.root.join(graph::OUT_DIR))?;
    project::write_json(&checked_path(ctx), &json!({"state_commit": state_commit, "commit": commit, "graph_commit": consumed}))?;
    Ok(verdict(json!({
        "ok": true, "concepts": concepts.len(), "created": created, "updated": updated, "tombstoned": tombstoned, "unresolved": unresolved,
        "changed": changed, "source_commit": commit, "bundle": project::rel(ctx, &home), "path": home,
        "rebuild": if clean { "clean" } else { "incremental" },
    })))
}

/// A refresh verdict cut to what a boundary's verdict needs: whether it ran, why not, and what it changed.
pub fn brief_refresh(v: Verdict) -> Verdict {
    v.into_iter().filter(|(k, _)| ["ok", "reason", "skipped", "changed", "created", "updated", "tombstoned", "rebuild"].contains(&k.as_str())).collect()
}

/// The `commit` `.state.json` itself records, without the no-op override `read_state` applies.
fn recorded_commit(ctx: &Ctx) -> Value {
    state_path(ctx).ok().and_then(|p| project::read_json(&p, json!({})).ok()).and_then(|s| s.get("commit").cloned()).unwrap_or(Value::Null)
}

/// Knowledge metrics readings: sdlc's own, under `.sdlc/`, never in the user's `[maintain] metrics` file.
pub const KNOWLEDGE_METRICS: &str = ".sdlc/knowledge-metrics.jsonl";

/// The refresh lock: held while a refresh writes, released on drop. One older than `STALE_LOCK` is a crashed run's.
struct RefreshLock(PathBuf);

const STALE_LOCK: std::time::Duration = std::time::Duration::from_secs(600);

impl Drop for RefreshLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Take `<git_dir>/sdlc/refresh.lock` (create_new, so exactly one process wins); a refusal while another refresh holds it.
fn lock(ctx: &Ctx) -> Res<Option<RefreshLock>> {
    use std::io::Write;
    let Some(dir) = project::git_dir(&ctx.root) else { return Ok(None) };
    let path = dir.join("sdlc").join("refresh.lock");
    project::make_dir(path.parent().unwrap_or(&dir))?;
    for _ in 0..2 {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut fh) => {
                let _ = writeln!(fh, "{}", std::process::id());
                return Ok(Some(RefreshLock(path)));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let age = std::fs::metadata(&path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).unwrap_or_default();
                if age < STALE_LOCK {
                    return fail(format!(
                        "another knowledge refresh holds {} ({}s old); run `sdlc knowledge refresh` once it finishes",
                        path.display(),
                        age.as_secs()
                    ));
                }
                let _ = std::fs::remove_file(&path);
            }
            Err(e) => return fail(format!("cannot create {}: {e}", path.display())),
        }
    }
    fail(format!("cannot take {}", path.display()))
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
        out.push(format!("stable concept past stale_after {} (policy)", front.get("stale_after").map_or_else(|| "(unset)".into(), text_of)));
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
    project::write_whole(&path, &(dump_frontmatter(&front) + "\n" + &body))?;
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
    let removed = remove_block(ctx)?;
    let v = bootstrap(ctx, !project::truthy(conf.get("auto_install")), false, false)?;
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
        if let Some(cmd) = v.get("restart_command").and_then(Value::as_str) {
            t.push_str(&format!(". To wire Gortex, the user runs `{cmd}` in a terminal and restarts Claude Code"));
        }
        if v["ok"] == true {
            t.push_str(&format!(" Read {bundle}/index.md first."));
        }
        t
    };
    if removed {
        text.push_str(" Removed the old sdlc post-commit block: the bundle now refreshes at stage boundaries.");
    }
    Ok(Some(text + " `sdlc knowledge status` reports how far each index is behind HEAD."))
}

/// `sdlc hook post-commit`, which only an older install's git hook block still calls: the knowledge refresh runs at stage
/// boundaries now, so this removes that block and returns without touching the graph or the bundle.
pub fn post_commit(ctx: &Ctx) -> Res<()> {
    remove_block(ctx).map(|_| ())
}
