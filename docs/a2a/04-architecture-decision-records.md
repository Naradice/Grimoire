# 04 - Architecture Decision Records

> **Superseded in part by [11-phase1-decisions.md](11-phase1-decisions.md)** (second review R2-01 to R2-05): action validity is per purpose, not all-abandoned at terminal; the remote event key is a non-unique hint, not a UNIQUE content hash; groups, dependencies and T7 move to Phase 3. Where they differ, document 11 governs.


Status: revision 2 (after review of `53cddc64`). All ADRs are **Proposed** until a person approves Phase 0.
Changed in revision 2: ADR-005, 006, 008, 009, 010 modified; ADR-013 to ADR-018 new. Others unchanged.
Classification: **N** normative A2A, **G** Grimoire decision, **D** deferred interoperability question.

## ADR-001 - A2A protocol version (G, unchanged)

Target A2A **1.0**, proto pinned at tag `v1.0.1`, spec prose of 1.0.0. 0.3 is out of scope. Wire state
names are `TASK_STATE_*`. Revisit if a Phase 4 peer speaks only 0.3. The pin is recorded as a constant in
Core and in the Agent Card.

## ADR-002 - Internal data model (G, unchanged)

Core types mirror A2A 1.0 `Task`, `TaskStatus`, `Message`, `Part`, `Artifact` and the two update events,
ProtoJSON on the wire. Grimoire-only data lives in separate columns and tables; where a standard object has a
`metadata` map, Grimoire keys are namespaced `grimoire.*` and removed at the remote boundary.

## ADR-003 - Protocol and transport separation (G, unchanged)

Trait `AgentEndpoint` (`send_message`, `get_task`, `list_tasks`, `cancel_task`, `subscribe`).
`LocalEndpoint` calls the Task Manager directly; `RemoteEndpoint` later speaks A2A over HTTP+JSON/SSE, then
JSON-RPC. A `ProtocolAdapter` converts at the remote boundary only. gRPC is not planned.

## ADR-004 - Local transport (G, unchanged)

In-process call; a state change and its event(s) and actions are written in one SQLite transaction. No HTTP
between agents on one Core.

## ADR-005 - Task, run and thread relation (G, **modified**)

Three lifecycles, three owners, no implicit coupling:

| Object | Lifecycle owner | Ends when |
|---|---|---|
| Task | Task Manager (A2A states) | a terminal state is recorded by an explicit report, a cancel, a failure decision, or a policy decision |
| Run | Agent Runtime (existing `runs.status`) | one turn ends |
| Thread | existing thread/tab | the thread is closed or deleted |

`tasks(task_id, context_id, root_task_id, workflow_id, requester, assignee, serving_thread, state,
mechanism, policy_ref, ...)`. A task is served by at most one thread at a time (Phase 1: a thread serves at
most one **non-terminal** task at a time; revisit later). A thread outlives its tasks and a task outlives its
thread.

**Modified:** `close_thread` does **not** cancel a task. Closing a serving thread leaves the task
non-terminal and *unserved*; `cancel_task` is the only cancellation. Existing `close_thread` behaviour,
including its handling of pending human input, is unchanged (review P1-02, doc 03).

## ADR-006 - Event persistence (G, **modified**)

Table `task_events(event_id PK, task_id, seq, kind, payload_json, created_at_ms, source, dedup_key UNIQUE
NULL, remote_peer NULL, remote_message_id NULL, transport_meta_json NULL)` in the Core database, written in
the transaction that changes the task row (and enqueues scheduler actions, ADR-013). `durable_events` is only
the client feed (it is pruned by `events::prune`). Retention of task history: while the task is non-terminal
and 30 days after, then compacted to the terminal summary. **Modified:** identity of remote events is
separated from internal identity (ADR-016).

## ADR-007 - Agent identity and Agent Card (G, unchanged)

Logical `agent_id` separate from thread, provider session and endpoint. Local agents extend `agents`; remote
agents are `kind = remote` rows with card URL, cached card (ETag) and a credential *reference*. The card is
generated from an explicit public subset in the role note; nothing is published without a declaration.

## ADR-008 - Policy ownership between Core and the plugin (G, **modified, resolved**)

Resolved in Phase 0 (review P2-06). Findings that drive it: Core already has versioned `roles` and
`profiles`, `min_opt` most-restrictive resolution, global limits (`GLOBAL_MAX_CHILDREN`,
`GLOBAL_MAX_SPAWN_DEPTH`) and immutable `run_snapshots`; the plugin has the vault role note and the legacy
spawn check; Core runs while Obsidian is closed.

| Question | Decision |
|---|---|
| Authoring source | The vault role note (frontmatter). Unchanged for people |
| **Authoritative enforced source** | The **Core** `roles` row at its current accepted `version`, plus an immutable `policy_snapshots` row per accepted version. Core never reads the vault |
| Parsing | The plugin parses YAML to a JSON *policy document* (it already does for `spawn`) and runs a lint for user feedback. Parsing is not authoritative |
| Validation | **Core validates** the policy document against the schema in doc 06 section 3 on every publication. Invalid is rejected whole |
| Publication | `PUT /roles/{id}/policy` with `{document, source_hash, source_path}`. The plugin publishes at load, on role-note change, and before starting a thread. Same `source_hash` is a no-op (idempotent). Each accepted change increments `roles.version` and inserts a `policy_snapshots` row in one transaction |
| Obsidian closed | Core enforces the last accepted version. Edits made in the vault while the plugin is not running take effect at the next publication; the role's `last_published_at` is shown so staleness is visible |
| Invalid or missing policy | Fail closed for delegation and routing: the role has no valid policy -> `start_thread`/routing refused with reason `policy-invalid`. Ordinary chat in that role is unaffected. The previously accepted version stays in force when a new edit is rejected |
| Legacy frontmatter | `spawn`, `spawn_budget`, `spawn_max_usage` are translated by the plugin into `delegation.*` and `execution.*`. `roles.max_children` and `roles.max_spawn_depth` are the execution fields they already are |
| Recovery | Publication is one transaction; a crash leaves the previous version. Snapshots are immutable (trigger, like `run_snapshots`) |

The legacy (`mechanism = legacy`) path keeps using the plugin-side check. The plugin check becomes advisory
(early feedback) once a role is managed; Core's check is the one that binds.

## ADR-009 - Policy resolution (G, **modified**)

Replaced by the formal rules in doc 06 section 3: field-by-field semantics, missing vs empty, intersection of
allow lists, union of deny lists, minimum of limits, most-specific default, snapshotting of defaults per task,
and **live re-evaluation of security constraints at execution time**.

## ADR-010 - Scheduler responsibility (G, **modified**)

The Scheduler answers one question over committed state: which actions follow from this event? It **writes
actions to the durable outbox in the same transaction as the event** (ADR-013) and never executes side effects
inline. It never sets task state on behalf of an agent, except through explicit policy outcomes recorded as
events (stall failure, dependency cancellation, deadline expiry). It knows no provider. A wake creates a run
with `spawn_source = "task_event"`. Timers are rebuilt from `deadline_at` columns at start (ADR-015).

## ADR-011 - Provider compatibility (G, unchanged except cancel)

No provider adapter is rewritten. `start_thread`, `send_to_thread`, `close_thread` keep names, arguments and
refusals. **New tools:** `report_task`, `get_task`, `cancel_task`, `reassign_task`, `wait_for` (ADR-015),
`seal_group`. A role may set `legacy_turn_end_completes: true` to keep today's completion rule, visible in
the UI.

## ADR-012 - External A2A interoperability (G, unchanged)

Client first, server second. Remote content is untrusted data: quoted and labelled, never an instruction.
Credentials by reference. Exactly-once is not claimed; unknown remote state is read, never resubmitted.

## ADR-013 - Durable scheduler actions (G, **new**, review P1-01)

Policy evaluation is deterministic but its side effects are not; the outbox makes them durable.

**Table** `scheduler_actions(action_id PK, kind, task_id, group_id NULL, trigger_event_id, ordinal, target_json,
status, attempts, next_attempt_at, lease_until, last_error, created_at_ms, finished_at_ms, result_ref)`.

- **Identity.** `action_id = hash(trigger_event_id, ordinal, kind, target)`. The same decision replayed
  produces the same id, so `INSERT ... ON CONFLICT DO NOTHING` makes enqueueing idempotent.
- **Persistence.** The decision runs inside the transaction that persists the event and task change; actions
  are inserted in that transaction. Either event, task change and actions all exist, or none do.
- **Status.** `pending -> executing -> done`; `pending/executing -> failed` after `max_attempts`;
  `-> abandoned` (task terminal, rollback hand-off, policy now forbids); `-> unknown` (remote effect of
  uncertain outcome, never retried blindly).
- **Execution.** A worker claims `pending` rows whose `next_attempt_at` has passed with
  `UPDATE ... SET status='executing', lease_until=now+L`. Executors are idempotent by construction:

| Kind | Local effect | Idempotency |
|---|---|---|
| `Wake` | insert a run row (`queued`, `spawn_source = task_event`) and mark the action `done` **in one transaction** | run created with `operation_id = action_id` using the `workflow_operations` pattern; an existing run for the id means the effect already happened |
| `StartHeldTask` | compare-and-set: task `SUBMITTED` with `hold_reason` set -> released | replay finds it released, marks `done` |
| `CreateRoutedTask` | insert the task, its events and its wait/group rows, mark `done` in one transaction | `task_id = derive(action_id)`, plus a unique key `(routed_from_task_id, routing_rule_id)`: a second creation is a no-op, not a duplicate |
| `Escalate` | enqueue a `Wake` for the escalation target, or create an inbox item whose `external_id = action_id` | child action ids / inbox external id make it idempotent |

Because the local effect and `done` are one transaction, a **local action is applied exactly once at the
database level**. What is *not* transactional is starting the provider process for a created run; that
belongs to the existing run queue (its restart behaviour is verified in Phase 1 step 1, doc 02).

- **Retry.** Exponential backoff (`attempts` bound per kind, defaults in doc 05). A claim whose
  `lease_until` expired is re-run (safe because executors are idempotent). On `failed`, a `policy_decision`
  event is recorded and an `Escalate` to the person inbox is enqueued: failure is visible, not silent.
- **Remote effects.** For an action whose effect leaves this Core (a message to a remote agent), A2A offers
  no idempotent send (N: 3.3.1 says it MAY be idempotent, no behaviour defined). So: the message carries a
  Core-chosen `messageId` (= action id), and after an ambiguous failure the action becomes `unknown` and is
  **reconciled by reading** (`GetTask`, looking for that `messageId`), never resent blindly. **Exactly-once
  execution by an external agent is not claimed.**
- **Recovery.** At start: expired `executing` -> `pending`; `pending` run in order of `next_attempt_at`.
  Events persisted without actions can exist only for events recorded before this feature; they get a one-time
  re-evaluation.

Acceptance tests are T1-T3 in doc 08.

## ADR-014 - Per-task ownership of the communication mechanism (G, **new**, review P1-03)

Each delegated unit has exactly one owner of its notifications, chosen **when the task/child is created**
and kept for its life: `mechanism` in `{legacy, shadow, managed}`. The global flag
`core.a2a.tasks = off|shadow|on` only selects the mechanism for **units created afterwards**. Details,
rollback and restart behaviour: doc 07.

## ADR-015 - Persistent wait conditions (G, **new**, review P1-04)

A `WORKING` task with no active run is valid only while it has at least one **active registered wait** with a
deadline, or while it is inside the bounded stalled-task recovery. "A message might arrive" is not a wait.
Table `task_waits` and rules: doc 05 section 4.

## ADR-016 - Identities, remote events and deduplication (G, **new**, review P2-05)

Four identities are kept apart, and nothing in Phase 1 assumes a peer supplies Grimoire-compatible ids.

| Identity | Made by | Meaning | Storage |
|---|---|---|---|
| `event_id` | Core, always | internal history record; the key for local duplicate prevention | `task_events.event_id` |
| remote task id | the peer (`Task.id`, N: server MUST generate it) | opaque; unique only per (peer, tenant) | `tasks.remote_peer`, `tasks.remote_task_id` |
| remote message id | the message creator (`messageId`); for messages **we** send it is ours (= action id), for peer messages it is peer-chosen | scoped by (peer, task) so peers cannot collide with each other | `task_events.remote_message_id` |
| transport info | the transport | binding, stream or webhook delivery, request id, receive time; **never an identity** | `transport_meta_json` |

Facts (N): streamed A2A events carry **no event id and no sequence number**; order is guaranteed only within
one stream; push may duplicate and its order is unspecified; the first event of `SubscribeToTask` is a Task
snapshot; send idempotency by `messageId` is optional on the peer.

Approach (architecture only; the transport is built in Phase 4):

1. **Dedup key** for a remote event: hash of (peer, remote task id, kind, canonical content): for status
   `state + status.timestamp + status.message.messageId`, for artifact `artifactId + append/lastChunk + content
   hash`, for message `messageId`. Stored in `task_events.dedup_key UNIQUE`. A duplicate is dropped; this is
   best-effort and is not an exactly-once claim.
2. **Ordering** is by Core arrival order (`seq` per task) validated by state rules; a status that would
   regress a terminal task is stored as `rejected_transition`, not applied.
3. **Reconciliation:** after reconnect, restart, a gap or a timeout, read the authoritative remote state
   (`GetTask`, or the first snapshot of `SubscribeToTask`) and record a `remote_snapshot` event; apply it
   through the same transition rules. Never resubmit work because state is unknown.
4. Phase 1 reserves the nullable columns above and implements only the internal identity and local dedup.

## ADR-017 - Workflow ownership and routing inheritance (G, **new**, review P2-02)

Five distinct roles per task: `requester` (who delegated it), `root_task_id` (first task of the tree),
`workflow_owner` (who gets the final outcome; defaults to the root's requester), `assignee`, and the
resolved `notification_targets`. Notification targets are symbolic (`requester`, `workflow_owner`,
`root_requester`, `previous_assignee`, `agent:<id>`, `person`); the ambiguous `notify_requester` is retired.
Inheritance rules for routed tasks: doc 06 section 6.

## ADR-018 - General agent messaging (G, **new**, review P2-03)

No second protocol. Ordinary communication is an A2A `Message` on an existing task (`taskId` required).
Intent is a Grimoire hint in `metadata["grimoire.intent"]` (`question`, `answer`, `info`, `revision_request`,
`stand_by`, `artifact_ref`); A2A itself has no intent field, so this is a Grimoire extension that peers may ignore. Wake
rules are policy decisions in the same Scheduler (doc 06 section 8). A revision to a **terminal** task is a new
task with `referenceTaskIds` (N: terminal tasks refuse messages, `UnsupportedOperationError`).

## Library comparison: `a2a-lf` vs minimal own implementation (unchanged)

| Criterion | `a2a-lf` (official, `a2aproject/a2a-rs`) | Own minimal types |
|---|---|---|
| Conformance | Targets v1 | Only what we implement |
| Maintenance | 396 commits, 58 open issues (version/date unconfirmed) | Ours |
| Dependencies | client, server, tonic gRPC, slimrpc crates in the workspace; footprint **not measured** | Core's current deps suffice |
| Licence | Apache-2.0 | n/a |
| Fit for internal transport | types usable; server/client assume a network transport | native |

Recommendation: own minimal types in Phase 1; time-boxed spike on `a2a-lf` at the start of Phase 4
(`cargo tree`, binary size, RSS, interop of its server against our adapter).
