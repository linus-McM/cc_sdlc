//! Archify stage documents: draft, render, check and open. Node and Archify are subprocesses; nothing here
//! authors a document, and no stage waits for one (`check` only reports).

use crate::project::{self, Ctx, Opts, Res, Verdict, fail, fail_with, verdict};
use crate::{drafts, pyjson};
use regex::Regex;
use regex::bytes::Regex as BytesRegex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

pub const INSTALL: &[&str] = &["npx", "-y", "skills", "add", "tt-a1i/archify", "--skill", "archify", "--agent", "claude-code", "--global", "--copy", "--yes"];
const NO_NETWORK: &[(&str, &str)] = &[("ARCHIFY_UPDATE_CHECK_DISABLED", "1")];
/// stage -> the files the document describes, relative to the owner directory (the feature; `sdlc/` for maintain).
pub const SOURCES: &[(&str, &[&str])] = &[
    ("plan", &["intent.md"]),
    ("design", &["spec.md"]),
    ("build", &["plan.md"]),
    ("test", &["review.md", "test-report.json"]),
    ("deploy", &["pr-body.md"]),
    ("maintain", &["bands.toml"]),
];

static DIR_OK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._][A-Za-z0-9._/-]*$").expect("valid"));
static VALIDATION_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+/\d+ [a-z]+, \d+ errors, \d+ warnings$").expect("valid"));
static STATUS_LINE: LazyLock<BytesRegex> = LazyLock::new(|| BytesRegex::new(r"\bStatus:\s*[A-Za-z-]+").expect("valid"));
static DOCUMENTS_SECTION: LazyLock<BytesRegex> = LazyLock::new(|| BytesRegex::new(r"(?s)\n### Documents\n.*").expect("valid"));
static VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+(?:\.\d+)*").expect("valid"));
static NODE_MAJOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^v?(\d+)").expect("valid"));

pub fn install_cmd() -> String {
    INSTALL.join(" ")
}

pub fn skipped() -> Verdict {
    verdict(json!({"ok": true, "skipped": "docs disabled"}))
}

/// The raw switch: the off switch wins before `dir` is validated.
pub fn enabled(ctx: &Ctx) -> Res<bool> {
    Ok(!ctx.env.off("SDLC_DOCS") && project::truthy(project::get(&project::config(ctx)?, &["docs", "enabled"])))
}

/// The [docs] table; `dir` is validated here because it becomes a path under the feature directory.
pub fn cfg(ctx: &Ctx) -> Res<Value> {
    let conf = project::get(&project::config(ctx)?, &["docs"]).cloned().unwrap_or_default();
    let folder = match &conf["dir"] {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    if !DIR_OK.is_match(&folder) || folder.split('/').any(|p| p == "..") || folder.ends_with('/') {
        return fail(format!("[docs] dir {} must be a relative path made of letters, digits, `.`, `_`, `-` and `/`, without `..`", pyjson::repr(&folder)));
    }
    Ok(conf)
}

// --- the installed skill and Node ---

pub fn skill_dir(ctx: &Ctx) -> PathBuf {
    ctx.claude_dir().join("skills").join("archify")
}

pub fn installed(ctx: &Ctx) -> bool {
    skill_dir(ctx).join("bin").join("archify.mjs").exists()
}

pub fn version(ctx: &Ctx) -> Option<String> {
    let found = project::read_json(&skill_dir(ctx).join("skill-release.json"), json!({})).ok()?;
    match found.get("version")? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Null | Value::Bool(false) => None,
        other => Some(other.to_string()),
    }
}

/// Leading dotted integers of a version string; `2.17.0-dev.1` -> [2, 17, 0].
pub fn version_tuple(text: Option<&str>) -> Vec<u64> {
    VERSION.find(text.unwrap_or("")).map(|m| m.as_str().split('.').filter_map(|n| n.parse().ok()).collect()).unwrap_or_default()
}

/// Major version of the `node` on PATH, or None when absent or unparseable.
pub fn node_version(ctx: &Ctx) -> Option<u64> {
    project::which(ctx, "node")?;
    let out = project::run_cmd(ctx, &["node", "--version"], Opts::default());
    if out.code != 0 {
        return None;
    }
    NODE_MAJOR.captures(out.stdout.trim()).and_then(|c| c[1].parse().ok())
}

/// Why Node cannot run Archify here, or None.
pub fn node_problem(ctx: &Ctx) -> Res<Option<String>> {
    let least = project::get(&cfg(ctx)?, &["min_node"]).and_then(Value::as_u64).unwrap_or(18);
    let major = node_version(ctx);
    if major.is_some_and(|m| m >= least) {
        return Ok(None);
    }
    let found = major.map_or("not found".to_owned(), |m| format!("v{m}"));
    Ok(Some(format!("node >= {least} required for Archify stage documents (node {found}); install Node, then `{}`", install_cmd())))
}

/// Why Archify cannot run here, or None when it can.
pub fn tooling(ctx: &Ctx) -> Res<Option<String>> {
    if let Some(why) = node_problem(ctx)? {
        return Ok(Some(why));
    }
    Ok((!installed(ctx))
        .then(|| format!("Archify skill missing at {}; install it with `{}` (or `sdlc knowledge bootstrap`)", skill_dir(ctx).display(), install_cmd())))
}

// --- documents ---

/// CLI handler for `docs <action> <stage>`: the skipped verdict comes before any feature lookup or stage validation.
pub fn mechanic(ctx: &Ctx, action: &str, stage: Option<&str>, slug: Option<&str>) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    let owner = target(ctx, stage, slug)?;
    let stage = stage.unwrap_or("");
    match action {
        "draft" => draft(ctx, &owner, stage),
        "render" => render(ctx, &owner, stage),
        "check" => check(ctx, &owner, stage),
        _ => open(ctx, &owner, stage),
    }
}

/// The directory that owns the stage document: the feature, or `sdlc/` for the project-wide maintain document.
pub fn target(ctx: &Ctx, stage: Option<&str>, slug: Option<&str>) -> Res<PathBuf> {
    if !SOURCES.iter().any(|(s, _)| Some(*s) == stage) {
        let names: Vec<&str> = SOURCES.iter().map(|(s, _)| *s).collect();
        return fail(format!("unknown stage {}; one of {}", stage.map_or("None".into(), pyjson::repr), names.join(", ")));
    }
    if stage == Some("maintain") { Ok(project::home(ctx)) } else { project::feature(ctx, slug) }
}

pub fn docs_dir(ctx: &Ctx, owner: &Path) -> Res<PathBuf> {
    Ok(owner.join(project::s(&cfg(ctx)?, &["dir"])))
}

pub fn sources(owner: &Path, stage: &str) -> Vec<PathBuf> {
    SOURCES.iter().find(|(s, _)| *s == stage).map(|(_, names)| names.iter().map(|n| owner.join(n)).collect()).unwrap_or_default()
}

pub fn sha256(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// The bytes a document describes, minus what the pipeline itself rewrites after delivery: a missing source is empty,
/// an artifact's `Status:` field and pr-body.md's `### Documents` section are masked so the pipeline never makes its own document stale.
pub fn source_bytes(path: &Path) -> Vec<u8> {
    let mut data = std::fs::read(path).unwrap_or_default();
    if path.extension().is_some_and(|e| e == "md") {
        data = STATUS_LINE.replacen(&data, 1, &b"Status: -"[..]).into_owned();
    }
    if path.file_name().is_some_and(|n| n == "pr-body.md") {
        data = DOCUMENTS_SECTION.replacen(&data, 1, &b""[..]).into_owned();
    }
    data
}

/// Per-source sha256 plus one digest over `<path>\n<bytes>` for every source, in order.
pub fn digests(ctx: &Ctx, paths: &[PathBuf]) -> (Vec<Value>, String) {
    let mut whole = Sha256::new();
    let mut entries = vec![];
    for path in paths {
        let data = source_bytes(path);
        let rel = project::rel(ctx, path);
        entries.push(json!({"resource": rel, "digest": sha256(&data)}));
        whole.update(format!("{rel}\n").as_bytes());
        whole.update(&data);
    }
    (entries, whole.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// The JSON object `deliver --json` prints (pretty-printed over many lines, after any progress text).
pub fn receipt_of(output: &str) -> Option<Value> {
    output
        .match_indices('{')
        .filter(|(i, _)| *i == 0 || output.as_bytes()[i - 1] == b'\n')
        .find_map(|(i, _)| serde_json::from_str::<Value>(&output[i..]).ok().filter(Value::is_object))
}

/// One line from the receipt's `validation` block; only integers are copied from the tool's output.
pub fn validation(receipt: &Value, quality: &str) -> String {
    let v = receipt.get("validation").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
    let count = |key: &str| match v.get(key) {
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => n.to_string(),
        _ => "?".into(),
    };
    format!("{}/{} {quality}, {} errors, {} warnings", count("checksPassed"), count("checkCount"), count("errors"), count("warnings"))
}

/// How to author and deliver the stage document; the stage command keeps only its one-line reading of the sources.
pub fn recipe(ctx: &Ctx, owner: &Path, stage: &str, digest: &str) -> Res<String> {
    let conf = cfg(ctx)?;
    let kind = project::s(&conf, &["types", stage]);
    let spec = owner.join(project::s(&conf, &["dir"])).join(format!("{stage}.json"));
    let reads: Vec<String> = sources(owner, stage).iter().map(|s| project::rel(ctx, s)).collect();
    let text = format!(
        "Author {} as an Archify `{kind}` by the Archify skill's fast path (`~/.claude/skills/archify/SKILL.md`: read `schemas/{kind}.schema.json`, `schemas/common.schema.json` and one `examples/*.{kind}.json`, nothing else), reading {} as the stage command says. One main path, at most 12 primary nodes, `meta.quality_profile: \"{}\"`, no subtitle, and one summary card whose first item is `Generated by sdlc from {stage} sources @ {}; drafts are Claude's reading of the artifact, the acceptor decides`. Then `sdlc docs render {stage}`; on `archify deliver exited`, repair the JSON source only, at most two rounds, then report the diagnostics verbatim. Never run Archify's update checker, `preview` or `visual-check` inside a stage.",
        project::rel(ctx, &spec),
        reads.join(", "),
        project::s(&conf, &["quality"]),
        &digest[..digest.len().min(12)],
    );
    if stage == "maintain" {
        return Ok(text);
    }
    Ok(format!(
        "{text} `sdlc docs open {stage}` shows the HTML; quote its path in the acceptance question, and say so when its verdict carries `artifact_matches: false` (the HTML on disk is not the bytes Archify delivered)."
    ))
}

/// Write the Archify source of a stage whose document is a direct mapping of its sources (`drafts::STAGES`), so no
/// model authors it. A source someone authored by hand is never overwritten.
pub fn draft(ctx: &Ctx, owner: &Path, stage: &str) -> Res {
    if !drafts::STAGES.contains(&stage) {
        return fail(format!("no mechanical draft for {stage}; its document is a reading of prose (drafted stages: {})", drafts::STAGES.join(", ")));
    }
    let spec = docs_dir(ctx, owner)?.join(format!("{stage}.json"));
    if spec.exists() && !project::read_text(&spec)?.contains(drafts::MARK) {
        return fail(format!("{} was authored by hand; delete it to draft it again", project::rel(ctx, &spec)));
    }
    let (_, whole) = digests(ctx, &sources(owner, stage));
    let quality = project::s(&cfg(ctx)?, &["quality"]).to_owned();
    let data = drafts::source(ctx, owner, stage, &whole, &quality)?;
    project::write_json(&spec, &data)?;
    Ok(verdict(json!({"ok": true, "source": spec, "next": format!("sdlc docs render {stage}")})))
}

pub fn render(ctx: &Ctx, owner: &Path, stage: &str) -> Res {
    let conf = cfg(ctx)?;
    let kind = project::s(&conf, &["types", stage]).to_owned();
    let quality = project::s(&conf, &["quality"]).to_owned();
    let folder = owner.join(project::s(&conf, &["dir"]));
    let (spec, html, receipt_path) = (folder.join(format!("{stage}.json")), folder.join(format!("{stage}.html")), folder.join(format!("{stage}.receipt.json")));
    let srcs = sources(owner, stage);
    let (entries, whole) = digests(ctx, &srcs);
    if !spec.exists() {
        let names: Vec<String> = srcs.iter().map(|s| project::rel(ctx, s)).collect();
        return fail_with(
            format!(
                "stage document source missing; author {} from {} (Archify {kind}), then rerun `sdlc docs render {stage}`",
                project::rel(ctx, &spec),
                names.join(", ")
            ),
            json!({"recipe": recipe(ctx, owner, stage, &whole)?}),
        );
    }
    if let Some(why) = tooling(ctx)? {
        return fail(why);
    }
    let script = skill_dir(ctx).join("bin").join("archify.mjs").to_string_lossy().into_owned();
    let (spec_s, html_s) = (spec.to_string_lossy().into_owned(), html.to_string_lossy().into_owned());
    let argv = ["node", script.as_str(), "deliver", kind.as_str(), spec_s.as_str(), html_s.as_str(), "--quality", quality.as_str(), "--json"];
    let out = project::run_cmd(ctx, &argv, Opts { env: NO_NETWORK, ..Opts::default() });
    let receipt = if out.code == 0 { receipt_of(&out.stdout) } else { None };
    let Some(receipt) = receipt else {
        let text = if out.stderr.trim().is_empty() { out.stdout.trim() } else { out.stderr.trim() };
        let tail: String = text.chars().rev().take(400).collect::<Vec<_>>().into_iter().rev().collect();
        let what = if out.code != 0 { format!("exited {}", out.code) } else { "printed no receipt (exit 0)".into() };
        return fail_with(
            format!("archify deliver {what}: {}", if tail.is_empty() { "no output" } else { &tail }),
            json!({"argv": argv, "recipe": recipe(ctx, owner, stage, &whole)?}),
        );
    };
    let record = json!({
        "stage": stage,
        "type": kind,
        "sources": entries,
        "source_digest": whole,
        "specification_sha256": receipt.get("specification").and_then(|s| s.get("sha256")).cloned().unwrap_or(Value::Null),
        "artifact_sha256": receipt.get("artifact").and_then(|s| s.get("sha256")).cloned().unwrap_or(Value::Null),
        "validation": validation(&receipt, &quality),
        "archify_version": version(ctx),
        "delivered_at": project::now_iso(),
    });
    project::write_json(&receipt_path, &record)?;
    Ok(verdict(json!({"ok": true, "html": html, "receipt": receipt_path, "validation": record["validation"]})))
}

/// The stage document exists and was delivered from the sources as they are now (`artifact_matches` says whether the
/// HTML is still the bytes Archify delivered). With docs off the callers get the skipped verdict instead.
pub fn check(ctx: &Ctx, owner: &Path, stage: &str) -> Res {
    if !enabled(ctx)? {
        return Ok(skipped());
    }
    let folder = docs_dir(ctx, owner)?;
    let (html, receipt_path) = (folder.join(format!("{stage}.html")), folder.join(format!("{stage}.receipt.json")));
    let (entries, whole) = digests(ctx, &sources(owner, stage));
    if !html.exists() || !receipt_path.exists() {
        return fail_with(
            format!("stage document missing; author {stage}.json in {}, then `sdlc docs render {stage}`", project::rel(ctx, &folder)),
            json!({"html": html, "source_digest": whole, "recipe": recipe(ctx, owner, stage, &whole)?}),
        );
    }
    let receipt = project::read_json(&receipt_path, json!({}))?;
    if receipt.get("source_digest").and_then(Value::as_str) != Some(whole.as_str()) {
        let before: Vec<(&str, &str)> =
            receipt["sources"].as_array().into_iter().flatten().filter_map(|e| Some((e["resource"].as_str()?, e["digest"].as_str()?))).collect();
        let mut changed: Vec<&str> = entries
            .iter()
            .filter(|e| before.iter().find(|(r, _)| Some(*r) == e["resource"].as_str()).map(|(_, d)| *d) != e["digest"].as_str())
            .filter_map(|e| e["resource"].as_str())
            .collect();
        if changed.is_empty() {
            changed = entries.iter().filter_map(|e| e["resource"].as_str()).collect();
        }
        return fail_with(
            format!("stage document is stale: {} changed since {stage}.html was delivered; rerun `sdlc docs render {stage}`", changed.join(", ")),
            json!({"html": html, "changed": changed, "source_digest": whole, "recipe": recipe(ctx, owner, stage, &whole)?}),
        );
    }
    let matches = receipt.get("artifact_sha256").and_then(Value::as_str) == Some(sha256(&std::fs::read(&html).unwrap_or_default()).as_str());
    Ok(verdict(json!({"ok": true, "html": html, "fresh": true, "artifact_matches": matches, "validation": receipt.get("validation"), "source_digest": whole})))
}

/// Show the acceptor the delivered document; an opener failure is reported, never a blocked verdict.
pub fn open(ctx: &Ctx, owner: &Path, stage: &str) -> Res {
    let mut out = check(ctx, owner, stage)?;
    let mut why: Option<String> = if ctx.env.nonempty("CI").is_some() {
        Some("CI set".into())
    } else if !project::truthy(project::get(&cfg(ctx)?, &["open"])) {
        Some("[docs] open = false".into())
    } else {
        None
    };
    if why.is_none() && !installed(ctx) {
        why = tooling(ctx)?;
    }
    if why.is_none() {
        let html = out["html"].as_str().unwrap_or("").to_owned();
        let opener = skill_dir(ctx).join("bin").join("open-artifact.mjs").to_string_lossy().into_owned();
        let ran = project::run_cmd(ctx, &["node", &opener, &html], Opts { env: NO_NETWORK, timeout: Some(Duration::from_secs(10)), ..Opts::default() });
        if ran.code != 0 {
            let text = if ran.stderr.trim().is_empty() { format!("open-artifact.mjs exited {}", ran.code) } else { ran.stderr.trim().to_owned() };
            why = Some(text.chars().rev().take(200).collect::<Vec<_>>().into_iter().rev().collect());
        }
    }
    out.insert("opened".into(), why.is_none().into());
    if let Some(why) = why {
        out.insert("reason".into(), why.into());
    }
    Ok(out)
}

/// One bullet per delivered stage document, with its receipt's validation line; empty when none. A committed receipt
/// is data (the line lands in pr-body.md and the feature concept), so only a well-formed line is copied.
pub fn documents(ctx: &Ctx, owner: &Path) -> Res<Vec<String>> {
    let folder = docs_dir(ctx, owner)?;
    let Ok(entries) = std::fs::read_dir(&folder) else { return Ok(vec![]) };
    let mut pages: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "html")).collect();
    pages.sort();
    Ok(pages
        .iter()
        .map(|html| {
            let receipt = project::read_json(&html.with_extension("receipt.json"), json!({})).unwrap_or_default();
            let line = receipt.get("validation").and_then(Value::as_str).filter(|l| VALIDATION_LINE.is_match(l)).unwrap_or("unrecognised receipt");
            let stem = html.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            format!("- {stem}: {} ({line})", project::rel(ctx, html))
        })
        .collect())
}

// --- the `archify` bootstrap step, called from knowledge::STEPS ---

/// The installed version as the step's detail (no subprocess); Skipped when docs are off or Node is unusable.
pub fn archify_present(ctx: &Ctx, _: &Value) -> crate::knowledge::Step<crate::knowledge::Presence> {
    use crate::knowledge::{Presence, Stop};
    if !enabled(ctx)? {
        return Err(Stop::Skipped("docs disabled".into()));
    }
    if installed(ctx) {
        return Ok(Presence::Yes(Some(format!("Archify skill {}", version(ctx).unwrap_or_else(|| "unknown".into())))));
    }
    if let Some(why) = node_problem(ctx)? {
        return Err(Stop::Skipped(why));
    }
    Ok(Presence::No)
}

/// Third-party npm code runs only when the project opted in ([knowledge] auto_install); otherwise the command is reported.
pub fn install_archify(ctx: &Ctx, conf: &Value) -> crate::knowledge::Step<String> {
    use crate::knowledge::{Stop, ran};
    if !project::truthy(conf.get("auto_install")) {
        return Err(Stop::Skipped(format!(
            "Archify skill missing; install it with `{}`, or set [knowledge] auto_install = true and rerun `sdlc knowledge bootstrap`",
            install_cmd()
        )));
    }
    ran(ctx, INSTALL, || installed(ctx))?;
    Ok(format!("Archify skill {}", version(ctx).unwrap_or_else(|| "unknown".into())))
}
