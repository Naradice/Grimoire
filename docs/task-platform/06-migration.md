# D6. Migration of existing features

| Feature | Decision | Notes |
|---|---|---|
| A2A task | Reuse | One attempt. Own root, so the tree budget does not apply to planned work |
| Task event store | Reuse the pattern | Separate `work_events`, not pruned |
| Scheduler, outbox, dispatch, recovery | Change | Add the plan evaluator; fix R1 and R2 first |
| Dependency, group, chain | Keep for ad-hoc delegation, not used by plans | Review removal after Phase 5 |
| Role policy | Change | `routing` and `synchronization` ignored for planned work |
| Root budget | Change | Budget per project and phase |
| Wake control | Reuse | Fix busy-thread retry |
| Human wait | Change | Human steps and approvals do not fail on time |
| Inbox and wordstation | Reuse transport | A new answer adapter for typed decisions |
| `handoff_to`, `handoff_brief` | Deprecate | Keeps working until Phase 5, then removed with a notice |
| `delegate_task(s)`, `report_task`, `message_task`, `cancel_task` | Keep | For ad-hoc help inside a step |
| `get_task`, `list_tasks` | Keep | Management reads are new tools |
| Threads | Keep | A thread is a place to talk and run; it gets a Task label |

## Compatibility

- New tables only; no existing `CHECK` constraint changes.
- The feature is behind a setting, off by default. With it off, behaviour is today's.
- Existing tasks and threads are not converted. A project starts in the new model.
- Role notes need no edit. A role with `handoff_to` works as before outside planned work.

## Rollback

1. Pause every project and let or make running attempts end. An older Core would treat a running attempt as an
   ordinary managed task and could wake a requester.
2. Turn the setting off, or restore the previous executable.
3. The `work_*` tables stay and are ignored. Back up the database before the first upgrade.
