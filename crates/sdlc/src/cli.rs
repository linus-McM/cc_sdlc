//! One entry point: `sdlc <stage> <action> [arg]` prints a JSON verdict.
//!
//! COMMANDS is the one table of every (stage, action): the artifact that must already be accepted (None = no feature
//! needed), its mechanic, and the stage boundary it is, if any.

use crate::project::{self, Ctx, Env, Res, Verdict};
use crate::stages::{self, Action};
use crate::{build, checkpoint, deploy, docs, evals, findings, gortex, handover, knowledge, maintain, packs, pyjson, testing, workflows};
use clap::{Arg, ArgMatches, Command as Parser, value_parser};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// A mechanic: the root and env, the gated feature (when the command has a gate) and the parsed arguments.
pub type Mechanic = fn(&Ctx, Option<&Path>, &Args) -> Res;

/// One row of the command table.
#[derive(Clone, Copy)]
pub struct Command {
    pub stage: &'static str,
    pub action: Option<&'static str>,
    /// The artifact that must be accepted before the mechanic runs; the mechanic then receives the feature.
    pub gate: Option<&'static str>,
    pub run: Mechanic,
    /// A stage boundary: after a successful run, the checkpoint commits the verdict's `path` with this action label.
    pub boundary: Option<&'static str>,
    /// The boundary writes HANDOVER.md before its checkpoint (`handover::boundary`).
    pub handover: bool,
    /// The boundary refreshes the knowledge bundle before its checkpoint, so its files ride the same commit. Accepts do
    /// not: `stages::accept` already refreshes once, through `knowledge::publish`.
    pub refresh: bool,
}

impl Command {
    const fn new(stage: &'static str, action: &'static str, gate: Option<&'static str>, run: Mechanic) -> Self {
        Self { stage, action: Some(action), gate, run, boundary: None, handover: false, refresh: false }
    }

    const fn boundary(self, label: &'static str, handover: bool, refresh: bool) -> Self {
        Self { boundary: Some(label), handover, refresh, ..self }
    }
}

const PLAN: Option<&str> = Some("plan.md");

/// Every command, its gate, its mechanic and its boundary.
pub const COMMANDS: &[Command] = &[
    Command::new("plan", "new", None, |c, _, ns| lifecycle(c, ns, Action::New)),
    Command::new("plan", "check", None, |c, _, ns| lifecycle(c, ns, Action::Check)),
    Command::new("plan", "accept", None, |c, _, ns| lifecycle(c, ns, Action::Accept)).boundary("accept", true, false),
    Command::new("plan", "files", None, |c, _, ns| build::files(c, ns.slug.as_deref(), arg(ns), &ns.more)),
    Command::new("design", "new", None, |c, _, ns| lifecycle(c, ns, Action::New)),
    Command::new("design", "check", None, |c, _, ns| lifecycle(c, ns, Action::Check)),
    Command::new("design", "accept", None, |c, _, ns| lifecycle(c, ns, Action::Accept)).boundary("accept", true, false),
    Command::new("build", "new", None, |c, _, ns| lifecycle(c, ns, Action::New)),
    Command::new("build", "check", None, |c, _, ns| lifecycle(c, ns, Action::Check)),
    Command::new("build", "accept", None, |c, _, ns| lifecycle(c, ns, Action::Accept)).boundary("accept", true, false),
    Command::new("build", "red", PLAN, |c, f, ns| build::tdd(c, need(f)?, build::Phase::Red, arg(ns).unwrap_or("unnamed"), ns.only.as_deref())),
    Command::new("build", "green", PLAN, |c, f, ns| build::tdd(c, need(f)?, build::Phase::Green, arg(ns).unwrap_or("unnamed"), ns.only.as_deref())),
    Command::new("build", "resume", PLAN, |c, f, _| build::resume(c, need(f)?)),
    Command::new("build", "sync", PLAN, |c, f, _| build::sync(c, need(f)?)),
    Command::new("build", "simplify", PLAN, |c, f, _| build::simplify(c, need(f)?)),
    Command::new("build", "fix", PLAN, |_, f, ns| build::fix(need(f)?, arg(ns).unwrap_or("on"))),
    Command::new("build", "amend", None, |c, _, ns| build::amend(c, ns.slug.as_deref(), ns.step, ns.text.as_deref())),
    Command::new("test", "run", PLAN, |c, f, _| testing::run(c, need(f)?)),
    Command::new("test", "review", PLAN, |c, f, ns| match ns.from.as_deref() {
        Some(source) => findings::write_review(c, need(f)?, source),
        None => testing::review(c, need(f)?),
    })
    .boundary("review", true, true),
    Command::new("test", "merge", PLAN, |c, f, ns| findings::merge(c, need(f)?, arg(ns).unwrap_or(""), ns.from.as_deref().unwrap_or("-"))),
    Command::new("test", "evals", None, |c, _, _| evals::run(c)),
    Command::new("deploy", "check", PLAN, |c, f, ns| deploy::check(c, need(f)?, arg(ns).unwrap_or("dev"))),
    Command::new("deploy", "rehearse", PLAN, |c, f, _| deploy::rehearse(c, need(f)?)),
    Command::new("deploy", "record", PLAN, |c, f, ns| deploy::record(c, need(f)?, arg(ns).unwrap_or("dev"))).boundary("record {env}", true, true),
    Command::new("deploy", "pr", PLAN, |c, f, _| deploy::pr_body(c, need(f)?)),
    Command::new("maintain", "watch", None, |c, _, ns| maintain::watch(c, arg(ns))),
    Command::new("maintain", "propose", None, |c, _, ns| maintain::propose(c, arg(ns))).boundary("propose", false, false),
    Command::new("maintain", "ingest", None, |c, _, ns| maintain::ingest(c, arg(ns), ns.value)),
    Command::new("maintain", "lesson", None, |c, _, ns| maintain::lesson(c, arg(ns).unwrap_or(""))).boundary("lesson", false, true),
    Command::new("docs", "draft", None, run_docs),
    Command::new("docs", "render", None, run_docs),
    Command::new("docs", "check", None, run_docs),
    Command::new("docs", "open", None, run_docs),
    Command::new("knowledge", "bootstrap", None, |c, _, ns| knowledge::bootstrap(c, arg(ns) == Some("check"), true, ns.install || !in_session(c))),
    Command::new("knowledge", "status", None, |c, _, _| knowledge::status(c)),
    Command::new("knowledge", "refresh", None, |c, _, _| knowledge::refresh(c)).boundary("refresh", false, false),
    Command::new("knowledge", "check", None, |c, _, _| knowledge::check(c)),
    Command::new("knowledge", "unhook", None, |c, _, _| knowledge::unhook(c)),
    Command::new("knowledge", "pack", None, |c, _, ns| packs::build(c, ns.slug.as_deref(), arg(ns), ns.max_tokens)),
    Command::new("knowledge", "facts", None, |c, _, ns| gortex::facts(c, ns.slug.as_deref(), arg(ns))),
    Command::new("workflows", "list", None, |c, _, _| workflows::catalog(c)),
    Command::new("workflows", "env", None, |c, _, _| workflows::env(c)),
    Command::new("workflows", "gate", None, |c, _, ns| workflows::gate(c, arg(ns))),
    Command {
        stage: "status",
        action: None,
        gate: None,
        run: |c, _, ns| stages::status(c, ns.slug.as_deref()),
        boundary: None,
        handover: false,
        refresh: false,
    },
];

/// Parsed arguments: the positional stage/action/arg and the shared flags.
#[derive(Debug, Clone, Default)]
pub struct Args {
    pub stage: String,
    pub action: Option<String>,
    pub arg: Option<String>,
    pub slug: Option<String>,
    pub value: Option<f64>,
    pub only: Option<String>,
    pub max_tokens: Option<i64>,
    pub install: bool,
    pub from: Option<String>,
    /// Positional words after `arg`: the paths of `plan files add <path>...`.
    pub more: Vec<String>,
    pub step: Option<u64>,
    pub text: Option<String>,
    pub verbose: bool,
}

fn common() -> [Arg; 9] {
    [
        Arg::new("slug").long("slug").help("feature slug (default: most recent)"),
        Arg::new("value").long("value").allow_negative_numbers(true).value_parser(value_parser!(f64)).help("metric value (maintain ingest)"),
        Arg::new("only").long("only").help("test selector for [commands] test_one (build red|green), e.g. tests/test_x.py::test_y"),
        Arg::new("max-tokens")
            .long("max-tokens")
            .value_parser(value_parser!(i64))
            .help("context-pack token budget (knowledge pack); overrides [knowledge] pack_max_tokens"),
        Arg::new("install")
            .long("install")
            .action(clap::ArgAction::SetTrue)
            .help("knowledge bootstrap: also wire hooks and MCP servers (Gortex) from inside a Claude Code session"),
        Arg::new("from").long("from").help("findings JSON for test review / test merge: - for stdin, else a file path"),
        Arg::new("step").long("step").value_parser(value_parser!(u64)).help("plan.md step number (build amend)"),
        Arg::new("text").long("text").allow_hyphen_values(true).help("the step's new text (build amend)"),
        Arg::new("verbose").long("verbose").action(clap::ArgAction::SetTrue).help("print the whole verdict, command tails and file lists included"),
    ]
}

pub fn parser() -> Parser {
    let mut ap = Parser::new("sdlc").version(env!("CARGO_PKG_VERSION")).subcommand_required(true).arg_required_else_help(true);
    let mut seen: Vec<&str> = vec![];
    for Command { stage, .. } in COMMANDS {
        if seen.contains(stage) {
            continue;
        }
        seen.push(stage);
        let actions: Vec<&str> = COMMANDS.iter().filter(|c| c.stage == *stage).filter_map(|c| c.action).collect();
        let mut sub = Parser::new(*stage).args(common());
        if !actions.is_empty() {
            sub = sub
                .arg(Arg::new("action").required(true).value_parser(actions))
                .arg(Arg::new("arg").required(false).allow_hyphen_values(true).help("title | step | on/off | env | metric | text | check | stage | add"))
                .arg(Arg::new("more").required(false).num_args(0..).help("paths (plan files add <path>...)"));
        }
        ap = ap.subcommand(sub);
    }
    ap
}

fn args_of(stage: &str, m: &ArgMatches) -> Args {
    let text = |k: &str| m.try_get_one::<String>(k).ok().flatten().cloned();
    Args {
        stage: stage.to_owned(),
        action: text("action"),
        arg: text("arg"),
        slug: text("slug"),
        value: m.get_one::<f64>("value").copied(),
        only: text("only"),
        max_tokens: m.get_one::<i64>("max-tokens").copied(),
        install: m.get_flag("install"),
        from: text("from"),
        more: m.try_get_many::<String>("more").ok().flatten().map(|v| v.cloned().collect()).unwrap_or_default(),
        step: m.get_one::<u64>("step").copied(),
        text: text("text"),
        verbose: m.get_flag("verbose"),
    }
}

pub fn parse(argv: &[&str]) -> Result<Args, clap::Error> {
    let matches = parser().try_get_matches_from(std::iter::once("sdlc").chain(argv.iter().copied()))?;
    let (stage, sub) = matches.subcommand().expect("a stage is required");
    let ns = args_of(stage, sub);
    // Only `plan files add <path>...` takes more than one positional; anywhere else a stray word is refused, not dropped.
    if let Some(stray) = ns.more.first().filter(|_| (stage, ns.action.as_deref()) != ("plan", Some("files"))) {
        return Err(parser().error(clap::error::ErrorKind::UnknownArgument, format!("unexpected argument '{stray}' found")));
    }
    Ok(ns)
}

/// The table row for (stage, action).
pub fn command(stage: &str, action: Option<&str>) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.stage == stage && c.action == action)
}

/// The gated feature: every command with a gate receives one.
fn need(feature: Option<&Path>) -> Res<&Path> {
    feature.map_or_else(|| project::fail("this command needs a feature, and none was gated"), Ok)
}

fn arg(ns: &Args) -> Option<&str> {
    ns.arg.as_deref()
}

/// `plan|design|build new|check|accept`.
fn lifecycle(ctx: &Ctx, ns: &Args, action: Action) -> Res {
    let Some(stage) = stages::Stage::parse(&ns.stage) else { return project::fail(format!("unknown stage {}", ns.stage)) };
    let slug = ns.slug.as_deref();
    match action {
        Action::New => stages::new(stage, ctx, arg(ns), slug),
        Action::Check => stages::check(stage, ctx, slug),
        Action::Accept => stages::accept(stage, ctx, slug),
    }
}

fn run_docs(ctx: &Ctx, _: Option<&Path>, ns: &Args) -> Res {
    docs::mechanic(ctx, ns.action.as_deref().unwrap_or_default(), arg(ns), ns.slug.as_deref())
}

/// Whether this call runs inside a Claude Code session (its Bash tool sets CLAUDECODE).
fn in_session(ctx: &Ctx) -> bool {
    ctx.env.nonempty("CLAUDECODE").is_some()
}

/// Whether (stage, action) has a mechanic.
pub fn handled(stage: &str, action: Option<&str>) -> bool {
    command(stage, action).is_some()
}

fn dispatch(ctx: &Ctx, feature: Option<&Path>, ns: &Args) -> Res {
    match command(&ns.stage, ns.action.as_deref()) {
        Some(c) => (c.run)(ctx, feature, ns),
        None => project::fail(format!("unknown command: {} {}", ns.stage, ns.action.as_deref().unwrap_or(""))),
    }
}

fn run(ctx: &Ctx, ns: &Args) -> Res {
    let feature: Option<PathBuf> = match command(&ns.stage, ns.action.as_deref()).and_then(|c| c.gate) {
        Some(gate) => Some(stages::gated(ctx, ns.slug.as_deref(), Some(gate))?),
        None => None,
    };
    if let Some(feature) = &feature {
        project::record_active(ctx, &project::file_name(feature));
    }
    dispatch(ctx, feature.as_deref(), ns)
}

/// Each stage's first mechanic: its verdict carries the workflow gate and any knowledge tool that is missing, so the command asks for neither.
pub const ENTRY: &[(&str, &str)] = &[("plan", "new"), ("design", "new"), ("build", "new"), ("test", "run"), ("deploy", "pr"), ("maintain", "watch")];

/// Stage boundaries: after a successful run, the checkpoint commits the verdict's `path` with this action label.
pub fn boundary(stage: &str, action: Option<&str>) -> Option<&'static str> {
    command(stage, action).and_then(|c| c.boundary)
}

/// The paths a boundary's commit is limited to: a knowledge refresh commits its bundle and nothing else. An unreadable
/// bundle setting is an error, never an empty scope (which `checkpoint::commit` refuses anyway).
fn commit_scope(ctx: &Ctx, stage: &str, action: Option<&str>) -> Res<Option<Vec<String>>> {
    if (stage, action) != ("knowledge", Some("refresh")) {
        return Ok(None);
    }
    Ok(Some(vec![project::rel(ctx, &knowledge::bundle_dir(ctx)?)]))
}

fn is(table: &[(&str, &str)], stage: &str, action: Option<&str>) -> bool {
    table.iter().any(|(s, a)| *s == stage && Some(*a) == action)
}

/// The feature a stage's workflow is about: the verdict's or the named slug, else the active (then the latest) feature;
/// maintain has none of its own, only the last released feature its watch names.
fn entry_slug(ctx: &Ctx, stage: &str, ns: &Args, result: &Verdict) -> Option<String> {
    if let Some(slug) = result.get("slug").and_then(Value::as_str) {
        return Some(slug.to_owned());
    }
    if stage == "maintain" {
        return None;
    }
    let feature = match ns.slug.as_deref() {
        Some(slug) => project::feature(ctx, Some(slug)).ok(),
        None => project::active(ctx).or_else(|| project::feature(ctx, None).ok()),
    };
    feature.map(|f| project::file_name(&f))
}

/// `workflow.args`, ready to pass: `slug`, `facts` (`knowledge facts <stage>`), `pack` (`knowledge pack <stage>`) and
/// `base` (`[knowledge] pack_base`). Facts and pack are best effort: each is left out when its tool is off or missing, when
/// it fails, or when the stage's seeds hold no code.
pub fn workflow_args(ctx: &Ctx, stage: &str, slug: Option<&str>) -> Res<Verdict> {
    let mut args = Verdict::new();
    let feature = match (stage, slug) {
        ("maintain", None) => None,
        (_, Some(slug)) => project::feature(ctx, Some(slug)).ok(),
        (_, None) => project::active(ctx).or_else(|| project::feature(ctx, None).ok()),
    };
    if let Some(feature) = feature {
        let name = project::file_name(&feature);
        let path_of = |v: &Verdict| (v.get("ok") == Some(&Value::Bool(true)) && v.get("skipped").is_none()).then(|| v.get("path").cloned()).flatten();
        args.insert("slug".into(), name.clone().into());
        // The facts and the pack's impact closure share one bound on Gortex questions: a slow Gortex never holds stage entry.
        gortex::within_entry_budget(ctx, || -> Res<()> {
            if let Some(path) = path_of(&project::attempt(|| gortex::facts(ctx, Some(&name), Some(stage)))) {
                args.insert("facts".into(), path);
            }
            let has_seeds = packs::STAGES.contains(&stage) && packs::seeds(ctx, &feature, stage, None).is_ok_and(|(seeds, _)| !seeds.is_empty());
            if has_seeds && packs::off(ctx)?.is_none() {
                if let Some(path) = path_of(&project::attempt(|| packs::build(ctx, Some(&name), Some(stage), None))) {
                    args.insert("pack".into(), path);
                }
            }
            Ok(())
        })?;
    }
    args.insert("base".into(), testing::base(ctx)?.into());
    Ok(args)
}

/// The stage's workflow gate as a verdict field, with `args`; None when the gate cannot be read, or when `only_if_run` and
/// the workflow does not run (so no facts or pack are built only to be dropped).
fn workflow_field(ctx: &Ctx, stage: &str, slug: Option<&str>, only_if_run: bool) -> Option<Value> {
    let gate = project::attempt(|| workflows::gate(ctx, Some(stage)));
    if gate["ok"] != true || (only_if_run && gate["run"] != true) {
        return None;
    }
    let args = workflow_args(ctx, stage, slug).unwrap_or_default();
    Some(json!({"name": gate["workflow"], "run": gate["run"], "reason": gate["reason"], "args": args}))
}

/// What a stage's first verdict adds: `workflow` (name, run, reason, args), `gortex` (ready, and why not) when Gortex is
/// on, and, only when a tool is missing or broken, `knowledge`.
fn entry_notes(ctx: &Ctx, ns: &Args, result: &mut Verdict) {
    let stage = ns.stage.as_str();
    let warnings = project::config_warnings(ctx);
    if !warnings.is_empty() {
        result.insert("config_warnings".into(), json!(warnings));
    }
    let slug = entry_slug(ctx, stage, ns, result);
    if let Some(workflow) = workflow_field(ctx, stage, slug.as_deref(), false) {
        result.insert("workflow".into(), workflow);
    }
    if let Some(ready) = gortex::readiness(ctx) {
        result.insert("gortex".into(), ready);
    }
    if !result.contains_key("knowledge") {
        let boot = project::attempt(|| knowledge::bootstrap(ctx, true, false, false));
        if let Some(reason) = knowledge_note(ctx, &boot) {
            result.insert("knowledge".into(), json!({"ok": false, "reason": reason, "next": "sdlc knowledge bootstrap"}));
        }
    }
}

/// What a check-only bootstrap has to say on a stage entry: every time while a required step is missing or broken; an
/// optional tool (Archify, Repomix, Gortex) that is missing or broken only the first time in a session.
fn knowledge_note(ctx: &Ctx, boot: &Verdict) -> Option<Value> {
    if boot["ok"] == true {
        return None;
    }
    let Some(steps) = boot.get("steps").and_then(Value::as_array) else { return Some(boot["reason"].clone()) };
    let open: Vec<&Value> = steps.iter().filter(|s| s["state"] == "missing" || s["state"] == "failed").collect();
    let name = |s: &Value| s["name"].as_str().unwrap_or("").to_owned();
    if open.is_empty() || open.iter().any(|s| !knowledge::OPTIONAL.contains(&name(s).as_str())) {
        return Some(boot["reason"].clone());
    }
    let names: Vec<String> = open.iter().map(|s| name(s)).collect();
    let fresh = project::say_once(ctx, &names);
    (!fresh.is_empty())
        .then(|| format!("optional tools missing: {} (run `sdlc knowledge bootstrap` to install; said once per session)", fresh.join(", ")).into())
}

/// `record {env}` with the verdict's env.
fn label_for(label: &str, result: &Verdict) -> String {
    label.replace("{env}", result.get("env").and_then(Value::as_str).unwrap_or(""))
}

/// Ungated stage actions whose verdict `slug` becomes the active feature: `new` and `accept` act on a feature; `status`
/// and `check` only read one, so they never move it (gated actions record theirs in `run`).
fn records_active(action: Option<&str>) -> bool {
    matches!(action, Some("new" | "accept"))
}

/// The one place a Blocked becomes a verdict; never prints.
pub fn main(argv: &[&str], ctx: &Ctx) -> Result<Verdict, clap::Error> {
    let ns = parse(argv)?;
    let _probes = gortex::remember();
    let action = ns.action.as_deref();
    let mut result = run(ctx, &ns).unwrap_or_else(|b| b.verdict);
    let ok = result.get("ok") == Some(&Value::Bool(true));
    if let (true, Some(slug), true) = (ok, result.get("slug").and_then(Value::as_str), records_active(action)) {
        project::record_active(ctx, slug);
    }
    if ok && is(ENTRY, &ns.stage, action) {
        entry_notes(ctx, &ns, &mut result);
    }
    // The plan critic reads the filled plan: a passing `build check` carries the build workflow when it runs.
    if ok && (ns.stage.as_str(), action) == ("build", Some("check")) {
        let slug = result.get("slug").and_then(Value::as_str).map(str::to_owned);
        if let Some(workflow) = workflow_field(ctx, "build", slug.as_deref(), true) {
            result.insert("workflow".into(), workflow);
        }
    }
    let path = result.get("path").and_then(Value::as_str).map(PathBuf::from);
    if let (true, Some(path), Some(label)) = (ok, path, boundary(&ns.stage, action)) {
        let label = label_for(label, &result);
        if handover::boundary(&ns.stage, action) && handover::enabled(ctx).unwrap_or(false) {
            let written = handover::write(ctx, &ns.stage, &label, &result).map_or_else(|b| Value::Object(b.verdict), Value::String);
            result.insert("handover".into(), written);
        }
        if command(&ns.stage, action).is_some_and(|c| c.refresh) && knowledge::enabled(ctx).unwrap_or(false) {
            result.insert("refresh".into(), Value::Object(knowledge::brief_refresh(project::attempt(|| knowledge::refresh(ctx)))));
        }
        let commit = project::attempt(|| checkpoint::commit(ctx, &ns.stage, &label, &path, commit_scope(ctx, &ns.stage, action)?.as_deref()));
        result.insert("checkpoint".into(), Value::Object(commit));
    }
    result.insert("stage".into(), ns.stage.clone().into());
    Ok(result)
}

/// Keys a passing verdict prints without: command output tails and plan sync's file lists. `--verbose` or `ok: false` (on the
/// verdict or on the nested object that holds them) keeps them.
pub const BULKY: &[&str] = &["tail", "planned", "unplanned"];

fn compact(value: &mut Value) {
    match value {
        Value::Object(map) if map.get("ok") != Some(&Value::Bool(false)) => {
            map.retain(|k, _| !BULKY.contains(&k.as_str()));
            map.values_mut().for_each(compact);
        }
        Value::Array(items) => items.iter_mut().for_each(compact),
        _ => {}
    }
}

/// One line of JSON with Python's separators and UTF-8 text: indentation is a fifth of every verdict's tokens. A passing
/// verdict drops the BULKY keys unless `verbose`.
pub fn render(verdict: &Verdict, verbose: bool) -> String {
    let mut value = Value::Object(verdict.clone());
    if !verbose {
        compact(&mut value);
    }
    pyjson::dumps_utf8(&value)
}

pub fn entry() -> i32 {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().map(String::as_str) == Some("hook") {
        return crate::hooks::entry(argv.get(1).map_or("", String::as_str));
    }
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let ctx = Ctx::new(project::discover_root(&std::env::current_dir().unwrap_or_default()), Env::process());
    match main(&argv, &ctx) {
        Ok(result) => {
            println!("{}", render(&result, argv.contains(&"--verbose")));
            i32::from(result.get("ok") != Some(&serde_json::Value::Bool(true)))
        }
        Err(e) => {
            let _ = e.print();
            e.exit_code()
        }
    }
}
