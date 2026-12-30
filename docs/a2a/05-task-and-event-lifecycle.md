# 05 - Task and Event Lifecycle Design

> **Superseded in part by [11-phase1-decisions.md](11-phase1-decisions.md)** (second review R2-01 to R2-05): action validity is per purpose, not all-abandoned at terminal; the remote event key is a non-unique hint, not a UNIQUE content hash; groups, dependencies and T7 move to Phase 3. Where they differ, document 11 governs.


Status: revision 2 (review of `53cddc64`). Task states are A2A 1.0 (N). Everything else is Grimoire (G).
Changed: sections 3 (close_thread), 4 (wait conditions, new), 5 (durable actions, new), 8, 10.

## 1. Three separate state machines

| Machine | Owner | Values | Class |
|---|---|---|---|
| Task state | Task Manager | `SUBMITTED, WORKING, INPUT_REQUIRED, AUTH_REQUIRED, COMPLETED, FAILED, CANCELED, REJECTED` | N |
| Run state | Agent Runtime (`runs.status`, provider session) | `queued, running, completed, failed, cancelled`; session `active, waiting, closed` | existing |
| Thread lifecycle | thread/tab | open, idle, closed | existing |

A run `completed` means one turn ended, never Task `COMPLETED`. Closing a thread is never task
cancellation, and cancelling a task never deletes a thread.

## 2. Task state transitions (G; the spec gives classes only)

| From | To | Trigger |
|---|---|---|
| (new) | `SUBMITTED` | request accepted and persisted. `SUBMITTED` with `hold_reason` set is a *held* task (waiting for a dependency); it is received but not started, which is what `SUBMITTED` means in A2A |
| `SUBMITTED` | `WORKING`, `REJECTED`, `CANCELED`, `FAILED` | assignee starts, refuses, requester cancels, cannot start |
| `WORKING` | `COMPLETED`, `FAILED`, `CANCELED`, `INPUT_REQUIRED`, `AUTH_REQUIRED` | explicit `report_task`, error, cancel, question |
| `INPUT_REQUIRED` | `WORKING`, `CANCELED`, `FAILED` | answer message, cancel, unanswerable/timeout |
| `AUTH_REQUIRED` | `WORKING`, `CANCELED`, `FAILED`, `REJECTED` | grant, cancel, deadline, denied |
| terminal states | none | a repeated identical terminal report is a no-op; a different one is a `rejected_transition` event |

Resume of an interrupted task is a message with the same `taskId` (N for INPUT_REQUIRED, 3.4.3; for
AUTH_REQUIRED the spec defines no resume, so Grimoire uses the same rule, deferred item D3 in doc 01).
Re-work after a terminal state is a new task referencing the old one (`referenceTaskIds`); terminal tasks
refuse messages (N, 3.1.1).

**A permission request (implemented).** While a run working on a managed task waits for a person to allow an
operation, the task is `AUTH_REQUIRED`. A waiting period lasts from its first open request until none is open:
the requester is woken each time the task enters the state, and the person gets one inbox notice per period that
says where to answer; answering the notice does nothing. A task in another state, such as `INPUT_REQUIRED`, keeps
it, the person is still told, and it is held if it goes back to work with the request open. Core records
`approval_wait`, `approval_held` and `approval_resolved` events; where the state cannot move yet the worker tries
again. While held, the task keeps its thread. A wake delivered after the wait is over says so. Core never allows,
denies or retries anything itself. An attempt refuses requests at once and is unaffected.

The wait and its release are not progress: they do not renew the stalled-task resumes of section 4.

**After a refusal (implemented).** A refusal of a local request does not move the task to `REJECTED` or
`FAILED`: answering it takes the task back to `WORKING`, like any answer, and the `denied` of the table above
concerns `AUTH_REQUIRED` declared by an agent. A refusal is a chosen option that the provider marks as rejecting
(ACP `reject_*`), or `deny`. It then *stands* on the task until one of the inputs marked "lifts" below, each coming
after it:

| After a refusal | Lifts it |
|---|---|
| A message with intent `instruction` or `revision_request` from the requester or the person | yes |
| A message from the person with no intent, or `answer` | yes |
| Another agent becomes the assignee | yes |
| The same request is asked again, by the refused run or a run the task was woken for, and allowed | yes |
| A message with intent `info`, `question` or `stand_by`; from an agent also `answer` or no intent | no |
| A reassignment that leaves the assignee as it was (empty, same agent, only the thread) | no |
| The assignee's report, including `INPUT_REQUIRED`; any other change of state | no |
| An ordinary chat turn on the thread, whatever is allowed in it; another operation allowed | no |

While it stands:

- A running turn is left to finish and report. Where a turn ends with no report and would be resumed as
  stalled, the task becomes `INPUT_REQUIRED` instead. This is judged when the turn ends; a finished turn is not
  judged while a permission wait holds the task, but once the last request is answered, also after a restart. A
  turn that no wake stands for, such as a chat on the thread, is covered once the task has no run, wake or
  delegated piece to come.
- A resume decided earlier is checked again right before it runs, and dropped. A wake with any other reason goes on.
- A message that does not lift it starts nobody and does not take the task out of `INPUT_REQUIRED`. The one
  exception: `intent answer` to a question the task itself waits on is heard, and lifts nothing.
- A message that lifts it wakes the assignee whatever its intent, as a new start and not through the old resume.
  A reassignment to another agent starts nobody by itself.
- The requester is told not to retry the operation or work around it, and that `revision_request` gives new work.
  A role's `notification.input_required=none` is respected: no one is woken or told of the stop.

Here "message" is one sent to the task by somebody other than its assignee. A turn counts as the task's where
Core records its requests on the task, an ordinary chat turn on its thread included.

A held task is reassigned only to a thread that is free. A
notice the inbox refuses is kept as an `undeliverable` escalation; one still unsent when its wait ends is not sent,
and one the server turns out to have is withdrawn. A refusal of a later try keeps what is needed to find an
earlier one that arrived (a queued row without its request, not counted as waiting to be sent).

The default `person` for `AUTH_REQUIRED` in section 10 concerns an agent's own declaration. For a local permission
request the person's notice is always sent. `notification.auth_required` cannot be set through the public policy
API (it is refused with 400, not supported); where a policy version holds `none` all the same, it stops only the
requester's wake.

## 3. Thread close, task cancel (review P1-02)

| Operation | Effect on thread | Effect on task |
|---|---|---|
| `close_thread` (unchanged) | closes the thread as today; run questions closed as today; pending human input handled exactly as today | **none.** If the thread was serving a non-terminal task, the task becomes *unserved*: `serving_thread = NULL`, event `serving_thread_closed` (store; wake per policy) |
| `cancel_task` (new, explicit) | none by itself; the serving run, if any, is cancelled (existing run cancel) | `CANCELED`; waits cancelled; pending actions of the task `abandoned`; linked inbox item closed (existing close behaviour) |
| `reassign_task` (new) | a new serving thread is bound | state unchanged |

An unserved non-terminal task is valid only with an active wait or inside stalled-task recovery (section 4);
otherwise it fails with `grimoire.reason = "unserved"` after `unserved_deadline` (default 30 minutes) and the
escalation target is woken. Pending human input of a closed thread is **not** silently answered into the
task: the inbox item keeps its existing close semantics, and the task is told through the event.

## 4. Wait conditions (review P1-04)

A "registered wait" is data. "A message might arrive" is not.

**Table** `task_waits(wait_id PK, task_id, kind, target_ref, condition_json, deadline_at, on_deadline,
status, created_by, created_at_ms, satisfied_event_id NULL)`; `status` in `active, satisfied, expired,
cancelled`.

| `kind` | `target_ref` | Satisfied when | Typical creator |
|---|---|---|---|
| `message_from` | agent / thread / task id | a message from the target arrives on this task (optionally `intent = answer`) | agent via `wait_for`, or the system when an agent asked a peer a `question` |
| `task_state` | another task id | that task reaches one of the listed states | dependency, `wait_for` |
| `group` | group id | group satisfied (doc 06 section 5) | system when a group is created |
| `inbox_answer` | inbox item id | the item is answered | system on `INPUT_REQUIRED` routed to a person |
| `process_task` | provider session task id (existing `background_tasks`) | that process task ends | system |
| `timer` | none | `deadline_at` reached (a deliberate sleep) | agent via `wait_for` |

Rules:

1. **Every wait has a deadline.** `deadline_at` is required; a role cannot set it beyond the Core security
   cap `max_wait` (default 24 h; human waits 7 days). No deadline is not an option.
2. **`on_deadline`** is one of `wake_assignee` (default, with a "wait expired" context), `escalate`,
   `fail_task`. A human wait expires through `remind` (repeating, bounded) -> `escalate` -> `fail_task`
   with `grimoire.reason = "unanswered"`. An explicit role policy `human_wait: no_expiry` may remove the final
   failure, but the task then shows as *waiting for a person* in the UI and remains subject to reminders;
   this is the one allowed unbounded case and it needs an explicit policy.
3. **Validity of WORKING-without-run:** a `WORKING` task with no queued/running run must have >= 1 `active`
   wait. Otherwise it is *stalled*.
4. **Stalled-task recovery (bounded):** on the turn end that leaves a task stalled, the Scheduler enqueues a
   `Wake` ("task not reported") at most `max_stall_resumes` times (default 2) with backoff
   `stall_backoff` (default 30 s, then 5 min). The counter is stored on the task. After the last, the task is
   `FAILED` with `grimoire.reason = "stalled"` and the escalation target is woken. The counter resets when
   the agent registers a wait or reports a state.
   A task whose assignee has open delegated pieces is waiting for them, not stalled: delegating one also drops
   a resume that is still to come (`abandon_reason = 'delegated'`).
5. **Cancellation:** terminal state or `cancel_task` sets all active waits `cancelled` in the same
   transaction. A cancelled group or dependency cancels the waits that point at it.
6. **Satisfaction** is evaluated when an event commits (the event that could satisfy it is the trigger) and
   produces a `Wake` action. A wait is satisfied at most once.
7. **Restart recovery:** the timer set is rebuilt from `deadline_at` of `active` waits. For each active wait
   the condition is re-evaluated against current state (it may have become true while Core was down); true ->
   `satisfied` + `Wake`; deadline passed -> `expired` + the `on_deadline` action. This is idempotent because
   it goes through the action outbox (section 5).
8. A wait on a **remote** task additionally registers reconciliation: at start and on reconnect the peer is
   read (`GetTask`), never resubmitted (ADR-016).

## 5. Durable scheduler actions (review P1-01)

Full design is ADR-013. Summary of the life of one decision:

```
event arrives
  BEGIN
    dedup by event_id / dedup_key        (drop duplicate; no action)
    insert event, update task row
    decide(event, state, policy_ref) -> actions   (pure)
    insert actions (action_id = hash(event, ordinal, kind, target)), ON CONFLICT DO NOTHING
  COMMIT                                  <- crash before: nothing exists, the producer retries
worker claims action (pending -> executing, lease)
  effect + mark done in ONE transaction   <- crash before: lease expires, action re-run
                                          <- crash after: done, never re-run
```

Crash points and outcomes:

| Crash point | State on disk | Recovery | Result |
|---|---|---|---|
| before the event transaction commits | nothing | producer retries by operation id / message id | no loss, no duplicate |
| after commit, before execution | event, task, `pending` action | start-up claims it | executed once |
| during execution, before effect commits | `executing` with lease, no effect | lease expiry -> re-run | executed once |
| after effect commit | effect and `done` committed together | none | not re-executed |
| after effect of a **non-database** step (provider process start for a created run) | run row `queued`, process absent | existing run-queue recovery, verified in Phase 1 step 1 | at most one run for the action id |
| remote effect, outcome unknown | action `unknown` | reconcile by reading the peer | never blindly resent |

Retry defaults (Core configuration, overridable only downward by roles): `Wake` 5 attempts, backoff 1 s,
x4, cap 5 min; `StartHeldTask`/`CreateRoutedTask` 5; `Escalate` 8. Exhausted -> `failed` + a
`policy_decision` event + an `Escalate` to the person inbox. Action rows of terminal tasks are `abandoned`
at the terminal transition, and removed after the task's retention.

## 6. Event model

Kinds (rows of `task_events`): A2A-visible: `task_created`, `status_update`, `message`, `artifact_update`;
internal only (never sent to a peer): `policy_decision`, `rejected_transition`, `serving_thread_closed`,
`wait_registered`, `wait_satisfied`, `wait_expired`, `group_sealed`, `group_satisfied`, `remote_snapshot`,
`mechanism_handoff`. Each has `event_id`, `task_id`, per-task `seq`, `source`, `created_at_ms`.

Pipeline (plan 3.3, each step independent): receive -> dedup -> persist event, task and actions (one
transaction) -> publish to the client feed (`durable_events`, best effort) -> action execution (wake etc.) ->
compact context for the woken agent. Steps up to persist never start an LLM.

## 7. Compact context for a woken agent

Task id, state, result summary (bounded), required action (input/auth), artifact references (id, name,
size), error summary when failed, and for messages the message text fenced as quoted peer content. History
and logs come through `get_task`.

## 8. Human input

`INPUT_REQUIRED` routed to a person creates one inbox item and a `inbox_answer` wait; `inbox_ref` is stored on
the task. **The inbox owns the answer, the task owns the state.** The answer commits as a `message` event, the
wait is `satisfied`, the task returns to `WORKING` and the assignee is woken. The existing inbox delivery to
the thread (`ask_human` answers) stays as the path for `legacy` and `shadow` units. Reconciliation at start:
answered item + `INPUT_REQUIRED` task -> advance; terminal task + open item -> close the item.

## 9. Recovery

Non-terminal tasks load at start. Local: waits and actions recovered (sections 4, 5). Remote: read before
anything else, never resubmit, mark `grimoire.sync = "unknown"` while unreachable. Duplicate events dropped by
identity (ADR-016). Scenario G.

## 10. Default wake table (G)

| Event | Persist | UI | Wake |
|---|---|---|---|
| `SUBMITTED`, `WORKING`, progress message, artifact update | yes | yes | no |
| `INPUT_REQUIRED` | yes | yes | per routing (default `requester`) |
| `AUTH_REQUIRED` | yes | yes | policy (default `person`) |
| `COMPLETED` | yes | yes | policy (default: `requester`, subject to group sync) |
| `FAILED`, `REJECTED` | yes | yes | yes (`requester`, escalation on failure to wake) |
| `CANCELED` | yes | yes | no if the requester cancelled; else policy |
| `serving_thread_closed` | yes | yes | `requester` (default) |
| `message` | yes | yes | by intent, doc 06 section 8 |

The `INPUT_REQUIRED` of a denied, unreported turn (section 2) follows the same routing: with
`notification.input_required=none` nothing is sent for it.

## 11. Reliability matrix

| Hazard | Handling |
|---|---|
| Duplicate event | internal `event_id` (local), `dedup_key` (remote) |
| Out of order | per-task seq + transition rules; late non-terminal after terminal stored as `rejected_transition` |
| Disconnect | transport state `unreachable`; task untouched; reconcile on reconnect |
| Remote silent | per-task `deadline`; read, then policy |
| Core restart | sections 4, 5, 9 |
| Provider crash | run `failed`/`lost`; stalled-task rule; task not failed by the crash alone |
| Cancel | `cancel_task`; remote cancel is a request, state follows the peer (A2A may return `TaskNotCancelable`) |
| Retry double execution | action id / operation id / `messageId` |
| Dependency cycle | rejected at creation |
| Infinite delegation | depth and root budget counters, live constraint check |
| Persist vs process mismatch | one transaction for event + task + actions |
