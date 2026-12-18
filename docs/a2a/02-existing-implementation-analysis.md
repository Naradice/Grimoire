# 02 - Existing Implementation Analysis

Status: Phase 0 draft, 2026-12-18.
Investigated: branch `next`, commit `76562534ef41e9c3d05f918b6518fbfe1287562d`
("fix(core): wait for a wakeup as long as the runtime does"). Remote: `Naradice/Grimoire`.

## Headline finding

The plan assumes agent-to-agent behaviour already sits in the Rust Core and the TypeScript client is a
thin client. **It does not.** Core (`core/`, about 17.6k lines of Rust) owns threads, runs, provider
sessions, the inbox mirror, durable events and a *prototype* of child threads. The behaviour the plan wants
to change - starting a child, deciding what a child may start, telling the parent, the agent-facing thread
tools - lives in the **Obsidian plugin** (`src/`). Phase 2 is therefore a move of logic from the plugin into
Core, not an adaptation inside Core. That changes its size and risk (see doc 07).

## Rust Core (`core/src`)

| Area | File | Responsibility | State and persistence |
|---|---|---|---|
| Threads, runs | `runs.rs` (1137 lines) | `threads(id)`, `runs(id, thread_id, status, provider_id, session_id, permission_mode, error_message, output_text, ...)`, `run_events(run_id, seq, ...)`. Run statuses: queued, running, completed, failed, cancelled (British spelling) | SQLite via rusqlite, one mutex-guarded connection |
| Provider sessions, background tasks | `sessions.rs`, `sessions_http.rs`, `docs/background-work.md` | A provider session owns the process and outlives runs; a provider that wakes itself creates a run with `spawn_source = "background_task"`; `background_tasks` table | SQLite; tasks recorded `lost` after a crash, never resent |
| Durable events | `events.rs` | `durable_events(seq, event_type, thread_id, run_id, payload_json, created_at_ms)`, `durable_event_window`, catch-up and SSE stream (`/events`, `/events/stream`) | SQLite, **pruned by retention** (`prune`) |
| Agents, projects | `agents.rs`, `agents_http.rs` | `projects`, `agents` (status dormant/active/archived), `project_authorizations`, `session_leases`; isolation modes | SQLite |
| Profiles and roles | `profiles.rs`, `profiles_http.rs` | Profile/Role CRUD, resolver, immutable run snapshots (M1). `Role{id, name, knowledge_ref_path, default_profile_id, allowed_profile_ids, max_spawn_depth, max_children, version}`, `Profile{..., max_children, permission_mode, version}`. `GLOBAL_MAX_CHILDREN = 4`, `GLOBAL_MAX_SPAWN_DEPTH = 2`; limits combine with `min_opt` (most restrictive wins); `run_snapshots` rows are immutable (triggers forbid UPDATE/DELETE) and hold the resolved limits | SQLite, versioned. Read in the second pass (review P2-06) |
| Child threads (prototype) | `workflow.rs`, `workflow_http.rs` | `threads.parent_thread_id`, `spawn_child_with_options`, `MAX_CHILDREN = 4`, `MAX_DEPTH = 2`, `workflow_operations` (idempotent operation ids), `/fixtures/threads/{thread}/children`, `.../advance`, `.../complete` | SQLite. Routes are under `/fixtures`: a test and prototype surface, not the path real chats use |
| Inbox mirror | `workflow.rs` (`local_inbox`), `inbox_tools.rs`, `docs/inbox-mailbox.md` | Questions, answers, revisions, delivery states; `ask_human` can register with wordstation from Core while Obsidian is closed | SQLite plus outbox to wordstation |
| Delivery | `delivery.rs` | `delivery_journal`, `delivery_receipts`; fault injection (timeout, drop-after-write, conflict) for exactly-once-ish sends | SQLite |
| Process ownership | `process_ownership.rs`, `process_descendants.rs` | Windows job objects; a run's end kills its descendants | OS |
| Provider backends | `provider*.rs` | ACP, app-server (Codex), NDJSON CLI, SDK worker (Claude) | Per provider |
| HTTP API | `main.rs` and `*_http.rs` | axum on localhost; `/threads`, `/threads/{id}/runs`, `/runs/{id}/cancel`, `/events`, `/snapshot`, `/provider-sessions`, `/agents`, `/projects` | - |

Core has **no** task entity separate from a run, no event ids for deduplication beyond `seq` and
`operation_id`, no scheduler, and no execution budget except `MAX_CHILDREN`/`MAX_DEPTH` constants in the
prototype. Core dependencies are deliberately few: axum, tokio, rusqlite (bundled), serde, serde_json,
futures-util, windows-sys.

## TypeScript plugin

| Feature | Location | Responsibility | State |
|---|---|---|---|
| `start_thread` | `src/core/mcp/grimoireToolDefinitions.ts` (`START_THREAD_TOOL_NAME`), `src/core/threads/threadSpawn.ts`, `src/coreTools/toolServer.ts` (`threadSpawner`), provider tool wiring in `src/providers/claude/tools/threadTools.ts` and the execution compositions | Starts a child thread from a role note path. Policy is read from the **role note frontmatter**: `spawn: [{role, max}]`, `spawn_budget`, `spawn_max_usage`. Refusals: not-allowed, limit, budget, role-missing, usage, unavailable | In memory in the plugin; the child is a conversation/tab |
| `send_to_thread` | `src/core/threads/threadSend.ts`, `toolServer.ts` | Sends a follow-up to a thread the caller started. Refusals include `working`, `limit`, `budget` | Plugin |
| `close_thread` | `src/core/threads/threadClose.ts`, `toolServer.ts` | Closes a child | Plugin |
| `notifyParentOfFinishedChild` | `src/features/chat/roles/notifyParentThread.ts` | When a child's **turn** ends, queues a notice for the parent. Gathers notices for 1500 ms; holds them while the parent is working and flushes when its turn ends; quotes the child's last reply (4000 chars each, 12000 per notice); reports failures; needs the parent's tab to be bound (60 s limit) | In-memory maps (`pending`, `timers`, `binding`); **lost on plugin reload**; nothing persisted |
| `notifyAfterTurnEnded` | same file | Flushes pending notices when the parent stops working | In memory |
| Caller | `src/features/chat/tabs/TabManager.ts` (`finishedTurn`, about line 1100) | Calls both functions at every tab's turn end | - |
| Tool server | `src/coreTools/toolServer.ts`, `docs/inbox-mailbox.md` | The `grimoire` MCP server; for Core runs a Node script, forwarding `ask_human` to Core and `start_thread`/`close_thread`/`inbox_status` to the plugin when it answers | - |
| Core client | `src/core/next/*` (`CoreHttpClient`, `CoreClientSession`, `CoreEventStreamClient`, `CoreExecutionBackend`) | HTTP/SSE client of Core; `parentThreadId` is passed when creating a thread | - |
| Inbox | `src/core/inbox/*` (`askHuman`, `InboxStore`, wordstation client/outbox) | Questions to a person, vault or wordstation backend; versioned records under `.grimoire/inbox/` | Files / wordstation |
| Execution kernel | `src/core/execution/*`, `docs/provider-execution-adapter-contract.md` | Plugin-side run lifecycle, control records under `.grimoire/control/` | Files |
| Role notes | `src/core/context/threadRole`, role note frontmatter | Role name and spawn policy per thread | Vault notes |

### What the notification actually does today

The plan's problem statement (11 notifications for 10 checks and a report) is accurate in kind but
partly mitigated: notices are batched per parent (1.5 s gather, held while the parent works). What is
**not** solved is the cause the plan names: a child's *turn end* is treated as "the child finished". There is
no task object, no explicit completion signal, no persisted record, and a notice is lost if the plugin
reloads. Every turn end of a child still produces a notice and a parent turn.

### Not located in Phase 0

- A Scheduler: none exists in Core or plugin beyond wakeups for provider background tasks
  (`background-work.md`) and the notify timers above.
- Execution budgets beyond `spawn_budget`, `max` per role, `spawn_max_usage` (plugin) and the Core
  constants.
- Core performance evaluation: `core/README.md` records handle counts (peak active: 90 handles) and
  `core/docs` contain no RSS or latency baseline. A baseline must be created (doc 08).
- Real use of Core's `/fixtures/...` child routes by the plugin: the client sends `parentThreadId` on
  thread creation, but how Core uses it outside the fixtures was not traced. **Open.**
- How a vault role note becomes a Core `roles` row today. Core has the versioned `roles` table and
  resolver, the plugin has the role note; the sync between them was not traced. ADR-008 decides the
  target ownership (doc 04); the current sync path must be read at the start of Phase 1.
- Whether a `queued` run is re-dispatched after a Core restart. The durable-action design (ADR-013)
  assumes it is, or that a Wake action can recreate it; Phase 1 step 1 verifies this.

## Migration decision per function (summary; details in doc 07)

| Function | Decision |
|---|---|
| `start_thread`, `send_to_thread`, `close_thread` tool names and arguments | **Keep** as compatibility adapters over the Task API |
| Spawn policy in role frontmatter | **Keep and extend** (`spawn`, `spawn_budget`, `spawn_max_usage` stay valid) |
| `notifyParentOfFinishedChild`, `notifyAfterTurnEnded` | **Replace** by Core scheduler wake-ups; remove after the parity gate |
| `workflow.rs` child prototype | **Fold into** the Task Manager; `MAX_CHILDREN`/`MAX_DEPTH` become policy defaults |
| `durable_events` | **Reuse as the client notification feed**, not as the task history (it is pruned) |
| `local_inbox` / wordstation | **Keep**; link a task in `INPUT_REQUIRED` to an inbox item |
| `provider_sessions`, `background_tasks` | **Keep** unchanged; they are execution-level, not A2A tasks |
