//! Bootstrap: check and, unless `check`, install what is missing, in a fixed order; and the session-start note.

use super::hook::*;
use super::*;
use crate::artifacts as a;
use crate::project::{self, Ctx, Res, Verdict, verdict};
use crate::pyjson::str_of as text_of;
use crate::step::{Presence, Step, Stop};
use crate::{docs, gortex, graph, packs};
use serde_json::{Value, json};

pub(super) fn graph_present(ctx: &Ctx, _: &Value) -> Step<Presence> {
    Ok(if graph_path(ctx).exists() { Presence::Yes(None) } else { Presence::No })
}

pub(super) fn build_graph(ctx: &Ctx, conf: &Value) -> Step<String> {
    let out = graph::write(ctx, &ignore_list(conf))?;
    Ok(format!("{GRAPH_JSON} built at {}", out["commit"].as_str().unwrap_or("").chars().take(12).collect::<String>()))
}

/// Built when the index exists and was made from the current graph or an earlier one in its history: a pack rebuilds the
/// graph at HEAD on demand, which leaves the bundle behind (refreshed at the next boundary), not missing.
pub(super) fn bundle_present(ctx: &Ctx, _: &Value) -> Step<Presence> {
    let consumed = read_state(ctx)?.get("graph_commit").and_then(Value::as_str).filter(|c| !c.is_empty()).map(str::to_owned);
    let from_this_graph = match (consumed, graph_commit(ctx)) {
        (Some(consumed), Some(graph)) => consumed == graph || project::run_git(ctx, &["merge-base", "--is-ancestor", &consumed, &graph]).code == 0,
        _ => false,
    };
    let built = bundle_dir(ctx)?.join("index.md").exists() && from_this_graph;
    Ok(if built { Presence::Yes(None) } else { Presence::No })
}

pub(super) fn build_bundle(ctx: &Ctx, conf: &Value) -> Step<String> {
    refresh(ctx)?;
    Ok(bundle_name(conf))
}

pub(super) fn pointer_block(ctx: &Ctx, conf: &Value) -> Res<String> {
    a::render(&ctx.templates().join("knowledge").join("claude-pointer.md"), &[("bundle", &bundle_name(conf))])
}

pub(super) fn pointer_present(ctx: &Ctx, conf: &Value) -> Step<Presence> {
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

pub(super) fn write_pointer(ctx: &Ctx, conf: &Value) -> Step<String> {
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

pub(super) type Probe = fn(&Ctx, &Value) -> Step<Presence>;
pub(super) type Install = fn(&Ctx, &Value) -> Step<String>;

/// One bootstrap step: how to tell it is in place, how to install it, the state and detail it reports, and how to update a present tool.
pub(super) struct StepDef {
    name: &'static str,
    present: Probe,
    install: Install,
    done: &'static str,
    detail: &'static str,
    update: Option<Install>,
    /// Installs hooks or an MCP server, which Claude Code loads only at session start: deferred unless `wire`.
    wiring: bool,
}

pub(super) const STEPS: &[StepDef] = &[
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
