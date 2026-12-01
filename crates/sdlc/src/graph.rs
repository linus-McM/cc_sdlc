//! The code graph behind the knowledge bundle and the context packs: definitions as nodes, calls and imports
//! as links, communities over the file graph. Written as .sdlc/graph.json (node-link JSON), a directory that ignores
//! itself; the bundle and the packs read it, Claude asks Gortex.

use crate::project::{self, Ctx, Res, Verdict, verdict};
use crate::pyjson;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::LazyLock;
use tree_sitter::{Language, Node, Parser};

/// sdlc's own generated data: never committed, indexed or searched.
pub const OUT_DIR: &str = ".sdlc";
pub const GRAPH_JSON: &str = ".sdlc/graph.json";
/// Where plugin versions before 1.1 wrote the graph and the packs.
const LEGACY_DIR: &str = "graphify-out";
const MAX_BYTES: u64 = 1 << 20;
const ROUNDS: usize = 50;

fn language(path: &str) -> Option<Language> {
    let ext = Path::new(path).extension()?.to_str()?;
    Some(match ext {
        "py" => tree_sitter_python::LANGUAGE.into(),
        "rs" => tree_sitter_rust::LANGUAGE.into(),
        "js" | "mjs" | "cjs" | "jsx" => tree_sitter_javascript::LANGUAGE.into(),
        "ts" | "mts" | "cts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX.into(),
        "go" => tree_sitter_go::LANGUAGE.into(),
        _ => return None,
    })
}

/// Files the graph covers: the languages it parses.
pub fn is_code(path: &str) -> bool {
    language(path).is_some()
}

fn ident(text: &str) -> String {
    let mut out: String = text.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
    while out.contains("__") {
        out = out.replace("__", "_");
    }
    out.trim_matches('_').to_owned()
}

fn file_id(path: &str) -> String {
    let stem = Path::new(path).with_extension("");
    ident(&stem.to_string_lossy())
}

#[derive(Debug)]
enum Import {
    Python { module: String, level: usize, names: Vec<String> },
    Relative(String),
    RustMod(String),
    RustUse(Vec<String>),
    Go(String),
}

#[derive(Debug)]
struct Def {
    id: String,
    name: String,
    label: String,
    line: usize,
}

#[derive(Debug, Default)]
struct Facts {
    defs: Vec<Def>,
    calls: Vec<(Option<usize>, String)>,
    imports: Vec<Import>,
}

fn text<'a>(node: Node, src: &'a str) -> &'a str {
    node.utf8_text(src.as_bytes()).unwrap_or("")
}

fn field<'a>(node: Node, name: &str, src: &'a str) -> Option<&'a str> {
    node.child_by_field_name(name).map(|n| text(n, src))
}

fn unquote(s: &str) -> String {
    s.trim_matches(|c| c == '"' || c == '\'' || c == '`').to_owned()
}

/// The name a call expression's callee ends in: `f`, `obj.f`, `a::f`, `f::<T>`.
fn callee(node: Node, src: &str) -> Option<String> {
    match node.kind() {
        "identifier" | "field_identifier" | "property_identifier" => Some(text(node, src).to_owned()),
        "attribute" => node.child_by_field_name("attribute").and_then(|n| callee(n, src)),
        "member_expression" => node.child_by_field_name("property").and_then(|n| callee(n, src)),
        "selector_expression" => node.child_by_field_name("field").and_then(|n| callee(n, src)),
        "field_expression" => node.child_by_field_name("field").and_then(|n| callee(n, src)),
        "scoped_identifier" => node.child_by_field_name("name").and_then(|n| callee(n, src)),
        "generic_function" => node.child_by_field_name("function").and_then(|n| callee(n, src)),
        _ => None,
    }
}

struct Walker<'a> {
    src: &'a str,
    file: String,
    facts: Facts,
    taken: BTreeSet<String>,
}

impl Walker<'_> {
    fn def(&mut self, node: Node, name: &str, callable: bool) -> usize {
        let base = format!("{}_{}", file_id(&self.file), ident(name));
        let line = node.start_position().row + 1;
        let id = if self.taken.contains(&base) { format!("{base}_l{line}") } else { base };
        self.taken.insert(id.clone());
        let label = if callable { format!("{name}()") } else { name.to_owned() };
        self.facts.defs.push(Def { id, name: name.to_owned(), label, line });
        self.facts.defs.len() - 1
    }

    fn walk(&mut self, node: Node, scope: Option<usize>) {
        let src = self.src;
        let mut inner = scope;
        match node.kind() {
            "function_definition"
            | "function_item"
            | "function_declaration"
            | "generator_function_declaration"
            | "method_declaration"
            | "method_definition" => {
                if let Some(name) = field(node, "name", src) {
                    inner = Some(self.def(node, name, true));
                }
            }
            "class_definition" | "class_declaration" | "struct_item" | "enum_item" | "trait_item" | "type_spec" | "interface_declaration" => {
                if let Some(name) = field(node, "name", src) {
                    self.def(node, name, false);
                }
            }
            "variable_declarator" => {
                let value = node.child_by_field_name("value").map(|v| v.kind());
                if matches!(value, Some("arrow_function" | "function_expression" | "function")) {
                    if let Some(name) = field(node, "name", src) {
                        inner = Some(self.def(node, name, true));
                    }
                }
            }
            "call" | "call_expression" => {
                if let Some(function) = node.child_by_field_name("function") {
                    match callee(function, src) {
                        Some(name) if name == "require" => {
                            if let Some(arg) = node.child_by_field_name("arguments").and_then(|a| a.named_child(0)) {
                                self.facts.imports.push(Import::Relative(unquote(text(arg, src))));
                            }
                        }
                        Some(name) => self.facts.calls.push((scope, name)),
                        None => {}
                    }
                }
            }
            "import_from_statement" => {
                let (mut module, mut level) = (String::new(), 0);
                if let Some(m) = node.child_by_field_name("module_name") {
                    let t = text(m, src);
                    level = t.chars().take_while(|c| *c == '.').count();
                    module = t[level..].to_owned();
                }
                let names = (0..node.named_child_count())
                    .filter_map(|i| node.named_child(i as u32))
                    .filter(|c| node.child_by_field_name("module_name").is_none_or(|m| m.id() != c.id()))
                    .map(|c| text(c, src).split(" as ").next().unwrap_or("").trim().to_owned())
                    .filter(|n| !n.is_empty())
                    .collect();
                self.facts.imports.push(Import::Python { module, level, names });
            }
            "import_statement" if self.file.ends_with(".py") => {
                for i in 0..node.named_child_count() {
                    if let Some(c) = node.named_child(i as u32) {
                        let module = text(c, src).split(" as ").next().unwrap_or("").trim().to_owned();
                        self.facts.imports.push(Import::Python { module, level: 0, names: vec![] });
                    }
                }
            }
            "import_statement" => {
                if let Some(source) = field(node, "source", src) {
                    self.facts.imports.push(Import::Relative(unquote(source)));
                }
            }
            "mod_item" if node.child_by_field_name("body").is_none() => {
                if let Some(name) = field(node, "name", src) {
                    self.facts.imports.push(Import::RustMod(name.to_owned()));
                }
            }
            "use_declaration" => {
                if let Some(arg) = field(node, "argument", src) {
                    let head = arg.split('{').next().unwrap_or("");
                    let segs: Vec<String> =
                        head.split("::").map(|s| s.split(" as ").next().unwrap_or("").trim().to_owned()).filter(|s| !s.is_empty()).collect();
                    self.facts.imports.push(Import::RustUse(segs));
                }
                return;
            }
            "import_spec" => {
                if let Some(path) = field(node, "path", src) {
                    self.facts.imports.push(Import::Go(unquote(path)));
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            self.walk(child, inner);
        }
    }
}

fn facts(path: &str, src: &str) -> Option<Facts> {
    let mut parser = Parser::new();
    parser.set_language(&language(path)?).ok()?;
    let tree = parser.parse(src, None)?;
    let mut w = Walker { src, file: path.to_owned(), facts: Facts::default(), taken: BTreeSet::from([file_id(path)]) };
    w.walk(tree.root_node(), None);
    Some(w.facts)
}

fn normalize(path: &str) -> String {
    let mut out: Vec<&str> = vec![];
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            p => out.push(p),
        }
    }
    out.join("/")
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

fn join(dir: &str, rel: &str) -> String {
    normalize(&if dir.is_empty() { rel.to_owned() } else { format!("{dir}/{rel}") })
}

struct Files<'a> {
    paths: &'a BTreeSet<String>,
    /// Every `/`-bounded tail of every path (`c.py`, `b/c.py`, `a/b/c.py`) to the first path in order that ends with it.
    tails: HashMap<&'a str, &'a String>,
    /// Each directory holding a `.go` file, with its `.go` files in order.
    go_dirs: BTreeMap<&'a str, Vec<&'a String>>,
}

impl<'a> Files<'a> {
    fn new(paths: &'a BTreeSet<String>) -> Self {
        let mut tails: HashMap<&'a str, &'a String> = HashMap::new();
        let mut go_dirs: BTreeMap<&'a str, Vec<&'a String>> = BTreeMap::new();
        for path in paths {
            tails.entry(path.as_str()).or_insert(path);
            for (i, _) in path.match_indices('/') {
                tails.entry(&path[i + 1..]).or_insert(path);
            }
            if path.ends_with(".go") {
                go_dirs.entry(parent(path)).or_default().push(path);
            }
        }
        Self { paths, tails, go_dirs }
    }

    fn first(&self, candidates: impl IntoIterator<Item = String>) -> Option<String> {
        candidates.into_iter().find(|c| self.paths.contains(c))
    }

    /// A Python module `a.b`: `a/b.py` or `a/b/__init__.py` at any depth (a `src/` layout), or relative to `base`.
    fn python(&self, module: &str, base: Option<&str>) -> Option<String> {
        let rel = module.replace('.', "/");
        let forms = [format!("{rel}.py"), format!("{rel}/__init__.py")];
        if let Some(base) = base {
            return self.first(forms.iter().map(|f| join(base, f)));
        }
        forms.iter().find_map(|f| self.tails.get(f.as_str()).map(|p| (*p).clone()))
    }

    fn relative(&self, from: &str, spec: &str) -> Option<String> {
        if !spec.starts_with('.') {
            return None;
        }
        let base = join(parent(from), spec);
        let exts = ["ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts"];
        self.first(std::iter::once(base.clone()).chain(exts.iter().map(|e| format!("{base}.{e}"))).chain(exts.iter().map(|e| format!("{base}/index.{e}"))))
    }

    /// The directory a Rust file's child modules live in.
    fn rust_mod_dir(from: &str) -> String {
        let name = Path::new(from).file_name().and_then(|n| n.to_str()).unwrap_or("");
        if matches!(name, "mod.rs" | "lib.rs" | "main.rs") { parent(from).to_owned() } else { from.trim_end_matches(".rs").to_owned() }
    }

    fn rust_module(&self, dir: &str, segs: &[String]) -> Option<String> {
        (1..=segs.len()).rev().find_map(|n| {
            let rel = segs[..n].join("/");
            self.first([join(dir, &format!("{rel}.rs")), join(dir, &format!("{rel}/mod.rs"))])
        })
    }

    fn rust_use(&self, from: &str, segs: &[String]) -> Option<String> {
        let (head, rest) = segs.split_first()?;
        let dir = match head.as_str() {
            "crate" => {
                let mut dir = parent(from).to_owned();
                loop {
                    if self.paths.contains(&join(&dir, "lib.rs")) || self.paths.contains(&join(&dir, "main.rs")) || dir.is_empty() {
                        break dir;
                    }
                    dir = parent(&dir).to_owned();
                }
            }
            "self" => Self::rust_mod_dir(from),
            "super" => parent(&Self::rust_mod_dir(from)).to_owned(),
            _ => return None,
        };
        self.rust_module(&dir, rest)
    }

    /// The `.go` files of the longest Go directory `path` ends with (an import path names its package directory).
    fn go(&self, path: &str) -> Vec<String> {
        let tails = std::iter::once(path).chain(path.match_indices('/').map(|(i, _)| &path[i + 1..]));
        tails.filter(|t| !t.is_empty()).find_map(|t| self.go_dirs.get(t)).map(|files| files.iter().map(|f| (*f).clone()).collect()).unwrap_or_default()
    }

    fn resolve(&self, from: &str, import: &Import) -> Vec<String> {
        match import {
            Import::Python { module, level, names } => {
                let base = (*level > 0).then(|| (1..*level).fold(parent(from).to_owned(), |d, _| parent(&d).to_owned()));
                let mut out: Vec<String> = vec![];
                if !module.is_empty() {
                    out.extend(self.python(module, base.as_deref()));
                }
                for name in names {
                    let sub = if module.is_empty() { name.clone() } else { format!("{module}.{name}") };
                    out.extend(self.python(&sub, base.as_deref()));
                }
                out
            }
            Import::Relative(spec) => self.relative(from, spec).into_iter().collect(),
            Import::RustMod(name) => self.rust_module(&Self::rust_mod_dir(from), std::slice::from_ref(name)).into_iter().collect(),
            Import::RustUse(segs) => self.rust_use(from, segs).into_iter().collect(),
            Import::Go(path) => self.go(path),
        }
    }
}

/// Label propagation over the undirected, weighted file graph: files in sorted order, ties to the smallest label,
/// so the same tree always gives the same communities. Communities are numbered by their first file; `build` names each by
/// that file, its lowest-sorted member path, so adding a file elsewhere never renames it.
fn communities(files: &[String], edges: &BTreeMap<(usize, usize), usize>) -> Vec<usize> {
    let mut adj: Vec<BTreeMap<usize, usize>> = vec![BTreeMap::new(); files.len()];
    for (&(a, b), &w) in edges {
        *adj[a].entry(b).or_default() += w;
        *adj[b].entry(a).or_default() += w;
    }
    let mut label: Vec<usize> = (0..files.len()).collect();
    for _ in 0..ROUNDS {
        let mut changed = false;
        for i in 0..files.len() {
            let mut votes: BTreeMap<usize, usize> = BTreeMap::new();
            for (&j, &w) in &adj[i] {
                *votes.entry(label[j]).or_default() += w;
            }
            let Some(best) = votes.values().max().copied() else { continue };
            let pick = votes.iter().filter(|(_, v)| **v == best).map(|(l, _)| *l).min().expect("one vote at least");
            let current = votes.get(&label[i]).copied().unwrap_or(0);
            if pick != label[i] && (current < best || pick < label[i]) {
                label[i] = pick;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut renumber: HashMap<usize, usize> = HashMap::new();
    label
        .iter()
        .map(|l| {
            let next = renumber.len();
            *renumber.entry(*l).or_insert(next)
        })
        .collect()
}

/// The community's name: the deepest directory all its files share, else its first file's name.
fn community_name(files: &[&String]) -> String {
    let dirs: Vec<Vec<&str>> = files.iter().map(|f| parent(f).split('/').filter(|s| !s.is_empty()).collect()).collect();
    let mut common: Vec<&str> = dirs.first().cloned().unwrap_or_default();
    for d in &dirs[1.min(dirs.len())..] {
        let n = common.iter().zip(d).take_while(|(a, b)| a == b).count();
        common.truncate(n);
    }
    if common.is_empty() || files.len() == 1 {
        return files.first().and_then(|f| Path::new(f.as_str()).file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    }
    common.join("/")
}

/// graph.json for `sources` (path, text) built at `commit`.
pub fn build(sources: &[(String, String)], commit: &str) -> Value {
    let mut parsed: BTreeMap<String, Facts> = BTreeMap::new();
    for (path, src) in sources {
        if let Some(f) = facts(path, src) {
            parsed.insert(path.clone(), f);
        }
    }
    let files: Vec<String> = parsed.keys().cloned().collect();
    let index: HashMap<&str, usize> = files.iter().enumerate().map(|(i, f)| (f.as_str(), i)).collect();
    let paths: BTreeSet<String> = files.iter().cloned().collect();
    let lookup = Files::new(&paths);

    let mut global: BTreeMap<&str, Vec<(usize, usize)>> = BTreeMap::new();
    for (fi, f) in parsed.values().enumerate() {
        for (di, d) in f.defs.iter().enumerate() {
            global.entry(d.name.as_str()).or_default().push((fi, di));
        }
    }
    let mut links: BTreeSet<(String, String, &str, usize)> = BTreeSet::new();
    let mut edges: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut edge = |a: usize, b: usize| {
        if a != b {
            *edges.entry((a.min(b), a.max(b))).or_default() += 1;
        }
    };
    for (fi, (path, f)) in parsed.iter().enumerate() {
        let imported: BTreeSet<usize> =
            f.imports.iter().flat_map(|i| lookup.resolve(path, i)).filter_map(|p| index.get(p.as_str()).copied()).filter(|t| *t != fi).collect();
        for &t in &imported {
            links.insert((file_id(path), file_id(&files[t]), "imports", fi));
            edge(fi, t);
        }
        for (scope, name) in &f.calls {
            let candidates = global.get(name.as_str()).map(Vec::as_slice).unwrap_or_default();
            let local = candidates.iter().find(|(cf, _)| *cf == fi);
            let via_import = || candidates.iter().find(|(cf, _)| imported.contains(cf));
            let unique = || (candidates.len() == 1).then(|| &candidates[0]);
            let Some(&(tf, td)) = local.or_else(via_import).or_else(unique) else { continue };
            let source = scope.map_or_else(|| file_id(path), |s| f.defs[s].id.clone());
            let target = parsed[&files[tf]].defs[td].id.clone();
            if source != target {
                links.insert((source, target, "calls", fi));
                edge(fi, tf);
            }
        }
    }
    let community = communities(&files, &edges);
    let mut members: BTreeMap<usize, Vec<&String>> = BTreeMap::new();
    for (i, f) in files.iter().enumerate() {
        members.entry(community[i]).or_default().push(f);
    }
    let names: BTreeMap<usize, String> = members.iter().map(|(c, fs)| (*c, community_name(fs))).collect();
    let ids: BTreeMap<usize, &String> = members.iter().filter_map(|(c, fs)| fs.iter().min().map(|f| (*c, *f))).collect();
    let mut nodes = vec![];
    for (fi, (path, f)) in parsed.iter().enumerate() {
        let node = |id: &str, label: &str, line: usize| json!({"id": id, "label": label, "community": ids[&community[fi]], "community_name": names[&community[fi]], "source_file": path, "source_location": format!("L{line}"), "_origin": "ast", "file_type": "code"});
        let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        nodes.push(node(&file_id(path), &name, 1));
        nodes.extend(f.defs.iter().map(|d| node(&d.id, &d.label, d.line)));
    }
    let links: Vec<Value> = links
        .into_iter()
        .map(|(s, t, r, fi)| json!({"source": s, "target": t, "relation": r, "confidence": "EXTRACTED", "confidence_score": 1, "source_file": files[fi]}))
        .collect();
    json!({"directed": false, "multigraph": false, "graph": {}, "built_at_commit": commit, "nodes": nodes, "links": links})
}

static BUILT_AT: LazyLock<Regex> = LazyLock::new(|| project::regex(r#""built_at_commit"\s*:\s*"([0-9a-f]{7,40})""#));

/// The commit a graph.json was built at, read with a regex so a large file is never parsed for it.
pub fn built_at(text: &str) -> Option<String> {
    BUILT_AT.captures(text).map(|c| c[1].to_owned())
}

/// HEAD's code files with their text, read from git's blobs (never the working tree, so the graph is exactly the commit
/// it is stamped with); symlinks, submodules, non-UTF-8 and very large files are skipped.
pub fn sources(ctx: &Ctx, ignore: &[String]) -> Vec<(String, String)> {
    let listing = project::run_git(ctx, &["ls-tree", "-r", "-l", "-z", "HEAD"]);
    if listing.code != 0 {
        return vec![];
    }
    let wanted: Vec<(String, String)> = listing
        .stdout
        .split('\0')
        .filter_map(|entry| {
            let (meta, path) = entry.split_once('\t')?;
            let mut fields = meta.split_whitespace();
            let (mode, kind, sha, size) = (fields.next()?, fields.next()?, fields.next()?, fields.next()?);
            let small = size.parse::<u64>().is_ok_and(|n| n <= MAX_BYTES);
            (kind == "blob" && mode != "120000" && small && is_code(path) && !crate::artifacts::ignored(path, ignore))
                .then(|| (path.to_owned(), sha.to_owned()))
        })
        .collect();
    if wanted.is_empty() {
        return vec![];
    }
    let input: String = wanted.iter().map(|(_, sha)| format!("{sha}\n")).collect();
    let Some(bytes) = cat_blobs(ctx, input) else { return vec![] };
    let mut pos = 0;
    let mut texts = vec![];
    for (path, _) in &wanted {
        let Some(nl) = bytes.get(pos..).and_then(|rest| rest.iter().position(|b| *b == b'\n')) else { break };
        let header = String::from_utf8_lossy(&bytes[pos..pos + nl]);
        let Some(size) = header.rsplit(' ').next().and_then(|n| n.parse::<usize>().ok()) else { break };
        let start = pos + nl + 1;
        let Some(body) = bytes.get(start..start + size) else { break };
        if let Ok(text) = std::str::from_utf8(body) {
            texts.push((path.clone(), text.to_owned()));
        }
        pos = start + size + 1;
    }
    texts
}

/// `git cat-file --batch` over `input` (one object id per line): its raw stdout, None when git fails.
fn cat_blobs(ctx: &Ctx, input: String) -> Option<Vec<u8>> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("git")
        .args(["cat-file", "--batch"])
        .current_dir(&ctx.root)
        .env_clear()
        .envs(ctx.env.vars())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let out = child.wait_with_output().ok()?;
    let _ = writer.join();
    out.status.success().then_some(out.stdout)
}

/// Build the graph of HEAD's tracked code (minus `[knowledge] ignore`), write .sdlc/graph.json and retire the old one.
pub fn write(ctx: &Ctx, ignore: &[String]) -> Res<Verdict> {
    let commit = project::head_commit(ctx);
    let graph = build(&sources(ctx, ignore), &commit);
    project::private_dir(&ctx.root.join(OUT_DIR))?;
    let path = ctx.root.join(GRAPH_JSON);
    project::write_whole(&path, &(pyjson::dumps_pretty(&graph) + "\n"))?;
    let mut out = verdict(
        json!({"ok": true, "path": path, "commit": commit, "nodes": graph["nodes"].as_array().map_or(0, Vec::len), "links": graph["links"].as_array().map_or(0, Vec::len)}),
    );
    let retired = retire_legacy(ctx);
    if !retired.is_empty() {
        out.insert("retired".into(), json!(retired));
    }
    Ok(out)
}

/// A graph this module wrote: every node carries `_origin`, which Graphify strips on export.
fn written_here(graph: &Value) -> bool {
    graph["nodes"].as_array().is_some_and(|nodes| nodes.iter().all(|n| n.get("_origin").is_some()) && (!nodes.is_empty() || graph["graph"] == json!({})))
}

/// Remove what older versions wrote under graphify-out/ (the graph, when written here, and the packs), then the directory
/// when nothing else is in it; returns the paths removed. Another tool's files there are never touched.
fn retire_legacy(ctx: &Ctx) -> Vec<String> {
    let dir = ctx.root.join(LEGACY_DIR);
    let mut retired = vec![];
    let graph = dir.join("graph.json");
    let ours = std::fs::read_to_string(&graph).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).is_some_and(|g| written_here(&g));
    if ours && std::fs::remove_file(&graph).is_ok() {
        retired.push(format!("{LEGACY_DIR}/graph.json"));
    }
    if std::fs::remove_dir_all(dir.join("packs")).is_ok() {
        retired.push(format!("{LEGACY_DIR}/packs"));
    }
    let _ = std::fs::remove_dir(&dir);
    retired
}
