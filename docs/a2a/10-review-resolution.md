# 10 - Review Resolution and Phase 0 Exit Criteria

Review of `53cddc649b1f592851179e1ce35b5d0071439c26`: REQUEST CHANGES. Status of this revision: all
required changes addressed in the Phase 0 documents; **a second review and human approval are still
required before Phase 1**.

## Resolution of each review item

| Item | Resolution | Where |
|---|---|---|
| P1-01 Durable scheduler actions | Transactional outbox `scheduler_actions`; deterministic action id; decision and event in one transaction; idempotent executors by kind; effect and `done` in one transaction; lease, retry, backoff, abandon, `unknown` for remote effects; remote exactly-once not claimed; crash points tabulated; acceptance T1-T3 | ADR-013; doc 05 sections 5, 11; doc 08 T1-T3 |
| P1-02 Thread/task separation | `close_thread` unchanged, including pending human input; new explicit `cancel_task`/`reassign_task`; unserved task state handled by waits and deadline; gap, migration and tests updated | ADR-005, ADR-011; doc 03; doc 05 section 3; doc 07 section 4; doc 08 T4 |
| P1-03 Safe migration and rollback | Mechanism chosen per unit at creation, kept for life (`legacy/shadow/managed`); the flag only affects new units; rollback policy for active, waiting, inbox, actions, notifications, groups, restart; emergency hand-off as a persisted idempotent state machine with one summary notice; downgrade guard | ADR-014; doc 07; doc 08 T5 |
| P1-04 Explicit wait conditions | `task_waits` with kinds, target, condition, mandatory deadline, `on_deadline`, cancellation, restart recovery; WORKING-without-run requires an active wait or bounded stalled recovery; "might receive a message" is not a wait; the one bounded exception for human waits is explicit | ADR-015; doc 05 section 4; doc 08 T6 |
| P1-05 Formal policy resolution | Field-by-field table (missing vs empty, intersection, union, min, default overrides), conflicts, validation, invalid handling, changes during active tasks, snapshots and versions; defaults snapshotted, security constraints re-evaluated at execution | ADR-009; doc 06 section 3; doc 08 T8 |
| P2-01 Group membership | `open/sealed/satisfied/cancelled`, sealing rules, `open_deadline`, satisfaction, priority events, wake counts, epochs, cancellation | doc 06 section 5; doc 08 T7 |
| P2-02 Routing and ownership | requester, root, workflow owner, assignee, targets distinguished; symbolic targets; inheritance table; final-stage notification of the owner; `notify_requester` retired | ADR-017; doc 06 section 6; doc 08 T9 |
| P2-03 General messaging | A2A `Message` on a task with `grimoire.intent` hint (a Grimoire extension, not A2A); wake/store rules per intent; revision to terminal task becomes a new task; scenario I | ADR-018; doc 06 section 8; doc 08 T10 |
| P2-04 Evaluation metrics | tokens and bytes separated; reproducible scenarios S0-S6, repetitions, method; workload justification; mandatory limits vs aspirational targets | doc 08 sections 2-4 |
| P2-05 Remote event identity | four identities kept apart; A2A events have no ids or sequence (verified); dedup key, ordering and reconciliation approach; nothing in Phase 1 depends on peer ids | ADR-016; doc 01 |
| P2-06 Policy ownership | resolved: authoring in the vault note, authoritative enforcement in Core `roles` version + immutable snapshots, Core validates, publication protocol, Obsidian-closed behaviour, fail-closed invalid handling | ADR-008 |
| Specification verification | whole spec page and proto read; findings classified N/G/D; deferred questions listed; model shown unaffected | doc 01 |

## ADRs

New: ADR-013, ADR-014, ADR-015, ADR-016, ADR-017, ADR-018.
Modified: ADR-005, ADR-006, ADR-008, ADR-009, ADR-010, ADR-011.
Unchanged: ADR-001 to 004, 007, 012.

## Remaining unresolved issues

1. Does a `queued` run survive a Core restart and get dispatched? (Phase 1 step 1a; ADR-013 depends on it for
   the provider-process step only.)
2. How a vault role note reaches Core `roles` today (Phase 1 step 1b); ADR-008 defines the target.
3. Whether one thread may serve several concurrent tasks (proposed no).
4. Threshold values marked *(proposed)* in doc 08 until the baseline exists.
5. Deferred interoperability items D1-D6 in doc 01 (verb of `SubscribeToTask`, error body format,
   AUTH_REQUIRED resume, required-extension errors, v1.0.1 changelog diff, `a2a-lf` version).
6. Which independent A2A implementation is used for interop (Phase 4).
7. Exact default values (`unserved_deadline`, `max_wait`, retry counts) are proposals.
8. Per-task policy override syntax in the `start_thread` arguments.

## Phase 0 Exit Criteria (updated)

- [x] Implementation-target A2A version fixed (1.0, proto at v1.0.1).
- [x] Official specification and Grimoire extensions distinguished (N/G/D classes; doc 01).
- [x] Existing function locations and responsibilities confirmed (doc 02; two items still to verify in Phase 1 step 1).
- [x] Task and thread lifecycles defined (ADR-005, doc 05).
- [x] Task and agent-run state transitions defined (doc 05).
- [x] Local/Remote transport interface designed (ADR-003).
- [x] Scheduler wake conditions defined (doc 05 section 10, doc 06).
- [x] Resume conditions for an unfinished task whose agent stopped defined (waits and stalled recovery, doc 05 section 4).
- [x] Four collaboration styles expressed in one policy model (doc 06 section 7).
- [x] Role note and inbox integration defined (ADR-008, doc 05 section 8).
- [x] Event persistence and duplicate handling designed, durable actions included (ADR-006, 013, 016).
- [x] Security boundaries defined (doc 06 section 3; ADR-012; ADR-007).
- [x] Staged migration and rollback defined (doc 07).
- [x] Evaluation method and later-phase exit criteria fixed (doc 08, doc 09); threshold values to be confirmed from the baseline.
- [x] Unresolved issues listed (above).
- [x] No production code changed (only `docs/a2a/` differs from `next`).
- [ ] **Human design review completed** (second review pending).
