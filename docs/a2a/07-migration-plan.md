# 07 - Migration Plan

Status: revision 2 (review of `53cddc64`). Rewritten for P1-02 and P1-03.

## Principles

- Additive first: new tables and modules; nothing existing is renamed or dropped before parity.
- **Ownership is per delegated unit, chosen at creation, kept for the unit's life.** A global flag never
  reaches into units already running.
- One owner of "tell the parent" per unit at any moment, so two mechanisms cannot both notify.
- No legacy storage migration beyond what a release asks for (AGENTS.md).

## 1. Mechanism per unit (ADR-014)

A *delegated unit* is a child thread started by `start_thread` (and, once tasks exist, its task and group).
`mechanism` is stored on the task row (and the thread's delegation record) at creation.

| Mechanism | Task rows | Who notifies the parent | Who completes the task | Purpose |
|---|---|---|---|---|
| `legacy` | none | plugin: `notifyParentOfFinishedChild` / `notifyAfterTurnEnded` | n/a (turn end, as today) | today's behaviour; the only mechanism when the flag is `off` |
| `shadow` | recorded | **plugin** (unchanged) | n/a; Core records events and *what it would have decided* (`policy_decision` with `mode = shadow`), executes nothing | comparison |
| `managed` | owned by Core | **Core** scheduler; the plugin functions return early for managed units | explicit `report_task` | the target |

The flag `core.a2a.tasks = off | shadow | on` decides only what **newly created** units get: `off` ->
`legacy`; `shadow` -> `shadow`; `on` -> `managed` (or `legacy` for a role with
`legacy_turn_end_completes: true`). Changing the flag never changes a unit that already exists.
A group takes the mechanism of its members at creation; members of one group always share a mechanism
(a spawn into an existing group inherits the group's).

A **child** of a managed unit is decided by the flag at *its* creation, but a unit created inside a managed
workflow inherits `managed` regardless of a later `off`, so a running workflow is never split across two
notifiers. (Escape hatch: the hand-off below.)

## 2. Behaviour by condition when the flag is lowered (normal rollback)

Lowering the flag stops **new** managed units. Existing managed units keep running to completion under Core.
That is the safe default: nothing is abandoned and nothing is notified twice. Core must therefore stay
running (it already is the host of runs).

| Item | Under a lowered flag |
|---|---|
| Active tasks | continue, managed |
| Waiting tasks (waits) | waits, deadlines and timers continue |
| Pending inbox requests | unchanged; the answer completes the wait as before |
| Pending scheduler actions | continue to execute |
| Pending notifications | are `Wake` actions; continue |
| Task groups | continue to satisfaction |
| Core restart | recovered by the durable outbox and waits (doc 05); the per-unit mechanism is a column, so restart cannot flip it |

## 3. Emergency rollback: hand-off to legacy

For a defect in the managed path that makes it unusable. Operation `handoff_to_legacy(scope)` (scope = one
unit, one workflow or all). It is a persisted state machine, so a crash or restart in the middle continues it.

1. Mark the unit `mechanism_state = handing_off`. Core stops evaluating new events for it (events are still
   recorded).
2. In **one transaction** per unit: set all `pending/executing` actions of the unit `abandoned`
   (`reason = "handoff"`); set its active waits `cancelled` (`reason = "handoff"`, **but** the waits of kind
   `inbox_answer` leave the inbox item untouched); record a `mechanism_handoff` event; set
   `mechanism = legacy`, `mechanism_state = done`.
3. **Pending notifications become one summary notice**: for each parent with abandoned wake actions, Core
   writes one `legacy_notice` row (compact: unit title, task state, last result summary). The plugin
   delivers it through the existing notice path the next time the parent is idle, and marks it delivered.
   A notice whose underlying wake was already `done` is not created. This is the **double-notification
   guard**: a unit has exactly one notifier at any instant, and the switch is a single transaction.
4. After hand-off the child thread and its parent link (`parent_thread_id`) remain. The task row stays as a
   record with `mechanism = legacy` and no further Core-initiated transitions; the **children are not
   cancelled and no task is silently abandoned**: the hand-off event and the summary notice are visible to
   the parent and to the UI.
5. **Pending inbox requests:** the inbox item is owned by the inbox and keeps working. In `legacy` the answer
   is delivered to the thread by the existing path; the task's `INPUT_REQUIRED` state is recorded as-is and
   marked `observed_only`.
6. **Groups:** a group with `mechanism = managed` at hand-off is closed `abandoned_by_handoff`; one summary
   notice lists every member's last state; waiting for `all` is gone because the legacy path never had it.
   This is a stated loss of function, recorded in the event.
7. **Core restart during hand-off:** startup finds units in `handing_off`, re-runs step 2 (idempotent:
   abandoning an abandoned action, cancelling a cancelled wait, existing `legacy_notice` row by unique key
   `(parent, unit, event)`), then continues.
8. **Plugin absent** during hand-off: step 3's notice rows wait in Core and are delivered when the plugin
   next runs, then expire after 30 days if never delivered (recorded).

The reverse (legacy -> managed for a running unit) is **not offered**; a unit's owner only moves toward
`legacy`.

## 4. `close_thread` and `cancel_task` (review P1-02)

`close_thread` is unchanged in every mechanism: it closes the thread, run questions are closed as today,
pending human input is unchanged. It does not cancel a task. For a managed unit it additionally records
`serving_thread_closed` and the task becomes *unserved* (doc 05 section 3). `cancel_task` is a new, explicit
tool. In `legacy` units there is no task and `cancel_task` is refused (`no-task`).

## 5. Compatibility

| Item | Plan |
|---|---|
| `start_thread`, `send_to_thread`, `close_thread`, `list_thread_models` | same names, arguments, refusals; `start_thread` also returns a task id for `shadow`/`managed` units |
| `send_to_thread` | a message on the child's task (doc 06 section 8) for managed units; the existing "working" refusal is replaced by queueing under the wake rules for managed units only |
| Role notes | unchanged files; policy publication ADR-008 |
| Explicit completion | `managed` units complete by `report_task`; `legacy_turn_end_completes: true` keeps today's rule per role and is shown in the UI |
| History, `.grimoire/sessions/*`, `.grimoire/control/**` | untouched |
| `parent_thread_id` | stays; the task adds `requester`/`root` |
| Inbox / wordstation | unchanged; `inbox_ref` link |
| `durable_events` | unchanged; `task_event` type added |

User-visible behaviour changes for `managed` units (for `CHANGELOG.md`): a child's turn end alone does not
wake the parent; `close_thread` does not cancel work; progress is visible without a parent turn; new
`cancel_task`.

## 6. Cut-over steps

| Step | State |
|---|---|
| 1 Core tables, Task Manager, outbox, waits (Phase 1) | no user-visible change, flag absent = `off` |
| 2a plugin thin client + `shadow` | recording and comparison only |
| 2b policy publication (ADR-008) + Scheduler v0, `managed` available behind `on` | opt-in |
| 3 parity gate -> `on` default for new threads | coexistence: old units finish as `legacy` |
| 4 retire `notifyParentOfFinishedChild` / `notifyAfterTurnEnded` | after one release at `on` with no open notice bug **and** no `legacy` units still alive in supported installs |

**Parity gate to leave `shadow`** (all required): scenarios A, H and the thread-close scenario pass in the
harness; across 20 recorded parent/child sessions `managed` would wake the parent no more often than
legacy and never failed to deliver a completed result; zero lost notices across a Core restart;
rollback drill passes (T5, doc 08); performance regression limits in doc 08 hold.

Coexistence period: at least one annotated `next/` tag at `shadow` and one at `on`.

## 7. Data migration

None required. New tables are created by Core's idempotent `initialize`; a build without them must not break.
A downgrade to a build that ignores the tables leaves `managed` units without a notifier: **the hand-off
(section 3) must therefore be run before downgrading**; the release note says so, and Core refuses to start an
older API version over a store containing `managed` units unless told `--force-legacy` (which performs the
hand-off first).

## 8. Repository-specific risks

1. The logic being replaced is in the plugin; Core runs while Obsidian is closed, so policy moves to Core
   through publication (ADR-008), not a Rust re-implementation of the note parser.
2. Core's worker exits per turn and Core kills run descendants at run end; timers live in Core.
3. Runs say `cancelled`, A2A `canceled`; convert at the boundary.
4. A deploy into the everyday vault is deliberate (`npm run deploy`).
