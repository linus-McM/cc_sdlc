//! Test-stage mechanics: run the feedback loop, write test-report.json, validate review.md.

use crate::artifacts as a;
use crate::project::{self, Ctx, Res, Verdict, fail, fail_with, verdict};
use crate::{build, checkpoint, knowledge, packs};
use regex::Regex;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::LazyLock;

pub const DONE: &str = "complete: the feature is built, tested and reviewed. /sdlc:deploy is optional";
static IMPORTANT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s*[-*]\s*Important:.*$").expect("valid"));
/// Left as it is, with the reason.
static WONTFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bwontfix:\s*\S").expect("valid"));
static RESOLVED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bfixed:\s*\S|\bwontfix:\s*\S").expect("valid"));
/// The rest of a `## Built-in review` line after `/<skill>` that records the skill as not run (`: skipped, <why>`,
/// `skipped`, `(skipped: ...)`, `: not run`). Any other line (`: none`, `: <count> findings, ...`, `: clean`) records a run.
static NOT_RAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bskipped\b|\bnot\s+run\b").expect("valid"));

pub fn report(feature: &Path) -> Res<Option<Value>> {
    let rep = project::read_json(&feature.join("test-report.json"), Value::Null)?;
    Ok((!rep.is_null()).then_some(rep))
}

/// Why a recorded `head` no longer stands for the code: missing, or code committed since (SDLC-only commits do not count).
fn moved(ctx: &Ctx, head: Option<&str>, what: &str, rerun: &str) -> Res<Option<String>> {
    let Some(head) = head.filter(|h| !h.is_empty()) else {
        return Ok(Some(format!("{what} records no head; rerun {rerun}")));
    };
    Ok(match checkpoint::code_since(ctx, head) {
        Ok(files) if files.is_empty() => None,
        Ok(files) => Some(format!("code changed since {what} ({}); rerun {rerun}", files.join(", "))),
        Err(b) => Some(format!("{what}: {b}; rerun {rerun}")),
    })
}

/// Why test-report.json does not show a passing run of the current code; empty when it does.
pub fn report_problems(ctx: &Ctx, feature: &Path) -> Res<Vec<String>> {
    Ok(match report(feature)? {
        None => vec!["test-report.json missing; run `test run`".to_owned()],
        Some(rep) if !project::truthy(rep.get("passed")) => vec!["test-report.json shows failures".to_owned()],
        Some(rep) => moved(ctx, rep.get("head").and_then(Value::as_str), "`test run`", "`test run` and `test review`")?.into_iter().collect(),
    })
}

/// Why the recorded review does not cover the current code; empty when `test review` passed at a commit the code has not left.
pub fn review_problems(ctx: &Ctx, feature: &Path) -> Res<Vec<String>> {
    let rep = report(feature)?.unwrap_or_default();
    match rep.get("review") {
        None => Ok(vec!["the review was never recorded; run `test review`".to_owned()]),
        Some(review) => Ok(moved(ctx, review.get("head").and_then(Value::as_str), "`test review`", "`test review`")?.into_iter().collect()),
    }
}

pub fn run(ctx: &Ctx, feature: &Path) -> Res {
    let cfg = project::config(ctx)?;
    if project::s(&cfg, &["commands", "test"]).trim().is_empty() {
        return fail("[commands] test is empty, so nothing would be tested; set [commands] test in .sdlc.toml");
    }
    build::require_untampered(feature)?;
    // An untampered approval pinned plan.md, so it exists: parse it once for every check below.
    let plan = build::Plan::read(feature)?;
    let log = project::read_jsonl(&feature.join("tdd.jsonl"))?;
    let n_cycles = build::cycles(&log);
    let require_tdd = project::truthy(project::get(&cfg, &["build", "require_tdd"]));
    if require_tdd && n_cycles == 0 {
        return fail("no red->green cycle recorded; run `build red <step>` before implementing");
    }
    if require_tdd {
        let missing = plan.missing(&log);
        if !missing.is_empty() {
            return fail_with(
                format!(
                    "no red->green cycle for plan.md step(s) {}; run `build red <n>` then `build green <n>` for each, or take the step out of plan.md",
                    missing.join(", ")
                ),
                json!({"missing": missing}),
            );
        }
    }
    let untouched = build::untouched_in(ctx, feature, &plan)?;
    if !untouched.is_empty() {
        return fail_with("plan.md lists files the build never changed; change them, or take them out of 'Files that change'", json!({"untouched": untouched}));
    }
    let deviations = build::deviations_in(feature, &plan)?;
    if build::simplify_required(ctx)? && !build::simplified(&log) {
        return fail_with(
            "/simplify has not run since the last green step; run `/simplify` over the branch diff, then `sdlc build simplify`",
            json!({"next": "sdlc build simplify"}),
        );
    }
    let mut results = build::run_checks(ctx, &cfg, &["test", "lint", "build"]);
    if knowledge::enabled(ctx)? {
        results.push(Value::Object(knowledge_result(ctx)?));
    }
    let failed: Vec<Value> = results.iter().filter(|r| r["exit"] != 0).map(|r| r["name"].clone()).collect();
    project::write_json(
        &feature.join("test-report.json"),
        &json!({"passed": failed.is_empty(), "results": results, "cycles": n_cycles, "deviations": deviations, "head": project::head_commit(ctx), "ts": project::today()}),
    )?;
    if !failed.is_empty() {
        return fail_with("checks failed: fix the code, not the tests", json!({"failed": failed, "results": results}));
    }
    project::attempt(|| knowledge::publish(ctx, feature, "process:sdlc-test"));
    let brief: Vec<Value> = results.iter().map(|r| json!({"name": r["name"], "exit": r["exit"]})).collect();
    let mut out = verdict(
        json!({"ok": true, "failed": [], "results": brief, "next": "run the review (`workflow`, else the sdlc:reviewer agent inline) and pipe its findings JSON to `sdlc test review --from -`; pipe each built-in review to `sdlc test merge <skill> --from -`; then `sdlc test review`"}),
    );
    if !deviations.is_empty() {
        out.insert("deviations".into(), Value::Object(deviations));
    }
    if ensure_review_md(ctx)? {
        out.insert("review_md".into(), "REVIEW.md created from the plugin template".into());
    }
    out.insert("base_ref".into(), ensure_base_ref(ctx)?.into());
    Ok(out)
}

/// The review base: `[knowledge] pack_base` (the branch the review diffs against).
pub fn base(ctx: &Ctx) -> Res<String> {
    Ok(project::s(&*project::config(ctx)?, &["knowledge", "pack_base"]).to_owned())
}

fn resolves(ctx: &Ctx, rev: &str) -> bool {
    project::run_git(ctx, &["rev-parse", "--verify", "-q", rev]).code == 0
}

/// Make `origin/HEAD` resolve, so Claude Code's built-in reviews (`git log origin/HEAD...`) can run: an `origin` remote
/// without a HEAD gets `git remote set-head origin <base>` (local, no network); with no `origin` remote,
/// refs/remotes/origin/HEAD points at the local base branch. Returns what it did.
pub fn ensure_base_ref(ctx: &Ctx) -> Res<String> {
    if resolves(ctx, "refs/remotes/origin/HEAD") {
        return Ok("origin/HEAD resolves".into());
    }
    let base = base(ctx)?;
    let remote = project::run_git(ctx, &["remote", "get-url", "origin"]).code == 0;
    let tracking = format!("refs/remotes/origin/{base}");
    let local = format!("refs/heads/{base}");
    let (argv, done): (Vec<&str>, String) = if remote && resolves(ctx, &tracking) {
        (vec!["remote", "set-head", "origin", &base], format!("set origin/HEAD to origin/{base} (git remote set-head origin {base})"))
    } else if resolves(ctx, &local) {
        let why = if remote { format!("origin has no {base} branch") } else { "no origin remote".to_owned() };
        (vec!["symbolic-ref", "refs/remotes/origin/HEAD", &local], format!("{why}: pointed refs/remotes/origin/HEAD at {local}"))
    } else {
        return Ok(format!(
            "origin/HEAD does not resolve and there is no branch {base}; set [knowledge] pack_base to the branch this work merges into, then rerun `sdlc test run`"
        ));
    };
    let out = project::run_git(ctx, &argv);
    if out.code != 0 || !resolves(ctx, "refs/remotes/origin/HEAD") {
        return Ok(format!("could not make origin/HEAD resolve (git {}): {}", argv.join(" "), out.stderr.trim()));
    }
    Ok(done)
}

/// Copy the template REVIEW.md to the project root when there is none; true when it was created.
pub fn ensure_review_md(ctx: &Ctx) -> Res<bool> {
    let path = ctx.root.join("REVIEW.md");
    if path.exists() {
        return Ok(false);
    }
    project::write_text(&path, &project::read_text(&ctx.templates().join("REVIEW.md"))?)?;
    Ok(true)
}

/// The OKF conformance check as one more feedback-loop row; only conformance findings fail it.
pub fn knowledge_result(ctx: &Ctx) -> Res<Verdict> {
    let v = knowledge::check(ctx)?;
    let list = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
    let (conformance, policy) = (list("conformance"), list("policy"));
    let mut lines: Vec<String> = conformance.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect();
    lines.extend(policy.iter().filter_map(|x| x.as_str().map(|s| format!("policy: {s}"))));
    let trust = v.get("trust").map_or_else(|| "none".to_owned(), crate::pyjson::str_of);
    let mut tail = vec![format!("conformance: {} policy: {} trust: {trust}", conformance.len(), policy.len())];
    tail.extend(lines[lines.len().saturating_sub(19)..].iter().cloned());
    Ok(verdict(
        json!({"name": "knowledge", "cmd": "sdlc knowledge check", "exit": if v.get("ok") == Some(&Value::Bool(true)) { 0 } else { 1 }, "tail": tail.join("\n")}),
    ))
}

/// Findings tagged `- Important:` / `- Nit:` in a review.md body.
pub fn count(text: &str, tag: &str) -> usize {
    project::regex(&format!(r"(?m)^\s*[-*]\s*{}:", regex::escape(tag))).find_iter(text).count()
}

/// review.md validated against REVIEW.md's three passes, with its finding counts (`open` holds the unresolved lines).
pub fn findings(feature: &Path) -> Res<(Verdict, Vec<String>)> {
    findings_in(feature, &review_text(feature)?)
}

fn review_text(feature: &Path) -> Res<String> {
    let path = feature.join("review.md");
    if !path.exists() {
        return fail("review.md missing; run the review passes from REVIEW.md and write the findings");
    }
    project::read_text(&path)
}

fn findings_in(feature: &Path, text: &str) -> Res<(Verdict, Vec<String>)> {
    let problems = a::validate(text, a::required("review.md"));
    if !problems.is_empty() {
        return fail_with(problems.join("; "), json!({"problems": problems}));
    }
    let spec = feature.join("spec.md");
    let wanted = if spec.exists() { a::requirement_ids(&project::read_text(&spec)?) } else { vec![] };
    let cited = a::cited(&a::section(text, "Compliance").unwrap_or_default());
    let missing: Vec<String> = wanted.iter().filter(|n| !cited.contains(n)).map(|n| format!("R{n}")).collect();
    if !missing.is_empty() {
        return fail_with(
            format!(
                "review.md Compliance gives no verdict on {}; add one line per spec.md requirement: `- R<n>: met, <evidence>` or `- Important: R<n> ...`",
                missing.join(", ")
            ),
            json!({"missing": missing}),
        );
    }
    let important: Vec<&str> = IMPORTANT.find_iter(text).map(|m| m.as_str()).collect();
    let still: Vec<String> = important.iter().filter(|l| !RESOLVED.is_match(l)).map(|l| l.trim().to_owned()).collect();
    let wontfix = important.iter().filter(|l| WONTFIX.is_match(l)).count();
    Ok((verdict(json!({"important": important.len(), "nits": count(text, "Nit"), "wontfix": wontfix})), still))
}

/// Built-in review skills with no line under review.md "## Built-in review"; a `gortex-*` skill counts only while Gortex is
/// on. The binary cannot see the skill run; the line is Claude's record that it ran and its findings were merged into the passes.
/// A `- /<skill>: skipped, <why>` line records only a `gortex-*` skill: the Claude Code reviews can always run.
pub fn builtin_missing(ctx: &Ctx, review_md: &str) -> Res<Vec<String>> {
    Ok(builtin_record(ctx, review_md)?.0)
}

/// The `[test] builtin_review` skills the gate asks for: a `gortex-*` one only while Gortex is on.
pub fn builtin_names(ctx: &Ctx) -> Res<Vec<String>> {
    let gortex = crate::gortex::enabled(ctx)?;
    Ok(project::strings(project::get(&*project::config(ctx)?, &["test", "builtin_review"]))
        .into_iter()
        .filter(|n| gortex || !n.starts_with("gortex-"))
        .collect())
}

/// (missing, skipped): the skills `builtin_missing` reports, and those of them whose only line says `skipped`.
fn builtin_record(ctx: &Ctx, review_md: &str) -> Res<(Vec<String>, Vec<String>)> {
    if ctx.env.off("SDLC_BUILTIN_REVIEW") {
        return Ok((vec![], vec![]));
    }
    let body = a::section(review_md, "Built-in review").unwrap_or_default();
    let names = builtin_names(ctx)?;
    let (mut missing, mut skipped) = (vec![], vec![]);
    for name in &names {
        let lines: Vec<String> =
            project::regex(&format!(r"(?m)^\s*[-*]\s*/{}\b(.*)$", regex::escape(name))).captures_iter(&body).map(|c| c[1].to_owned()).collect();
        let counted = lines.iter().any(|rest| name.starts_with("gortex-") || !NOT_RAN.is_match(rest));
        if !counted {
            missing.push(format!("/{name}"));
            if !lines.is_empty() {
                skipped.push(format!("/{name}"));
            }
        }
    }
    Ok((missing, skipped))
}

/// The test stage's exit, and the end of the loop: every requirement has a verdict and no Important finding is open.
pub fn review(ctx: &Ctx, feature: &Path) -> Res {
    let text = review_text(feature)?;
    let (counts, still) = findings_in(feature, &text)?;
    let (missing, skipped) = builtin_record(ctx, &text)?;
    if !missing.is_empty() {
        let mut reason = format!(
            "review.md records no {} pass; run each skill over the branch, merge its findings into Bugs and Security, and add one line per skill under `## Built-in review`: `- /<skill>: <count> findings, merged` or `- /<skill>: none`",
            missing.join(", ")
        );
        if !skipped.is_empty() {
            reason.push_str(&format!(
                "; `skipped` counts only for /gortex-pr-review: run {} (`sdlc test run` makes origin/HEAD resolve for it)",
                skipped.join(", ")
            ));
        }
        return fail_with(reason, json!({"missing": missing}));
    }
    if !still.is_empty() {
        return fail_with(
            format!(
                "{} Important finding(s) still open in review.md; fix each with a red->green cycle and end its line with `fixed: <commit or note>`, or end it with `wontfix: <reason>` when the user decides to leave it",
                still.len()
            ),
            json!({"open": still}),
        );
    }
    build::require_untampered(feature)?;
    let problems = report_problems(ctx, feature)?;
    if !problems.is_empty() {
        return fail_with(format!("{}; the review covers a passing `test run` of this code", problems.join("; ")), json!({"problems": problems}));
    }
    let pack = project::attempt(|| packs::require(ctx, feature, "test"));
    if let Some(secrets) = pack.get("secrets") {
        if project::truthy(Some(secrets)) {
            return fail_with(pack["reason"].as_str().unwrap_or("").to_owned(), json!({"secrets": secrets}));
        }
    }
    let mut rep = report(feature)?.unwrap_or_default();
    rep["review"] = json!({"head": project::head_commit(ctx), "ts": project::today()});
    project::write_json(&feature.join("test-report.json"), &rep)?;
    let mut out = verdict(json!({"ok": true}));
    out.extend(counts);
    out.insert("path".into(), json!(feature.join("review.md")));
    out.insert("pack".into(), Value::Object(pack));
    out.insert("complete".into(), true.into());
    out.insert("next".into(), DONE.into());
    let deviations = build::deviations(feature)?;
    if !deviations.is_empty() {
        out.insert("deviations".into(), Value::Object(deviations));
    }
    Ok(out)
}
