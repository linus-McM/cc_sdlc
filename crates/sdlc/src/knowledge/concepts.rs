//! The concept builders: modules and hubs from the graph, features from the artifacts, lessons and bands from the home.

use super::*;
use crate::artifacts as a;
use crate::project::{self, Ctx, Res, verdict};
use crate::pyjson::str_of as text_of;
use crate::{deploy, docs, maintain, pyjson, testing};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub(super) fn re(p: &str) -> Regex {
    Regex::new(p).expect("a valid pattern")
}

/// The recommended keys, written first.
pub(super) const HEAD_KEYS: &[&str] = &["type", "title", "description", "resource", "tags"];
pub(super) static LESSON_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^- (\d{4}-\d{2}-\d{2}): (.+)$"));
pub(super) static SENTENCE: LazyLock<Regex> = LazyLock::new(|| re(r"[;.]\s|\s—\s"));

/// One generated concept: its bundle path, frontmatter, the source files it describes and its body.
#[derive(Debug, Clone)]
pub struct Concept {
    pub path: String,
    pub front: Map<String, Value>,
    pub sources: Vec<String>,
    pub body: String,
}

impl Concept {
    #[allow(clippy::too_many_arguments)]
    fn new(
        path: String,
        kind: &str,
        title: &str,
        description: &str,
        resource: &str,
        tags: &[&str],
        sources: Vec<String>,
        body: &str,
        extra: Map<String, Value>,
    ) -> Self {
        let mut front = verdict(
            json!({"type": kind, "title": title.trim_end(), "description": description.chars().take(200).collect::<String>().trim_end(), "resource": resource, "tags": tags}),
        );
        front.extend(extra);
        let body = body.trim_end_matches('\n').lines().map(str::trim_end).collect::<Vec<_>>().join("\n") + "\n";
        Self { path, front, sources, body }
    }

    /// A concept with only a title and description, for index tests.
    pub fn bare(path: &str, title: &str, description: &str) -> Self {
        Self { path: path.into(), front: verdict(json!({"title": title, "description": description})), sources: vec![], body: String::new() }
    }

    pub(super) fn title(&self) -> String {
        text_of(&self.front["title"])
    }

    pub(super) fn link(&self) -> String {
        format!("[{}](/{})", self.title(), self.path)
    }
}

pub fn plugin_version(ctx: &Ctx) -> String {
    let data = project::read_json(&ctx.plugin_root().join(".claude-plugin").join("plugin.json"), json!({})).unwrap_or_default();
    data.get("version").map_or_else(|| "0".to_owned(), text_of)
}

pub(super) fn load_graph(ctx: &Ctx) -> Res<Value> {
    project::read_json(&graph_path(ctx), json!({"nodes": [], "links": []}))
}

pub(super) fn nodes(g: &Value) -> &[Value] {
    g["nodes"].as_array().map_or(&[], Vec::as_slice)
}

pub(super) fn links(g: &Value) -> &[Value] {
    g["links"].as_array().map_or(&[], Vec::as_slice)
}

/// Only code nodes make Module concepts and hubs.
pub(super) fn is_code(node: &Value) -> bool {
    match node.get("file_type") {
        Some(t) => t == "code",
        None => node.get("_origin") == Some(&json!("ast")),
    }
}

pub(super) struct Community {
    pub(super) cid: i64,
    pub(super) name: String,
    pub(super) slug: String,
    pub(super) files: Vec<String>,
    pub(super) nodes: Vec<Value>,
}

/// Code communities big enough for a Module concept, with a stable slug each.
pub(super) fn communities(g: &Value, conf: &Value) -> Vec<Community> {
    let mut groups: BTreeMap<i64, Vec<Value>> = BTreeMap::new();
    let mut labels: HashMap<i64, String> = HashMap::new();
    for node in nodes(g) {
        let (Some(cid), Some(_)) = (node.get("community").and_then(Value::as_i64), node.get("source_file").and_then(Value::as_str)) else { continue };
        groups.entry(cid).or_default().push(node.clone());
        if let Some(name) = node.get("community_name").and_then(Value::as_str).filter(|n| !n.is_empty()) {
            labels.entry(cid).or_insert_with(|| name.to_owned());
        }
    }
    let min = conf_i64(conf, "min_community_nodes");
    let mut out = vec![];
    let mut taken = BTreeSet::new();
    for (cid, members) in groups {
        if (members.iter().filter(|n| is_code(n)).count() as i64) < min {
            continue;
        }
        let name = labels.get(&cid).cloned().unwrap_or_else(|| format!("Community {cid}"));
        let base = Some(a::slugify(&name)).filter(|s| !s.is_empty()).unwrap_or_else(|| format!("community-{cid}"));
        let slug = if taken.contains(&base) { format!("{base}-{cid}") } else { base };
        taken.insert(slug.clone());
        let files: BTreeSet<String> = members.iter().filter_map(|n| n["source_file"].as_str().map(str::to_owned)).collect();
        out.push(Community { cid, name, slug, files: files.into_iter().collect(), nodes: members });
    }
    out
}

/// The most connected code nodes by degree.
pub(super) fn god_nodes(g: &Value, top: usize) -> Vec<(String, String, i64)> {
    let mut degree: HashMap<String, i64> = HashMap::new();
    for edge in links(g) {
        for end in ["source", "target"] {
            *degree.entry(text_of(&edge[end])).or_default() += 1;
        }
    }
    let code: HashMap<String, String> =
        nodes(g).iter().filter(|n| is_code(n)).map(|n| (text_of(&n["id"]), n.get("label").map_or_else(|| text_of(&n["id"]), text_of))).collect();
    let mut ranked: Vec<(i64, String)> = degree.into_iter().filter(|(i, d)| *d > 1 && code.contains_key(i)).map(|(i, d)| (d, i)).collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    ranked.into_iter().take(top).map(|(d, i)| (code[&i].clone(), i, d)).collect()
}

pub(super) fn section(heading: &str, lines: &[String], empty: &str) -> String {
    format!("# {heading}\n{}\n\n", if lines.is_empty() { format!("- {empty}") } else { lines.join("\n") })
}

/// `front` with the recommended keys first, then `overrides` in order, then everything else.
pub(super) fn head_first(front: &Map<String, Value>, overrides: Vec<(&str, Value)>) -> Map<String, Value> {
    let mut out = Map::new();
    for k in HEAD_KEYS {
        if let Some(v) = front.get(*k) {
            out.insert((*k).into(), v.clone());
        }
    }
    for (k, v) in &overrides {
        out.insert((*k).into(), v.clone());
    }
    for (k, v) in front {
        if !HEAD_KEYS.contains(&k.as_str()) && !overrides.iter().any(|(o, _)| o == k) {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

/// `file:location`, or the file alone for a file-level node whose location is null.
pub(super) fn location(file: &str, node: &Value) -> String {
    match node.get("source_location") {
        Some(v) if project::truthy(Some(v)) => format!("{file}:{}", text_of(v)),
        _ => file.to_owned(),
    }
}

pub(super) fn common_path(files: &[String]) -> String {
    if files.len() == 1 {
        return Path::new(&files[0]).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    }
    let split: Vec<Vec<&str>> = files.iter().map(|f| f.split('/').collect()).collect();
    let mut common = split[0].clone();
    for parts in &split[1..] {
        let n = common.iter().zip(parts).take_while(|(a, b)| a == b).count();
        common.truncate(n);
    }
    common.join("/")
}

pub(super) type Plans = Vec<(PathBuf, BTreeSet<String>)>;

pub(super) fn module_concepts(g: &Value, comms: &[Community], plans: &Plans, titles: &HashMap<PathBuf, String>) -> (Vec<Concept>, HashMap<String, String>) {
    let by_node: HashMap<String, usize> = comms.iter().enumerate().flat_map(|(i, c)| c.nodes.iter().map(move |n| (text_of(&n["id"]), i))).collect();
    let module_link: Vec<String> = comms.iter().map(|c| format!("[{}](/modules/{}.md)", c.name, c.slug)).collect();
    let mut edges: Vec<(BTreeSet<usize>, BTreeSet<usize>)> = vec![(BTreeSet::new(), BTreeSet::new()); comms.len()];
    for edge in links(g) {
        if let (Some(&s), Some(&d)) = (by_node.get(&text_of(&edge["source"])), by_node.get(&text_of(&edge["target"]))) {
            if s != d {
                let extracted = edge.get("confidence").is_none_or(|c| c == "EXTRACTED");
                if extracted {
                    edges[s].0.insert(d)
                } else {
                    edges[s].1.insert(d)
                };
            }
        }
    }
    let sorted_links = |set: &BTreeSet<usize>| {
        let mut slugs: Vec<(String, String)> = set.iter().map(|i| (comms[*i].slug.clone(), module_link[*i].clone())).collect();
        slugs.sort();
        slugs.into_iter().map(|(_, l)| format!("- {l}")).collect::<Vec<_>>()
    };
    let mut out = vec![];
    for (i, c) in comms.iter().enumerate() {
        let mut symbols = c.nodes.clone();
        symbols.sort_by_key(|n| (text_of(&n["source_file"]), n.get("source_location").filter(|v| project::truthy(Some(v))).map_or_else(String::new, text_of)));
        let files: BTreeSet<&String> = c.files.iter().collect();
        let backlinks: Vec<String> = plans
            .iter()
            .filter(|(_, f)| f.iter().any(|x| files.contains(x)))
            .map(|(d, _)| format!("- [{}](/features/{}.md)", titles[d], crate::stages::name(d)))
            .collect();
        let body = section("Files", &c.files.iter().map(|f| format!("- `{f}`")).collect::<Vec<_>>(), "none")
            + &section(
                "Symbols",
                &symbols.iter().map(|n| format!("- {} ({})", text_of(&n["label"]), location(&text_of(&n["source_file"]), n))).collect::<Vec<_>>(),
                "none",
            )
            + &section("Depends on", &sorted_links(&edges[i].0), "no EXTRACTED edges to other modules")
            + &section("Inferred", &sorted_links(&edges[i].1), "no INFERRED edges; treat any that appear as hints")
            + &section("Features", &backlinks, "no feature plan names these files");
        out.push(Concept::new(
            format!("modules/{}.md", c.slug),
            "Module",
            &c.name,
            &format!("Code community {}: {}", c.cid, c.files.join(", ")),
            &common_path(&c.files),
            &["module", "graph"],
            c.files.clone(),
            &body,
            Map::new(),
        ));
    }
    let mut module_of = HashMap::new();
    for (c, concept) in comms.iter().zip(&out) {
        for f in &c.files {
            module_of.insert(f.clone(), concept.link());
        }
    }
    (out, module_of)
}

pub(super) fn review_counts(feature: &Path) -> String {
    match std::fs::read_to_string(feature.join("review.md")) {
        Ok(text) => format!("Important: {}, Nit: {}", testing::count(&text, "Important"), testing::count(&text, "Nit")),
        Err(_) => "no review yet".into(),
    }
}

pub(super) fn feature_status(feature: &Path) -> Res<Vec<String>> {
    let mut lines = vec![];
    for name in ["intent.md", "spec.md", "plan.md"] {
        lines.push(format!("- {name}: {}", crate::stages::artifact_state(feature, name)));
    }
    let passed = testing::report(feature)?.is_some_and(|r| project::truthy(r.get("passed")));
    lines.push(format!("- test-report: {}", if passed { "passed" } else { "missing or failed" }));
    let envs: BTreeSet<String> = deploy::state(feature)?["deployments"].as_array().into_iter().flatten().map(|d| text_of(&d["env"])).collect();
    lines.push(format!("- deployed: {}", if envs.is_empty() { "nowhere".into() } else { envs.into_iter().collect::<Vec<_>>().join(", ") }));
    Ok(lines)
}

pub(super) fn feature_concepts(ctx: &Ctx, plans: &Plans, titles: &HashMap<PathBuf, String>, module_of: &HashMap<String, String>) -> Res<Vec<Concept>> {
    let mut out = vec![];
    for (d, files) in plans {
        let intent = project::read_text(&d.join("intent.md"))?;
        let spec = std::fs::read_to_string(d.join("spec.md")).unwrap_or_default();
        let get = |h: &str| a::section(&intent, h).unwrap_or_default();
        let file_lines: Vec<String> =
            files.iter().map(|f| format!("- `{f}`{}", module_of.get(f).map_or_else(String::new, |link| format!(" in {link}")))).collect();
        let rel = project::rel(ctx, d);
        let sources: Vec<String> =
            ["intent.md", "spec.md", "plan.md", "review.md"].iter().filter(|n| d.join(n).exists()).map(|n| format!("{rel}/{n}")).collect();
        let status = a::status(&intent).unwrap_or_else(|| "draft".into());
        let requirements = if spec.is_empty() { vec![] } else { vec![a::section(&spec, "Requirements").unwrap_or_default()] };
        let body = section("Problem", &[get("Problem")], "none")
            + &section("Outcome", &[get("Proposed outcome")], "none")
            + &section("Requirements", &requirements, "spec.md not written yet")
            + &section("Files", &file_lines, "plan.md not written yet")
            + &section("Review", &[format!("- {}", review_counts(d))], "none")
            + &section("Status", &feature_status(d)?, "none")
            + &section("Documents", &docs::documents(ctx, d)?, "none");
        let title = &titles[d];
        let first = a::first_line(&get("Problem"));
        out.push(Concept::new(
            format!("features/{}.md", crate::stages::name(d)),
            "Feature",
            title,
            if first.is_empty() { title } else { &first },
            &rel,
            &["feature", &status],
            sources,
            &body,
            Map::new(),
        ));
    }
    Ok(out)
}

pub(super) fn hub_concepts(g: &Value, comms: &[Community], conf: &Value) -> Vec<Concept> {
    let all: HashMap<String, &Value> = nodes(g).iter().map(|n| (text_of(&n["id"]), n)).collect();
    let by_node: HashMap<String, &Community> = comms.iter().flat_map(|c| c.nodes.iter().map(move |n| (text_of(&n["id"]), c))).collect();
    let mut out = vec![];
    let mut taken: BTreeSet<String> = BTreeSet::new();
    let top = usize::try_from(conf_i64(conf, "god_nodes")).unwrap_or(0);
    for (label, id, degree) in god_nodes(g, top) {
        let empty = json!({});
        let node = all.get(&id).copied().unwrap_or(&empty);
        let base = Some(a::slugify(&label)).filter(|s| !s.is_empty()).unwrap_or_else(|| "hub".into());
        let slug = if taken.contains(&base) { format!("{base}-{}", taken.len()) } else { base };
        taken.insert(slug.clone());
        let module = by_node.get(&id);
        let src = node.get("source_file").map_or_else(String::new, text_of);
        let resource = if src.is_empty() { GRAPH_JSON.to_owned() } else { src.clone() };
        let body = section("Where", &[if src.is_empty() { "- not in the current graph".into() } else { format!("- `{}`", location(&src, node)) }], "none")
            + &section(
                "Module",
                &module.map(|m| vec![format!("- [{}](/modules/{}.md)", m.name, m.slug)]).unwrap_or_default(),
                "no module concept covers this node",
            )
            + &section("Why it matters", &[format!("- degree {degree}: many modules reach this symbol; changes here have a wide blast radius")], "none");
        let description = format!("God node with degree {degree}{}", if src.is_empty() { String::new() } else { format!(" in {src}") });
        out.push(Concept::new(format!("hubs/{slug}.md"), "Hub", &label, &description, &resource, &["hub", "graph"], vec![resource.clone()], &body, Map::new()));
    }
    out
}

pub(super) fn first_sentence(text: &str) -> String {
    SENTENCE.split(text).next().unwrap_or(text).to_owned()
}

pub(super) fn lesson_concepts(ctx: &Ctx) -> Res<Vec<Concept>> {
    let path = project::home(ctx).join("lessons.md");
    let Ok(text) = std::fs::read_to_string(&path) else { return Ok(vec![]) };
    let mut rows: Vec<(String, usize, String)> = vec![];
    let mut per_day: HashMap<String, usize> = HashMap::new();
    for c in LESSON_LINE.captures_iter(&text) {
        let n = per_day.entry(c[1].to_owned()).or_default();
        *n += 1;
        rows.push((c[1].to_owned(), *n, c[2].trim().to_owned()));
    }
    let rel = project::rel(ctx, &path);
    let firsts: Vec<String> = rows.iter().map(|(_, _, t)| first_sentence(t)).collect();
    let repo_name = project::file_name(&ctx.root);
    let mut out = vec![];
    for (i, (date, n, text)) in rows.iter().enumerate() {
        let older: Vec<usize> = (0..i).filter(|j| firsts[*j].chars().count() >= 20 && text.contains(&firsts[*j])).collect();
        let mut extra = Map::new();
        if let Some(j) = older.last() {
            extra.insert("supersedes".into(), format!("/lessons/{}-{}.md", rows[*j].0, rows[*j].1).into());
        }
        let body = section("Lesson", &[format!("- {date}: {text}")], "none")
            + &section("Scope", &[format!("- repository `{repo_name}`; recorded by the maintain stage")], "none");
        let title: String = firsts[i].chars().take(80).collect();
        out.push(Concept::new(format!("lessons/{date}-{n}.md"), "Lesson", &title, text, &rel, &["lesson", date], vec![rel.clone()], &body, extra));
    }
    Ok(out)
}

pub(super) fn band_concepts(ctx: &Ctx) -> Res<Vec<Concept>> {
    let readings = maintain::readings(ctx, None)?;
    let rel = project::rel(ctx, &project::home(ctx).join("bands.toml"));
    let mut out = vec![];
    for (metric, band) in maintain::bands(ctx)? {
        let merged = maintain::band(Some(&band));
        let window = pyjson::number(&merged["window"]);
        let bad = text_of(&merged["bad"]);
        let tiers: Vec<String> = merged["tiers"].as_array().into_iter().flatten().map(text_of).collect();
        let latest: Vec<String> =
            readings.iter().find(|(n, _)| *n == metric).and_then(|(_, v)| v.last()).map(|v| vec![format!("- {}", pyjson::float(*v))]).unwrap_or_default();
        let body = section("Band", &[format!("- window: {window}"), format!("- tiers: {}", tiers.join(", ")), format!("- bad side: {bad}")], "none")
            + &section("Latest reading", &latest, "no readings yet");
        out.push(Concept::new(
            format!("bands/{}.md", a::slugify(&metric)),
            "Control Band",
            &metric,
            &format!("Western Electric band on {metric}; bad side {bad}, window {window}"),
            &rel,
            &["band", "maintain"],
            vec![rel.clone()],
            &body,
            Map::new(),
        ));
    }
    Ok(out)
}
