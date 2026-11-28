# Changelog

## 1.0.0

The runtime is one Rust binary. Every gate, hook and mechanic that ran as Python under `uv run --no-project` now runs in `bin/sdlc`, with the same commands, the same JSON verdicts and the same artifacts, so an existing project keeps working with no migration step.

- **No uv, no Python.** Install needs neither. The first session downloads the binary for your machine (macOS or Linux, arm64 or x86_64) from this version's GitHub release and installs it only when its SHA-256 matches the `plugin/bin/SHA256SUMS` committed with the release. If the download fails, the hooks never block a tool call and the session start says so.
- **Graphify removed.** The plugin builds its own code graph with tree-sitter (Rust, Python, JavaScript/TypeScript, Go) and writes it to `graphify-out/graph.json` in the same shape. Module names and hub sets change once on the first refresh. If Graphify's own post-commit block is still installed, `sdlc knowledge bootstrap` reports it; `graphify hook uninstall` removes it.
- **Bandit removed.** Context packs pass a built-in secret scan over every packed file in every language (rule ids `SDLC-S001` to `SDLC-S004`) before Repomix runs. It fails closed and reports paths and rule ids, never the matched text.
- **Hooks.** Each `hooks.json` entry is one generated launcher line; the shell pre-filters moved into the binary. The git post-commit block that `sdlc knowledge bootstrap` installs is one line that runs `bin/sdlc hook post-commit` in the background; bootstrap rewrites the block an older version installed.
- **Faster hooks.** Median per hook event on macOS arm64 (50 runs): pre-edit 27.7 → 4.9 ms, pre-bash 37.9 → 5.1 ms, post-edit 33.2 → 4.8 ms, post-bash 36.2 → 5.3 ms, post-commit refresh 716.9 → 179.7 ms.
- **Removed:** `plugin/scripts/`, the pytest suite (ported to `cargo test`), `scripts/bump_version.py` (now `cargo run -p xtask -- bump`), `pyproject.toml`, `uv.lock` and `post-commit.sh`. Copies of `templates/agent-evals.yml` made before 1.0 still call Python; `sdlc test evals` reports them under `legacy`.
