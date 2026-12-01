use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(bin: &Path, args: &[&str], dir: &Path, env: &[(String, String)]) -> Result<Value, String> {
    let out = Command::new(bin).args(args).current_dir(dir).env_clear().envs(env.iter().cloned()).output().map_err(|e| format!("{}: {e}", bin.display()))?;
    serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("sdlc {}: not JSON ({e}): {}{}", args.join(" "), String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn git(dir: &Path, args: &[&str]) -> Result<(), String> {
    let ok = Command::new("git")
        .args(["-c", "user.email=smoke@example.com", "-c", "user.name=smoke"])
        .args(args)
        .current_dir(dir)
        .status()
        .map_err(|e| e.to_string())?
        .success();
    if ok { Ok(()) } else { Err(format!("git {} failed", args.join(" "))) }
}

fn step<'a>(verdict: &'a Value, name: &str) -> &'a Value {
    verdict["steps"].as_array().and_then(|s| s.iter().find(|s| s["name"] == name)).unwrap_or(&Value::Null)
}

pub fn main(root: &Path, args: &[String]) -> Result<bool, String> {
    let bin = args.iter().position(|a| a == "--bin").and_then(|i| args.get(i + 1)).map_or_else(|| super::release_bin(root), PathBuf::from);
    let base = std::env::temp_dir().join(format!("sdlc-gortex-smoke-{}", std::process::id()));
    let (home, claude, project) = (base.join("home"), base.join("claude"), base.join("project"));
    for dir in [&home, &claude, &project.join("app")] {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let git_dir = String::from_utf8_lossy(&Command::new("sh").args(["-c", "command -v git"]).output().map_err(|e| e.to_string())?.stdout).trim().to_owned();
    let git_dir = Path::new(&git_dir).parent().map(|p| p.display().to_string()).unwrap_or_default();
    let env: Vec<(String, String)> = [
        ("HOME", home.display().to_string()),
        ("CLAUDE_CONFIG_DIR", claude.display().to_string()),
        ("CLAUDE_PLUGIN_ROOT", root.join("plugin").display().to_string()),
        ("PATH", format!("{git_dir}:/usr/bin:/bin:/usr/sbin:/sbin")),
        ("XDG_CONFIG_HOME", home.join(".config").display().to_string()),
        ("XDG_DATA_HOME", home.join(".local/share").display().to_string()),
        ("XDG_CACHE_HOME", home.join(".cache").display().to_string()),
        ("SDLC_CHECKPOINT", "off".into()),
        ("SDLC_DOCS", "off".into()),
        ("SDLC_PACKS", "off".into()),
        ("SDLC_WORKFLOWS", "off".into()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    std::fs::write(project.join("app/core.py"), "def run():\n    return helper()\n\n\ndef helper():\n    return 1\n").map_err(|e| e.to_string())?;
    // Gortex is opt-in since 2.0.0: the smoke project turns it on the way a user would.
    std::fs::write(project.join(".sdlc.toml"), "[gortex]\nenabled = true\n").map_err(|e| e.to_string())?;
    git(&project, &["init", "-q", "-b", "main"])?;
    git(&project, &["add", "-A"])?;
    git(&project, &["commit", "-qm", "smoke"])?;
    let result = (|| -> Result<bool, String> {
        let boot = run(&bin, &["knowledge", "bootstrap", "--install"], &project, &env)?;
        println!(
            "gortex: {} | setup: {} | track: {}",
            step(&boot, "gortex")["detail"],
            step(&boot, "gortex_setup")["detail"],
            step(&boot, "gortex_track")["detail"]
        );
        let entry = run(&bin, &["plan", "new", "Smoke"], &project, &env)?;
        println!("plan new gortex: {}", entry["gortex"]);
        let facts = run(&bin, &["knowledge", "facts", "plan"], &project, &env)?;
        println!("knowledge facts plan: facts {} failed {}", facts["facts"], facts["failed"]);
        let installed = ["gortex", "gortex_setup", "gortex_track"].iter().all(|n| step(&boot, n)["state"] == "installed");
        Ok(installed && entry["gortex"]["ready"] == true && facts["ok"] == true && facts["path"].is_string())
    })();
    let daemon = home.join(".local/bin/gortex");
    let _ = Command::new(&daemon).args(["daemon", "stop"]).env_clear().envs(env.iter().cloned()).status();
    let _ = std::fs::remove_dir_all(&base);
    result
}
