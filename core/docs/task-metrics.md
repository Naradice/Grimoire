# Task metrics (`metadata["grimoire.metrics"]`)

`get_task` / `list_tasks` (agent tools) and `GET /a2a/tasks`, `GET /a2a/tasks/{id}` add what Core already records about a
task and the tasks delegated under it. Nothing new is stored apart from when each run started and ended. External A2A
clients (`a2a_serve`) do not receive it, and who may read a task is unchanged.

| Field | Meaning |
|---|---|
| `backgroundRunning` | Work a turn of the tree left running is still running (the task's own or one under it) |
| `waiting[]` | Why **this** task is not going on, whatever the tasks under it do: `{reason, sinceMs, target?}`. `background_work`, a `task_waits` kind, `external_wait` (a hold of the Task service), the hold reason (`dependency`), `input_required`, `auth_required` |
| `runMs` / `busyMs` | Run time added up / time on the clock with at least one run. Queue time is not run time |
| `waitedMs` | Time covered by holds and waits of the tree (recorded ones only) |
| `elapsedMs`, `startedMs`, `finishedMs` | Of this task |
| `runs` | `{total, running, unknownTime}` |
| `tokens` | `input`, `output`, `cacheRead`, `cacheWrite`, `costUsd`: sums of the runs that reported, **null when none did**. `missingRuns`: per field, how many of the reporting runs did not say it, so that sum is partial. `unknownRuns`: ended runs without a report. `pendingRuns`: not ended. `mainLoopOnlyRuns`: reports that leave out side calls |
| `tasks` | Tasks in the tree, all of them |
| `unattributedRuns` | Turns background work began that may or may not belong here. In no sum |

A listing gives only `backgroundRunning`, `waiting`, `runMs`, `unattributedRuns` and `tokens` (`input`, `output`, `cache*`, `missingRuns`, `unknownRuns`).

- A run counts once, also where it belongs to two tasks of the tree.
- A run belongs to a task when its **assignee** was dispatched, woken or answered for it, or it is the turn that
  background work of such a turn started. The requester's own turns (also the one a completion wakes) do not count.
- Core does not record which background work began a turn. Such a turn counts only when all the background work of the
  session that could have (running then, or ended since the turn before it) was started by the task's runs; otherwise
  it is in `unattributedRuns`. Work that ended during an earlier turn and wakes one later is not seen as a cause.
- Runs from before this version have no times (`unknownTime`).
- Not counted: review rounds and questions to a person (GitHub and the inbox are their records), CPU time.
- No screen shows these yet.
