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
pub(super) fn command_targets(argv: &[String], root: &Path) -> Vec<String> {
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
            if let Some(dir) = target_directory(args) {
                return files.iter().map(|f| format!("{}/{}", dir.trim_end_matches('/'), basename(f))).collect();
            }
            let Some(dest) = files.pop() else { return vec![] };
            let into_dir = !files.is_empty() && (files.len() > 1 || dest.ends_with('/') || root.join(dest).is_dir());
            if into_dir { files.iter().map(|f| format!("{}/{}", dest.trim_end_matches('/'), basename(f))).collect() } else { vec![dest.to_owned()] }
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

/// Every file `cmd` would write, through redirection or a writing command.
pub fn write_targets(cmd: &str, root: &Path) -> Vec<String> {
    let mut out = vec![];
    for segment in segments(cmd) {
        let (argv, redirects) = argv_and_redirects(&segment);
        out.extend(redirects);
        out.extend(command_targets(&argv, root));
    }
    out
}

/// The `sdlc` stage options that take a value (cli::common).
pub(super) const SDLC_VALUED: &[&str] = &["--slug", "--value", "--only", "--max-tokens"];

/// `sdlc build accept` run through any path to the binary: the user's one approval.
pub(super) fn approval_hit(cmd: &str) -> bool {
    segments(cmd).iter().any(|segment| {
        let (argv, _) = argv_and_redirects(segment);
        // clap takes the stage options between the stage and the action: `sdlc build --slug x accept`.
        (0..argv.len()).any(|i| basename(&argv[i]) == "sdlc" && positional(&argv[i + 1..], SDLC_VALUED).starts_with(&["build", "accept"]))
    })
}
