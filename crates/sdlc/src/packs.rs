//! Graph-selected Repomix context packs: one commit-pinned snapshot per stage that its Workflow agents share.
//!
//! Seeds come from the stage artifact, grow one hop through .sdlc/graph.json, pass a frozen secret exclude list,
//! the built-in secret scan and Repomix's own secret check, and land in .sdlc/packs/ (never committed).
//! `require` builds the plan and test pack at HEAD, at test one covering every changed file; its callers report the result
//! rather than refuse on it, except for a changed file excluded as a secret.

use crate::artifacts as a;
use crate::build::{is_sdlc_owned, planned_files};
use crate::project::{self, Ctx, Opts, Res, Verdict, fail, fail_with, verdict};
use crate::{deploy, graph, knowledge, pyjson, secrets};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// Stages whose exit builds and reports a pack at HEAD; a code constant, never config.
pub const GATED: &[&str] = &["plan", "test"];
pub const REPOMIX_INSTALL: &[&str] = &["npm", "i", "-g", "repomix"];
/// Stages that build a pack; Deploy builds none (the PR body's knowledge diff is enough there).
pub const STAGES: &[&str] = &["plan", "design", "build", "test", "maintain"];
/// Secret-bearing paths that never reach Repomix, whatever the graph selects; frozen here, no config key shrinks it.
/// A pattern without `/` matches the file name, one with `/` the whole path (`/**` = everything below).
pub const EXCLUDE: &[&str] = &[
    ".env*",
    ".claude/settings.local.json",
    "*.pem",
    "*.key",
    "*.p12",
    "*.pfx",
    "*.keystore",
    "*.jks",
    "id_rsa*",
    "id_dsa*",
    "id_ecdsa*",
    "id_ed25519*",
    ".netrc",
    ".npmrc",
    ".pypirc",
    "*credentials*",
    ".sdlc/**",
    "graphify-out/**",
    ".git/**",
];
/// Exclusions a committed change can have for good; the review gate accepts only these.
const ACCOUNTED: &[&str] = &["symlink", "git-ignored"];
const VERDICT_KEYS: &[&str] = &["path", "manifest", "files", "seeds", "unresolved", "excluded", "tokens", "steps", "over_budget"];
/// (rung, --compress, seeds only): tried in order until the pack fits the budget; with no budget only `full` runs.
const LADDER: &[(&str, bool, bool)] = &[("full", false, false), ("compress", true, false), ("seeds", true, true)];

fn re(p: &str) -> Regex {
    Regex::new(p).expect("a valid pattern")
}

static BACKTICK: LazyLock<Regex> = LazyLock::new(|| re(r"`([^`\s]+)`"));
static LINE_SUFFIX: LazyLock<Regex> = LazyLock::new(|| re(r":\d+(-\d+)?$"));
static SUSPICIOUS: LazyLock<Regex> = LazyLock::new(|| re(r"suspicious file\(s\) detected"));
static LISTED: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*\d+\.\s+(\S.*?)\s*$"));
static TOTAL: LazyLock<Regex> = LazyLock::new(|| re(r"Total Tokens:\s*([\d,]+)"));
/// A `--top-files-len` line: `1.  src/a.py (1,234 tokens, 5,678 chars, 12.3%)`.
static FILE_TOKENS: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^\s*\d+\.\s+(\S.*?) \(([\d,]+) tokens"));
static PACKED: LazyLock<Regex> = LazyLock::new(|| re(r#"<file path="([^"]+)">"#));

/// Tracked paths, NUL-separated so git never quotes unusual names.
pub fn tracked(ctx: &Ctx) -> Vec<String> {
    project::git(ctx, &["ls-files", "-z"]).split('\0').filter(|f| !f.is_empty()).map(str::to_owned).collect()
}

/// Tracked `files` a token names (a file, a directory or a glob); tokens naming nothing are returned, never guessed.
pub fn resolve(files: &[String], tokens: &[String]) -> (Vec<String>, Vec<String>) {
    let known: BTreeSet<&String> = files.iter().collect();
    let (mut found, mut unresolved) = (BTreeSet::new(), vec![]);
    for token in tokens {
        let stripped = LINE_SUFFIX.replace(token, "");
        let name = stripped.trim_end_matches('/');
        let glob = name.contains(['*', '?', '[']);
        let hits: Vec<String> = if known.contains(&name.to_owned()) {
            vec![name.to_owned()]
        } else {
            files.iter().filter(|f| f.starts_with(&format!("{name}/")) || (glob && a::fnmatch(f, name))).cloned().collect()
        };
        if hits.is_empty() {
            unresolved.push(token.clone());
        }
        found.extend(hits);
    }
    (found.into_iter().collect(), unresolved)
}

fn section_tokens(path: &Path, heading: &str) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else { return vec![] };
    BACKTICK.captures_iter(&a::section(&text, heading).unwrap_or_default()).map(|c| c[1].to_owned()).collect()
}

/// Committed text files changed in `spec` (a git range); deleted, binary (numstat `-`) and sdlc-owned paths left out.
pub fn changed_since(ctx: &Ctx, spec: &str) -> Vec<String> {
    let out = project::git(ctx, &["diff", "--numstat", "-z", "--no-renames", "--diff-filter=d", spec]);
    out.split('\0')
        .filter_map(|entry| {
            let mut parts = entry.splitn(3, '\t');
            let (added, _, path) = (parts.next()?, parts.next()?, parts.next()?);
            (added != "-" && !is_sdlc_owned(ctx, path)).then(|| path.to_owned())
        })
        .collect()
}

fn plan_seeds(feature: &Path) -> Vec<String> {
    section_tokens(&feature.join("intent.md"), "Affected users and systems")
}

/// Files the test pack seeds from and must cover: the branch diff against `[knowledge] pack_base`.
pub fn review_changes(ctx: &Ctx) -> Res<Vec<String>> {
    let base = project::s(&*project::config(ctx)?, &["knowledge", "pack_base"]).to_owned();
    Ok(changed_since(ctx, &format!("{base}...HEAD")))
}

fn stage_seeds(ctx: &Ctx, feature: &Path, stage: &str) -> Res<Vec<String>> {
    Ok(match stage {
        "plan" => plan_seeds(feature),
        "design" => [plan_seeds(feature), section_tokens(&feature.join("spec.md"), "Design")].concat(),
        "build" => planned_files(feature)?,
        "test" => review_changes(ctx)?,
        _ => {
            let shas: Vec<String> = deploy::production(feature)?.iter().filter_map(|d| d.get("sha").and_then(Value::as_str).map(str::to_owned)).collect();
            shas.last().map_or_else(Vec::new, |sha| changed_since(ctx, &format!("{sha}..HEAD")))
        }
    })
}

/// Seed files for a stage; sdlc-owned paths (artifacts, the bundle) never seed: agents read those directly.
pub fn seeds(ctx: &Ctx, feature: &Path, stage: &str, files: Option<&[String]>) -> Res<(Vec<String>, Vec<String>)> {
    let all = files.map_or_else(|| tracked(ctx), <[String]>::to_vec);
    let candidates: Vec<String> = all.into_iter().filter(|f| !is_sdlc_owned(ctx, f)).collect();
    Ok(resolve(&candidates, &stage_seeds(ctx, feature, stage)?))
}

/// The EXCLUDE pattern `path` matches, ignoring case (`SERVER.PEM` is still a key).
pub fn secret_rule(path: &str) -> Option<&'static str> {
    let lower = path.to_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower).to_owned();
    EXCLUDE.iter().copied().find(|rule| match rule.strip_suffix("**") {
        Some(prefix) if rule.ends_with("/**") => lower.starts_with(prefix),
        _ => a::fnmatch(if rule.contains('/') { &lower } else { &name }, rule),
    })
}

/// Files git would ignore, tracked or not (`--no-index`).
fn git_ignored(ctx: &Ctx, files: &[String]) -> BTreeSet<String> {
    if files.is_empty() {
        return BTreeSet::new();
    }
    let input = files.join("\0");
    let out = project::run_cmd(ctx, &["git", "check-ignore", "-z", "--no-index", "--stdin"], Opts { input: Some(&input), ..Opts::default() });
    out.stdout.split('\0').filter(|s| !s.is_empty()).map(str::to_owned).collect()
}

/// Split the selection into files Repomix may read and exclusions with the rule that matched; `known` = tracked files.
pub fn admit(ctx: &Ctx, files: &[String], known: Option<&BTreeSet<String>>) -> (Vec<String>, Vec<Value>) {
    let owned: BTreeSet<String>;
    let known = match known {
        Some(k) => k,
        None => {
            owned = tracked(ctx).into_iter().collect();
            &owned
        }
    };
    let ignored = git_ignored(ctx, files);
    let base = ctx.root.canonicalize().unwrap_or_else(|_| ctx.root.clone());
    let mut sorted: Vec<&String> = files.iter().collect();
    sorted.sort();
    let (mut admitted, mut excluded) = (vec![], vec![]);
    for path in sorted {
        let full = ctx.root.join(path);
        let outside = full.canonicalize().is_ok_and(|real| !real.starts_with(&base));
        let rule = secret_rule(path)
            .or_else(|| (!known.contains(path)).then_some("untracked"))
            .or_else(|| full.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()).then_some("symlink"))
            .or_else(|| outside.then_some("outside root"))
            .or_else(|| ignored.contains(path).then_some("git-ignored"));
        match rule {
            Some(rule) => excluded.push(json!({"path": path, "rule": rule})),
            None => admitted.push(path.clone()),
        }
    }
    (admitted, excluded)
}

/// (path, seed|caller|callee|community): files `hops` `calls` links from a seed, plus each seed's community.
pub fn expand(graph: &Value, seeds: &[String], hops: usize) -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = seeds.iter().map(|s| (s.clone(), "seed".into())).collect();
    let has = |files: &[(String, String)], p: &str| files.iter().any(|(f, _)| f == p);
    let nodes = graph["nodes"].as_array().map_or(&[][..], Vec::as_slice);
    let mut node_file: BTreeMap<String, String> = BTreeMap::new();
    let mut by_file: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut community_files: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for node in nodes {
        if let Some(path) = node.get("source_file").and_then(Value::as_str).filter(|p| !p.is_empty()) {
            let id = node["id"].to_string();
            node_file.insert(id.clone(), path.to_owned());
            by_file.entry(path.to_owned()).or_default().insert(id);
            community_files.entry(node.get("community").cloned().unwrap_or(Value::Null).to_string()).or_default().insert(path.to_owned());
        }
    }
    let (mut callees, mut callers): (BTreeMap<String, BTreeSet<String>>, BTreeMap<String, BTreeSet<String>>) = (BTreeMap::new(), BTreeMap::new());
    for link in graph["links"].as_array().into_iter().flatten() {
        if link.get("relation") == Some(&json!("calls")) {
            callees.entry(link["source"].to_string()).or_default().insert(link["target"].to_string());
            callers.entry(link["target"].to_string()).or_default().insert(link["source"].to_string());
        }
    }
    let mut frontier: BTreeSet<String> = seeds.iter().flat_map(|s| by_file.get(s).cloned().unwrap_or_default()).collect();
    for _ in 0..hops {
        let mut reached: BTreeMap<String, &str> = BTreeMap::new();
        for n in &frontier {
            for t in callees.get(n).into_iter().flatten() {
                reached.insert(t.clone(), "callee");
            }
        }
        for n in &frontier {
            for s in callers.get(n).into_iter().flatten() {
                reached.insert(s.clone(), "caller");
            }
        }
        frontier = BTreeSet::new();
        for (id, reason) in reached {
            if let Some(path) = node_file.get(&id) {
                if !has(&files, path) {
                    files.push((path.clone(), reason.to_owned()));
                    frontier.insert(id);
                }
            }
        }
    }
    let seed_set: BTreeSet<&String> = seeds.iter().collect();
    let communities: BTreeSet<String> = nodes
        .iter()
        .filter(|n| n.get("source_file").and_then(Value::as_str).is_some_and(|f| seed_set.contains(&f.to_owned())))
        .filter_map(|n| n.get("community").filter(|c| !c.is_null()).map(Value::to_string))
        .collect();
    for c in communities {
        for path in community_files.get(&c).into_iter().flatten() {
            if !has(&files, path) {
                files.push((path.clone(), "community".into()));
            }
        }
    }
    files
}

// --- preconditions: the layer is on, the stage builds packs, Repomix exists, the graph describes HEAD ---

/// The visible skip verdict when packs do not apply: the knowledge layer is off, or SDLC_PACKS=off.
pub fn off(ctx: &Ctx) -> Res<Option<Verdict>> {
    if !knowledge::enabled(ctx)? {
        return Ok(Some(knowledge::skipped()));
    }
    Ok(ctx.env.off("SDLC_PACKS").then(|| verdict(json!({"ok": true, "skipped": "packs disabled (SDLC_PACKS=off)"}))))
}

pub fn repomix_on_path(ctx: &Ctx) -> bool {
    project::which(ctx, "repomix").is_some()
}

fn missing_repomix(ctx: &Ctx) -> Option<String> {
    (!repomix_on_path(ctx)).then(|| format!("repomix not on PATH; install it with `{}` (or `sdlc knowledge bootstrap`)", REPOMIX_INSTALL.join(" ")))
}

/// The knowledge bootstrap's `repomix` step.
pub fn repomix_present(ctx: &Ctx, _: &Value) -> knowledge::Step<knowledge::Presence> {
    if ctx.env.off("SDLC_PACKS") {
        return Err(knowledge::Stop::Skipped("packs disabled (SDLC_PACKS=off)".into()));
    }
    Ok(if repomix_on_path(ctx) { knowledge::Presence::Yes(None) } else { knowledge::Presence::No })
}

pub fn install_repomix(ctx: &Ctx, _: &Value) -> knowledge::Step<String> {
    knowledge::ran(ctx, REPOMIX_INSTALL, || repomix_on_path(ctx))
}

pub fn update_repomix(ctx: &Ctx, _: &Value) -> knowledge::Step<String> {
    knowledge::ran(ctx, &["npm", "update", "-g", "repomix"], || repomix_on_path(ctx))
}

/// Paths whose change never makes the graph stale: `knowledge::exempt_paths` plus [knowledge] ignore.
fn exemptions(ctx: &Ctx, conf: &Value) -> Res<Vec<String>> {
    let mut out = knowledge::exempt_paths(ctx)?;
    out.extend(project::strings(project::get(conf, &["knowledge", "ignore"])));
    Ok(out)
}

/// The graph, rebuilt at HEAD first when it is missing, names no commit, or a non-exempt file changed since it was built
/// (`.sdlc/graph.json` is never committed, so rebuilding on demand is the only way it catches up).
fn fresh_graph(ctx: &Ctx, conf: &Value) -> Res<Value> {
    let path = knowledge::graph_path(ctx);
    let graph = project::read_json(&path, json!({"nodes": [], "links": []}))?;
    let built = graph.get("built_at_commit").and_then(Value::as_str).filter(|b| !b.is_empty()).map(str::to_owned);
    let stale = match &built {
        None => true,
        Some(built) => {
            let patterns = exemptions(ctx, conf)?;
            let diff = project::run_git(ctx, &["diff", "--name-only", built, "HEAD"]);
            diff.code != 0 || diff.stdout.lines().any(|f| !f.is_empty() && !is_sdlc_owned(ctx, f) && !a::ignored(f, &patterns))
        }
    };
    if !stale {
        return Ok(graph);
    }
    graph::write(ctx, &project::strings(project::get(conf, &["knowledge", "ignore"])))?;
    project::read_json(&path, json!({"nodes": [], "links": []}))
}

/// `pack_max_tokens`, lowered to the stage's `[knowledge.pack_stage_tokens]` entry when both are set (0 = no budget).
pub fn stage_budget(conf: &Value, stage: &str) -> i64 {
    let general = conf.get("pack_max_tokens").and_then(Value::as_i64).unwrap_or(0);
    match conf.get("pack_stage_tokens").and_then(|t| t.get(stage)).and_then(Value::as_i64) {
        Some(cap) if general != 0 && cap != 0 => general.min(cap),
        _ => general,
    }
}

fn packs_dir(ctx: &Ctx) -> PathBuf {
    ctx.root.join(graph::OUT_DIR).join("packs")
}

/// packs_dir, private on first use so nothing in it is ever committed, indexed or searched.
fn store(ctx: &Ctx) -> Res<PathBuf> {
    let base = packs_dir(ctx);
    project::private_dir(&base)?;
    Ok(base)
}

fn prune(out: &Path, stage: &str, keep: &str) {
    for entry in std::fs::read_dir(out).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&format!("{stage}-")) && !name.starts_with(&format!("{stage}-{keep}.")) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Select, guard and pack the files a stage's agents need; see the module docs.
pub fn build(ctx: &Ctx, slug: Option<&str>, stage: Option<&str>, max_tokens: Option<i64>) -> Res {
    if let Some(skipped) = off(ctx)? {
        return Ok(skipped);
    }
    let Some(stage) = stage.filter(|s| STAGES.contains(s)) else {
        return fail(format!(
            "no context pack for stage {}: packs are built for {}; Deploy builds no pack (the PR body's knowledge diff is enough there)",
            stage.map_or("(no stage given)".into(), pyjson::repr),
            STAGES.join(", ")
        ));
    };
    let feature = project::feature(ctx, slug)?;
    if let Some(reason) = missing_repomix(ctx) {
        if GATED.contains(&stage) {
            return fail(reason);
        }
        return Ok(verdict(json!({"ok": true, "skipped": reason})));
    }
    let conf = project::config(ctx)?;
    let hops = project::get(&conf, &["knowledge", "pack_hops"]).and_then(Value::as_u64).unwrap_or(1) as usize;
    let (mut selection, known) = select(ctx, &feature, stage, &fresh_graph(ctx, &conf)?, hops)?;
    let budget = max_tokens.unwrap_or_else(|| stage_budget(&conf["knowledge"], stage));
    let version = project::run_cmd(ctx, &["repomix", "--version"], Opts::default()).stdout.trim().to_owned();
    let head = project::head_commit(ctx);
    // The key is known before Gortex is asked: a pack built at this HEAD from this graph selection is reused as is.
    let names: Vec<&String> = selection.files.iter().map(|(f, _)| f).collect();
    let gortex = crate::gortex::enabled(ctx)?;
    let key = crate::docs::sha256(pyjson::dumps(&json!([head, names, budget, version, gortex])).as_bytes());
    let name = crate::stages::name(&feature);
    let out = store(ctx)?.join(&name);
    let manifest_path = out.join(format!("{stage}-{}.json", &key[..12]));
    let cached = project::read_json(&manifest_path, Value::Null)?;
    if cached.get("path").and_then(Value::as_str).is_some_and(|p| Path::new(p).exists()) {
        let mut v = verdict_of(&cached);
        v.insert("reused".into(), true.into());
        return Ok(with_ok(v));
    }
    add_impact(ctx, &mut selection, &known)?;
    let admitted: Vec<String> = selection.files.iter().map(|(f, _)| f.clone()).collect();
    secrets::require_clean(ctx, &admitted)?;
    let identity = verdict(json!({"slug": name, "stage": stage, "head": head, "key": key, "repomix_version": version}));
    write_pack(ctx, &out, &manifest_path, identity, &selection, budget)
}

fn with_ok(v: Verdict) -> Verdict {
    let mut out = verdict(json!({"ok": true}));
    out.extend(v);
    out
}

/// The files Repomix may read (with why each was selected), the seeds, tokens naming nothing, and the exclusions.
struct Selection {
    files: Vec<(String, String)>,
    seeds: Vec<String>,
    unresolved: Vec<String>,
    excluded: Vec<Value>,
}

/// The graph selection (seeds and their hops), admitted, with the tracked files it was checked against. Refuses when an
/// admitted file is dirty.
fn select(ctx: &Ctx, feature: &Path, stage: &str, graph: &Value, hops: usize) -> Res<(Selection, BTreeSet<String>)> {
    let tracked_files = tracked(ctx);
    let (seed_files, unresolved) = seeds(ctx, feature, stage, Some(&tracked_files))?;
    let known: BTreeSet<String> = tracked_files.into_iter().collect();
    let selected = expand(graph, &seed_files, hops);
    let (files, excluded) = admit_selected(ctx, &selected, &known)?;
    Ok((Selection { files, seeds: seed_files, unresolved, excluded }, known))
}

/// Admitted files with why each was selected, and the exclusions.
type Admitted = (Vec<(String, String)>, Vec<Value>);

/// `selected` admitted (in path order, with why each was selected) and the exclusions; refuses a dirty admitted file.
fn admit_selected(ctx: &Ctx, selected: &[(String, String)], known: &BTreeSet<String>) -> Res<Admitted> {
    let names: Vec<String> = selected.iter().map(|(f, _)| f.clone()).collect();
    let (admitted, excluded) = admit(ctx, &names, Some(known));
    if !admitted.is_empty() {
        let refs: Vec<&str> = admitted.iter().map(String::as_str).collect();
        let dirty = project::changed_files(ctx, &refs);
        if !dirty.is_empty() {
            return fail_with("packed files have uncommitted changes; a pack is pinned to HEAD, so commit or stash them first", json!({"dirty": dirty}));
        }
    }
    let why: BTreeMap<&String, &String> = selected.iter().map(|(f, r)| (f, r)).collect();
    let files = admitted.iter().map(|f| (f.clone(), why.get(f).map(|r| (*r).clone()).unwrap_or_default())).collect();
    Ok((files, excluded))
}

/// Add the seeds' Gortex impact closure (tagged `gortex`) to a selection, admitted like the graph's files; asked only
/// once no pack at this key exists.
fn add_impact(ctx: &Ctx, sel: &mut Selection, known: &BTreeSet<String>) -> Res<()> {
    let have: BTreeSet<String> =
        sel.files.iter().map(|(f, _)| f.clone()).chain(sel.excluded.iter().filter_map(|e| e["path"].as_str().map(str::to_owned))).collect();
    let extra: Vec<(String, String)> =
        crate::gortex::impact_files(ctx, &sel.seeds).into_iter().filter(|f| !have.contains(f)).map(|f| (f, "gortex".to_owned())).collect();
    if extra.is_empty() {
        return Ok(());
    }
    let (files, excluded) = admit_selected(ctx, &extra, known)?;
    sel.files.extend(files);
    sel.files.sort();
    sel.excluded.extend(excluded);
    sel.excluded.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    Ok(())
}

/// Walk the ladder into a temp file, then write the manifest and move the pack into place; older pairs pruned.
fn write_pack(ctx: &Ctx, out: &Path, manifest_path: &Path, identity: Verdict, sel: &Selection, budget: i64) -> Res {
    let (stage, key) = (identity["stage"].as_str().unwrap_or("").to_owned(), identity["key"].as_str().unwrap_or("").to_owned());
    project::make_dir(out)?;
    let tmp = out.join(format!(".{stage}-{}.tmp.xml", &key[..12]));
    let result = (|| {
        let admitted: Vec<String> = sel.files.iter().map(|(f, _)| f.clone()).collect();
        let seed_set: BTreeSet<&String> = sel.seeds.iter().collect();
        let (packed, steps) = ladder(ctx, &admitted, &seed_set, budget, &tmp)?;
        let tokens = steps.last().and_then(|s| s["tokens"].as_i64()).unwrap_or(0);
        let pack_path = manifest_path.with_extension("xml");
        let files: Map<String, Value> = sel.files.iter().filter(|(f, _)| packed.contains(f)).map(|(f, r)| (f.clone(), r.clone().into())).collect();
        let mut manifest = identity.clone();
        manifest.extend(verdict(json!({
            "path": pack_path, "manifest": manifest_path, "files": files, "seeds": sel.seeds, "unresolved": sel.unresolved, "excluded": sel.excluded,
            "tokens": tokens, "steps": steps, "over_budget": budget != 0 && tokens > budget, "budget": budget, "built": project::now_iso(),
        })));
        project::write_json(manifest_path, &Value::Object(manifest.clone()))?;
        std::fs::rename(&tmp, &pack_path).or_else(|e| fail(format!("cannot write {}: {e}", pack_path.display())))?;
        Ok(manifest)
    })();
    let _ = std::fs::remove_file(&tmp);
    let manifest = result?;
    prune(out, &stage, &key[..12]);
    let mut v = verdict_of(&Value::Object(manifest));
    v.insert("reused".into(), false.into());
    Ok(with_ok(v))
}

fn verdict_of(manifest: &Value) -> Verdict {
    let mut v: Verdict = VERDICT_KEYS.iter().map(|k| ((*k).to_owned(), manifest.get(*k).cloned().unwrap_or(Value::Null))).collect();
    if manifest.get("over_budget") == Some(&Value::Bool(true)) {
        v.insert(
            "reason".into(),
            format!("over budget: seeds only still needs {} tokens (budget {}); the pack is written anyway", manifest["tokens"], manifest["budget"]).into(),
        );
    }
    v
}

/// Step down the ladder, recording every rung tried with its tokens and dropped files; seeds are never dropped. A rung
/// that only drops files from the run before it (same compression) is cut from that run's pack in Rust, by its per-file
/// token counts, so Repomix runs at most once per compression setting.
fn ladder(ctx: &Ctx, admitted: &[String], seed_set: &BTreeSet<&String>, budget: i64, out: &Path) -> Res<(Vec<String>, Vec<Value>)> {
    let mut steps = vec![];
    let mut files = admitted.to_vec();
    let mut last: Option<(bool, Packed)> = None;
    for (rung, compress, seeds_only) in LADDER {
        files = if *seeds_only { admitted.iter().filter(|f| seed_set.contains(f)).cloned().collect() } else { admitted.to_vec() };
        let cut = last.as_ref().filter(|(c, _)| c == compress).and_then(|(_, run)| cut_pack(run, &files, out).transpose()).transpose()?;
        let run = match cut {
            Some(run) => run,
            None => run_repomix(ctx, &files, out, *compress)?,
        };
        let tokens = run.total;
        last = Some((*compress, run));
        let kept: BTreeSet<&String> = files.iter().collect();
        let dropped: Vec<&String> = admitted.iter().filter(|f| !kept.contains(f)).collect::<BTreeSet<_>>().into_iter().collect();
        steps.push(json!({"rung": rung, "tokens": tokens, "dropped": dropped}));
        if budget == 0 || tokens <= budget {
            break;
        }
    }
    Ok((files, steps))
}

fn config_path(ctx: &Ctx) -> PathBuf {
    ctx.templates().join("knowledge").join("repomix.config.json")
}

/// One pack written: the files it holds, its total tokens and each file's (as far as Repomix listed them).
struct Packed {
    files: Vec<String>,
    total: i64,
    per_file: BTreeMap<String, i64>,
}

fn count(text: &str) -> Option<i64> {
    text.replace(',', "").parse().ok()
}

/// `xml` without the `<file path=...>...</file>` blocks of files not in `keep`; None when a block has no end. File
/// contents are escaped (the config sets `parsableStyle`), so a literal `</file>` only ever closes a block.
fn without_blocks(xml: &str, keep: &BTreeSet<&String>) -> Option<String> {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(m) = PACKED.captures(rest) {
        let whole = m.get(0).expect("whole match");
        let path = unescape(&m[1]);
        out.push_str(&rest[..whole.start()]);
        let end = whole.start() + rest[whole.start()..].find("</file>")? + "</file>".len();
        if keep.contains(&path) {
            out.push_str(&rest[whole.start()..end]);
            rest = &rest[end..];
        } else {
            rest = rest[end..].strip_prefix('\n').unwrap_or(&rest[end..]);
        }
    }
    out.push_str(rest);
    Some(out)
}

/// The pack at `out` cut down to `keep` (a subset of what it holds), its tokens the total less the dropped files'. None
/// when a file's count is unknown or the cut pack does not hold exactly `keep`: the caller runs Repomix instead.
fn cut_pack(run: &Packed, keep: &[String], out: &Path) -> Res<Option<Packed>> {
    let kept: BTreeSet<&String> = keep.iter().collect();
    if run.files.iter().any(|f| !run.per_file.contains_key(f)) || keep.iter().any(|f| !run.files.contains(f)) {
        return Ok(None);
    }
    let xml = std::fs::read_to_string(out).or_else(|e| fail(format!("cannot read {}: {e}", out.display())))?;
    let Some(cut) = without_blocks(&xml, &kept) else { return Ok(None) };
    if scan_output("", keep, &cut).is_err() {
        return Ok(None);
    }
    project::write_text(out, &cut)?;
    let total = run.total - run.files.iter().filter(|f| !kept.contains(f)).map(|f| run.per_file[f]).sum::<i64>();
    let per_file = run.per_file.iter().filter(|(f, _)| kept.contains(f)).map(|(f, t)| (f.clone(), *t)).collect();
    Ok(Some(Packed { files: keep.to_vec(), total, per_file }))
}

/// Pack `files` into `out` with the plugin's config (secret check forced on); the token counts, or a refusal.
/// An empty selection writes an empty pack: repomix given no paths would pack the whole repository.
fn run_repomix(ctx: &Ctx, files: &[String], out: &Path, compress: bool) -> Res<Packed> {
    if files.is_empty() {
        project::write_text(out, "<files>\n</files>\n")?;
        return Ok(Packed { files: vec![], total: 0, per_file: BTreeMap::new() });
    }
    let (config, output) = (config_path(ctx).to_string_lossy().into_owned(), out.to_string_lossy().into_owned());
    let top = files.len().to_string();
    let mut argv = vec!["repomix", "--stdin", "--config", config.as_str(), "--style", "xml", "--output", output.as_str(), "--top-files-len", top.as_str()];
    if compress {
        argv.push("--compress");
    }
    let input = files.join("\n") + "\n";
    let result = project::run_cmd(ctx, &argv, Opts { env: &[("NO_COLOR", "1")], input: Some(&input), ..Opts::long() });
    if result.code != 0 {
        let err = project::tail(result.stderr.trim(), 300);
        return fail_with(format!("repomix exited {}; no pack written", result.code), json!({"stderr": err}));
    }
    scan_output(&result.stdout, files, &std::fs::read_to_string(out).unwrap_or_default())?;
    let total = TOTAL.captures(&result.stdout).and_then(|m| count(&m[1])).unwrap_or(0);
    let wanted: BTreeSet<&String> = files.iter().collect();
    let per_file =
        FILE_TOKENS.captures_iter(&result.stdout).filter_map(|c| Some((c[1].to_owned(), count(&c[2])?))).filter(|(f, _)| wanted.contains(f)).collect();
    Ok(Packed { files: files.to_vec(), total, per_file })
}

/// Files Repomix's secret check flagged, read from its Security Check block only (the top-files list looks alike).
fn suspicious(stdout: &str) -> Vec<String> {
    let lines: Vec<&str> = stdout.lines().collect();
    let Some(start) = lines.iter().position(|l| SUSPICIOUS.is_match(l)) else { return vec![] };
    lines[start + 1..].iter().take_while(|l| !l.trim().is_empty()).filter_map(|l| LISTED.captures(l).map(|m| m[1].to_owned())).collect()
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#x27;", "'").replace("&#39;", "'").replace("&amp;", "&")
}

/// Refuse unless the output holds exactly the requested files; verdicts name paths, never file contents.
fn scan_output(stdout: &str, requested: &[String], xml: &str) -> Res<()> {
    let flagged = suspicious(stdout);
    if !flagged.is_empty() {
        return fail_with(
            "repomix's secret check flagged files; no pack written. Remove the secret or keep the file out of the stage artifact",
            json!({"flagged": flagged}),
        );
    }
    let packed: BTreeSet<String> = PACKED.captures_iter(xml).map(|c| unescape(&c[1])).collect();
    let wanted: BTreeSet<String> = requested.iter().cloned().collect();
    let missing: Vec<&String> = wanted.difference(&packed).collect();
    if !missing.is_empty() {
        return fail_with("repomix left requested files out of the pack; no pack written", json!({"missing": missing}));
    }
    let extra: Vec<&String> = packed.difference(&wanted).collect();
    if !extra.is_empty() {
        return fail_with("repomix packed files that were not requested; no pack written", json!({"extra": extra}));
    }
    Ok(())
}

// --- plan accept and test review report this stage's pack, built at HEAD ---

/// The newest manifest for a slug and stage whose pack file still exists.
fn latest(ctx: &Ctx, slug: &str, stage: &str) -> Res<Option<Value>> {
    let dir = packs_dir(ctx).join(slug);
    let mut manifests: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json") && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&format!("{stage}-"))))
        .map(|p| (std::fs::metadata(&p).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), p))
        .collect();
    manifests.sort();
    let Some((_, newest)) = manifests.last() else { return Ok(None) };
    let data = project::read_json(newest, Value::Null)?;
    Ok(data.get("path").and_then(Value::as_str).is_some_and(|p| Path::new(p).exists()).then_some(data))
}

/// The gate for a stage in GATED: ok (visibly skipped) when packs are off; otherwise a pack at HEAD, rebuilt here when it is missing or behind.
pub fn require(ctx: &Ctx, feature: &Path, stage: &str) -> Res {
    if let Some(skipped) = off(ctx)? {
        return Ok(skipped);
    }
    if let Some(reason) = missing_repomix(ctx) {
        return fail(reason);
    }
    let slug = crate::stages::name(feature);
    let command = format!("sdlc knowledge pack {stage} --slug {slug}");
    let head = project::head_commit(ctx);
    let at_head = |m: &Option<Value>| m.as_ref().is_some_and(|m| m["head"] == head.as_str());
    let mut manifest = latest(ctx, &slug, stage)?;
    let mut rebuilt = false;
    if !at_head(&manifest) {
        let built = project::attempt(|| build(ctx, Some(&slug), Some(stage), None));
        if built["ok"] != true {
            let mut extra: Map<String, Value> =
                built.iter().filter(|(k, _)| !["ok", "reason", "next"].contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
            extra.insert("next".into(), command.clone().into());
            return fail_with(
                format!("no {stage} context pack at HEAD for {slug}, and building one failed: {}", built["reason"].as_str().unwrap_or("")),
                Value::Object(extra),
            );
        }
        manifest = latest(ctx, &slug, stage)?;
        rebuilt = true;
    }
    let Some(manifest) = manifest.filter(|m| m["head"] == head.as_str()) else {
        return fail_with(format!("no {stage} context pack at HEAD {} for {slug}; run `{command}`", &head[..head.len().min(12)]), json!({"next": command}));
    };
    if stage == "test" {
        covered(ctx, &manifest, &command)?;
    }
    let mut out = verdict(
        json!({"ok": true, "path": manifest["path"], "head": manifest["head"], "files": manifest["files"].as_object().map_or(0, Map::len), "excluded": manifest["excluded"]}),
    );
    if rebuilt {
        out.insert("rebuilt".into(), true.into());
    }
    Ok(out)
}

fn covered(ctx: &Ctx, manifest: &Value, command: &str) -> Res<()> {
    let changed = review_changes(ctx)?;
    let secrets: Vec<Value> = changed.iter().filter_map(|f| secret_rule(f).map(|rule| json!({"path": f, "rule": rule}))).collect();
    if !secrets.is_empty() {
        return fail_with("the branch commits files a secret rule excludes; remove them from history before review", json!({"secrets": secrets}));
    }
    let mut accounted: BTreeSet<String> = manifest["files"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
    accounted.extend(
        manifest["excluded"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["rule"].as_str().is_some_and(|r| ACCOUNTED.contains(&r)))
            .filter_map(|e| e["path"].as_str().map(str::to_owned)),
    );
    let missing: Vec<&String> = changed.iter().filter(|f| !accounted.contains(*f)).collect::<BTreeSet<_>>().into_iter().collect();
    if !missing.is_empty() {
        return fail_with(format!("the test context pack does not cover every changed file; run `{command}`"), json!({"missing": missing, "next": command}));
    }
    Ok(())
}
