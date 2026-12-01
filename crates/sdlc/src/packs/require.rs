//! `plan accept` and `test review` report this stage's pack, built at HEAD.

use super::*;

// --- plan accept and test review report this stage's pack, built at HEAD ---

/// The newest manifest for a slug and stage whose pack file still exists.
pub(super) fn latest(ctx: &Ctx, slug: &str, stage: &str) -> Res<Option<Value>> {
    let dir = packs_dir(ctx).join(slug);
    let mut manifests: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json") && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&format!("{stage}-"))))
        .map(|p| (std::fs::metadata(&p).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), p))
        .collect();
    manifests.sort();
    let Some((_, newest)) = manifests.last() else { return Ok(None) };
    let data = project::read_json(newest, Value::Null)?;
    Ok(data.get("path").and_then(Value::as_str).is_some_and(|p| Path::new(p).exists()).then_some(data))
}

/// The gate for a stage in GATED: ok (visibly skipped) when packs are off; otherwise a pack at HEAD, rebuilt here when it is missing or behind.
pub fn require(ctx: &Ctx, feature: &Path, stage: &str) -> Res {
    if let Some(skipped) = off(ctx)? {
        return Ok(skipped);
    }
    if let Some(reason) = missing_repomix(ctx) {
        return fail(reason);
    }
    let slug = project::file_name(feature);
    let command = format!("sdlc knowledge pack {stage} --slug {slug}");
    let head = project::head_commit(ctx);
    let at_head = |m: &Option<Value>| m.as_ref().is_some_and(|m| m["head"] == head.as_str());
    let mut manifest = latest(ctx, &slug, stage)?;
    let mut rebuilt = false;
    if !at_head(&manifest) {
        let built = project::attempt(|| build(ctx, Some(&slug), Some(stage), None));
        if built["ok"] != true {
            let mut extra: Map<String, Value> =
                built.iter().filter(|(k, _)| !["ok", "reason", "next"].contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
            extra.insert("next".into(), command.clone().into());
            return fail_with(
                format!("no {stage} context pack at HEAD for {slug}, and building one failed: {}", built["reason"].as_str().unwrap_or("")),
                Value::Object(extra),
            );
        }
        manifest = latest(ctx, &slug, stage)?;
        rebuilt = true;
    }
    let Some(manifest) = manifest.filter(|m| m["head"] == head.as_str()) else {
        return fail_with(format!("no {stage} context pack at HEAD {} for {slug}; run `{command}`", &head[..head.len().min(12)]), json!({"next": command}));
    };
    if stage == "test" {
        covered(ctx, &manifest, &command)?;
    }
    let mut out = verdict(
        json!({"ok": true, "path": manifest["path"], "head": manifest["head"], "files": manifest["files"].as_object().map_or(0, Map::len), "excluded": manifest["excluded"]}),
    );
    if rebuilt {
        out.insert("rebuilt".into(), true.into());
    }
    Ok(out)
}

pub(super) fn covered(ctx: &Ctx, manifest: &Value, command: &str) -> Res<()> {
    let changed = review_changes(ctx)?;
    let secrets: Vec<Value> = changed.iter().filter_map(|f| secret_rule(f).map(|rule| json!({"path": f, "rule": rule}))).collect();
    if !secrets.is_empty() {
        return fail_with("the branch commits files a secret rule excludes; remove them from history before review", json!({"secrets": secrets}));
    }
    let mut accounted: BTreeSet<String> = manifest["files"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
    accounted.extend(
        manifest["excluded"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["rule"].as_str().is_some_and(|r| ACCOUNTED.contains(&r)))
            .filter_map(|e| e["path"].as_str().map(str::to_owned)),
    );
    let missing: Vec<&String> = changed.iter().filter(|f| !accounted.contains(*f)).collect::<BTreeSet<_>>().into_iter().collect();
    if !missing.is_empty() {
        return fail_with(format!("the test context pack does not cover every changed file; run `{command}`"), json!({"missing": missing, "next": command}));
    }
    Ok(())
}
