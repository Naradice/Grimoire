# D6. Migration of existing features

| Feature | Decision | Notes |
|---|---|---|
| A2A task | Reuse | One attempt. Own root, so the tree budget does not apply to planned work |
| Task event store | Reuse the pattern | The service keeps its own `work_event` |
| Scheduler, outbox, dispatch, recovery | Reuse through Core's API | Fix R1 and R2 first |
| Dependency, group | Keep for ad-hoc delegation, not used by plans | |
| Task chain | **Undecided** | Not used by plans; assess its use and need after the Task service exists |
| Role policy | Change | `routing` and `synchronization` ignored for planned work |
| Root budget | Keep in Core | The service budgets per project, phase and Task |
| Wake control | Reuse | Fix busy-thread retry |
| Human wait | Change | Human steps and approvals do not fail on time |
| Inbox and wordstation | Reuse transport | A new answer adapter for typed decisions |
| `handoff_to`, `handoff_brief` | Deprecate | Keeps working until Phase 5, then removed with a notice |
| `delegate_task(s)`, `report_task`, `message_task`, `cancel_task` | Keep | For ad-hoc help inside a step |
| `get_task`, `list_tasks` | Keep | Management reads are new tools |
| Threads | Keep | A thread is a place to talk and run; it gets a Task label |
| Agent tools that operate threads (candidates: `start_thread`, `send_to_thread`, `close_thread`; the list is not final) | Retire later | Once the Task service starts work (P2 or later). Not in P1b; they keep working until then. `delegate_task` and its companions have no counterpart for `close_thread` (and may lack others): that phase's plan compares the two sets first and decides what stays and what has to be moved over |

The aim of retiring them is that agents manage work by Task instead of by thread. A person's thread operations, the
internal session continuation and agent-to-agent messaging over A2A stay. Targets, replacements, compatibility and
timing are planned in P2 or later; P1b changes none of them.

## Compatibility

- Task data lives in the Task service's own database. Core changes are additive (C1 to C5).
- The feature is behind a setting, off by default. With it off, behaviour is today's.
- Existing tasks and threads are not converted. A project starts in the new model.
- Role notes need no edit. A role with `handoff_to` works as before outside planned work.

## Rollback

1. Pause every project and let running attempts end.
2. Stop the Task service and turn the plugin setting off. Core keeps working as before.
3. Keep the service database; back it up before each upgrade.
