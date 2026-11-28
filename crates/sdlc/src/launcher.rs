//! The one shell line that runs the plugin binary. Claude Code runs hook and command lines through `sh`, and the binary
//! cannot fetch itself, so this line is the only shell logic left: when `bin/sdlc` is missing or reports another version, it
//! downloads this host's release asset (`sdlc-<uname -s>-<uname -m>`) for the plugin's version, installs it only when its
//! `sha256  name` line is in the committed bin/SHA256SUMS, then runs it. It is generated (`xtask gen-launcher`), never hand-edited.

pub const RELEASES: &str = "https://github.com/linus-McM/cc_sdlc/releases/download";

const SESSION_NOTE: &str = r#"{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"sdlc: the sdlc binary for this host could not be installed (download or checksum failed); the /sdlc commands and hooks are off until it is."}}"#;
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

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The hooks.json command for `event`: a failed install never blocks the tool call; at session start it says so.
pub fn hook(version: &str, event: &str) -> String {
    let otherwise = if event == "session-start" { format!("printf '%s\\n' {}; exit 0", quoted(SESSION_NOTE)) } else { "exit 0".to_owned() };
    format!(r#"{}exec "$D/sdlc" hook {event}"#, ensure(version, &otherwise))
}

/// The prefix a stage command puts before `<stage> <action> ...`: a failed install prints one refusal verdict and exits 1.
pub fn command(version: &str) -> String {
    format!(r#"{}"$D/sdlc""#, ensure(version, &format!("printf '%s\\n' {}; exit 1", quoted(COMMAND_REFUSAL))))
}
