# 05 - Task and Event Lifecycle Design

Status: Phase 0 draft, 2026-12-18. Task states are A2A 1.0. Everything else on this page is Grimoire design.

## 1. Three separate state machines

| Machine | Owner | Values | Standard? |
|---|---|---|---|
| Task state | Task Manager | `SUBMITTED, WORKING, INPUT_REQUIRED, AUTH_REQUIRED, COMPLETED, FAILED, CANCELED, REJECTED` | A2A 1.0 |
| Agent run state | Agent Runtime (existing `runs.status` + provider session) | `queued, running, completed, failed, cancelled`; session `active, waiting, closed` | Grimoire, existing |
| Thread lifecycle | Existing thread/tab | open, idle, closed | Grimoire, existing |

Run `completed` means "one turn ended", never Task `COMPLETED`.

## 2. Task state transitions (Grimoire-defined; the spec gives only classes)

| From | Allowed to | Trigger |
|---|---|---|
| (new) | `SUBMITTED` | request accepted and persisted |
| `SUBMITTED` | `WORKING`, `REJECTED`, `CANCELED`, `FAILED` | assignee starts / refuses / requester cancels / cannot start |
| `WORKING` | `COMPLETED`, `FAILED`, `CANCELED`, `INPUT_REQUIRED`, `AUTH_REQUIRED` | explicit `report_task`, error, cancel, question |
| `INPUT_REQUIRED` | `WORKING`, `CANCELED`, `FAILED` | answer received, cancel, timeout/unanswerable |
| `AUTH_REQUIRED` | `WORKING`, `CANCELED`, `FAILED`, `REJECTED` | grant, cancel, denied |
| `COMPLETED`, `FAILED`, `CANCELED`, `REJECTED` | none | terminal; a repeat of the same terminal event is a no-op, a different one is rejected and logged |

Any other transition is refused with a typed error and recorded as a rejected event (audit). Re-work after
completion is a **new task** referencing the old one (`referenceTaskIds`), as A2A does not reopen terminal
tasks.

## 3. Agent run state vs task state

`WORKING` with run state `idle` (no run, session closed or waiting) is legal. It is held legal only while a
**resume condition** exists. Resume conditions, evaluated by the Scheduler:

1. a message addressed to the task arrives (from requester, a person via inbox, or a peer);
2. a task it depends on or waits for reaches a required state (group/dependency, doc 06);
3. a process task of its provider session finishes (existing `background_task` wake);
4. a timer set by the agent (`report_task` with `resume_after`, within budget);
5. a person answers the linked inbox item.

If an agent's turn ends, the task is `WORKING` and **none** of 1-5 exists, the Scheduler applies the
**stalled-task rule** (Scenario H): wake the agent with a short "task not reported" prompt, at most
`max_stall_resumes` times (default 2, spaced by `stall_backoff`); then move the task to `FAILED` with
`grimoire.reason = "stalled"` and wake the escalation target. No state is ever "forgotten". The prompt
text and budget counters are Phase 3 details.

## 4. Event model

Event kinds (each row in `task_events`): `task_created`, `status_update` (carries state, optional message),
`message` (either direction), `artifact_update`, `policy_decision` (wake/suppress with reason),
`wake_requested`, `rejected_transition`. The first four correspond to A2A objects and may be serialized to
a peer; the last three are internal and are never sent.

Every event has `event_id`, `task_id`, per-task `seq`, `source` (agent id or transport), `created_at`.

Processing pipeline (plan 3.3), each step independent:

1. receive -> 2. dedup by `event_id` -> 3. persist event + update task row (one transaction) ->
4. publish to the client feed (`durable_events`) -> 5. Scheduler evaluates policy -> 6. optional wake
(creates a run) -> 7. context for the woken agent is built from the compact view only.

Steps 1-4 never start an LLM. Step 5 is pure over persisted state, so it can be re-run after a restart.

## 5. Compact context for a woken agent

Only: task id, state, result summary (first artifact text, bounded), required action (for input/auth),
artifact references (ids, names, sizes), error summary when failed. History and logs are fetched through
`get_task`. Quoted peer content is fenced and labelled untrusted.

## 6. Human input

`INPUT_REQUIRED` + routing target "person" creates one inbox item (existing `local_inbox` / wordstation)
and stores `inbox_ref` on the task. **The inbox owns the answer; the task owns the state.** The answer
event arrives from the inbox, is persisted as a `message` event, and moves the task to `WORKING` and wakes
the assignee. On restart, reconciliation compares task `INPUT_REQUIRED` against inbox status: answered but
task not advanced -> advance; task terminal but item open -> close the item. Cancelling the task closes the
item (existing "closed run questions" behaviour).

## 7. Recovery and duplicates (Scenario G)

On start Core loads non-terminal tasks. For each:
- local task with a run recorded `lost` -> state stays; Scheduler applies section 3;
- remote task -> `GetTask` (and re-subscribe if supported) before anything else; if the peer is unreachable
  the task stays as is with `grimoire.sync = "unknown"`; **never resubmitted**;
- events with a known `event_id` are dropped; unprocessed events (persisted, no `policy_decision`) are
  re-evaluated once.

## 8. Wake-up defaults (Grimoire, not A2A; plan 6.1)

| Event | Persist | UI | Wake requester |
|---|---|---|---|
| `SUBMITTED`, `WORKING`, progress message, artifact update | yes | yes | no |
| `INPUT_REQUIRED` | yes | yes | per routing (requester default) |
| `AUTH_REQUIRED` | yes | yes | policy (default: person) |
| `COMPLETED` | yes | yes | policy (default: yes, subject to sync) |
| `FAILED`, `REJECTED` | yes | yes | yes |
| `CANCELED` | yes | yes | no when the requester canceled; policy otherwise |

## 9. Reliability matrix

| Hazard | Handling |
|---|---|
| Duplicate event | `event_id` unique key |
| Out-of-order event | per-task seq for local; remote events checked against state rules; late non-terminal after terminal is stored, ignored |
| Disconnect | transport state `unreachable`, task state untouched; reconnect -> `GetTask` |
| Remote silent | per-task `deadline`; on expiry query, then policy (escalate/fail) |
| Core restart | section 7 |
| Provider crash | run `failed`/`lost`; section 3 stalled-task rule, task not failed by the crash alone |
| Cancel | CancelTask -> `CANCELED`; run cancel as existing; remote cancel is a request, state follows the peer |
| Retry double execution | idempotency via `message_id`/operation id (existing `workflow_operations` pattern) |
| Dependency cycle | rejected at creation (graph check) |
| Infinite delegation | depth and per-root budget (`max_delegation_depth`, root budget counter) |
| Persist vs process mismatch | one transaction for event + task row; policy evaluation is replayable |
