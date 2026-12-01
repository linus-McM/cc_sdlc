mod common;

use common::Repo;
use sdlc::graph;
use serde_json::{Value, json};

fn src(files: &[(&str, &str)]) -> Vec<(String, String)> {
    files.iter().map(|(p, t)| ((*p).to_owned(), (*t).to_owned())).collect()
}

fn links(g: &Value, relation: &str) -> Vec<(String, String)> {
    g["links"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["relation"] == relation)
        .map(|l| (l["source"].as_str().unwrap().to_owned(), l["target"].as_str().unwrap().to_owned()))
        .collect()
}

fn community(g: &Value, file: &str) -> Value {
    g["nodes"].as_array().unwrap().iter().find(|n| n["source_file"] == file).unwrap()["community"].clone()
}

const PY: &[(&str, &str)] = &[
    (
        "src/app/core.py",
        "from app.util import helper\n\n\nclass Engine:\n    def start(self):\n        return helper()\n\n\ndef run():\n    print('x')\n    return helper()\n",
    ),
    ("src/app/util.py", "def helper():\n    return 1\n"),
    ("src/web/api.py", "from app.core import run\n\n\ndef get():\n    return run()\n"),
];

#[test]
fn extracts_calls_and_imports() {
    let g = graph::build(&src(PY), "abc1234");
    let calls = links(&g, "calls");
    assert!(calls.contains(&("src_app_core_run".into(), "src_app_util_helper".into())), "{calls:?}");
    assert!(calls.contains(&("src_app_core_start".into(), "src_app_util_helper".into())), "{calls:?}");
    assert!(calls.contains(&("src_web_api_get".into(), "src_app_core_run".into())), "{calls:?}");
    let imports = links(&g, "imports");
    assert!(imports.contains(&("src_app_core".into(), "src_app_util".into())), "{imports:?}");
    assert!(imports.contains(&("src_web_api".into(), "src_app_core".into())), "{imports:?}");

    let rs = graph::build(
        &src(&[
            ("src/lib.rs", "mod util;\nuse crate::util::slug;\n\npub fn run() -> String {\n    slug(\"x\")\n}\n"),
            ("src/util.rs", "pub fn slug(s: &str) -> String {\n    s.to_owned()\n}\n"),
        ]),
        "abc1234",
    );
    assert!(links(&rs, "calls").contains(&("src_lib_run".into(), "src_util_slug".into())), "{:?}", links(&rs, "calls"));
    assert!(links(&rs, "imports").contains(&("src_lib".into(), "src_util".into())), "{:?}", links(&rs, "imports"));

    let js = graph::build(
        &src(&[
            ("web/app.ts", "import { fmt } from './fmt';\nexport function show(x: number) {\n  return fmt(x);\n}\n"),
            ("web/fmt.ts", "export function fmt(x: number) {\n  return String(x);\n}\n"),
            ("cmd/main.go", "package main\n\nfunc main() {\n\thelp()\n}\n\nfunc help() {}\n"),
        ]),
        "abc1234",
    );
    assert!(links(&js, "calls").contains(&("web_app_show".into(), "web_fmt_fmt".into())));
    assert!(links(&js, "imports").contains(&("web_app".into(), "web_fmt".into())));
    assert!(links(&js, "calls").contains(&("cmd_main_main".into(), "cmd_main_help".into())));
}

#[test]
fn unresolved_names_dropped() {
    let g = graph::build(&src(PY), "abc1234");
    let ids: Vec<&str> = g["nodes"].as_array().unwrap().iter().map(|n| n["id"].as_str().unwrap()).collect();
    for (from, to) in links(&g, "calls").iter().chain(links(&g, "imports").iter()) {
        assert!(ids.contains(&from.as_str()) && ids.contains(&to.as_str()), "{from} -> {to} names a node that does not exist");
    }
    assert!(!links(&g, "calls").iter().any(|(_, to)| to.contains("print")));
}

#[test]
fn communities_are_deterministic() {
    let mut files = src(PY);
    files.push(("tools/a.py".into(), "from tools.b import b\n\ndef a():\n    return b()\n".into()));
    files.push(("tools/b.py".into(), "def b():\n    return 2\n".into()));
    let first = graph::build(&files, "abc1234");
    files.reverse();
    let second = graph::build(&files, "abc1234");
    assert_eq!(serde_json::to_string(&first).unwrap(), serde_json::to_string(&second).unwrap());
    assert_eq!(community(&first, "src/app/core.py"), community(&first, "src/app/util.py"));
    assert_eq!(community(&first, "tools/a.py"), community(&first, "tools/b.py"));
    assert_ne!(community(&first, "src/app/core.py"), community(&first, "tools/a.py"));
}

#[test]
fn graph_json_has_node_link_shape() {
    let g = graph::build(&src(PY), "abc1234");
    for key in ["directed", "multigraph", "graph", "built_at_commit", "nodes", "links"] {
        assert!(g.get(key).is_some(), "missing {key}");
    }
    assert_eq!(g["built_at_commit"], "abc1234");
    let run = g["nodes"].as_array().unwrap().iter().find(|n| n["id"] == "src_app_core_run").unwrap();
    assert_eq!(run["label"], "run()");
    assert_eq!(run["source_file"], "src/app/core.py");
    assert_eq!(run["source_location"], "L9");
    assert_eq!(run["file_type"], "code");
    assert_eq!(run["_origin"], "ast");
    assert!(run["community"].is_string() && run["community_name"].is_string());
    let link = &g["links"][0];
    for key in ["source", "target", "relation", "confidence", "confidence_score", "source_file"] {
        assert!(link.get(key).is_some(), "link missing {key}");
    }
}

#[test]
fn reads_a_stamped_graph() {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/node-link-graph.json")).unwrap();
    assert_eq!(graph::built_at(&text), None, "a placeholder is not a commit");
    let fresh = text.replace("__COMMIT__", "0123abcd");
    assert_eq!(graph::built_at(&fresh).as_deref(), Some("0123abcd"));
    let repo = Repo::new();
    repo.commit_files("src", &[("src/app/core.py", PY[0].1), ("src/app/util.py", PY[1].1), ("README.md", "x\n")]);
    let written = graph::write(&repo.ctx, &[]).unwrap();
    assert_eq!(written["ok"], json!(true));
    let on_disk = repo.read(".sdlc/graph.json");
    assert_eq!(graph::built_at(&on_disk), Some(repo.git(&["rev-parse", "HEAD"])));
    assert!(on_disk.contains("src_app_util_helper"));
}

/// graph.json and the JSON state files are replaced by a rename of a per-writer temp file: a reader never sees half a
/// file, and a leftover or concurrent temp file never blocks the write.
#[test]
fn graph_and_state_writes_replace_the_file_whole() {
    use std::os::unix::fs::MetadataExt;
    let repo = Repo::new();
    repo.write("src/a.py", "def a():\n    return 1\n");
    graph::write(&repo.ctx, &[]).unwrap();
    let path = repo.path(".sdlc/graph.json");
    let before = std::fs::metadata(&path).unwrap().ino();
    graph::write(&repo.ctx, &[]).unwrap();
    assert_ne!(std::fs::metadata(&path).unwrap().ino(), before, "a rename, not an in-place rewrite");
    let state = repo.path("sdlc/knowledge/.state.json");
    std::fs::create_dir_all(repo.path("sdlc/knowledge/..state.json.tmp")).unwrap();
    std::fs::create_dir_all(repo.path("sdlc/knowledge/.state.json.tmp")).unwrap();
    sdlc::project::write_json(&state, &json!({"a": 1})).unwrap();
    assert_eq!(repo.json("sdlc/knowledge/.state.json"), json!({"a": 1}));
}

/// The graph lives in .sdlc/, which ignores itself for git (.gitignore) and for Gortex and ripgrep (.ignore).
#[test]
fn graph_lands_in_a_self_ignoring_dir() {
    let repo = Repo::new();
    repo.write("src/a.py", "def a():\n    return 1\n");
    graph::write(&repo.ctx, &[]).unwrap();
    assert!(repo.path(".sdlc/graph.json").exists());
    assert_eq!(repo.read(".sdlc/.gitignore"), "*\n");
    assert_eq!(repo.read(".sdlc/.ignore"), "*\n");
    assert!(!repo.path("graphify-out").exists());
}

/// A graph.json sdlc wrote at the old path (every node carries `_origin`) and its packs are removed when the graph is
/// written; a graph another tool wrote there, and anything else in that directory, is left alone.
#[test]
fn write_retires_only_the_old_graph_sdlc_wrote() {
    let repo = Repo::new();
    repo.write("src/a.py", "def a():\n    return 1\n");
    repo.write("graphify-out/graph.json", &graph::build(&src(PY), "abc1234").to_string());
    repo.write("graphify-out/packs/.gitignore", "*\n");
    repo.write("graphify-out/packs/plan/pack.xml", "<x/>");
    let out = graph::write(&repo.ctx, &[]).unwrap();
    assert_eq!(out["retired"], json!(["graphify-out/graph.json", "graphify-out/packs"]), "{out:?}");
    assert!(!repo.path("graphify-out").exists());
    let theirs = json!({"directed": false, "graph": {"schema_version": 2}, "built_at_commit": "abc1234", "nodes": [{"id": "x", "label": "x"}], "links": []});
    repo.write("graphify-out/graph.json", &theirs.to_string());
    repo.write("graphify-out/GRAPH_REPORT.md", "# report\n");
    let out = graph::write(&repo.ctx, &[]).unwrap();
    assert!(out.get("retired").is_none(), "{out:?}");
    assert!(repo.path("graphify-out/graph.json").exists() && repo.path("graphify-out/GRAPH_REPORT.md").exists());
}

/// A Go import path names its package directory: the longest directory it ends with wins, and every `.go` file there is
/// imported. A Python module resolves at any depth (a `src/` layout), the first path in order when two match.
#[test]
fn go_and_python_imports_resolve_by_path_tail() {
    let g = graph::build(
        &src(&[
            ("cmd/app/main.go", "package main\n\nimport \"example.com/m/pkg/util\"\n\nfunc main() {\n\tutil.Help()\n}\n"),
            ("pkg/util/a.go", "package util\n\nfunc Help() {}\n"),
            ("pkg/util/b.go", "package util\n\nfunc Other() {}\n"),
            ("util/c.go", "package util\n\nfunc Help() {}\n"),
            ("lib/x/mod.py", "def f():\n    return 1\n"),
            ("src/x/mod.py", "def f():\n    return 1\n"),
            ("app.py", "from x.mod import f\n\ndef g():\n    return f()\n"),
        ]),
        "abc1234",
    );
    let imports = links(&g, "imports");
    assert!(imports.contains(&("cmd_app_main".into(), "pkg_util_a".into())), "{imports:?}");
    assert!(imports.contains(&("cmd_app_main".into(), "pkg_util_b".into())), "{imports:?}");
    assert!(!imports.iter().any(|(_, to)| to == "util_c"), "{imports:?}");
    assert!(imports.contains(&("app".into(), "lib_x_mod".into())), "{imports:?}");
    assert!(!imports.iter().any(|(_, to)| to == "src_x_mod"), "{imports:?}");
}

#[test]
fn community_ids_stay_put_when_files_are_added() {
    let mut files = src(PY);
    files.push(("tools/a.py".into(), "from tools.b import b\n\ndef a():\n    return b()\n".into()));
    files.push(("tools/b.py".into(), "def b():\n    return 2\n".into()));
    let before = graph::build(&files, "abc1234");
    // A file that sorts before every other one, in a community of its own.
    files.push(("aaa/first.py".into(), "def first():\n    return 0\n".into()));
    let after = graph::build(&files, "abc1234");
    for f in ["src/app/core.py", "src/web/api.py", "tools/a.py"] {
        assert_eq!(community(&before, f), community(&after, f), "{f}");
    }
    // A community is named by its lowest-sorted member path.
    assert_eq!(community(&after, "tools/b.py"), json!("tools/a.py"));
}
