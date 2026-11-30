---
description: Stage 3 Build — write plan.md against spec.md, get the one approval, then implement red→green exactly as planned
argument-hint: new | check | accept | resume | red <n> | green <n> | sync | simplify | fix on|off  [--slug <slug>]
allowed-tools: Bash("${CLAUDE_PLUGIN_ROOT}/bin/sdlc" *), Bash(git *), Read, Edit, Write, Glob, Grep, AskUserQuestion, Agent, Skill, Workflow
---
Run every `sdlc` call as `"${CLAUDE_PLUGIN_ROOT}/bin/sdlc" ...` from the project root (the SessionStart hook installs that binary; when it is missing, run `D="${CLAUDE_PLUGIN_ROOT}/bin"; A="sdlc-$(uname -s)-$(uname -m)"; [ "$("$D/sdlc" --version 2>/dev/null)" = "sdlc 1.2.0" ] || (cd "$D" && curl -fsSL -o "$A" "https://github.com/linus-McM/cc_sdlc/releases/download/v1.2.0/$A" && [ "$(shasum -a 256 "$A" 2>/dev/null || sha256sum "$A")" = "$(sed -n "/  $A\$/p" SHA256SUMS)" ] && chmod 755 "$A" && mv -f "$A" sdlc) || { rm -f "$D/$A"; printf '%s\n' '{"ok": false, "reason": "the sdlc binary for this host could not be installed (download or checksum failed); check the network, then rerun"}'; exit 1; }; "$D/sdlc" --version` once: it downloads this host's release binary, checks it against `bin/SHA256SUMS` and prints one refusal verdict when it cannot). Each call prints one JSON verdict: act on `ok`, quote `reason` verbatim when false, and follow `next`. Never edit the verdict logic; the gate is the control. The gates check outcomes, not method: between them, choose tools, subagents and reading order freely.

Knowledge: when a verdict carries `knowledge`, run `sdlc knowledge bootstrap`. When that verdict carries `restart_needed`, give the user its `restart_command` to run in a terminal before restarting Claude Code, never run it yourself, and carry on without Gortex. Read `sdlc/knowledge/index.md` only during `new`, following its links only as deep as the task needs. Code questions (where something is defined, what calls it, what a change breaks): when this stage's first verdict carries `gortex.ready: true`, ask Gortex (`search`, `read`, `relations`, `analyze`); otherwise use Grep and Read. Never call Gortex `explore` with `operation: "localize"` here: its answer ends tool use for the rest of the turn. Never write a `human:` entry into a concept's `verified` list: only `accept` publishes.

Workflows: the `sdlc build new` verdict carries `workflow`; when its `run` is true and the Workflow tool is available, run `Workflow({name: workflow.name, args: {...}})`, otherwise do that step inline. `[workflows.run]` in `.sdlc.toml` switches each stage's workflow on or off. Workflows are read-only and advisory: the sdlc gate decides. Before that step, workflow or inline, run `sdlc knowledge facts build` and pass its `path` as `facts` (omitted when `skipped`); inline, read that file before the code: it holds what Gortex knows about the stage's files (impact, risk, contracts).

Arguments: $ARGUMENTS

## new  (plan mode play)
Never run `sdlc build new` once plan.md is accepted: it refuses, and the build continues with `sdlc build resume`. It also refuses a plan.md you already edited; only an untouched template is rewritten.
1. `sdlc build new` (blocked until spec.md is accepted) writes `sdlc/<slug>/plan.md`.
2. Read intent.md, spec.md, CLAUDE.md and the files the spec names. Fill plan.md: Files that change (one repo-relative path per line, mark (new); `build check` refuses absolute paths, `..`, and paths with spaces); Order of work as numbered steps (`1.`, `2.`, ...), each naming the failing test written first and citing the requirement it delivers, e.g. `1. tests/test_x.py::test_parse fails, then add parse() (R1)`; Risks (what could break, the riskiest step, options rejected); Proof (commands and expected output). Every spec.md requirement is cited by at least one step, and no step cites a requirement the spec does not have.
3. `sdlc knowledge pack build` builds an advisory context pack from the planned files; state any `skipped` or budget step-down in one line. When `workflow.run` is true, run `sdlc:plan-critic` with `{slug, pack}` (`pack` = the verdict's `path`, omitted when skipped): four critics (blast radius, test-first, ordering, spec coverage) and a skeptic per finding return confirmed `issues`, each with the plan.md edit. Apply or explicitly reject each one. Then interrogate your own plan: what could this break, which step is riskiest, what did you choose not to do. Iterate until an engineer who never saw this conversation could implement from plan.md alone.
4. `sdlc build check` until `ok`: it refuses steps that are not numbered, a requirement no step delivers, and a citation of a requirement that does not exist.
5. `accept` (below).

## accept  (the one approval)
This is the only point where the user signs anything off. Show them, in the reply itself, what they are approving: the outcome from intent.md, the numbered requirements, Files that change, Order of work and Risks, with the three file paths. Ask (AskUserQuestion) whether to build exactly this. On changes, edit the artifacts, re-run the checks and ask again. On yes, `sdlc build accept` (the pre-bash hook asks the user to confirm this call): it marks plan.md accepted, pins the approved files and steps, the sha256 of intent.md, spec.md and plan.md, and the current commit in `sdlc/<slug>/approved.json`, publishes the feature concept with a `human:<author>` verification event and `status: stable`, and commits the stage's output as `build(<slug>): accept — plan.md`. `sdlc build red|green|sync|simplify|fix` are refused until then.

After approval the plan is the contract. Build it as written. `sdlc test run`, `sdlc test review` and `sdlc deploy check` refuse once intent.md, spec.md or plan.md changed after the approval (the reason names the file). When the code proves a step or a file wrong, stop and ask the user, edit plan.md, run `sdlc build check`, then `sdlc build accept` again, which pins the new plan and keeps the original base commit. Never write a `Status:` line or a file only the binary writes (`approved.json`, `tdd.jsonl`, `test-report.json`, `deploy.json`, `.fix-lock`, `pr-body.md`): the hooks deny it.

## docs  (the stage document; on demand)
Only when the user asks for the build document. `sdlc docs draft build` writes the Archify source from Order of work; then `sdlc docs render build` and `sdlc docs open build`. Only when the draft is refused, follow the `recipe` in `sdlc docs check build`'s verdict.

## implement  (after accept; TDD is mandatory)
Run `sdlc build resume` and follow its `next`; do it again after every verdict and whenever a session starts mid-build (it reads plan.md and `tdd.jsonl`, so nothing needs tracking by hand). Each step `<n>` goes:
1. Write or extend the test the step names. Do not touch production code yet.
2. `sdlc build red <n> --only <test id>` must report `ok` (the test fails; `--only` runs just that test when `[commands] test_one` is set, otherwise the suite). The bare number takes its label from plan.md; a number plan.md does not list is refused. If the test passes, it is wrong or the behaviour already exists; stop and say so.
3. Implement the smallest change that makes it pass. How is yours to decide.
4. `sdlc build green <n> --only <test id>` must report `ok`: that test, then the full suite, then `[commands] typecheck` and `lint` when set. It also runs plan sync, rewrites HANDOVER.md and commits the step as `build(<slug>): <n>: <label>`. When `sync.ok` is false, put each `unplanned` file into plan.md "Files that change" or revert it, then `sdlc build sync` and commit by hand; commit by hand too when `commit.committed` is false.
After the last green, `next` says to run `/simplify`: run it without asking (`Skill({skill: "simplify"})`) over the branch diff. If it renamed or removed a public name, grep spec.md, plan.md, README.md, CLAUDE.md and commands/ for the old name. Then `sdlc build simplify`: it runs the test and lint commands and plan sync, commits the result as `build(<slug>): simplify` and records the pass; `sdlc test run` is refused without one since the last green. When it fails, fix the simplification or revert it, never the tests. Then continue with `/sdlc:test run` (`Skill({skill: "sdlc:test", args: "run"})`) in the same session.

HANDOVER.md carries a generated `## Progress` block; put anything a fresh session needs that the artifacts do not say under a `## Notes` heading in it, which sdlc keeps verbatim.

## fix on | fix off
Bug-fix mode. `sdlc build fix on` locks test files (the pre-edit hook denies edits to them): reproduce the bug as a failing test first, commit it, then `fix on`, make it pass without touching tests, `fix off`.

## resume / red / green / sync / simplify
Run the named mechanic directly and report the verdict.
