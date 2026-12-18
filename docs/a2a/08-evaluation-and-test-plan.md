# 08 - Evaluation and Test Plan

Status: Phase 0 draft, 2026-12-18. Thresholds are proposals for review.

## Baseline problem

No RSS, latency or token baseline for Core was found in the repository (`core/README.md` records only
handle counts: peak active 90 handles). **Phase 1 starts by recording a baseline of the current `next`
before any change**, at commit `76562534`, so every later number has a comparison.

## Measurements

| Metric | How | Tool | Proposed limit vs baseline |
|---|---|---|---|
| Agent-to-agent latency (task submit -> assignee run queued) | timestamps in `task_events` | Core test harness | local p95 < 20 ms excluding provider start |
| Core idle RSS | process working set after 60 s idle, no threads | PowerShell `Get-Process` | +10 % at most |
| Peak RSS | during scenario B with synthetic providers | same | +15 % at most |
| Core start time | process start -> `/snapshot` ready, with 10k stored task events | harness | +100 ms at most |
| Event handling time | persist + decide per event | harness | p95 < 5 ms, 1000 events/s sustained on synthetic |
| LLM calls (parent wakes) | count of runs with `spawn_source` parent-wake per scenario | DB query | scenario A: exactly 1 (today: >= 1 per child turn end) |
| Input tokens to parent | size of wake context | counted from the compact context | scenario A: <= 25 % of today's notice bytes |
| Time to task completion | submit -> terminal | harness | not worse than +10 % on the same synthetic work |
| Storage growth | bytes of `task_events` per task, with 10 progress events | DB size delta | < 8 KB per task; retention compaction (ADR-006) verified |

Synthetic providers already exist in Core (`/fixtures/...`, delivery fault injection), so scenarios A-H run
without a model. One real-provider smoke per phase uses an existing smoke script pattern
(`scripts/next-dev-*-smoke.cjs`).

## Tests by layer

- Rust unit: transition table (every pair), dedup, scheduler `decide` as a pure function with table-driven
  cases for all four styles and the mixed case, group `all`, dependency cycle rejection, budget/depth.
- Rust integration (`core/tests/contract.rs` style): restart recovery, double event, remote-unknown never
  resubmits, stalled task budget.
- Plugin (`tests/unit`, `tests/integration`): old tool compatibility adapters, double-notice guard,
  `legacy_turn_end_completes`.
- Interop (Phases 4-5): against the official `a2a-rs` client/server and one independent implementation
  (to be named at Phase 4 start; none chosen in Phase 0).
- Full local gate from AGENTS.md before pushing: unit, typecheck, lint, `build:release`; Core: `cargo test`
  (cargo location per project memory).

## Scenario to phase map

| Scenario | First automated in |
|---|---|
| A, B, E, G, H | Phase 2/3 (A, H, E in 2; B, G in 3) |
| C, D | Phase 3 |
| F | Phase 4 |

## Phase exit gates (summary; each phase doc will restate)

Phase 1: criteria of the plan plus baseline recorded and idle RSS within limit.
Phase 2: parity gate in doc 07. Phase 3: scenarios A-E, G, H green; infinite delegation test.
Phase 4: interop green; disconnect/reconnect test. Phase 5: unauthenticated rejected; no internal field in
any served card or event (a test walks all outbound JSON for `grimoire.*` keys and path-like strings).
Phase 6: all budgets above; old mechanism removed.
