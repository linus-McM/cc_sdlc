//! The ordered stage table, and the new/check/accept lifecycle shared by intent.md, spec.md, plan.md.

use crate::artifacts as a;
use crate::project::{self, Ctx, Res, Verdict, fail, fail_with, verdict};
use crate::{build, deploy, knowledge, packs, pyjson};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The six stages, in pipeline order: plan, design and build each write an artifact that gates the next stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Plan,
    Design,
    Build,
    Test,
    Deploy,
    Maintain,
}

impl Stage {
    pub const ALL: [Stage; 6] = [Stage::Plan, Stage::Design, Stage::Build, Stage::Test, Stage::Deploy, Stage::Maintain];

    pub fn name(self) -> &'static str {
        match self {
            Stage::Plan => "plan",
            Stage::Design => "design",
            Stage::Build => "build",
            Stage::Test => "test",
            Stage::Deploy => "deploy",
            Stage::Maintain => "maintain",
        }
    }

    pub fn parse(name: &str) -> Option<Stage> {
        Stage::ALL.into_iter().find(|s| s.name() == name)
    }

    /// The artifact the stage writes; None for the stages after build.
    pub fn artifact(self) -> Option<&'static str> {
        match self {
            Stage::Plan => Some("intent.md"),
            Stage::Design => Some("spec.md"),
            Stage::Build => Some("plan.md"),
            _ => None,
        }
    }

    /// The artifact that must be accepted before this stage writes its own.
    pub fn prerequisite(self) -> Option<&'static str> {
        match self {
            Stage::Design => Stage::Plan.artifact(),
            Stage::Build => Stage::Design.artifact(),
            _ => None,
        }
    }

    pub fn next(self) -> Option<Stage> {
        Stage::ALL.into_iter().skip_while(|s| *s != self).nth(1)
    }

    /// The slash command that runs the stage.
    pub fn command(self) -> String {
        format!("/sdlc:{}", self.name())
    }
}

/// The lifecycle every artifact stage shares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    New,
    Check,
    Accept,
}

/// stage -> artifact it writes. Order is the pipeline: each artifact gates the next stage.
pub const ARTIFACTS: &[(&str, &str)] = &[("plan", "intent.md"), ("design", "spec.md"), ("build", "plan.md")];
/// The one acceptance the user gives: it covers intent.md, spec.md and plan.md; the earlier accepts only record that a check passed.
pub const APPROVAL: Stage = Stage::Build;
/// The loop ends when the test stage is done; deploy and maintain are optional follow-ups.
pub const COMPLETE: &str = "complete";

/// The artifact `stage` writes; a refusal for a stage that writes none.
pub fn artifact(stage: &str) -> Res<&'static str> {
    match Stage::parse(stage).and_then(Stage::artifact) {
        Some(artifact) => Ok(artifact),
        None => fail(format!("{} writes no artifact; only plan, design and build do", pyjson::repr(stage))),
    }
}

/// The slash command after `stage`'s; a refusal after maintain, the last stage, or for an unknown stage.
pub fn next_command(stage: &str) -> Res<String> {
    match Stage::parse(stage) {
        Some(s) => s.next().map(Stage::command).map_or_else(|| fail(format!("{stage} is the last stage; no command follows it")), Ok),
        None => fail(format!("unknown stage {}", pyjson::repr(stage))),
    }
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
    refuse_existing(ctx, Stage::Plan, &feature)?;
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
fn refuse_existing(ctx: &Ctx, stage: Stage, feature: &Path) -> Res<()> {
    let artifact = artifact(stage.name())?;
    let path = feature.join(artifact);
    let Ok(text) = std::fs::read_to_string(&path) else { return Ok(()) };
    if a::status(&text).as_deref() == Some("accepted") {
        let next = if stage == APPROVAL { "sdlc build resume".to_owned() } else { format!("continue with {}", next_command(stage.name())?) };
        return fail_with(
            format!("{artifact} is accepted; `{} new` never overwrites an accepted artifact", stage.name()),
            json!({"slug": project::file_name(feature), "path": path, "next": next}),
        );
    }
    if !untouched(ctx, artifact, &text)? {
        return fail_with(
            format!("{} already exists", path.display()),
            json!({"slug": project::file_name(feature), "path": path, "next": format!("edit {artifact}, then `{} check`; delete it first to start over", stage.name())}),
        );
    }
    Ok(())
}

pub fn new(stage: Stage, ctx: &Ctx, title: Option<&str>, slug: Option<&str>) -> Res {
    let artifact = artifact(stage.name())?;
    let mut config_note = None;
    let (feature, title, author) = if stage == Stage::Plan {
        let title = title.unwrap_or("");
        let (feature, note) = create_feature(ctx, title)?;
        config_note = note;
        (feature, title.to_owned(), Some(project::author(ctx)))
    } else {
        let feature = gated(ctx, slug, stage.prerequisite())?;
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
    let mut out = verdict(
        json!({"ok": true, "slug": project::file_name(&feature), "path": path, "next": format!("fill every section of {artifact}, then `{} check`", stage.name())}),
    );
    if let Some(note) = config_note {
        out.insert("config".into(), note);
    }
    if stage == Stage::Plan {
        out.insert("knowledge".into(), Value::Object(knowledge::brief(project::attempt(|| knowledge::bootstrap(ctx, false, true, false)))));
    }
    Ok(out)
}

pub fn check(stage: Stage, ctx: &Ctx, slug: Option<&str>) -> Res {
    let artifact = artifact(stage.name())?;
    let feature = gated(ctx, slug, stage.prerequisite())?;
    let path = feature.join(artifact);
    if !path.exists() {
        return fail_with(format!("{artifact} missing; run `{} new`", stage.name()), json!({"slug": project::file_name(&feature)}));
    }
    let text = project::read_text(&path)?;
    let mut problems = a::validate(&text, a::required(artifact));
    if problems.is_empty() {
        problems = trace(stage, &feature, &text)?;
    }
    if !problems.is_empty() {
        return fail_with(problems.join("; "), json!({"slug": project::file_name(&feature), "path": path, "problems": problems}));
    }
    let mut out = verdict(json!({"ok": true, "slug": project::file_name(&feature), "path": path, "problems": []}));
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
    let parsed = build::Plan::parse(plan);
    let steps: Vec<String> = parsed.steps.iter().map(|(n, t)| format!("{n}. {t}")).collect();
    Ok(json!({
        "outcome": a::section(&intent, "Proposed outcome").unwrap_or_default(),
        "requirements": requirements,
        "files": parsed.files,
        "steps": steps,
        "risks": a::section(plan, "Risks").unwrap_or_default()
    }))
}

/// Problems with the chain requirement -> step: spec.md numbers its requirements, plan.md numbers its steps and every requirement is cited by one.
pub fn trace(stage: Stage, feature: &Path, text: &str) -> Res<Vec<String>> {
    if stage == Stage::Design {
        return Ok(if a::requirement_ids(text).is_empty() {
            vec!["Requirements must be a numbered list (`1. ...`): plan.md and review.md cite each one as R1, R2, ...".to_owned()]
        } else {
            vec![]
        });
    }
    if stage != Stage::Build {
        return Ok(vec![]);
    }
    let order = a::section(text, "Order of work").unwrap_or_default();
    let plan = build::Plan::parse(text);
    let mut problems = vec![];
    let bad: Vec<String> = plan.files.into_iter().filter(|p| a::malformed(p)).collect();
    if !bad.is_empty() {
        problems.push(format!("Files that change has malformed paths: {}; list one repo-relative path per line, notes in parentheses", bad.join(", ")));
    }
    if plan.steps.is_empty() {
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

pub fn accept(stage: Stage, ctx: &Ctx, slug: Option<&str>) -> Res {
    let mut out = check(stage, ctx, slug)?;
    out.remove("summary");
    let feature = gated(ctx, slug, stage.prerequisite())?;
    let path = feature.join(artifact(stage.name())?);
    let pack = packs::GATED.contains(&stage.name()).then(|| project::attempt(|| packs::require(ctx, &feature, stage.name())));
    project::write_text(&path, &a::set_meta(&project::read_text(&path)?, "Status", "accepted"))?;
    let approved = if stage == APPROVAL { Some(build::approve(ctx, &feature)?) } else { None };
    let actor = if stage == APPROVAL { project::author(ctx) } else { format!("process:sdlc-{}", stage.name()) };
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
    out.insert("next".into(), if stage == APPROVAL { "sdlc build resume".to_owned() } else { next_command(stage.name())? }.into());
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
    let mut out = verdict(json!({"ok": true, "slug": project::file_name(&feature), "artifacts": state, "next": next}));
    if next == COMPLETE {
        out.insert("optional".into(), if deploy::released(&feature)? { "/sdlc:maintain" } else { "/sdlc:deploy" }.into());
    }
    Ok(out)
}
