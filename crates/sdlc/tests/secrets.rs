mod common;

use common::Repo;
use sdlc::secrets;

fn rules(text: &str) -> Vec<String> {
    secrets::scan_text("x.py", text).into_iter().map(|f| f.rule.to_owned()).collect()
}

#[test]
fn each_rule_fires() {
    assert_eq!(rules("password = \"hunter2hunter2\"\n"), ["SDLC-S001"]);
    assert_eq!(rules("db.connect(user='a', passwd='s3cretvalue')\n"), ["SDLC-S001"]);
    assert_eq!(rules("const apiKey: \"abcd1234efgh\"\n"), ["SDLC-S001"]);
    assert_eq!(rules("-----BEGIN RSA PRIVATE KEY-----\nMIIE\n-----END RSA PRIVATE KEY-----\n"), ["SDLC-S002"]);
    assert_eq!(rules("-----BEGIN OPENSSH PRIVATE KEY-----\n"), ["SDLC-S002"]);
    for token in [
        "AKIAIOSFODNN7EXAMPLE",
        "ghp_0123456789abcdefghijklmnopqrstuvwxyzAB",
        "xoxb-1234567890-abcdefghij",
        "sk-ant-api03-abcdefghijklmnopqrstuv",
        "AIzaSyA1234567890abcdefghijklmnopqrstuv",
    ] {
        assert_eq!(rules(&format!("x = {token}\n")), ["SDLC-S003"], "{token}");
    }
    assert_eq!(rules("blob = \"q8Zt3xLp0WnR7vK2mYb9Hs4Jc6Df1GaE5uTiOwQ\"\n"), ["SDLC-S004"]);
    let found = secrets::scan_text("a/b.rs", "\n\nlet password = \"correct-horse\";\n");
    assert_eq!((found[0].path.as_str(), found[0].line), ("a/b.rs", 3));
}

#[test]
fn clean_file_passes() {
    let clean = "password = os.environ[\"PASSWORD\"]\npassword = \"\"\nsha = \"9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08\"\nurl = \"https://github.com/linus-McM/cc_sdlc/releases/download/v1.0.0/x\"\nmsg = \"a perfectly ordinary sentence that is quite long indeed\"\ntoken_count = 3\n";
    assert!(rules(clean).is_empty(), "{:?}", secrets::scan_text("x.py", clean));
}

#[test]
fn verdict_never_holds_match() {
    let repo = Repo::new();
    repo.write("app/conf.py", "password = \"hunter2hunter2\"\n");
    repo.write("ok.py", "x = 1\n");
    let err = secrets::require_clean(&repo.ctx, &["app/conf.py".into(), "ok.py".into()]).unwrap_err();
    let text = serde_json::Value::Object(err.verdict.clone()).to_string();
    assert!(!text.contains("hunter2"), "{text}");
    assert_eq!(err.verdict["findings"], serde_json::json!(["app/conf.py:1 SDLC-S001"]));
    assert!(err.verdict["reason"].as_str().unwrap().starts_with("secret scan found possible secrets; no pack written"));
    assert!(secrets::require_clean(&repo.ctx, &["ok.py".into()]).is_ok());
}

#[test]
fn scan_error_fails_closed() {
    let repo = Repo::new();
    let err = secrets::require_clean(&repo.ctx, &["missing.py".into()]).unwrap_err();
    assert!(err.verdict["reason"].as_str().unwrap().contains("fails closed"), "{:?}", err.verdict);
    repo.write("bin.dat", "");
    std::fs::write(repo.path("bin.dat"), [0xff, 0xfe, b'p', b'a', b's', b's']).unwrap();
    assert!(secrets::require_clean(&repo.ctx, &["bin.dat".into()]).is_ok(), "binary bytes are scanned lossily, never skipped silently");
}
