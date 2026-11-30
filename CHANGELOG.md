# Changelog

## Unreleased

### Gate integrity

- **Binary-owned files are guarded.** The pre-edit hook (now also on `NotebookEdit`) and the pre-bash hook (redirections, `sed -i`, `tee`, `cp`/`mv` destinations, `rm`, `git checkout --`, `git restore` except `--staged` alone; control operators split commands whether spaced or not, as in `true;rm x`) deny writes to `approved.json`, `tdd.jsonl`, `test-report.json`, `deploy.json`, `.fix-lock` and `pr-body.md` in a feature directory, to `build.protected_paths`, and to test files while the fix lock is on. HANDOVER.md and review.md stay Claude's.
- **`Status:` is set only by `accept`.** An Edit, MultiEdit or Write that adds or changes a `Status:` line in intent.md, spec.md or plan.md is denied; a new artifact may be written at its template status, and a missing `Status:` reads as draft.
- **Approved artifacts are pinned.** `build accept` stores the sha256 of intent.md, spec.md and plan.md (Status masked) in `approved.json`; `test run`, `test review` and `deploy check` refuse, naming the file, once one changed. Re-accepting refreshes the hashes. **Behaviour change:** a plan.md edited after approval is no longer reported as `deviations` and accepted; it needs `build accept` again. An approval from an older version has no hashes: a feature finished under 1.2 still reads as complete in `status` and gets no plan note, but to release it again run `build accept`, `test run` and `test review` in that order.
- **Rollback rehearsal must pass.** `deploy check` for a gate tier requires a rehearsal with exit 0, run with the configured rollback command (its sha256 is recorded) and no code commit since; commits that touch only `sdlc/` and the checkpoint paths only add a `note`.
- **Review needs a passing run.** `test review` refuses unless test-report.json passed; test-report.json records `head`, `test review` records `review.head`, and `deploy check` / `status` refuse when code commits moved past either.
- **Wrong-reason reds are refused.** `build red` refuses exit 124, 126 and 127 and output such as `collected 0 items`, `No test files found`, `0 passing`, `command not found`, `Executable doesn't exist` or a timed-out web server.
- **The approval asks.** The pre-bash hook asks the user before any `sdlc build accept`.
- **No silent passes.** `untouched` refuses when the approved base commit is gone (re-accepting pins HEAD); `test run` refuses an empty `[commands] test`; an invalid `.sdlc.toml` makes the hooks warn while the built-in deny list still applies; `build fix` refuses anything but `on` or `off`.
- **The active feature.** Every stage action records its slug in `<git dir>/sdlc/active`; the fix lock and the plan note follow it instead of the most recently modified feature (with no record, any feature's lock counts). The SDLC-owned paths follow `SDLC_HOME`.

### Knowledge refresh

- **No more post-commit refresh.** The knowledge bundle refreshes at stage boundaries (every accept once, `test review`, `deploy record`, `maintain lesson`), and its files ride that boundary's checkpoint commit: a build no longer gains a `knowledge: refresh` commit after every step commit. `sdlc knowledge bootstrap` no longer installs the git post-commit block; it removes the one an older version installed and reports `removed_post_commit` (session start and `sdlc hook post-commit` remove it too; `unhook` still works). Hooks are found with `git rev-parse --git-path hooks`, so a global `core.hooksPath` is honoured.
- **No self-staleness.** Commits that touch only the bundle, `.sdlc/`, the `[maintain] metrics` file, the SDLC home or `[checkpoint] paths` no longer count as "behind" for the graph or the bundle, and being behind no longer forces a clean rebuild that rewrites every concept. The Bash hook no longer says "bundle is N commits behind" after commits.
- **Quiet refreshes.** A refresh that changes no concept writes nothing tracked: no `.state.json` timestamp, no log entry, no metrics rows. Knowledge metrics moved from your `[maintain] metrics` file to `.sdlc/knowledge-metrics.jsonl`. A hand-run `sdlc knowledge refresh` commits only the bundle directory, never other pending sdlc files. Refreshes hold `<git dir>/sdlc/refresh.lock` and write files whole.
- **Graph from HEAD.** `.sdlc/graph.json` is built from HEAD's blobs, so uncommitted edits never leak into a graph stamped with HEAD. Context packs rebuild a missing or stale graph on demand instead of refusing.

### Environment and config

- **Config warnings.** Stage entry verdicts carry `config_warnings`, and session start names them once per session (a compaction or resume does not repeat them), for `.sdlc.toml` keys sdlc does not know and for a table where sdlc expects a value or the other way round. Keys an older version read say when they were removed and to delete them: `[workflows.min_risk]` (0.11.0; `[workflows.run]` replaces it) and `[knowledge] artifact_skew_seconds` (1.0.0). Tables keyed by your own names (`[deploy.environments]`, `[workflows.env]`, `[gortex.skill_overrides]`, `[knowledge.pack_stage_tokens]`) take any key.
- **Project root from a subdirectory.** The CLI and the hooks walk up from where they start to the nearest directory holding `.sdlc.toml`, else the git top level, so a session opened in a subdirectory keeps its gates.
- **Commands that fit the project.** When `plan new` writes a new `.sdlc.toml`, `[commands]` comes from the project: `package.json` (the lockfile picks bun, pnpm, yarn or npm; the scripts give test, lint plus a typecheck or `tsc` script, and build), `Cargo.toml`, `go.mod` or `pyproject.toml`. The verdict reports `config.toolchain`. An existing `.sdlc.toml` is never rewritten.
- **No wiring mid-session.** A bootstrap Claude runs (any `sdlc knowledge bootstrap` inside a Claude Code session, `plan new`, session start) no longer runs `gortex install`: Claude Code loads hooks and MCP servers only when a session starts. The `gortex_setup` step reports `deferred` and the verdict carries `restart_needed: true` and `restart_command` (`sdlc knowledge bootstrap --install`) for you to run in a terminal before restarting. Gortex hooks already in the project's `.claude/settings.json` or `settings.local.json` count as wired and are not registered again.
- **`gortex.ready` means this session can use it.** It now also needs the daemon to answer `gortex daemon status` and Gortex to have been wired before the session started (session start records that in `.sdlc/session.json`). **Behaviour change:** right after the first install, stages report `ready: false` until Claude Code is restarted.
- **Quieter optional tools.** A missing Archify, Repomix or Gortex is named on the first stage entry of a session only; a missing graph or bundle still is every time.
- **Timeouts.** Every external call is bounded: 30 s by default, 300 s for installs, downloads (curl also gets `--max-time`), pack builds, Archify renders and checkpoint commits, 10 s for Gortex probes (a hung daemon reads as not ready and never holds a stage). `[commands] timeout` (default 300 s, was 1800 s; raise it for a longer suite) bounds test, lint and build commands and `[evals] timeout` (default 900 s) bounds `claude -p`; 0 means no limit.
- **No leftover servers.** The test command (`[commands] test` and `test_one`) runs in its own process group, and the group is killed when it exits or times out, so a dev server a test suite starts is not left running. Lint, build, eval checks and rollback commands keep what they start in the background.

## 1.2.0

- **Gortex facts for every stage.** `sdlc knowledge facts <stage>` asks Gortex a fixed set of questions about the stage's files and writes the answers to `.sdlc/facts/<slug>/<stage>.json`; each command runs it before its workflow step and passes the file as `facts`, and every workflow reads it as data before the code:
  - plan: impact of each seed file, and hotspots;
  - design: impact of each seed file, and contract mismatches;
  - build: impact of each planned file;
  - test: risk of the branch diff, contract mismatches, and stale names in agent config;
  - deploy: risk of the diff, and suggested reviewers;
  - maintain: hotspots.

  Failed calls are recorded, never fatal; it is skipped until Gortex is ready.
- **Packs add Gortex's impact closure.** The files that depend on a pack's seeds per Gortex join the graph hop, tagged `gortex`. On this repo the union found 88% of the files that reference a seed, against 71% for the graph alone (`reports/gortex-integration.md`).
- **Real-install check in CI.** `cargo run -p xtask -- gortex-smoke` installs Gortex into a throwaway HOME the way a first stage command does; CI runs it on Linux x86_64, Linux arm64 and macOS.
- **CI on Node 24.** `actions/checkout@v7`, `cache@v6`, `setup-node@v7`, `upload-artifact@v7`, `download-artifact@v8` and `sigstore/cosign-installer@v4`.

## 1.1.0

Claude asks [Gortex](https://github.com/zzet/gortex) code questions, and the plugin installs it.

- **Gortex installed and wired.** `sdlc knowledge bootstrap`, which stage commands already run when something is missing, gains three optional steps: `gortex` installs the release pinned in `plugin/bin/GORTEX_SHA256SUMS` (0.64.11) to `~/.local/bin`, only when its SHA-256 matches; `gortex_setup` runs `gortex install` for Claude Code with `--hook-mode consult-unlock --no-claude-md --no-telemetry --start` and leaves Gortex hooks you already have alone; `gortex_track` tracks the project from its primary checkout. A failed step is reported and nothing waits for it. `[gortex]` configures it; `[gortex] enabled = false` or `SDLC_GORTEX=off` turns it off.
- **One tool per job.** Every stage's first verdict carries `gortex.ready`. Commands, agents and workflows send code questions to Gortex (Grep and Read until it is ready) and never call its turn-ending `explore` localize. The reviewer and verifier agents get `mcp__gortex__*`. Session start sets `skillOverrides` `graphify = "user-invocable-only"` in `.claude/settings.local.json` (never over a value you set), so Claude does not pick the Graphify skill for code questions; `/graphify` still runs when you type it.
- **Third built-in review.** `[test] builtin_review` defaults to `["code-review", "security-review", "gortex-pr-review"]`; the gortex one counts only while `[gortex]` is on, and `- /gortex-pr-review: skipped, <why>` records a run that could not happen.
- **The graph moved to `.sdlc/`.** `.sdlc/graph.json` and `.sdlc/packs/` replace `graphify-out/`; the directory ignores itself (`.gitignore` and `.ignore`), so no project `.gitignore` change is needed. The first build removes `graphify-out/graph.json` only when sdlc wrote it (Graphify writes the same stamp, so the old path could not tell them apart) and the old packs; another tool's files there stay.
- **Graphify settings removed.** `.graphifyignore` is no longer a checkpoint path, `GRAPHIFY_SKIP_HOOK` is gone (`SDLC_SKIP_HOOK=1` remains), and bootstrap now reports a `gortex githook` post-commit block, which would run on every checkpoint commit, instead of Graphify's.
- **Pin tooling.** `cargo run -p xtask -- gortex-pin <version>` writes `GORTEX_SHA256SUMS` from the release's `checksums.txt` and verifies its cosign signature when `cosign` is available; CI runs `gortex-pin --check` with cosign installed.

## 1.0.0

The runtime is one Rust binary. Every gate, hook and mechanic that ran as Python under `uv run --no-project` now runs in `bin/sdlc`, with the same commands, the same JSON verdicts and the same artifacts, so an existing project keeps working with no migration step.

- **No uv, no Python.** Install needs neither. The first session downloads the binary for your machine (macOS or Linux, arm64 or x86_64) from this version's GitHub release and installs it only when its SHA-256 matches the `plugin/bin/SHA256SUMS` committed with the release. If the download fails, the hooks never block a tool call and the session start says so.
- **Graphify removed.** The plugin builds its own code graph with tree-sitter (Rust, Python, JavaScript/TypeScript, Go) and writes it to `graphify-out/graph.json` in the same shape. Module names and hub sets change once on the first refresh. If Graphify's own post-commit block is still installed, `sdlc knowledge bootstrap` reports it; `graphify hook uninstall` removes it.
- **Bandit removed.** Context packs pass a built-in secret scan over every packed file in every language (rule ids `SDLC-S001` to `SDLC-S004`) before Repomix runs. It fails closed and reports paths and rule ids, never the matched text.
- **Hooks.** Each `hooks.json` entry is one generated launcher line; the shell pre-filters moved into the binary. The git post-commit block that `sdlc knowledge bootstrap` installs is one line that runs `bin/sdlc hook post-commit` in the background; bootstrap rewrites the block an older version installed.
- **Faster hooks.** Median per hook event on macOS arm64 (50 runs): pre-edit 27.7 → 4.9 ms, pre-bash 37.9 → 5.1 ms, post-edit 33.2 → 4.8 ms, post-bash 36.2 → 5.3 ms, post-commit refresh 716.9 → 179.7 ms.
- **Built-in review gate (from 0.11.0).** After the review passes, `/sdlc:test review` runs Claude Code's `/code-review high` and `/security-review` over the branch and records them under `## Built-in review`; `test review` is refused while a skill in `[test] builtin_review` (default `["code-review", "security-review"]`) has no line. The default is merged into every existing `.sdlc.toml`, so the gate is on after the update: set `builtin_review = []` to turn it off, or `SDLC_BUILTIN_REVIEW=off` to skip it for one run.
- **Releases.** A PR into `main` builds the four binaries into a draft release and commits their checksums; merging publishes it. A version that is already released is left alone (`v<version> already released`) and its assets are never replaced. A `release:*` label added after the PR opened now raises the version bump. CI no longer pushes the bump: it fails with the `xtask bump` command for the author to run and push, so the release is always built at the final version.
- **Removed:** `plugin/scripts/`, the pytest suite (ported to `cargo test`), `scripts/bump_version.py` (now `cargo run -p xtask -- bump`), `pyproject.toml`, `uv.lock` and `post-commit.sh`. Copies of `templates/agent-evals.yml` made before 1.0 still call Python; `sdlc test evals` reports them under `legacy`.
