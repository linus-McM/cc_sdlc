use sdlc::artifacts as a;

fn map(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
}

#[test]
fn slugify_collapses_punctuation_and_case() {
    assert_eq!(a::slugify("Claims status: self-service!"), "claims-status-self-service");
}

#[test]
fn sections_parse_headings_to_bodies() {
    let md = "# T\nStatus: draft\n\n## Problem\nfoo\nbar\n\n## Outcome\nbaz\n";
    assert_eq!(a::sections(md), map(&[("Problem", "foo\nbar"), ("Outcome", "baz")]));
}

#[test]
fn meta_roundtrip() {
    let md = "# Intent: T\nAuthor: x. Status: draft. Risk: low.\n\n## Problem\nfoo\n";
    assert_eq!(a::status(md).as_deref(), Some("draft"));
    assert_eq!(a::meta(md, "Risk").as_deref(), Some("low"));
    assert_eq!(a::title(md), "T");
    let accepted = a::set_meta(md, "Status", "accepted");
    assert_eq!(a::status(&accepted).as_deref(), Some("accepted"));
    assert!(!accepted.contains("Status: draft"));
}

#[test]
fn set_section_replaces_only_that_body() {
    let md = "# T\n\n## A\n<x>\n\n## B\nkeep\n";
    let out = a::set_section(md, "A", "new");
    assert_eq!(a::sections(&out), map(&[("A", "new"), ("B", "keep")]));
}

#[test]
fn glob_semantics() {
    let g = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert!(a::matches("tests/unit/test_a.py", &g(&["tests/**"])));
    assert!(a::matches("pkg/test_a.py", &g(&["test_*.py"])));
    assert!(a::matches("a/b.test.ts", &g(&["*.test.*"])));
    assert!(!a::matches("src/a.py", &g(&["tests/**", "test_*.py"])));
    assert!(!a::matches("src/gen2/a.py", &g(&["src/gen/**"])));
}

#[test]
fn validate_reports_missing_and_placeholder_sections() {
    let md = "# T\nStatus: draft\n\n## Problem\n<describe>\n\n## Outcome\nreal\n";
    assert_eq!(a::validate(md, &["Problem", "Outcome", "Constraints"]), vec!["unfilled section: Problem", "missing section: Constraints"]);
}

#[test]
fn validate_passes_complete_document() {
    let md = "# T\nStatus: draft\n\n## Problem\nreal\n\n## Outcome\nreal\n";
    assert!(a::validate(md, &["Problem", "Outcome"]).is_empty());
}

#[test]
fn list_items_parses_bullets_and_commas() {
    assert_eq!(a::list_items("- a/b.py (new)\n- c.py, d/e.py\nplain.py"), vec!["a/b.py", "c.py", "d/e.py", "plain.py"]);
}

#[test]
fn list_items_keeps_dotfile_paths() {
    let body = "- .gitignore\n- .claude-plugin/plugin.json (new)\n2. src/x.py, tests/t.py\n* .sdlc.toml";
    assert_eq!(a::list_items(body), vec![".gitignore", ".claude-plugin/plugin.json", "src/x.py", "tests/t.py", ".sdlc.toml"]);
}

#[test]
fn numbered_requirements_and_citations() {
    let spec = "# Spec: T\n\n## Requirements\n1. one\n  2. nested\n3) three\n\n## Design\nd\n";
    assert_eq!(a::requirement_ids(spec), vec![1, 3]);
    assert_eq!(a::cited("1. do x (R1, R3) not XR4"), [1, 3].into_iter().collect());
    assert_eq!(a::numbered("1. a\n2. b\n"), vec![(1, "a".to_owned()), (2, "b".to_owned())]);
}

#[test]
fn render_fills_named_fields() {
    assert_eq!(a::format_fields("# {title} {{x}}\n{date}", &[("title", "T"), ("date", "d")]).unwrap(), "# T {x}\nd");
    assert!(a::format_fields("{missing}", &[]).is_err());
}
