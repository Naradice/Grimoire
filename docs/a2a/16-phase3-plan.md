# 16. Phase 3 plan: Scheduler and Collaboration Policy

Status: **proposed, not started.** To be reviewed before substantial implementation.

Branch `feat/a2a-phase3`, from the approved Phase 2 head (`6fbb1b54`: the reviewed `c6b43373` plus the closure
record). `next` had no commit that this head lacks when the branch was made. The design is
[05](05-task-and-event-lifecycle.md) and [06](06-collaboration-policy-design.md); this plan says what of it exists,
what is built in which order, and when each part is done.

Unchanged rules: one Rust Core, one task model, event store, scheduler, outbox and runtime for every collaboration
style; TypeScript presents and integrates and does not schedule; deterministic and synthetic-provider tests only, no
paid run without a new authorization; no merge into the production branch; no external A2A transport or Phase 4 work.

## 1. Where Phase 3 starts

Read from the code at the branch point.

| Area | Exists | Missing |
|---|---|---|
| Waits | `task_waits` with kinds, a required deadline, `wake_assignee` / `escalate` / `fail_task`, expiry on each pass, recovery at start | Nothing in production registers one. The `inbox_answer` kind looks at run questions (`local_inbox`), not at `ask_human` items. One 24 h cap; no reminders |
| Escalation | Durable, idempotent delivery of a person item through the inbox | No escalation for an unanswered question |
| Groups, dependencies | `hold_reason` and the start-held action | No group or dependency tables |
| Synchronization | `immediate` | `any`, `all`, `manual`, debounce (refused at publication) |
| Routing, notification | `notification.*` per event; one-step `routing.on_complete` to an agent id | A role as target, inheritance for chains, failure handling over a chain |
| Budgets | `spawn_budget`, `max_usage`, role `max` for `start_thread`, stall and recovery limits, `root_budget` over recoveries | `max_parallel_tasks`, `max_retries`, `task_deadline_ms`, `max_wait_ms`, `max_children` (refused at publication); role `max` for `delegate_task` |
| Delegation depth | Core's limit of 2, checked when `parentTaskId` is given | Not checked otherwise, so a chain of delegations is unbounded. `max_delegation_depth` cannot be published |

## 2. Order of work

The review's sequence, with one proposed addition: **milestone 0** comes first because the unbounded delegation
chain is open today and groups and routing would widen it.

Each milestone ends with its exit criteria met, the full local gate run, the branch pushed and a short report.

### M0. Delegation lineage (small)

Core derives the parent of a new task from the task the calling thread is working on, and does not rely on the agent
naming it.

Exit: a delegation chain that omits `parentTaskId` is stopped at the depth limit; an `A -> B -> A` cycle is stopped;
a thread working on no task still starts a root task.

### M1. Durable waits, deadlines, recovery, escalation

* A question asked with `ask_human` on a task thread registers one wait per inbox item, in the transaction that
  keeps the item. Several open questions are several waits.
* Each answer delivered satisfies its own wait and resumes the task as today. A turn that ends with a question still
  open returns the task to `INPUT_REQUIRED`.
* A human wait goes: reminder, repeated a bounded number of times, then escalation, then `FAILED` with
  `grimoire.reason = "unanswered"`. `human_wait: no_expiry` keeps reminding and never fails.
* Before any expiry action Core asks the inbox server for the item's state. An item answered but not yet delivered
  (Obsidian closed) is not reminded about, escalated or failed; if the server cannot be read, the action waits.
* Cancelling a task cancels its waits and withdraws its open items. A person can cancel a waiting task from the
  plugin.
* Stop on a turn that works on a task means the same for started and delegated tasks: **cancel** (proposed; today a
  delegated task can be woken again after a Stop).
* A chat reopened during such a turn shows it running and offers Stop.

Proposed defaults, in Core configuration, a role may only shorten them: first reminder after 24 h, then every 24 h,
at most 3; escalate after the third; fail at 7 days.

Exit (deterministic, with an injected clock and a fake inbox server):

1. Every question of a task thread has an active wait with a deadline, and no other thread gets one.
2. Reminder, escalation and failure each happen once, at their time, with no model call for a reminder.
3. A crash at each point of register, remind, escalate, expire and answer, then restart: no lost and no duplicated
   reminder, escalation, wake or withdrawal.
4. Two open questions: answering one leaves the other's wait; the task ends `INPUT_REQUIRED` or `WORKING` as above.
5. Answer racing expiry, and answer while Obsidian is closed: the answer wins.
6. Cancel of a waiting task: waits cancelled, items withdrawn, a later answer changes nothing.
7. In real Obsidian with the fake worker: cancel a waiting task, reopen a running chat, Stop for both task kinds.

### M2. Task groups and dependencies

Groups with sealing (doc 06 section 5), a batch form on the delegating tools that seals at creation, `task_dependencies`
with cycle rejection, and release or cancellation of held tasks.

Exit: **T7**; a dependency cycle is refused; a failed dependency cancels its dependants once; membership and holds
survive restart.

### M3. Synchronization: immediate, any, all, manual

Exit: with `all`, N members give one requester wake; with `any`, one wake at the first; `manual` none; priority events
(failure, input, authorization) wake once per member and event; wakes within the debounce merge; each holds across a
restart. Every earlier Phase 2 scenario behaves as before under `immediate`.

### M4. Routing and notification

A role as routing target, inheritance of workflow owner and root, notification targets of doc 06 section 6.

Exit: **T9** (a four-stage chain wakes the owner once; a failing stage reaches the escalation target); a routed task
is created at most once; a forbidden target is dropped and escalated, and `person` is never blocked.

### M5. Execution budgets and bounded retries

`max_parallel_tasks`, `max_retries`, `task_deadline_ms`, `max_wait_ms`, role `max` for `delegate_task`, and a root
budget that counts tasks created as well as recoveries.

Exit: **T8** extended to each field; each limit is accepted at publication only once enforced; a limit tightened
mid-task applies at the next action; every retry and every delegation loop ends in a recorded refusal or an
escalation.

### M6. Collaboration scenarios

Hierarchical, waterfall, agile, peer to peer and a mixed configuration, each as policy and tool calls only.

Exit: each runs end to end in Rust with a fake runtime and in real Obsidian with the fake worker; **T10** for peer
messaging; no progress report wakes anyone; no scheduler branch names a style.

## 3. Exit criteria of Phase 3

1. M0 to M6 exit criteria met, each with its tests.
2. The five styles run on one scheduler; changing style changes policy only.
3. `all` synchronization works, progress causes no wake, and no delegation chain or retry is unbounded.
4. No human wait can stay open without reminder or escalation, except under an explicit `no_expiry`.
5. Restart at any point neither loses nor repeats a wake, notification, escalation or task creation.
6. Full local gate: Core unit, `a2a.rs` and contract tests (`--test-threads=4`; the default-parallel suite is not
   claimed), plugin unit and integration, typecheck, lint, release build.
7. Trusted-local boundary unchanged and documented; no new surface for untrusted callers.
8. A report stating what was built, checked and left open. A paid evaluation only if separately authorized.

## 4. Decisions wanted from the review

| | Proposal |
|---|---|
| Add M0 before the waits | Yes: it closes an open hole and is small |
| Human-wait times and final failure | 24 h reminders, at most 3, escalate, fail at 7 days; `no_expiry` opts out of failing |
| Stop on a delegated task | Cancel, as for a started task |
| Several open questions | Each answer resumes; the task waits again if a question is still open |

## 5. Not in Phase 3

External A2A transport, agent cards and authentication for outside callers (Phase 4 and 5); further token tuning of
progress reports (tracked, not blocking); paid runs.
