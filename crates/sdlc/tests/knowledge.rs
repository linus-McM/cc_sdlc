mod common;

use common::{Repo, seed_sources};
use sdlc::knowledge as k;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn states(out: &Value) -> BTreeMap<String, String> {
    out["steps"].as_array().unwrap().iter().map(|s| (s["name"].as_str().unwrap().to_owned(), s["state"].as_str().unwrap().to_owned())).collect()
}

fn step<'a>(out: &'a Value, name: &str) -> &'a Value {
    out["steps"].as_array().unwrap().iter().find(|s| s["name"] == name).unwrap()
}

fn front(repo: &Repo, rel: &str) -> serde_json::Map<String, Value> {
    k::split_document(&repo.read(rel)).0
}

fn bundle_files(repo: &Repo) -> BTreeMap<String, Vec<u8>> {
    let home = repo.path("sdlc/knowledge");
    let mut out = BTreeMap::new();
    let mut stack = vec![home.clone()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                stack.push(e.path());
            } else {
                out.insert(e.path().strip_prefix(&home).unwrap().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap());
            }
        }
    }
    out
}

/// A concept with only a title and description, for the index tests.
fn bare(path: &str, title: &str, description: &str) -> k::Concept {
    let front = json!({"title": title, "description": description}).as_object().unwrap().clone();
    k::Concept { path: path.into(), front, sources: vec![], body: String::new() }
}

fn md_names(repo: &Repo) -> Vec<String> {
    bundle_files(repo).into_keys().filter(|n| n.ends_with(".md")).collect()
}

/// Knowledge on, plan accepted, sources seeded, bootstrapped, fixture graph at HEAD, bundle refreshed from it.
fn refreshed() -> (Repo, common::FakeTools) {
    let mut repo = Repo::new();
    let tools = repo.knowledge();
    repo.accepted_plan();
    seed_sources(&repo);
    assert_eq!(repo.run(&["knowledge", "bootstrap"])["ok"], true);
    repo.place_graph();
    assert_eq!(repo.run(&["knowledge", "refresh"])["ok"], true);
    (repo, tools)
}

const STEP_NAMES: [&str; 8] = ["archify", "graph", "repomix", "bundle", "claude_md", "gortex", "gortex_setup", "gortex_track"];
const GORTEX_BLOCK: &str = "#!/bin/sh\n# gortex-managed:post-commit:begin\ngortex wiki .\n# gortex-managed:post-commit:end\n";
/// The block 1.0 to 1.2 installed; bootstrap now removes it.
const OLD_BLOCK: &str = "# sdlc-knowledge-start\n# Rebuilds the code graph and the OKF bundle after each commit. Installed by: sdlc knowledge bootstrap\n\"/p/bin/sdlc\" hook post-commit >/dev/null 2>&1 &\n# sdlc-knowledge-end\n";
const LEGACY_BLOCK: &str = "# sdlc-knowledge-start\n# Regenerates the OKF bundle after Graphify's rebuild. Installed by: sdlc knowledge bootstrap\n[ \"${GRAPHIFY_SKIP_HOOK:-0}\" = \"1\" ] && exit 0\ncommand -v uv >/dev/null 2>&1 || exit 0\n(\n  uv run --no-project \"/old/plugin/0.10.2/scripts/sdlc.py\" knowledge refresh\n) >>\"$HOME/.cache/sdlc-knowledge.log\" 2>&1 &\n# sdlc-knowledge-end\n";

#[test]
fn defaults_and_disabled_verdicts() {
    let mut repo = Repo::new();
    let conf = sdlc::project::config(&repo.ctx).unwrap()["knowledge"].clone();
    assert_eq!(
        conf,
        json!({"enabled": true, "auto_install": false, "bundle": "sdlc/knowledge", "claude_md_pointer": false, "modules": false, "hubs": false, "clean_every": 5, "max_behind": 1, "stale_after_days": 14,
               "pack_max_tokens": 60000, "pack_hops": 1, "pack_base": "main", "min_community_nodes": 3, "god_nodes": 10,
               "ignore": ["sdlc/*/references/", "sdlc/*/docs/", "sdlc/docs/", "sdlc/knowledge/", ".sdlc/", ".venv/"], "pack_stage_tokens": {"plan": 20000, "design": 30000}})
    );
    for action in ["bootstrap", "status", "refresh", "check", "unhook"] {
        assert_eq!(repo.run(&["knowledge", action]), json!({"ok": true, "skipped": "knowledge disabled", "stage": "knowledge"}));
    }
    repo.on("SDLC_KNOWLEDGE");
    repo.toml_config(&[("knowledge", &[("enabled", json!(false))])]);
    for action in ["bootstrap", "status", "refresh", "check", "unhook"] {
        assert_eq!(repo.run(&["knowledge", action])["skipped"], "knowledge disabled");
    }
}

#[test]
fn frontmatter_subset_round_trip() {
    let data = json!({
        "type": "Feature", "title": "Rehearsal: and band nits", "description": "Five nits left open by the review.", "resource": "sdlc/rehearsal-and-band-nits",
        "tags": ["feature", "accepted"], "status": "draft", "generated": {"by": "sdlc/0.2.0", "at": "2026-09-09T07:30:00Z"},
        "verified": [{"by": "process:sdlc-test", "at": "2026-09-08T05:50:00Z"}, {"by": "human:linus-mcmanamey", "at": "2026-09-08T05:55:00Z"}],
        "stale_after": "2026-09-23T07:30:00Z", "source_commit": "8409f99e",
        "sources": [{"id": "intent", "resource": "sdlc/x/intent.md", "last_modified": "2026-09-08T05:40:00Z"}], "okf_version": "0.2", "count": 3, "yes": true
    });
    let text = k::dump_frontmatter(data.as_object().unwrap()) + "# Body\n\nhello [x](/features/x.md)\n";
    assert!(text.starts_with("---\n") && text.contains("\n---\n"));
    assert!(
        text.contains("title: \"Rehearsal: and band nits\"\n")
            && text.contains("okf_version: \"0.2\"\n")
            && text.contains("  - { by: \"process:sdlc-test\", at: \"2026-09-08T05:50:00Z\" }\n"),
        "{text}"
    );
    let (front, body) = k::split_document(&text);
    assert_eq!(Value::Object(front), data);
    assert_eq!(body, "# Body\n\nhello [x](/features/x.md)\n");
    assert_eq!(k::split_document("no frontmatter\n"), (serde_json::Map::new(), "no frontmatter\n".to_owned()));
    let (front, body) = k::split_document("---\ntype: Feature\nweird: [unclosed\n  - : :\n---\nbody\n");
    assert_eq!(front["type"], "Feature");
    assert!(front.contains_key("_raw") && body == "body\n");
    assert_eq!(Value::Object(k::split_document("---\n[[[\n---\nb\n").0), json!({"_raw": "[[[\n"}));
}

#[test]
fn bootstrap_installs_in_order_and_reports_steps() {
    let mut repo = Repo::new();
    repo.knowledge();
    repo.commit_files("lesson", &[("sdlc/lessons.md", "# Lessons\n\n- 2026-09-07: rehearse rollbacks in a worktree\n")]);
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["steps"].as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap()).collect::<Vec<_>>(), STEP_NAMES);
    let want: BTreeMap<String, String> = [
        ("archify", "skipped"),
        ("graph", "built"),
        ("repomix", "skipped"),
        ("bundle", "built"),
        ("claude_md", "built"),
        ("gortex", "skipped"),
        ("gortex_setup", "skipped"),
        ("gortex_track", "skipped"),
    ]
    .iter()
    .map(|(a, b)| ((*a).into(), (*b).into()))
    .collect();
    assert_eq!(states(&out), want);
    assert_eq!(step(&out, "archify")["detail"], "docs disabled");
    assert!(repo.path(".sdlc/graph.json").exists() && !repo.path("graphify-out").exists());
    assert!(repo.path("sdlc/knowledge/index.md").exists() && repo.path("sdlc/knowledge/log.md").exists());
    let claude_md = repo.read("CLAUDE.md");
    assert_eq!(claude_md.matches("<!-- sdlc-knowledge-start -->").count(), 1);
    assert!(claude_md.contains("sdlc/knowledge/index.md") && !claude_md.contains("graphify query"));
    assert!(!repo.read("sdlc/knowledge/index.md").contains("human:"));
}

#[test]
fn bootstrap_healthy_project_is_all_present() {
    let mut repo = Repo::new();
    repo.knowledge();
    repo.run(&["knowledge", "bootstrap"]);
    let again = repo.run(&["knowledge", "bootstrap"]);
    assert!(states(&again).values().all(|s| s == "present" || s == "skipped"), "{again}");
    assert_eq!(again["ok"], true);
    assert!(!repo.path(".git/hooks/post-commit").exists(), "bootstrap installs no git hook");
    assert_eq!(repo.read("CLAUDE.md").matches("<!-- sdlc-knowledge-start -->").count(), 1);
    assert_eq!(sdlc::knowledge::brief(sdlc::project::verdict(again))["steps"], "all present");
}

#[test]
fn bootstrap_check_mode_installs_nothing() {
    let mut repo = Repo::new();
    repo.knowledge();
    let out = repo.run(&["knowledge", "bootstrap", "check"]);
    assert_eq!((out["ok"].clone(), out["mode"].clone()), (json!(false), json!("check")));
    let st = states(&out);
    assert_eq!((st.get("hooks"), st["graph"].as_str(), st["bundle"].as_str()), (None, "missing", "missing"));
    assert_eq!(out["reason"], "missing: graph, bundle, claude_md (run `sdlc knowledge bootstrap` to install)");
    assert!(!repo.path("CLAUDE.md").exists() && !repo.path(".git/hooks/post-commit").exists() && !repo.path("graphify-out").exists());
}

/// The post-commit refresh is gone (1.3): bootstrap removes the block any earlier version installed, keeps every other
/// line of the hook and its exec bit, and reports `removed_post_commit`; check mode never touches it.
#[test]
fn bootstrap_removes_the_old_post_commit_block() {
    let mut repo = Repo::new();
    repo.knowledge();
    let hook = repo.path(".git/hooks/post-commit");
    for block in [OLD_BLOCK, LEGACY_BLOCK] {
        repo.write(".git/hooks/post-commit", &format!("{GORTEX_BLOCK}{block}"));
        std::process::Command::new("chmod").args(["755", hook.to_str().unwrap()]).status().unwrap();
        assert_eq!(repo.run(&["knowledge", "bootstrap", "check"]).get("removed_post_commit"), None);
        assert!(repo.read(".git/hooks/post-commit").contains("# sdlc-knowledge-start"));
        let out = repo.run(&["knowledge", "bootstrap"]);
        assert_eq!(out["removed_post_commit"], true, "{out}");
        assert_eq!(repo.read(".git/hooks/post-commit"), GORTEX_BLOCK);
        use std::os::unix::fs::PermissionsExt;
        assert!(std::fs::metadata(&hook).unwrap().permissions().mode() & 0o111 != 0);
        assert_eq!(repo.run(&["knowledge", "bootstrap"])["removed_post_commit"], false);
    }
}

#[test]
fn unhook_removes_legacy_and_new_block() {
    let mut repo = Repo::new();
    repo.knowledge();
    repo.write(".git/hooks/post-commit", &format!("{GORTEX_BLOCK}{LEGACY_BLOCK}"));
    let out = repo.run(&["knowledge", "unhook"]);
    assert_eq!(out["removed"], true);
    assert_eq!(repo.read(".git/hooks/post-commit"), GORTEX_BLOCK);
    repo.write(".git/hooks/post-commit", &format!("{GORTEX_BLOCK}{OLD_BLOCK}"));
    assert_eq!(repo.run(&["knowledge", "unhook"])["removed"], true);
    assert_eq!(repo.read(".git/hooks/post-commit"), GORTEX_BLOCK);
    assert_eq!(repo.run(&["knowledge", "unhook"])["removed"], false);
}

#[test]
fn gortex_githook_block_reported() {
    let mut repo = Repo::new();
    repo.knowledge();
    repo.write(".git/hooks/post-commit", GORTEX_BLOCK);
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert!(out["notes"][0].as_str().unwrap().contains("`gortex githook uninstall post-commit`"), "{out}");
    let again = repo.run(&["knowledge", "bootstrap"]);
    assert!(again["notes"][0].as_str().unwrap().contains("`gortex githook uninstall post-commit`"), "{again}");
    assert_eq!(repo.read(".git/hooks/post-commit"), GORTEX_BLOCK, "another tool's block is left alone");
}

#[test]
fn bootstrap_never_touches_graphify() {
    let mut repo = Repo::new();
    let tools = repo.knowledge();
    for name in ["graphify", "uv", "uvx"] {
        tools.install(name, &format!("#!/bin/sh\necho \"{name} $*\" >> \"$(dirname \"$0\")/calls.log\"\nexit 1\n"));
    }
    repo.ctx.env.set("GRAPHIFY_REBUILD_LOG", repo.tmp.path().join("rebuild.log").to_string_lossy());
    repo.write("../rebuild.log", "[graphify] done\n");
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert_eq!(out["ok"], true, "{out}");
    assert!(repo.run(&["knowledge", "refresh"])["ok"] == true);
    let status = repo.run(&["knowledge", "status"]);
    assert!(status["graph"].get("last_rebuild").is_none() && status["graph"].get("artifacts_agree").is_none(), "{status}");
    assert!(tools.calls().is_empty(), "{:?}", tools.calls());
    assert!(!tools.config_dir.join("skills/graphify").exists());
}

#[test]
fn pointer_block_rewritten_without_graphify() {
    let mut repo = Repo::new();
    repo.knowledge();
    repo.write("CLAUDE.md", "# Project\n\n<!-- sdlc-knowledge-start -->\nKnowledge base: read `sdlc/knowledge/index.md` first; for call-graph questions run `graphify query \"<question>\"`.\n<!-- sdlc-knowledge-end -->\n\nmore\n");
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert_eq!(states(&out)["claude_md"], "updated", "{out}");
    let text = repo.read("CLAUDE.md");
    assert!(
        !text.contains("graphify query")
            && text.starts_with("# Project\n\n<!-- sdlc-knowledge-start -->\n")
            && text.ends_with("<!-- sdlc-knowledge-end -->\n\nmore\n"),
        "{text}"
    );
    assert_eq!(states(&repo.run(&["knowledge", "bootstrap"]))["claude_md"], "present");
}

#[test]
fn refresh_builds_bundle_from_graph_and_artifacts() {
    let mut repo = Repo::new();
    repo.knowledge();
    repo.accepted_plan();
    seed_sources(&repo);
    assert_eq!(repo.run(&["knowledge", "bootstrap"])["ok"], true);
    std::fs::remove_dir_all(repo.path("sdlc/knowledge")).unwrap();
    repo.place_graph();
    let out = repo.run(&["knowledge", "refresh"]);
    assert_eq!((out["ok"].clone(), out["source_commit"].clone()), (json!(true), json!(repo.head())), "{out}");
    assert_eq!(
        md_names(&repo),
        [
            "bands/index.md",
            "bands/tests-passed.md",
            "features/feat.md",
            "features/index.md",
            "hubs/get.md",
            "hubs/index.md",
            "hubs/run.md",
            "index.md",
            "lessons/2026-09-07-1.md",
            "lessons/2026-09-08-1.md",
            "lessons/2026-09-08-2.md",
            "lessons/index.md",
            "log.md",
            "modules/api-py.md",
            "modules/core-py.md",
            "modules/fmt.md",
            "modules/index.md"
        ]
    );
    assert_eq!(
        (out["concepts"].clone(), out["created"].clone(), out["updated"].clone(), out["tombstoned"].clone()),
        (json!(10), json!(10), json!(0), json!(0))
    );
    let f = front(&repo, "sdlc/knowledge/features/feat.md");
    assert_eq!((f["type"].clone(), f["title"].clone(), f["status"].clone()), (json!("Feature"), json!("Feat"), json!("draft")));
    assert_eq!(f["generated"]["by"], format!("sdlc/{}", k::plugin_version(&repo.ctx)));
    assert_eq!(f["source_commit"], repo.head());
    assert!(!f.contains_key("verified") && f["stale_after"].as_str() > f["generated"]["at"].as_str());
    assert_eq!(f["resource"], "sdlc/feat");
    assert_eq!(
        f["sources"].as_array().unwrap().iter().map(|s| s["resource"].as_str().unwrap()).collect::<Vec<_>>(),
        ["sdlc/feat/intent.md", "sdlc/feat/spec.md", "sdlc/feat/plan.md"]
    );
    let (_, body) = k::split_document(&repo.read("sdlc/knowledge/features/feat.md"));
    for heading in ["# Problem", "# Outcome", "# Requirements", "# Files", "# Review", "# Status"] {
        assert!(body.contains(heading), "{heading}");
    }
    let (m, body) = k::split_document(&repo.read("sdlc/knowledge/modules/api-py.md"));
    assert_eq!((m["type"].clone(), m["resource"].clone()), (json!("Module"), json!("src/web")));
    assert!(m["description"].as_str().unwrap().starts_with("Code community ") && !m["tags"].to_string().contains("graphify"));
    // sdlc's graph writes only EXTRACTED links, so every link to another module is a dependency: no Inferred section.
    assert!(body.split("# Depends on").nth(1).unwrap().split("# Features").next().unwrap().contains("[core.py](/modules/core-py.md)"));
    assert!(!body.contains("# Inferred"), "{body}");
    assert!(body.contains("get() (src/web/api.py:L12)"));
    let (h, body) = k::split_document(&repo.read("sdlc/knowledge/hubs/run.md"));
    assert!(h["type"] == "Hub" && body.contains("[core.py](/modules/core-py.md)") && h["description"].as_str().unwrap().starts_with("God node with degree"));
    assert_eq!(front(&repo, "sdlc/knowledge/lessons/2026-09-08-1.md")["supersedes"], "/lessons/2026-09-07-1.md");
    assert!(!front(&repo, "sdlc/knowledge/lessons/2026-09-08-2.md").contains_key("supersedes"));
    let (b, body) = k::split_document(&repo.read("sdlc/knowledge/bands/tests-passed.md"));
    assert!(b["type"] == "Control Band" && body.contains("76.0") && body.contains("low"));
    let index = repo.read("sdlc/knowledge/index.md");
    assert!(index.starts_with("---\nokf_version: \"0.2\"\n---\n") && !index.contains("graphify query"));
    for s in ["# Features", "# Modules", "# Hubs", "# Lessons", "# Bands"] {
        assert!(index.contains(s));
    }
    assert!(repo.read("sdlc/knowledge/features/index.md").contains("* [Feat](feat.md) - "));
    let log = repo.read("sdlc/knowledge/log.md");
    assert!(log.starts_with(&format!("# Knowledge Update Log\n\n## {}", sdlc::project::today())));
    assert_eq!(log.matches("**Creation**").count(), 10);
    let state = repo.json("sdlc/knowledge/.state.json");
    assert_eq!((state["commit"].clone(), state["updates"].clone()), (json!(repo.head()), json!(1)));
    assert!(!repo.read("sdlc/metrics.jsonl").contains("knowledge_"), "the user's metrics file holds no knowledge rows");
    let rows: Vec<Value> = repo.read(".sdlc/knowledge-metrics.jsonl").lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let tail = &rows[rows.len() - 5..];
    assert_eq!(
        tail.iter().map(|r| r["metric"].as_str().unwrap()).collect::<Vec<_>>(),
        ["knowledge_nodes", "knowledge_communities", "knowledge_stale", "knowledge_unverified", "knowledge_behind"]
    );
    assert_eq!((tail[0]["value"].clone(), tail[1]["value"].clone(), tail[3]["value"].clone()), (json!(19.0), json!(5.0), json!(10.0)));
    let intent = repo.read("sdlc/feat/intent.md").replacen("## Problem\np", "## Problem\np with trailing space   \nand a tab\t", 1);
    repo.write("sdlc/feat/intent.md", &intent);
    repo.write("sdlc/lessons.md", &(repo.read("sdlc/lessons.md") + "- 2026-09-09: " + ["word"; 60].join(" ").as_str() + "\n"));
    repo.run(&["knowledge", "refresh"]);
    for (name, bytes) in bundle_files(&repo) {
        if name.ends_with(".md") {
            assert!(String::from_utf8(bytes).unwrap().lines().all(|l| l == l.trim_end()), "{name}");
        }
    }
}

#[test]
fn top_index_shortens_descriptions_on_a_word_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = sdlc::project::Ctx::new(dir.path(), common::base_env());
    let long = format!("src/app/{}", (0..40).map(|i| format!("file{i}.py")).collect::<Vec<_>>().join(" "));
    k::write_indexes(&ctx, dir.path(), &[bare("modules/app.md", "app", &long)]).unwrap();
    let top = std::fs::read_to_string(dir.path().join("index.md")).unwrap();
    let line = top.lines().find(|x| x.starts_with("* [app]")).unwrap();
    let desc = line.split_once(" - ").unwrap().1;
    let shown = desc.trim_end_matches('…');
    assert!(desc.ends_with('…') && desc.chars().count() <= 91 && long.starts_with(shown) && long.as_bytes()[shown.len()] == b' ', "{desc}");
    assert!(std::fs::read_to_string(dir.path().join("modules/index.md")).unwrap().contains(&format!("* [app](app.md) - {long}\n")));
}

#[test]
fn top_index_caps_each_section_and_points_at_the_sub_index() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = sdlc::project::Ctx::new(dir.path(), common::base_env());
    let concepts: Vec<k::Concept> = (0..18).map(|i| bare(&format!("modules/m{i:02}.md"), &format!("m{i:02}"), "short")).collect();
    k::write_indexes(&ctx, dir.path(), &concepts).unwrap();
    let top = std::fs::read_to_string(dir.path().join("index.md")).unwrap();
    let modules: Vec<&str> = top.split("# Modules\n").nth(1).unwrap().split("\n\n").next().unwrap().lines().collect();
    assert_eq!(modules.len(), 16);
    assert_eq!(*modules.last().unwrap(), "* … 3 more in [modules/index.md](modules/index.md)");
    assert!(top.contains("* [m14](modules/m14.md) - short") && !top.contains("m15"));
    assert_eq!(std::fs::read_to_string(dir.path().join("modules/index.md")).unwrap().matches("* [m").count(), 18);
}

#[test]
fn refresh_is_idempotent() {
    let (repo, _) = refreshed();
    let before = bundle_files(&repo);
    let out = repo.run(&["knowledge", "refresh"]);
    assert_eq!((out["created"].clone(), out["updated"].clone()), (json!(0), json!(0)), "{out}");
    let after = bundle_files(&repo);
    let changed: Vec<&String> = after.keys().filter(|n| before.get(*n) != after.get(*n)).collect();
    assert!(changed.is_empty(), "a refresh with nothing to do writes nothing, not even .state.json: {changed:?}");
    assert_eq!(out["changed"], false);
}

#[test]
fn refresh_invalidates_changed_sources_and_tombstones_deleted() {
    let (repo, _) = refreshed();
    let feat = "sdlc/knowledge/features/feat.md";
    repo.write(feat, &repo.read(feat).replacen("status: draft", "status: stable", 1));
    repo.commit_all("bundle");
    repo.place_graph();
    repo.run(&["knowledge", "refresh"]);
    let intent = repo.read("sdlc/feat/intent.md").replacen("## Constraints\nc", "## Constraints\nc and more", 1);
    repo.write("sdlc/feat/intent.md", &intent);
    repo.commit_all("intent constraints");
    repo.place_graph();
    let out = repo.run(&["knowledge", "refresh"]);
    assert_eq!((out["updated"].clone(), out["created"].clone()), (json!(1), json!(0)), "{out}");
    let f = front(&repo, feat);
    assert_eq!((f["status"].clone(), f["source_commit"].clone()), (json!("draft"), json!(repo.head())));
    assert!(repo.read("sdlc/knowledge/log.md").contains("**Update**: [Feat](/features/feat.md)"));
    assert_eq!(repo.run(&["knowledge", "refresh"])["updated"], 0);
    std::fs::remove_file(repo.path("sdlc/lessons.md")).unwrap();
    repo.commit_all("drop lessons");
    repo.place_graph();
    let out = repo.run(&["knowledge", "refresh"]);
    assert_eq!(out["tombstoned"], 3, "{out} {}", repo.read("sdlc/knowledge/log.md"));
    for name in ["2026-09-07-1", "2026-09-08-1", "2026-09-08-2"] {
        let (f, body) = k::split_document(&repo.read(&format!("sdlc/knowledge/lessons/{name}.md")));
        assert!(f["status"] == "deprecated" && f["type"] == "Lesson" && body.starts_with("# Deprecated"));
    }
    assert_eq!(repo.read("sdlc/knowledge/log.md").matches("**Deprecation**").count(), 3);
    assert!(!repo.read("sdlc/knowledge/lessons/index.md").contains("lessons/2026-09-07-1.md"));
    assert_eq!(repo.run(&["knowledge", "refresh"])["tombstoned"], 0);
    repo.write("sdlc/knowledge/features/manual.md", "---\ntype: Note\ntitle: Manual\n---\n# Manual\nkeep me\n");
    let out = repo.run(&["knowledge", "refresh"]);
    assert_eq!(out["unresolved"], json!(["features/manual.md"]));
    assert!(repo.read("sdlc/knowledge/features/manual.md").ends_with("keep me\n"));
    let hub = json!({"type": "Hub", "title": "old()", "sources": [{"id": "core", "resource": "src/app/core.py"}]});
    repo.write("sdlc/knowledge/hubs/old.md", &(k::dump_frontmatter(hub.as_object().unwrap()) + "# old\n"));
    let out = repo.run(&["knowledge", "refresh"]);
    assert_eq!(out["tombstoned"], 1);
    assert_eq!(front(&repo, "sdlc/knowledge/hubs/old.md")["status"], "deprecated");
    let ghost = json!({"type": "Module", "title": "Ghost", "sources": [{"id": "core", "resource": "src/app/core.py"}]});
    repo.write("sdlc/knowledge/modules/ghost.md", &(k::dump_frontmatter(ghost.as_object().unwrap()) + "# Ghost\n"));
    let out = repo.run(&["knowledge", "refresh"]);
    assert!(out["unresolved"].as_array().unwrap().contains(&json!("modules/ghost.md")) && out["tombstoned"] == 0);
}

#[test]
fn publish_only_on_accept_and_never_by_generation() {
    let (repo, _) = refreshed();
    std::fs::remove_dir_all(repo.path("sdlc/knowledge")).unwrap();
    repo.run(&["knowledge", "refresh"]);
    let all: String = bundle_files(&repo).into_values().map(|b| String::from_utf8(b).unwrap()).collect();
    assert!(!all.contains("human:"));
    let feature = repo.path("sdlc/feat");
    let out = k::publish(&repo.ctx, &feature, "Linus McManamey").unwrap();
    assert_eq!((out["actor"].clone(), out["status"].clone()), (json!("human:linus-mcmanamey"), json!("stable")));
    let f = front(&repo, "sdlc/knowledge/features/feat.md");
    assert_eq!((f["status"].clone(), f["verified"][0]["by"].clone()), (json!("stable"), json!("human:linus-mcmanamey")));
    assert!(repo.read("sdlc/knowledge/log.md").contains("verified by human:linus-mcmanamey"));
    repo.run(&["knowledge", "refresh"]);
    let f = front(&repo, "sdlc/knowledge/features/feat.md");
    assert_eq!((f["status"].clone(), f["verified"].as_array().unwrap().len()), (json!("stable"), 1));
    k::publish(&repo.ctx, &feature, "process:sdlc-test").unwrap();
    let f = front(&repo, "sdlc/knowledge/features/feat.md");
    assert_eq!(f["verified"].as_array().unwrap().iter().map(|v| v["by"].as_str().unwrap()).collect::<Vec<_>>(), ["human:linus-mcmanamey", "process:sdlc-test"]);
    let path = "sdlc/knowledge/features/feat.md";
    repo.write(path, &repo.read(path).replace("status: stable", "status: draft"));
    k::publish(&repo.ctx, &feature, "process:sdlc-test").unwrap();
    let f = front(&repo, path);
    assert_eq!((f["status"].clone(), f["verified"].as_array().unwrap().len()), (json!("draft"), 3));
    let intent = repo.read("sdlc/feat/intent.md").replacen("## Constraints\nc", "## Constraints\nc2", 1);
    repo.write("sdlc/feat/intent.md", &intent);
    repo.commit_all("intent");
    repo.place_graph();
    repo.run(&["knowledge", "refresh"]);
    let f = front(&repo, path);
    assert_eq!((f["status"].clone(), f["verified"].as_array().unwrap().len()), (json!("draft"), 3));
    k::publish(&repo.ctx, &feature, "human:someone").unwrap();
    let f = front(&repo, path);
    assert_eq!((f["status"].clone(), f["verified"].as_array().unwrap().len()), (json!("stable"), 4));
    std::fs::remove_dir_all(repo.path("sdlc/knowledge")).unwrap();
    assert_eq!(k::publish(&repo.ctx, &feature, "Linus McManamey").unwrap()["ok"], true);
    assert!(repo.path(path).exists());
}

#[test]
fn check_separates_conformance_policy_trust() {
    let (repo, _) = refreshed();
    assert_eq!(repo.run(&["knowledge", "check"])["ok"], true);
    let dump = |v: Value| k::dump_frontmatter(v.as_object().unwrap());
    repo.write(
        "sdlc/knowledge/features/odd.md",
        &(dump(
            json!({"type": "Runbook Thing", "title": "Odd", "mystery": 3, "generated": {"by": "x/1", "at": "2026-01-01T00:00:00Z"}, "source_commit": "abc"}),
        ) + "\n# Odd\nsee [gone](/features/nowhere.md)\n"),
    );
    repo.write("sdlc/knowledge/features/bare.md", "# no frontmatter\n");
    repo.write("sdlc/knowledge/features/broken.md", "---\n[[[\n---\nbody\n");
    repo.write("sdlc/knowledge/features/notype.md", "---\ntype: \ntitle: T\n---\nbody\n");
    repo.write("sdlc/knowledge/features/forged.md", &(dump(json!({"type": "Feature", "title": "Forged", "status": "draft", "generated": {"by": "x/1", "at": "2026-01-01T00:00:00Z"}, "verified": [{"by": "human:boss", "at": "2026-01-02T00:00:00Z"}], "source_commit": "abc"})) + "\nbody\n"));
    repo.write("sdlc/knowledge/features/old.md", &(dump(json!({"type": "Feature", "title": "Old", "status": "stable", "generated": {"by": "x/1", "at": "2026-01-01T00:00:00Z"}, "verified": {"by": "process:ci", "at": "2026-01-02T00:00:00Z"}, "stale_after": "2026-01-03T00:00:00Z", "source_commit": "abc"})) + "\nbody\n"));
    repo.write("sdlc/knowledge/features/untitled.md", "---\ntype: Feature\n---\nbody\n");
    let out = repo.run(&["knowledge", "check"]);
    assert_eq!(out["ok"], false);
    let mut conf: Vec<String> = out["conformance"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().split(':').next().unwrap().to_owned()).collect();
    conf.sort();
    assert_eq!(conf, ["features/bare.md", "features/broken.md", "features/notype.md"]);
    let policy: std::collections::BTreeSet<String> =
        out["policy"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().split(':').next().unwrap().to_owned()).collect();
    assert_eq!(policy.into_iter().collect::<Vec<_>>(), ["features/forged.md", "features/old.md", "features/untitled.md"]);
    assert_eq!(out["trust"], json!({"unverified": 11, "machine-confirmed": 1, "human-reviewed": 2}));
    assert!(out["reason"].as_str().unwrap().starts_with("3 conformance finding"));
    for name in ["bare", "broken", "notype", "forged", "old", "untitled", "odd"] {
        std::fs::remove_file(repo.path(&format!("sdlc/knowledge/features/{name}.md"))).unwrap();
    }
    assert_eq!(repo.run(&["knowledge", "check"])["ok"], true);
}

#[test]
fn status_reports_behind_and_clean_cadence() {
    let (repo, _) = refreshed();
    let out = repo.run(&["knowledge", "status"]);
    assert_eq!((out["ok"].clone(), out["rebuild"].clone(), out["reasons"].clone()), (json!(true), json!("incremental"), json!([])), "{out}");
    assert_eq!(out["graph"], json!({"commit": repo.head(), "behind": 0}));
    assert_eq!(
        (out["bundle"]["commit"].clone(), out["bundle"]["behind"].clone(), out["bundle"]["concepts"].clone(), out["bundle"]["draft"].clone()),
        (json!(repo.head()), json!(0), json!(10), json!(9))
    );
    repo.write("src/app/util.py", "# changed\n");
    repo.commit_all("one");
    let out = repo.run(&["knowledge", "status"]);
    assert_eq!((out["ok"].clone(), out["graph"]["behind"].clone(), out["bundle"]["behind"].clone()), (json!(true), json!(1), json!(1)));
    repo.write("src/app/util.py", "# changed twice\n");
    repo.commit_all("two");
    let out = repo.run(&["knowledge", "status"]);
    assert_eq!((out["ok"].clone(), out["rebuild"].clone()), (json!(false), json!("incremental")), "being behind never forces a clean rebuild");
    let reasons: Vec<&str> = out["reasons"].as_array().unwrap().iter().map(|r| r.as_str().unwrap()).collect();
    assert!(
        reasons.iter().any(|r| r.contains("bundle") && r.contains("2 commits")) && reasons.iter().any(|r| r.starts_with("graph is 2 commits behind")),
        "{reasons:?}"
    );
    let out = repo.run(&["knowledge", "refresh"]);
    assert_eq!(out["rebuild"], "incremental");
    assert_eq!(sdlc::graph::built_at(&repo.read(".sdlc/graph.json")), Some(repo.head()), "the refresh rebuilt the graph at HEAD");
    let state = repo.json("sdlc/knowledge/.state.json");
    assert!(state["updates"].as_i64().unwrap() > 1 && state["commit"] == json!(repo.head()), "{state}");
    let out = repo.run(&["knowledge", "status"]);
    assert_eq!((out["ok"].clone(), out["graph"]["behind"].clone(), out["bundle"]["behind"].clone()), (json!(true), json!(0), json!(0)));
    let mut st = state.clone();
    st["updates"] = json!(5);
    repo.write("sdlc/knowledge/.state.json", &st.to_string());
    let out = repo.run(&["knowledge", "status"]);
    assert!(out["ok"] == false && out["rebuild"] == "clean" && out["reasons"].as_array().unwrap().iter().any(|r| r.as_str().unwrap().contains("5 refreshes")));
    repo.run(&["knowledge", "refresh"]);
    assert_eq!(repo.json("sdlc/knowledge/.state.json")["updates"], 1);
}

#[test]
fn linked_worktree_bootstrap_removes_the_shared_block() {
    let mut repo = Repo::new();
    repo.knowledge();
    repo.write(".git/hooks/post-commit", &format!("{GORTEX_BLOCK}{OLD_BLOCK}"));
    let wt = repo.tmp.path().join("wt");
    repo.git(&["worktree", "add", "-q", "--detach", wt.to_str().unwrap(), "HEAD"]);
    let ctx = sdlc::project::Ctx::new(&wt, repo.ctx.env.clone());
    let out = Value::Object(sdlc::cli::main(&["knowledge", "bootstrap"], &ctx).unwrap());
    assert!(out["ok"] == true && out["removed_post_commit"] == true, "{out}");
    assert_eq!(repo.read(".git/hooks/post-commit"), GORTEX_BLOCK);
    repo.git(&["worktree", "remove", "--force", wt.to_str().unwrap()]);
}

#[test]
fn linked_worktree_bootstrap_builds_graph_and_bundle() {
    let mut repo = Repo::new();
    repo.knowledge();
    let wt = repo.tmp.path().join("wt2");
    repo.git(&["worktree", "add", "-q", "--detach", wt.to_str().unwrap(), "HEAD"]);
    let ctx = sdlc::project::Ctx::new(&wt, repo.ctx.env.clone());
    let out = Value::Object(sdlc::cli::main(&["knowledge", "bootstrap"], &ctx).unwrap());
    let st = states(&out);
    assert!(out["ok"] == true && !st.contains_key("hooks") && st["graph"] == "built" && st["bundle"] == "built", "{out}");
    repo.git(&["worktree", "remove", "--force", wt.to_str().unwrap()]);
}

#[test]
fn status_reports_unknown_history_and_corrupt_state() {
    let (repo, _) = refreshed();
    let path = "sdlc/knowledge/.state.json";
    let mut state = repo.json(path);
    state["commit"] = json!("0123456789abcdef0123456789abcdef01234567");
    repo.write(path, &state.to_string());
    let out = repo.run(&["knowledge", "status"]);
    assert!(out["ok"] == false && out["bundle"]["behind"].is_null());
    assert!(out["reasons"].as_array().unwrap().iter().any(|r| r.as_str().unwrap().contains("not in this repository's history")));
    repo.write(path, "{not json");
    let out = repo.run(&["knowledge", "status"]);
    assert!(out["reasons"].as_array().unwrap().iter().any(|r| r.as_str().unwrap().contains(".state.json") && r.as_str().unwrap().contains("unreadable")));
    let start = sdlc::hooks::session_start(&json!({"cwd": repo.root}), &repo.ctx).unwrap().unwrap();
    assert_eq!(start["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert_eq!(repo.run(&["knowledge", "refresh"])["ok"], true);
    assert_eq!(repo.json(path)["commit"], repo.head());
}

#[test]
fn bundle_setting_is_validated_before_it_reaches_a_hook_or_path() {
    let mut repo = Repo::new();
    repo.knowledge();
    for bad in ["k'; echo PWNED > /tmp/pwned; :'", "../outside", "/abs/path", "a\"b", "x$y"] {
        repo.toml_config(&[("knowledge", &[("bundle", json!(bad))])]);
        let out = repo.run(&["knowledge", "bootstrap"]);
        assert!(out["ok"] == false && out["reason"].as_str().unwrap().contains("[knowledge] bundle"), "{bad}");
        assert!(!repo.path(".git/hooks/post-commit").exists() || !repo.read(".git/hooks/post-commit").contains("PWNED"));
    }
    repo.toml_config(&[("knowledge", &[("bundle", json!("docs/knowledge"))])]);
    assert_eq!(repo.run(&["knowledge", "bootstrap"])["ok"], true);
    assert!(repo.path("docs/knowledge/index.md").exists());
    assert_eq!(k::shell_word("a\"b$c`d\\e"), "\"a\\\"b\\$c\\`d\\\\e\"");
}

#[test]
fn signature_notices_a_removed_builder_key() {
    let (repo, _) = refreshed();
    let lessons = repo.read("sdlc/lessons.md").replace(
        "- 2026-09-08: rollback rehearsal ran in the working checkout; now fixed by rehearsing in a worktree per deploy.rehearse\n",
        "- 2026-09-08: something unrelated entirely\n",
    );
    repo.write("sdlc/lessons.md", &lessons);
    repo.commit_all("lesson no longer supersedes");
    repo.place_graph();
    repo.run(&["knowledge", "refresh"]);
    assert!(!front(&repo, "sdlc/knowledge/lessons/2026-09-08-1.md").contains_key("supersedes"));
}

#[test]
fn unreadable_frontmatter_is_regenerated_not_published_over() {
    let (repo, _) = refreshed();
    let path = "sdlc/knowledge/features/feat.md";
    repo.write(path, "---\ntype: Feature\n[[[\n---\nbody\n");
    assert_eq!(repo.run(&["knowledge", "refresh"])["ok"], true);
    assert!(!repo.read(path).contains("_raw"));
    repo.write(path, "---\ntype: Feature\n[[[\n---\nbody\n");
    let out = k::publish(&repo.ctx, &repo.path("sdlc/feat"), "human:x").unwrap();
    let f = front(&repo, path);
    assert!(out["ok"] == true && !f.contains_key("_raw") && f["verified"].as_array().unwrap().last().unwrap()["by"] == "human:x" && f["status"] == "stable");
}

#[test]
fn bootstrap_archify_step_skips_installs_and_reports() {
    let mut repo = Repo::new();
    repo.on("SDLC_KNOWLEDGE");
    let tools = repo.docs_tools();
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert_eq!(*step(&out, "archify"), json!({"name": "archify", "state": "present", "detail": "Archify skill 2.17.0-dev.1"}));
    tools.uninstall("archify");
    tools.uninstall("node");
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert_eq!(step(&out, "archify")["state"], "skipped", "{out}");
    let detail = step(&out, "archify")["detail"].as_str().unwrap().to_owned();
    assert!(detail.contains("node >= 18") && detail.contains("npx -y skills add tt-a1i/archify"));
    assert_eq!(states(&out)["graph"], "present");
    tools.install("node", common::FAKE_NODE);
    let out = repo.run(&["knowledge", "bootstrap", "check"]);
    assert!(
        out["ok"] == false
            && step(&out, "archify")["state"] == "missing"
            && step(&out, "archify")["detail"].as_str().unwrap().contains("npx -y skills add tt-a1i/archify")
    );
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert!(out["ok"] == true && step(&out, "archify")["state"] == "skipped" && step(&out, "archify")["detail"].as_str().unwrap().contains("auto_install"));
    assert!(!tools.calls().iter().any(|c| c.starts_with("npx")));
    repo.toml_config(&[("knowledge", &[("auto_install", json!(true))])]);
    tools.uninstall("npx");
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert!(
        out["ok"] == false && step(&out, "archify")["state"] == "failed" && step(&out, "archify")["detail"].as_str().unwrap().contains("npx not found"),
        "{out}"
    );
    assert!(
        out["reason"].as_str().unwrap().starts_with("bootstrap step archify failed")
            && states(&out)["graph"] == "present"
            && states(&out)["bundle"] == "present"
    );
    tools.install("npx", common::FAKE_NPX);
    let out = repo.run(&["knowledge", "bootstrap"]);
    assert_eq!(*step(&out, "archify"), json!({"name": "archify", "state": "installed", "detail": "Archify skill 2.17.0-dev.1"}));
    assert!(tools.calls().contains(&"npx -y skills add tt-a1i/archify --skill archify --agent claude-code --global --copy --yes".to_owned()));
    repo.ctx.env.set("SDLC_DOCS", "off");
    assert_eq!(*step(&repo.run(&["knowledge", "bootstrap"]), "archify"), json!({"name": "archify", "state": "skipped", "detail": "docs disabled"}));
}

#[test]
fn status_reports_archify_version() {
    let (mut repo, _) = refreshed();
    repo.on("SDLC_DOCS");
    let tools = repo.sandbox();
    common::install_fake_archify(&tools.config_dir);
    let out = repo.run(&["knowledge", "status"]);
    assert_eq!(out["archify"], json!({"installed": true, "version": "2.17.0-dev.1", "min_version": "2.17"}));
    repo.toml_config(&[("docs", &[("min_version", json!("3.0"))])]);
    assert!(repo.run(&["knowledge", "status"])["notes"].as_array().unwrap().contains(&json!("archify 2.17.0-dev.1 is older than [docs] min_version 3.0")));
    tools.uninstall("archify");
    assert_eq!(repo.run(&["knowledge", "status"])["archify"], json!({"installed": false, "version": null, "min_version": "3.0"}));
}

#[test]
fn feature_concept_lists_documents() {
    let (mut repo, _) = refreshed();
    let concept = "sdlc/knowledge/features/feat.md";
    assert!(repo.read(concept).contains("# Documents\n- none\n"));
    let humans: Vec<Value> =
        front(&repo, concept)["verified"].as_array().unwrap().iter().filter(|v| v["by"].as_str().unwrap().starts_with("human:")).cloned().collect();
    repo.on("SDLC_DOCS");
    repo.enable("docs", "enabled");
    let tools = repo.sandbox();
    tools.install("node", common::FAKE_NODE);
    common::install_fake_archify(&tools.config_dir);
    repo.write("sdlc/feat/docs/plan.json", "{\"meta\": {\"title\": \"plan\"}}\n");
    assert_eq!(repo.run(&["docs", "render", "plan"])["ok"], true);
    repo.run(&["knowledge", "refresh"]);
    assert!(repo.read(concept).contains("# Documents\n- plan: sdlc/feat/docs/plan.html (9/9 showcase, 0 errors, 0 warnings)\n"));
    let now: Vec<Value> =
        front(&repo, concept)["verified"].as_array().unwrap().iter().filter(|v| v["by"].as_str().unwrap().starts_with("human:")).cloned().collect();
    assert_eq!(now, humans);
}

#[test]
fn refresh_accepts_a_node_whose_source_location_is_null() {
    let (repo, _) = refreshed();
    let mut graph = repo.json(".sdlc/graph.json");
    for n in graph["nodes"].as_array_mut().unwrap() {
        if n["id"] == "src_app_core_stop" {
            n["source_location"] = Value::Null;
        }
    }
    repo.write(".sdlc/graph.json", &graph.to_string());
    assert_eq!(repo.run(&["knowledge", "refresh"])["ok"], true);
    let page = repo.read("sdlc/knowledge/modules/core-py.md");
    assert!(page.contains("stop() (src/app/core.py)") && !page.contains("None"));
}

#[test]
fn status_ignores_bundle_only_commits_for_the_graph() {
    let (repo, _) = refreshed();
    repo.commit_all("bootstrap output");
    repo.place_graph();
    for i in 0..2 {
        repo.write("sdlc/knowledge/log.md", &format!("# log {i}\n"));
        repo.commit_all(&format!("knowledge: refresh {i}"));
    }
    let out = repo.run(&["knowledge", "status"]);
    assert_eq!(out["graph"]["behind"], 0, "{out}");
    repo.write("src/app/util.py", "# changed\n");
    repo.commit_all("code");
    assert_eq!(repo.run(&["knowledge", "status"])["graph"]["behind"], 1);
}

#[test]
fn entry_verdict_carries_knowledge_note() {
    let mut repo = Repo::new();
    repo.accepted_intent();
    repo.knowledge();
    let out = repo.run(&["design", "new"]);
    assert!(out["ok"] == true && out["knowledge"]["ok"] == false && out["knowledge"]["reason"].as_str().unwrap().contains("missing"), "{out}");
    assert_eq!(out["knowledge"]["next"], "sdlc knowledge bootstrap");
    assert_eq!(repo.run(&["knowledge", "bootstrap"])["ok"], true);
    assert!(repo.run(&["design", "new"]).get("knowledge").is_none());
}

#[test]
fn session_start_context_lists_steps() {
    let mut repo = Repo::new();
    repo.knowledge();
    let payload = json!({"hook_event_name": "SessionStart", "cwd": repo.root});
    let out = sdlc::hooks::session_start(&payload, &repo.ctx).unwrap().unwrap();
    let text = out["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_owned();
    assert!(text.contains("graph: missing") && text.contains("sdlc knowledge bootstrap") && text.contains("archify: skipped"), "{text}");
    assert!(!repo.path(".git/hooks/post-commit").exists());
    repo.toml_config(&[("knowledge", &[("auto_install", json!(true))])]);
    let text = sdlc::hooks::session_start(&payload, &repo.ctx).unwrap().unwrap()["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_owned();
    assert!(text.contains("graph: built") && text.contains("bundle: built") && text.contains("sdlc/knowledge/index.md"), "{text}");
    assert!(!repo.path(".git/hooks/post-commit").exists());
    let text = sdlc::hooks::session_start(&payload, &repo.ctx).unwrap().unwrap()["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_owned();
    assert!(text.contains("all present") && text.contains("sdlc knowledge status") && !text.contains("graphify query"), "{text}");
}

#[test]
fn session_start_removes_the_old_block_without_auto_install() {
    let mut repo = Repo::new();
    repo.knowledge();
    let payload = json!({"cwd": repo.root});
    repo.toml_config(&[("knowledge", &[("auto_install", json!(true))])]);
    sdlc::hooks::session_start(&payload, &repo.ctx).unwrap();
    repo.toml_config(&[("knowledge", &[("auto_install", json!(false))])]);
    repo.write(".git/hooks/post-commit", &format!("#!/bin/sh\n{OLD_BLOCK}"));
    let text = sdlc::hooks::session_start(&payload, &repo.ctx).unwrap().unwrap()["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_owned();
    assert_eq!(repo.read(".git/hooks/post-commit"), "#!/bin/sh\n");
    assert!(text.contains("all present") && text.contains("Removed the old sdlc post-commit block"), "{text}");
}

/// The bundle refreshes at stage boundaries, so a commit between them is never worth a staleness note.
#[test]
fn post_bash_says_nothing_after_commits() {
    let mut repo = Repo::new();
    repo.knowledge();
    repo.accepted_plan();
    repo.run(&["knowledge", "bootstrap"]);
    repo.run(&["knowledge", "refresh"]);
    let bash = |c: &str| json!({"tool_name": "Bash", "tool_input": {"command": c}});
    for n in 0..3 {
        repo.write(&format!("f{n}.py"), "def f():\n    return 1\n");
        repo.commit_all(&format!("c{n}"));
    }
    assert!(sdlc::hooks::post_bash(&bash("git -c user.name=t commit -qm done"), &repo.ctx).unwrap().is_none());
}

#[test]
fn post_edit_names_module_concepts() {
    let (repo, _) = refreshed();
    let edit = |p: &str| json!({"tool_name": "Edit", "tool_input": {"file_path": repo.path(p)}});
    let text =
        sdlc::hooks::post_edit(&edit("src/web/api.py"), &repo.ctx).unwrap().unwrap()["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_owned();
    assert!(text.contains("sdlc/knowledge/modules/api-py.md") && text.contains("plan.md") && !text.contains("modules/core-py.md"), "{text}");
    let shared =
        sdlc::hooks::post_edit(&edit("src/app/util.py"), &repo.ctx).unwrap().unwrap()["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_owned();
    assert!(shared.contains("modules/core-py.md") && shared.contains("modules/fmt.md"));
    let mut again = edit("src/web/api.py");
    again["session_id"] = json!("s1");
    assert!(sdlc::hooks::post_edit(&again, &repo.ctx).unwrap().is_some());
    assert!(sdlc::hooks::post_edit(&again, &repo.ctx).unwrap().is_none());
}

#[test]
fn knowledge_refresh_is_a_boundary_that_commits_only_the_bundle() {
    let (mut repo, _) = refreshed();
    repo.on("SDLC_CHECKPOINT");
    repo.commit_all("seed bundle");
    repo.write("sdlc/lessons.md", &(repo.read("sdlc/lessons.md") + "- 2026-09-10: a lesson the refresh picks up\n"));
    repo.write("sdlc/feat/notes.md", "pending\n");
    let out = repo.run(&["knowledge", "refresh"]);
    assert_eq!(out["checkpoint"]["committed"], true, "{out}");
    assert!(repo.git(&["log", "-1", "--format=%s"]).starts_with("knowledge: refresh — sdlc/knowledge"));
    let files = repo.git(&["show", "--name-only", "--format=", "HEAD"]);
    assert!(files.lines().all(|f| f.starts_with("sdlc/knowledge/")), "{files}");
    let out = repo.run(&["maintain", "lesson", "cache bug"]);
    assert!(out["ok"] == true && out["refresh"]["ok"] == true, "{out}");
    assert!(repo.git(&["log", "-1", "--format=%s"]).starts_with("maintain: lesson — lessons.md"));
}

#[test]
fn accept_publishes_feature_concept() {
    let mut repo = Repo::new();
    repo.knowledge();
    let out = repo.run(&["plan", "new", "Feat"]);
    assert!(out["ok"] == true && out["knowledge"]["ok"] == true && out["knowledge"]["mode"] == "install", "{out}");
    repo.fill("sdlc/feat/intent.md", common::INTENT_BODY);
    let out = repo.run(&["plan", "accept"]);
    assert_eq!(out["knowledge"]["actor"], "process:sdlc-plan");
    assert_ne!(front(&repo, "sdlc/knowledge/features/feat.md")["status"], "stable");
    repo.run(&["design", "new"]);
    repo.fill("sdlc/feat/spec.md", common::SPEC_BODY);
    assert_eq!(repo.run(&["design", "accept"])["knowledge"]["actor"], "process:sdlc-design");
    repo.run(&["build", "new"]);
    repo.fill("sdlc/feat/plan.md", common::PLAN_BODY);
    let out = repo.run(&["build", "accept"]);
    assert!(out["knowledge"]["actor"] == "human:t" && out["approved"]["files"] == 2 && out["approved"]["steps"] == 1);
    let f = front(&repo, "sdlc/knowledge/features/feat.md");
    assert_eq!(f["status"], "stable");
    assert_eq!(
        f["verified"].as_array().unwrap().iter().map(|v| v["by"].as_str().unwrap()).collect::<Vec<_>>(),
        ["process:sdlc-plan", "process:sdlc-design", "human:t"]
    );
    assert!(f["tags"].as_array().unwrap().contains(&json!("accepted")));
}

#[test]
fn test_run_adds_knowledge_result_and_process_verified() {
    let mut repo = Repo::new();
    repo.knowledge();
    repo.accepted_plan();
    repo.cycle("1");
    repo.build_out();
    let out = repo.run(&["test", "run"]);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["results"], json!([{"name": "test", "exit": 0}, {"name": "knowledge", "exit": 0}]));
    let tail = repo.json("sdlc/feat/test-report.json")["results"][1]["tail"].as_str().unwrap().to_owned();
    assert!(tail.contains("conformance") && tail.contains("trust: {'unverified': "), "the row reads as the Python runtime wrote it: {tail}");
    let f = front(&repo, "sdlc/knowledge/features/feat.md");
    assert!(f["verified"].as_array().unwrap().iter().any(|v| v["by"] == "process:sdlc-test"));
    assert_eq!(f["status"], "stable");
}

#[test]
fn pr_body_has_knowledge_section() {
    let mut repo = Repo::new();
    repo.knowledge();
    repo.accepted_plan();
    repo.run(&["deploy", "pr"]);
    let section = |r: &Repo| r.read("sdlc/feat/pr-body.md").split("### Knowledge").nth(1).unwrap().to_owned();
    assert!(section(&repo).contains("no knowledge changes"));
    repo.git(&["branch", "-m", "main", "trunk"]);
    repo.run(&["deploy", "pr"]);
    assert!(section(&repo).contains("diff unavailable"));
    repo.git(&["branch", "-m", "trunk", "main"]);
    repo.git(&["checkout", "-qb", "feature"]);
    repo.run(&["knowledge", "bootstrap"]);
    repo.commit_all("bundle");
    repo.run(&["deploy", "pr"]);
    let text = section(&repo);
    assert!(text.contains("sdlc/knowledge/index.md") && text.contains("sdlc/knowledge/features/feat.md"), "{text}");
}

/// The Knowledge section diffs against `[knowledge] pack_base`, not a hardcoded `main`.
#[test]
fn pr_body_diffs_the_bundle_against_pack_base() {
    let mut repo = Repo::new();
    repo.knowledge();
    repo.accepted_plan();
    repo.git(&["branch", "-m", "main", "trunk"]);
    repo.toml_config(&[("knowledge", &[("pack_base", json!("trunk"))])]);
    repo.run(&["deploy", "pr"]);
    let text = repo.read("sdlc/feat/pr-body.md").split("### Knowledge").nth(1).unwrap().to_owned();
    assert!(text.contains("against trunk") && !text.contains("diff unavailable"), "{text}");
}

/// git runs an old install's post-commit block in the checkout it committed in; CLAUDE_PROJECT_DIR (the session's root)
/// never redirects it. The hook refreshes nothing any more: it removes that block.
#[test]
fn post_commit_cleans_up_the_checkout_git_ran_in() {
    let mut repo = Repo::new();
    repo.knowledge();
    repo.on("SDLC_CHECKPOINT");
    repo.write(".sdlc.toml", "");
    repo.commit_all("config");
    assert_eq!(repo.run(&["knowledge", "bootstrap"])["ok"], true);
    repo.commit_all("bootstrap output");
    repo.write("src/a.py", "def a():\n    return 1\n");
    repo.commit_all("code");
    repo.write(".git/hooks/post-commit", &format!("#!/bin/sh\n{OLD_BLOCK}"));
    let elsewhere = repo.tmp.path().join("session-root");
    std::fs::create_dir_all(&elsewhere).unwrap();
    repo.ctx.env.set("CLAUDE_PROJECT_DIR", elsewhere.to_str().unwrap());
    assert_eq!(sdlc::hooks::entry_for("post-commit", "", &repo.ctx), None);
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "code", "no refresh commit");
    assert_eq!(repo.read(".git/hooks/post-commit"), "#!/bin/sh\n");
}

/// A pack rebuilds `.sdlc/graph.json` at HEAD on demand; the bundle, built from an earlier graph of the same history, is
/// behind (refreshed at the next boundary), not missing.
#[test]
fn bootstrap_check_keeps_a_bundle_behind_a_rebuilt_graph_present() {
    let (repo, _) = refreshed();
    repo.write("src/app/util.py", "# changed\n");
    repo.commit_all("code");
    repo.place_graph();
    let out = repo.run(&["knowledge", "bootstrap", "check"]);
    assert_eq!(states(&out)["bundle"], "present", "{out}");
    let path = "sdlc/knowledge/.state.json";
    let mut state = repo.json(path);
    state["graph_commit"] = json!("0123456789abcdef0123456789abcdef01234567");
    repo.write(path, &state.to_string());
    let _ = std::fs::remove_file(repo.path(".sdlc/knowledge-checked.json"));
    let out = repo.run(&["knowledge", "bootstrap", "check"]);
    assert_eq!(states(&out)["bundle"], "missing", "a bundle from a graph outside this history is rebuilt: {out}");
}

/// Exempt paths outside the repository (an absolute SDLC_HOME or `[checkpoint] paths` entry) are dropped, so git can
/// still count how far behind each index is.
#[test]
fn exempt_paths_outside_the_repo_are_dropped() {
    let (mut repo, _) = refreshed();
    let outside = repo.tmp.path().join("elsewhere");
    repo.write(".sdlc.toml", &format!("[checkpoint]\npaths = [\"{}\", \"{}/notes.md\"]\n", outside.display(), repo.root.display()));
    repo.commit_all("config");
    let exempt = sdlc::knowledge::exempt_paths(&repo.ctx).unwrap();
    assert!(exempt.iter().all(|p| !p.starts_with('/')) && exempt.contains(&"notes.md".to_owned()), "{exempt:?}");
    let out = repo.run(&["knowledge", "status"]);
    assert!(out["bundle"]["behind"].is_number() && out["graph"]["behind"].is_number(), "{out}");
    assert!(!out["reasons"].to_string().contains("not in this repository's history"), "{out}");
    repo.ctx.env.set("SDLC_HOME", outside.to_str().unwrap());
    let exempt = sdlc::knowledge::exempt_paths(&repo.ctx).unwrap();
    assert!(exempt.iter().all(|p| !p.starts_with('/') && !p.starts_with("..")), "{exempt:?}");
}

/// A start marker with no end marker is not a block: nothing is removed, and nothing is reported removed.
#[test]
fn remove_block_reports_only_a_real_removal() {
    let mut repo = Repo::new();
    repo.knowledge();
    let broken = format!("{GORTEX_BLOCK}# sdlc-knowledge-start\necho half a block\n");
    repo.write(".git/hooks/post-commit", &broken);
    assert!(!sdlc::knowledge::remove_block(&repo.ctx).unwrap());
    assert_eq!(repo.read(".git/hooks/post-commit"), broken);
    assert_eq!(repo.run(&["knowledge", "bootstrap"])["removed_post_commit"], false);
}

/// A `[maintain] metrics` path outside the repository is dropped too: git refuses it, which would force a clean rebuild.
#[test]
fn exempt_paths_drop_an_out_of_repo_metrics_file() {
    let (repo, _) = refreshed();
    let outside = repo.tmp.path().join("metrics.jsonl");
    repo.write(".sdlc.toml", &format!("[maintain]\nmetrics = \"{}\"\n", outside.display()));
    repo.commit_all("config");
    let exempt = sdlc::knowledge::exempt_paths(&repo.ctx).unwrap();
    assert!(exempt.iter().all(|p| !p.starts_with('/')), "{exempt:?}");
    let out = repo.run(&["knowledge", "status"]);
    assert!(out["bundle"]["behind"].is_number() && out["graph"]["behind"].is_number(), "{out}");
    repo.write(".sdlc.toml", &format!("[maintain]\nmetrics = \"{}/ops/metrics.jsonl\"\n", repo.root.display()));
    let exempt = sdlc::knowledge::exempt_paths(&repo.ctx).unwrap();
    assert!(exempt.contains(&"ops/metrics.jsonl".to_owned()), "{exempt:?}");
}

/// A post-commit hook symlinked into a shared hooks repo is edited through the link: the link stays, the target changes.
#[test]
fn remove_block_writes_through_a_symlinked_hook() {
    let mut repo = Repo::new();
    repo.knowledge();
    let shared = repo.tmp.path().join("shared-post-commit");
    std::fs::write(&shared, format!("{GORTEX_BLOCK}{OLD_BLOCK}")).unwrap();
    let hook = repo.path(".git/hooks/post-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&shared, &hook).unwrap();
    assert!(sdlc::knowledge::remove_block(&repo.ctx).unwrap());
    assert!(std::fs::symlink_metadata(&hook).unwrap().file_type().is_symlink(), "the link survives");
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), GORTEX_BLOCK);
}

/// An old block in a hook bootstrap cannot rewrite is reported, not fatal: the install run still returns its steps.
#[test]
fn bootstrap_survives_an_unwritable_hook_with_an_old_block() {
    let mut repo = Repo::new();
    repo.knowledge();
    repo.write(".git/hooks/post-commit", &format!("{GORTEX_BLOCK}{OLD_BLOCK}"));
    let dir = repo.path(".git/hooks");
    let chmod = |mode: &str| std::process::Command::new("chmod").args([mode, dir.to_str().unwrap()]).status().unwrap();
    chmod("555");
    let out = repo.run(&["knowledge", "bootstrap"]);
    chmod("755");
    assert!(out["steps"].is_array(), "{out}");
    assert_eq!(out["removed_post_commit"], false, "{out}");
    assert!(out["notes"].to_string().contains("post-commit"), "{out}");
}

#[test]
fn status_names_an_unreadable_concept_instead_of_counting_it() {
    let (repo, _tools) = refreshed();
    let bad = repo.path("sdlc/knowledge/lessons/broken.md");
    std::fs::write(&bad, [0xff, 0xfe, 0x00, 0x80]).unwrap();
    let out = repo.run(&["knowledge", "status"]);
    assert_eq!(out["ok"], false, "{out}");
    assert!(out["reason"].as_str().unwrap().contains("broken.md"), "{out}");
}

#[test]
fn refresh_refuses_a_source_it_cannot_read_instead_of_hashing_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let (repo, _tools) = refreshed();
    let src = repo.path("src/app/core.py");
    std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&src).is_ok() {
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o644)).unwrap();
        return; // running as root: nothing is unreadable
    }
    let out = repo.run(&["knowledge", "refresh"]);
    std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(out["ok"], false, "{out}");
    assert!(out["reason"].as_str().unwrap().contains("src/app/core.py"), "{out}");
}

#[test]
fn hub_slug_collisions_take_a_hash_of_the_node_id() {
    let mut repo = Repo::new();
    let _tools = repo.knowledge();
    repo.accepted_plan();
    seed_sources(&repo);
    assert_eq!(repo.run(&["knowledge", "bootstrap"])["ok"], true);
    let node = |id: &str, label: &str, file: &str| json!({"id": id, "label": label, "community": file, "community_name": file, "source_file": file, "source_location": "L1", "_origin": "ast", "file_type": "code"});
    let link = |s: &str, t: &str| json!({"source": s, "target": t, "relation": "calls", "confidence": "EXTRACTED"});
    let graph = json!({
        "directed": false, "multigraph": false, "graph": {}, "built_at_commit": repo.head(),
        "nodes": [node("a_run", "run()", "src/app/core.py"), node("b_run", "run()", "src/app/util.py"), node("c_x", "x()", "src/web/api.py")],
        "links": [link("c_x", "a_run"), link("b_run", "a_run"), link("c_x", "a_run"), link("c_x", "b_run")],
    });
    repo.write(".sdlc/graph.json", &graph.to_string());
    let out = repo.run(&["knowledge", "refresh"]);
    assert_eq!(out["ok"], true, "{out}");
    let suffix: String = sdlc::docs::sha256(b"b_run").chars().take(6).collect();
    let hubs: Vec<String> = md_names(&repo).into_iter().filter(|n| n.starts_with("hubs/") && !n.ends_with("index.md")).collect();
    assert_eq!(hubs, [format!("hubs/run-{suffix}.md"), "hubs/run.md".to_owned(), "hubs/x.md".to_owned()]);
}

#[test]
fn modules_hubs_documents_gortex_and_the_pointer_are_opt_in() {
    let mut repo = Repo::new();
    let conf = sdlc::project::config(&repo.ctx).unwrap();
    assert_eq!((conf["knowledge"]["modules"].clone(), conf["knowledge"]["hubs"].clone()), (json!(false), json!(false)));
    assert_eq!(conf["knowledge"]["claude_md_pointer"], false);
    assert_eq!((conf["docs"]["enabled"].clone(), conf["gortex"]["enabled"].clone()), (json!(false), json!(false)));
    repo.on("SDLC_KNOWLEDGE");
    repo.on("SDLC_DOCS");
    repo.on("SDLC_GORTEX");
    repo.sandbox();
    repo.accepted_plan();
    seed_sources(&repo);
    let boot = repo.run(&["knowledge", "bootstrap"]);
    assert_eq!(boot["ok"], true, "{boot}");
    for name in ["archify", "claude_md", "gortex", "gortex_setup", "gortex_track"] {
        assert_eq!(step(&boot, name)["state"], "skipped", "{name}: {boot}");
    }
    assert!(!repo.path("CLAUDE.md").exists());
    repo.place_graph();
    let out = repo.run(&["knowledge", "refresh"]);
    assert_eq!(out["ok"], true, "{out}");
    let names = md_names(&repo);
    assert!(names.iter().all(|n| !n.starts_with("modules/") && !n.starts_with("hubs/") || n.ends_with("index.md")), "{names:?}");
    assert!(names.contains(&"features/feat.md".to_owned()), "{names:?}");
    assert_eq!(repo.run(&["docs", "check", "plan"])["skipped"], "docs disabled");
    // An explicit setting is respected.
    repo.write(".sdlc.toml", "[knowledge]\nmodules = true\nhubs = true\n");
    assert_eq!(repo.run(&["knowledge", "refresh"])["ok"], true);
    let names = md_names(&repo);
    assert!(names.iter().any(|n| n.starts_with("modules/") && !n.ends_with("index.md")), "{names:?}");
    assert!(names.iter().any(|n| n.starts_with("hubs/") && !n.ends_with("index.md")), "{names:?}");
}

#[test]
fn refresh_refuses_an_unreadable_lessons_md_instead_of_dropping_its_lessons() {
    let (repo, _tools) = refreshed();
    std::fs::write(repo.path("sdlc/lessons.md"), [0xff, 0xfe, 0x00, 0x80]).unwrap();
    let out = repo.run(&["knowledge", "refresh"]);
    assert_eq!(out["ok"], false, "{out}");
    assert!(out["reason"].as_str().unwrap().contains("lessons.md"), "{out}");
}

/// The bootstrap step providers (and `step.rs`, their shared types) never import `knowledge`, which lists their steps:
/// the knowledge layer's switch and paths they need live in the leaf module `layer.rs`.
#[test]
fn step_providers_never_import_knowledge() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = vec![src.join("docs.rs"), src.join("step.rs"), src.join("layer.rs")];
    for dir in ["gortex", "packs"] {
        files.extend(std::fs::read_dir(src.join(dir)).unwrap().flatten().map(|e| e.path()));
    }
    let word = regex::Regex::new(r"\bknowledge\b").unwrap();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        for (n, line) in text.lines().enumerate() {
            let code = line.trim_start();
            if code.starts_with("//") {
                continue;
            }
            let imports = code.starts_with("use crate") && word.is_match(code);
            assert!(!imports && !code.contains("knowledge::"), "{}:{} imports knowledge: {line}", file.display(), n + 1);
        }
    }
}
