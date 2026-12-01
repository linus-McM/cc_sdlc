mod common;

use sdlc::launcher;
use std::path::{Path, PathBuf};
use std::process::Command;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A fake curl: `-o OUT URL` copies the asset named by the URL's last segment from $STORE, else exits 22 (HTTP 404).
const FAKE_CURL: &str = "#!/bin/sh\nOUT=\"\"; PREV=\"\"; for a in \"$@\"; do [ \"$PREV\" = \"-o\" ] && OUT=$a; PREV=$a; URL=$a; done\necho \"curl $URL\" >> \"$STORE/calls.log\"\nA=$(basename \"$URL\")\n[ -f \"$STORE/$A\" ] || exit 22\ncp \"$STORE/$A\" \"$OUT\"\n";

struct Box {
    _tmp: tempfile::TempDir,
    plugin: PathBuf,
    project: PathBuf,
    store: PathBuf,
    bin: PathBuf,
}

fn asset() -> String {
    let os = String::from_utf8(Command::new("uname").arg("-s").output().unwrap().stdout).unwrap();
    let arch = String::from_utf8(Command::new("uname").arg("-m").output().unwrap().stdout).unwrap();
    format!("sdlc-{}-{}", os.trim(), arch.trim())
}

fn sha(path: &Path) -> String {
    let out = Command::new("shasum").args(["-a", "256"]).arg(path).output().unwrap();
    String::from_utf8(out.stdout).unwrap().split_whitespace().next().unwrap().to_owned()
}

fn chmod(path: &Path) {
    Command::new("chmod").args(["755", path.to_str().unwrap()]).status().unwrap();
}

/// A plugin dir with bin/SHA256SUMS, a release store holding `binary` as this host's asset (listed with `listed_sum`), and a fake curl.
fn sandbox(binary: &str, listed_sum: Option<&str>) -> Box {
    let tmp = tempfile::tempdir().unwrap();
    let (plugin, store, bin, project) = (tmp.path().join("plugin"), tmp.path().join("store"), tmp.path().join("fakebin"), tmp.path().join("project"));
    for d in [&plugin.join("bin"), &store, &bin, &project] {
        std::fs::create_dir_all(d).unwrap();
    }
    let asset_path = store.join(asset());
    std::fs::write(&asset_path, binary).unwrap();
    let sum = listed_sum.map_or_else(|| sha(&asset_path), str::to_owned);
    std::fs::write(plugin.join("bin/SHA256SUMS"), format!("{sum}  {}\n0000  sdlc-Other-arch\n", asset())).unwrap();
    std::fs::write(bin.join("curl"), FAKE_CURL).unwrap();
    chmod(&bin.join("curl"));
    Box { _tmp: tmp, plugin, project, store, bin }
}

fn fake_sdlc(version: &str) -> String {
    format!("#!/bin/sh\n[ \"$1\" = --version ] && {{ echo \"sdlc {version}\"; exit 0; }}\necho \"ran $*\"\n")
}

fn run(b: &Box, line: &str, stdin: &str) -> (i32, String) {
    use std::io::Write;
    let path = format!("{}:{}", b.bin.display(), common::system_bin().display());
    let mut child = Command::new("sh")
        .args(["-c", line])
        .env("PATH", path)
        .env("CLAUDE_PLUGIN_ROOT", &b.plugin)
        .env("CLAUDE_PROJECT_DIR", &b.project)
        .env("STORE", &b.store)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // The line may exit before reading stdin; a closed pipe is not a failure.
    if let Err(e) = child.stdin.take().unwrap().write_all(stdin.as_bytes()) {
        assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe, "{e}");
    }
    let out = child.wait_with_output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned())
}

fn calls(b: &Box) -> Vec<String> {
    std::fs::read_to_string(b.store.join("calls.log")).map(|t| t.lines().map(str::to_owned).collect()).unwrap_or_default()
}

#[test]
fn binary_reports_its_version() {
    let out = Command::new(env!("CARGO_BIN_EXE_sdlc")).arg("--version").output().unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), format!("sdlc {VERSION}"));
}

#[test]
fn missing_binary_is_fetched_verified_and_run() {
    let b = sandbox(&fake_sdlc(VERSION), None);
    let (code, out) = run(&b, &launcher::hook(VERSION, "session-start"), "{}");
    assert_eq!((code, out.trim()), (0, "ran hook session-start"));
    assert_eq!(calls(&b), [format!("curl {}/v{VERSION}/{}", launcher::RELEASES, asset())]);
    assert!(b.plugin.join("bin/sdlc").exists() && !b.plugin.join("bin").join(asset()).exists());
}

#[test]
fn local_binary_skips_download() {
    let b = sandbox("unused", None);
    std::fs::write(b.plugin.join("bin/sdlc"), fake_sdlc(VERSION)).unwrap();
    chmod(&b.plugin.join("bin/sdlc"));
    let (code, out) = run(&b, &launcher::hook(VERSION, "session-start"), "{}");
    assert_eq!((code, out.trim()), (0, "ran hook session-start"));
    assert!(calls(&b).is_empty());
}

#[test]
fn version_mismatch_refetches() {
    let b = sandbox(&fake_sdlc(VERSION), None);
    std::fs::write(b.plugin.join("bin/sdlc"), fake_sdlc("0.9.0")).unwrap();
    chmod(&b.plugin.join("bin/sdlc"));
    let (code, _) = run(&b, &launcher::hook(VERSION, "session-start"), "{}");
    assert_eq!(code, 0);
    assert_eq!(calls(&b).len(), 1);
    let now = Command::new(b.plugin.join("bin/sdlc")).arg("--version").output().unwrap();
    assert_eq!(String::from_utf8(now.stdout).unwrap().trim(), format!("sdlc {VERSION}"));
}

#[test]
fn checksum_mismatch_refuses() {
    let b = sandbox(&fake_sdlc(VERSION), Some("deadbeef"));
    let (code, out) = run(&b, &launcher::hook(VERSION, "session-start"), "{}");
    assert_eq!(code, 0, "a hook never blocks the session");
    assert!(out.contains("could not be installed"), "{out}");
    assert!(!b.plugin.join("bin/sdlc").exists() && !b.plugin.join("bin").join(asset()).exists(), "nothing unverified is left behind");
    let unlisted = sandbox(&fake_sdlc(VERSION), None);
    std::fs::write(unlisted.plugin.join("bin/SHA256SUMS"), "").unwrap();
    run(&unlisted, &launcher::hook(VERSION, "session-start"), "{}");
    assert!(!unlisted.plugin.join("bin/sdlc").exists(), "an asset the sums file does not list is never installed");
}

/// The tool-use hooks run on every Edit and Bash call, so their line first execs an installed binary as is: no
/// `--version` check, no download. A missing binary skips a post-tool hook with exit 0.
#[test]
fn tool_hooks_exec_the_installed_binary_as_is() {
    for event in ["pre-edit", "pre-bash", "post-edit", "post-bash"] {
        let line = launcher::hook(VERSION, event);
        let fast = line.split("; ").take(2).collect::<Vec<_>>().join("; ");
        assert_eq!(fast, format!(r#"D="${{CLAUDE_PLUGIN_ROOT}}/bin"; [ -x "$D/sdlc" ] && exec "$D/sdlc" hook {event}"#), "{line}");
        let b = sandbox(&fake_sdlc(VERSION), None);
        std::fs::write(b.plugin.join("bin/sdlc"), fake_sdlc("0.9.0")).unwrap();
        chmod(&b.plugin.join("bin/sdlc"));
        let (code, out) = run(&b, &line, "{}");
        assert_eq!((code, out.trim()), (0, format!("ran hook {event}").as_str()), "{event}: the installed binary runs as is");
        assert!(calls(&b).is_empty());
    }
    for event in ["post-edit", "post-bash"] {
        let line = launcher::hook(VERSION, event);
        for word in ["--version", "uname", "curl", "$("] {
            assert!(!line.contains(word), "{word:?} in the {event} line: {line}");
        }
        let b = sandbox(&fake_sdlc(VERSION), None);
        let (code, out) = run(&b, &line, "{}");
        assert_eq!((code, out.as_str()), (0, ""), "{event}: a missing binary skips the hook");
        assert!(calls(&b).is_empty() && !b.plugin.join("bin/sdlc").exists(), "{event}: a post-tool hook never downloads");
    }
}

/// Deleting the binary never switches the guards off: a pre-tool hook reinstalls it, and when that fails it refuses the
/// tool call in an sdlc project (and stays out of the way elsewhere).
#[test]
fn guard_hooks_reinstall_a_missing_binary_or_refuse() {
    for event in ["pre-edit", "pre-bash"] {
        let line = launcher::hook(VERSION, event);
        let b = sandbox(&fake_sdlc(VERSION), None);
        let (code, out) = run(&b, &line, "{}");
        assert_eq!((code, out.trim()), (0, format!("ran hook {event}").as_str()), "{event}: the missing binary is reinstalled");
        assert_eq!(calls(&b).len(), 1);
        let offline = sandbox(&fake_sdlc(VERSION), None);
        std::fs::remove_file(offline.store.join(asset())).unwrap();
        let (code, out) = run(&offline, &line, "{}");
        assert_eq!((code, out.as_str()), (0, ""), "{event}: outside an sdlc project a failed install stays silent");
        std::fs::write(offline.project.join(".sdlc.toml"), "").unwrap();
        let (code, out) = run(&offline, &line, "{}");
        assert_eq!(code, 0);
        let refusal: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(refusal["hookSpecificOutput"]["permissionDecision"], "deny", "{event}: {out}");
    }
}

#[test]
fn unsupported_host_notes_and_exits_zero() {
    let b = sandbox(&fake_sdlc(VERSION), None);
    std::fs::remove_file(b.store.join(asset())).unwrap();
    let (code, out) = run(&b, &launcher::hook(VERSION, "session-start"), "{}");
    assert_eq!(code, 0);
    let note: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(note["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert!(note["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains("could not be installed"));
    let (code, out) = run(&b, &launcher::hook(VERSION, "pre-bash"), "{}");
    assert_eq!((code, out.as_str()), (0, ""));
}

#[test]
fn command_download_failure_prints_one_blocked_verdict() {
    let b = sandbox(&fake_sdlc(VERSION), None);
    std::fs::remove_file(b.store.join(asset())).unwrap();
    let (code, out) = run(&b, &format!("{} status", launcher::command(VERSION)), "");
    assert_eq!(code, 1);
    assert_eq!(out.lines().count(), 1);
    let verdict: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert!(verdict["ok"] == false && verdict["reason"].as_str().unwrap().contains("could not be installed"));
    assert!(!b.plugin.join("bin/sdlc").exists());
    let good = sandbox(&fake_sdlc(VERSION), None);
    let (code, out) = run(&good, &format!("{} plan new \"a title\"", launcher::command(VERSION)), "");
    assert_eq!((code, out.trim()), (0, "ran plan new a title"));
}

#[test]
fn line_has_no_uv_or_python() {
    for line in [launcher::hook(VERSION, "pre-edit"), launcher::hook(VERSION, "session-start"), launcher::command(VERSION)] {
        for word in ["uv ", "python", "grep", "case ", " if ", "sdlc.py", "hook.py"] {
            assert!(!line.contains(word), "{word:?} in {line}");
        }
        assert!(!line.contains('\n'), "one line");
    }
}

fn plugin_version() -> String {
    let manifest: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(common::plugin_dir().join(".claude-plugin/plugin.json")).unwrap()).unwrap();
    manifest["version"].as_str().unwrap().to_owned()
}

#[test]
fn hooks_json_is_launcher_only() {
    let doc: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(common::plugin_dir().join("hooks/hooks.json")).unwrap()).unwrap();
    let hooks = doc["hooks"].as_object().expect("the top-level hooks key");
    let version = plugin_version();
    let want = [
        ("SessionStart", None, "session-start"),
        ("PreToolUse", Some("Edit|Write|MultiEdit|NotebookEdit"), "pre-edit"),
        ("PreToolUse", Some("Bash"), "pre-bash"),
        ("PostToolUse", Some("Edit|Write|MultiEdit|NotebookEdit"), "post-edit"),
        ("PostToolUse", Some("Bash"), "post-bash"),
    ];
    let mut seen = 0;
    for (kind, matcher, event) in want {
        let entry = hooks[kind]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e.get("matcher").and_then(|m| m.as_str()) == matcher)
            .unwrap_or_else(|| panic!("{kind} {matcher:?}"));
        let command = entry["hooks"][0]["command"].as_str().unwrap();
        assert_eq!(command, launcher::hook(&version, event), "{kind} {matcher:?}");
        for word in ["uv", "grep", "case ", "if ", "python", ".py"] {
            assert!(!command.contains(word), "{word:?} in the {event} hook");
        }
        seen += 1;
    }
    assert_eq!(hooks.values().map(|v| v.as_array().unwrap().len()).sum::<usize>(), seen, "no other hooks");
    assert!(env!("CARGO_PKG_VERSION") == version, "the binary and plugin.json carry one version");
}

/// A release PR may only fill a draft: the assets of a published version are what installed trees checksum against.
#[test]
fn release_never_replaces_published_assets() {
    let text = workflow("release.yml");
    let draft = &text[text.find("  draft:").unwrap()..text.find("  publish:").unwrap()];
    let guard = draft.find("--json isDraft").expect("the draft job checks whether v<version> is still a draft");
    assert!(guard < draft.find("gh release upload").unwrap(), "the check runs before any upload:\n{draft}");
    assert!(draft.contains("is already published"), "a published version refuses the job:\n{draft}");
}

/// main's branch protection requires the status context `test`, and a release label added after opening must rerun the bump.
#[test]
fn ci_reports_the_required_test_check() {
    let text = workflow("ci.yml");
    assert!(text.contains("    types: [opened, synchronize, reopened, labeled, unlabeled]"), "pull_request types:\n{text}");
    let job = &text[text.find("\n  rust:\n").expect("the rust job")..];
    let job = &job[..job.find("run: cargo test --workspace").expect("the rust job runs cargo test")];
    assert!(job.lines().any(|l| l.trim() == "name: test"), "the job running cargo test reports as `test`:\n{job}");
}

/// A push to main publishes the draft its release PR built; a version that is already published is left alone, and a
/// version with no release at all fails the job rather than passing silently.
#[test]
fn publish_skips_a_released_version() {
    let text = workflow("release.yml");
    let publish = &text[text.find("  publish:").expect("a publish job")..];
    let view = publish.lines().find(|l| l.contains("gh release view")).expect("publish reads the release");
    assert!(view.contains("--json isDraft") && !view.contains("|| true") && !view.contains("2>/dev/null"), "a missing release exits non-zero: {view}");
    let skip = publish.find("already released").expect("a published version is a no-op");
    let edit = publish.find(r#"gh release edit "v$V" --draft=false --target "$GITHUB_SHA""#).expect("the draft is published at the merge commit");
    assert!(publish.find("--json isDraft").unwrap() < skip && skip < edit, "check, then skip, then publish:\n{publish}");
    assert!(publish[skip..edit].contains("exit 0"), "the skip ends the job successfully:\n{publish}");
}

fn workflow(name: &str) -> String {
    std::fs::read_to_string(common::plugin_dir().join("../.github/workflows").join(name)).unwrap()
}

/// A push made with GITHUB_TOKEN starts no workflow, so a bump CI pushed would never get its release build or the required
/// `test` check. The version job only checks: it fails with the command the PR author runs and pushes.
#[test]
fn ci_checks_the_version_bump_and_never_pushes_it() {
    let text = workflow("ci.yml");
    let job = &text[text.find("\n  version:\n").expect("a version job")..];
    assert!(!job.contains("git push") && !job.contains("git commit"), "the version job never commits or pushes:\n{job}");
    assert!(job.contains("::error::") && job.contains("cargo run -q -p xtask -- bump --labels"), "it fails with the bump command to run:\n{job}");
}

/// dtolnay/rust-toolchain has no ref per Rust release: every use is `@master` with the channel rust-toolchain.toml pins.
#[test]
fn workflows_install_the_pinned_toolchain() {
    let pinned = std::fs::read_to_string(common::plugin_dir().join("../rust-toolchain.toml")).unwrap();
    let channel = pinned.lines().find_map(|l| l.strip_prefix("channel = ")).expect("a pinned channel").trim_matches('"').to_owned();
    for name in ["ci.yml", "release.yml"] {
        let text = workflow(name);
        let uses: Vec<&str> = text.split("- uses: dtolnay/rust-toolchain").skip(1).collect();
        assert!(!uses.is_empty(), "{name} installs Rust");
        for step in uses {
            let block = &step[..step.find("\n      - ").unwrap_or(step.len())];
            assert!(block.starts_with("@master\n"), "{name}: {block}");
            assert!(block.lines().any(|l| l.trim() == format!("toolchain: {channel}")), "{name} installs {channel}: {block}");
        }
    }
}
