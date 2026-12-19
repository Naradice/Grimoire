# 03 - Gap Analysis

Status: Phase 0 draft, 2026-12-18. Existing concepts are not forced onto A2A; where there is no
counterpart the row says so and the concept stays Grimoire's own.

| Existing concept | A2A 1.0 concept | Gap | Migration strategy |
|---|---|---|---|
| Child thread (`start_thread`, `threads.parent_thread_id`) | `Task` (work unit) in a `contextId` | A thread is a conversation and execution context, a Task is a delegated unit of work. Today a child thread *is* the work and its turn end *is* completion. No task id, no state, no result artifact | New `tasks` table. A task is *served by* a thread; the thread is not the task. `contextId` = a delegation context owned by Core. See ADR-005 |
| Child turn end | `TaskStatusUpdateEvent` to a terminal state | Turn end carries no completion meaning, yet it is used as such | Completion becomes an explicit call (`complete_task` tool or Runtime Interface). Turn end only changes the agent run state. Scenario H |
| Parent notification (`notifyParentOfFinishedChild`) | Status update / `Message` delivered to the requester | Notice is a pasted transcript quote, in memory, per tab. A2A carries a typed status + message + artifacts | Scheduler wake-up builds a compact context (task id, state, summary, artifact refs). Old function retired after the parity gate |
| `send_to_thread` | `SendMessage` with an existing `taskId` | Same idea; today refused when the child is `working` | Maps to a message on the task. The "working" refusal becomes a queued message under the task's `INPUT`/wake rules |
| `close_thread` | `CancelTask` is a different operation | Closing the UI thread is not cancelling work (plan 3.5). The first draft proposed folding the two together; the review (P1-02) rejected that | **`close_thread` keeps today's behaviour** (closes the thread, closes run questions as today, pending human input unchanged). A new explicit `cancel_task` tool cancels work. If a thread serving a non-terminal task is closed, the task is **not** cancelled: it becomes *unserved* (`serving_thread` cleared, event `serving_thread_closed`), the requester is notified per policy and may `reassign_task` or `cancel_task`; an unserved task needs a wait condition or is handled by the bounded stalled-task rule (doc 05 section 4) |
| Role note frontmatter `spawn`, `spawn_budget`, `spawn_max_usage` | No counterpart (delegation limits are not in A2A) | None to bridge; this is Grimoire policy | Keep as the Delegation and Budget part of Role Policy. New keys are added beside them (doc 06) |
| Role note | Agent Card + internal policy | A card has public fields; a role note holds prompt, tools, paths | Generate the card from an explicit public subset; never from the whole note (ADR-007) |
| Core `agents` table (dormant/active/archived) | Agent identity, card | Core agents are local entities; no card, no remote kind | Reuse as the local Agent Registry entry; add a `kind` (local/remote) and card fields |
| Inbox (`local_inbox`, wordstation) | `TASK_STATE_INPUT_REQUIRED` + a message asking for input | Inbox is a human channel; A2A input-required may be answered by an agent or a human | Task in `INPUT_REQUIRED` references an inbox item when the policy routes to a person. Single owner of the answer state (doc 05 section 6) |
| `durable_events` | Stream events | Pruned, thread/run keyed, no event id for dedup, no task key | Keep as the client feed. Add `task_events` as the authoritative history |
| `provider_sessions`, `background_tasks` | none | A2A has no execution/process notion | Stays Grimoire-owned. "Background task" here is a process task, **not** an A2A Task. Names must not be mixed (use "process task" in new docs) |
| Run status (queued/running/completed/failed/cancelled) | Task state | A run is one turn; its `completed` is not Task `COMPLETED` | Keep run status as is. Note spelling: runs use `cancelled`, A2A `canceled`; no rename, convert at the boundary |
| `ask_human` | none | Human interaction is outside A2A | Keep |
| `MAX_CHILDREN`, `MAX_DEPTH` (Core prototype), role `max` | none | Budgets are not in A2A | Become default Execution Budget values |
| (none) | `Artifact` | Children report only via last reply text | Task result = artifact(s). For compatibility the summary text is also an artifact part |
| (none) | `AgentCard` discovery, security schemes | No remote agents today | Phases 4 and 5 |
| `send_to_thread` general messages (question, answer, info, revision) | `Message` with `taskId`; no intent field in A2A | Today only a follow-up from parent to child | Ordinary A2A messages with intent in `metadata["grimoire.intent"]`; same protocol, policy decides wake (doc 06 section 8) |
| (none) | `contextId` | No grouping of related work | Core-assigned, opaque |
| (none in A2A) | Scheduler, wake-up, sync (`all`/`any`), task dependency, task group | Not in A2A | Grimoire extension; kept off the wire except as `metadata` where useful |

## Concepts that stay Grimoire-only

Provider sessions and process tasks, job objects and process ownership, run snapshots and profiles,
session leases, project isolation, the wordstation inbox, spawn policy and budgets, the scheduler, task
groups, wake-up policy. None of these is described as A2A anywhere in Grimoire.
