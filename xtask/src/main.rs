//! `cargo run -p xtask -- <task>`: gen-launcher, bump, gortex-pin, gortex-smoke, parity, bench-hooks.

use std::path::PathBuf;
use std::process::ExitCode;
use xtask::{EVENTS, LINE_EVENTS, Report, Runner, Runtime, SH_FLOOR, bench, over_target, parity, repo_root, saving, slower, table, walk};

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn scratch() -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("sdlc-xtask-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn release_bin() -> PathBuf {
    xtask::release_bin(&repo_root())
}

/// Time each hook event of `--bin` (default the release build), bare and through the hooks.json line (`line:<event>`), plus
/// pre-edit through the old install-or-verify line (`verify-line:pre-edit`) to show the saving, and compare it with `--baseline`; the line's pre-edit median, less the `sh -c` floor, must stay under `LINE_TARGET_MS`.
fn bench_hooks(args: &[String]) -> Result<bool, String> {
    let runs = flag(args, "--runs").map_or(Ok(50), |r| r.parse().map_err(|e| format!("--runs: {e}")))?;
    let bin = flag(args, "--bin").map_or_else(release_bin, PathBuf::from);
    let dir = scratch().map_err(|e| e.to_string())?;
    let mut report = bench(&Runner::Bin(bin.clone()), runs, EVENTS, &dir.join("bin")).map_err(|e| e.to_string())?;
    let line = Runner::line(&bin, &dir).map_err(|e| e.to_string())?;
    report.merge(&bench(&line, runs, LINE_EVENTS, &dir.join("line")).map_err(|e| e.to_string())?);
    let old = Runner::verifying_line(&bin, &dir.join("old")).map_err(|e| e.to_string())?;
    report.merge(&bench(&old, runs, &["pre-edit"], &dir.join("old")).map_err(|e| e.to_string())?);
    report.merge(&bench(&Runner::Shell("exec true".into()), runs, &[SH_FLOOR], &dir.join("floor")).map_err(|e| e.to_string())?);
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
    if let Some(line) = saving(&report) {
        println!("{line}");
    }
    let mut worse = baseline.map(|b| slower(&b, &report)).unwrap_or_default();
    worse.extend(over_target(&report));
    for line in &worse {
        eprintln!("slower than the baseline: {line}");
    }
    Ok(worse.is_empty())
}

/// Walk two binaries (`--left` and `--right`, e.g. the last release and this build) through every stage and print every
/// verdict that differs.
fn run_parity(args: &[String]) -> Result<bool, String> {
    let (Some(left_bin), Some(right_bin)) = (flag(args, "--left"), flag(args, "--right")) else {
        return Err("usage: xtask parity --left <sdlc binary> --right <sdlc binary>".into());
    };
    let dir = scratch().map_err(|e| e.to_string())?;
    let (lroot, left) = walk(&Runtime { bin: PathBuf::from(left_bin) }, &dir.join("left")).map_err(|e| format!("left walk: {e}"))?;
    let (rroot, right) = walk(&Runtime { bin: PathBuf::from(right_bin) }, &dir.join("right")).map_err(|e| format!("right walk: {e}"))?;
    let norm = |v: &[serde_json::Value], root: &std::path::Path| v.iter().map(|x| parity::normalize(x, root)).collect::<Vec<_>>();
    let found = parity::diff(&norm(&left, &lroot), &norm(&right, &rroot));
    let _ = std::fs::remove_dir_all(&dir);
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
        Some("parity") => run_parity(&args[1..]),
        Some("gen-launcher") => xtask::launcher::write(&repo_root()).map(|files| {
            for f in files {
                println!("{}", f.strip_prefix(repo_root()).unwrap_or(&f).display());
            }
            true
        }),
        Some("gortex-pin") => xtask::gortex_pin::main(&repo_root(), &args[1..]),
        Some("gortex-smoke") => xtask::gortex_smoke::main(&repo_root(), &args[1..]),
        Some("bump") => {
            let (code, out) = xtask::bump::main(&args[1..]);
            print!("{out}");
            Ok(code == 0)
        }
        _ => Err("usage: xtask <gen-launcher | bump [--part P] [--labels L] [--base V | --base-ref REF] | gortex-pin [VERSION] [--check] | gortex-smoke [--bin PATH] | parity --left BIN --right BIN | bench-hooks [--runs N] [--bin PATH] [--baseline FILE] [--out FILE]>".into()),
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
