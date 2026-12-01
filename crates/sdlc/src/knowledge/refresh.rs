//! refresh: graph.json + sdlc artifacts -> OKF bundle.

use super::concepts::*;
use super::staleness::*;
use super::*;
use crate::artifacts as a;
use crate::project::{self, Ctx, Res, Verdict, fail, verdict};
use crate::pyjson::str_of as text_of;
use crate::{build, docs, graph};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub(super) const DIRS: &[&str] = &["features", "modules", "hubs", "lessons", "bands"];
/// Entries per section in the top index; the sub-index lists the rest.
pub const INDEX_ENTRIES: usize = 15;
/// Characters of each description in the top index, cut on a word boundary.
pub const INDEX_DESCRIPTION: usize = 90;
/// Concepts whose existence is a graph property, tombstoned as soon as the graph stops producing them.
pub(super) const DERIVED: &[&str] = &["hubs"];

pub(super) static ISO_LINE: LazyLock<Regex> = LazyLock::new(|| project::regex(r"^\d{4}-\d{2}-\d{2}T[\d:]+[+-Z][\d:]*$"));

/// Written by the run (the volatile frontmatter plus provenance), never part of a concept's content identity.
pub(super) const RUN_KEYS: &[&str] = &["status", "generated", "verified", "stale_after", "source_commit", "sources", "_raw"];

pub(super) fn content_keys(new: &Map<String, Value>, existing: Option<&Map<String, Value>>) -> Vec<String> {
    let mut keys: BTreeSet<String> = new.keys().cloned().collect();
    if let Some(e) = existing {
        keys.extend(e.keys().cloned());
    }
    keys.into_iter().filter(|k| !RUN_KEYS.contains(&k.as_str())).collect()
}

/// Content identity: the builder's keys (present on either side) plus the body; run-written fields never count.
pub(super) fn signature(front: &Map<String, Value>, body: &str, keys: &[String]) -> String {
    let picked: BTreeMap<&String, Value> = keys.iter().map(|k| (k, front.get(k).cloned().unwrap_or(Value::Null))).collect();
    serde_json::to_string(&picked).unwrap_or_default() + body.trim_start_matches('\n')
}

/// Last commit date per source path from one `git log --name-only` over all of them; uncommitted paths fall back to now.
pub(super) fn last_modified(ctx: &Ctx, sources: &[String]) -> HashMap<String, String> {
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
pub(super) struct Digests<'a> {
    root: &'a Path,
    seen: HashMap<String, Option<String>>,
}

impl Digests<'_> {
    /// The digest of `rel`; None when it is not a file, an error when it is one that cannot be read.
    fn get(&mut self, rel: &str) -> Res<Option<String>> {
        if let Some(seen) = self.seen.get(rel) {
            return Ok(seen.clone());
        }
        let path = self.root.join(rel);
        let digest = if path.is_file() {
            let data = std::fs::read(&path).or_else(|e| fail(format!("cannot read knowledge source {rel}: {e}")))?;
            Some(docs::sha256(&data).chars().take(16).collect())
        } else {
            None
        };
        self.seen.insert(rel.to_owned(), digest.clone());
        Ok(digest)
    }
}

pub(super) fn sources_changed(front: &Map<String, Value>, sources: &[String], digests: &mut Digests) -> Res<bool> {
    let recorded: HashMap<String, Value> = front
        .get("sources")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|s| s.is_object())
        .map(|s| (text_of(&s["resource"]), s["digest"].clone()))
        .collect();
    for rel in sources {
        if recorded.get(rel).cloned().unwrap_or(Value::Null) != digests.get(rel)?.map_or(Value::Null, Value::String) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) struct Run {
    commit: String,
    stamp: String,
    by: String,
    stale_after: String,
    modified: HashMap<String, String>,
}

/// Frontmatter plus body; `reset` (a source changed) drops the concept back to draft, a body-only change keeps its status.
pub(super) fn render_concept(c: &Concept, existing: Option<&Map<String, Value>>, run: &Run, digests: &mut Digests, reset: bool) -> Res<String> {
    let status = if reset || existing.is_none() { json!("draft") } else { existing.and_then(|e| e.get("status")).cloned().unwrap_or(json!("draft")) };
    let mut overrides = vec![("status", status), ("generated", json!({"by": run.by, "at": run.stamp}))];
    if let Some(v) = existing.and_then(|e| e.get("verified")).filter(|v| project::truthy(Some(v))) {
        overrides.push(("verified", v.clone()));
    }
    let mut sources: Vec<Value> = vec![];
    for src in &c.sources {
        let stem = Path::new(src).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let digest = digests.get(src)?.unwrap_or_else(|| "missing".into());
        sources.push(json!({"id": stem, "resource": src, "last_modified": run.modified.get(src).cloned().unwrap_or_default(), "digest": digest}));
    }
    overrides.extend([("stale_after", json!(run.stale_after)), ("source_commit", json!(run.commit)), ("sources", Value::Array(sources))]);
    Ok(dump_frontmatter(&head_first(&c.front, overrides)) + "\n" + &c.body)
}

/// `text` cut to at most `limit` characters on a word boundary, with "…" appended when cut.
pub(super) fn shorten(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let head: String = text.chars().take(limit + 1).collect();
    let cut = if head.contains(' ') { head.rsplit_once(' ').map_or(head.as_str(), |(h, _)| h).to_owned() } else { text.chars().take(limit).collect() };
    cut.trim_end().to_owned() + "…"
}

pub(super) fn index_lines(entries: &[&Concept], basename: bool, top: &str) -> String {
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

pub(super) fn capitalize(s: &str) -> String {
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
pub(super) fn put(path: &Path, text: &str) -> Res<bool> {
    if std::fs::read_to_string(path).is_ok_and(|t| t == text) {
        return Ok(false);
    }
    if let Some(dir) = path.parent() {
        project::make_dir(dir)?;
    }
    project::write_whole(path, text)?;
    Ok(true)
}

pub(super) fn append_log(ctx: &Ctx, entries: &[String]) -> Res<()> {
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
pub(super) fn reconcile(ctx: &Ctx, home: &Path, concepts: &[Concept], run: &Run, off: &[&str], log: &mut Vec<String>) -> Res<(usize, Vec<String>)> {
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
        let derived = DERIVED.contains(&dir.as_str()) || off.contains(&dir.as_str());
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
pub(super) struct Todo<'a> {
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
    let clean = previous.commit.is_some() && !st.clean.is_empty();
    if st.graph_commit.as_deref() != Some(commit.as_str()) {
        graph::write(ctx, &ignore_list(&conf))?;
    }
    let g = load_graph(ctx)?;
    // Module and Hub concepts are opt-in ([knowledge] modules, hubs); a kind that is off is tombstoned like a derived one.
    let (with_modules, with_hubs) = (project::truthy(conf.get("modules")), project::truthy(conf.get("hubs")));
    let comms = if with_modules { communities(&g, &conf) } else { vec![] };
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
    if with_hubs {
        concepts.extend(hub_concepts(&g, &comms, &conf));
    }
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
        let changed = match &existing {
            Some((f, _)) => sources_changed(f, &c.sources, &mut digests)?,
            None => true,
        };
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
        put(&home.join(&c.path), &render_concept(c, existing.as_ref(), &run, &mut digests, *changed)?)?;
        if *noteworthy {
            log.push(format!("**{}**: {}.", if existing.is_some() { "Update" } else { "Creation" }, c.link()));
            if existing.is_some() {
                updated += 1
            } else {
                created += 1
            };
        }
    }
    let off: Vec<&str> = [("modules", with_modules), ("hubs", with_hubs)].into_iter().filter(|(_, on)| !on).map(|(d, _)| d).collect();
    let (tombstoned, unresolved) = reconcile(ctx, &home, &concepts, &run, &off, &mut log)?;
    let indexes_changed = write_indexes(ctx, &home, &concepts)?;
    append_log(ctx, &log)?;
    let consumed = g.get("built_at_commit").cloned().unwrap_or(Value::Null);
    let fresh_graph = consumed.as_str() != previous.graph_commit.as_deref();
    let mut files: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (c, path) in comms.iter().zip(&module_paths) {
        for rel in &c.files {
            files.entry(rel.clone()).or_default().push(path.clone());
        }
    }
    let unrecorded = !previous.recorded();
    let changed = clean || unrecorded || !todo.is_empty() || tombstoned > 0 || indexes_changed || previous.files.as_ref() != Some(&json!(files));
    if changed {
        let updates = if clean { 1 } else { previous.updates + i64::from(fresh_graph) };
        write_state(ctx, verdict(json!({"commit": commit, "graph_commit": consumed, "updates": updates, "ts": stamp, "files": files})))?;
        let counts = bundle_counts(&concept_files(ctx)?, &stamp)?;
        let communities_seen: BTreeSet<String> = nodes(&g).iter().filter_map(|n| n.get("community").filter(|c| !c.is_null()).map(|c| c.to_string())).collect();
        let behind_now = st.bundle_behind.count().unwrap_or(-1);
        let metrics = ctx.root.join(KNOWLEDGE_METRICS);
        project::private_dir(&ctx.root.join(graph::OUT_DIR))?;
        for (name, value) in [
            ("knowledge_nodes", nodes(&g).len() as f64),
            ("knowledge_communities", communities_seen.len() as f64),
            ("knowledge_stale", counts.stale as f64),
            ("knowledge_unverified", counts.unverified as f64),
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
pub(super) fn recorded_commit(ctx: &Ctx) -> Value {
    state_path(ctx).ok().and_then(|p| project::read_json(&p, json!({})).ok()).and_then(|s| s.get("commit").cloned()).unwrap_or(Value::Null)
}

/// Knowledge metrics readings: sdlc's own, under `.sdlc/`, never in the user's `[maintain] metrics` file.
pub const KNOWLEDGE_METRICS: &str = ".sdlc/knowledge-metrics.jsonl";

/// The refresh lock: held while a refresh writes, released on drop. One older than `STALE_LOCK` is a crashed run's.
pub(super) struct RefreshLock(PathBuf);

pub(super) const STALE_LOCK: std::time::Duration = std::time::Duration::from_secs(600);

impl Drop for RefreshLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Take `<git_dir>/sdlc/refresh.lock` (create_new, so exactly one process wins); a refusal while another refresh holds it.
pub(super) fn lock(ctx: &Ctx) -> Res<Option<RefreshLock>> {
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
