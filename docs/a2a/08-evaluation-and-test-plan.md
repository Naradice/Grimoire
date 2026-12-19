# 08 - Evaluation and Test Plan

> **Superseded in part by [11-phase1-decisions.md](11-phase1-decisions.md)** (second review R2-01 to R2-05): action validity is per purpose, not all-abandoned at terminal; the remote event key is a non-unique hint, not a UNIQUE content hash; groups, dependencies and T7 move to Phase 3. Where they differ, document 11 governs.


Status: revision 2 (review of `53cddc64`). Rewritten for P2-04 and the required acceptance tests.

## 1. Baseline first

No RSS, latency or token baseline for Core exists in the repository (`core/README.md` records handle counts
only). Phase 1 step 1 records one on commit `76562534` **before any change**; all limits below are
relative to it. Absolute numbers in this document are proposals to be confirmed against the baseline and
are marked *(proposed)*.

## 2. Reproducible baseline scenarios

All use the synthetic provider of Core (the `/fixtures` path and its fault injection), a fixed seed, a
fresh database, a release build, the same machine; each is run **10 times**, first run discarded (cold),
and median and p95 are reported with machine description and commit.

| Id | Scenario | Purpose |
|---|---|---|
| S0 | start Core with an empty DB, then with a DB holding 10 000 events | start time, idle RSS |
| S1 | 1 parent, 1 child, 10 progress updates, 1 completion (acceptance A) | wakes, tokens, latency |
| S2 | 1 parent, 3 children, `all` (acceptance B) | group wake count |
| S3 | 3-stage waterfall (acceptance C) | routing latency |
| S4 | developer/QA, 5 rounds (acceptance D, I) | message wake counts |
| S5 | 20 idle threads for 60 s | idle RSS under load shape |
| S6 | 1 000 events at 200 events/s into 4 active tasks | event throughput, peak RSS |

For the legacy numbers S1-S4 are run with the flag `off` (today's mechanism) and, where a notice exists, the
plugin-side count is read from a counter added in the shadow harness; for the new mechanism with `on`.

## 3. Metrics and how each is measured

| Metric | Method | Unit |
|---|---|---|
| Agent-to-agent latency | task submit -> assignee run row `queued`, from event timestamps | ms (p50, p95) |
| Idle RSS | `Get-Process` working set after 60 s idle | MiB |
| Peak RSS | max working set sampled every 100 ms during S6 | MiB |
| Start time | process start -> `GET /snapshot` ok (S0) | ms |
| Event handling time | commit time of the event transaction incl. actions | ms |
| Parent/agent wakes | count of runs with `spawn_source` of a parent wake per scenario | count |
| **Input tokens** | **provider-reported input tokens** for the woken run (Core's `provider_usage` / the provider result); where a provider does not report them, a documented tokenizer estimate is used and the row is labelled *estimated* | tokens |
| **Context bytes** | size of the compact context text handed to the wake | bytes (reported separately, never as tokens) |
| Task completion time | submit -> terminal | ms |
| Storage growth | DB bytes delta per task with 10 progress events, before and after compaction | bytes |

Tokens and bytes are separate columns and are never converted into each other in reports.

## 4. Mandatory regression limits vs aspirational targets

**Mandatory (a failing limit blocks the phase exit):**

| Limit | Value *(proposed)* |
|---|---|
| Idle RSS vs baseline | no more than +10 % |
| Peak RSS (S6) vs baseline | no more than +15 % |
| Start time (S0, 10 000 events) vs baseline | no more than +100 ms |
| S1 wakes | exactly 1 for the managed mechanism |
| S2 wakes | exactly 1 |
| Lost completed results across a restart | 0 |
| Duplicate wakes or duplicate routed tasks in any crash test | 0 |
| Task completion time (S1-S3, synthetic work) vs legacy | no more than +10 % |

**Aspirational (reported, not blocking):** local agent-to-agent latency p95 < 20 ms; event handling p95
< 5 ms; input tokens to the parent in S1 <= 25 % of the legacy notice; storage < 8 KB per task.

**Why these numbers.** Grimoire's workload is one person with at most about ten live threads and at most
4 children per parent (`GLOBAL_MAX_CHILDREN = 4`, depth 2). Agent-reported status events come from tool
calls by models: single digits per second in aggregate, tens at a burst. Streamed model output does **not**
become task events. S6 at 200 events/s is therefore about 20 times the expected sustained rate and tests
headroom, not a target to optimise for. Latency is dominated by provider start and model time (seconds), so
a 20 ms local hop is aspirational and a regression of tens of ms would still be invisible; hence RSS, start
time and wake count (which change cost and context) are the mandatory limits.

## 5. Required acceptance tests (review list)

Crash injection: Core exposes test-only crash points, named below, compiled under `cfg(test)` or a
test feature; a "crash" aborts the open transaction and drops the connection, then the database is reopened
and recovery runs, as a real kill would leave it. Time is injected (no sleeping).

| Id | Test | Setup and injection | Expected |
|---|---|---|---|
| T1 | Crash after a scheduler decision, before action execution | event commits with a `Wake`; crash at `before_action_execute`; reopen | exactly one `pending` then `done` action; exactly one run for the action id |
| T2 | Crash after action execution, before completion is recorded | crash at `after_effect_before_done` (effect and done are one transaction, so the point is split into the two possible outcomes) (a) crash before the transaction commits; (b) crash after it | (a) no run, action re-run once; (b) one run, action `done`, not re-run; never two runs |
| T3 | Duplicate routed-task creation prevented | replay the same completion event and replay the action after a crash; also two parallel claims | one routed task with the derived id; second attempt a no-op; `(routed_from_task_id, routing_rule_id)` unique |
| T4 | Closing a thread without cancelling its task | managed task served by thread X with an open inbox item; `close_thread` X | task still non-terminal and `unserved`; `serving_thread_closed` recorded; inbox item behaviour identical to today's `close_thread`; requester woken per policy; later `cancel_task` ends it |
| T5 | Rollback with active and waiting tasks | one working, one `INPUT_REQUIRED` with inbox item, one in a group at 2/3; lower flag; then emergency `handoff_to_legacy`; crash during hand-off and restart | lowering the flag changes nothing for existing units; hand-off abandons actions in one transaction, makes **one** summary notice per parent, tasks not cancelled, inbox item still answerable, group closed `abandoned_by_handoff`; restart resumes; zero duplicate notices |
| T6 | Restart with persistent wait conditions | register each wait kind, one past its deadline, one satisfiable while down; restart | satisfied waits produce one `Wake`; expired wait runs `on_deadline`; timers rebuilt; no wait fires twice |
| T7 | Task-group membership finalization | `open` group with 2 members both completed, owner adds a 3rd, then seals; also `open_deadline` expiry; also add after seal | no wake before seal; after seal evaluated; addition after seal refused; satisfaction wakes once |
| T8 | Policy conflicts and security enforcement | table of layer combinations: intersection, union, min, empty vs missing, invalid document, role edited during an active task, target forbidden by security | each field per doc 06 section 3; invalid publication rejected with previous version in force; a task's snapshot keeps defaults; a constraint tightened mid-task applies at the next action; forbidden target dropped and escalated, `person` never blocked |
| T9 | Workflow-owner notification after multiple routing stages | 4-stage waterfall, intermediate failures absent; also one stage fails | PM woken 0 times between stages, once at the end (`workflow_owner`); on a failure the escalation target is woken; `requester` of each routed task is the owner |
| T10 | Bidirectional messaging without unnecessary requester wakes | Developer and QA exchange 5 questions/answers/info inside one task under PM's root | PM woken 0 times by the exchange and once at the end; each question wakes its recipient once; answers satisfy waits; `info` does not wake; revision request on a completed task is refused and becomes a new task |

Supporting tests that stay in the plan: transition table exhaustive; dedup by `event_id` and by
`dedup_key`; remote-state-unknown never resubmits (ADR-013/016); stalled-task budget; dependency cycle
rejection; infinite delegation; durable-action retry exhaustion creates an escalation.

## 6. Test layers

Rust unit (transition table, `decide` as a pure function with table-driven cases for the four styles and
mixed, policy resolution), Rust integration in the style of `core/tests/contract.rs` (T1-T10), plugin
unit/integration (compatibility adapters, double-notice guard, `legacy_turn_end_completes`), interop in
Phases 4-5 against the official `a2a-rs` and one independent implementation *(to be named at Phase 4)*, and
the full local gate of AGENTS.md before pushing.

## 7. Scenario to phase map

A, B, E, G, H, I and T1-T10 are written in Phase 1 (storage-level) and extended to the scheduler in Phases 2-3;
C, D in Phase 3; F in Phase 4.

## Phase 1 test inventory (added after review 3)

Core-only: no Obsidian, no provider, no network, no HTTP. `core/src/a2a/tests.rs` (storage, state, outbox,
waits, policy, R2-01 to R2-05, T1, T2, T3, T6, T8) and `core/src/a2a/tests_phase1.rs` (below). The fakes are
`FakeRuntime` (keeps its own state outside the database, scripted failures: unavailable, reject, lost call,
started-then-lost, blind `inspect`) and `FakeSink` (idempotent by id, modes accept / transient / permanent).

| Area | Tests |
|---|---|
| P1-01 Wake end to end | ten progress events, zero parent wakes, one completion one wake; completion reported in three forms; question twice; overlapping reasons while pending and not into a running wake; merged wake keeps a notice alive; pending wakes across two restarts; satisfied wait resumes the agent; held task and release; routing once |
| P1-03 dispatch | crash before attempt; crash after attempt record, before call (grace, `NotFound`, retry); crash after provider start, before record (adopt, no second start, completion); runtime lost a confirmed run; indeterminate start (lost / sent); blind runtime; unavailable with backoff and exhaustion; rejected; obsolete versus surviving wakes; fencing; unregistered agent |
| P1-02 escalation | exhausted stall recovery; exhausted action retries; expired wait; failure with / without requester or request; undeliverable sink (permanent and transient) with no loop; crash while delivering; unsupported destination |
| P1-04 resolution | role, runtime, endpoint, profile precedence; delegation closed by default; messaging default, allow-list, deny; endpoint enforcement; recovery limits lowered not raised |
| P1-05 boundaries | twelve unsupported policy documents rejected by name and whole; supported document accepted; no hold or routed task is made implicitly; no group, dependency or legacy-notice table; module inert until `tick` |

Active-path timing (`active_path_timing`, ignored by default) and the baseline script are the performance record.

## Phase 1 review 4 additions

Regression tests (core/src/a2a/tests_phase1.rs): rollback-safe feed; task keeps its bound policy version while a new
task gets the new one; tightened constraint reaches a running task and a loosened one does not widen it; wake and
routing refused when the permission was withdrawn between decision and execution; stale start answer, completion
racing inspection, cancellation and hand-off between preparation and call, repeated ticks; every endpoint operation
checks the caller.
