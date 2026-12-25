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

## Where this stands

Phases 1, 2 and 3 are complete and approved (Phase 3: [16](16-phase3-plan.md) section 8). Next is integrating them into
`next` and using them ([17](17-integration-plan.md)), which needs the user's approval.

On 2026-12-25 the person authorized Phases 4 to 6 to be built in one go and reviewed as pull requests
([18](18-phase4-external-client.md), [19](19-phase5-server.md), [20](20-phase6-multi-core.md)). They are implemented and
awaiting that review. Legacy notification was not retired: see 20 §4.

## Phases

| Phase | Scope | Exit criteria beyond the plan's |
|---|---|---|
| 1 Internal foundation | tables, Task Manager, transition table, `LocalEndpoint`, dedup, restart restore, durable action outbox, wait conditions, mechanism column, policy validator and resolver, **policy decider, Wake and Escalate executors, dispatch boundary and recovery semantics, local agent resolution, rejection of unsupported policy** (doc 11); **HTTP, groups, dependencies and T7 deferred (review 3)** | see "Phase 1 exit criteria" below |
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

## Phase 1 exit criteria (revised after review 4)

1. Baseline recorded and compared after the Wake and Escalate paths; idle RSS within +10 %, start within +100 ms.
2. Existing Core tests green (unit and `contract.rs`); clippy run in doc 11 section 15 (no errors).
3. Core-only end-to-end tests with a fake runtime and sink: ten progress events wake nobody, one completion wakes the
   requester once, duplicate events make no duplicate wake, pending wakes survive a restart, satisfied waits resume
   the agent, overlapping reasons merge while pending.
4. Dispatch boundary: run creation, attempt, confirmed start, unknown outcome and completion are distinct states; a
   crash at each point is tested; nothing is retried that may have run.
5. Escalation after exhausted stall recovery, exhausted action retries, expired waits and unrecoverable failure; a
   sink that never accepts ends `undeliverable` without a loop.
6. Local agent resolution (identity, role, runtime, endpoint, delegation and messaging permissions) on existing
   tables only.
7. Unsupported policy features are rejected by name at publish.
8. T1, T2, T3, T6 with crash injection; T8 at unit level; R2-01 to R2-05 tests.
9. No worker, no HTTP route and no plugin change: Core behaves as before until Phase 2 drives `tick`.
10. Review 4: task-bound policy snapshots (tightening applies, defaults do not move); a caller identity and an
    authorization check on every endpoint operation; mandatory constraints re-checked at action execution and
    before the runtime call; dispatch transitions conditional on state and attempt; rollback-safe event feed.
    Each has a regression test (doc 11, section 14).
11. The default-parallelism contract-suite result is **not** claimed green until the investigation in doc 11
    section 15 is closed.

Phase 2 (revised after review 4), in order:

1. Authenticated caller identity and operation-level authorization before any HTTP route is enabled (doc 11, 14.2).
2. One controlled scheduler worker on the existing runtime that calls `tick`.
3. The real `AgentRuntime` over provider sessions with `runs`/`run_snapshots` and the F1 mapping, with
   conservative dispatch reconciliation (`NotFound` only when the runtime can establish the dispatch never
   started; `start` idempotent by dispatch id).
4. A compact wake context: task state, summary, required action and artifact references.
5. Idempotent delivery of human escalations to the Inbox (the `EscalationSink`).
6. Role-note publication (`PUT /roles/{id}/policy`).
7. `legacy_notices` and hand-off with fencing.
8. Runtime-level thread concurrency enforcement.
9. The HTTP surface for the internal shape, `report_task`, `get_task`, `cancel_task`.
10. Shadow comparison, then migration of parent notification and spawn policy out of the plugin; measure the actual
    parent-agent input tokens, not only the number of notifications.

Task groups, advanced dependencies and advanced collaboration policies stay in Phase 3; remote interoperability
in Phase 4 and later.

What of this is built, and what is not, is in `12-phase2-report.md`.

| Milestone (intermediate review) | State |
|---|---|
| 2B Runtime integration | Done; exercised with a real provider (report sections 10 and 11) |
| 2C Plugin integration | Done: `start_thread` and `send_to_thread` run by Core, drawn live in the child's chat |
| 2D Human interaction | Done, run against a real wordstation in Obsidian, with token recovery (report section 7; document 14) |
| 2E Migration | Done: off, pause, hand-back, shadow, notices for closed chats |
| 2F Integration evaluation | Done in Obsidian with a synthetic provider and with `claude-haiku-5-5` |

**Phase 2 is approved and closed** (report section 12, with the limits carried forward). Phase 3 is authorized; its plan and exit criteria are
in [16](16-phase3-plan.md).

## Phase 0 Exit Criteria status

See doc 10.
