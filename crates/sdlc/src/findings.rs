//! review.md from findings JSON: `test review --from <source>` writes it from the review workflow's output, and
//! `test merge <skill>` adds a built-in review skill's findings and its `## Built-in review` line. The binary formats every
//! `Important:` and `Nit:` line, so Claude never hand-writes the lines the gate parses.

use crate::artifacts as a;
use crate::project::{self, Ctx, Res, fail, verdict};
use crate::testing;
use serde_json::{Value, json};
use std::path::Path;

/// The three review passes, in review.md order.
pub const PASSES: &[&str] = &["Bugs", "Security", "Compliance"];
const BUILTIN: &str = "Built-in review";

/// A JSON value as text: a string bare, null empty, anything else as JSON.
fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// One line of text: a finding or an evidence string never breaks a bullet.
fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn severity(finding: &Value) -> &'static str {
    let given = finding["severity"].as_str().unwrap_or("").to_lowercase();
    if matches!(given.as_str(), "important" | "critical" | "high") { "Important" } else { "Nit" }
}

/// `(path:line)`, `(path)` or nothing, as the finding locates itself.
fn location(finding: &Value) -> Option<String> {
    let path = finding["path"].as_str().filter(|p| !p.is_empty())?;
    Some(match finding["line"].as_u64() {
        Some(line) => format!("{path}:{line}"),
        None => path.to_owned(),
    })
}

fn bullet(sev: &str, finding: &Value, tag: Option<&str>) -> String {
    let mut line = format!("- {sev}: {}", flat(finding["problem"].as_str().or_else(|| finding["title"].as_str()).unwrap_or("")));
    if let Some(at) = location(finding) {
        line.push_str(&format!(" ({at})"));
    }
    if let Some(tag) = tag {
        line.push_str(&format!(" ({tag})"));
    }
    line
}

/// Requirement numbers in a verdict's id: `R1` is one, `R1/R2` and `R1, R3` are each two.
pub fn requirement_numbers(id: &str) -> Vec<String> {
    project::regex(r"\d+").find_iter(id).map(|m| m.as_str().trim_start_matches('0').to_owned()).filter(|n| !n.is_empty()).collect()
}

fn findings_of<'a>(passes: &'a Value, pass: &str) -> Vec<&'a Value> {
    passes[pass].as_array().map(|f| f.iter().collect()).unwrap_or_default()
}

/// `test review --from <source>`: review.md from the review workflow's findings (`passes` per pass, `requirements` from the
/// Compliance pass, optional `omitted_nits`). A `## Built-in review` section already in review.md is kept, and so is every
/// finding line it vouches for: a bullet tagged `(<skill>)` for a recorded skill stays in its pass, `fixed:`/`wontfix:` too.
pub fn write_review(ctx: &Ctx, feature: &Path, source: &str) -> Res {
    let input = parse(&ctx.input(source)?)?;
    let Some(passes) = input.get("passes").filter(|p| p.is_object()) else {
        return fail(
            "review findings must be a JSON object with `passes` ({\"Bugs\": [...], \"Security\": [...], \"Compliance\": [...]}) and `requirements`: the sdlc:review workflow's output",
        );
    };
    let spec = project::rel(ctx, &feature.join("spec.md"));
    let title = a::title(&project::read_text(&feature.join("intent.md"))?);
    let path = feature.join("review.md");
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let kept = a::section(&old, BUILTIN).filter(|b| !b.is_empty());
    let mut sections = vec![];
    for pass in PASSES {
        let found = findings_of(passes, pass);
        let mut bullets: Vec<String> = vec![];
        if *pass == "Compliance" {
            // A finding that names R<n> replaces its verdict line, except a Nit never stands in for an undelivered one.
            let named = |n: &str, important: bool| {
                found
                    .iter()
                    .any(|f| (!important || severity(f) == "Important") && project::regex(&format!(r"\bR{n}\b")).is_match(f["problem"].as_str().unwrap_or("")))
            };
            for req in input["requirements"].as_array().into_iter().flatten() {
                let evidence = flat(&text_of(&req["evidence"]));
                for n in requirement_numbers(&text_of(&req["id"])) {
                    if named(&n, req["met"] != true) {
                        continue;
                    }
                    bullets.push(if req["met"] == true {
                        format!("- R{n}: met, {evidence}")
                    } else {
                        format!("- Important: R{n} not delivered: {evidence} ({spec}:1)")
                    });
                }
            }
        }
        bullets.extend(found.iter().map(|f| bullet(severity(f), f, None)));
        for line in merged_lines(&old, pass, kept.as_deref().unwrap_or("")) {
            if !bullets.contains(&line) {
                bullets.push(line);
            }
        }
        if bullets.is_empty() {
            bullets.push("- none".into());
        }
        sections.push(format!("## {pass}\n{}", bullets.join("\n")));
    }
    let mut text = format!("# Review: {title}\n\n{}\n", sections.join("\n\n"));
    if let Some(n) = input["omitted_nits"].as_u64().filter(|n| *n > 0) {
        text.push_str(&format!("\n{n} more nit(s) not listed.\n"));
    }
    if let Some(kept) = kept {
        text.push_str(&format!("\n## {BUILTIN}\n{kept}\n"));
    }
    project::write_text(&path, &text)?;
    let skills = testing::builtin_names(ctx)?;
    let next = if skills.is_empty() {
        "fix each Important finding red->green, then `sdlc test review`".to_owned()
    } else {
        format!(
            "run the built-in reviews over the branch ({}), pipe each one's findings JSON to `sdlc test merge <skill> --from -`, then `sdlc test review`",
            skills.iter().map(|s| format!("/{s}")).collect::<Vec<_>>().join(", ")
        )
    };
    Ok(verdict(json!({
        "ok": true,
        "written": project::rel(ctx, &path),
        "important": testing::count(&text, "Important"),
        "nits": testing::count(&text, "Nit"),
        "next": next
    })))
}

/// The `Important:`/`Nit:` lines of `pass` in the old review.md that `test merge` wrote for a skill the built-in record names.
fn merged_lines(old: &str, pass: &str, record: &str) -> Vec<String> {
    let skills: Vec<String> = project::regex(r"(?m)^\s*[-*]\s*/([A-Za-z0-9_-]+)").captures_iter(record).map(|c| c[1].to_owned()).collect();
    let body = a::section(old, pass).unwrap_or_default();
    body.lines()
        .map(str::trim_end)
        .filter(|l| project::regex(r"^\s*[-*]\s*(Important|Nit):").is_match(l))
        .filter(|l| skills.iter().any(|s| l.contains(&format!(" ({s})"))))
        .map(|l| l.trim_start().to_owned())
        .collect()
}

fn parse(text: &str) -> Res<Value> {
    serde_json::from_str(text).or_else(|e| fail(format!("findings are not JSON: {e}")))
}

/// The body lines of `## heading` (first match) as a range of line indices: (heading line, end exclusive).
fn span(lines: &[String], heading: &str) -> Option<(usize, usize)> {
    let start = lines.iter().position(|l| l.trim_end() == format!("## {heading}"))?;
    let end = lines[start + 1..].iter().position(|l| l.starts_with("## ")).map_or(lines.len(), |i| start + 1 + i);
    Some((start, end))
}

/// Add `new` lines at the end of a section's bullets (a lone `- none` goes); a missing section is appended to the document.
fn append(lines: &mut Vec<String>, heading: &str, new: &[String]) {
    let Some((start, end)) = span(lines, heading) else {
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        lines.push(String::new());
        lines.push(format!("## {heading}"));
        lines.extend(new.iter().cloned());
        return;
    };
    let body: Vec<usize> = (start + 1..end).filter(|i| !lines[*i].trim().is_empty()).collect();
    if body.len() == 1 && lines[body[0]].trim() == "- none" {
        lines.remove(body[0]);
        return append(lines, heading, new);
    }
    let at = body.last().map_or(start + 1, |i| i + 1);
    for (k, line) in new.iter().enumerate() {
        lines.insert(at + k, line.clone());
    }
}

/// `test merge <skill>`: a built-in review skill's findings (a list, or `{"findings": [...]}`; `{"skipped": "<why>"}` for a
/// skill that could not run) merged into review.md's Bugs or Security, tagged `(<skill>)`, plus its `## Built-in review`
/// line. A finding whose location a pass already lists is a duplicate and is dropped. `gortex-*` skills are advisory: only a
/// finding that names a `rule` can be Important, so a risk score alone never opens one.
pub fn merge(ctx: &Ctx, feature: &Path, skill: &str, source: &str) -> Res {
    let skill = skill.trim().trim_start_matches('/');
    if skill.is_empty() {
        return fail("test merge needs the skill name, e.g. `sdlc test merge code-review --from -`");
    }
    let path = feature.join("review.md");
    if !path.exists() {
        return fail("review.md missing; write it first with `sdlc test review --from -` (the sdlc:review workflow's findings) or the reviewer agent");
    }
    let input = parse(&ctx.input(source)?)?;
    let advisory = skill.starts_with("gortex-");
    let (found, skipped): (Vec<Value>, Option<String>) = match &input {
        Value::Array(items) => (items.clone(), None),
        Value::Object(o) => {
            (o.get("findings").and_then(Value::as_array).cloned().unwrap_or_default(), o.get("skipped").map(|s| flat(&text_of(s))).filter(|s| !s.is_empty()))
        }
        _ => return fail("findings must be a JSON list, or an object with `findings` (or `skipped` with the reason the skill could not run)"),
    };
    if skipped.is_some() && !advisory {
        return fail(format!(
            "/{skill} can always run (`sdlc test run` makes origin/HEAD resolve for it); run it and merge its findings, `skipped` is only for /gortex-pr-review"
        ));
    }
    let text = project::read_text(&path)?;
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let (mut merged, mut duplicates, mut important, mut nits) = (0, 0, 0, 0);
    for finding in &found {
        let pass = match finding["pass"].as_str() {
            Some(p) if PASSES.contains(&p) => p,
            _ if skill.contains("security") => "Security",
            _ => "Bugs",
        };
        let ruled = finding["rule"].as_str().is_some_and(|r| !r.trim().is_empty());
        let sev = if advisory && !ruled { "Nit" } else { severity(finding) };
        if let (Some(at), Some((start, end))) = (location(finding), span(&lines, pass)) {
            if lines[start + 1..end].iter().any(|l| l.contains(&format!("({at})"))) {
                duplicates += 1;
                continue;
            }
        }
        append(&mut lines, pass, &[bullet(sev, finding, Some(skill))]);
        merged += 1;
        if sev == "Important" {
            important += 1;
        } else {
            nits += 1;
        }
    }
    let record = match &skipped {
        Some(why) => format!("- /{skill}: skipped, {why}"),
        None if merged == 0 => format!("- /{skill}: none"),
        None => format!("- /{skill}: {merged} findings, merged"),
    };
    if let Some((start, end)) = span(&lines, BUILTIN) {
        let mine = project::regex(&format!(r"^\s*[-*]\s*/{}\b", regex::escape(skill)));
        let stale: Vec<usize> = (start + 1..end).filter(|i| mine.is_match(&lines[*i])).collect();
        for i in stale.into_iter().rev() {
            lines.remove(i);
        }
    }
    append(&mut lines, BUILTIN, std::slice::from_ref(&record));
    project::write_text(&path, &(lines.join("\n") + "\n"))?;
    let missing = testing::builtin_missing(ctx, &project::read_text(&path)?)?;
    let next = if missing.is_empty() {
        "fix each open Important finding red->green and end its line with `fixed: <commit>` (or `wontfix: <reason>` when the user decides), then `sdlc test review`".to_owned()
    } else {
        format!("merge the remaining built-in reviews: {}", missing.join(", "))
    };
    Ok(verdict(json!({
        "ok": true,
        "skill": skill,
        "merged": merged,
        "duplicates": duplicates,
        "important": important,
        "nits": nits,
        "record": record,
        "next": next
    })))
}
