//! How far the graph and the bundle are behind HEAD, and `knowledge status`.

use super::*;
use crate::project::{self, Ctx, Res, verdict};
use crate::pyjson::str_of as text_of;
use crate::{docs, gortex, graph};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

pub fn graph_commit(ctx: &Ctx) -> Option<String> {
    graph::built_at(&std::fs::read_to_string(graph_path(ctx)).ok()?)
}

pub(super) fn verified_events(front: &Map<String, Value>) -> Vec<Value> {
    match front.get("verified") {
        Some(Value::Object(e)) => vec![Value::Object(e.clone())],
        Some(Value::Array(list)) => list.iter().filter(|e| e.is_object()).cloned().collect(),
        _ => vec![],
    }
}

pub(super) fn is_stale(front: &Map<String, Value>, now: &str) -> bool {
    front.get("stale_after").map_or_else(|| "9".to_owned(), text_of).as_str() < now
}

/// How far a recorded commit is behind HEAD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Behind {
    /// Commits since, leaving out those that touch only exempt paths.
    Commits(i64),
    /// Git cannot resolve the commit: a shallow clone, a rebase, or a file from another history.
    NotInHistory,
    /// Git answered something that is not a count.
    Unreadable(String),
}

impl Behind {
    pub fn count(&self) -> Option<i64> {
        match self {
            Behind::Commits(n) => Some(*n),
            _ => None,
        }
    }
}

/// Commits from `since` to HEAD, leaving out those that touch only `ignore` paths; nothing recorded is 0 behind.
pub(super) fn behind(ctx: &Ctx, since: Option<&str>, ignore: &[String]) -> Behind {
    let Some(since) = since.filter(|s| !s.is_empty()) else { return Behind::Commits(0) };
    let range = format!("{since}..HEAD");
    let excludes: Vec<String> = ignore.iter().map(|p| format!(":(exclude){p}")).collect();
    let mut args = vec!["rev-list", "--count", range.as_str()];
    if !ignore.is_empty() {
        args.extend(["--", "."]);
        args.extend(excludes.iter().map(String::as_str));
    }
    let out = project::run_git(ctx, &args);
    if out.code != 0 {
        return Behind::NotInHistory;
    }
    out.stdout.trim().parse().map_or_else(|_| Behind::Unreadable(format!("`git rev-list --count {range}` printed {:?}", out.stdout.trim())), Behind::Commits)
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
pub(super) fn in_repo(ctx: &Ctx, path: &str) -> Option<String> {
    let path = Path::new(path);
    let rel = if path.is_absolute() { path.strip_prefix(&ctx.root).ok()? } else { path };
    if rel.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return None;
    }
    let rel = rel.to_string_lossy().into_owned();
    (!rel.is_empty()).then_some(rel)
}

/// The cheap part of status: how far each index is behind HEAD, and why a refresh or a clean rebuild is due.
#[derive(Debug, Clone)]
pub(super) struct Staleness {
    pub graph_commit: Option<String>,
    pub graph_behind: Behind,
    pub bundle_commit: Option<String>,
    pub bundle_behind: Behind,
    pub updates: i64,
    /// Every reason status is not ok, the `clean` ones included.
    pub reasons: Vec<String>,
    /// Why the next refresh rewrites every concept.
    pub clean: Vec<String>,
}

/// How far each index is behind HEAD (commits touching only `exempt_paths` left out), and, apart from that, why a clean
/// rebuild is due (`clean`: unknown history, unreadable state, the clean_every cadence). Being behind is the normal
/// state between stage boundaries, so it never forces a clean rebuild.
pub(super) fn staleness(ctx: &Ctx, conf: &Value, state: &State) -> Res<Staleness> {
    let gcommit = graph_commit(ctx);
    let exempt = exempt_paths(ctx)?;
    let bundle_commit = state.commit.clone();
    let graph_behind = behind(ctx, gcommit.as_deref(), &exempt);
    let bundle_behind = behind(ctx, bundle_commit.as_deref(), &exempt);
    let updates = state.updates;
    let (max_behind, clean_every) = (conf_i64(conf, "max_behind"), conf_i64(conf, "clean_every"));
    let bundle = bundle_name(conf);
    let unknown = |commit: &str, what: &str, fix: &str| {
        format!(
            "recorded commit {} is not in this repository's history (shallow clone, rebase or a {what} from another history); run `{fix}`",
            commit.chars().take(12).collect::<String>()
        )
    };
    let (mut reasons, mut clean): (Vec<String>, Vec<String>) = (vec![], vec![]);
    match (&gcommit, &graph_behind) {
        (None, _) => reasons.push(format!("{GRAPH_JSON} missing or without built_at_commit; run `sdlc knowledge bootstrap`")),
        (Some(c), Behind::NotInHistory) => reasons.push(unknown(c, "graph", "sdlc knowledge refresh")),
        (Some(_), Behind::Unreadable(why)) => reasons.push(format!("cannot tell how far the graph is behind HEAD: {why}")),
        (Some(_), Behind::Commits(n)) if *n > max_behind => {
            reasons.push(format!("graph is {n} commits behind HEAD (max_behind {max_behind}); run `sdlc knowledge refresh` to rebuild {GRAPH_JSON}"))
        }
        _ => {}
    }
    if let Some(err) = &state.error {
        clean.push(format!("{bundle}/.state.json unreadable ({err}); run `sdlc knowledge refresh` to rewrite it"));
    } else {
        match (&bundle_commit, &bundle_behind) {
            (None, _) => reasons.push(format!("{bundle} has no .state.json; run `sdlc knowledge refresh`")),
            (Some(c), Behind::NotInHistory) => clean.push(unknown(c, "bundle", "sdlc knowledge refresh")),
            (Some(_), Behind::Unreadable(why)) => reasons.push(format!("cannot tell how far the bundle is behind HEAD: {why}")),
            (Some(_), Behind::Commits(n)) if *n > max_behind => {
                reasons.push(format!("bundle is {n} commits behind HEAD (max_behind {max_behind}); run `sdlc knowledge refresh`"))
            }
            _ => {}
        }
    }
    if updates >= clean_every {
        clean.push(format!("{updates} refreshes since the last clean rebuild (clean_every {clean_every}); the next refresh rewrites every concept"));
    }
    reasons.extend(clean.iter().cloned());
    Ok(Staleness { graph_commit: gcommit, graph_behind, bundle_commit, bundle_behind, updates, reasons, clean })
}

/// Concepts in the bundle, and how many are past `stale_after`, never verified, and draft.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Counts {
    pub concepts: usize,
    pub stale: usize,
    pub unverified: usize,
    pub draft: usize,
}

/// Count `files`; a concept file that cannot be read is an error naming it, never a concept with no frontmatter.
pub(super) fn bundle_counts(files: &[PathBuf], now: &str) -> Res<Counts> {
    let mut counts = Counts::default();
    for path in files {
        let (front, _) = split_document(&project::read_text(path)?);
        counts.concepts += 1;
        counts.stale += usize::from(is_stale(&front, now));
        counts.unverified += usize::from(verified_events(&front).is_empty());
        counts.draft += usize::from(front.get("status") == Some(&json!("draft")));
    }
    Ok(counts)
}

pub fn status(ctx: &Ctx) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    let conf = cfg(ctx)?;
    let st = staleness(ctx, &conf, &read_state(ctx)?)?;
    let reasons = &st.reasons;
    let counts = bundle_counts(&concept_files(ctx)?, &project::now_iso())?;
    let bundle = json!({
        "commit": st.bundle_commit, "behind": st.bundle_behind.count(), "updates": st.updates,
        "concepts": counts.concepts, "stale": counts.stale, "unverified": counts.unverified, "draft": counts.draft,
    });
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
        "graph": {"commit": st.graph_commit, "behind": st.graph_behind.count()},
        "bundle": bundle,
        "archify": {"installed": present, "version": version, "min_version": min_version},
        "rebuild": if st.clean.is_empty() { "incremental" } else { "clean" },
        "reasons": reasons,
        "notes": notes,
    }));
    if let Some((state, _)) = gortex_state {
        out.insert("gortex".into(), state);
    }
    if !reasons.is_empty() {
        out.insert("reason".into(), reasons.join("; ").into());
    }
    Ok(out)
}
