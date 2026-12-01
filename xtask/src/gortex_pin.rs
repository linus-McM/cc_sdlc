use std::path::Path;
use std::process::Command;

/// The tarballs sdlc installs from, sorted: Linux and macOS, amd64 and arm64.
pub const ASSETS: &[&str] = &["gortex_darwin_amd64.tar.gz", "gortex_darwin_arm64.tar.gz", "gortex_linux_amd64.tar.gz", "gortex_linux_arm64.tar.gz"];
pub const PATH: &str = "plugin/bin/GORTEX_SHA256SUMS";
const RELEASES: &str = "https://github.com/zzet/gortex/releases/download";
const IDENTITY: &str = r"https://github\.com/zzet/gortex/\.github/workflows/.+@refs/tags/v.+";
const ISSUER: &str = "https://token.actions.githubusercontent.com";

/// `# gortex <version>` then one `<sha256>  <asset>` line per asset, in ASSETS order.
pub fn render(version: &str, checksums: &str) -> Result<String, String> {
    let mut out = format!("# gortex {version}\n");
    for asset in ASSETS {
        let line = checksums.lines().find(|l| l.ends_with(&format!("  {asset}"))).ok_or(format!("checksums.txt for v{version} has no {asset}"))?;
        out.push_str(line.trim());
        out.push('\n');
    }
    Ok(out)
}

/// The version a GORTEX_SHA256SUMS text pins.
pub fn current(text: &str) -> Option<String> {
    text.lines().next()?.strip_prefix("# gortex ").map(|v| v.trim().to_owned())
}

fn fetch(url: &str, to: &Path) -> Result<(), String> {
    let ok = Command::new("curl").args(["-fsSL", "--retry", "2", "-o"]).arg(to).arg(url).status().map_err(|e| format!("curl: {e}"))?.success();
    if ok { Ok(()) } else { Err(format!("download of {url} failed")) }
}

/// checksums.txt for `version`, signature-checked when cosign is available.
fn checksums(version: &str) -> Result<String, String> {
    let dir = std::env::temp_dir().join(format!("sdlc-gortex-pin-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let base = format!("{RELEASES}/v{version}");
    let result = (|| {
        for name in ["checksums.txt", "checksums.txt.sig", "checksums.txt.pem"] {
            fetch(&format!("{base}/{name}"), &dir.join(name))?;
        }
        if Command::new("cosign").arg("version").output().is_ok_and(|o| o.status.success()) {
            let verified = Command::new("cosign")
                .args(["verify-blob", "--certificate"])
                .arg(dir.join("checksums.txt.pem"))
                .arg("--signature")
                .arg(dir.join("checksums.txt.sig"))
                .args(["--certificate-identity-regexp", IDENTITY, "--certificate-oidc-issuer", ISSUER])
                .arg(dir.join("checksums.txt"))
                .output()
                .map_err(|e| format!("cosign: {e}"))?;
            if !verified.status.success() {
                return Err(format!("cosign could not verify checksums.txt of v{version}: {}", String::from_utf8_lossy(&verified.stderr).trim()));
            }
            eprintln!("cosign: checksums.txt of v{version} verified");
        } else if std::env::var_os("CI").is_some() {
            return Err("cosign is not on PATH; CI verifies the Gortex checksums signature (sigstore/cosign-installer)".into());
        } else {
            eprintln!("cosign not on PATH: checksums.txt of v{version} is not signature-checked");
        }
        std::fs::read_to_string(dir.join("checksums.txt")).map_err(|e| e.to_string())
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

pub fn main(root: &Path, args: &[String]) -> Result<bool, String> {
    let path = root.join(PATH);
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    let check = args.iter().any(|a| a == "--check");
    let version = args.iter().find(|a| !a.starts_with("--")).map(|v| v.trim_start_matches('v').to_owned()).or_else(|| current(&committed));
    let Some(version) = version else { return Err(format!("usage: xtask gortex-pin <version> [--check]; {PATH} names none yet")) };
    let text = render(&version, &checksums(&version)?)?;
    if check {
        if text != committed {
            eprintln!("{PATH} does not match the v{version} release; run: cargo run -q -p xtask -- gortex-pin {version}");
            return Ok(false);
        }
        println!("{PATH} matches the v{version} release");
        return Ok(true);
    }
    std::fs::write(&path, &text).map_err(|e| format!("{PATH}: {e}"))?;
    println!("{PATH} pins gortex {version}");
    Ok(true)
}
