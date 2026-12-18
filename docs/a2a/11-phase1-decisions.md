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

## 9. Scope decisions and deviations (stated, not hidden)

* **Deferred, with invariants kept in docs:** task groups and dependencies (and test T7, group
  sealing) move to Phase 3; the `legacy_notices` table to Phase 2.
* **No HTTP surface in Phase 1.** The roadmap listed `POST /tasks` etc. gated by `GRIMOIRE_CORE_A2A`.
  The module is an in-process library (`AgentEndpoint` / `LocalEndpoint`) exercised by tests, with
  startup recovery wired in. The HTTP layer is the first Phase 2 step because nothing calls it until
  the plugin does; adding routes now would only add attack surface. This is a deviation from
  document 09 and is for the reviewer to accept or reverse.
* **No executor for Wake or Escalate yet.** Only `StartHeldTask` and `CreateRoutedTask` have
  executors; the others refuse with a permanent error in this build. No worker loop is started, so
  Core's behaviour with Phase 1 is unchanged: no task rows exist unless something creates them.
* The agent registry `kind` / `card_json` columns are not added; they have no reader until Phase 2.
* `cargo clippy` is not installed in the toolchain used here; the lint gate was not run.
