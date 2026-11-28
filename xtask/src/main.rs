//! `cargo run -p xtask -- <task>`: bench-hooks, capture-fixtures.

use std::path::PathBuf;
use std::process::ExitCode;
use xtask::{EVENTS, Report, Runner, Runtime, bench, capture, parity, repo_root, slower, table, walk};

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn scratch() -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("sdlc-xtask-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn bench_hooks(args: &[String]) -> Result<bool, String> {
    let runs = flag(args, "--runs").map_or(Ok(50), |r| r.parse().map_err(|e| format!("--runs: {e}")))?;
    let runner = match flag(args, "--bin") {
        Some(bin) => Runner::Bin(PathBuf::from(bin)),
        None => Runner::Hooks { hooks: repo_root().join("plugin/hooks/hooks.json"), plugin: repo_root().join("plugin") },
    };
    let dir = scratch().map_err(|e| e.to_string())?;
    let report = bench(&runner, runs, EVENTS, &dir).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(&dir);
    if let Some(out) = flag(args, "--out") {
        std::fs::write(&out, format!("{:#}\n", report.to_json())).map_err(|e| format!("{out}: {e}"))?;
    }
    let baseline = match flag(args, "--baseline") {
        Some(path) => {
            let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
            Some(Report::from_json(&serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))?).ok_or(format!("{path}: not a bench report"))?)
        }
        None => None,
    };
    print!("{}", table(baseline.as_ref(), &report));
    let worse = baseline.map(|b| slower(&b, &report)).unwrap_or_default();
    for line in &worse {
        eprintln!("slower than the baseline: {line}");
    }
    Ok(worse.is_empty())
}

/// Walk both runtimes with the knowledge layer off (its graph source differs by design) and print every verdict that differs.
fn run_parity() -> Result<bool, String> {
    let status = std::process::Command::new("cargo").args(["build", "-q", "-p", "sdlc"]).current_dir(repo_root()).status().map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("cargo build -p sdlc failed".into());
    }
    let bin = repo_root().join("target/debug/sdlc");
    let (left_dir, right_dir) = (scratch().map_err(|e| e.to_string())?.join("python"), scratch().map_err(|e| e.to_string())?.join("rust"));
    let (lroot, left) = walk(&Runtime::python(false).map_err(|e| e.to_string())?, &left_dir).map_err(|e| format!("python walk: {e}"))?;
    let (rroot, right) = walk(&Runtime::rust(&bin, false), &right_dir).map_err(|e| format!("rust walk: {e}"))?;
    let norm = |v: &[serde_json::Value], root: &std::path::Path| v.iter().map(|x| parity::normalize(x, root)).collect::<Vec<_>>();
    let found = parity::diff(&norm(&left, &lroot), &norm(&right, &rroot));
    let _ = std::fs::remove_dir_all(left_dir.parent().unwrap_or(&left_dir));
    println!("{} steps compared, {} differ", left.len(), found.len());
    for line in &found {
        println!("- {line}");
    }
    Ok(found.is_empty())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("bench-hooks") => bench_hooks(&args[1..]),
        Some("parity") => run_parity(),
        Some("gen-launcher") => xtask::launcher::write(&repo_root()).map(|files| {
            for f in files {
                println!("{}", f.strip_prefix(repo_root()).unwrap_or(&f).display());
            }
            true
        }),
        Some("bump") => {
            let (code, out) = xtask::bump::main(&args[1..]);
            print!("{out}");
            Ok(code == 0)
        }
        Some("capture-fixtures") => {
            let out = flag(&args, "--out").map_or_else(|| repo_root().join("crates/sdlc/tests/fixtures/legacy"), PathBuf::from);
            scratch().and_then(|dir| capture(&dir, &out).map(|()| dir)).map(|dir| std::fs::remove_dir_all(dir).is_ok() || true).map_err(|e| e.to_string())
        }
        _ => Err("usage: xtask <gen-launcher | bump [--part P] [--labels L] [--base V | --base-ref REF] | parity | bench-hooks [--runs N] [--bin PATH] [--baseline FILE] [--out FILE] | capture-fixtures [--out DIR]>".into()),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
