# D1. Current state and gaps

Read from the code at `27038bfb`. Nothing was built or run for this report, so behaviour described here is inferred
from reading unless it cites an existing report. Paths are under `core/src/` unless they say otherwise.

## Components

| Component | What it does today |
|---|---|
| Core (`core/`, Rust, SQLite) | Runs Claude, Codex and Antigravity; A2A tasks, outbox, scheduler pass, waits, groups, chains, role policy snapshots, inbox delivery |
| Tool server (`src/coreTools/`) | Gives agents `delegate_task(s)`, `seal_group`, `report_task`, `get_task`, `list_tasks`, `message_task`, `cancel_task`, `ask_human`, services. Thread tools need Obsidian open |
| Plugin (`src/`) | Chat, Threads view (open tabs only), task tabs (polls `/a2a/notices` every 15 s), inbox view, approval cards, role-note parsing and publication |
| Inbox server (wordstation, separate repository) | Items, answers, deliveries, audit; a single React screen; approval items with a subject hash |

## Core data model

`tasks` (requester, assignee, root, parent, state, hold reason, depth, deadline), `task_events`, `task_waits`,
`task_artifacts`, `scheduler_actions` (outbox), `wake_dispatches`, `escalations`, `human_waits`, `task_groups`,
`task_dependencies`, `task_chains`, `policy_snapshots` (`a2a/store.rs`, `a2a/groups.rs`).

- `task_artifacts` and `task_waits` have no production caller (`add_artifact`, `register_wait`).
- There is **no** plan, plan revision, phase, management task, verdict, approval or human assignee.
- Task rows are updated in place; `task_events` is audit and de-duplication, not a source to rebuild from.
- The client event feed is pruned by count (`events.rs`).
- Schema changes are additive (`CREATE IF NOT EXISTS`, `ADD COLUMN`); nothing rebuilds a table to change a `CHECK`.

## Where the process is fixed into roles

- Role note `handoff_to` / `handoff_brief` becomes `routing.on_complete`: one unconditional next step for any
  completion (`src/core/threads/threadSpawn.ts`, `a2a/decider.rs`).
- A routed chain refuses a role already in it (`a2a/executors.rs`), so **sending work back is impossible**.
- `group_sync` puts join behaviour on the requester's role.
- Publication walks `spawn` and `handoff_to` to create Core roles and agents
  (`src/app/execution/core/coreManagedThread.ts`). Removing the process fields also removes how agents get created.

## Gaps against the request

| Requirement | Today | Gap |
|---|---|---|
| Task as the unit of management | A2A task is one delegation; terminal once reported | No object that survives implement, QA, rework, review |
| Turn end ≠ request end ≠ Task done ≠ accepted ≠ phase done | Only the first two are distinct | Verdict, acceptance and phase are missing |
| Roles separate from process | Process in role notes | Versioned plan |
| Overall and phase plans, approval | Chat-only worker list (`orchestratorPlanParser.ts`) | Plan entity, revisions, approval record, diff |
| Conditional transitions, send-back | One unconditional hop | Verdict transitions, invalidation of affected work |
| Parallel and join | Groups and `dependsOn`, requester-owned; a failed dependency cancels dependents irreversibly | Join in the plan graph, reversible states |
| Human tasks | Inbox `task` items; a person cannot complete an A2A task; 7-day wait fails the task | Human step that waits without failing, and blocks only its dependents |
| Pause and resume | Global pause only; cancel per task | Per project, phase and Task |
| Graphical review, task UI | None | New |
| Documents on a Task | Links inside text only | Typed references with a reason and a version |
| Why an agent was woken, what changed | Completion text in the wake | Wake reason and a diff-since-last-look read |

## Problems found while reading (to reproduce before relying on them)

| # | Observation | Why it matters here |
|---|---|---|
| R1 | A wake to a busy thread can exhaust 5 retries in about 85 s: `thread_busy` returns `Unavailable` without the `blocked: ` prefix (`a2a/dispatch.rs`, `a2a_service.rs`) | A busy PM or Developer thread would lose a wake. It may affect daily use now |
| R2 | A Core restart during a run is settled as a failed turn: a stall resume, or `run_failed` for a spawned task (`a2a_service.rs`, `a2a_spawn.rs`) | Restart survival is a requirement (UC-11) |
| R3 | `requeue_wakes_of_failed_runs` joins a run id against a dispatch id (`a2a/outbox.rs`) | Looks like dead code |
| R4 | `'claimed'` is queried where the status is `'executing'` (`a2a_service.rs`, `a2a_handoff.rs`) | Probably harmless |

Further answers found in P0 are in [11](11-p0-findings.md).

## Not verified

The behaviour above was not run. Also unchecked: whether a delegated-task thread can call `ask_human` in every mode;
how a thread's working directory could be set per task (needed for Git worktrees); what a live database contains;
the inbox server's running configuration.
