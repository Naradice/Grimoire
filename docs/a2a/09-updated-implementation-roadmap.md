# 09 - Updated Implementation Roadmap

Status: Phase 0 draft, 2026-12-18. Changes against the plan are marked **Changed**.

## Changes proposed to the plan

1. **Changed.** Phase 2 is not "migrate inside Core": the parent-notification, spawn policy and tool server
   are in the plugin. Split it into 2a (shadow recording) and 2b (cut-over behind `core.a2a.tasks`).
2. **Changed.** Phase 1 begins with a performance baseline (none exists).
3. **Changed.** Task states on the wire are `TASK_STATE_*` (A2A 1.0), not lowercase hyphenated names.
4. **Changed.** Library decision is deferred to a spike at the start of Phase 4; Phase 1 uses own types.
5. **Added.** ADR-008 spike in Phase 1: read `profiles.rs` and decide where policy lives before Phase 2b.
6. **Added.** Explicit per-role escape hatch `legacy_turn_end_completes` for roles that cannot call
   `report_task`.
7. First remote binding is HTTP+JSON (+SSE); gRPC is not planned.
8. The plan's "do not merge to `master`" is read as `main`; work goes `next` <- work branch.

## Phases

| Phase | Scope | Exit (additions to the plan's list in bold) |
|---|---|---|
| 1 Internal foundation | tables `tasks`, `task_events`, `agent_cards`; Task Manager; transition table; `LocalEndpoint`; dedup; restart restore; **baseline recorded; no HTTP between agents** | plan's list + **rejected transitions logged; idle RSS within limit** |
| 2a Shadow | tasks recorded for child threads via the thin plugin client; tools `report_task`, `get_task`; `shadow` flag | **recorded wake counts comparable with today** |
| 2b Cut-over | Scheduler v0 (wake table), explicit completion, inbox link, compatibility adapters, stalled-task rule, double-notice guard | plan's list + **parity gate (doc 07)** |
| 3 Scheduler and policy | groups, dependencies, sync, routing, budgets, escalation, role policy snapshot | plan's list + **mixed-style test** |
| 4 External client | spike on `a2a-lf`; card fetch with ETag cache, HTTP+JSON binding, auth, send/stream/get/cancel, untrusted-content fencing | plan's list |
| 5 Server | card publication from explicit public subset, endpoint, authN/Z, budgets for external tasks | plan's list + **outbound leak test** |
| 6 Multi-Core | discovery, cross-core dependency, optimization, retire legacy | plan's list |

## Phase 1 concrete implementation plan

All in `core/` unless stated; branch `feat/a2a-phase1` from `next`; no plugin behaviour change.

1. **Baseline** (half day): script that records idle RSS, peak RSS during the synthetic scenario,
   start time, DB size. Run on `76562534`, save the numbers in `docs/a2a/baseline-2026-12.md`.
2. **Module `core/src/a2a/`** (new, not a new crate): `model.rs` (Task, TaskState, TaskStatus, Message,
   Part, Artifact, update events; serde ProtoJSON enum names), `state.rs` (transition table, pure),
   `ids.rs` (task, context, event ids).
3. **Storage** `core/src/a2a/store.rs`: `initialize(tx)` following the pattern of `workflow::initialize`;
   tables `tasks`, `task_events` (unique `event_id`), `task_messages` or messages inside events,
   `task_artifacts`. Foreign keys to `threads` optional for requester/serving thread.
4. **Task Manager** `manager.rs`: `create_task`, `send_message`, `apply_status`, `cancel_task`, `get_task`,
   `list_tasks`; each mutation is one `IMMEDIATE` transaction writing row + event, refusing illegal
   transitions with a typed error and a `rejected_transition` event.
5. **LocalEndpoint** trait and implementation (ADR-003). A subscription uses the existing `committed`
   broadcast pattern in `Runs` (a `broadcast::channel`) plus catch-up by per-task seq.
6. **Client feed**: emit `task_event` rows into `durable_events` after commit (best effort; history stays in
   `task_events`).
7. **Agent Registry**: add `kind`, `card_json` columns to `agents` (idempotent ALTER like `workflow.rs`),
   resolve logical id to thread/session.
8. **HTTP surface for the plugin** (localhost, existing axum router): `POST /tasks`, `GET /tasks/{id}`,
   `GET /tasks?...`, `POST /tasks/{id}/cancel`, `POST /tasks/{id}/messages`. Internal shape, not the A2A
   wire; the A2A endpoint is Phase 5.
9. **Tests**: transition table exhaustive; dedup; restart restore (open DB twice); same-event replay;
   concurrent status writes; plus a regression run of the existing `core/tests/contract.rs`.
10. **Docs**: update `core/README.md` and `core/docs/` with the module; `CHANGELOG.md` not needed
    (no user-facing change).

Estimated size: about 1500-2000 lines of Rust with tests. No new dependency (uuid via existing means or a
small id generator; to be checked against how `runs.rs` creates ids).

## Open items that block or shape later phases

See the report; the tracked list is in doc 04 (ADR-005 open point, ADR-008) and doc 06 section 6.
