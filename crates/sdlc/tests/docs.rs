mod common;

use common::{INTENT_BODY, PLAN_BODY, REVIEW_OK, Repo, SPEC_BODY, sha256};
use sdlc::{deploy, docs, project, pyjson};
use serde_json::{Value, json};
use std::path::PathBuf;

fn disabled() -> Value {
    json!({"ok": true, "skipped": "docs disabled", "stage": "docs"})
}

fn source(repo: &Repo, slug: &str, stage: &str, extra: Value) -> PathBuf {
    let mut doc = json!({"schema_version": 1, "meta": {"title": stage, "quality_profile": "showcase"}});
    if let (Some(d), Some(e)) = (doc.as_object_mut(), extra.as_object()) {
        d.extend(e.clone());
    }
    let rel = format!("sdlc/{slug}/docs/{stage}.json");
    repo.write(&rel, &(pyjson::dumps(&doc) + "\n"));
    repo.path(&rel)
}

fn ok(v: &Value) -> bool {
    v["ok"] == true
}

#[test]
fn defaults_and_disabled_verdicts() {
    let mut repo = Repo::new();
    let conf = project::config(&repo.ctx).unwrap()["docs"].clone();
    assert_eq!((conf["enabled"].clone(), conf["dir"].clone(), conf["quality"].clone()), (json!(false), json!("docs"), json!("showcase")));
    assert_eq!((conf["open"].clone(), conf["min_node"].clone(), conf["min_version"].clone()), (json!(true), json!(18), json!("2.17")));
    assert_eq!(
        conf["types"],
        json!({"plan": "architecture", "design": "dataflow", "build": "workflow", "test": "sequence", "deploy": "lifecycle", "maintain": "lifecycle"})
    );
    repo.run(&["plan", "new", "Feat"]);
    for action in ["render", "check", "open", "draft"] {
        assert_eq!(repo.run(&["docs", action, "plan"]), disabled());
    }
    repo.on("SDLC_DOCS");
    repo.toml_config(&[("docs", &[("enabled", json!(false))])]);
    for action in ["render", "check", "open"] {
        assert_eq!(repo.run(&["docs", action, "plan"]), disabled());
    }
}

#[test]
fn render_delivers_html_and_receipt() {
    let mut repo = Repo::new();
    let tools = repo.docs_tools();
    let slug = repo.accepted_intent();
    let src = source(&repo, slug, "plan", json!({}));
    let out = repo.run(&["docs", "render", "plan"]);
    assert!(ok(&out), "{out}");
    let html = repo.path(&format!("sdlc/{slug}/docs/plan.html"));
    assert!(html.exists());
    assert_eq!(out["html"], json!(html));
    let receipt = repo.json(&format!("sdlc/{slug}/docs/plan.receipt.json"));
    let masked = repo.read(&format!("sdlc/{slug}/intent.md")).replace("Status: accepted", "Status: -");
    assert_eq!((receipt["stage"].clone(), receipt["type"].clone()), (json!("plan"), json!("architecture")));
    assert_eq!(receipt["sources"], json!([{"resource": format!("sdlc/{slug}/intent.md"), "digest": sha256(&[masked.as_bytes()])}]));
    assert_eq!(receipt["source_digest"], sha256(&[format!("sdlc/{slug}/intent.md\n").as_bytes(), masked.as_bytes()]));
    assert_eq!(receipt["specification_sha256"], sha256(&[&std::fs::read(&src).unwrap()]));
    assert_eq!(receipt["artifact_sha256"], sha256(&[&std::fs::read(&html).unwrap()]));
    assert_eq!(receipt["validation"], "9/9 showcase, 0 errors, 0 warnings");
    assert_eq!(out["validation"], receipt["validation"]);
    assert_eq!(receipt["archify_version"], "2.17.0-dev.1");
    assert!(receipt["delivered_at"].as_str().is_some_and(|s| s.ends_with('Z')));
    assert_eq!(
        tools.calls().last().unwrap(),
        &format!("node archify.mjs deliver architecture {} {} --quality showcase --json update_check=1", src.display(), html.display())
    );
    assert_eq!(std::fs::read_to_string(tools.bin.join("node-deliver.timeout")).unwrap().trim(), "300", "an Archify render is a long call");
}

#[test]
fn render_failures_are_verbatim() {
    let mut repo = Repo::new();
    let tools = repo.docs_tools();
    let slug = repo.accepted_intent();
    let out = repo.run(&["docs", "render", "plan"]);
    let reason = out["reason"].as_str().unwrap();
    assert!(reason.starts_with("stage document source missing; author "));
    assert!(reason.contains(&format!("sdlc/{slug}/docs/plan.json")) && reason.contains("intent.md") && reason.contains("architecture"));
    source(&repo, slug, "plan", json!({"fail": true}));
    assert_eq!(repo.run(&["docs", "render", "plan"])["reason"], "archify deliver exited 1: composition error: node budget");
    assert!(!repo.path(&format!("sdlc/{slug}/docs/plan.receipt.json")).exists());
    tools.uninstall("node");
    assert!(repo.run(&["docs", "render", "plan"])["reason"].as_str().unwrap().contains("npx -y skills add tt-a1i/archify"));
}

#[test]
fn check_reports_fresh_missing_and_stale() {
    let mut repo = Repo::new();
    repo.docs_tools();
    let slug = repo.accepted_intent();
    let out = repo.run(&["docs", "check", "plan"]);
    assert!(out["reason"].as_str().unwrap().starts_with("stage document missing; author plan.json"));
    assert!(out["reason"].as_str().unwrap().contains("sdlc docs render plan"));
    assert_eq!(out["source_digest"].as_str().unwrap().len(), 64);
    source(&repo, slug, "plan", json!({}));
    assert!(ok(&repo.run(&["docs", "render", "plan"])));
    let out = repo.run(&["docs", "check", "plan"]);
    assert_eq!(out["fresh"], true);
    assert!(out["html"].as_str().unwrap().ends_with("docs/plan.html"));
    assert_eq!(out["source_digest"], repo.json(&format!("sdlc/{slug}/docs/plan.receipt.json"))["source_digest"]);
    let html = format!("sdlc/{slug}/docs/plan.html");
    repo.write(&html, &(repo.read(&html) + "<!-- hand edit -->"));
    let out = repo.run(&["docs", "check", "plan"]);
    assert_eq!((out["ok"].clone(), out["artifact_matches"].clone()), (json!(true), json!(false)));
    assert!(ok(&repo.run(&["docs", "render", "plan"])));
    assert_eq!(repo.run(&["docs", "check", "plan"])["artifact_matches"], true);
    let intent = format!("sdlc/{slug}/intent.md");
    repo.write(&intent, &(repo.read(&intent) + "\nmore\n"));
    let out = repo.run(&["docs", "check", "plan"]);
    assert!(out["reason"].as_str().unwrap().starts_with(&format!("stage document is stale: sdlc/{slug}/intent.md changed since plan.html was delivered")));
    assert_eq!(out["changed"], json!([format!("sdlc/{slug}/intent.md")]));
    assert!(repo.run(&["docs", "check", "nope"])["reason"].as_str().unwrap().starts_with("unknown stage 'nope'"));
}

#[test]
fn accept_never_waits_for_a_stage_document() {
    let mut repo = Repo::new();
    repo.docs_tools();
    repo.run(&["plan", "new", "Feat"]);
    repo.fill("sdlc/feat/intent.md", INTENT_BODY);
    assert!(ok(&repo.run(&["plan", "accept"])));
    assert!(repo.run(&["docs", "check", "plan"])["reason"].as_str().unwrap().starts_with("stage document missing; author plan.json"));
    source(&repo, "feat", "plan", json!({}));
    assert!(ok(&repo.run(&["docs", "render", "plan"])));
    assert_eq!(repo.run(&["docs", "check", "plan"])["fresh"], true);
    repo.run(&["design", "new"]);
    repo.fill("sdlc/feat/spec.md", SPEC_BODY);
    source(&repo, "feat", "design", json!({}));
    assert!(ok(&repo.run(&["docs", "render", "design"])));
    repo.write("sdlc/feat/spec.md", &(repo.read("sdlc/feat/spec.md") + "\nlater edit\n"));
    assert!(repo.run(&["docs", "check", "design"])["reason"].as_str().unwrap().starts_with("stage document is stale: sdlc/feat/spec.md"));
    assert!(ok(&repo.run(&["design", "accept"])));
    repo.run(&["build", "new"]);
    repo.fill("sdlc/feat/plan.md", PLAN_BODY);
    assert!(ok(&repo.run(&["build", "accept"])));
}

#[test]
fn review_and_record_never_wait_for_documents() {
    let mut repo = Repo::new();
    repo.docs_tools();
    repo.accepted_plan();
    repo.toml_config(&[("commands", &[("test", json!("exit 1"))]), ("deploy", &[("rollback", json!("echo rolled-back"))])]);
    repo.run(&["build", "red", "1"]);
    repo.toml_config(&[("commands", &[("test", json!("exit 0"))]), ("deploy", &[("rollback", json!("echo rolled-back"))])]);
    repo.run(&["build", "green", "1"]);
    repo.build_out();
    assert!(ok(&repo.run(&["test", "run"])));
    repo.write("sdlc/feat/review.md", REVIEW_OK);
    assert!(ok(&repo.run(&["test", "review"])));
    source(&repo, "feat", "test", json!({}));
    assert!(ok(&repo.run(&["docs", "render", "test"])));
    let receipt = repo.json("sdlc/feat/docs/test.receipt.json");
    assert_eq!(
        receipt["sources"].as_array().unwrap().iter().map(|s| s["resource"].clone()).collect::<Vec<_>>(),
        vec![json!("sdlc/feat/review.md"), json!("sdlc/feat/test-report.json")]
    );
    assert!(ok(&repo.run(&["deploy", "pr"])));
    assert!(ok(&repo.run(&["deploy", "record", "dev"])));
    source(&repo, "feat", "deploy", json!({}));
    assert!(ok(&repo.run(&["docs", "render", "deploy"])));
    assert_eq!(repo.json("sdlc/feat/docs/deploy.receipt.json")["sources"][0]["resource"], "sdlc/feat/pr-body.md");
    assert!(ok(&repo.run(&["deploy", "pr"])));
    assert!(repo.read("sdlc/feat/pr-body.md").contains("- deploy: sdlc/feat/docs/deploy.html"));
    assert_eq!(repo.run(&["docs", "check", "deploy"])["fresh"], true);
}

#[test]
fn open_calls_opener_unless_ci_or_disabled() {
    let mut repo = Repo::new();
    let tools = repo.docs_tools();
    repo.accepted_intent();
    source(&repo, "feat", "plan", json!({}));
    assert!(ok(&repo.run(&["docs", "render", "plan"])));
    let out = repo.run(&["docs", "open", "plan"]);
    let html = repo.path("sdlc/feat/docs/plan.html").to_string_lossy().into_owned();
    assert_eq!((out["opened"].clone(), out["html"].clone()), (json!(true), json!(html)));
    assert!(tools.calls().last().unwrap().starts_with(&format!("node open-artifact.mjs {html}")));
    repo.ctx.env.set("CI", "1");
    let calls = tools.calls().len();
    let out = repo.run(&["docs", "open", "plan"]);
    assert_eq!((out["ok"].clone(), out["opened"].clone(), out["reason"].clone()), (json!(true), json!(false), json!("CI set")));
    assert_eq!(tools.calls().len(), calls);
    repo.ctx.env.remove("CI");
    repo.toml_config(&[("docs", &[("open", json!(false))])]);
    assert_eq!(repo.run(&["docs", "open", "plan"])["reason"], "[docs] open = false");
    repo.toml_config(&[("docs", &[("open", json!(true))])]);
    tools.uninstall("node");
    let out = repo.run(&["docs", "open", "plan"]);
    assert_eq!(out["opened"], false);
    assert!(out["reason"].as_str().unwrap().contains("node"));
    assert_eq!(repo.run(&["docs", "open", "design"])["ok"], false);
}

#[test]
fn pr_body_lists_documents() {
    let mut repo = Repo::new();
    repo.docs_tools();
    repo.accepted_plan();
    let feature = repo.path("sdlc/feat");
    deploy::pr_body(&repo.ctx, &feature).unwrap();
    assert!(repo.read("sdlc/feat/pr-body.md").contains("### Documents\n- none"));
    source(&repo, "feat", "plan", json!({}));
    assert!(ok(&repo.run(&["docs", "render", "plan"])));
    deploy::pr_body(&repo.ctx, &feature).unwrap();
    assert!(repo.read("sdlc/feat/pr-body.md").contains("### Documents\n- plan: sdlc/feat/docs/plan.html (9/9 showcase, 0 errors, 0 warnings)"));
}

#[test]
fn maintain_document_is_ungated_and_reported() {
    let mut repo = Repo::new();
    repo.docs_tools();
    repo.write("sdlc/bands.toml", "[metrics.m]\nbad = \"high\"\n");
    for _ in 0..3 {
        repo.run(&["maintain", "ingest", "m", "--value", "1.0"]);
    }
    let out = repo.run(&["maintain", "watch"]);
    assert!(out["docs"].as_str().unwrap().starts_with("stage document missing; author maintain.json in sdlc/docs"), "{out}");
    repo.write("sdlc/docs/maintain.json", &(pyjson::dumps(&json!({"schema_version": 1, "meta": {"title": "bands", "quality_profile": "showcase"}})) + "\n"));
    let out = repo.run(&["docs", "render", "maintain"]);
    assert_eq!(out["html"], json!(repo.path("sdlc/docs/maintain.html")));
    let receipt = repo.json("sdlc/docs/maintain.receipt.json");
    assert_eq!((receipt["type"].clone(), receipt["sources"][0]["resource"].clone()), (json!("lifecycle"), json!("sdlc/bands.toml")));
    assert!(repo.run(&["maintain", "watch"]).get("docs").is_none());
    repo.write("sdlc/bands.toml", "[metrics.m]\nbad = \"low\"\n");
    assert!(repo.run(&["maintain", "watch"])["docs"].as_str().unwrap().starts_with("stage document is stale: sdlc/bands.toml changed"));
    repo.ctx.env.set("SDLC_DOCS", "off");
    assert!(repo.run(&["maintain", "watch"]).get("docs").is_none());
}

#[test]
fn check_verdict_carries_the_authoring_recipe() {
    let mut repo = Repo::new();
    repo.docs_tools();
    repo.accepted_intent();
    let out = repo.run(&["docs", "check", "plan"]);
    let recipe = out["recipe"].as_str().unwrap();
    assert!(recipe.contains("Archify `architecture`") && recipe.contains("schemas/architecture.schema.json"));
    assert!(recipe.contains(&format!("Generated by sdlc from plan sources @ {};", &out["source_digest"].as_str().unwrap()[..12])));
    assert!(recipe.contains("at most two rounds") && recipe.contains("Never run Archify's update checker, `preview` or `visual-check` inside a stage"));
    assert!(recipe.contains("sdlc docs open plan"));
    assert!(repo.run(&["docs", "check", "maintain"])["recipe"].as_str().unwrap().contains("Archify `lifecycle`"));
}

#[test]
fn stage_commands_carry_the_docs_step() {
    let root = common::plugin_dir();
    for stage in ["plan", "design", "build", "test", "deploy", "maintain"] {
        let text = std::fs::read_to_string(root.join(format!("commands/{stage}.md"))).unwrap();
        assert!(text.contains(&format!("sdlc docs render {stage}")), "{stage}");
        assert!(text.contains(&format!("the `recipe` in `sdlc docs check {stage}`")), "{stage}");
        if stage != "maintain" {
            assert!(text.contains(&format!("sdlc docs open {stage}")), "{stage}");
        }
    }
    let readme = std::fs::read_to_string(root.join("README.md")).unwrap();
    assert!(readme.contains("[docs]") && readme.contains("SDLC_DOCS=off") && readme.contains("npx -y skills add tt-a1i/archify"));
}

#[test]
fn accept_keeps_the_document_fresh_and_stays_idempotent() {
    let mut repo = Repo::new();
    repo.docs_tools();
    repo.run(&["plan", "new", "Feat"]);
    repo.fill("sdlc/feat/intent.md", INTENT_BODY);
    source(&repo, "feat", "plan", json!({}));
    assert!(ok(&repo.run(&["docs", "render", "plan"])));
    assert!(ok(&repo.run(&["plan", "accept"])));
    assert_eq!(repo.run(&["docs", "check", "plan"])["fresh"], true);
    assert!(ok(&repo.run(&["plan", "accept"])));
}

#[test]
fn disabled_verdict_precedes_feature_lookup() {
    let repo = Repo::new();
    assert_eq!(repo.run(&["docs", "check", "plan"])["skipped"], "docs disabled");
}

#[test]
fn docs_dir_is_validated_and_validation_line_is_numbers_only() {
    let mut repo = Repo::new();
    repo.docs_tools();
    repo.accepted_intent();
    repo.toml_config(&[("docs", &[("dir", json!("../outside"))])]);
    source(&repo, "feat", "plan", json!({}));
    assert!(repo.run(&["docs", "render", "plan"])["reason"].as_str().unwrap().starts_with("[docs] dir '../outside' must be a relative path"));
    assert_eq!(
        docs::validation(&json!({"validation": {"checksPassed": "9<script>", "checkCount": 9, "errors": null, "warnings": 0}}), "showcase"),
        "?/9 showcase, ? errors, 0 warnings"
    );
    assert_eq!(docs::validation(&json!({}), "showcase"), "?/? showcase, ? errors, ? warnings");
    repo.toml_config(&[("docs", &[("dir", json!("docs"))])]);
    assert!(ok(&repo.run(&["docs", "render", "plan"])));
    let receipt = "sdlc/feat/docs/plan.receipt.json";
    repo.write(receipt, &repo.read(receipt).replace("9/9 showcase, 0 errors, 0 warnings", "<script>alert(1)</script>"));
    assert_eq!(docs::documents(&repo.ctx, &repo.path("sdlc/feat")).unwrap(), vec!["- plan: sdlc/feat/docs/plan.html (unrecognised receipt)"]);
    repo.toml_config(&[("docs", &[("enabled", json!(false)), ("dir", json!("../outside"))])]);
    assert_eq!(repo.run(&["docs", "check", "plan"])["skipped"], "docs disabled");
}

#[test]
fn run_cmd_timeout_and_missing_program_keep_the_completed_process_shape() {
    let repo = Repo::new();
    let opts = project::Opts { timeout: Some(std::time::Duration::from_millis(200)), ..Default::default() };
    let out = project::run_cmd(&repo.ctx, &["sh", "-c", "echo partial; sleep 5"], opts);
    assert_eq!((out.code, out.stderr.as_str()), (124, "timed out after 0.2s"));
    let out = project::run_cmd(&repo.ctx, &["no-such-program-xyz"], project::Opts::default());
    assert_eq!((out.code, out.stdout.as_str(), out.stderr.as_str()), (127, "", "no-such-program-xyz not found on PATH"));
}

#[test]
fn draft_writes_the_build_source_from_the_order_of_work() {
    let mut repo = Repo::new();
    repo.docs_tools();
    repo.accepted_spec();
    repo.run(&["build", "new"]);
    let steps: Vec<String> = (1..8).map(|i| format!("{i}. step {i}: tests/test_x.py::test_{i} fails first")).collect();
    repo.fill("sdlc/feat/plan.md", PLAN_BODY);
    repo.fill("sdlc/feat/plan.md", &[("Order of work", &steps.join("\n"))]);
    let out = repo.run(&["docs", "draft", "build"]);
    assert_eq!(out["next"], "sdlc docs render build", "{out}");
    let data = repo.json("sdlc/feat/docs/build.json");
    assert_eq!(out["source"], json!(repo.path("sdlc/feat/docs/build.json")));
    assert_eq!(data["diagram_type"], "workflow");
    let work: Vec<&Value> = data["nodes"].as_array().unwrap().iter().filter(|n| n["lane"] == "work").collect();
    assert_eq!(work.iter().map(|n| n["label"].as_str().unwrap()).collect::<Vec<_>>(), ["Steps 1-2", "Steps 3-4", "Steps 5-6", "Step 7"]);
    assert_eq!(work.iter().map(|n| n["col"].as_u64().unwrap()).collect::<Vec<_>>(), [0, 2, 3, 5]);
    assert_eq!(data["mainPath"], json!(["s1", "s2", "s3", "s4", "commit"]));
    assert_eq!(data["meta"]["quality_profile"], "showcase");
    let digest = repo.run(&["docs", "check", "build"])["source_digest"].as_str().unwrap().to_owned();
    assert!(data["cards"][0]["items"][0].as_str().unwrap().starts_with(&format!("Drafted by sdlc from build sources @ {};", &digest[..12])));
    assert_eq!(data["cards"][1]["items"].as_array().unwrap().last().unwrap(), "1 more steps in plan.md");
    assert!(ok(&repo.run(&["docs", "render", "build"])));
    assert_eq!(repo.run(&["docs", "check", "build"])["fresh"], true);
    assert!(ok(&repo.run(&["docs", "draft", "build"])));
    repo.fill("sdlc/feat/plan.md", &[("Order of work", "prose, no list")]);
    assert!(repo.run(&["docs", "draft", "build"])["reason"].as_str().unwrap().contains("no list items"));
}

#[test]
fn draft_keeps_a_hand_authored_source_and_only_covers_mapped_stages() {
    let mut repo = Repo::new();
    repo.docs_tools();
    repo.accepted_intent();
    assert!(repo.run(&["docs", "draft", "plan"])["reason"].as_str().unwrap().starts_with("no mechanical draft for plan;"));
    let src = source(&repo, "feat", "deploy", json!({}));
    assert_eq!(repo.run(&["docs", "draft", "deploy"])["reason"], "sdlc/feat/docs/deploy.json was authored by hand; delete it to draft it again");
    let data: Value = serde_json::from_str(&std::fs::read_to_string(src).unwrap()).unwrap();
    assert_eq!(data["meta"]["title"], "deploy");
}

#[test]
fn draft_lays_out_the_deploy_tiers_and_refuses_shapes_it_cannot() {
    let mut repo = Repo::new();
    repo.docs_tools();
    repo.accepted_intent();
    repo.toml_config(&[("deploy", &[("rollback", json!("git revert --no-edit HEAD"))])]);
    assert!(ok(&repo.run(&["docs", "draft", "deploy"])));
    let data = repo.json("sdlc/feat/docs/deploy.json");
    let rail: Vec<(&str, &str)> = data["states"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["lane"] == "main")
        .map(|s| (s["label"].as_str().unwrap(), s["type"].as_str().unwrap()))
        .collect();
    assert_eq!(rail, [("PR open", "start"), ("dev", "active"), ("staging", "decision"), ("production", "waiting"), ("Live", "success")]);
    let moves = data["transitions"].as_array().unwrap();
    assert!(moves.contains(&json!({"from": "env3", "to": "approval", "variant": "security"})));
    assert!(moves.contains(&json!({"from": "env2", "to": "rehearsal", "variant": "emphasis"})));
    assert_eq!(
        data["cards"][1]["items"].as_array().unwrap()[1..],
        [json!("rollback: git revert --no-edit HEAD"), json!("production asks first, after a rehearsed rollback")]
    );
    repo.write(".sdlc.toml", &(repo.read(".sdlc.toml") + "\n[deploy.environments]\ndev = \"gate\"\n"));
    assert!(repo.run(&["docs", "draft", "deploy"])["reason"].as_str().unwrap().contains("gate on the first environment (dev)"));
}

#[test]
fn draft_lists_the_watched_bands_in_the_maintain_source() {
    let mut repo = Repo::new();
    repo.docs_tools();
    repo.write("sdlc/bands.toml", "[metrics.error_rate]\nbad = \"high\"\n[metrics.throughput]\nwindow = 10\n");
    assert!(ok(&repo.run(&["docs", "draft", "maintain"])));
    let data = repo.json("sdlc/docs/maintain.json");
    assert_eq!(data["diagram_type"], "lifecycle");
    assert_eq!(data["cards"][1]["items"], json!(["error_rate (bad = high, window 30)", "throughput (bad = both, window 10)"]));
    assert_eq!(data["cards"][0]["items"][1], "Source: sdlc/bands.toml");
    assert!(ok(&repo.run(&["docs", "render", "maintain"])));
    assert!(repo.run(&["maintain", "watch"]).get("docs").is_none());
}
