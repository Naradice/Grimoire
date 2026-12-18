# 07 - Migration Plan

Status: Phase 0 draft, 2026-12-18.

## Principles

- Additive first: new tables and a new module; nothing existing is renamed or dropped before parity.
- The unit of rollback is a **feature flag**, not a data migration.
- No double notification: one mechanism owns "tell the parent" per thread at a time.
- No legacy storage migration beyond what a release asks for (AGENTS.md); old sessions stay readable.

## Flag

`core.a2a.tasks` (Core setting, default **off** until the Phase 2 parity gate), with the two relevant
values per run mode:

| Value | Behaviour |
|---|---|
| `off` | Today's behaviour exactly: plugin `notifyParentOfFinishedChild`, no task rows |
| `shadow` | Tasks and events are **recorded** for every child thread, plugin notifications still decide. Used to compare (doc 08) with no behavioural change |
| `on` | Core scheduler decides wake-ups; the plugin notification functions are bypassed for the threads that have a task |

Rollback = set the flag back. Task tables stay (harmless), nothing to reverse.

## Compatibility

| Item | Plan |
|---|---|
| `start_thread`, `send_to_thread`, `close_thread`, `list_thread_models` | Same names, arguments, refusal reasons. Implemented over `create_task` / `send_message` / `cancel_task`. `start_thread` returns the thread id as today **and** a task id |
| Role notes | Unchanged files. `spawn`, `spawn_budget`, `spawn_max_usage` still honoured. New keys optional |
| Explicit completion | Under `on`, a child must call `report_task(COMPLETED)`. For old roles that do not know this tool, the system prompt addendum for children explains it; an escape hatch `legacy_turn_end_completes: true` in the role keeps today's behaviour per role, visible in the UI as such |
| Conversation history | Untouched; tasks are new rows referencing thread ids. No backfill |
| Existing parent-child links (`parent_thread_id`) | Stay; a task is created lazily the next time a legacy child receives work |
| Inbox / wordstation | Unchanged; the task links by `inbox_ref` (doc 05 section 6) |
| `durable_events` | Unchanged; `task_event` type added |
| Session meta files (`.grimoire/sessions/*.meta.json`) and `.grimoire/control/**` | Not modified |

Behaviour changes that users will notice (to be listed in `CHANGELOG.md`): a child's turn ending no longer
wakes the parent by itself under `on`; `close_thread` cancels an unfinished task; progress shows in the UI
without a parent turn.

## Phases of the cut-over

| Step | Where | State |
|---|---|---|
| 1 | Core: task tables, Task Manager, local endpoint, events (Phase 1) | no user-visible change |
| 2 | Core: `shadow`; plugin sends task-relevant facts through a thin client | recording only |
| 3 | Move spawn policy evaluation into Core against a plugin-published snapshot (ADR-008) | still `shadow` |
| 4 | Parity gate (below), then `on` for new threads, default off for old roles with the legacy flag | coexistence |
| 5 | Remove `notifyParentOfFinishedChild`/`notifyAfterTurnEnded` and their maps, after one release at `on` default | retire |

**Coexistence period**: at least one tagged `next/` state with `shadow` and one with `on`, each recorded
as an annotated tag (AGENTS.md).

**Double-notice guard**: under `on`, the plugin functions check the thread's task flag and return early;
the check is the first line of both functions and is covered by a test.

**Parity gate to leave `shadow`** (all required): scenario A and H pass in the harness; for 20 recorded
parent/child sessions the number of parent wakes is not higher than today's and no completed result
reached the parent less often; no lost notice across a Core restart; idle RSS and startup within the
budgets in doc 08.

**Retirement condition for the old mechanism**: one release with `on` default and no open bug about
missed or doubled notices.

## Data migration

None required. `task_events`, `tasks`, `task_groups`, `task_dependencies`, `agent_cards` are new tables
created by Core's existing idempotent `initialize` pattern (each module has one). A downgrade leaves
unused tables; a build without them must not break (same rule as `.grimoire/control/**`).

## Risks specific to this repository

1. The logic being replaced is in the plugin; Core runs while Obsidian is closed (`docs/inbox-mailbox.md`),
   so policy moves to Core need the snapshot channel, not a re-implementation in Rust of the whole role
   note parser.
2. Core's worker exits per turn and Core kills run descendants at run end (memory notes); a scheduler timer
   must live in Core, not in a worker.
3. Spelling: runs use `cancelled`, A2A `canceled`; convert at the boundary, do not rename the run column.
4. A change touching the deployed everyday copy requires `npm run deploy` deliberately, never by default.
