# Usage Plan — AudioCaps
_Standard: TOKEN-USAGE-OPTIMIZATION-STANDARD v1.3 · Created 2026-11-08_
_Plan: Claude Max · weekly reset Wednesday ~21:00 Pacific · project share per IceSuite/SUITE-USAGE-PLAN.md_

## Routing (A)
Project default effort (`.claude/settings.json` → `effortLevel`): medium
| Task type | Tier | Effort | Why |
|---|---|---|---|
| Data model, API shape, schema, crate boundaries | opus | high | expensive to reverse; every later phase builds on it |
| Parsers (ELD, EDID, HDA, UAC, procfs) | sonnet | medium | spec-driven implementation with tests |
| Backends (ALSA, PipeWire, Pulse, BlueZ, JACK) | sonnet | medium | known APIs; escalate concurrency/passivity bugs to opus |
| Rule engine design, path-report algebra | opus | high | cross-layer reasoning |
| Rule pack entries, quirk data, fixtures | sonnet | medium | mechanical once the engine exists |
| Docs, changelog, log entries | sonnet | medium | routine writing |
| Build/test runs in the lab, fuzz triage | haiku | low | report failures only |
| Codebase inventory, dependency/license audit | haiku | low | conclusion only |
| Gate review before each phase hand-off | opus | high | high-stakes, unanchored review |

## Agents (B)
| Agent | Model | Effort | Tools | Used for |
|---|---|---|---|---|
| scout | haiku | low | Read, Grep, Glob | locate code, inventory fixtures, audit deps |
| runner | haiku | low | Bash | `scripts/lab.sh run` builds/tests; returns failures only |
| reviewer | opus | high | Read, Grep, Glob, Bash | gate review of a phase diff against its gate |

Defined in `.claude/agents/`. Small lookups stay in the main thread.

## Tools (C)
| Tool | Path | Scope | Replaces |
|---|---|---|---|
| progress | scripts/progress.mjs | shared (verbatim) | hand-written progress page |
| repo-check | scripts/repo-check.mjs | shared (verbatim) | manual repo audits, README progress block, log entries |
| lab | scripts/lab.sh | shared (verbatim) | raw virsh/ssh for builds and tests |
| phone-alerts | scripts/phone-alerts.mjs | shared (verbatim) | manual notification setup |
| gate | scripts/gate.sh | project | fmt + clippy + test + deny in one lab call, summary only |
| scan-history | scripts/scan-history.sh | project | checking git history for IPs, MACs, plan docs, captures |
Candidates to watch: fixture redaction check, capture diffing, fuzz summary.

## Pacing (D)
§6.1: one L or two S/M sessions per 5-hour window; checkpoint (commit, tick the plan, handoff note) at ~80% of a window.
The weekly 80% headroom and 70% tight-week rules apply after the owner's 2–9 Dec usage check; budgets are suspended until then.
| Session | Covers | Size | Checkpoint |
|---|---|---|---|
| P1-S1 | Standards, repo, Pages, lab VM | M | standards committed on main |
| P1-S2 | Workspace, deny, model, schema | L (opus) | schema v1 committed |
| P1-S3 | SystemRoot, capture tool, replay | M | capture + snapshot tests green |
| P1-S4 | Five captures, docs, gate | M | gate summary to the maintainer |
Later phases: one or two sessions per roadmap phase; never two L sessions back to back.

## Context (E)
- Never read by default: `target/`, `Cargo.lock`, `schema/*.json` (generated), `tests/fixtures/**` (large), `docs/progress/`, `docs/plan/*.pdf` (use the text extract in the scratchpad)
- On-demand docs: `docs/plan/*`, `docs/standards/*`, `docs/architecture.md`
- CLAUDE.md line budget: ~100 (project rules are dense; standards are referenced, not inlined)

## Log
- 2026-11-08 — Plan created. Insta replaced by expect-test (license), so no snapshot-review tool; `UPDATE_EXPECT=1` re-blesses.
- 2026-12-03 — adopted v1.3

## Handoff
Phase 1 session 1: standards adopted on `main`, repo public at github.com/Stealthx3/audiocaps, Pages workflow in place. Next: branch `feat/phase-1-scaffold-model-schema`, bring up `lab-audiocaps-main`, then the workspace.
