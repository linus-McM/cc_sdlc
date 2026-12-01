//! Maintain-stage mechanics: deterministic control bands that close the loop back to Plan.

use crate::artifacts as a;
use crate::project::{self, Ctx, Res, fail, verdict};
use crate::{deploy, docs, pyjson, stages};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

const MIN_HISTORY: usize = 5;
/// Longest rule span; the baseline excludes these trailing points when history allows.
const SPAN: usize = 8;
pub const SIDES: &[(&str, &[f64])] = &[("both", &[1.0, -1.0]), ("high", &[1.0]), ("low", &[-1.0])];

/// A metric's band: the defaults (window 30, tiers log/diagnose/propose at 1, 2 and 3 sigma, both sides bad) with its
/// bands.toml entry laid over them.
pub fn band(entry: Option<&Value>) -> Map<String, Value> {
    let mut band = project::verdict(json!({"window": 30, "tiers": ["log", "diagnose", "propose"], "bad": "both"}));
    if let Some(Value::Object(custom)) = entry {
        band.extend(custom.clone());
    }
    band
}

fn sides(bad: &str) -> &'static [f64] {
    SIDES.iter().find(|(name, _)| *name == bad).map(|(_, s)| *s).unwrap_or_else(|| panic!("unknown band side {bad:?}"))
}

/// The spread a flat baseline gets: a baseline with no variance takes sigma = 5% of |mean| (1e-6 when the mean is 0), so a
/// small blip on a flat series is not automatically a 3-sigma breach while a real jump still is.
pub const FLAT_SIGMA: f64 = 0.05;

/// Western Electric rules on the trailing points against a rolling baseline.
///
/// 3: one point beyond 3σ. 2: two of three beyond 2σ, same side. 1: four of five beyond 1σ same side, or eight
/// consecutive on one side of the mean. 0: in control or too little history. Only the `bad` side of the mean counts.
pub fn tier(values: &[f64], window: usize, bad: &str) -> u8 {
    let signs = sides(bad);
    if values.len() <= MIN_HISTORY {
        return 0;
    }
    let head = if values.len() >= SPAN + MIN_HISTORY { &values[..values.len() - SPAN] } else { &values[..values.len() - 1] };
    let baseline = &head[head.len().saturating_sub(window)..];
    let mean = baseline.iter().sum::<f64>() / baseline.len() as f64;
    let mut std = (baseline.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / baseline.len() as f64).sqrt();
    if std == 0.0 {
        std = (mean.abs() * FLAT_SIGMA).max(1e-6);
    }
    let z: Vec<f64> = values[values.len().saturating_sub(SPAN)..].iter().map(|v| (v - mean) / std).collect();
    let beyond = |n: usize, k: usize, limit: f64| {
        let tail = &z[z.len().saturating_sub(n)..];
        tail.len() == n && signs.iter().any(|s| tail.iter().filter(|x| *x * s > limit).count() >= k)
    };
    if beyond(1, 1, 3.0) {
        3
    } else if beyond(3, 2, 2.0) {
        2
    } else if beyond(5, 4, 1.0) || beyond(SPAN, SPAN, 0.0) {
        1
    } else {
        0
    }
}

/// Per-metric bands from sdlc/bands.toml, validated at the config boundary.
pub fn bands(ctx: &Ctx) -> Res<Map<String, Value>> {
    let path = project::home(ctx).join("bands.toml");
    let metrics = match std::fs::read_to_string(&path) {
        Ok(text) => project::parse_toml(&text, "bands.toml")?.get("metrics").and_then(Value::as_object).cloned().unwrap_or_default(),
        Err(_) => Map::new(),
    };
    for (name, band) in &metrics {
        let bad = band.get("bad").and_then(Value::as_str).unwrap_or("both");
        if !SIDES.iter().any(|(s, _)| *s == bad) {
            let mut names: Vec<&str> = SIDES.iter().map(|(s, _)| *s).collect();
            names.sort_unstable();
            return fail(format!("bands.toml metrics.{name}.bad must be one of {}, not {}", pyjson::repr_list(&names), pyjson::repr(bad)));
        }
    }
    Ok(metrics)
}

/// Readings per metric, in the order each metric first appears; a row without a finite numeric value is skipped.
pub fn readings(ctx: &Ctx, metric: Option<&str>) -> Res<Vec<(String, Vec<f64>)>> {
    let path = ctx.root.join(project::s(&*project::config(ctx)?, &["maintain", "metrics"]));
    let mut out: Vec<(String, Vec<f64>)> = vec![];
    for row in project::read_jsonl(&path)? {
        let name = row["metric"].as_str().unwrap_or("").to_owned();
        if metric.is_some_and(|m| m != name) {
            continue;
        }
        let Some(value) = row["value"].as_f64().filter(|v| v.is_finite()) else { continue };
        match out.iter_mut().find(|(n, _)| *n == name) {
            Some((_, values)) => values.push(value),
            None => out.push((name, vec![value])),
        }
    }
    Ok(out)
}

/// What to do about one metric at its band action.
fn next_for(action: &str, metric: &str) -> String {
    match action {
        "propose" => format!("sdlc maintain propose {metric}"),
        "diagnose" => format!(
            "read-only diagnosis: run sdlc:diagnose with the verdict's workflow.args plus metric: {metric} (inline: lessons.md, recent deploys and CI, then a three-line SITREP); change nothing"
        ),
        "log" => "note it; change nothing".into(),
        _ => "nothing to do".into(),
    }
}

/// The released feature whose production deploy is the latest (by date, then slug); None when nothing reached production.
/// Best effort: a feature whose deploy.json cannot be read is passed over.
pub fn last_released(ctx: &Ctx) -> Res<Option<String>> {
    let mut best: Option<(String, String)> = None;
    for feature in project::features(ctx) {
        let Some(ts) = deploy::production(&feature).unwrap_or_default().iter().filter_map(|d| d["ts"].as_str().map(str::to_owned)).max() else { continue };
        if best.as_ref().is_none_or(|(t, _)| ts >= *t) {
            best = Some((ts, project::file_name(&feature)));
        }
    }
    Ok(best.map(|(_, slug)| slug))
}

pub fn watch(ctx: &Ctx, metric: Option<&str>) -> Res {
    let cfg = bands(ctx)?;
    let mut results = vec![];
    for (name, values) in readings(ctx, metric)? {
        let band = band(cfg.get(&name));
        let window = band["window"].as_u64().unwrap_or(30) as usize;
        let level = tier(&values, window, band["bad"].as_str().unwrap_or("both"));
        let action = if level == 0 { "none".to_owned() } else { band["tiers"][usize::from(level) - 1].as_str().unwrap_or("none").to_owned() };
        let next = next_for(&action, &name);
        results.push(json!({"metric": name, "tier": level, "action": action, "latest": values[values.len() - 1], "n": values.len(), "next": next}));
    }
    let breaches: Vec<&Value> = results.iter().filter(|r| r["action"] == "propose").map(|r| &r["metric"]).collect();
    let mut out = verdict(json!({"ok": true, "metrics": results, "breaches": breaches}));
    if let Some(slug) = last_released(ctx)? {
        out.insert("slug".into(), slug.into());
    }
    let document = project::attempt(|| docs::check(ctx, &project::home(ctx), "maintain"));
    if document["ok"] != true {
        out.insert("docs".into(), document["reason"].clone());
    }
    Ok(out)
}

/// `propose` without a metric takes the first metric at the propose tier.
pub fn propose(ctx: &Ctx, metric: Option<&str>) -> Res {
    let found = watch(ctx, metric)?;
    let all = found["metrics"].as_array().cloned().unwrap_or_default();
    let picked = match metric {
        Some(_) => all.first().cloned(),
        None => all.iter().find(|r| r["action"] == "propose").or(all.first()).cloned(),
    };
    let Some(rep) = picked else {
        return fail(match metric {
            Some(m) => format!("no readings for metric {}", pyjson::repr(m)),
            None => "no readings in the metrics file; feed it with `sdlc maintain ingest <metric> --value <number>`".to_owned(),
        });
    };
    let name = rep["metric"].as_str().unwrap_or("").to_owned();
    if rep["action"] != "propose" {
        return fail(format!("{name} is at tier {} ({}); propose needs the propose tier", rep["tier"], rep["action"].as_str().unwrap_or("")));
    }
    let mut created = stages::new(stages::Stage::Plan, ctx, Some(&incident_title(ctx, &name)), None)?;
    let path = PathBuf::from(created["path"].as_str().unwrap_or(""));
    let evidence = format!("Control band breach: {name} at tier {}, latest={} over n={} readings.", rep["tier"], pyjson::number(&rep["latest"]), rep["n"]);
    project::write_text(&path, &a::set_section(&project::read_text(&path)?, "Problem", &evidence))?;
    created.insert("next".into(), "/sdlc:plan".into());
    Ok(created)
}

/// `Incident: <metric> breach <date>`, numbered `#2`, `#3`, ... when that day already has an incident for the metric.
fn incident_title(ctx: &Ctx, metric: &str) -> String {
    let base = format!("Incident: {metric} breach {}", project::today());
    let home = project::home(ctx);
    (1..).map(|n| if n == 1 { base.clone() } else { format!("{base} #{n}") }).find(|title| !home.join(a::slugify(title)).exists()).expect("an unused title")
}

pub fn ingest(ctx: &Ctx, metric: Option<&str>, value: Option<f64>) -> Res {
    let Some(metric) = metric.filter(|m| !m.trim().is_empty()) else {
        return fail("maintain ingest needs a metric name: `sdlc maintain ingest <metric> --value <number>`");
    };
    let Some(value) = value.filter(|v| v.is_finite()) else {
        return fail(format!("maintain ingest needs a finite --value for {metric}"));
    };
    let path = ctx.root.join(project::s(&*project::config(ctx)?, &["maintain", "metrics"]));
    project::append_jsonl(&path, &json!({"metric": metric, "value": value, "ts": project::today()}))?;
    Ok(verdict(json!({"ok": true, "metric": metric, "value": value})))
}

pub fn lesson(ctx: &Ctx, text: &str) -> Res {
    let path = project::home(ctx).join("lessons.md");
    let mut body = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| "# Lessons\nAppend-only incident log: root cause, fix, gotchas. Read first when diagnosing.\n\n".into());
    body.push_str(&format!("- {}: {text}\n", project::today()));
    project::write_text(&path, &body)?;
    Ok(verdict(json!({"ok": true, "path": path})))
}
