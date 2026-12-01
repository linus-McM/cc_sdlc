//! JSON text as Python's `json.dumps` writes it (`ensure_ascii`, `", "` and `": "` separators, or
//! `indent=2`), so the files the Python runtime wrote compare byte for byte. Printed verdicts use the same separators
//! without `ensure_ascii` (`dumps_utf8`): Claude reads them, nothing diffs them.

use serde::Serialize;
use serde_json::Value;
use serde_json::ser::{Formatter, Serializer};
use std::io::{self, Write};

struct Py {
    indent: Option<&'static [u8]>,
    ascii: bool,
    level: usize,
    has_value: bool,
}

impl Py {
    fn newline<W: ?Sized + Write>(&self, w: &mut W) -> io::Result<()> {
        if let Some(step) = self.indent {
            w.write_all(b"\n")?;
            for _ in 0..self.level {
                w.write_all(step)?;
            }
        }
        Ok(())
    }

    fn open<W: ?Sized + Write>(&mut self, w: &mut W, c: &[u8]) -> io::Result<()> {
        self.level += 1;
        self.has_value = false;
        w.write_all(c)
    }

    fn close<W: ?Sized + Write>(&mut self, w: &mut W, c: &[u8]) -> io::Result<()> {
        self.level -= 1;
        if self.has_value {
            self.newline(w)?;
        }
        w.write_all(c)
    }

    fn item<W: ?Sized + Write>(&self, w: &mut W, first: bool) -> io::Result<()> {
        if !first {
            w.write_all(if self.indent.is_some() { b"," } else { b", " })?;
        }
        self.newline(w)
    }
}

impl Formatter for Py {
    fn begin_array<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.open(w, b"[")
    }
    fn end_array<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.close(w, b"]")
    }
    fn begin_array_value<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.item(w, first)
    }
    fn end_array_value<W: ?Sized + Write>(&mut self, _: &mut W) -> io::Result<()> {
        self.has_value = true;
        Ok(())
    }
    fn begin_object<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.open(w, b"{")
    }
    fn end_object<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.close(w, b"}")
    }
    fn begin_object_key<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.item(w, first)
    }
    fn begin_object_value<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b": ")
    }
    fn end_object_value<W: ?Sized + Write>(&mut self, _: &mut W) -> io::Result<()> {
        self.has_value = true;
        Ok(())
    }
    fn write_string_fragment<W: ?Sized + Write>(&mut self, w: &mut W, fragment: &str) -> io::Result<()> {
        if !self.ascii {
            return w.write_all(fragment.as_bytes());
        }
        for ch in fragment.chars() {
            if ch.is_ascii() {
                w.write_all(&[ch as u8])?;
            } else {
                let mut units = [0u16; 2];
                for unit in ch.encode_utf16(&mut units) {
                    write!(w, "\\u{unit:04x}")?;
                }
            }
        }
        Ok(())
    }
}

fn render(value: &Value, indent: Option<&'static [u8]>, ascii: bool) -> String {
    let mut out = Vec::new();
    let mut ser = Serializer::with_formatter(&mut out, Py { indent, ascii, level: 0, has_value: false });
    value.serialize(&mut ser).expect("a JSON value always serializes");
    String::from_utf8(out).expect("serde_json writes UTF-8")
}

/// `json.dumps(value)`: one line.
pub fn dumps(value: &Value) -> String {
    render(value, None, true)
}

/// `json.dumps(value, ensure_ascii=False)`: one line, non-ASCII text as is (`—`, not `\u2014`).
pub fn dumps_utf8(value: &Value) -> String {
    render(value, None, false)
}

/// `json.dumps(value, indent=2)`.
pub fn dumps_pretty(value: &Value) -> String {
    render(value, Some(b"  "), true)
}

/// A TOML or JSON scalar as text the way TOML writes it: a string bare, `true`/`false`, numbers as written, null empty.
pub fn scalar_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Python's `repr(float)` for the values a verdict shows: `20.0`, `0.5`.
pub fn float(f: f64) -> String {
    if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e16 { format!("{f:.1}") } else { format!("{f}") }
}

/// A JSON number as Python prints it: an int as an int, a float as `repr`.
pub fn number(v: &Value) -> String {
    match v {
        Value::Number(n) if n.is_f64() => float(n.as_f64().unwrap_or(0.0)),
        Value::Number(n) => n.to_string(),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

/// Python's `repr(str)`.
pub fn repr(s: &str) -> String {
    if s.contains('\'') && !s.contains('"') {
        format!("\"{}\"", s.replace('\\', "\\\\"))
    } else {
        format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

/// Python's `repr(list_of_str)`.
pub fn repr_list<S: AsRef<str>>(items: &[S]) -> String {
    format!("[{}]", items.iter().map(|s| repr(s.as_ref())).collect::<Vec<_>>().join(", "))
}

/// Python's `repr()` of a JSON value: strings quoted, `True`/`False`/`None`, dicts as `{'k': v}`.
pub fn repr_value(v: &Value) -> String {
    match v {
        Value::String(s) => repr(s),
        Value::Array(items) => format!("[{}]", items.iter().map(repr_value).collect::<Vec<_>>().join(", ")),
        Value::Object(m) => format!("{{{}}}", m.iter().map(|(k, x)| format!("{}: {}", repr(k), repr_value(x))).collect::<Vec<_>>().join(", ")),
        other => str_of(other),
    }
}

/// Python's `str()` of a JSON value: a string bare, everything else as its `repr`.
pub fn str_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::Null => "None".into(),
        Value::Number(_) => number(v),
        other => repr_value(other),
    }
}
