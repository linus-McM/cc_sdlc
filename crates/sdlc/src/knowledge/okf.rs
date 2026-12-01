//! Consumers of the bundle: concept lookup, the OKF conformance check and publish.

use super::refresh::append_log;
use super::staleness::*;
use super::*;
use crate::artifacts as a;
use crate::project::{self, Ctx, Res, fail_with, verdict};
use crate::pyjson;
use crate::pyjson::str_of as text_of;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub(super) fn re(p: &str) -> Regex {
    Regex::new(p).expect("a valid pattern")
}

pub(super) static ACTOR: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:(human|process):\S+|\S+/\S+)$"));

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
pub(super) fn policy_findings(front: &Map<String, Value>, actors: &[String], now: &str) -> Vec<String> {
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
