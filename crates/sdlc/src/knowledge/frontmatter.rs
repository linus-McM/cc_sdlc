//! The YAML subset OKF frontmatter uses: scalars, flat lists, {k: v} maps and lists of maps.

use crate::pyjson::{self, str_of as text_of};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

pub(super) const FENCE: &str = "---";

pub(super) fn re(p: &str) -> Regex {
    Regex::new(p).expect("a valid pattern")
}

pub(super) static BAD: LazyLock<Regex> = LazyLock::new(|| re(r#"[:#\[\]{}",']|^\s|\s$|^[-?&*!|>%@`]"#));
pub(super) static NUMBERISH: LazyLock<Regex> = LazyLock::new(|| re(r"^[-+]?(\d[\d_]*\.?\d*([eE][-+]?\d+)?|\.\d+)$"));
pub(super) static INT: LazyLock<Regex> = LazyLock::new(|| re(r"^[-+]?\d+$"));
pub(super) static TYPE_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^type:\s*(.+)$"));

pub(super) fn scalar(v: &Value) -> String {
    match v {
        Value::Bool(b) => if *b { "true" } else { "false" }.into(),
        Value::Number(n) if !n.is_f64() => n.to_string(),
        _ => {
            let text = text_of(v);
            let plain = !text.is_empty() && !BAD.is_match(&text) && !NUMBERISH.is_match(&text) && !["true", "false", "null"].contains(&text.as_str());
            if plain { text } else { pyjson::dumps(&Value::String(text)) }
        }
    }
}

pub(super) fn flow(v: &Value) -> String {
    match v {
        Value::Object(m) => format!("{{ {} }}", m.iter().map(|(k, v)| format!("{k}: {}", scalar(v))).collect::<Vec<_>>().join(", ")),
        Value::Array(items) => format!("[{}]", items.iter().map(flow).collect::<Vec<_>>().join(", ")),
        other => scalar(other),
    }
}

pub fn dump_frontmatter(data: &Map<String, Value>) -> String {
    let mut lines = vec![FENCE.to_owned()];
    for (key, value) in data {
        match value {
            Value::Array(items) if !items.is_empty() && items.iter().all(Value::is_object) => {
                lines.push(format!("{key}:"));
                lines.extend(items.iter().map(|v| format!("  - {}", flow(v))));
            }
            _ => lines.push(format!("{key}: {}", flow(value))),
        }
    }
    lines.push(FENCE.to_owned());
    lines.join("\n") + "\n"
}

pub(super) struct Unparseable;

pub(super) fn read_scalar(text: &str) -> Result<Value, Unparseable> {
    let text = text.trim();
    if text.starts_with('"') {
        return serde_json::from_str(text).map_err(|_| Unparseable);
    }
    if text.len() >= 2 && text.starts_with('\'') && text.ends_with('\'') {
        return Ok(Value::String(text[1..text.len() - 1].to_owned()));
    }
    if text == "true" || text == "false" {
        return Ok(Value::Bool(text == "true"));
    }
    if INT.is_match(text) {
        if let Ok(n) = text.parse::<i64>() {
            return Ok(json!(n));
        }
    }
    Ok(Value::String(text.to_owned()))
}

/// Top-level comma split that respects quotes and nested brackets.
pub(super) fn split_flow(text: &str) -> Vec<String> {
    let (mut parts, mut depth, mut quote, mut start) = (vec![], 0i32, None, 0);
    for (i, ch) in text.char_indices() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch == '[' || ch == '{' {
            depth += 1;
        } else if ch == ']' || ch == '}' {
            depth -= 1;
        } else if ch == ',' && depth == 0 {
            parts.push(text[start..i].to_owned());
            start = i + 1;
        }
    }
    parts.push(text[start..].to_owned());
    parts.into_iter().map(|p| p.trim().to_owned()).filter(|p| !p.is_empty()).collect()
}

pub(super) fn read_flow(text: &str) -> Result<Value, Unparseable> {
    let text = text.trim();
    if text.starts_with('{') && text.ends_with('}') {
        let mut out = Map::new();
        for item in split_flow(&text[1..text.len() - 1]) {
            let (key, value) = item.split_once(':').ok_or(Unparseable)?;
            out.insert(key.trim().to_owned(), read_flow(value)?);
        }
        return Ok(Value::Object(out));
    }
    if text.starts_with('[') && text.ends_with(']') {
        return split_flow(&text[1..text.len() - 1]).iter().map(|i| read_flow(i)).collect::<Result<Vec<_>, _>>().map(Value::Array);
    }
    if text.starts_with('[') || text.starts_with('{') {
        return Err(Unparseable);
    }
    read_scalar(text)
}

pub(super) fn parse_lines(block: &str) -> Result<Map<String, Value>, Unparseable> {
    let mut out = Map::new();
    let mut key: Option<String> = None;
    for line in block.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if let (Some(rest), Some(k)) = (line.strip_prefix("  - "), key.as_ref()) {
            let item = read_flow(rest)?;
            match out.entry(k.clone()).or_insert_with(|| json!([])) {
                Value::Array(list) => list.push(item),
                _ => return Err(Unparseable),
            }
            continue;
        }
        let (name, value) = line.split_once(':').ok_or(Unparseable)?;
        if name.is_empty() || name != name.trim() {
            return Err(Unparseable);
        }
        key = Some(name.to_owned());
        out.insert(name.to_owned(), if value.trim().is_empty() { json!([]) } else { read_flow(value)? });
    }
    Ok(out)
}

/// The subset reader; on any line it cannot read, `_raw` holds the block and `type` survives if present.
pub fn parse_frontmatter(block: &str) -> Map<String, Value> {
    parse_lines(block).unwrap_or_else(|Unparseable| {
        let mut out = Map::new();
        out.insert("_raw".into(), block.into());
        if let Some(t) = TYPE_LINE.captures(block).and_then(|c| read_scalar(&c[1]).ok()) {
            out.insert("type".into(), t);
        }
        out
    })
}

pub fn split_document(text: &str) -> (Map<String, Value>, String) {
    let open = format!("{FENCE}\n");
    if !text.starts_with(&open) {
        return (Map::new(), text.to_owned());
    }
    let Some(end) = text[FENCE.len()..].find(&format!("\n{FENCE}\n")).map(|e| e + FENCE.len()) else { return (Map::new(), text.to_owned()) };
    let body = &text[end + FENCE.len() + 2..];
    (parse_frontmatter(&text[FENCE.len() + 1..end + 1]), body.strip_prefix('\n').unwrap_or(body).to_owned())
}
