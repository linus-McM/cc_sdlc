use std::path::Path;
use xtask::bump;

fn tree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(root.join("plugin/.claude-plugin")).unwrap();
    std::fs::write(root.join("plugin/.claude-plugin/plugin.json"), "{\n  \"name\": \"sdlc\",\n  \"version\": \"0.2.0\"\n}\n").unwrap();
    std::fs::write(root.join(".claude-plugin/marketplace.json"), "{\"plugins\": [{\"name\": \"sdlc\", \"version\": \"0.2.0\"}]}\n").unwrap();
    std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/sdlc\"]\n\n[workspace.package]\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace.dependencies]\nregex = { version = \"1\" }\n").unwrap();
    std::fs::write(root.join("Cargo.lock"), "version = 4\n\n[[package]]\nname = \"regex\"\nversion = \"1.11.0\"\n\n[[package]]\nname = \"sdlc\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"xtask\"\nversion = \"0.1.0\"\n").unwrap();
    dir
}

fn read(root: &Path, rel: &str) -> String {
    std::fs::read_to_string(root.join(rel)).unwrap()
}

#[test]
fn bump_parts() {
    assert_eq!(bump::bump("0.2.0", "patch").unwrap(), "0.2.1");
    assert_eq!(bump::bump("0.2.9", "minor").unwrap(), "0.3.0");
    assert_eq!(bump::bump("1.4.2", "major").unwrap(), "2.0.0");
    assert!(bump::bump("0.2", "patch").is_err());
}

#[test]
fn write_syncs_every_version_file() {
    let dir = tree();
    let root = dir.path();
    assert_eq!(bump::current(root).unwrap(), "0.2.0");
    let mut written: Vec<String> = bump::write(root, "0.2.1").unwrap().iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    written.sort();
    assert_eq!(written, ["Cargo.lock", "Cargo.toml", "marketplace.json", "plugin.json"]);
    assert!(read(root, "plugin/.claude-plugin/plugin.json").contains("\"version\": \"0.2.1\""));
    assert!(read(root, "plugin/.claude-plugin/plugin.json").starts_with("{\n  "));
    assert!(read(root, ".claude-plugin/marketplace.json").contains("\"version\": \"0.2.1\""));
    let cargo = read(root, "Cargo.toml");
    assert!(cargo.contains("[workspace.package]\nversion = \"0.2.1\"") && cargo.contains("regex = { version = \"1\" }"));
    let lock = read(root, "Cargo.lock");
    assert!(
        lock.contains("name = \"sdlc\"\nversion = \"0.2.1\"")
            && lock.contains("name = \"xtask\"\nversion = \"0.2.1\"")
            && lock.contains("name = \"regex\"\nversion = \"1.11.0\"")
    );
}

#[test]
fn main_bumps_only_when_head_equals_base() {
    let dir = tree();
    let root = dir.path().to_string_lossy().into_owned();
    let run = |args: &[&str]| bump::main(&args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
    let (code, out) = run(&["--root", &root, "--base", "0.2.0", "--part", "patch"]);
    assert_eq!(code, 0);
    assert!(out.contains("0.2.0 -> 0.2.1"), "{out}");
    let (code, out) = run(&["--root", &root, "--base", "0.2.0", "--part", "patch"]);
    assert_eq!((code, out.as_str()), (0, "version already at or past the patch bump of 0.2.0: 0.2.1 >= 0.2.1; nothing to do\n"));
    assert_eq!(bump::current(dir.path()).unwrap(), "0.2.1");
    let (code, out) = run(&["--root", &root, "--base", "0.3.0", "--part", "patch"]);
    assert!(code == 1 && out.contains("behind"));
    let (code, _) = run(&["--root", &root, "--labels", "bug,release:minor"]);
    assert!(code == 0 && bump::current(dir.path()).unwrap() == "0.3.0");
}

#[test]
fn main_raises_an_earlier_bump_to_a_label_added_later() {
    let dir = tree();
    let root = dir.path().to_string_lossy().into_owned();
    let run = |args: &[&str]| bump::main(&args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
    assert_eq!(run(&["--root", &root, "--base", "0.2.0", "--part", "patch"]).0, 0, "opened before the label landed");
    let (code, out) = run(&["--root", &root, "--base", "0.2.0", "--part", "minor"]);
    assert!(code == 0 && out.contains("0.2.1 -> 0.3.0") && bump::current(dir.path()).unwrap() == "0.3.0", "the labeled run: {out}");
    let (code, out) = run(&["--root", &root, "--base", "0.2.0", "--part", "patch"]);
    assert_eq!(
        (code, out.as_str()),
        (0, "version already at or past the patch bump of 0.2.0: 0.3.0 >= 0.2.1; nothing to do\n"),
        "removing the label never lowers it"
    );
    assert_eq!(bump::current(dir.path()).unwrap(), "0.3.0");
}

#[test]
fn repository_lock_matches_the_plugin_version() {
    let root = xtask::repo_root();
    let version = bump::current(&root).unwrap();
    assert!(read(&root, "Cargo.lock").contains(&format!("name = \"sdlc\"\nversion = \"{version}\"")), "a bump that skips Cargo.lock leaves it stale");
    assert!(read(&root, "Cargo.toml").contains(&format!("[workspace.package]\nversion = \"{version}\"")));
}

#[test]
fn part_from_labels() {
    assert_eq!(bump::part_from_labels(&["bug", "release:minor"]), "minor");
    assert_eq!(bump::part_from_labels(&["release:major", "release:minor"]), "major");
    assert_eq!(bump::part_from_labels(&[]), "patch");
}
