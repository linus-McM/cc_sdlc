# sdlc plugin

Claude Code plugin under `plugin/` (the installable package); the repo root holds the Rust workspace, CI and dev tooling. Dogfood output (`sdlc/`, `docs/`, the knowledge bundle) is tracked only on the `dogfood` branch; `dev` and `main` stay package-only. Six stage commands (`/sdlc:plan design build test deploy maintain`): the loop is plan, design, build, test and ends at `test review`; deploy and maintain are optional. No risk levels and no named sign-off roles: Claude accepts intent.md and spec.md, the user approves once at `build accept`. One Rust binary does the gating; markdown only tells Claude which mechanic to call and what to do with the verdict.

## Commands

* Test: `cargo test --workspace` (all green; never skip or delete a failing test; tests run in parallel threads, so a test never shares state outside its own temp dir and never touches process env: it passes an explicit `Env`)

* Lint: `cargo clippy --workspace --all-targets -- -D warnings && cargo fmt --all --check` (zero findings)

* Validate: `claude plugin validate --strict plugin && claude plugin validate --strict .` (plugin manifest, then the marketplace manifest)

* Try locally: `just build` (release binary into `plugin/bin/sdlc`, gitignored, so nothing downloads) then `claude --plugin-dir plugin` and `/sdlc:plan new "title"`; dogfood on the `dogfood` branch
  Run all three checks before reporting a task complete and paste the tail. If a test fails, fix the code, not the test.

## Architecture

* `crates/sdlc/` is the runtime: one binary, `sdlc`, plus its library. `cli.rs` dispatches `<stage> <action> [arg]` (`COMMANDS`, `route`) and returns one JSON verdict (`ok`, `reason`, `next`, ...), printed on one line the way Python's `json.dumps` did (`pyjson.rs`), so verdicts and the files older versions wrote stay byte-compatible; `sdlc hook <event>` runs the hooks and `sdlc --version` the launcher's version check. `stages.rs` owns the new/check/accept lifecycle shared by intent.md, spec.md, plan.md (`stages::trace` ties every numbered spec.md requirement to a numbered plan.md step; `stages::APPROVAL` names the one stage whose accept is the user's). `build.rs` TDD log + plan sync + fix lock + the approved plan (`build accept` pins files and steps in `approved.json`; `deviations` reports how plan.md differs from it, `missing_steps` and `untouched` are what `test run` refuses; `build red|green --only <test id>` runs `[commands] test_one` for the step; a green also runs the sync and, with `[build] commit_steps`, the step commit; `build simplify` records the `/simplify` pass that `test run` requires, and tests run with `SDLC_SIMPLIFY=off` unless they drop it). `testing.rs` feedback loop + review.md (`test review` refuses open `Important:` lines and a Compliance section missing a requirement's verdict; `fixed:` or `wontfix: <reason>` resolves a line; `builtin_missing` refuses a review.md whose `## Built-in review` has no line for a `[test] builtin_review` skill (`/code-review`, `/security-review`, and `/gortex-pr-review` while `[gortex]` is on), and tests run with `SDLC_BUILTIN_REVIEW=off` unless they drop it; its verdict carries `complete: true`). `deploy.rs` tiers, rollback rehearsal, PR body. `maintain.rs` Western Electric bands that write the next intent.md. `handover.rs` writes `sdlc/<slug>/HANDOVER.md` at each `handover::boundary` before the checkpoint commit (verdict key `handover`). `checkpoint.rs` the stage-boundary commit of generated artifacts; `cli::ENTRY` names the stage entry actions whose verdict carries the `workflow` gate and a `knowledge` note when tools are missing; `cli::boundary` names the boundaries (`knowledge refresh` is one, committed with `SDLC_SKIP_HOOK=1` so the post-commit block does not loop) and `cli::main` commits the verdict's `path` after a success (tests run with `SDLC_CHECKPOINT=off` unless they turn it back on with `repo.on("SDLC_CHECKPOINT")` before any `accepted_*` helper). `hooks.rs` PreToolUse/PostToolUse/SessionStart/post-commit guardrails, cheap exits first (`entry_for`). `evals.rs` continuous evals. `graph.rs` the code graph: tree-sitter definitions, `calls` and `imports` links and deterministic communities, written as `.sdlc/graph.json` (node-link JSON the bundle and packs read; `.sdlc/` ignores itself for git, Gortex and ripgrep) and retiring an sdlc-written `graphify-out/` from before 1.1. `gortex.rs` installs, wires and tracks Gortex (three optional bootstrap steps: the binary pinned in `plugin/bin/GORTEX_SHA256SUMS`, `gortex install` user-level, `gortex track` from the primary checkout), the `gortex.ready` field of stage entry verdicts, the session-start `[gortex.skill_overrides]` merge, `knowledge facts <stage>` (fixed per-stage Gortex questions written to `.sdlc/facts/<slug>/<stage>.json` for the workflow's `args.facts`) and `impact_files`, which adds each seed's Gortex impact closure to the pack selection; `xtask gortex-smoke` is the real-install check CI runs per platform; tests run with `SDLC_GORTEX=off` unless they call `repo.gortex()`, which serves a fake release tarball and a fake `gortex`. `knowledge.rs` the OKF v0.2 bundle under `sdlc/knowledge/` (bootstrap/status/refresh/check/publish/unhook, the YAML-subset frontmatter, and `post_commit`, the work the one-line git hook block starts). `workflows.rs` the stage Workflow catalog (`plugin/workflows/*.js`, invoked as `sdlc:<name>`), the `gate` that runs a stage's workflow when `[workflows.run]` switches that stage on, and the session-start merge of `[workflows.env]` into `.claude/settings.local.json`; tests run with `SDLC_WORKFLOWS=off` unless they drop it. `docs.rs` Archify stage documents (draft/render/check/open plus the `archify` bootstrap step; `drafts.rs` writes the build, deploy and maintain sources mechanically; the shared authoring `recipe` rides on check/render failure verdicts, not in the commands; Node and Archify are subprocesses, tests stub them with `repo.docs_tools()`). `packs.rs` graph-selected Repomix context packs under `.sdlc/packs/` (`knowledge pack <stage>`, and `require`, which builds the pack `plan accept` and `test review` report; `secrets.rs` scans every packed file first and fails closed; Repomix and npm are subprocesses, tests stub them with `repo.packs()` and otherwise run with `SDLC_PACKS=off`). `launcher.rs` generates the one shell line that installs and runs the binary.

* `plugin/hooks/hooks.json` and the `Run every sdlc call` sentence of `plugin/commands/*.md` are generated by `cargo run -p xtask -- gen-launcher` from `plugin.json`'s version; never hand-edit them. CI's version job runs `xtask bump` then `gen-launcher` and fails when that changes anything (it never pushes: a GITHUB_TOKEN push starts no workflow), so the PR author commits the bump; `release.yml` builds the four assets, commits `plugin/bin/SHA256SUMS` into the release PR and publishes the draft release on merge; a version already published is a no-op (`v<version> already released`) and is never re-uploaded. `xtask bump --base` sets head to the part bump of base unless head is already at or past it, so a release label added later raises an earlier bump. main's branch protection requires the `test` check, which is the name of ci.yml's Rust job. `xtask` also holds `parity` (two binaries through the same stage walk) and `bench-hooks` (hook latency against `xtask/bench-python.json`, the last Python medians).

* `plugin/workflows/*.js` Workflow scripts: `export const meta` is written as JSON (the runtime reads it), phase titles must match, no `Date.now`/`Math.random`; read-only agents, the command writes the artifact.

* `plugin/templates/` artifact skeletons; `crates/sdlc/tests/` integration tests, `common/mod.rs` has the helpers that walk a feature through the stages (`Repo::accepted_plan()` and friends) and the fake tools; `tests/fixtures/legacy` is what the Python runtime wrote, kept for `compat.rs`.

## Conventions

* TDD: every mechanic gets a failing test before code. Tests drive the CLI in-process through `Repo::run` (`cli::main`); no subprocess of the binary in tests except the launcher and version tests.

* Config comes from `project::config(ctx)` (defaults deep-merged with `.sdlc.toml`, cached per file version); never read the file elsewhere. Env comes from `ctx.env`, never `std::env`, so tests stay parallel.

* Expected failures return `project::fail(reason)` / `fail_with(reason, extra)` (a `Blocked`); success returns a verdict with `ok: true`.

* Rust 1.85+ (toolchain pinned in `rust-toolchain.toml`), crates only from crates.io. Commit messages: `<stage>(<slug>): ...` for dogfooded work, Conventional Commits otherwise.

## Things Claude gets wrong

* Do not bring back risk levels, named approvers or `RELEASE_APPROVAL`: fidelity comes from `approved.json`, per-step cycles and per-requirement Compliance lines, and tests build plans with `Repo::build_out()` so `test run` sees the planned files changed.

* `cli::main(argv, ctx)` never prints and is the only place a `Blocked` becomes a verdict; `entry()` prints. Mechanics return `Res` and use `?`; never build `{"ok": false}` by hand.

* `hooks.json` needs the top-level `hooks` key and plugin agents must not declare `hooks`/`permissionMode`. Every hook command is one launcher line with no `grep`, `case` or `if`: filtering belongs in `hooks::entry_for`.

* Generation never writes a `human:` actor into a concept's `verified`; only `stages::accept` (via `knowledge::publish`) does. Tests run with `SDLC_KNOWLEDGE=off` unless they call `repo.knowledge()`, which sandboxes PATH; tests that need the fixture graph stamp it with `repo.place_graph()`. Never let a test reach real tools.

* Stage documents are on demand: no accept, review or record waits for one (`docs::check` only reports). Tests run with `SDLC_DOCS=off` unless they call `repo.docs_tools()`. Never render documents inside a hook.

* Context packs are advice: `plan accept` and `test review` call `packs::require` through `project::attempt` and report the result under `pack`; only a changed file excluded as a secret refuses `test review`. The secret scan reports `path:line rule-id`, never the matched text.

* After `/simplify` renames or removes a public name, grep spec.md, plan.md, README.md, CLAUDE.md and commands/ for the old name in the same commit; two reviews in a row flagged a stale `docs.require`.

* The post-commit block is one line that backgrounds `bin/sdlc hook post-commit`; its rules (linked worktree, rebase/merge, bundle-only commit, superseded run) live in `knowledge::post_commit`, never in the block.

* A version bump without `xtask gen-launcher` leaves hooks.json asking for a release that does not exist, so every hook skips; CI checks both together.
