use regex::Regex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const HOOKS: &[(&str, Option<&str>, &str, u64)] = &[
    ("SessionStart", None, "session-start", 60),
    ("PreToolUse", Some("Edit|Write|MultiEdit|NotebookEdit"), "pre-edit", 10),
    ("PreToolUse", Some("Bash"), "pre-bash", 10),
    ("PostToolUse", Some("Edit|Write|MultiEdit|NotebookEdit"), "post-edit", 10),
    ("PostToolUse", Some("Bash"), "post-bash", 10),
];
const BINARY: &str = r#""${CLAUDE_PLUGIN_ROOT}/bin/sdlc""#;

pub fn hooks_json(version: &str) -> Value {
    let mut out = serde_json::Map::new();
    for (kind, matcher, event, timeout) in HOOKS {
        let hook = json!([{"type": "command", "command": sdlc::launcher::hook(version, event), "timeout": timeout}]);
        let entry = match matcher {
            Some(m) => json!({"matcher": m, "hooks": hook}),
            None => json!({"hooks": hook}),
        };
        out.entry((*kind).to_owned()).or_insert_with(|| json!([])).as_array_mut().expect("an array").push(entry);
    }
    json!({"hooks": out})
}

/// The sentence each stage command opens with.
pub fn run_sentence(version: &str) -> String {
    format!(
        "Run every `sdlc` call as `{BINARY} ...` from the project root (if that binary is missing, run `{} --version` once: it installs the checksummed release binary or prints one refusal verdict).",
        sdlc::launcher::command(version)
    )
}

pub fn write(root: &Path) -> Result<Vec<PathBuf>, String> {
    let version = super::bump::current(root)?;
    let hooks = root.join("plugin/hooks/hooks.json");
    std::fs::write(&hooks, format!("{:#}\n", hooks_json(&version))).map_err(|e| e.to_string())?;
    let mut written = vec![hooks];
    let sentence = Regex::new(
        r"Run every `sdlc` call as `[^\n]*? from the project root(?: \((?:the SessionStart hook installs that binary;|if that binary is missing,)[^\n]*?\))?\.",
    )
    .expect("valid");
    let commands = root.join("plugin/commands");
    let mut files: Vec<PathBuf> =
        std::fs::read_dir(&commands).map_err(|e| e.to_string())?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "md")).collect();
    files.sort();
    let new = run_sentence(&version);
    for path in files {
        let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let out = sentence.replace(&text, regex::NoExpand(&new));
        std::fs::write(&path, out.as_ref()).map_err(|e| e.to_string())?;
        written.push(path);
    }
    Ok(written)
}
