use serde_json::json;
use std::path::Path;
use xtask::parity::{diff, normalize};

#[test]
fn planted_verdict_difference_is_reported() {
    let root = Path::new("/tmp/walk-a");
    let other = Path::new("/private/tmp/walk-b");
    let left = vec![json!({"argv": ["plan", "new", "Feat"], "verdict": {"ok": true, "path": "/tmp/walk-a/sdlc/feat/intent.md", "ts": "2026-11-28"}})];
    let same = vec![json!({"argv": ["plan", "new", "Feat"], "verdict": {"ok": true, "path": "/private/tmp/walk-b/sdlc/feat/intent.md", "ts": "2027-01-02"}})];
    let planted =
        vec![json!({"argv": ["plan", "new", "Feat"], "verdict": {"ok": false, "path": "/private/tmp/walk-b/sdlc/feat/intent.md", "ts": "2027-01-02"}})];
    let norm = |v: &[serde_json::Value], r: &Path| v.iter().map(|x| normalize(x, r)).collect::<Vec<_>>();
    assert!(diff(&norm(&left, root), &norm(&same, other)).is_empty());
    let found = diff(&norm(&left, root), &norm(&planted, other));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("plan new Feat: ") && found[0].contains("ok"), "{found:?}");
    let short = diff(&norm(&left, root), &[]);
    assert_eq!(short, vec!["plan new Feat: missing on the right".to_owned()]);
    assert_eq!(
        normalize(&json!({"sha": "0123456789abcdef0123456789abcdef01234567", "base": "0123456789ab", "at": "2026-11-28T03:00:00Z"}), root),
        json!({"sha": "<SHA>", "base": "<SHA>", "at": "<TS>"})
    );
}
