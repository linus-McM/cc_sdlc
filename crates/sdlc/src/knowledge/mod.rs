//! The knowledge layer: the code graph (.sdlc/graph.json, built by `graph`) plus an OKF v0.2 bundle (sdlc/knowledge/).
//!
//! Public mechanics: bootstrap, status, refresh, check, publish, unhook. Every one is a no-op verdict when the layer is
//! off (`[knowledge] enabled = false` or SDLC_KNOWLEDGE=off). Nothing here calls an LLM.

mod bootstrap;
mod concepts;
mod frontmatter;
mod hook;
mod okf;
mod refresh;
mod staleness;

pub use bootstrap::{OPTIONAL, bootstrap, brief, session_note};
pub use concepts::{Concept, plugin_version};
pub use frontmatter::{dump_frontmatter, parse_frontmatter, split_document};
pub use hook::{hooks_dir, post_commit, remove_block, unhook};
pub use okf::{as_actor, check, concept_files, concepts_for, publish};
pub use refresh::{INDEX_DESCRIPTION, INDEX_ENTRIES, KNOWLEDGE_METRICS, brief_refresh, refresh, write_indexes};
pub use staleness::{exempt_paths, graph_commit, status};

use crate::graph;
use crate::project::{self, Ctx, Res, Verdict, verdict};
use crate::pyjson::str_of as text_of;
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub const POINTER_START: &str = "<!-- sdlc-knowledge-start -->";
pub const POINTER_END: &str = "<!-- sdlc-knowledge-end -->";
pub const GRAPH_JSON: &str = graph::GRAPH_JSON;

pub fn skipped() -> Verdict {
    verdict(json!({"ok": true, "skipped": "knowledge disabled"}))
}

pub fn enabled(ctx: &Ctx) -> Res<bool> {
    project::layer_on(ctx, "SDLC_KNOWLEDGE", &["knowledge", "enabled"])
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

/// `.state.json` as the last refresh that changed something wrote it.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct State {
    /// HEAD when the bundle was written; None before the first refresh.
    pub commit: Option<String>,
    /// The graph's `built_at_commit` the bundle was built from.
    pub graph_commit: Option<String>,
    /// Refreshes that consumed a new graph since the last clean rebuild.
    pub updates: i64,
    /// Repo-relative source path -> the module concepts that describe it.
    pub files: Option<Value>,
    /// Why the file exists but cannot be read; every other field is then empty.
    pub error: Option<String>,
}

impl State {
    fn from_json(data: &Value) -> Self {
        let text = |key: &str| data.get(key).and_then(Value::as_str).map(str::to_owned);
        Self {
            commit: text("commit"),
            graph_commit: text("graph_commit"),
            updates: data.get("updates").and_then(Value::as_i64).unwrap_or(0),
            files: data.get("files").cloned(),
            error: None,
        }
    }

    /// Whether a refresh recorded a commit here.
    pub fn recorded(&self) -> bool {
        self.error.is_none() && self.commit.is_some()
    }
}

/// `.state.json`, with `error` set when it exists but cannot be read: never a failure in a hook. A later no-op
/// refresh's `commit` and `graph_commit` (see `checked_path`) override the recorded ones.
fn read_state(ctx: &Ctx) -> Res<State> {
    let mut state = match project::read_json(&state_path(ctx)?, json!({})) {
        Ok(data) => State::from_json(&data),
        Err(b) => return Ok(State { error: Some(text_of(&b.verdict["reason"])), ..State::default() }),
    };
    if let Ok(Value::Object(checked)) = project::read_json(&checked_path(ctx), json!({})) {
        if state.commit.is_some() && checked.get("state_commit").and_then(Value::as_str) == state.commit.as_deref() {
            if let Some(v) = checked.get("commit") {
                state.commit = v.as_str().map(str::to_owned);
            }
            if let Some(v) = checked.get("graph_commit") {
                state.graph_commit = v.as_str().map(str::to_owned);
            }
        }
    }
    Ok(state)
}

/// Rewrite `.state.json` with this refresh's fields, keeping any key an older or newer version wrote.
fn write_state(ctx: &Ctx, fields: Map<String, Value>) -> Res<()> {
    let path = state_path(ctx)?;
    let mut state = match project::read_json(&path, json!({})) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    state.remove("_error");
    state.extend(fields);
    project::write_json(&path, &Value::Object(state))
}

pub(super) fn conf_i64(conf: &Value, key: &str) -> i64 {
    conf.get(key).and_then(Value::as_i64).unwrap_or(0)
}

pub(super) fn ignore_list(conf: &Value) -> Vec<String> {
    project::strings(conf.get("ignore"))
}
