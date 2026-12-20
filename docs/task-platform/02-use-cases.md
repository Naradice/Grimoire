# D2. Use cases and operation scenarios

Terms: **Project** (案件) → **Phase** → **Task** (has a deliverable and exit criteria) → **Step** (work, check,
approval, human) → **Attempt** (one A2A task).

## Basic flow

```mermaid
sequenceDiagram
  actor P as Person
  participant PM
  participant W as Work module
  participant X as Developer / QA / Reviewer
  P->>PM: request in natural language
  PM->>W: propose overall plan
  W->>P: review request (inbox, link)
  P->>W: approve revision 1
  W->>PM: wake: detail Phase 1
  PM->>W: propose phase plan
  P->>W: approve phase revision
  loop until every Task is done
    W->>X: start ready steps
    X->>W: result and verdict
  end
  W->>PM: wake: phase complete
```

## Scenarios

| UC | Person does | System does | Failure path |
|---|---|---|---|
| 01 Waterfall | Approves overall, then each phase plan | Advances ready steps; no PM wake between steps | A step fails to execute twice → PM, Task marked needs attention |
| 02 Parallel Developers | Approves a plan with three Tasks and an integration Task that needs all three | Starts the three together; starts integration only when all three are done | One fails: the others continue, integration stays waiting, PM woken |
| 03 QA send-back | Nothing | QA verdict `changes` returns to the work step, same session, then QA again | Round limit (default 3) reached → PM |
| 04 Reviewer send-back | Nothing, or decides a requirement change | Reviewer picks a declared issue kind: implementation → work step, tests → QA, design → design step, plan → PM, requirement → person | Kind not declared → PM |
| 05 Partial rework | Nothing | Marks the returned step and everything that depends on it stale; unrelated Tasks stay passed | — |
| 06 Planned human task | Sees it as soon as the phase is approved, does it when able | Only dependents wait; reminders; never fails on time alone | Person reports "cannot" → PM |
| 07 Unplanned human task | Answers in the inbox or task screen | Agent calls `request_human_task`; its step suspends and later resumes in the same session; others continue | The request changes scope, budget or permission → agent reports `blocked`, PM proposes a change |
| 08 Plan change | Reads the diff, approves or rejects | Holds only the affected steps while the proposal is open; applies the new revision on approval | Rejected: held steps resume on the old revision |
| 09 Agile | Instructs the PM | PM creates Tasks one at a time, optionally with a check flow (review, QA) that runs by itself | Same as above |
| 10 Mixed | — | Planned steps advance; a verdict or failure with no transition wakes the PM, then returns to automatic | — |
| 11 Stop and resume | Pauses or cancels a project or Task; restarts anything | No new attempts while paused; after restart, state is read, nothing is re-sent | An attempt with unknown outcome is shown to the person, never re-run blindly |
| 12 Role reuse | Uses one Developer role in three kinds of work | Flow comes from the plan or Task, not the role | — |

## UC-13: waiting for an external result

| Case | System does | Failure path |
|---|---|---|
| Review requested | Records the head commit, asks through the bridge, watches; no agent runs | Request stuck or not posted → attention |
| Changes requested | Resumes the developer in the same session; after a new commit asks again | Round limit → PM |
| Approved on the head | Passes the step: PM woken or next step started | Head moved → ask again |
| Merge needs a person | Inbox item; after approval the merge is watched | Closed without merge → PM |

See [12](12-external-waits.md).

## Small work without a hierarchy

| Case | Person does | System does |
|---|---|---|
| Investigation or bug fix | Asks for it | Creates one Task with one step; no project, phase or plan |
| Same, with review | Asks for it | One Task with a work step and a check step; sends back by itself |
| It grows | — | The PM attaches the Task to a project, or proposes a phase plan that includes it |

All of these use the same Task and step objects as a planned phase.

## Gaps and contradictions in the request, with the proposed reading

| # | Point | Proposed reading |
|---|---|---|
| 1 | "Schedulers hand off" and "PM summarises at milestones" can both wake the PM | A milestone wake happens only where the plan asks for it, and at phase end |
| 2 | UC-03 "reuse the session" vs independent verification | Rework reuses the worker's session; a check step never runs in the session that did the work |
| 3 | UC-08 "unaffected steps may continue" needs a definition of affected | Changed or removed steps and everything downstream of them |
| 4 | UC-02 parallel Developers on one repository | Each work step names a work area; the same area cannot be held by two running steps. Worktrees are the intended mechanism, to be confirmed in Phase 0 |
| 5 | A person completing a step vs an approval | Kept as different step kinds; only an approval records a subject hash |
| 6 | What if a document an approved plan cites changes? | Shown as "changed since approval"; it does not stop the run unless the reference is marked `pinned` |

## To confirm with the owner

The open decisions in the [README](README.md), and reading 1–6 above.
