# 09 - Updated Implementation Roadmap

> **Superseded in part by [11-phase1-decisions.md](11-phase1-decisions.md)** (second review R2-01 to R2-05): action validity is per purpose, not all-abandoned at terminal; the remote event key is a non-unique hint, not a UNIQUE content hash; groups, dependencies and T7 move to Phase 3. Where they differ, document 11 governs.


Status: revision 2 (review of `53cddc64`).

## Changes proposed to the plan (cumulative)

1. Phase 2 is a move of logic from the plugin into Core, split into 2a (shadow) and 2b (managed).
2. Phase 1 begins with a baseline and with verification of two facts the design assumes (queued-run recovery,
   role-note to Core `roles` sync path).
3. Task states on the wire are `TASK_STATE_*`.
4. The library decision is deferred to a spike at the start of Phase 4.
5. Per-unit mechanism ownership replaces a global switch (ADR-014).
6. Durable scheduler outbox and persistent waits are foundation work, not scheduler polish (ADR-013, 015).
7. `close_thread` is unchanged; `cancel_task` is separate (ADR-005).
8. Policy ownership is decided now (ADR-008); Core validates and enforces.
9. First remote binding HTTP+JSON/SSE; gRPC not planned. `main` is the protected branch (the plan says `master`).

## Phases

| Phase | Scope | Exit criteria beyond the plan's |
|---|---|---|
| 1 Internal foundation | tables, Task Manager, transition table, `LocalEndpoint`, dedup, restart restore, **durable action outbox, wait conditions, mechanism column, policy document types and validator, identity columns reserved** | baseline recorded; **T1, T2, T3, T6 pass at storage level with fake executors**; idle RSS within limit; existing tests green |
| 2a Shadow | thin plugin client, `report_task`/`get_task`/`cancel_task`, policy publication, `shadow` mechanism | recorded wake counts comparable to legacy |
| 2b Managed | Scheduler v0, explicit completion, inbox link, compatibility adapters, stalled-task rule, double-notice guard, hand-off | plan's list + parity gate (doc 07) + **T4, T5, T10 pass** |
| 3 Scheduler and policy | groups with sealing, dependencies, sync, routing and ownership, budgets, escalation | plan's list + **T7, T8, T9** + mixed-style test |
| 4 External client | spike on `a2a-lf`, card cache, HTTP+JSON, auth, send/stream/get/cancel, remote identity and reconciliation | plan's list + remote duplicate/reconnect tests |
| 5 Server | card publication from explicit public subset, endpoint, authN/Z, budgets | plan's list + outbound leak test |
| 6 Multi-Core | discovery, cross-core dependency, optimization, retire legacy | plan's list |

## Phase 1 implementation plan (revised)

Branch `feat/a2a-phase1` from `next`, in `core/` only; **no plugin behaviour change**. About 2 500-3 200
lines of Rust with tests. No new dependency (ids: reuse how `runs.rs` creates ids; a stable hash for action
ids is a small function or an existing hasher, to be confirmed).

1. **Verification and baseline.** (a) Read how a queued run is re-dispatched at start; if it is not, Wake's
   run row is created and a minimal dispatcher is added in step 6. (b) Read how a vault role note reaches
   Core `roles` today. (c) Record the baseline of doc 08 on `76562534` into `docs/a2a/baseline-2026-12.md`.
2. **Module `core/src/a2a/`**: `model.rs` (A2A types, ProtoJSON), `state.rs` (pure transition table),
   `ids.rs` (task, context, event, action ids).
3. **Storage** `store.rs` with `initialize(tx)`: `tasks` (incl. `mechanism`, `mechanism_state`, `policy_ref`,
   `root_task_id`, `workflow_id`, remote columns NULL), `task_events` (unique `event_id`, nullable `dedup_key`,
   remote columns), `task_artifacts`, `task_waits`, `scheduler_actions`, `task_groups`, `task_group_members`,
   `task_dependencies`, `legacy_notices`, `policy_snapshots` (immutable by trigger). Idempotent `ALTER` for
   later columns, like `workflow.rs`.
4. **Task Manager**: `create_task`, `send_message`, `apply_status`, `cancel_task`, `reassign_task`,
   `get_task`, `list_tasks`; each mutation one `IMMEDIATE` transaction writing row, event and (through a
   pluggable `decide`) actions; illegal transitions refused with a typed error and recorded.
5. **Outbox executor**: claim/lease/retry/abandon logic and the four executor kinds with idempotency keys;
   fake executors in tests. Wait-condition engine: register, evaluate, expire, restart rebuild.
6. **LocalEndpoint** trait and implementation; subscription over the existing `broadcast` pattern plus
   catch-up by per-task seq; `task_event` rows into `durable_events` (best effort). If step 1(a) found no
   queued-run recovery, the minimal dispatcher goes here.
7. **Policy**: document types, validator (doc 06 section 3), resolver as pure functions, `PUT
   /roles/{id}/policy` storing a `policy_snapshots` row and incrementing `roles.version`. No scheduler use yet.
8. **Registry**: `kind`, `card_json` on `agents`; logical id resolution.
9. **HTTP surface** (localhost, existing axum router, internal shape, not the A2A wire): tasks create/get/
   list/cancel/reassign/messages, waits, groups, policy publish.
10. **Tests**: transition table; dedup; restart restore; **T1, T2, T3, T6** with crash points; policy
    resolution table (T8 at unit level); group sealing (T7 at storage level); regression run of
    `core/tests/contract.rs`.
11. **Docs**: `core/README.md` and `core/docs/a2a.md` for the module.

Out of Phase 1: scheduler policy logic beyond a trivial `decide`, any plugin change, any remote transport.

## Phase 0 Exit Criteria status

See doc 10.
