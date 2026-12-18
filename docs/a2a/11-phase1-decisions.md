# 11. Phase 1 decisions, findings and baseline

Status: Phase 1 (internal communication foundation). This document records the second-review
conditions (R2-01 to R2-05), the facts established before implementing, and the measured baseline.
Where it differs from documents 04, 05 and 08, **this document governs** and those documents carry a
pointer to it.

## 1. Facts established first

| # | Question | Answer | Evidence |
|---|----------|--------|----------|
| F1 | Are queued runs recovered after a Core restart? | **No.** `reconcile_orphan_provider_runs` marks provider runs left `queued` or `running` as `failed` with `error_message = 'core_restarted_before_completion'`. A durable run row is not proof that the provider ran. | `core/src/runs.rs`, called from `main.rs` at startup |
| F2 | Is there a role-note to Core `roles` sync? | **No.** Core `roles` rows are created by hand (`CoreWorkspaceView.ts`, `session.createRole`). ADR-008 publication is new work. | grep of `src/` and `core/src/` |

Design response to F1: a Wake action records the created run id as its `result_ref`.
`outbox::requeue_wakes_of_failed_runs` puts a `done` wake back to `pending` when its run was failed by
that reconciliation, within the action's attempt budget. A completed run is left alone. Exactly-once
provider execution is not claimed: the guarantee is *the wake is not lost*, and a provider that is
started twice must tolerate it (the same prompt envelope carries the same action id).

Design response to F2: Phase 1 ships `policy::publish` and `policy::current` (validation, versioned
immutable snapshots, idempotent by source hash) and tests them. The plugin side that calls them is
Phase 2.

## 2. Baseline (docs/a2a, reproducible)

Script: `scripts/a2a-core-baseline.ps1`. It starts the release exe on a throwaway database, polls
`/health/live` with the bearer token, records start time and idle working set, drops the first run.
Machine: DESKTOP-FNBU991, Intel i9-10900F. 7 runs, 15 s idle.

| Build | Start to live, median | Idle working set | Private |
|-------|----------------------|------------------|---------|
| Core at `76562534` (before) | 528 ms | 9.2 MiB | 2.0 MiB |
| Phase 1 (A2A module, no tasks) | 545 ms | 9.4 MiB | 2.1 MiB |

The start figure includes about 250 ms of probe latency from the PowerShell loop; only the difference
is meaningful: +17 ms and +2 %, inside the limits (+100 ms, +10 % idle RSS).

## 3. R2-01: what a terminal task leaves behind

Validity is a property of `(kind, purpose)`, not of the task's state.

| Purpose | On a terminal transition |
|---------|--------------------------|
| `assignee_input`, `stall_resume`, `wait_satisfied`, `wait_expired`, `timer_fired` | abandoned (`task_ended`): they asked a running assignee to do something |
| `completion_notice`, `failure_notice`, `routing`, `dependency`, `escalation` | **survive** and execute: they exist *because* the task ended |

Executing an action whose own task is terminal is allowed for a surviving purpose. Tests:
`ending_a_task_drops_what_only_mattered_while_it_ran_and_keeps_what_follows_from_it`,
`the_terminal_events_own_actions_are_made_and_run`, `every_purpose_has_a_stated_validity`.

## 4. R2-02: three identities

* `action_id` is a stable hash of (trigger event, ordinal, kind, purpose, target). It makes replay of
  one decision meet its own row.
* `effect_key` with `effect_mode` is the logical effect. `once` is unique forever (routing, task
  creation). `coalesce` merges into the *pending* row only; the later trigger is kept in
  `merged_events_json`. An `executing` or `done` action never absorbs a new one, because the agent may
  not have seen the new event.
* Purpose is part of the key, so a completion notice is never swallowed by an earlier input wake.

Tests: `the_same_decision_replayed_meets_its_own_row`,
`different_events_asking_for_one_wake_make_one_pending_wake_that_remembers_both`,
`a_wake_already_executing_does_not_absorb_a_later_one`,
`a_once_effect_requested_by_a_different_event_is_a_duplicate`,
`two_waits_satisfied_by_one_burst_wake_the_task_once`.

## 5. R2-03: bounded recovery

* `stall_consecutive` resets only on a state change or an artifact. A WORKING to WORKING report and a
  wait registration do not reset it.
* `recovery_total` is cumulative per task and never resets. `root_budget` is the sum over the root
  task's tree. `deadline_at_ms` fails a task that is late.
* A wait that expires into a wake is charged to the same cumulative budget, so a timer renewed every
  turn cannot keep a task alive.
* Defaults: 2 consecutive, 6 total, root budget 20, backoff 30 s then 300 s.

Failure reasons: `stalled`, `recovery_budget`, `root_budget`, `deadline`, `wait_expired`.
Tests: `repeatedly_reporting_working_does_not_buy_unlimited_resumes`,
`progress_resets_the_consecutive_count_but_never_the_cumulative_one`,
`the_root_budget_bounds_a_whole_tree_and_a_deadline_ends_a_task`,
`a_timer_renewed_every_turn_is_charged_as_recovery_and_cannot_keep_a_task_alive_forever`.

## 6. R2-04: mechanism ownership and fencing

`tasks.mechanism` is `legacy | shadow | managed`; `mechanism_epoch` counts ownership changes;
`mechanism_state` is `stable` or `handing_off`. An action copies the epoch when it is enqueued. A
claim takes a `claim_token` and a lease. The transaction that applies the effect re-checks, inside the
same transaction as the effect: token still held, task still `managed`, state `stable`, epoch equal,
else the action is **abandoned as `fenced`** and nothing is applied. Claiming skips tasks that are not
`managed` and `stable`.

Safeguards for the later handoff (full handoff is Phase 2; these are the rules it must follow):

1. **Concurrent execution.** Handoff first sets `mechanism_state = 'handing_off'` (no new claims, and
   in-flight applies fence themselves), waits for in-flight actions to finish or expire, then bumps the
   epoch and changes `mechanism` in one transaction.
2. **In-flight effects outside the database** (a provider process started by a Wake): not undone.
   They are recorded in `result_ref`; the new owner treats the task as served and does not wake again
   for the same trigger. A Wake of `unknown` outcome stays `unknown` and goes to a person.
3. **Tasks without a legacy serving thread**, and tasks legacy cannot represent (remote-peer tasks,
   tasks held, tasks with active waits): handoff **refuses** and reports why; it never converts them
   lossy.
4. **Crash during legacy notice delivery.** The notice carries the action id as a delivery id and the
   plugin acknowledges by that id, so a retry after the crash is recognised, not repeated. (The
   `legacy_notices` table is Phase 2.)

Tests: `a_claimed_action_is_fenced_off_when_the_mechanism_epoch_moves_before_its_effect`,
`a_task_being_handed_off_is_not_claimed_from_and_its_in_flight_action_is_fenced`,
`t2_a_worker_whose_lease_ran_out_cannot_apply_an_action_another_worker_holds`.

## 7. R2-05: remote identity

Identical content is not identical identity. Phase 1 therefore has **no content-hash uniqueness**.

* `task_events.event_id` is the internal identity and is unique.
* `remote_hint` is a non-unique hint kept for the Phase 4 algorithm.
* A message from a peer is unique on `(task_id, remote_peer, remote_message_id)`, when the peer sent
  one. Without one, nothing is deduplicated.
* Artifact appends always get a fresh event id, so repeated identical chunks are all kept.

Tests: `identical_appended_artifact_data_is_legitimate_and_is_never_deduplicated`,
`a_message_carries_its_own_identity_and_a_peers_message_id_is_scoped_to_the_peer`.

## 8. Thread and task

A thread may serve many tasks one after another, never two executing at once. The database enforces
it: partial unique index `tasks_one_working_per_thread` on `serving_thread WHERE state =
'TASK_STATE_WORKING'`. Interrupted tasks do not hold the thread. Closing a thread clears
`serving_thread` and records an event; it does not cancel the task. `cancel_task` and `reassign_task`
are the only ways to end or move one. Tests: `a_thread_serves_tasks_one_after_another_never_two_at_once`,
`the_database_itself_refuses_two_working_tasks_on_one_thread`,
`closing_a_thread_leaves_the_task_alive_and_unserved_and_only_cancel_ends_it`.

## 9. Wake, dispatch and recovery (review 3, P1-01 and P1-03)

### 9.1 The path

```
task event --(manager, one transaction)--> task_events row
           --(PolicyDecider)-------------> scheduler_actions row   (same transaction)
           --(scheduler::tick, claim+effect in one transaction)--> wake_dispatches row `created`
           --(tick: attempt committed, then AgentRuntime::start, then outcome committed)--> `started`
           --(runtime report or inspect)--> `completed`
```

`PolicyDecider` implements the default wake table of doc 05 section 10 and reads the role policy
(`notification.*`, `wake.<intent>`, `escalation.on_failed`, `routing.on_complete`). Whose policy speaks:
`notification.*` and `escalation.*` belong to the task's requester, `routing.on_complete` to the assignee's
role, `wake.<intent>` to the agent that would be woken. A new task or a released held task wakes its
assignee; progress (status WORKING, artifact, `info` messages) wakes nobody unless the requester sets
`wake.progress: wake`; a completion wakes the requester once; a failure wakes the requester and also tells a
person when the failure was the system's (`stalled`, `recovery_budget`, `root_budget`, `deadline`,
`wait_expired`), when nobody is left to hear of it, or when the requester's role says `person`.

### 9.2 Aggregation of overlapping reasons

Every `Wake` for one agent on one task is one effect (`wake:{task}:{agent}`), whatever the reason.
While that wake is `pending`, a further reason joins it: the reason is appended to its `reasons` list and its
validity becomes the longer-lived of the two (a merged wake that includes a completion notice survives the end
of the task). Once the action is claimed or done it absorbs nothing: the agent may not have seen the new
event, so a new wake is made. A wake for a different agent (the requester's notice versus the assignee's
input) is a different effect and is never merged. The runtime receives the reason list, not raw history.

### 9.3 Five separate facts (F1)

| Step | Recorded as | What it proves | After a crash |
|---|---|---|---|
| Run creation | `wake_dispatches.status = created`, in the action's own transaction | nothing about a provider | dispatch as usual |
| Dispatch attempt | `attempted`, committed **before** `AgentRuntime::start` | a call may or may not have happened | after a grace period ask the runtime by dispatch id: `NotFound` is authoritative and the dispatch goes back to `created` (safe retry, backoff, attempt budget); `Running` or `Finished` adopts the run; `Unknown` is treated as unknown |
| Confirmed provider start | `started`, with the runtime's reference | the runtime said it started | looked up at most once a minute; never started again |
| Unknown outcome | `unknown` | the runtime answered `Indeterminate` to `start`, cannot answer `inspect`, or lost a run it had confirmed | **never retried**; one `Escalate` (`dispatch_outcome_unknown`) |
| Confirmed completion | `completed` with `outcome` ok or failed | the runtime said it ended | nothing |

`start` is idempotent on the runtime side by the dispatch id (a stable hash of the action id); `inspect` is
authoritative for "never seen". Exactly-once provider execution is not claimed and not needed: a provider that
is asked twice by the same id is asked once. Failures that are certain are handled certainly:
`Unavailable` retries with backoff within five attempts and then fails and escalates (`dispatch_exhausted`);
`Rejected` fails at once and escalates (`dispatch_rejected`). A dispatch whose task ended before the attempt, when
its wake was only for a running assignee, is `cancelled`; so is one whose mechanism epoch moved (fenced).

The older path through the `runs` table (`requeue_wakes_of_failed_runs`) now reads the status the run had when
`reconcile_orphan_provider_runs` failed it: `queued` goes back to pending; `running` (or missing history) becomes
`unknown` and escalates. Phase 2 maps a dispatch to a run row with this rule.

### 9.4 Batching and cost

`tick` runs a batch of claims and effects in one transaction (every executor only writes to the database), records
a batch of attempts in one commit, calls the runtime between commits, and records the answers in one. Measured on
this machine (doc 11 section 12) the drain cost fell from about 35 ms to about 1.5 ms per wake; ingest cost is the
disk's fsync, the same as any other Core write.

## 10. Escalation (P1-02)

`Escalate` records an `escalations` row in its own transaction; `tick` then hands it to an `EscalationSink`
(Phase 2: the human inbox; the sink must be idempotent by `escalation_id`). Delivery is at least once:
`queued` to `delivering` (committed before the call) to `delivered`, with `delivering` returned to `queued` at
start. Escalation is bounded in four ways: one escalation per (task, reason, source) for all time; a sink
failure is retried six times with backoff and then the row is `undeliverable` and stays visible, with no
further escalation; an `Escalate` action that itself fails does not escalate; `unknown` and `failed` actions
and dispatches escalate once each. Verified after exhausted stall recovery, exhausted action retries, expired
waits with `on_deadline: escalate`, and unrecoverable task failure.

## 11. Local agent resolution and deferred boundaries (P1-04, P1-05)

`resolver::resolve_agent` joins the existing `agents`, `roles` and `profiles`: logical id, role and its version,
the runtime (`provider_id`, from the agent's own profile or else the role's default) and the `Local` endpoint.
`LocalEndpoint::resolve_agent` exposes it. `can_delegate` is closed unless a role opens it and a deny wins;
`can_message` defaults to the other party of the task, an allow-list is exclusive and a deny beats it, roles and
agent ids both match; `LocalEndpoint::send_message` enforces it for registered senders (an unregistered source
is not an agent; Phase 2 authenticates the caller). `recovery_limits_for` lowers the stall limits from the role.
No registry column was added.

Policy features that nothing acts on are **rejected at publish, by name**: `synchronization.default` other than
`immediate`, `synchronization.priority_events`, `wake.debounce_ms`, `human_wait: no_expiry`, every `execution`
limit except `max_stall_resumes`, `max_recovery_total` and `root_budget`, `delegation.max_delegation_depth`,
`routing.*` other than `on_complete` with an `assigneeAgent`, and unknown notification, escalation and
routing values. Unknown keys elsewhere are still kept with a warning.

What works without groups and dependencies: `StartHeldTask` releases a task that was created with an explicit
`hold_reason` (and wakes its assignee); nothing in policy creates a hold until Phase 3 adds dependencies.
`CreateRoutedTask` makes one next-stage task when the assignee's role has `routing.on_complete`, at most once per
source task and rule (unique index), inheriting context, root, workflow and owner, with depth + 1 and the
workflow owner as requester. No fan-in, no `all`/`any` synchronization, no group table.

## 12. Performance after the Wake and Escalate paths

Same script and machine as section 2, release build with the executors and tables (first run excluded, 7 runs):
see `baseline-2026-12.md`. The active path (`cargo test --release active_path -- --ignored --nocapture`, fake
runtime and sink, 200 tasks, 7 events each, then drain): 11 ms per event (one fsync), 1.5 ms per drained wake,
15 ms for an idle pass over 200 live runs, 1.5 MiB of database for 200 tasks.

## 13. Scope decisions and deviations (stated, not hidden)

* **Deferred, accepted by review 3:** HTTP surface and legacy notices (Phase 2); task groups, advanced
  dependencies and T7 (Phase 3); remote Agent Card storage and remote registry fields (Phase 4); real provider
  and plugin integration tests (Phase 2).
* **No worker starts by itself.** `scheduler::tick` is a function. Nothing calls it in this build, so Core's
  behaviour is unchanged until Phase 2 drives it from a task on the existing runtime. Opening the database
  and `recover_at_startup` execute nothing.
* `cargo clippy` is not installed in the toolchain used here (`rustup` reports the component missing); the lint
  gate was not run and must be run when the toolchain has it.
* **Contract suite flakiness at full parallelism.** `core/tests/contract.rs` passes 99/99 when run with
  `--test-threads=4` (4 of 4 runs) and in isolation, but at the default thread count it failed one test in
  about half of the runs this week, a different test each time (`a_turn_carries_stored_images...`,
  `migration_import_is_idempotent...`, `parallel_acp_runs_isolate_pipes...`; each waits on a synthetic provider
  process and none touches A2A). Two full runs on this branch's first commit passed 99/99. It was **not**
  proven to pre-date this branch: a comparison build of `76562534` in a second worktree failed two
  location-dependent tests every run, so it says nothing. Treat as a load-sensitive test-harness issue
  to be confirmed on `next` with the same command before relying on the default-parallelism result.
