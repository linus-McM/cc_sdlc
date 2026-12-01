use regex::Regex;
use std::path::{Path, PathBuf};

pub const PARTS: &[&str] = &["major", "minor", "patch"];

fn parse(version: &str) -> Result<(u64, u64, u64), String> {
    let nums: Vec<&str> = version.split('.').collect();
    let bad = || format!("not a MAJOR.MINOR.PATCH version: '{version}'");
    if nums.len() != 3 || !nums.iter().all(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())) {
        return Err(bad());
    }
    let n = |i: usize| nums[i].parse::<u64>().map_err(|_| bad());
    Ok((n(0)?, n(1)?, n(2)?))
}

pub fn bump(version: &str, part: &str) -> Result<String, String> {
    let (major, minor, patch) = parse(version)?;
    Ok(match part {
        "major" => format!("{}.0.0", major + 1),
        "minor" => format!("{major}.{}.0", minor + 1),
        _ => format!("{major}.{minor}.{}", patch + 1),
    })
}

fn version_in(json: &str) -> Option<String> {
    Regex::new(r#""version"\s*:\s*"([^"]+)""#).ok()?.captures(json).map(|c| c[1].to_owned())
}

pub fn current(root: &Path) -> Result<String, String> {
    let path = root.join("plugin/.claude-plugin/plugin.json");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    version_in(&text).ok_or_else(|| format!("{} has no version", path.display()))
}

fn rewrite(path: &Path, pattern: &str, version: &str, all: bool) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let re = Regex::new(pattern).map_err(|e| e.to_string())?;
    let limit = if all { 0 } else { 1 };
    let out = re.replacen(&text, limit, |c: &regex::Captures| format!("{}{version}{}", &c[1], &c[3]));
    std::fs::write(path, out.as_ref()).map_err(|e| format!("{}: {e}", path.display()))
}

/// Set `version` in plugin.json, marketplace.json, the workspace Cargo.toml and the workspace packages in Cargo.lock,
/// keeping each file's formatting; Cargo.lock is edited in place so the bump needs no resolve.
pub fn write(root: &Path, version: &str) -> Result<Vec<PathBuf>, String> {
    let json = r#"("version"\s*:\s*")([^"]+)(")"#;
    let files = [
        (root.join("plugin/.claude-plugin/plugin.json"), json, false),
        (root.join(".claude-plugin/marketplace.json"), json, true),
        (root.join("Cargo.toml"), r#"(\[workspace\.package\]\nversion\s*=\s*")([^"]+)(")"#, false),
        (root.join("Cargo.lock"), r#"(name = "(?:sdlc|xtask)"\nversion = ")([^"]+)(")"#, true),
    ];
    for (path, pattern, all) in &files {
        rewrite(path, pattern, version, *all)?;
    }
    Ok(files.into_iter().map(|(p, _, _)| p).collect())
}

pub fn part_from_labels(labels: &[&str]) -> &'static str {
    PARTS.iter().copied().find(|part| labels.contains(&format!("release:{part}").as_str())).unwrap_or("patch")
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

fn base_from_ref(root: &Path, reference: &str) -> Result<String, String> {
    let out = std::process::Command::new("git")
        .args(["show", &format!("{reference}:plugin/.claude-plugin/plugin.json")])
        .current_dir(root)
        .output()
        .map_err(|e| e.to_string())?;
    version_in(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| format!("no plugin.json version at {reference}"))
}

/// The exit code and what was printed.
pub fn main(args: &[String]) -> (i32, String) {
    let root = flag(args, "--root").map_or_else(super::repo_root, PathBuf::from);
    let labels: Vec<&str> = flag(args, "--labels").map(|l| l.split(',').collect()).unwrap_or_default();
    let part = flag(args, "--part").unwrap_or_else(|| part_from_labels(&labels));
    let run = || -> Result<(i32, String), String> {
        let head = current(&root)?;
        let base = match (flag(args, "--base"), flag(args, "--base-ref")) {
            (Some(v), _) => Some(v.to_owned()),
            (None, Some(r)) => Some(base_from_ref(&root, r)?),
            _ => None,
        };
        let new = bump(base.as_deref().unwrap_or(&head), part)?;
        if let Some(base) = &base {
            let at = parse(&head)?;
            if at < parse(base)? {
                return Ok((1, format!("version behind base: {head} < {base}; rebase or merge the target branch first\n")));
            }
            if at >= parse(&new)? {
                return Ok((0, format!("version already at or past the {part} bump of {base}: {head} >= {new}; nothing to do\n")));
            }
        }
        let lines: Vec<String> = write(&root, &new)?.iter().map(|p| format!("{}: {head} -> {new}\n", p.strip_prefix(&root).unwrap_or(p).display())).collect();
        Ok((0, lines.concat()))
    };
    run().unwrap_or_else(|e| (1, format!("{e}\n")))
}
