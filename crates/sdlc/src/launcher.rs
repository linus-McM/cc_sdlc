//! The one shell line that runs the plugin binary. Claude Code runs hook and command lines through `sh`, and the binary
//! cannot fetch itself, so this line is the only shell logic left: when `bin/sdlc` is missing or reports another version, it
//! downloads this host's release asset (`sdlc-<uname -s>-<uname -m>`) for the plugin's version, installs it only when its
//! `sha256  name` line is in the committed bin/SHA256SUMS, then runs it. Only SessionStart and the stage commands install and
//! verify; the tool-use hooks run on every Edit and Bash call, so their line first execs the installed binary (spawn-free,
//! nothing but `[` and `exec`); when it is missing, the post-tool hooks skip and the pre-tool guards install it. It is generated (`xtask gen-launcher`), never hand-edited.

pub const RELEASES: &str = "https://github.com/linus-McM/cc_sdlc/releases/download";

const SESSION_NOTE: &str = r#"{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"sdlc: the sdlc binary for this host could not be installed (download or checksum failed); the /sdlc commands and hooks are off until it is."}}"#;
const GUARD_REFUSAL: &str = r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"sdlc: the sdlc binary that guards this tool call is missing and could not be installed (download or checksum failed); restart the session to reinstall it."}}"#;
const COMMAND_REFUSAL: &str =
    r#"{"ok": false, "reason": "the sdlc binary for this host could not be installed (download or checksum failed); check the network, then rerun"}"#;

/// Install or update bin/sdlc, then on failure run `otherwise` (which must end the shell).
fn ensure(version: &str, otherwise: &str) -> String {
    format!(
        concat!(
            r#"D="${{CLAUDE_PLUGIN_ROOT}}/bin"; A="sdlc-$(uname -s)-$(uname -m)"; "#,
            r#"[ "$("$D/sdlc" --version 2>/dev/null)" = "sdlc {v}" ] || "#,
            r#"(cd "$D" && curl -fsSL -o "$A" "{url}/v{v}/$A" && "#,
            r#"[ "$(shasum -a 256 "$A" 2>/dev/null || sha256sum "$A")" = "$(sed -n "/  $A\$/p" SHA256SUMS)" ] && "#,
            r#"chmod 755 "$A" && mv -f "$A" sdlc) || {{ rm -f "$D/$A"; {otherwise}; }}; "#,
        ),
        v = version,
        url = RELEASES,
        otherwise = otherwise,
    )
}

/// The hooks.json command for `event`. Session start installs or updates the binary and says so when that fails. The
/// other events exec the installed binary as is (spawn-free); when it is missing, the post-tool hooks skip, but the pre-tool
/// hooks (the guards) install it first, and when that fails they refuse the tool call in an sdlc project, so deleting the
/// binary never switches the guards off.
pub fn hook(version: &str, event: &str) -> String {
    let fast = format!(r#"D="${{CLAUDE_PLUGIN_ROOT}}/bin"; [ -x "$D/sdlc" ] && exec "$D/sdlc" hook {event}; "#);
    if event.starts_with("post-") {
        return format!("{fast}exit 0");
    }
    let otherwise = if event == "session-start" {
        format!("printf '%s\\n' {}; exit 0", crate::project::shell_quote(SESSION_NOTE))
    } else {
        format!(r#"[ -f "${{CLAUDE_PROJECT_DIR:-.}}/.sdlc.toml" ] && printf '%s\n' {}; exit 0"#, crate::project::shell_quote(GUARD_REFUSAL))
    };
    let install = format!(r#"{}exec "$D/sdlc" hook {event}"#, ensure(version, &otherwise));
    if event == "session-start" { install } else { format!("{fast}{install}") }
}

/// The tool-use line as it was before the spawn-free one: install or verify `sdlc --version` on every call, then exec. Not
/// written to hooks.json; `xtask bench-hooks` times it as `verify-line:<event>` to show what the spawn-free line saves.
pub fn verifying_hook(version: &str, event: &str) -> String {
    format!(r#"{}exec "$D/sdlc" hook {event}"#, ensure(version, "exit 0"))
}

/// The prefix a stage command puts before `<stage> <action> ...`: a failed install prints one refusal verdict and exits 1.
pub fn command(version: &str) -> String {
    format!(r#"{}"$D/sdlc""#, ensure(version, &format!("printf '%s\\n' {}; exit 1", crate::project::shell_quote(COMMAND_REFUSAL))))
}
