//! One entry point: `sdlc <stage> <action> [arg]` prints a JSON verdict.
//!
//! COMMANDS lists every (stage, action) with the artifact that must already be accepted (None = no feature
//! needed); `dispatch` maps each to its mechanic.

use crate::project::{self, Ctx, Env, Res, Verdict};
use crate::{build, checkpoint, deploy, docs, evals, handover, knowledge, maintain, pyjson, stages, testing, workflows};
use clap::{Arg, ArgMatches, Command, value_parser};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// (stage, action, gate): the gate names the artifact that must be accepted before the mechanic runs.
pub const COMMANDS: &[(&str, Option<&str>, Option<&str>)] = &[
    ("plan", Some("new"), None),
    ("plan", Some("check"), None),
    ("plan", Some("accept"), None),
    ("design", Some("new"), None),
    ("design", Some("check"), None),
    ("design", Some("accept"), None),
    ("build", Some("new"), None),
    ("build", Some("check"), None),
    ("build", Some("accept"), None),
    ("build", Some("red"), Some("plan.md")),
    ("build", Some("green"), Some("plan.md")),
    ("build", Some("sync"), Some("plan.md")),
    ("build", Some("simplify"), Some("plan.md")),
    ("build", Some("fix"), Some("plan.md")),
    ("test", Some("run"), Some("plan.md")),
    ("test", Some("review"), Some("plan.md")),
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
}

fn common() -> [Arg; 4] {
    [
        Arg::new("slug").long("slug").help("feature slug (default: most recent)"),
        Arg::new("value").long("value").allow_negative_numbers(true).value_parser(value_parser!(f64)).help("metric value (maintain ingest)"),
        Arg::new("only").long("only").help("test selector for [commands] test_one (build red|green), e.g. tests/test_x.py::test_y"),
        Arg::new("max-tokens")
            .long("max-tokens")
            .value_parser(value_parser!(i64))
            .help("context-pack token budget (knowledge pack); overrides [knowledge] pack_max_tokens"),
    ]
}

pub fn parser() -> Command {
    let mut ap = Command::new("sdlc").subcommand_required(true).arg_required_else_help(true);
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
                .arg(Arg::new("arg").required(false).allow_hyphen_values(true).help("title | step | on/off | env | metric | text | check | stage"));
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
    }
}

pub fn parse(argv: &[&str]) -> Result<Args, clap::Error> {
    let matches = parser().try_get_matches_from(std::iter::once("sdlc").chain(argv.iter().copied()))?;
    let (stage, sub) = matches.subcommand().expect("a stage is required");
    Ok(args_of(stage, sub))
}

fn gate_of(stage: &str, action: Option<&str>) -> Option<&'static str> {
    COMMANDS.iter().find(|(s, a, _)| *s == stage && *a == action).and_then(|(_, _, g)| *g)
}

/// A mechanic: the root and env, the gated feature (when the command has a gate) and the parsed arguments.
pub type Mechanic = fn(&Ctx, Option<&Path>, &Args) -> Res;

fn not_ported(_: &Ctx, _: Option<&Path>, ns: &Args) -> Res {
    project::fail(format!("not ported yet: {} {}", ns.stage, ns.action.as_deref().unwrap_or("")))
}

/// The gated feature: every command with a gate receives one.
fn need(feature: Option<&Path>) -> &Path {
    feature.expect("a gated command has a feature")
}

fn arg(ns: &Args) -> Option<&str> {
    ns.arg.as_deref()
}

fn route(stage: &str, action: Option<&str>) -> Option<Mechanic> {
    if (stage, action) == ("status", None) {
        return Some(|c, _, ns| stages::status(c, ns.slug.as_deref()));
    }
    Some(match (stage, action?) {
        (s @ ("plan" | "design" | "build"), "new") => match s {
            "plan" => |c, _, ns| stages::new("plan", c, arg(ns), ns.slug.as_deref()),
            "design" => |c, _, ns| stages::new("design", c, None, ns.slug.as_deref()),
            _ => |c, _, ns| stages::new("build", c, None, ns.slug.as_deref()),
        },
        (s @ ("plan" | "design" | "build"), "check") => match s {
            "plan" => |c, _, ns| stages::check("plan", c, ns.slug.as_deref()),
            "design" => |c, _, ns| stages::check("design", c, ns.slug.as_deref()),
            _ => |c, _, ns| stages::check("build", c, ns.slug.as_deref()),
        },
        (s @ ("plan" | "design" | "build"), "accept") => match s {
            "plan" => |c, _, ns| stages::accept("plan", c, ns.slug.as_deref()),
            "design" => |c, _, ns| stages::accept("design", c, ns.slug.as_deref()),
            _ => |c, _, ns| stages::accept("build", c, ns.slug.as_deref()),
        },
        ("workflows", "gate") => |c, _, ns| workflows::gate(c, arg(ns)),
        ("build", "red") => |c, f, ns| build::tdd(c, need(f), "red", arg(ns).unwrap_or("unnamed"), ns.only.as_deref()),
        ("build", "green") => |c, f, ns| build::tdd(c, need(f), "green", arg(ns).unwrap_or("unnamed"), ns.only.as_deref()),
        ("build", "sync") => |c, f, _| build::sync(c, need(f)),
        ("build", "simplify") => |c, f, _| build::simplify(c, need(f)),
        ("build", "fix") => |_, f, ns| build::fix(need(f), arg(ns).unwrap_or("on")),
        ("test", "run") => |c, f, _| testing::run(c, need(f)),
        ("test", "review") => |c, f, _| testing::review(c, need(f)),
        ("test", "evals") => |c, _, _| evals::run(c),
        ("deploy", "check") => |c, f, ns| deploy::check(c, need(f), arg(ns).unwrap_or("dev")),
        ("deploy", "rehearse") => |c, f, _| deploy::rehearse(c, need(f)),
        ("deploy", "record") => |c, f, ns| deploy::record(c, need(f), arg(ns).unwrap_or("dev")),
        ("deploy", "pr") => |c, f, _| deploy::pr_body(c, need(f)),
        ("maintain", "watch") => |c, _, ns| maintain::watch(c, arg(ns)),
        ("maintain", "propose") => |c, _, ns| maintain::propose(c, arg(ns)),
        ("maintain", "ingest") => |c, _, ns| maintain::ingest(c, arg(ns), ns.value),
        ("maintain", "lesson") => |c, _, ns| maintain::lesson(c, arg(ns).unwrap_or("")),
        ("docs", "draft") => |c, _, ns| docs::mechanic(c, "draft", arg(ns), ns.slug.as_deref()),
        ("docs", "render") => |c, _, ns| docs::mechanic(c, "render", arg(ns), ns.slug.as_deref()),
        ("docs", "check") => |c, _, ns| docs::mechanic(c, "check", arg(ns), ns.slug.as_deref()),
        ("docs", "open") => |c, _, ns| docs::mechanic(c, "open", arg(ns), ns.slug.as_deref()),
        ("workflows", "list") => |c, _, _| workflows::catalog(c),
        ("workflows", "env") => |c, _, _| workflows::env(c),
        ("knowledge", "bootstrap") => |c, _, ns| knowledge::bootstrap(c, arg(ns) == Some("check"), true),
        ("knowledge", "status") => |c, _, _| knowledge::status(c),
        ("knowledge", "refresh") => |c, _, _| knowledge::refresh(c),
        ("knowledge", "check") => |c, _, _| knowledge::check(c),
        ("knowledge", "unhook") => |c, _, _| knowledge::unhook(c),
        ("knowledge", "pack") => not_ported,
        _ => return None,
    })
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

/// Its commit skips the post-commit hooks: they would refresh, commit, and refresh again.
pub const SILENT: &[(&str, &str)] = &[("knowledge", "refresh")];

fn is(table: &[(&str, &str)], stage: &str, action: Option<&str>) -> bool {
    table.iter().any(|(s, a)| *s == stage && Some(*a) == action)
}

/// What a stage's first verdict adds: `workflow` (name, run, reason) and, only when a tool is missing or broken, `knowledge`.
fn entry_notes(ctx: &Ctx, stage: &str, result: &mut Verdict) {
    let gate = project::attempt(|| workflows::gate(ctx, Some(stage)));
    if gate["ok"] == true {
        result.insert("workflow".into(), json!({"name": gate["workflow"], "run": gate["run"], "reason": gate["reason"]}));
    }
    if !result.contains_key("knowledge") {
        let boot = project::attempt(|| knowledge::bootstrap(ctx, true, false));
        if boot["ok"] != true {
            result.insert("knowledge".into(), json!({"ok": false, "reason": boot["reason"], "next": "sdlc knowledge bootstrap"}));
        }
    }
}

/// `record {env}` with the verdict's env.
fn label_for(label: &str, result: &Verdict) -> String {
    label.replace("{env}", result.get("env").and_then(Value::as_str).unwrap_or(""))
}

/// The one place a Blocked becomes a verdict; never prints.
pub fn main(argv: &[&str], ctx: &Ctx) -> Result<Verdict, clap::Error> {
    let ns = parse(argv)?;
    let action = ns.action.as_deref();
    let mut result = run(ctx, &ns).unwrap_or_else(|b| b.verdict);
    let ok = result.get("ok") == Some(&Value::Bool(true));
    if ok && is(ENTRY, &ns.stage, action) {
        entry_notes(ctx, &ns.stage, &mut result);
    }
    let path = result.get("path").and_then(Value::as_str).map(PathBuf::from);
    if let (true, Some(path), Some(label)) = (ok, path, boundary(&ns.stage, action)) {
        let label = label_for(label, &result);
        if handover::boundary(&ns.stage, action) && handover::enabled(ctx).unwrap_or(false) {
            let written = handover::write(ctx, &ns.stage, &label, &result).map_or_else(|b| Value::Object(b.verdict), Value::String);
            result.insert("handover".into(), written);
        }
        let commit = project::attempt(|| checkpoint::commit(ctx, &ns.stage, &label, &path, is(SILENT, &ns.stage, action)));
        result.insert("checkpoint".into(), Value::Object(commit));
    }
    result.insert("stage".into(), ns.stage.clone().into());
    Ok(result)
}

/// One line of JSON, as Python's `json.dumps` prints it: indentation is a fifth of every verdict's tokens.
pub fn render(verdict: &Verdict) -> String {
    pyjson::dumps(&serde_json::Value::Object(verdict.clone()))
}

pub fn entry() -> i32 {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().map(String::as_str) == Some("hook") {
        return crate::hooks::entry(argv.get(1).map_or("", String::as_str));
    }
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let ctx = Ctx::new(std::env::current_dir().unwrap_or_default(), Env::process());
    match main(&argv, &ctx) {
        Ok(result) => {
            println!("{}", render(&result));
            i32::from(result.get("ok") != Some(&serde_json::Value::Bool(true)))
        }
        Err(e) => {
            let _ = e.print();
            e.exit_code()
        }
    }
}
