---
description: Stage 5 Deploy (optional, after the loop is complete) — open the PR, tier the environments, rehearse rollback, record releases
argument-hint: pr | readiness <env> | check <env> | rehearse | record <env>  [--slug <slug>]
allowed-tools: Bash("${CLAUDE_PLUGIN_ROOT}/bin/sdlc" *), Bash(git *), Bash(gh *), Read, AskUserQuestion, Workflow
---
Run every `sdlc` call as `"${CLAUDE_PLUGIN_ROOT}/bin/sdlc" ...` from the project root (the SessionStart hook installs that binary; when it is missing, run `D="${CLAUDE_PLUGIN_ROOT}/bin"; A="sdlc-$(uname -s)-$(uname -m)"; [ "$("$D/sdlc" --version 2>/dev/null)" = "sdlc 1.2.0" ] || (cd "$D" && curl -fsSL -o "$A" "https://github.com/linus-McM/cc_sdlc/releases/download/v1.2.0/$A" && [ "$(shasum -a 256 "$A" 2>/dev/null || sha256sum "$A")" = "$(sed -n "/  $A\$/p" SHA256SUMS)" ] && chmod 755 "$A" && mv -f "$A" sdlc) || { rm -f "$D/$A"; printf '%s\n' '{"ok": false, "reason": "the sdlc binary for this host could not be installed (download or checksum failed); check the network, then rerun"}'; exit 1; }; "$D/sdlc" --version` once: it downloads this host's release binary, checks it against `bin/SHA256SUMS` and prints one refusal verdict when it cannot). Each call prints one JSON verdict: act on `ok`, quote `reason` verbatim when false, and follow `next`. Never edit the verdict logic; the gate is the control. The gates check outcomes, not method: between them, choose tools, subagents and reading order freely.

Knowledge: when a verdict carries `knowledge`, run `sdlc knowledge bootstrap`. When that verdict carries `restart_needed`, give the user its `restart_command` to run in a terminal before restarting Claude Code, never run it yourself, and carry on without Gortex. Do not read `sdlc/knowledge/index.md` for these mechanics; the artifacts carry the context. Code questions (where something is defined, what calls it, what a change breaks): when this stage's first verdict carries `gortex.ready: true`, ask Gortex (`search`, `read`, `relations`, `analyze`); otherwise use Grep and Read. Never call Gortex `explore` with `operation: "localize"` here: its answer ends tool use for the rest of the turn. Never write a `human:` entry into a concept's `verified` list: only `accept` publishes.

Workflows: the `sdlc deploy pr` verdict carries `workflow`; when its `run` is true and the Workflow tool is available, run `Workflow({name: workflow.name, args: {...}})`, otherwise do that step inline. `[workflows.run]` in `.sdlc.toml` switches each stage's workflow on or off. Workflows are read-only and advisory: the sdlc gate decides. Before that step, workflow or inline, run `sdlc knowledge facts deploy` and pass its `path` as `facts` (omitted when `skipped`); inline, read that file before the code: it holds what Gortex knows about the stage's files (impact, risk, contracts).

Arguments: $ARGUMENTS

The loop is complete once `sdlc test review` passes. This stage is a secondary flow: run it only when the user asks for a PR or a release.

## pr
`sdlc deploy pr` writes `sdlc/<slug>/pr-body.md` from the artifacts, including a Knowledge section with the `sdlc/knowledge/` diff against main. Push the branch and `gh pr create --body-file sdlc/<slug>/pr-body.md`. The agent never pushes to main; branch protection closes the PR. Then tell the user to type `/steward`: it watches the PR (failing checks, conflicts, review comments) until it merges or closes. `/ship` does the same after one more in-session review; the PR already exists, so it keeps this body. Claude cannot start either. Every code fix they make still goes through red→green.

## readiness <env>
Before `check` for staging or production, when `workflow.run` is true, run `sdlc:release-readiness` with `{slug, env}`: PR reviews and CI, rollback scope, PR body against the diff and rollout ordering are checked in parallel. Fix every `blockers` entry (through red→green when it is code) and list `warnings` in the question you ask before the release. For production, the question also offers `/code-review ultra <PR#>`, a billed multi-agent cloud review the user types; never start it yourself. `ready: true` is advice only; `sdlc deploy check` is the gate.

## check <env>
`sdlc deploy check <env>` returns `decision`:
- `allow` (the `free` tier: dev): proceed with the deploy command.
- `ask` (the `ask` tier: staging; and the `gate` tier: production, once the rollback is configured and rehearsed): AskUserQuestion before running the deploy.
- `blocked`: quote every entry in `reasons` and stop. A feature is blocked for every environment until its test report passes and review.md has no open Important finding. Never work around the gate. The Bash hook is a second line (matching rule in README "Guardrails"): it puts a release command for a gated environment to the user as a permission prompt; never rewrite a command to get past it.

## rehearse
`sdlc deploy rehearse` runs `deploy.rollback` from `.sdlc.toml` inside a throwaway detached git worktree of HEAD and records the result. Only the checked-out files, index and current branch are isolated: pushes, tags, other branches and anything outside git (`kubectl`, `gh`) run for real (README, "Rollback rehearsal"), so rehearse in staging with a rollback command scoped to what a rehearsal may touch. Production is blocked until a rehearsal has passed (exit 0) with the configured rollback command and no code commit since it (commits that touch only `sdlc/` and the checkpoint paths do not count); the maintain stage calls the same rollback on a 3σ breach.

## docs  (the stage document; on demand)
Only when the user asks for the deploy document. `sdlc docs draft deploy` writes the Archify source from pr-body.md and the `[deploy]` table; then `sdlc docs render deploy` and `sdlc docs open deploy`. Only when the draft is refused, follow the `recipe` in `sdlc docs check deploy`'s verdict.

## record <env>
After the deploy command succeeds, `sdlc deploy record <env>` appends env, date and sha to `sdlc/<slug>/deploy.json` and commits it as `deploy(<slug>): record <env> — deploy.json`. After production, `/sdlc:maintain` is available when the user wants the control bands watched.
