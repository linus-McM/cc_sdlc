//! Bash command parsing for pre-bash: logical lines, words, segments and the files a command writes.

use super::*;

/// Logical command lines: backslash continuations joined, heredoc bodies dropped.
pub(super) fn command_lines(cmd: &str) -> Vec<String> {
    let joined = cmd.replace("\\\n", " ");
    let mut lines = vec![];
    let mut terminator: Option<String> = None;
    for line in joined.lines() {
        if let Some(t) = &terminator {
            if line.trim() == t {
                terminator = None;
            }
        } else if !line.trim().is_empty() {
            lines.push(line.to_owned());
            if let Some(m) = HEREDOC.captures(line) {
                terminator = m.get(1).or(m.get(2)).or(m.get(3)).map(|x| x.as_str().to_owned());
            }
        }
    }
    lines
}

/// Shell tokens of every command line; quoted prose stays one token, unbalanced quotes fall back to whitespace.
pub fn tokens(text: &str) -> Vec<String> {
    command_lines(text).iter().flat_map(|line| shlex::split(line).unwrap_or_else(|| line.split_whitespace().map(str::to_owned).collect())).collect()
}

/// What in `cmd` looks like a release to a gated environment, or None.
///
/// Always: a token whose basename is `deploy` co-occurs with a token naming a gate-tier environment (the configured names
/// only), also matching the value after `=` and ignoring trailing punctuation. Additionally, when `template` (deploy.command) is
/// configured, its rendering for a gated env appearing as a contiguous token run.
pub fn release_hit(cmd: &str, template: &str, gated: &[String]) -> Option<String> {
    let toks = tokens(cmd);
    if !template.trim().is_empty() {
        for env in gated {
            let want = tokens(&template.replace("{env}", env));
            if !want.is_empty() && toks.windows(want.len()).any(|w| w == want.as_slice()) {
                return Some(want.join(" "));
            }
        }
    }
    let names: Vec<String> = gated.iter().map(|e| e.to_lowercase()).collect();
    let program = toks.iter().find(|t| Path::new(t.as_str()).file_stem().is_some_and(|s| s.to_string_lossy().to_lowercase() == "deploy"))?;
    let env = toks.iter().find(|t| names.contains(&t.rsplit('=').next().unwrap_or("").trim_matches([';', ',', '/']).to_lowercase()))?;
    Some(format!("{program} ... {env}"))
}

/// `line` with every unquoted control operator (`;`, `&&`, `||`, `|`, `|&`, `&`, `(`, `)`) set apart by spaces and a space
/// before every unquoted redirection operator attached to a word (`x>f` -> `x >f`), so each starts its own token; an fd
/// number or `&` that opens the word stays with the redirection (`2>f`, `&>f`), as does the `&` of `>&2` and the `|` of `>|`.
pub(super) fn detach_operators(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let (mut out, mut quote, mut escaped, mut word_start) = (String::with_capacity(line.len() + 8), None::<char>, false, 0);
    let mut i = 0;
    while i < chars.len() {
        let (c, next) = (chars[i], chars.get(i + 1).copied());
        i += 1;
        if escaped {
            escaped = false;
        } else if c == '\\' && quote != Some('\'') {
            escaped = true;
        } else if let Some(q) = quote {
            if c == q {
                quote = None;
            }
        } else if c == '\'' || c == '"' {
            quote = Some(c);
        } else if c.is_whitespace() {
            word_start = out.len() + c.len_utf8();
        } else if c == '>' || (c == '&' && next == Some('>')) {
            let word = &out[word_start..];
            if !word.is_empty() && !word.ends_with(['>', '<']) && !word.chars().all(|w| w.is_ascii_digit() || w == '&') {
                out.push(' ');
                word_start = out.len();
            }
        } else if (c == '&' || c == '|') && out.ends_with(['>', '<']) {
            // `>&2`, `<&3`, `>|f`: part of the redirection.
        } else if matches!(c, ';' | '(' | ')' | '&' | '|') {
            let op = match (c, next) {
                ('&', Some('&')) | ('|', Some('|' | '&')) => {
                    i += 1;
                    format!(" {c}{} ", next.unwrap_or_default())
                }
                _ => format!(" {c} "),
            };
            out.push_str(&op);
            word_start = out.len();
            continue;
        }
        out.push(c);
    }
    out
}

/// A shell word: its text with quotes and escapes removed, and as written. Only a word whose raw form starts with an
/// operator is one; a quoted `'>'` or `';'` is an argument.
pub(super) struct Word {
    text: String,
    raw: String,
}

/// `line` split into words the POSIX way (single quotes literal, backslash escapes outside them and before `$`, `` ` ``,
/// `"`, `\` inside double quotes); unbalanced quotes fall back to whitespace.
pub(super) fn words(line: &str) -> Vec<Word> {
    let (mut out, mut text, mut raw) = (vec![], String::new(), String::new());
    let (mut quote, mut escaped, mut started) = (None::<char>, false, false);
    for c in line.chars() {
        if escaped {
            escaped = false;
            if quote == Some('"') && !matches!(c, '$' | '`' | '"' | '\\') {
                text.push('\\');
            }
            text.push(c);
            raw.push(c);
            continue;
        }
        match (quote, c) {
            (None, c) if c.is_whitespace() => {
                if started {
                    out.push(Word { text: std::mem::take(&mut text), raw: std::mem::take(&mut raw) });
                    started = false;
                }
                continue;
            }
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (None, '\'' | '"') => quote = Some(c),
            (None | Some('"'), '\\') => escaped = true,
            _ => text.push(c),
        }
        raw.push(c);
        started = true;
    }
    if quote.is_some() || escaped {
        return line.split_whitespace().map(|w| Word { text: w.to_owned(), raw: w.to_owned() }).collect();
    }
    if started {
        out.push(Word { text, raw });
    }
    out
}

/// Simple commands of every command line: words split at unquoted `;`, `&&`, `||`, `|`, `|&`, `&`, `(` and `)`,
/// attached to a word or not (heredoc bodies dropped).
pub(super) fn segments(cmd: &str) -> Vec<Vec<Word>> {
    let mut out: Vec<Vec<Word>> = vec![];
    for line in command_lines(cmd) {
        out.push(vec![]);
        for word in words(&detach_operators(&line)) {
            if matches!(word.raw.as_str(), ";" | "&&" | "||" | "|" | "&" | "|&" | "(" | ")") {
                out.push(vec![]);
            } else if let Some(last) = out.last_mut() {
                last.push(word);
            }
        }
    }
    out.retain(|s| !s.is_empty());
    out
}

/// A segment split into its argv (env assignments and `sudo`/`command`/`env` wrappers dropped) and its redirection targets.
/// Only an unquoted operator redirects: `grep '>' f` reads `f`.
pub(super) fn argv_and_redirects(segment: &[Word]) -> (Vec<String>, Vec<String>) {
    let (mut argv, mut targets) = (vec![], vec![]);
    let mut toks = segment.iter();
    while let Some(tok) = toks.next() {
        if let Some(m) = REDIRECT.is_match(&tok.raw).then(|| REDIRECT.captures(&tok.text)).flatten() {
            let target = if m[1].is_empty() { toks.next().map(|w| w.text.clone()).unwrap_or_default() } else { m[1].to_owned() };
            if !target.starts_with('&') {
                targets.push(target);
            }
        } else {
            argv.push(tok.text.clone());
        }
    }
    let skip = argv.iter().take_while(|t| ASSIGNMENT.is_match(t) || matches!(t.as_str(), "sudo" | "command" | "env" | "exec")).count();
    (argv.split_off(skip), targets)
}

pub(super) fn basename(tok: &str) -> &str {
    tok.rsplit('/').next().unwrap_or(tok)
}

/// Non-option arguments, skipping the value of each option in `valued`; everything after `--` counts.
pub(super) fn positional<'a>(args: &'a [String], valued: &[&str]) -> Vec<&'a str> {
    let (mut out, mut it, mut rest) = (vec![], args.iter(), false);
    while let Some(a) = it.next() {
        if rest || !a.starts_with('-') || a == "-" {
            if !a.is_empty() {
                out.push(a.as_str());
            }
        } else if a == "--" {
            rest = true;
        } else if valued.contains(&a.as_str()) {
            it.next();
        }
    }
    out
}

/// The `-t DIR`, `-tDIR`, `--target-directory DIR` or `--target-directory=DIR` of `cp`/`mv` (before any `--`).
pub(super) fn target_directory(args: &[String]) -> Option<&str> {
    let mut it = args.iter().take_while(|a| *a != "--");
    while let Some(a) = it.next() {
        if a == "-t" || a == "--target-directory" {
            return it.next().map(String::as_str);
        }
        if let Some(dir) = a.strip_prefix("--target-directory=") {
            return Some(dir);
        }
        if let Some(dir) = a.strip_prefix("-t").filter(|d| !d.is_empty() && !a.starts_with("--")) {
            return Some(dir);
        }
    }
    None
}

/// The files one simple command writes, best effort: `sed -i`, `tee`, the `cp`/`mv` destination, `rm`,
/// `git checkout -- <paths>` and `git restore <paths>`. Reads are never targets.
pub(super) fn command_targets(argv: &[String], base: &Path) -> Vec<String> {
    let Some(program) = argv.first() else { return vec![] };
    let args = &argv[1..];
    match basename(program) {
        "sed" | "gsed" => {
            if !args.iter().any(|a| a.starts_with("-i") || a.starts_with("--in-place")) {
                return vec![];
            }
            let script_given = args.iter().any(|a| matches!(a.as_str(), "-e" | "-f" | "--expression" | "--file"));
            let files = positional(args, &["-e", "-f", "--expression", "--file"]);
            files.into_iter().skip(usize::from(!script_given)).map(str::to_owned).collect()
        }
        "tee" | "rm" | "unlink" | "truncate" => positional(args, &["-s", "--size"]).into_iter().map(str::to_owned).collect(),
        "cp" | "mv" => {
            let mut files = positional(args, &["-t", "--target-directory", "-S", "--suffix"]);
            // `mv` writes its sources too: moving a file away removes it.
            let moved: Vec<String> = if basename(program) == "mv" { files.iter().map(|f| (*f).to_owned()).collect() } else { vec![] };
            let mut out = if let Some(dir) = target_directory(args) {
                files.iter().map(|f| format!("{}/{}", dir.trim_end_matches('/'), basename(f))).collect()
            } else {
                let Some(dest) = files.pop() else { return vec![] };
                let into_dir = !files.is_empty() && (files.len() > 1 || dest.ends_with('/') || base.join(dest).is_dir());
                if into_dir { files.iter().map(|f| format!("{}/{}", dest.trim_end_matches('/'), basename(f))).collect() } else { vec![dest.to_owned()] }
            };
            out.extend(moved);
            out
        }
        "git" => {
            let sub = positional(args, &["-C", "-c", "--git-dir", "--work-tree"]);
            let at = args.iter().position(|a| Some(&a.as_str()) == sub.first());
            match (sub.first().copied(), at) {
                (Some("checkout"), Some(i)) => args[i + 1..].iter().skip_while(|a| *a != "--").skip(1).cloned().collect(),
                (Some("restore"), Some(i)) if restores_worktree(&args[i + 1..]) => {
                    positional(&args[i + 1..], &["-s", "--source"]).into_iter().map(str::to_owned).collect()
                }
                _ => vec![],
            }
        }
        _ => vec![],
    }
}

/// Whether `git restore <args>` writes the working tree: by default, or with `--worktree`/`-W`; `--staged`/`-S` alone
/// changes only the index.
pub(super) fn restores_worktree(args: &[String]) -> bool {
    let short = |flag: char| args.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && a != "-s" && a[1..].contains(flag));
    let staged = args.iter().any(|a| a == "--staged") || short('S');
    !staged || args.iter().any(|a| a == "--worktree") || short('W')
}

/// One simple command as it runs: its argv, its redirection targets and the directory it runs in.
pub(super) struct Simple {
    pub argv: Vec<String>,
    pub redirects: Vec<String>,
    pub cwd: PathBuf,
}

/// How deep `sh -c` and `eval` are unwrapped; deeper nesting is judged as an opaque command.
const MAX_NESTING: usize = 4;

/// The shells whose `-c` script is parsed as a command of its own.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh"];

/// The script of `sh -c <script>` (any flag cluster holding `c`, e.g. `-lc`), or None.
pub(super) fn shell_script(argv: &[String]) -> Option<&str> {
    let program = basename(argv.first()?);
    if !SHELLS.contains(&program) {
        return None;
    }
    let at = argv[1..].iter().position(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('c'))? + 1;
    argv[at + 1..].iter().find(|a| !a.starts_with('-')).map(String::as_str)
}

/// Every simple command of `cmd` run from `cwd`: `cd <dir>` moves the directory of the commands after it, and the script of
/// `sh -c` or `eval` is unwrapped into its own commands.
pub(super) fn simple_commands(cmd: &str, cwd: &Path) -> Vec<Simple> {
    let mut out = vec![];
    unwrap(cmd, cwd, 0, &mut out);
    out
}

fn unwrap(cmd: &str, cwd: &Path, depth: usize, out: &mut Vec<Simple>) {
    let mut here = cwd.to_path_buf();
    for segment in segments(cmd) {
        let (argv, redirects) = argv_and_redirects(&segment);
        if argv.first().is_some_and(|p| p == "cd") {
            if let Some(dir) = positional(&argv[1..], &[]).first().filter(|d| **d != "-" && !d.starts_with('~') && !d.starts_with('$')) {
                here = lexical(Path::new(dir), &here);
            }
        }
        if depth < MAX_NESTING {
            let inner = if argv.first().is_some_and(|p| p == "eval") { Some(argv[1..].join(" ")) } else { shell_script(&argv).map(str::to_owned) };
            if let Some(inner) = inner {
                unwrap(&inner, &here, depth + 1, out);
            }
        }
        out.push(Simple { argv, redirects, cwd: here.clone() });
    }
}

/// Every file `cmd` would write, through redirection or a writing command, each with the directory it is relative to.
pub fn write_targets(cmd: &str, cwd: &Path) -> Vec<(String, PathBuf)> {
    let mut out = vec![];
    for simple in simple_commands(cmd, cwd) {
        let targets = simple.redirects.iter().cloned().chain(command_targets(&simple.argv, &simple.cwd));
        out.extend(targets.map(|t| (t, simple.cwd.clone())));
    }
    out
}

/// Programs that can write any file in a way the parser cannot follow: a script, an in-place edit, a copy or a link.
const OPAQUE: &[&str] = &["xargs", "perl", "ruby", "node", "deno", "bun", "php", "lua", "dd", "install", "ln", "rsync", "patch", "awk", "gawk"];

/// The first program in `cmd` that could write a file unseen: an interpreter, a shell running a script file (not `-c`, whose
/// script is parsed), `dd`, `ln`, `rsync`, `patch`, `git apply` and the like.
pub(super) fn opaque_writer(cmd: &str, cwd: &Path) -> Option<String> {
    simple_commands(cmd, cwd).into_iter().find_map(|simple| {
        let program = basename(simple.argv.first()?).to_owned();
        let interpreter = program.starts_with("python") || OPAQUE.contains(&program.as_str());
        let script = SHELLS.contains(&program.as_str()) && shell_script(&simple.argv).is_none();
        let git_apply = program == "git" && positional(&simple.argv[1..], &["-C", "-c"]).first().is_some_and(|s| matches!(*s, "apply" | "am"));
        (interpreter || script || git_apply).then_some(program)
    })
}

/// The `sdlc` stage options that take a value (cli::common).
pub(super) const SDLC_VALUED: &[&str] = &["--slug", "--value", "--only", "--max-tokens"];

/// `sdlc build accept` run through any path to the binary, also inside `sh -c` or `eval`: the user's one approval.
pub(super) fn approval_hit(cmd: &str) -> bool {
    simple_commands(cmd, Path::new("/")).iter().any(|simple| {
        let argv = &simple.argv;
        // clap takes the stage options between the stage and the action: `sdlc build --slug x accept`.
        (0..argv.len()).any(|i| basename(&argv[i]) == "sdlc" && positional(&argv[i + 1..], SDLC_VALUED).starts_with(&["build", "accept"]))
    })
}
