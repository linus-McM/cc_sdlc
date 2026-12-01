//! Running Repomix: one pack per call, cut to a budget, its suspicious-file report checked.

use super::*;

pub(super) fn config_path(ctx: &Ctx) -> PathBuf {
    ctx.templates().join("knowledge").join("repomix.config.json")
}

/// One pack written: the files it holds, its total tokens and each file's (as far as Repomix listed them).
pub(super) struct Packed {
    pub(super) files: Vec<String>,
    pub(super) total: i64,
    pub(super) per_file: BTreeMap<String, i64>,
}

pub(super) fn count(text: &str) -> Option<i64> {
    text.replace(',', "").parse().ok()
}

/// `xml` without the `<file path=...>...</file>` blocks of files not in `keep`; None when a block has no end. File
/// contents are escaped (the config sets `parsableStyle`), so a literal `</file>` only ever closes a block.
pub(super) fn without_blocks(xml: &str, keep: &BTreeSet<&String>) -> Option<String> {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(m) = PACKED.captures(rest) {
        let whole = m.get(0).expect("whole match");
        let path = unescape(&m[1]);
        out.push_str(&rest[..whole.start()]);
        let end = whole.start() + rest[whole.start()..].find("</file>")? + "</file>".len();
        if keep.contains(&path) {
            out.push_str(&rest[whole.start()..end]);
            rest = &rest[end..];
        } else {
            rest = rest[end..].strip_prefix('\n').unwrap_or(&rest[end..]);
        }
    }
    out.push_str(rest);
    Some(out)
}

/// The pack at `out` cut down to `keep` (a subset of what it holds), its tokens the total less the dropped files'. None
/// when a file's count is unknown or the cut pack does not hold exactly `keep`: the caller runs Repomix instead.
pub(super) fn cut_pack(run: &Packed, keep: &[String], out: &Path) -> Res<Option<Packed>> {
    let kept: BTreeSet<&String> = keep.iter().collect();
    if run.files.iter().any(|f| !run.per_file.contains_key(f)) || keep.iter().any(|f| !run.files.contains(f)) {
        return Ok(None);
    }
    let xml = std::fs::read_to_string(out).or_else(|e| fail(format!("cannot read {}: {e}", out.display())))?;
    let Some(cut) = without_blocks(&xml, &kept) else { return Ok(None) };
    if scan_output("", keep, &cut).is_err() {
        return Ok(None);
    }
    project::write_text(out, &cut)?;
    let total = run.total - run.files.iter().filter(|f| !kept.contains(f)).map(|f| run.per_file[f]).sum::<i64>();
    let per_file = run.per_file.iter().filter(|(f, _)| kept.contains(f)).map(|(f, t)| (f.clone(), *t)).collect();
    Ok(Some(Packed { files: keep.to_vec(), total, per_file }))
}

/// Pack `files` into `out` with the plugin's config (secret check forced on); the token counts, or a refusal.
/// An empty selection writes an empty pack: repomix given no paths would pack the whole repository.
pub(super) fn run_repomix(ctx: &Ctx, files: &[String], out: &Path, compress: bool) -> Res<Packed> {
    if files.is_empty() {
        project::write_text(out, "<files>\n</files>\n")?;
        return Ok(Packed { files: vec![], total: 0, per_file: BTreeMap::new() });
    }
    let (config, output) = (config_path(ctx).to_string_lossy().into_owned(), out.to_string_lossy().into_owned());
    let top = files.len().to_string();
    let mut argv = vec!["repomix", "--stdin", "--config", config.as_str(), "--style", "xml", "--output", output.as_str(), "--top-files-len", top.as_str()];
    if compress {
        argv.push("--compress");
    }
    let input = files.join("\n") + "\n";
    let result = project::run_cmd(ctx, &argv, Opts { env: &[("NO_COLOR", "1")], input: Some(&input), ..Opts::long() });
    if result.code != 0 {
        let err = project::tail(result.stderr.trim(), 300);
        return fail_with(format!("repomix exited {}; no pack written", result.code), json!({"stderr": err}));
    }
    scan_output(&result.stdout, files, &std::fs::read_to_string(out).unwrap_or_default())?;
    let total = TOTAL.captures(&result.stdout).and_then(|m| count(&m[1])).unwrap_or(0);
    let wanted: BTreeSet<&String> = files.iter().collect();
    let per_file =
        FILE_TOKENS.captures_iter(&result.stdout).filter_map(|c| Some((c[1].to_owned(), count(&c[2])?))).filter(|(f, _)| wanted.contains(f)).collect();
    Ok(Packed { files: files.to_vec(), total, per_file })
}

/// Files Repomix's secret check flagged, read from its Security Check block only (the top-files list looks alike).
pub(super) fn suspicious(stdout: &str) -> Vec<String> {
    let lines: Vec<&str> = stdout.lines().collect();
    let Some(start) = lines.iter().position(|l| SUSPICIOUS.is_match(l)) else { return vec![] };
    lines[start + 1..].iter().take_while(|l| !l.trim().is_empty()).filter_map(|l| LISTED.captures(l).map(|m| m[1].to_owned())).collect()
}

pub(super) fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#x27;", "'").replace("&#39;", "'").replace("&amp;", "&")
}

/// Refuse unless the output holds exactly the requested files; verdicts name paths, never file contents.
pub(super) fn scan_output(stdout: &str, requested: &[String], xml: &str) -> Res<()> {
    let flagged = suspicious(stdout);
    if !flagged.is_empty() {
        return fail_with(
            "repomix's secret check flagged files; no pack written. Remove the secret or keep the file out of the stage artifact",
            json!({"flagged": flagged}),
        );
    }
    let packed: BTreeSet<String> = PACKED.captures_iter(xml).map(|c| unescape(&c[1])).collect();
    let wanted: BTreeSet<String> = requested.iter().cloned().collect();
    let missing: Vec<&String> = wanted.difference(&packed).collect();
    if !missing.is_empty() {
        return fail_with("repomix left requested files out of the pack; no pack written", json!({"missing": missing}));
    }
    let extra: Vec<&String> = packed.difference(&wanted).collect();
    if !extra.is_empty() {
        return fail_with("repomix packed files that were not requested; no pack written", json!({"extra": extra}));
    }
    Ok(())
}
