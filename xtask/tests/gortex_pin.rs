use xtask::gortex_pin::{ASSETS, current, render};

const CHECKSUMS: &str = "1111  gortex_linux_arm64.tar.gz\n2222  gortex_darwin_amd64.tar.gz\n9999  gortex_linux_amd64.deb\n3333  gortex_darwin_arm64.tar.gz\n4444  gortex_linux_amd64.tar.gz\n5555  gortex_windows_amd64.zip\n";

#[test]
fn renders_the_four_tarballs_sorted_under_a_version_header() {
    let text = render("0.64.11", CHECKSUMS).unwrap();
    assert_eq!(
        text,
        "# gortex 0.64.11\n2222  gortex_darwin_amd64.tar.gz\n3333  gortex_darwin_arm64.tar.gz\n4444  gortex_linux_amd64.tar.gz\n1111  gortex_linux_arm64.tar.gz\n"
    );
    assert_eq!(current(&text).as_deref(), Some("0.64.11"));
    assert_eq!(ASSETS.len(), 4);
}

#[test]
fn a_missing_tarball_is_an_error() {
    let err = render("0.64.11", "1111  gortex_linux_arm64.tar.gz\n").unwrap_err();
    assert!(err.contains("gortex_darwin_amd64.tar.gz"), "{err}");
}

#[test]
fn the_committed_pin_parses() {
    let text = std::fs::read_to_string(xtask::repo_root().join("plugin/bin/GORTEX_SHA256SUMS")).unwrap();
    let version = current(&text).expect("a # gortex <version> header");
    let lines: Vec<&str> = text.lines().skip(1).collect();
    assert_eq!(lines.len(), ASSETS.len(), "{text}");
    for (line, asset) in lines.iter().zip(ASSETS) {
        let (sha, name) = line.split_once("  ").unwrap();
        assert!(sha.len() == 64 && sha.chars().all(|c| c.is_ascii_hexdigit()) && name == *asset, "{line}");
    }
    assert!(!version.is_empty());
}
