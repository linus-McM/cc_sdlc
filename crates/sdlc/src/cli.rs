//! One entry point: `sdlc <stage> <action> [arg]` prints a JSON verdict.
//!
//! COMMANDS lists every (stage, action) with the artifact that must already be accepted (None = no feature
//! needed); `dispatch` maps each to its mechanic.

use crate::project::{Ctx, Env, Res, Verdict};
use crate::{pyjson, stages};
use clap::{Arg, ArgMatches, Command, value_parser};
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

fn dispatch(ctx: &Ctx, feature: Option<&Path>, ns: &Args) -> Res {
    let _ = (ctx, feature);
    unimplemented!("cli::dispatch {} {:?}", ns.stage, ns.action)
}

fn run(ctx: &Ctx, ns: &Args) -> Res {
    let feature: Option<PathBuf> = match gate_of(&ns.stage, ns.action.as_deref()) {
        Some(gate) => Some(stages::gated(ctx, ns.slug.as_deref(), Some(gate))?),
        None => None,
    };
    dispatch(ctx, feature.as_deref(), ns)
}

/// The one place a Blocked becomes a verdict; never prints.
pub fn main(argv: &[&str], ctx: &Ctx) -> Result<Verdict, clap::Error> {
    let ns = parse(argv)?;
    let mut result = run(ctx, &ns).unwrap_or_else(|b| b.verdict);
    result.insert("stage".into(), ns.stage.clone().into());
    Ok(result)
}

/// One line of JSON, as Python's `json.dumps` prints it: indentation is a fifth of every verdict's tokens.
pub fn render(verdict: &Verdict) -> String {
    pyjson::dumps(&serde_json::Value::Object(verdict.clone()))
}

pub fn entry() -> i32 {
    let argv: Vec<String> = std::env::args().skip(1).collect();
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
