mod common;

use common::{FakeTools, INTENT_BODY, Repo, SOURCES};
use sdlc::packs;
use sdlc::project;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const INTENT: &str = "# Intent: Feat\nAuthor: t. Status: draft.\n\n## Affected users and systems\n- `src/web/api.py`\n";

fn graph() -> Value {
    serde_json::from_str(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/node-link-graph.json")).unwrap()).unwrap()
}

fn map(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect()
}

fn sorted(mut v: Vec<(String, String)>) -> Vec<(String, String)> {
    v.sort();
    v
}

/// Sources and a feature committed, the knowledge layer bootstrapped, the fixture graph fresh at HEAD.
fn ready(repo: &Repo) -> PathBuf {
    let mut files: Vec<(&str, &str)> = SOURCES.to_vec();
    files.push(("sdlc/feat/intent.md", INTENT));
    repo.commit_files("sources", &files);
    assert_eq!(repo.run(&["knowledge", "bootstrap"])["ok"], true);
    repo.commit_all("bootstrap output");
    repo.place_graph();
    repo.path("sdlc/feat")
}

fn pack(repo: &Repo, stage: &str, max_tokens: Option<i64>) -> Value {
    Value::Object(project::attempt(|| packs::build(&repo.ctx, Some("feat"), Some(stage), max_tokens)))
}

fn pack_dir(repo: &Repo) -> PathBuf {
    repo.path(".sdlc/packs/feat")
}

fn repomix_calls(tools: &FakeTools) -> Vec<String> {
    tools.calls().into_iter().filter(|c| c.starts_with("repomix ")).collect()
}

fn on() -> (Repo, FakeTools) {
    let mut repo = Repo::new();
    let tools = repo.packs();
    (repo, tools)
}

#[test]
fn pack_config_defaults() {
    let repo = Repo::new();
    let conf = project::config(&repo.ctx).unwrap()["knowledge"].clone();
    assert_eq!((conf["pack_max_tokens"].clone(), conf["pack_hops"].clone(), conf["pack_base"].clone()), (json!(60000), json!(1), json!("main")));
}

#[test]
fn run_cmd_passes_stdin() {
    let repo = Repo::new();
    assert_eq!(project::run_cmd(&repo.ctx, &["cat"], project::Opts { input: Some("a\nb"), ..Default::default() }).stdout, "a\nb");
}

#[test]
fn packs_fixture_fakes_every_tool() {
    let (repo, tools) = on();
    assert_eq!(project::run_cmd(&repo.ctx, &["repomix", "--version"], project::Opts::default()).stdout.trim(), "1.18.0");
    project::run_cmd(&repo.ctx, &["npm", "update", "-g", "repomix"], project::Opts::default());
    assert!(tools.calls().contains(&"npm update -g repomix".to_owned()));
}

#[test]
fn expand_is_one_hop_over_calls_plus_community() {
    let got = sorted(packs::expand(&graph(), &["src/web/api.py".into()], 1));
    assert_eq!(got, sorted(map(&[("src/web/api.py", "seed"), ("src/app/core.py", "callee"), ("src/web/views.py", "callee")])));
}

#[test]
fn expand_adds_community_members_and_callers() {
    let node = |i: &str, f: &str, c: i64| json!({"id": i, "source_file": f, "community": c});
    let g = json!({
        "nodes": [node("a", "a.py", 0), node("b", "b.py", 0), node("c", "c.py", 1), node("d", "d.py", 1), node("e", "e.py", 2)],
        "links": [{"source": "c", "target": "a", "relation": "calls"}, {"source": "d", "target": "c", "relation": "calls"}, {"source": "a", "target": "e", "relation": "relates_to"}],
    });
    assert_eq!(sorted(packs::expand(&g, &["a.py".into()], 1)), sorted(map(&[("a.py", "seed"), ("c.py", "caller"), ("b.py", "community")])));
    assert!(packs::expand(&g, &["a.py".into()], 2).contains(&("d.py".into(), "caller".into())));
}

fn feature_dir(repo: &Repo, artifacts: &[(&str, &str)]) -> PathBuf {
    for (name, text) in artifacts {
        repo.write(&format!("sdlc/feat/{name}"), text);
    }
    repo.path("sdlc/feat")
}

#[test]
fn seeds_per_stage() {
    let repo = Repo::new();
    repo.commit_files("sources", SOURCES);
    let feature = feature_dir(
        &repo,
        &[
            ("intent.md", "# Intent: Feat\n\n## Affected users and systems\n- `src/app/core.py:12`, the `src/web/` package and `docs/*.md`\n"),
            ("spec.md", "# Spec: Feat\n\n## Design\nReuses `src/app/util.py`.\n"),
            ("plan.md", "# Plan: Feat\n\n## Files that change\n- src/app/core.py\n- tests/test_new.py (new)\n"),
        ],
    );
    let s = |stage: &str| packs::seeds(&repo.ctx, &feature, stage, None).unwrap();
    assert_eq!(s("plan"), (vec!["docs/guide.md".to_owned(), "src/app/core.py".into(), "src/web/api.py".into(), "src/web/views.py".into()], vec![]));
    assert!(s("design").0.contains(&"src/app/util.py".to_owned()));
    assert_eq!(s("build"), (vec!["src/app/core.py".to_owned()], vec!["tests/test_new.py".to_owned()]));
    repo.git(&["checkout", "-qb", "feat"]);
    repo.commit_files("change", &[("src/app/core.py", "def run(): return 1\n"), ("sdlc/feat/review.md", "r\n")]);
    assert_eq!(s("test"), (vec!["src/app/core.py".to_owned()], vec![]));
    repo.write("sdlc/feat/deploy.json", &json!({"deployments": [{"env": "production", "sha": repo.head()}]}).to_string());
    repo.commit_files("api", &[("src/web/api.py", "a = 2\n")]);
    assert_eq!(s("maintain"), (vec!["src/web/api.py".to_owned()], vec![]));
}

#[test]
fn unresolved_tokens_are_listed_not_guessed() {
    let repo = Repo::new();
    repo.commit_files("sources", SOURCES);
    let tokens: Vec<String> = ["src/app/cor.py", "src/app/core.py", "--max-tokens", "src/"].iter().map(|s| (*s).to_owned()).collect();
    assert_eq!(
        packs::resolve(&packs::tracked(&repo.ctx), &tokens),
        (
            vec!["src/app/core.py".to_owned(), "src/app/util.py".into(), "src/web/api.py".into(), "src/web/views.py".into()],
            vec!["src/app/cor.py".to_owned(), "--max-tokens".into()]
        )
    );
}

#[test]
fn exclude_list_applies_after_expansion() {
    let repo = Repo::new();
    let mut files: Vec<(&str, &str)> = SOURCES.to_vec();
    files.extend([
        (".env.local", "K=1\n"),
        ("keys/id_rsa", "k\n"),
        ("x.pem", "k\n"),
        (".npmrc", "t\n"),
        ("my_credentials.json", "{}\n"),
        (".claude/settings.local.json", "{}\n"),
        (".gitignore", "ignored.txt\n.sdlc/\n"),
    ]);
    repo.commit_files("all", &files);
    for name in ["ignored.txt", ".sdlc/x"] {
        repo.write(name, "i\n");
        repo.git(&["add", "-f", name]);
    }
    std::os::unix::fs::symlink("src/app/core.py", repo.path("link.py")).unwrap();
    repo.commit_all("more");
    repo.write("new.py", "n\n");
    let names: Vec<String> = [
        "src/app/core.py",
        ".env.local",
        "keys/id_rsa",
        "x.pem",
        ".npmrc",
        "my_credentials.json",
        ".claude/settings.local.json",
        ".sdlc/x",
        "ignored.txt",
        "link.py",
        "new.py",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    let (admitted, excluded) = packs::admit(&repo.ctx, &names, None);
    assert_eq!(admitted, ["src/app/core.py"]);
    let rule = |p: &str| excluded.iter().find(|e| e["path"] == p).map(|e| e["rule"].as_str().unwrap().to_owned()).unwrap();
    assert_eq!(excluded.len(), names.len() - 1);
    assert_eq!((rule("new.py"), rule("link.py"), rule("ignored.txt")), ("untracked".into(), "symlink".into(), "git-ignored".into()));
    assert_eq!((rule(".env.local"), rule("keys/id_rsa"), rule(".sdlc/x")), (".env*".into(), "id_rsa*".into(), ".sdlc/**".into()));
}

#[test]
fn exclude_list_is_frozen() {
    let repo = Repo::new();
    assert!(!packs::EXCLUDE.is_empty());
    let conf = project::config(&repo.ctx).unwrap();
    assert!(!conf["knowledge"].as_object().unwrap().keys().any(|k| k.contains("exclude")));
}

#[test]
fn pack_refuses_deploy_and_unknown_stages() {
    let (repo, _) = on();
    ready(&repo);
    for stage in ["deploy", "bogus"] {
        let v = pack(&repo, stage, None);
        assert!(v["ok"] == false && v["reason"].as_str().unwrap().contains("Deploy builds no pack"), "{v}");
    }
}

/// `.sdlc/graph.json` is never committed: a graph behind HEAD for a code file is rebuilt on demand, not refused (1.3).
#[test]
fn pack_rebuilds_a_graph_stale_by_content() {
    let (repo, _) = on();
    ready(&repo);
    let placed = repo.read(".sdlc/graph.json");
    repo.commit_files("notes", &[("sdlc/feat/notes.md", "n\n")]);
    assert_eq!(pack(&repo, "plan", None)["ok"], true);
    assert_eq!(repo.read(".sdlc/graph.json"), placed, "an exempt commit leaves the graph alone");
    repo.commit_files("util", &[("src/app/util.py", "u = 2\n")]);
    let v = pack(&repo, "plan", None);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(sdlc::graph::built_at(&repo.read(".sdlc/graph.json")), Some(repo.head()));
}

#[test]
fn checkpoint_paths_do_not_stale_the_graph() {
    let (repo, _) = on();
    ready(&repo);
    repo.commit_files("config", &[(".sdlc.toml", "[knowledge]\npack_hops = 1\n"), ("CLAUDE.md", "c\n")]);
    assert_eq!(pack(&repo, "plan", None)["ok"], true);
}

#[test]
fn pack_rebuilds_a_missing_graph() {
    let (repo, _) = on();
    ready(&repo);
    std::fs::remove_file(repo.path(".sdlc/graph.json")).unwrap();
    let v = pack(&repo, "plan", None);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(sdlc::graph::built_at(&repo.read(".sdlc/graph.json")), Some(repo.head()));
}

#[test]
fn pack_refuses_dirty_admitted_file() {
    let (repo, _) = on();
    ready(&repo);
    repo.write("src/web/api.py", "a = 3\n");
    assert_eq!(pack(&repo, "plan", None)["dirty"], json!(["src/web/api.py"]));
}

#[test]
fn missing_repomix_skips_advisory_and_fails_gated() {
    let (repo, tools) = on();
    ready(&repo);
    tools.uninstall("repomix");
    let advisory = pack(&repo, "design", None);
    assert!(advisory["ok"] == true && advisory["skipped"].as_str().unwrap().contains("npm i -g repomix"));
    for stage in ["plan", "test"] {
        let gated = pack(&repo, stage, None);
        assert!(gated["ok"] == false && gated["reason"].as_str().unwrap().contains("npm i -g repomix"));
    }
}

#[test]
fn pack_layer_off_is_skipped() {
    let (mut repo, _) = on();
    ready(&repo);
    repo.ctx.env.set("SDLC_PACKS", "off");
    assert_eq!(pack(&repo, "plan", None), json!({"ok": true, "skipped": "packs disabled (SDLC_PACKS=off)"}));
    repo.ctx.env.set("SDLC_KNOWLEDGE", "off");
    assert_eq!(pack(&repo, "plan", None), json!({"ok": true, "skipped": "knowledge disabled"}));
}

#[test]
fn pack_writes_xml_and_manifest() {
    let (repo, tools) = on();
    ready(&repo);
    let v = pack(&repo, "plan", None);
    assert!(v["ok"] == true && v["reused"] == false && v["over_budget"] == false, "{v}");
    let manifest: Value = serde_json::from_str(&std::fs::read_to_string(v["manifest"].as_str().unwrap()).unwrap()).unwrap();
    let key = manifest["key"].as_str().unwrap();
    assert_eq!(v["path"], json!(pack_dir(&repo).join(format!("plan-{}.xml", &key[..12]))));
    assert!(Path::new(v["path"].as_str().unwrap()).exists());
    assert_eq!(
        (manifest["head"].clone(), manifest["stage"].clone(), manifest["repomix_version"].clone()),
        (json!(repo.head()), json!("plan"), json!("1.18.0"))
    );
    let files: std::collections::BTreeSet<&str> = v["files"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(files.into_iter().collect::<Vec<_>>(), ["src/app/core.py", "src/web/api.py", "src/web/views.py"]);
    assert_eq!(v["seeds"], json!(["src/web/api.py"]));
    assert!(v["tokens"].as_i64().unwrap() > 0 && v["tokens"] == manifest["tokens"]);
    assert_eq!(v["steps"].as_array().unwrap().iter().map(|s| s["rung"].as_str().unwrap()).collect::<Vec<_>>(), ["full"]);
    let config = common::plugin_dir().join("templates/knowledge/repomix.config.json");
    let call = repomix_calls(&tools).remove(0);
    assert!(call.contains(&format!("--stdin --config {} --style xml --output", config.display())) && !call.contains("--compress"), "{call}");
    assert_eq!((repo.read(".sdlc/packs/.gitignore"), repo.read(".sdlc/packs/.ignore")), ("*\n".into(), "*\n".into()));
    let mut stdin: Vec<String> = std::fs::read_to_string(tools.bin.join("stdin.log")).unwrap().split_whitespace().map(str::to_owned).collect();
    stdin.sort();
    assert_eq!(stdin, ["src/app/core.py", "src/web/api.py", "src/web/views.py"]);
}

#[test]
fn pack_reuses_same_key() {
    let (repo, tools) = on();
    ready(&repo);
    let first = pack(&repo, "plan", None);
    let calls = tools.calls().len();
    let again = pack(&repo, "plan", None);
    assert!(again["reused"] == true && again["path"] == first["path"] && tools.calls().len() == calls);
}

#[test]
fn new_commit_rekeys_and_prunes_older_pack() {
    let (repo, _) = on();
    ready(&repo);
    let first = pack(&repo, "plan", None);
    repo.regraph(&[("src/web/api.py", "a = 5\n")]);
    let second = pack(&repo, "plan", None);
    assert!(second["ok"] == true && second["path"] != first["path"]);
    assert!(!Path::new(first["path"].as_str().unwrap()).exists() && !Path::new(first["manifest"].as_str().unwrap()).exists());
    let mut names: Vec<String> = std::fs::read_dir(pack_dir(&repo)).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    let mut want: Vec<String> =
        [&second["path"], &second["manifest"]].iter().map(|p| Path::new(p.as_str().unwrap()).file_name().unwrap().to_string_lossy().into_owned()).collect();
    want.sort();
    assert_eq!(names, want);
}

#[test]
fn output_scanner_refuses() {
    for (marker, named) in [("FAKE_SECRET", "src/web/api.py"), ("FAKE_DROP", "src/web/api.py"), ("FAKE_EXTRA", "unrequested.txt"), ("exit", "exited 3")] {
        let (mut repo, _) = on();
        ready(&repo);
        if marker == "exit" {
            repo.ctx.env.set("FAKE_REPOMIX_EXIT", "3");
        } else {
            repo.regraph(&[("src/web/api.py", &format!("note = '{marker} value'\n"))]);
        }
        let v = pack(&repo, "plan", None);
        let text = v.to_string();
        assert!(v["ok"] == false && !text.contains("value'") && text.contains(named), "{marker}: {v}");
        assert!(!pack_dir(&repo).exists() || std::fs::read_dir(pack_dir(&repo)).unwrap().count() == 0, "{marker}");
    }
}

#[test]
fn secret_scan_finding_refuses_pack() {
    let (repo, tools) = on();
    ready(&repo);
    repo.regraph(&[("src/web/api.py", "a = 1\npw = 'hunter2hunter2'\npassword = \"hunter2hunter2\"\n")]);
    let v = pack(&repo, "plan", None);
    assert_eq!(v["findings"], json!(["src/web/api.py:3 SDLC-S001"]), "{v}");
    assert!(!v.to_string().contains("hunter2") && repomix_calls(&tools).is_empty());
}

#[test]
fn secret_scan_covers_every_language() {
    let (repo, _) = on();
    ready(&repo);
    repo.commit_files("intent", &[("sdlc/feat/intent.md", &INTENT.replace("src/web/api.py", "docs/guide.md"))]);
    repo.regraph(&[("docs/guide.md", concat!("-----BEGIN OPENSSH ", "PRIVATE KEY-----\n"))]);
    assert_eq!(pack(&repo, "plan", None)["findings"], json!(["docs/guide.md:1 SDLC-S002"]));
}

#[test]
fn no_budget_runs_once_without_compress() {
    let (repo, tools) = on();
    ready(&repo);
    let v = pack(&repo, "plan", None);
    assert_eq!(v["steps"], json!([{"rung": "full", "tokens": 28, "dropped": []}]));
    assert!(repomix_calls(&tools).len() == 1 && !repomix_calls(&tools)[0].contains("--compress"));
}

#[test]
fn budget_ladder_reports_every_rung() {
    let (repo, tools) = on();
    ready(&repo);
    let compressed = pack(&repo, "plan", Some(20));
    assert_eq!(compressed["steps"], json!([{"rung": "full", "tokens": 28, "dropped": []}, {"rung": "compress", "tokens": 14, "dropped": []}]));
    assert!(compressed["tokens"] == 14 && compressed["over_budget"] == false && repomix_calls(&tools).last().unwrap().contains("--compress"));
    let seeds_only = pack(&repo, "plan", Some(10));
    assert_eq!(seeds_only["steps"].as_array().unwrap().iter().map(|s| s["rung"].as_str().unwrap()).collect::<Vec<_>>(), ["full", "compress", "seeds"]);
    assert_eq!(seeds_only["steps"][2]["dropped"], json!(["src/app/core.py", "src/web/views.py"]));
    assert_eq!(seeds_only["files"].as_object().unwrap().keys().collect::<Vec<_>>(), ["src/web/api.py"]);
    let over = pack(&repo, "plan", Some(2));
    assert!(
        over["ok"] == true
            && over["over_budget"] == true
            && Path::new(over["path"].as_str().unwrap()).exists()
            && over["reason"].as_str().unwrap().contains("over budget")
    );
    repo.toml_config(&[("knowledge", &[("pack_max_tokens", json!(2))])]);
    assert_eq!(pack(&repo, "plan", Some(100))["steps"].as_array().unwrap().len(), 1);
    assert_eq!(pack(&repo, "plan", None)["steps"].as_array().unwrap().last().unwrap()["rung"], "seeds");
}

/// Repomix runs at most twice per pack (full, then compressed): the seeds-only rung is cut from the compressed run in Rust,
/// using its per-file token counts, and the pack holds exactly the seeds.
#[test]
fn seeds_rung_is_cut_from_the_compressed_run() {
    let (repo, tools) = on();
    ready(&repo);
    let v = pack(&repo, "plan", Some(5));
    let calls = repomix_calls(&tools);
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls.iter().all(|c| c.contains("--top-files-len 3")), "{calls:?}");
    assert_eq!(
        v["steps"],
        json!([
            {"rung": "full", "tokens": 28, "dropped": []},
            {"rung": "compress", "tokens": 14, "dropped": []},
            {"rung": "seeds", "tokens": 3, "dropped": ["src/app/core.py", "src/web/views.py"]},
        ])
    );
    assert!(v["tokens"] == 3 && v["over_budget"] == false, "{v}");
    let xml = std::fs::read_to_string(v["path"].as_str().unwrap()).unwrap();
    assert!(xml.contains(r#"<file path="src/web/api.py">"#) && !xml.contains("core.py") && !xml.contains("views.py"), "{xml}");
}

#[test]
fn cli_knowledge_pack_row() {
    let (repo, _) = on();
    ready(&repo);
    let v = repo.run(&["knowledge", "pack", "plan", "--slug", "feat", "--max-tokens", "10"]);
    assert!(v["ok"] == true && v["stage"] == "knowledge" && v.get("checkpoint").is_none(), "{v}");
    assert_eq!(v["steps"].as_array().unwrap().len(), 3);
    assert!(sdlc::cli::boundary("knowledge", Some("pack")).is_none());
}

#[test]
fn pack_content_that_looks_like_a_file_header() {
    let (repo, _) = on();
    ready(&repo);
    repo.regraph(&[("src/web/api.py", "doc = \"\"\"<file path=\"evil.txt\">\"\"\"\n")]);
    let v = pack(&repo, "plan", None);
    assert!(v["ok"] == true && v["files"].get("evil.txt").is_none(), "{v}");
}

#[test]
fn seeds_skip_sdlc_owned_files() {
    let repo = Repo::new();
    let mut files: Vec<(&str, &str)> = SOURCES.to_vec();
    files.extend([("sdlc/knowledge/index.md", "i\n"), ("sdlc/other/spec.md", "s\n")]);
    repo.commit_files("all", &files);
    let feature =
        feature_dir(&repo, &[("intent.md", "# Intent: Feat\n\n## Affected users and systems\n- `sdlc/`, `sdlc/knowledge/index.md` and `src/web/`\n")]);
    assert_eq!(
        packs::seeds(&repo.ctx, &feature, "plan", None).unwrap(),
        (vec!["src/web/api.py".to_owned(), "src/web/views.py".into()], vec!["sdlc/".to_owned(), "sdlc/knowledge/index.md".into()])
    );
}

#[test]
fn pack_with_no_selected_files_packs_nothing() {
    let (repo, tools) = on();
    ready(&repo);
    repo.commit_files("intent", &[("sdlc/feat/intent.md", &INTENT.replace("`src/web/api.py`", "a new service"))]);
    repo.write("sdlc/feat/draft.md", "untracked\n");
    let v = pack(&repo, "plan", None);
    assert!(v["ok"] == true && v["files"] == json!({}) && v["tokens"] == 0 && Path::new(v["path"].as_str().unwrap()).exists(), "{v}");
    assert!(repomix_calls(&tools).is_empty());
}

#[test]
fn secret_rules_ignore_case() {
    assert_eq!(packs::secret_rule("keys/SERVER.PEM"), Some("*.pem"));
    assert_eq!(packs::secret_rule(".ENV"), Some(".env*"));
    assert_eq!(packs::secret_rule("ID_RSA"), Some("id_rsa*"));
    assert_eq!(packs::secret_rule("src/app.py"), None);
}

#[test]
fn stage_budget_lowers_but_never_raises_the_pack_budget() {
    let conf = json!({"pack_max_tokens": 60000, "pack_stage_tokens": {"plan": 20000}});
    assert_eq!((packs::stage_budget(&conf, "plan"), packs::stage_budget(&conf, "test")), (20000, 60000));
    assert_eq!(packs::stage_budget(&json!({"pack_max_tokens": 5000, "pack_stage_tokens": {"plan": 20000}}), "plan"), 5000);
    assert_eq!(packs::stage_budget(&json!({"pack_max_tokens": 0, "pack_stage_tokens": {"plan": 20000}}), "plan"), 0);
}

// --- plan accept and test review report this stage's pack ---

fn planned_with_graph(repo: &Repo) {
    assert_eq!(repo.run(&["plan", "new", "Feat"])["ok"], true);
    repo.fill("sdlc/feat/intent.md", INTENT_BODY);
    repo.fill("sdlc/feat/intent.md", &[("Affected users and systems", "- `src/web/api.py`")]);
    repo.regraph(SOURCES);
}

#[test]
fn plan_accept_builds_the_pack_it_needs_at_head() {
    let (repo, _) = on();
    planned_with_graph(&repo);
    repo.write("src/web/api.py", "a = 9\n");
    let check = repo.run(&["plan", "check"]);
    assert!(check["ok"] == true && check.get("pack").is_none());
    repo.write("src/web/api.py", "a = 1\n");
    let accepted = repo.run(&["plan", "accept"]);
    assert!(accepted["ok"] == true && accepted["pack"]["rebuilt"] == true, "{accepted}");
    let again = repo.run(&["plan", "accept"]);
    assert!(again["pack"].get("rebuilt").is_none() && again["pack"]["path"] == accepted["pack"]["path"]);
    repo.regraph(&[("src/app/util.py", "u = 2\n")]);
    let moved = repo.run(&["plan", "accept"]);
    assert!(moved["pack"]["rebuilt"] == true && moved["pack"]["path"] != accepted["pack"]["path"]);
}

#[test]
fn plan_accept_reports_a_pack_it_could_not_build() {
    let (repo, _) = on();
    planned_with_graph(&repo);
    repo.write("src/web/api.py", "a = 9\n");
    let accepted = repo.run(&["plan", "accept"]);
    assert!(
        accepted["ok"] == true && accepted["pack"]["ok"] == false && accepted["pack"]["reason"].as_str().unwrap().contains("building one failed"),
        "{accepted}"
    );
    assert!(repo.read("sdlc/feat/intent.md").contains("Status: accepted"));
}

#[test]
fn plan_accept_without_repomix_still_accepts() {
    let (repo, tools) = on();
    planned_with_graph(&repo);
    tools.uninstall("repomix");
    let accepted = repo.run(&["plan", "accept"]);
    assert!(accepted["ok"] == true && accepted["pack"]["ok"] == false && accepted["pack"]["reason"].as_str().unwrap().contains("npm i -g repomix"));
}

#[test]
fn plan_gate_skipped_visibly_when_off() {
    let (mut repo, _) = on();
    planned_with_graph(&repo);
    repo.ctx.env.set("SDLC_PACKS", "off");
    assert_eq!(repo.run(&["plan", "accept"])["pack"], json!({"ok": true, "skipped": "packs disabled (SDLC_PACKS=off)"}));
}

const REVIEW: &str = "# Review\n\n## Bugs\n- none\n\n## Security\n- none\n\n## Compliance\n- R1: met, tests/test_feat.py\n";

/// Sources on main, a feat branch committing `changes`, the graph fresh at HEAD and review.md written.
fn branch_with_change(repo: &Repo, changes: &[(&str, &str)]) {
    repo.write(".git/info/exclude", ".sdlc/\n");
    repo.commit_files("sources", SOURCES);
    repo.git(&["checkout", "-qb", "feat"]);
    repo.commit_files("change", changes);
    assert_eq!(repo.run(&["knowledge", "bootstrap"])["ok"], true);
    repo.commit_all("bootstrap output");
    repo.place_graph();
    repo.write("sdlc/feat/review.md", REVIEW);
}

/// `test review` over a passing report stamped at HEAD: these tests are about the pack, so the report is written directly.
fn run_review(repo: &Repo) -> Value {
    repo.write("sdlc/feat/test-report.json", &json!({"passed": true, "head": repo.head()}).to_string());
    repo.run(&["test", "review"])
}

fn reviewed() -> (Repo, FakeTools) {
    let mut repo = Repo::new();
    repo.accepted_plan();
    let tools = repo.packs();
    (repo, tools)
}

#[test]
fn review_accepts_a_covering_pack() {
    let (repo, _) = reviewed();
    branch_with_change(&repo, &[("src/web/api.py", "a = 2\n")]);
    let review = run_review(&repo);
    assert!(review["ok"] == true && review["pack"]["path"].as_str().unwrap().ends_with(".xml") && review["pack"]["rebuilt"] == true, "{review}");
    let again = run_review(&repo);
    assert!(again["pack"].get("rebuilt").is_none() && again["pack"]["path"] == review["pack"]["path"]);
}

#[test]
fn review_reports_a_changed_file_missing_from_the_pack() {
    let (repo, _) = reviewed();
    branch_with_change(&repo, &[("src/web/api.py", "a = 2\n")]);
    assert_eq!(repo.run(&["knowledge", "pack", "test"])["ok"], true);
    let first = repo.git(&["rev-list", "--max-parents=0", "HEAD"]);
    repo.write(".sdlc.toml", &format!("{}\n[knowledge]\npack_base = \"{first}\"\n", repo.read(".sdlc.toml").replace("[knowledge]", "[knowledge_old]")));
    let review = run_review(&repo);
    assert!(
        review["ok"] == true && review["pack"]["ok"] == false && review["pack"]["missing"].as_array().unwrap().contains(&json!("src/app/util.py")),
        "{review}"
    );
}

#[test]
fn review_accounts_for_excluded_changes() {
    let (repo, _) = reviewed();
    branch_with_change(&repo, &[("src/web/api.py", "a = 2\n")]);
    std::os::unix::fs::symlink("src/web/api.py", repo.path("link.py")).unwrap();
    repo.regraph(&[]);
    let built = repo.run(&["knowledge", "pack", "test"]);
    assert!(built["ok"] == true && built["excluded"].as_array().unwrap().contains(&json!({"path": "link.py", "rule": "symlink"})), "{built}");
    let review = run_review(&repo);
    assert_eq!(review["pack"]["excluded"], json!([{"path": "link.py", "rule": "symlink"}]));
}

#[test]
fn review_covers_renames_and_lock_files() {
    let (repo, _) = reviewed();
    branch_with_change(&repo, &[("uv.lock", "version = 2\n")]);
    repo.git(&["mv", "src/app/util.py", "src/app/helpers.py"]);
    repo.git(&["commit", "-qm", "rename"]);
    repo.place_graph();
    let built = repo.run(&["knowledge", "pack", "test"]);
    let files = built["files"].as_object().unwrap();
    assert!(built["ok"] == true && files.contains_key("src/app/helpers.py") && files.contains_key("uv.lock"), "{built}");
    assert_eq!(run_review(&repo)["ok"], true);
}

#[test]
fn review_refused_for_a_secret_excluded_change() {
    let (repo, _) = reviewed();
    branch_with_change(&repo, &[("src/web/api.py", "a = 2\n"), ("deploy.pem", "k\n")]);
    assert_eq!(repo.run(&["knowledge", "pack", "test"])["ok"], true);
    let refused = run_review(&repo);
    assert!(refused["ok"] == false && refused["secrets"] == json!([{"path": "deploy.pem", "rule": "*.pem"}]), "{refused}");
}

#[test]
fn review_skips_deleted_binary_and_sdlc_owned_changes() {
    let (repo, _) = reviewed();
    branch_with_change(&repo, &[("src/web/api.py", "a = 2\n"), ("sdlc/feat/notes.md", "n\n"), ("CLAUDE.md", "c\n")]);
    std::fs::write(repo.path("logo.png"), [0x89, b'P', b'N', b'G', 0, 1, 2]).unwrap();
    repo.git(&["rm", "-q", "src/app/util.py"]);
    repo.git(&["add", "logo.png"]);
    repo.regraph(&[]);
    let built = repo.run(&["knowledge", "pack", "test"]);
    assert_eq!(built["ok"], true, "{built}");
    assert_eq!(run_review(&repo)["ok"], true);
}

#[test]
fn review_gate_skipped_visibly_when_off() {
    let (mut repo, _) = reviewed();
    branch_with_change(&repo, &[("src/web/api.py", "a = 2\n")]);
    repo.ctx.env.set("SDLC_PACKS", "off");
    assert_eq!(run_review(&repo)["pack"], json!({"ok": true, "skipped": "packs disabled (SDLC_PACKS=off)"}));
}

#[test]
fn review_reports_a_change_excluded_only_by_uncommitted_state() {
    let (repo, _) = reviewed();
    branch_with_change(&repo, &[("src/web/api.py", "a = 2\n")]);
    let elsewhere = repo.tmp.path().join("elsewhere/web");
    std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
    std::fs::rename(repo.path("src/web"), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, repo.path("src/web")).unwrap();
    let built = repo.run(&["knowledge", "pack", "test"]);
    assert!(built["ok"] == true && built["excluded"].as_array().unwrap().contains(&json!({"path": "src/web/api.py", "rule": "outside root"})), "{built}");
    let review = run_review(&repo);
    assert!(review["ok"] == true && review["pack"]["ok"] == false && review["pack"]["missing"] == json!(["src/web/api.py"]), "{review}");
}

#[test]
fn packs_never_committed_or_checkpointed() {
    let (mut repo, _) = on();
    repo.on("SDLC_CHECKPOINT");
    planned_with_graph(&repo);
    assert_eq!(repo.run(&["knowledge", "pack", "plan"])["ok"], true);
    let accepted = repo.run(&["plan", "accept"]);
    assert_eq!(accepted["checkpoint"]["committed"], true, "{accepted}");
    assert!(!repo.git(&["status", "--porcelain", "--untracked-files=all"]).contains(".sdlc/packs"));
    assert!(!repo.git(&["ls-files"]).lines().any(|f| f.starts_with(".sdlc/packs")));
}

/// With Gortex ready, the files depending on a seed (its impact closure) join the graph hop, tagged `gortex`.
#[test]
fn pack_adds_gortex_impact_files() {
    let (mut repo, _tools) = on();
    repo.gortex();
    ready(&repo);
    std::fs::write(
        repo.ctx.home_dir().join("impact.json"),
        json!({"symbols": [{"file": "x/src/web/api.py"}, {"file": "x/src/app/util.py"}, {"file": "other/z.py"}]}).to_string(),
    )
    .unwrap();
    let v = pack(&repo, "plan", None);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["files"]["src/app/util.py"], "gortex", "{v}");
    assert_eq!(v["files"]["src/app/core.py"], "callee", "the graph hop is kept: {v}");
    assert!(v["files"].get("other/z.py").is_none() && v["files"].get("z.py").is_none());
}

/// Repomix runs and installs are long calls: the child sees LONG_TIMEOUT (300 s), not the 30 s default.
#[test]
fn repomix_runs_and_installs_get_the_long_timeout() {
    let (repo, tools) = on();
    ready(&repo);
    assert_eq!(pack(&repo, "plan", None)["ok"], true);
    assert_eq!(std::fs::read_to_string(tools.bin.join("repomix.timeout")).unwrap().trim(), "300");
    tools.uninstall("repomix");
    repo.run(&["knowledge", "bootstrap", "--install"]);
    assert!(tools.calls().contains(&"npm i -g repomix".to_owned()), "{:?}", tools.calls());
    assert_eq!(std::fs::read_to_string(tools.bin.join("npm.timeout")).unwrap().trim(), "300");
}

/// A pack already built at HEAD is found before Gortex is asked anything: its key comes from the graph selection, so a
/// reused pack costs no impact calls.
#[test]
fn reused_pack_asks_gortex_nothing() {
    let (mut repo, tools) = on();
    repo.gortex();
    ready(&repo);
    std::fs::write(repo.ctx.home_dir().join("impact.json"), json!({"symbols": [{"file": "x/src/app/util.py"}]}).to_string()).unwrap();
    let first = pack(&repo, "plan", None);
    assert_eq!(first["files"]["src/app/util.py"], "gortex", "{first}");
    let (asked, repomix) = (repo.gortex_calls().lines().count(), repomix_calls(&tools).len());
    let again = pack(&repo, "plan", None);
    assert!(again["reused"] == true && again["path"] == first["path"], "{again}");
    let since: Vec<String> = repo.gortex_calls().lines().skip(asked).map(str::to_owned).collect();
    assert!(!since.iter().any(|c| c.contains("analyze --kind impact")), "{since:?}");
    assert_eq!(repomix_calls(&tools).len(), repomix);
}
