//! The ordered stage table, and the new/check/accept lifecycle shared by intent.md, spec.md, plan.md.

use crate::artifacts as a;
use crate::project::{self, Ctx, Res, Verdict, fail, fail_with, verdict};
use crate::{build, deploy, knowledge, packs};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// stage -> artifact it writes. Order is the pipeline: each artifact gates the next stage.
pub const ARTIFACTS: &[(&str, &str)] = &[("plan", "intent.md"), ("design", "spec.md"), ("build", "plan.md")];
pub const COMMANDS: &[&str] = &["/sdlc:plan", "/sdlc:design", "/sdlc:build", "/sdlc:test", "/sdlc:deploy", "/sdlc:maintain"];
/// The one acceptance the user gives: it covers intent.md, spec.md and plan.md; the earlier accepts only record that a check passed.
pub const APPROVAL: &str = "build";
/// The loop ends when the test stage is done; deploy and maintain are optional follow-ups.
pub const COMPLETE: &str = "complete";

pub fn order() -> impl Iterator<Item = &'static str> {
    ARTIFACTS.iter().map(|(s, _)| *s)
}

pub fn artifact(stage: &str) -> &'static str {
    ARTIFACTS.iter().find(|(s, _)| *s == stage).map(|(_, a)| *a).expect("an artifact stage")
}

pub fn prerequisite(stage: &str) -> Option<&'static str> {
    let i = ARTIFACTS.iter().position(|(s, _)| *s == stage)?;
    (i > 0).then(|| ARTIFACTS[i - 1].1)
}

pub fn next_command(stage: &str) -> &'static str {
    let i = COMMANDS.iter().position(|c| *c == format!("/sdlc:{stage}")).expect("a known stage");
    COMMANDS[i + 1]
}

pub fn accepted(feature: &Path, artifact: &str) -> bool {
    std::fs::read_to_string(feature.join(artifact)).is_ok_and(|t| a::status(&t).as_deref() == Some("accepted"))
}

/// The feature directory, provided `artifact` (if any) has been accepted.
pub fn gated(ctx: &Ctx, slug: Option<&str>, artifact: Option<&str>) -> Res<PathBuf> {
    let feature = project::feature(ctx, slug)?;
    if let Some(artifact) = artifact {
        if !feature.join(artifact).exists() {
            return fail(format!("{artifact} missing; run the previous stage first"));
        }
        if !accepted(&feature, artifact) {
            let stage = ARTIFACTS.iter().find(|(_, n)| *n == artifact).map_or("", |(s, _)| *s);
            return fail(format!("{artifact} is not accepted; run `sdlc {stage} accept` before this stage"));
        }
    }
    Ok(feature)
}

/// The new feature directory, and the `config` note when this call wrote .sdlc.toml.
fn create_feature(ctx: &Ctx, title: &str) -> Res<(PathBuf, Option<Value>)> {
    if title.is_empty() {
        return fail("plan new needs a title");
    }
    let feature = project::home(ctx).join(a::slugify(title));
    refuse_existing(ctx, "plan", &feature)?;
    project::make_dir(&feature)?;
    let written = project::ensure_config(ctx)?.map(|toolchain| json!({"written": project::CONFIG_NAME, "toolchain": toolchain}));
    Ok((feature, written))
}

/// Whether an artifact still is the template `new` wrote: every section as the template has it, and not accepted.
pub fn untouched(ctx: &Ctx, artifact: &str, text: &str) -> Res<bool> {
    if a::status(text).as_deref() == Some("accepted") {
        return Ok(false);
    }
    let template = a::render(&ctx.templates().join(artifact), &[("date", ""), ("title", ""), ("author", "")])?;
    Ok(a::sections(text) == a::sections(&template))
}

/// `new` never clobbers work: it refuses an accepted artifact, and one edited since the template; an untouched template is rewritten.
fn refuse_existing(ctx: &Ctx, stage: &str, feature: &Path) -> Res<()> {
    let artifact = artifact(stage);
    let path = feature.join(artifact);
    let Ok(text) = std::fs::read_to_string(&path) else { return Ok(()) };
    if a::status(&text).as_deref() == Some("accepted") {
        let next = if stage == APPROVAL { "sdlc build resume".to_owned() } else { format!("continue with {}", next_command(stage)) };
        return fail_with(
            format!("{artifact} is accepted; `{stage} new` never overwrites an accepted artifact"),
            json!({"slug": name(feature), "path": path, "next": next}),
        );
    }
    if !untouched(ctx, artifact, &text)? {
        return fail_with(
            format!("{} already exists", path.display()),
            json!({"slug": name(feature), "path": path, "next": format!("edit {artifact}, then `{stage} check`; delete it first to start over")}),
        );
    }
    Ok(())
}

pub fn name(feature: &Path) -> String {
    project::file_name(feature)
}

pub fn new(stage: &str, ctx: &Ctx, title: Option<&str>, slug: Option<&str>) -> Res {
    let artifact = artifact(stage);
    let mut config_note = None;
    let (feature, title, author) = if stage == "plan" {
        let title = title.unwrap_or("");
        let (feature, note) = create_feature(ctx, title)?;
        config_note = note;
        (feature, title.to_owned(), Some(project::author(ctx)))
    } else {
        let feature = gated(ctx, slug, prerequisite(stage))?;
        refuse_existing(ctx, stage, &feature)?;
        let title = a::title(&project::read_text(&feature.join("intent.md"))?);
        (feature, title, None)
    };
    let date = project::today();
    let mut fields = vec![("date", date.as_str()), ("title", title.as_str())];
    if let Some(author) = &author {
        fields.push(("author", author));
    }
    let path = feature.join(artifact);
    project::write_text(&path, &a::render(&ctx.templates().join(artifact), &fields)?)?;
    let mut out = verdict(json!({"ok": true, "slug": name(&feature), "path": path, "next": format!("fill every section of {artifact}, then `{stage} check`")}));
    if let Some(note) = config_note {
        out.insert("config".into(), note);
    }
    if stage == "plan" {
        out.insert("knowledge".into(), Value::Object(knowledge::brief(project::attempt(|| knowledge::bootstrap(ctx, false, true, false)))));
    }
    Ok(out)
}

pub fn check(stage: &str, ctx: &Ctx, slug: Option<&str>) -> Res {
    let artifact = artifact(stage);
    let feature = gated(ctx, slug, prerequisite(stage))?;
    let path = feature.join(artifact);
    if !path.exists() {
        return fail_with(format!("{artifact} missing; run `{stage} new`"), json!({"slug": name(&feature)}));
    }
    let text = project::read_text(&path)?;
    let mut problems = a::validate(&text, a::required(artifact));
    if problems.is_empty() {
        problems = trace(stage, &feature, &text)?;
    }
    if !problems.is_empty() {
        return fail_with(problems.join("; "), json!({"slug": name(&feature), "path": path, "problems": problems}));
    }
    let mut out = verdict(json!({"ok": true, "slug": name(&feature), "path": path, "problems": []}));
    if stage == APPROVAL {
        out.insert("summary".into(), summary(&feature, &text)?);
    }
    Ok(out)
}

/// What the user approves at `build accept`, for Claude to quote verbatim: intent.md's outcome, spec.md's numbered
/// requirements, and plan.md's files, steps and risks.
pub fn summary(feature: &Path, plan: &str) -> Res<Value> {
    let intent = project::read_text(&feature.join("intent.md"))?;
    let spec = project::read_text(&feature.join("spec.md"))?;
    let requirements: Vec<String> =
        a::numbered(&a::section(&spec, "Requirements").unwrap_or_default()).into_iter().map(|(n, t)| format!("R{n}: {t}")).collect();
    let steps: Vec<String> = a::numbered(&a::section(plan, "Order of work").unwrap_or_default()).into_iter().map(|(n, t)| format!("{n}. {t}")).collect();
    Ok(json!({
        "outcome": a::section(&intent, "Proposed outcome").unwrap_or_default(),
        "requirements": requirements,
        "files": a::paths(&a::section(plan, "Files that change").unwrap_or_default()),
        "steps": steps,
        "risks": a::section(plan, "Risks").unwrap_or_default()
    }))
}

/// Problems with the chain requirement -> step: spec.md numbers its requirements, plan.md numbers its steps and every requirement is cited by one.
pub fn trace(stage: &str, feature: &Path, text: &str) -> Res<Vec<String>> {
    if stage == "design" {
        return Ok(if a::requirement_ids(text).is_empty() {
            vec!["Requirements must be a numbered list (`1. ...`): plan.md and review.md cite each one as R1, R2, ...".to_owned()]
        } else {
            vec![]
        });
    }
    if stage != "build" {
        return Ok(vec![]);
    }
    let order = a::section(text, "Order of work").unwrap_or_default();
    let mut problems = vec![];
    let bad: Vec<String> = a::paths(&a::section(text, "Files that change").unwrap_or_default()).into_iter().filter(|p| a::malformed(p)).collect();
    if !bad.is_empty() {
        problems.push(format!("Files that change has malformed paths: {}; list one repo-relative path per line, notes in parentheses", bad.join(", ")));
    }
    if a::numbered(&order).is_empty() {
        problems.push("Order of work must be numbered steps (`1. ...`): `build red|green <n>` records each one".to_owned());
    }
    let wanted = a::requirement_ids(&project::read_text(&feature.join("spec.md"))?);
    let cited = a::cited(&order);
    if !wanted.is_empty() {
        let missing: Vec<String> = wanted.iter().filter(|n| !cited.contains(n)).map(|n| format!("R{n}")).collect();
        if !missing.is_empty() {
            problems.push(format!("no Order of work step delivers {}; cite each spec.md requirement in the step that builds it", missing.join(", ")));
        }
        let unknown: Vec<String> = cited.iter().filter(|n| !wanted.contains(n)).map(|n| format!("R{n}")).collect();
        if !unknown.is_empty() {
            problems.push(format!("Order of work cites {}, which spec.md does not define", unknown.join(", ")));
        }
    }
    Ok(problems)
}

pub fn accept(stage: &str, ctx: &Ctx, slug: Option<&str>) -> Res {
    let mut out = check(stage, ctx, slug)?;
    out.remove("summary");
    let path = PathBuf::from(out["path"].as_str().expect("check returns a path"));
    let feature = path.parent().expect("an artifact sits in its feature").to_path_buf();
    let pack = packs::GATED.contains(&stage).then(|| project::attempt(|| packs::require(ctx, &feature, stage)));
    project::write_text(&path, &a::set_meta(&project::read_text(&path)?, "Status", "accepted"))?;
    let approved = if stage == APPROVAL { Some(build::approve(ctx, &feature)?) } else { None };
    let actor = if stage == APPROVAL { project::author(ctx) } else { format!("process:sdlc-{stage}") };
    let published = project::attempt(|| knowledge::publish(ctx, &feature, &actor));
    out.insert("status".into(), "accepted".into());
    out.insert("knowledge".into(), Value::Object(published));
    if let Some(pack) = pack {
        out.insert("pack".into(), Value::Object(pack));
    }
    if let Some(approved) = approved {
        out.insert("approved".into(), Value::Object(approved));
    }
    // After the approval the build itself is next: `build resume` names the step to start with.
    out.insert("next".into(), if stage == APPROVAL { "sdlc build resume" } else { next_command(stage) }.into());
    Ok(out)
}

/// The one /sdlc command to run next: the build while a plan step lacks its green (under `[build] require_tdd`), or COMPLETE once the test stage is done (`deploy::loop_complete`).
pub fn next_for(ctx: &Ctx, feature: &Path, state: &Verdict) -> Res<String> {
    for (stage, artifact) in ARTIFACTS {
        if state[*artifact] != "accepted" {
            return Ok(format!("/sdlc:{stage}"));
        }
    }
    let log = project::read_jsonl(&feature.join("tdd.jsonl"))?;
    let tdd = project::truthy(project::get(&*project::config(ctx)?, &["build", "require_tdd"]));
    if tdd && !build::missing_steps(feature, &log)?.is_empty() {
        return Ok("/sdlc:build".to_owned());
    }
    Ok(if deploy::loop_complete(ctx, feature)? { COMPLETE.to_owned() } else { "/sdlc:test".to_owned() })
}

/// An artifact's state: its `Status:` value, `draft` without one, `missing` when the file is absent.
pub fn artifact_state(feature: &Path, name: &str) -> String {
    std::fs::read_to_string(feature.join(name)).map_or_else(|_| "missing".into(), |text| a::status(&text).unwrap_or_else(|| "draft".into()))
}

pub fn status(ctx: &Ctx, slug: Option<&str>) -> Res {
    let feature = project::feature(ctx, slug)?;
    let mut state = Verdict::new();
    for (_, name) in ARTIFACTS {
        state.insert((*name).into(), artifact_state(&feature, name).into());
    }
    for name in ["test-report.json", "review.md", "deploy.json"] {
        state.insert(name.into(), if feature.join(name).exists() { "present" } else { "missing" }.into());
    }
    let next = next_for(ctx, &feature, &state)?;
    let mut out = verdict(json!({"ok": true, "slug": name(&feature), "artifacts": state, "next": next}));
    if next == COMPLETE {
        out.insert("optional".into(), if deploy::released(&feature)? { "/sdlc:maintain" } else { "/sdlc:deploy" }.into());
    }
    Ok(out)
}
