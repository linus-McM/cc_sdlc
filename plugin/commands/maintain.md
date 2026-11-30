---
description: Stage 6 Maintain (optional) — deterministic control bands watch production and write the next intent.md on a breach
argument-hint: watch [metric] | propose <metric> | ingest <metric> --value <v> | lesson "<text>"
allowed-tools: Bash("${CLAUDE_PLUGIN_ROOT}/bin/sdlc" *), Bash(git *), Bash(gh *), Read, Write, Grep, Glob, Agent, Workflow
---
Run every `sdlc` call as `"${CLAUDE_PLUGIN_ROOT}/bin/sdlc" ...` from the project root (the SessionStart hook installs that binary; when it is missing, run `D="${CLAUDE_PLUGIN_ROOT}/bin"; A="sdlc-$(uname -s)-$(uname -m)"; [ "$("$D/sdlc" --version 2>/dev/null)" = "sdlc 1.2.0" ] || (cd "$D" && curl -fsSL -o "$A" "https://github.com/linus-McM/cc_sdlc/releases/download/v1.2.0/$A" && [ "$(shasum -a 256 "$A" 2>/dev/null || sha256sum "$A")" = "$(sed -n "/  $A\$/p" SHA256SUMS)" ] && chmod 755 "$A" && mv -f "$A" sdlc) || { rm -f "$D/$A"; printf '%s\n' '{"ok": false, "reason": "the sdlc binary for this host could not be installed (download or checksum failed); check the network, then rerun"}'; exit 1; }; "$D/sdlc" --version` once: it downloads this host's release binary, checks it against `bin/SHA256SUMS` and prints one refusal verdict when it cannot). Each call prints one JSON verdict: act on `ok`, quote `reason` verbatim when false, and follow `next`. Never edit the verdict logic; the gate is the control. The gates check outcomes, not method: between them, choose tools, subagents and reading order freely.

Knowledge: when a verdict carries `knowledge`, run `sdlc knowledge bootstrap`. When that verdict carries `restart_needed`, give the user its `restart_command` to run in a terminal before restarting Claude Code, never run it yourself, and carry on without Gortex. Do not read `sdlc/knowledge/index.md` for these mechanics; the pack and `sdlc/lessons.md` carry the context. Code questions (where something is defined, what calls it, what a change breaks): when this stage's first verdict carries `gortex.ready: true`, ask Gortex (`search`, `read`, `relations`, `analyze`); otherwise use Grep and Read. Never call Gortex `explore` with `operation: "localize"` here: its answer ends tool use for the rest of the turn. Never write a `human:` entry into a concept's `verified` list: only `accept` publishes.

Workflows: the `sdlc maintain watch` verdict carries `workflow`; when its `run` is true and the Workflow tool is available, run `Workflow({name: workflow.name, args: {...}})`, otherwise do that step inline. `[workflows.run]` in `.sdlc.toml` switches each stage's workflow on or off. Workflows are read-only and advisory: the sdlc gate decides. Before that step, workflow or inline, run `sdlc knowledge facts maintain` and pass its `path` as `facts` (omitted when `skipped`); inline, read that file before the code: it holds what Gortex knows about the stage's files (impact, risk, contracts).

Arguments: $ARGUMENTS

This stage is a secondary flow outside the plan, design, build, test loop: run it only when the user asks.

Readings are in `sdlc/metrics.jsonl` (fed by `sdlc maintain ingest`), bands in `sdlc/bands.toml` (template: `/templates/bands.toml`; formats in README, "Readings and bands"). Detection is deterministic code: no model decides whether a band was breached.

## watch
`sdlc maintain watch` reports a tier and action per metric:
- `log` (1σ): note it, do nothing.
- `diagnose` (2σ): read-only diagnosis. Run `sdlc knowledge pack maintain --slug <last released feature>` (advisory: the files changed since its production deploy) and then `sdlc:diagnose` with `{metric, pack}` (`pack` omitted when skipped): lessons, deploys, CI runs and the metric trend are swept in parallel, two skeptics try to refute each hypothesis, and it returns a three-line `sitrep`. Without workflows, read `sdlc/lessons.md` first for prior hypotheses, then logs and recent deploys (`gh run list`, `git log`) and write the SITREP yourself. Change nothing.
- `propose` (3σ): run `propose <metric>`.

## docs  (the bands document; never gates a watch)
`sdlc docs draft maintain` writes the Archify source from `sdlc/bands.toml`; then `sdlc docs render maintain`. Only when the draft is refused, follow the `recipe` in `sdlc docs check maintain`'s verdict. `sdlc maintain watch` carries `docs` with the reason while the document is missing or behind `sdlc/bands.toml`; regenerate it when bands change.

## propose <metric>
`sdlc maintain propose <metric>` writes `sdlc/<slug>/intent.md` with the evidence, commits it as `maintain(<slug>): propose — intent.md`, and returns to `/sdlc:plan`. Complete the remaining sections from the diagnosis, then either take it through the loop from `/sdlc:plan check` or, when a deployment sits in the breach window, ask the user before triggering the rehearsed rollback (`deploy.rollback`). Never act beyond a PR or a pre-approved runbook; the user decides: fix now, schedule, or dismiss (dismissals tune `bands.toml`).

## lesson "<text>"
`sdlc maintain lesson "<root cause; fix; gotcha>"` appends to `sdlc/lessons.md` and commits it as `maintain: lesson — lessons.md`. Write one after every incident, add an eval under `evals/` for the incident class, and when a lesson recurs promote it into CLAUDE.md.
