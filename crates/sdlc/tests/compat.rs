//! What the Python runtime wrote (crates/sdlc/tests/fixtures/legacy, from `xtask capture-fixtures`) still parses.

use sdlc::artifacts as a;
use std::path::{Path, PathBuf};

fn legacy(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/legacy").join(rel)
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(legacy(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

#[test]
fn artifacts_legacy_parses() {
    for (name, required) in [("intent.md", "intent.md"), ("spec.md", "spec.md"), ("plan.md", "plan.md"), ("review.md", "review.md")] {
        let text = read(&format!("sdlc/feat/{name}"));
        assert!(a::validate(&text, a::required(required)).is_empty(), "{name}: {:?}", a::validate(&text, a::required(required)));
    }
    assert_eq!(a::status(&read("sdlc/feat/plan.md")).as_deref(), Some("accepted"));
    assert_eq!(a::title(&read("sdlc/feat/intent.md")), "Feat");
    assert_eq!(a::list_items(&a::section(&read("sdlc/feat/plan.md"), "Files that change").unwrap()), vec!["src/feat.py", "tests/test_feat.py"]);
    assert_eq!(a::requirement_ids(&read("sdlc/feat/spec.md")), vec![1]);
}
