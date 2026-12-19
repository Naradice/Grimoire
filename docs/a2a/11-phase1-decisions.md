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
* Clippy: see section 15.
* The contract suite note that stood here is superseded by section 15.

## 14. Review 4 corrections (R3-01 to R3-05)

Correctness fixes only. No provider, plugin, HTTP surface or other Phase 2 feature was added.

### 14.1 R3-01 task-bound policy snapshots (ADR-009)

* `task_policy_bindings(task_id, agent_id, role_id, role_version, bound_ms)`: when a party (requester, assignee,
  workflow owner) joins a task, it is bound to the role version in force at that moment (`0` when the role has
  no policy). A reassignment binds the new assignee at that time; the others keep theirs. Policy snapshots are
  immutable, so a binding is a stable reference.
* `resolver::policy_for_task` resolves for a party on a task as three layers: Core's security layer, the
  **bound snapshot** (supplies the defaults: notification, escalation, routing, wake), and the role's **current
  constraints** (delegation and communication lists, limits; no defaults). Constraints combine as always
  (allow-lists intersect, deny-lists unite, limits take the minimum). So a tightening reaches running tasks, a
  loosening never widens a task beyond what it was bound to, and a new policy version changes only the defaults
  of tasks made after it. A party that is not bound to the task gets its role's current policy.
* The decider uses `policy_for_task` for every decision; `can_message` uses it when a task is given.
* Project-level and task-level policy storage remain deferred.

### 14.2 R3-02 authorization boundary

* `authz::Caller` is `System` (Core's own code), `Human` (authenticated by the surface a person uses) or
  `Agent(id)` (authenticated by the transport as holding that agent's session). It is a value handed to the
  endpoint by whatever authenticated the caller; it is never parsed from a request, and a `source` string on an
  event is a label, not an identity. An agent that is not registered, or is archived, is refused everywhere.
* Every `AgentEndpoint` operation takes a `Caller`. Matrix (`Human` and `System` are trusted except that a person
  does not report a task's state):

  | Operation | Agent may |
  |---|---|
  | create or delegate a task | only as itself, only to a role its policy lets it delegate to (closed by default) |
  | message | only inside a task it is party to, and only to a party its policy lets it message |
  | report status, register a wait | only the assignee |
  | cancel | the requester or workflow owner |
  | reassign | the requester or workflow owner, and to a role it may delegate to |
  | get a task or its artifacts | a party, or a party of the task's root |
  | list tasks | the same set, applied inside the query; a caller cannot widen its own scope |
  | subscribe | not at all until events are filtered per agent (Phase 2) |

* `LocalEndpoint` must be reached only from Core's own code or from a transport that authenticates and builds
  the `Caller` itself. Full HTTP authentication remains Phase 2 and is a precondition for exposing any route.

### 14.3 R3-03 execution-time constraints

* A Wake executes under the policy as it stands: reasons that came from a message by a registered agent whose
  communication with the recipient is no longer permitted are dropped; a wake with nothing left is refused with a
  permanent failure and escalated. Core-originated reasons (timers, notices, recovery) are not communication.
* The same check, and a re-check of the task's state, ownership epoch and mechanism, runs again immediately
  before the runtime call (`dispatch::confirm_before_call`).
* A routing action requires its target to be a registered, non-archived agent whose role the finishing stage may
  still delegate to; otherwise it fails permanently and escalates.

### 14.4 R3-04 dispatch concurrency

* Every dispatch state change is conditional on `(status, attempts)` as read: a runtime answer, an inspection
  result or a retry that arrives after the row moved on changes nothing and raises nothing (`record_start`
  returns whether it applied; `reconcile_one` reports `stale`).
* A transaction of its own between "attempted" and the runtime call (`confirm_before_call`) cancels a dispatch
  whose task ended, whose ownership moved, or whose permission was withdrawn.
* `AgentRuntime::inspect` contract: `NotFound` means the dispatch did not start and never will; a runtime that
  cannot establish that must answer `Unknown`, which Core treats as an unknown outcome (conservative, escalated).
  `start` is idempotent by dispatch id. A call made after the final check and before it reaches the runtime
  cannot be closed from Core's side; the idempotent id and the task's own state cover it, and the real runtime
  (Phase 2) must honour them.
* Tests with the fake runtime: stale start answer after a retry, completion racing inspection, cancellation and
  ownership hand-off between preparation and call, repeated ticks.

### 14.5 R3-05 rollback-safe feed

Each executor effect appends to its own event list; the list joins the transaction's feed only after the effect's
savepoint is released. A failed effect's events are neither in the database nor published. Test: an executor that
appends an event and fails (checked to fail without the change).

## 15. Contract-suite investigation and lint (review 4)

**Setup.** Base `76562534` (tip of `next`) and candidate `c89721e2` (this branch, before the docs commit), each in
its own git worktree of the same layout (`C:/tmp/a2a-base-wt`, `C:/tmp/a2a-cand-wt`, `core/` below the root), same
toolchain (stable 1.x, `x86_64-pc-windows-msvc`), same machine, separate `CARGO_TARGET_DIR`s, built with
`cargo test --release --test contract`. Five alternating runs of each tree in each mode:

```
cargo test --release --test contract                       # default parallelism
cargo test --release --test contract -- --test-threads=4
```

**Results (99 tests).**

| | base default | base `--test-threads=4` | candidate default | candidate `--test-threads=4` |
|---|---|---|---|---|
| runs with a failure beyond the two below | 1 of 5 | 0 of 5 | 3 of 5 | 0 of 5 |
| extra failures seen | `parallel_acp_runs_isolate_pipes_require_auth_and_never_leak_tokens` | none | `migration_import_is_idempotent_across_repeated_runs_and_requires_auth`, `parallel_acp_runs_isolate_pipes...`, `knowledge_notes_read_conditional_write_conflict_is_nondestructive_and_requires_auth` | none |

* **Two tests failed in every one of the 20 runs on both trees**, in this worktree layout:
  `an_operational_core_keeps_its_own_data_and_works_only_in_the_named_vault` and
  `real_acp_cli_registration_validates_env_and_isolated_work_dir`. Both panic at `tests/contract.rs` (153 and 2613)
  with `AddrParseError(Socket)`: the spawned Core's first stdout line is not the listening address. They pass in the
  repository's own folder. This is identical on base and candidate, so it is environmental and not attributable to
  A2A; its cause (something printed before the address in a second worktree) was not chased.
* **At default parallelism an extra, varying test failed** on both trees: base 1 of 5 runs, candidate 3 of 5. At
  `--test-threads=4` there were none in 5 of 5 runs on each tree, plus 4 of 4 earlier runs on this branch. Each of
  these tests starts real Core processes and waits on a synthetic provider with a fixed timeout. The failure
  therefore **pre-exists on `next` at default parallelism**: it is a load-sensitive harness problem, not a
  regression introduced by A2A. The sample is small, and the candidate's rate (3 of 5) is higher than the base's
  (1 of 5); this does not show that A2A adds none, only that the base also fails. The candidate opens a few more
  tables at startup, which cannot be excluded as a minor contributor to load.
* **The default-parallelism contract suite is not reported as passing.** It is unresolved. It is tracked separately
  from A2A; the suite is trusted at `--test-threads=4`, where it passed 99/99 in the repository's own folder.
* Core unit tests (`--bin grimoire-core`): 131 passed, 1 ignored (`active_path_timing`, run by hand).

**Clippy.** The component installed this time (`cargo clippy --release --all-targets`, clippy 0.1.100): no errors.
Warnings are style and dead code: collapsible `if`s, `let`-then-return, and items "never used" because nothing calls
the module until Phase 2 (`tick`, the runtime and sink traits, `LocalEndpoint`). Warnings in `profiles.rs` predate
A2A. They were not fixed in this review (outside its scope); the never-used warnings disappear when Phase 2 wires
the module in, and the style ones should be cleaned when the module is first used.

**Measurements after the fixes** (`active_path_timing`, release, quiet machine, two runs): idle tick pass 7.8 to
9.5 ms over 200 tasks; task creation 8.3 to 8.5 ms (11 ms before, so the extra binding rows cost nothing
measurable); 7.7 to 8.0 ms per event (~10 ms before); drain of 200 wakes 1.1 to 1.2 ms per wake; database 1.6 MiB
for 200 tasks. One earlier run taken while the contract comparison was still running read 43 ms per creation and is
discarded as a busy-machine reading. The idle process baseline is unchanged because nothing starts at launch.
