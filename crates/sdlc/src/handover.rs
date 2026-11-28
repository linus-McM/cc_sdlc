//! Session handover: `cli::main` writes sdlc/<slug>/HANDOVER.md at each stage boundary, before the checkpoint commit,
//! so a fresh session can pick the feature up from only this file and the artifact it names.

use crate::artifacts as a;
use crate::project::{self, Ctx, Res, Verdict, fail};
use crate::stages;
use std::path::{Path, PathBuf};

/// The boundaries that write a handover: every accept, the review, and a release record.
pub fn boundary(stage: &str, action: Option<&str>) -> bool {
    matches!((stage, action), ("plan" | "design" | "build", Some("accept")) | ("test", Some("review")) | ("deploy", Some("record")))
}

/// Read best-effort, when present.
const OPEN_ITEMS: &[(&str, &[&str])] = &[("spec.md", &["Concerns"]), ("review.md", &["Bugs", "Security", "Compliance"])];
/// Keeps the file under 25 lines.
const MAX_ITEMS: usize = 8;

pub fn enabled(ctx: &Ctx) -> Res<bool> {
    Ok(project::truthy(project::get(&project::config(ctx)?, &["checkpoint", "handover"])))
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

/// Overwrite the feature's HANDOVER.md from the verdict; its path relative to the root.
pub fn write(ctx: &Ctx, stage: &str, action: &str, verdict: &Verdict) -> Res<String> {
    let produced = PathBuf::from(verdict.get("path").and_then(|p| p.as_str()).unwrap_or(""));
    let feature = produced.parent().unwrap_or(&ctx.root).to_path_buf();
    let title = std::fs::read_to_string(feature.join("intent.md")).map_or_else(|_| stages::name(&feature), |t| a::title(&t));
    let next = verdict.get("next").and_then(|n| n.as_str()).filter(|n| !n.is_empty()).map_or_else(|| stages::next_command(stage).to_owned(), str::to_owned);
    let items = open_items(&feature);
    let items = if items.is_empty() { "- none".to_owned() } else { items.join("\n") };
    let date = project::today();
    let artifact = project::rel(ctx, &produced);
    let fields =
        [("title", title.as_str()), ("stage", stage), ("action", action), ("date", &date), ("artifact", &artifact), ("next", &next), ("items", &items)];
    let path = feature.join("HANDOVER.md");
    let text = a::render(&ctx.templates().join("handover.md"), &fields)?;
    std::fs::write(&path, text).or_else(|e| fail(format!("handover not written: {e}")))?;
    Ok(project::rel(ctx, &path))
}
