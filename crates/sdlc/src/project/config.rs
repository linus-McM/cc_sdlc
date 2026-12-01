//! Config: DEFAULT_CONFIG deep-merged with .sdlc.toml, its warnings, the project root and the commands a new .sdlc.toml gets.

use super::*;

pub fn merge(base: &Value, over: &Value) -> Value {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            let mut out = b.clone();
            for (key, value) in o {
                let merged = match out.get(key) {
                    Some(existing @ Value::Object(_)) if value.is_object() => merge(existing, value),
                    _ => value.clone(),
                };
                out.insert(key.clone(), merged);
            }
            Value::Object(out)
        }
        _ => over.clone(),
    }
}

pub fn parse_toml(text: &str, name: &str) -> Res<Value> {
    let table: toml::Table = text.parse().or_else(|e: toml::de::Error| fail(format!("{name} is not valid TOML: {}", e.message())))?;
    Ok(serde_json::to_value(table).expect("TOML values are JSON values"))
}

pub(super) static DEFAULTS: std::sync::LazyLock<Value> =
    std::sync::LazyLock::new(|| parse_toml(DEFAULT_CONFIG, "DEFAULT_CONFIG").expect("DEFAULT_CONFIG is valid TOML"));
/// A config file version: its path, mtime and size.
pub(super) type ConfigKey = (PathBuf, Option<SystemTime>, u64);
/// Parsed configs by file version: a hook reads the config many times per call, the file once, and every read shares
/// the one parsed value.
pub(super) static CONFIGS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<ConfigKey, std::sync::Arc<Value>>>> =
    std::sync::LazyLock::new(Default::default);

/// DEFAULT_CONFIG deep-merged with .sdlc.toml, so every key is always present; parsed once per file version and shared
/// (no deep clone per call).
pub fn config(ctx: &Ctx) -> Res<std::sync::Arc<Value>> {
    let path = ctx.root.join(CONFIG_NAME);
    let meta = fs::metadata(&path).ok();
    let key = (path.clone(), meta.as_ref().and_then(|m| m.modified().ok()), meta.as_ref().map_or(0, std::fs::Metadata::len));
    if let Some(hit) = CONFIGS.lock().ok().and_then(|c| c.get(&key).cloned()) {
        return Ok(hit);
    }
    let user = match meta.and_then(|_| fs::read_to_string(&path).ok()) {
        Some(text) => parse_toml(&text, CONFIG_NAME)?,
        None => json!({}),
    };
    let merged = std::sync::Arc::new(merge(&DEFAULTS, &user));
    if let Ok(mut cache) = CONFIGS.lock() {
        cache.insert(key, merged.clone());
    }
    Ok(merged)
}

/// Tables whose keys are the user's own: any key is valid there.
pub(super) const OPEN_TABLES: &[&str] = &["deploy.environments", "workflows.env", "gortex.skill_overrides", "knowledge.pack_stage_tokens"];
/// Keys an older version read, with when they went and what replaces them. `artifact_skew_seconds` is the one
/// Graphify-era key a release shipped; the rest of that era changed values, not keys.
pub(super) const REMOVED_KEYS: &[(&str, &str, &str)] = &[
    ("workflows.min_risk", "0.11.0", "[workflows.run] switches each stage's workflow on"),
    ("knowledge.artifact_skew_seconds", "1.0.0", "sdlc builds its own graph"),
];

/// One line per `.sdlc.toml` key DEFAULT_CONFIG does not have: a removed key says when it went and to delete it, any
/// other is named as unknown. Empty when the file is missing or does not parse (the parse error is reported on its own).
pub fn config_warnings(ctx: &Ctx) -> Vec<String> {
    let Some(user) = fs::read_to_string(ctx.root.join(CONFIG_NAME)).ok().and_then(|t| parse_toml(&t, CONFIG_NAME).ok()) else { return vec![] };
    let mut out = vec![];
    unknown_keys(&user, &DEFAULTS, "", &mut out);
    out
}

pub(super) fn unknown_keys(user: &Value, known: &Value, prefix: &str, out: &mut Vec<String>) {
    let Some(table) = user.as_object() else { return };
    for (key, value) in table {
        let path = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
        let name = match path.rsplit_once('.') {
            _ if value.is_object() => format!("[{path}]"),
            Some((table, key)) => format!("[{table}] {key}"),
            None => path.clone(),
        };
        if let Some((_, version, why)) = REMOVED_KEYS.iter().find(|(k, _, _)| *k == path) {
            out.push(format!("{name} was removed in {version} ({why}); delete it"));
            continue;
        }
        match known.get(key) {
            None => {
                let what = if value.is_object() { "table" } else { "key" };
                out.push(format!("{name} is not a known {CONFIG_NAME} {what}; check the spelling (sdlc ignores it)"));
            }
            Some(sub) if sub.is_object() != value.is_object() => {
                let (is, wants) = if value.is_object() { ("table", "value") } else { ("value", "table") };
                out.push(format!("{name} is a {is}; {CONFIG_NAME} expects a {wants} there (sdlc ignores it)"));
            }
            Some(sub) if sub.is_object() && !OPEN_TABLES.contains(&path.as_str()) => unknown_keys(value, sub, &path, out),
            Some(_) => {}
        }
    }
}

/// DEFAULT_CONFIG alone: what a hook falls back to when .sdlc.toml does not parse, so the built-in guards still apply.
pub fn defaults() -> Value {
    DEFAULTS.clone()
}

/// The project root for a call that started in `start`: the nearest directory up from it holding `.sdlc.toml` or `.git`
/// (the git top level, found without spawning git), else `start`. The search stops at the checkout's top level, so a
/// linked worktree inside another checkout (`.claude/worktrees/<name>`) never resolves to that checkout.
pub fn discover_root(start: &Path) -> PathBuf {
    start.ancestors().find(|d| d.join(CONFIG_NAME).exists() || d.join(".git").exists()).map_or_else(|| start.to_path_buf(), Path::to_path_buf)
}

/// A marker file, the toolchain it names and that toolchain's `[commands]`.
pub(super) type Toolchain = (&'static str, &'static str, &'static [(&'static str, &'static str)]);

/// The toolchain a project's files name and the `[commands]` it implies: package.json (the lockfile picks bun, pnpm,
/// yarn or npm; its scripts give test, lint, typecheck (a typecheck or `tsc` script) and build), Cargo.toml, go.mod, then
/// pyproject.toml. None when no file names one.
pub fn detect_commands(root: &Path) -> Option<(&'static str, Vec<(&'static str, String)>)> {
    let has = |name: &str| root.join(name).exists();
    if has("package.json") {
        return Some(node_commands(root));
    }
    let fixed: &[Toolchain] = &[
        (
            "Cargo.toml",
            "cargo",
            &[("test", "cargo test"), ("lint", "cargo clippy --all-targets -- -D warnings"), ("build", "cargo build"), ("test_one", "cargo test {selector}")],
        ),
        ("go.mod", "go", &[("test", "go test ./..."), ("lint", "go vet ./..."), ("build", "go build ./..."), ("test_one", "go test ./... -run {selector}")]),
        ("pyproject.toml", "pyproject", &[("test", "pytest -q"), ("lint", "ruff check ."), ("test_one", "pytest -q {selector}")]),
    ];
    fixed.iter().find(|(file, _, _)| has(file)).map(|(_, name, cmds)| (*name, cmds.iter().map(|(k, v)| (*k, (*v).to_owned())).collect()))
}

pub(super) fn node_commands(root: &Path) -> (&'static str, Vec<(&'static str, String)>) {
    let pm = [("bun.lock", "bun"), ("bun.lockb", "bun"), ("pnpm-lock.yaml", "pnpm"), ("yarn.lock", "yarn")]
        .iter()
        .find(|(lock, _)| root.join(lock).exists())
        .map_or("npm", |(_, pm)| *pm);
    let pkg: Value = fs::read_to_string(root.join("package.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let scripts: Vec<(String, String)> =
        pkg["scripts"].as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect();
    let script = |name: &str| scripts.iter().any(|(k, v)| k == name && !v.contains("no test specified"));
    let run = |name: &str| format!("{pm} run {name}");
    let mut out: Vec<(&'static str, String)> = vec![];
    if script("test") {
        out.push(("test", run("test")));
        out.push(("test_one", if pm == "npm" { "npm run test -- {selector}".to_owned() } else { format!("{pm} run test {{selector}}") }));
    } else if pm == "bun" {
        out.push(("test", "bun test".into()));
        out.push(("test_one", "bun test {selector}".into()));
    } else {
        out.push(("test", String::new()));
    }
    let typecheck = ["typecheck", "type-check", "types", "tsc"]
        .into_iter()
        .find(|n| script(n))
        .map(str::to_owned)
        .or_else(|| scripts.iter().find(|(k, v)| k != "build" && k != "lint" && v.trim_start().starts_with("tsc")).map(|(k, _)| k.clone()));
    out.push(("lint", if script("lint") { run("lint") } else { String::new() }));
    out.push(("typecheck", typecheck.map(|t| run(&t)).unwrap_or_default()));
    out.push(("build", if script("build") { run("build") } else { String::new() }));
    (pm, out)
}

/// DEFAULT_CONFIG with the `[commands]` values replaced; each line keeps its comment.
pub(super) fn config_with(commands: &[(&str, String)]) -> String {
    let mut in_commands = false;
    let lines: Vec<String> = DEFAULT_CONFIG
        .lines()
        .map(|line| {
            if line.starts_with('[') {
                in_commands = line.trim_end().starts_with("[commands]");
                return line.to_owned();
            }
            let Some((key, rest)) = line.split_once('=').filter(|_| in_commands) else { return line.to_owned() };
            let Some((_, value)) = commands.iter().find(|(k, _)| *k == key.trim()) else { return line.to_owned() };
            let comment = rest.find('#').map(|i| format!("   {}", &rest[i..])).unwrap_or_default();
            format!("{} = {}{comment}", key.trim(), toml::Value::String(value.clone()))
        })
        .collect();
    lines.join("\n") + "\n"
}

/// Write .sdlc.toml when there is none, with `[commands]` filled from `detect_commands`; the toolchain detected
/// (`Some(None)` when nothing was), or None when a config already existed.
pub fn ensure_config(ctx: &Ctx) -> Res<Option<Option<&'static str>>> {
    let path = ctx.root.join(CONFIG_NAME);
    if path.exists() {
        return Ok(None);
    }
    let detected = detect_commands(&ctx.root);
    let text = detected.as_ref().map_or_else(|| DEFAULT_CONFIG.to_owned(), |(_, cmds)| config_with(cmds));
    write_text(&path, &text)?;
    Ok(Some(detected.map(|(name, _)| name)))
}
