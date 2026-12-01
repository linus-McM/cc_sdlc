//! One entry point: `sdlc <stage> <action> [arg]` prints a JSON verdict.
//!
//! COMMANDS lists every (stage, action) with the artifact that must already be accepted (None = no feature
//! needed); `dispatch` maps each to its mechanic.

use crate::project::{self, Ctx, Env, Res, Verdict};
use crate::{build, checkpoint, deploy, docs, evals, findings, gortex, handover, knowledge, maintain, packs, pyjson, stages, testing, workflows};
use clap::{Arg, ArgMatches, Command, value_parser};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// (stage, action, gate): the gate names the artifact that must be accepted before the mechanic runs.
pub const COMMANDS: &[(&str, Option<&str>, Option<&str>)] = &[
    ("plan", Some("new"), None),
    ("plan", Some("check"), None),
    ("plan", Some("accept"), None),
    ("plan", Some("files"), None),
    ("design", Some("new"), None),
    ("design", Some("check"), None),
    ("design", Some("accept"), None),
    ("build", Some("new"), None),
    ("build", Some("check"), None),
    ("build", Some("accept"), None),
    ("build", Some("red"), Some("plan.md")),
    ("build", Some("green"), Some("plan.md")),
    ("build", Some("resume"), Some("plan.md")),
    ("build", Some("sync"), Some("plan.md")),
    ("build", Some("simplify"), Some("plan.md")),
    ("build", Some("fix"), Some("plan.md")),
    ("build", Some("amend"), None),
    ("test", Some("run"), Some("plan.md")),
    ("test", Some("review"), Some("plan.md")),
    ("test", Some("merge"), Some("plan.md")),
    ("test", Some("evals"), None),
    ("deploy", Some("check"), Some("plan.md")),
    ("deploy", Some("rehearse"), Some("plan.md")),
    ("deploy", Some("record"), Some("plan.md")),
    ("deploy", Some("pr"), Some("plan.md")),
    ("maintain", Some("watch"), None),
    ("maintain", Some("propose"), None),
    ("maintain", Some("ingest"), None),
    ("maintain", Some("lesson"), None),
    ("docs", Some("draft"), None),
    ("docs", Some("render"), None),
    ("docs", Some("check"), None),
    ("docs", Some("open"), None),
    ("knowledge", Some("bootstrap"), None),
    ("knowledge", Some("status"), None),
    ("knowledge", Some("refresh"), None),
    ("knowledge", Some("check"), None),
    ("knowledge", Some("unhook"), None),
    ("knowledge", Some("pack"), None),
    ("knowledge", Some("facts"), None),
    ("workflows", Some("list"), None),
    ("workflows", Some("env"), None),
    ("workflows", Some("gate"), None),
    ("status", None, None),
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

pub fn parser() -> Command {
    let mut ap = Command::new("sdlc").version(env!("CARGO_PKG_VERSION")).subcommand_required(true).arg_required_else_help(true);
    let mut seen: Vec<&str> = vec![];
    for (stage, _, _) in COMMANDS {
        if seen.contains(stage) {
            continue;
        }
        seen.push(stage);
        let actions: Vec<&str> = COMMANDS.iter().filter(|(s, _, _)| s == stage).filter_map(|(_, a, _)| *a).collect();
        let mut sub = Command::new(*stage).args(common());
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

fn gate_of(stage: &str, action: Option<&str>) -> Option<&'static str> {
    COMMANDS.iter().find(|(s, a, _)| *s == stage && *a == action).and_then(|(_, _, g)| *g)
}

/// A mechanic: the root and env, the gated feature (when the command has a gate) and the parsed arguments.
pub type Mechanic = fn(&Ctx, Option<&Path>, &Args) -> Res;

/// The gated feature: every command with a gate receives one.
fn need(feature: Option<&Path>) -> &Path {
    feature.expect("a gated command has a feature")
}

fn stage_of(ns: &Args) -> Res<stages::Stage> {
    stages::Stage::parse(&ns.stage).map_or_else(|| project::fail(format!("unknown stage {}", ns.stage)), Ok)
}

fn action_of(ns: &Args) -> &str {
    ns.action.as_deref().unwrap_or_default()
}

fn arg(ns: &Args) -> Option<&str> {
    ns.arg.as_deref()
}

fn route(stage: &str, action: Option<&str>) -> Option<Mechanic> {
    if (stage, action) == ("status", None) {
        return Some(|c, _, ns| stages::status(c, ns.slug.as_deref()));
    }
    Some(match (stage, action?) {
        ("plan" | "design" | "build", "new") => |c, _, ns| stages::new(stage_of(ns)?, c, arg(ns), ns.slug.as_deref()),
        ("plan" | "design" | "build", "check") => |c, _, ns| stages::check(stage_of(ns)?, c, ns.slug.as_deref()),
        ("plan" | "design" | "build", "accept") => |c, _, ns| stages::accept(stage_of(ns)?, c, ns.slug.as_deref()),
        ("workflows", "gate") => |c, _, ns| workflows::gate(c, arg(ns)),
        ("build", "red" | "green") => |c, f, ns| build::tdd(c, need(f), action_of(ns), arg(ns).unwrap_or("unnamed"), ns.only.as_deref()),
        ("build", "resume") => |c, f, _| build::resume(c, need(f)),
        ("build", "amend") => |c, _, ns| build::amend(c, ns.slug.as_deref(), ns.step, ns.text.as_deref()),
        ("plan", "files") => |c, _, ns| build::files(c, ns.slug.as_deref(), arg(ns), &ns.more),
        ("build", "sync") => |c, f, _| build::sync(c, need(f)),
        ("build", "simplify") => |c, f, _| build::simplify(c, need(f)),
        ("build", "fix") => |_, f, ns| build::fix(need(f), arg(ns).unwrap_or("on")),
        ("test", "run") => |c, f, _| testing::run(c, need(f)),
        ("test", "review") => |c, f, ns| match ns.from.as_deref() {
            Some(source) => findings::write_review(c, need(f), source),
            None => testing::review(c, need(f)),
        },
        ("test", "merge") => |c, f, ns| findings::merge(c, need(f), arg(ns).unwrap_or(""), ns.from.as_deref().unwrap_or("-")),
        ("test", "evals") => |c, _, _| evals::run(c),
        ("deploy", "check") => |c, f, ns| deploy::check(c, need(f), arg(ns).unwrap_or("dev")),
        ("deploy", "rehearse") => |c, f, _| deploy::rehearse(c, need(f)),
        ("deploy", "record") => |c, f, ns| deploy::record(c, need(f), arg(ns).unwrap_or("dev")),
        ("deploy", "pr") => |c, f, _| deploy::pr_body(c, need(f)),
        ("maintain", "watch") => |c, _, ns| maintain::watch(c, arg(ns)),
        ("maintain", "propose") => |c, _, ns| maintain::propose(c, arg(ns)),
        ("maintain", "ingest") => |c, _, ns| maintain::ingest(c, arg(ns), ns.value),
        ("maintain", "lesson") => |c, _, ns| maintain::lesson(c, arg(ns).unwrap_or("")),
        ("docs", "draft" | "render" | "check" | "open") => |c, _, ns| docs::mechanic(c, action_of(ns), arg(ns), ns.slug.as_deref()),
        ("workflows", "list") => |c, _, _| workflows::catalog(c),
        ("workflows", "env") => |c, _, _| workflows::env(c),
        ("knowledge", "bootstrap") => |c, _, ns| knowledge::bootstrap(c, arg(ns) == Some("check"), true, ns.install || !in_session(c)),
        ("knowledge", "status") => |c, _, _| knowledge::status(c),
        ("knowledge", "refresh") => |c, _, _| knowledge::refresh(c),
        ("knowledge", "check") => |c, _, _| knowledge::check(c),
        ("knowledge", "unhook") => |c, _, _| knowledge::unhook(c),
        ("knowledge", "pack") => |c, _, ns| packs::build(c, ns.slug.as_deref(), arg(ns), ns.max_tokens),
        ("knowledge", "facts") => |c, _, ns| gortex::facts(c, ns.slug.as_deref(), arg(ns)),
        _ => return None,
    })
}

/// Whether this call runs inside a Claude Code session (its Bash tool sets CLAUDECODE).
fn in_session(ctx: &Ctx) -> bool {
    ctx.env.nonempty("CLAUDECODE").is_some()
}

/// Whether (stage, action) has a mechanic.
pub fn handled(stage: &str, action: Option<&str>) -> bool {
    route(stage, action).is_some()
}

fn dispatch(ctx: &Ctx, feature: Option<&Path>, ns: &Args) -> Res {
    match route(&ns.stage, ns.action.as_deref()) {
        Some(mechanic) => mechanic(ctx, feature, ns),
        None => project::fail(format!("unknown command: {} {}", ns.stage, ns.action.as_deref().unwrap_or(""))),
    }
}

fn run(ctx: &Ctx, ns: &Args) -> Res {
    let feature: Option<PathBuf> = match gate_of(&ns.stage, ns.action.as_deref()) {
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
    match (stage, action?) {
        ("plan" | "design" | "build", "accept") => Some("accept"),
        ("test", "review") => Some("review"),
        ("deploy", "record") => Some("record {env}"),
        ("maintain", "propose") => Some("propose"),
        ("maintain", "lesson") => Some("lesson"),
        ("knowledge", "refresh") => Some("refresh"),
        _ => None,
    }
}

/// Boundaries that refresh the knowledge bundle before their checkpoint, so its files ride the same commit. Accepts are not
/// here: `stages::accept` already refreshes once, through `knowledge::publish`.
pub const REFRESH: &[(&str, &str)] = &[("test", "review"), ("deploy", "record"), ("maintain", "lesson")];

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
        if let Some(path) = path_of(&project::attempt(|| gortex::facts(ctx, Some(&name), Some(stage)))) {
            args.insert("facts".into(), path);
        }
        let has_seeds = packs::STAGES.contains(&stage) && packs::seeds(ctx, &feature, stage, None).is_ok_and(|(seeds, _)| !seeds.is_empty());
        if has_seeds && packs::off(ctx)?.is_none() {
            if let Some(path) = path_of(&project::attempt(|| packs::build(ctx, Some(&name), Some(stage), None))) {
                args.insert("pack".into(), path);
            }
        }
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
        if is(REFRESH, &ns.stage, action) && knowledge::enabled(ctx).unwrap_or(false) {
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
