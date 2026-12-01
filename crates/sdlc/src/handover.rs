//! Session handover: `cli::main` writes sdlc/<slug>/HANDOVER.md at each stage boundary, before the checkpoint commit,
//! so a fresh session can pick the feature up from only this file and the artifact it names.

use crate::artifacts as a;
use crate::project::{self, Ctx, Res, Verdict, fail};
use crate::{build, stages};
use std::path::{Path, PathBuf};

/// The boundaries that write a handover: every accept, the review, and a release record (`cli::COMMANDS` marks them).
pub fn boundary(stage: &str, action: Option<&str>) -> bool {
    crate::cli::boundary(stage, action).is_some() && crate::cli::command(stage, action).is_some_and(|c| c.handover)
}

/// Read best-effort, when present.
const OPEN_ITEMS: &[(&str, &[&str])] = &[("spec.md", &["Concerns"]), ("review.md", &["Bugs", "Security", "Compliance"])];
/// Keeps the file under 25 lines.
const MAX_ITEMS: usize = 8;

pub fn enabled(ctx: &Ctx) -> Res<bool> {
    Ok(project::truthy(project::get(&*project::config(ctx)?, &["checkpoint", "handover"])))
}

/// Filled, non-"none" lines from spec.md Concerns and the review.md findings sections.
pub fn open_items(feature: &Path) -> Vec<String> {
    let mut items = vec![];
    for (name, headings) in OPEN_ITEMS {
        let Ok(text) = std::fs::read_to_string(feature.join(name)) else { continue };
        let found = a::sections(&text);
        for heading in *headings {
            let body = found.iter().find(|(h, _)| h == heading).map_or("", |(_, b)| b.as_str());
            for line in body.lines() {
                let text = a::strip_bullet(line.trim());
                let text = text.trim();
                if !text.is_empty() && !a::placeholder(text) && text.trim_matches(['"', '.']).to_lowercase() != "none" {
                    items.push(if *name == "review.md" { format!("- {heading}: {text}") } else { format!("- {text}") });
                }
            }
        }
    }
    items.truncate(MAX_ITEMS);
    items
}

/// Overwrite the feature's HANDOVER.md from a boundary's verdict; its path relative to the root.
pub fn write(ctx: &Ctx, stage: &str, action: &str, verdict: &Verdict) -> Res<String> {
    let produced = PathBuf::from(verdict.get("path").and_then(|p| p.as_str()).unwrap_or(""));
    let feature = produced.parent().unwrap_or(&ctx.root).to_path_buf();
    let next = verdict.get("next").and_then(|n| n.as_str()).filter(|n| !n.is_empty()).map_or_else(|| stages::next_command(stage), |n| Ok(n.to_owned()))?;
    write_for(ctx, &feature, stage, action, &produced, &next)
}

/// The agent-owned `## Notes` section of an earlier HANDOVER.md, verbatim from its heading to the next `## ` or the end.
pub fn notes(text: &str) -> Option<&str> {
    let start = if text.starts_with("## Notes") { 0 } else { text.find("\n## Notes")? + 1 };
    let heading_end = text[start..].find('\n').map_or(text.len(), |i| start + i + 1);
    if text[start..heading_end].trim_end() != "## Notes" {
        return None;
    }
    let end = text[heading_end..].find("\n## ").map_or(text.len(), |i| heading_end + i + 1);
    Some(&text[start..end])
}

/// Overwrite the feature's HANDOVER.md atomically: the generated summary, a `## Progress` block once plan.md has steps,
/// and the earlier file's `## Notes` section kept verbatim.
pub fn write_for(ctx: &Ctx, feature: &Path, stage: &str, action: &str, produced: &Path, next: &str) -> Res<String> {
    let title = std::fs::read_to_string(feature.join("intent.md")).map_or_else(|_| project::file_name(feature), |t| a::title(&t));
    let items = open_items(feature);
    let items = if items.is_empty() { "- none".to_owned() } else { items.join("\n") };
    let progress = build::progress(feature)?.map_or_else(String::new, |p| p + "\n");
    let date = project::today();
    let artifact = project::rel(ctx, produced);
    let fields = [
        ("title", title.as_str()),
        ("stage", stage),
        ("action", action),
        ("date", &date),
        ("artifact", &artifact),
        ("next", next),
        ("progress", &progress),
        ("items", &items),
    ];
    let path = feature.join("HANDOVER.md");
    let mut text = a::render(&ctx.templates().join("handover.md"), &fields)?;
    if let Some(kept) = std::fs::read_to_string(&path).ok().as_deref().and_then(notes) {
        text = format!("{}\n\n{kept}", text.trim_end());
    }
    project::write_whole(&path, &text)
        .or_else(|b| fail(format!("handover not written: {}", b.verdict.get("reason").and_then(|r| r.as_str()).unwrap_or(""))))?;
    Ok(project::rel(ctx, &path))
}
