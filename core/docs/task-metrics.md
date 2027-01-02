# Task metrics (`metadata["grimoire.metrics"]`)

`get_task` / `list_tasks` (agent tools) and `GET /a2a/tasks`, `GET /a2a/tasks/{id}` add what Core already records about a
task and the tasks delegated under it. Nothing new is stored apart from when each run started and ended. External A2A
clients (`a2a_serve`) do not receive it, and who may read a task is unchanged.

| Field | Meaning |
|---|---|
| `backgroundRunning` | Work a turn of the tree left running is still running |
| `waiting[]` | Why **this** task is not going on: `{reason, sinceMs, target?}`. `background_work`, a `task_waits` kind, `external_wait` (a hold of the Task service), the hold reason (`dependency`), `input_required`, `auth_required` |
| `runMs` / `busyMs` | Run time added up / time on the clock with at least one run. Queue time is not run time |
| `waitedMs` | Time covered by holds and waits of the tree (recorded ones only) |
| `elapsedMs`, `startedMs`, `finishedMs` | Of this task |
| `runs` | `{total, running, unknownTime}` |
| `tokens` | `input`, `output`, `cacheRead`, `cacheWrite`, `costUsd`: sums of the runs that reported, **null when none did**. `unknownRuns`: ended runs without a report. `pendingRuns`: not ended. `mainLoopOnlyRuns`: reports that leave out side calls |
| `tasks` | Tasks in the tree |

A listing gives only `backgroundRunning`, `waiting`, `runMs` and `tokens` (`input`, `output`, `cache*`, `unknownRuns`).

- A run counts once, also where it belongs to two tasks of the tree.
- A run belongs to a task when its **assignee** was dispatched, woken or answered for it, or it is the turn that
  background work of such a turn started. The requester's own turns (also the one a completion wakes) do not count.
- Runs from before this version have no times (`unknownTime`).
- Not counted: review rounds and questions to a person (GitHub and the inbox are their records), CPU time.
- No screen shows these yet.
