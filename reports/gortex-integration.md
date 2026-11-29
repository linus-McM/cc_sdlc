# Gortex in sdlc: decisions and measurements

Record of the Gortex integration, shipped in sdlc 1.1.0 (#35, #36) and 1.2.0. What each piece does is documented in `plugin/README.md` ("Gortex (code intelligence)") and `CHANGELOG.md`. This file keeps why it is built that way and the numbers behind it.

## Decisions

| Question | Decision | Why |
|---|---|---|
| Depend on Gortex's own Claude plugin (`gortex@gortex`)? | No. sdlc installs Gortex itself from `knowledge bootstrap`. | Its hooks run `gortex hook` with no `--mode`, which means `deny` (`cmd/gortex/hook.go:86`), and that blocks the sdlc reviewer and verifier from reading source. Its version is a commit SHA and its tags aren't `gortex--v…`, so it can't be pinned. It ships no binary. |
| How is the binary trusted? | `plugin/bin/GORTEX_SHA256SUMS`, the same model as sdlc's own launcher. | `xtask gortex-pin` writes the file from the release's `checksums.txt` after a cosign check. CI repeats that check on every run. |
| `gortex init` per project? | Never. `gortex install` user-level, plus `gortex track`. | `init` writes project hooks into `.claude/settings.local.json`. Those fire twice next to the user-level ones, and sdlc's checkpoint commits the file wherever git doesn't ignore it. |
| Hook posture | `consult-unlock`, only when no Gortex hooks exist yet. | `deny` blocks agents that only have Read/Grep/Glob. Subagent hook payloads carry the parent `session_id` (checked live), so one Gortex call per session unlocks them. |
| Replace sdlc's own graph (`graph.rs`)? | No. | Only the binary reads it, for the bundle, packs and staleness; it is deterministic and sandboxed in tests. Claude never chooses it, so replacing it saves no turns. |
| Where the graph lives | `.sdlc/graph.json`, which ignores itself (`.gitignore` + `.ignore`). | Graphify writes the same `built_at_commit` stamp, so `graphify-out/graph.json` couldn't tell the two writers apart. Gortex reads only the root `.gitignore` and honours nested `.ignore` (`indexer.go:6508`). |
| The Graphify skill | `skillOverrides` `graphify = "user-invocable-only"`. | It auto-triggers on any codebase question. Claude stops choosing it, but `/graphify` still runs when typed. |
| Claude's tool choice | One routing line in every prompt, `gortex.ready` in the stage verdict, and facts fetched by the binary. | Each layer removes a choice instead of explaining it. |

## Measurements

**Context-pack seeds (2026-11-29, this repo, 7 seed files, 34 files that reference a seed's module):**

| Source | Recall | Files selected |
|---|---|---|
| sdlc graph, 1 hop + community | 24/34 (71%) | 66 |
| Gortex impact closure | 26/34 (76%) | 70 |
| Union (shipped in 1.2.0) | 30/34 (88%) | 101 |

Each source missed files the other found (for example, the graph missed `cli.rs` and `testing.rs` for `gortex.rs`; Gortex missed `stages.rs` and `tests/packs.rs` for `packs.rs`), so packs use both. The extra files go through the existing budget step-down (`--compress`, then seeds only).

**Install (sandboxed HOME, macOS arm64):** download, checksum, `gortex install --start` and `gortex track` take 5.9 s. `xtask gortex-smoke` repeats this in CI on Linux x86_64, Linux arm64 and macOS.

**Session start:** median 208 ms with Gortex on, against 144 ms with `SDLC_GORTEX=off` (5 runs each). The difference is one `gortex version` and one `gortex repos --json`.

**Facts file:** a plan-stage facts file for two seed files is about 6.7 KB. Each call is capped at 20,000 characters. Impact answers are summarised from the whole answer: one file's raw answer in this repo ran past the cap.

## Open

- The pack secret scan (`SDLC-S004`, high-entropy literals) flags 40+ lines of this repo's own sources and tests: regexes, hashes and fixture tokens. So a pack of this repo is refused whatever selects the files. That scan predates Gortex; changing it is a separate decision.
