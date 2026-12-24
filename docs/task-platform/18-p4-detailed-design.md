# D18. P4 detailed design: change and control

Status: **proposed. Not approved; no implementation.**

Written against `next` (Core) and the Task service after P3. The questions for the owner are in 18.11.

## 18.1 Goal and scope

A person can change what is running without losing what is finished, and can halt work without destroying it
(UC-08, UC-11).

| In P4 | Not in P4 |
|---|---|
| Pause and resume of a project, a phase run or one Task in it | A schedule that pauses by itself |
| Cancel of a Task in a run, and of a project | Deleting history |
| A change to a running phase plan: diff, holds on what it affects, approval, application | A person editing plan content on the screen |
| A person asking the PM for a change | PM-created Tasks, batched PM wakes (P5) |
| The effect of a new overall revision on running phases | Undoing what already left the service (merges, comments, pushes) |

## 18.2 What exists today, and what must change

| Today | Source | Change |
|---|---|---|
| Stop cancels every running attempt of a run | 15.7 | Kept. Pause is added beside it and cancels nothing |
| Approving a new revision of a plan with an unfinished run is refused | 15.7 | It applies to the run (18.5) |
| A run is bound to one revision and hash | `plan_run` | The binding moves on application; earlier bindings are kept |
| A person cancels a standalone Task or ends a whole run | P2b | A Task inside a run can be cancelled (18.4) |
| A new overall approval marks a running phase "older overall plan" | 15.7 | A changed or removed phase pauses its run (18.7) |
| `propose_plan` takes `planId` and `baseRevision` | `tools.ts` | The same tool proposes a change |

**Core:** no change is expected (18.10 lists what rests on that).

**No new agent tool.** D4 named `propose_plan_change`. A change is a new revision of the same plan, which
`propose_plan` already stores, checks and puts in front of a person. A second tool would repeat its schema in every
session's context and add a permission.

## 18.3 Pause and resume

Pause means **nothing new starts**. It is a flag beside the state, not a state.

| Level | Stops starting | Set on |
|---|---|---|
| Project | Every phase run of an overall plan, and new runs of it | The overall plan page |
| Phase run | That run | The run page |
| Task in a run | The steps of that Task | The task on the graph |

A step starts only when none of its three flags is set. Each flag is cleared only where it was set; resuming a project
does not resume a run the person paused.

While paused:

| Work | Behaviour |
|---|---|
| A running attempt | Finishes; its result is applied |
| Ready steps, retries, rework, resumes after an answer | Wait |
| Watching a pull request | Continues (no agent); what it finds is recorded and applied to the step |
| Asking for a review, automatic merge | Wait. Both act outside the service |
| Human and approval steps, questions | Can be answered; nothing starts from the answer |
| Reminders | Off |
| Automatic start of standalone Tasks from issues | Unaffected: they belong to no project |

Stop (15.7) stays the way to cancel what is running. The two are independent: Continue after Stop leaves a pause set.

## 18.4 Cancel

Cancel is final. History, results and artifacts stay.

- **A Task in a run.** The screen first lists the steps that need it, directly or through others. The person cancels
  the Task **with those steps**, or does not cancel. Running attempts of the listed steps are cancelled, their requests
  and inbox items withdrawn, their areas released when the executions are over (17.4). The other steps go on. A run
  whose remaining steps have all passed ends as `ended`, not `done`.
- **A project.** Every unfinished run of the overall plan is ended (15.7), its open proposals are closed, and no
  phase can be started or approved after it.
- A standalone Task and a whole run are cancelled as today.

To remove a Task and replace what depended on it, the person asks for a plan change instead.

## 18.5 Changing a running plan

### Where a change comes from

1. An agent reports `blocked` because the plan does not fit; the person reads it and asks for a change.
2. The person presses **Ask for a change** on a run, a Task or a step and writes what should differ. This wakes the PM
   once, with the text and the element.
3. The PM, asked in chat, proposes one.

In every case the PM calls `propose_plan` with the plan's id and latest revision. Only the newest proposal is open;
an earlier one is `replaced`.

### What is affected

A step is **affected** by a proposal against the revision its run is bound to when:

- it is removed; or
- what the plan gives it differs: its own fields except `title` and `summary`, the fields of its task and of the plan
  that are put into its brief, or its incoming edges; or
- it depends, in the old or the new graph, on an affected step.

Added steps are new; steps that depend on them are affected. A change of titles and summaries only affects nothing.

### While the proposal is open

The holds are written with the revision, in the same transaction.

| Affected step | Behaviour |
|---|---|
| Not started | Does not start |
| Running | Finishes. Its result is **held**, as after Stop (15.7). The person may stop it at once |
| Waiting for a person | Can be answered; the answer is stored and nothing starts |
| Watching or merging | Watching continues; no request is sent and nothing is merged |
| Passed | Unchanged |

Unaffected steps run as before. A replaced proposal recomputes the holds.

### The person's answer

| Answer | Effect |
|---|---|
| Approve | The change is applied (18.6) |
| Send back with a comment | Holds stay; the PM proposes again |
| Withdraw the change | Holds are released; held results are applied in the order they arrived |

The screen shows the diff (as in P1b) and, for a running plan, **what happens to each affected step**: will not run,
will be redone, will be removed, new. It shows the assignment for added and changed agent steps, the run limit after
the change, and a warning for every redone or removed step that already did something outside the service (a merge, a
pull request).

## 18.6 Applying an approved change

One transaction, refused if the run's revision is no longer the proposal's base, the run has ended, or the run's
epoch is stale:

1. The run is bound to the new revision and hash. The earlier binding is kept with the time and person.
2. Every affected step gets a new generation (17.6). Held results of the old generation are kept as history.
3. An affected step that remains becomes `waiting`. A passed one is redone.
4. A removed step becomes `dropped`: its attempts are marked to be cancelled, its requests and items withdrawn, its
   hold set to `releasing`.
5. Added steps are inserted. Their assignment, and that of changed steps, is recorded as run changes (as a retry with
   other values does today).
6. The holds of the proposal are released.

Each attempt records the revision it ran under.

**Keeping a passed result.** A passed step that is affected only because something it depends on changed, not by its
own definition, is offered on the screen with **keep this result**. Kept, it stays `passed`; its inputs are recorded as
changed. A human step kept this way follows the existing rule for changed inputs (15.6). Approval steps cannot be kept.

**Approvals.** A new phase revision must be bound to the approved overall revision, as today. An approval step that is
affected is asked again.

## 18.7 A new overall revision

While an overall proposal is open, running phases continue: nothing they were approved against has changed yet.

On approval, a running phase whose phase element (other than title) changed or was removed is **paused** with the
reason "the overall plan changed", and one inbox item is made. The person resumes it as it is, asks for a change of the
phase plan, or ends it. Other phases are unaffected.

## 18.8 Screens

| Screen | Change |
|---|---|
| Overall plan | Pause, resume, cancel of the project; which phases are paused |
| Run page | Pause and resume of the run; **Ask for a change**; the open proposal and what it holds |
| Graph | Paused, held (by a proposal) and dropped are shown by a shape and a word |
| Task on the graph | Pause, resume, cancel with the list of steps that go with it |
| Plan change | The diff, the effect per step, keep-result boxes, assignment of new and changed steps |

## 18.9 Data and increments

**Data.** New: pause flags (project, run, Task in a run), the project's cancelled mark, the bindings of a run over
time, the revision of an attempt, the holds of a proposal, the step state `dropped`. The database is copied before
migration, as before, and a test migrates a P3 database with a run in each state. New inbox item fields, if any,
require the inbox server to be deployed before or with the Task service.

| # | Increment | Usable by itself |
|---|---|---|
| 1 | Pause and resume at the three levels | Halting without losing work |
| 2 | Cancel of a Task in a run and of a project | Dropping work |
| 3 | Holds, application and the change screen | Changing a running plan. Until this is deployed the refusal of 15.7 stays |
| 4 | Ask for a change; the effect of a new overall revision | Change started from the screen |

## 18.10 Verification and exit criteria

| # | Scenario (fake Core unless starred) |
|---|---|
| T1 | Pause at each level: the running attempt finishes and is applied, nothing new starts; resume of one level leaves another set; no merge and no review request while paused |
| T2 | Pause, Stop and Continue in every order; Pause against the start of an attempt |
| T3* | Restart of the service and of Core while paused: nothing is sent again; an attempt of unknown outcome is shown, not re-run |
| T4 | Cancel a Task with dependents, with one running and one waiting for a person; a late result changes nothing |
| T5 | Cancel a project with two runs and an open proposal |
| T6 | Affected set: each field kind, added, removed, rewired; a title-only change affects nothing |
| T7 | Holds: not started, running (result held), waiting, merging; replaced and withdrawn proposals release correctly and held results are applied once |
| T8* | Approve: unaffected steps keep running through it; passed affected steps redone; removed ones dropped; kept results stay; a stale base, a stale epoch, End, Stop and a second approval against it |
| T9 | A new step's assignment is validated; an invalid one refuses the approval and leaves the holds |
| T10 | A new overall revision pauses exactly the changed and removed phases |
| T11 | Migration of a P3 database |
| T12 | With no pause and no proposal, the P2 and P3 tests pass unchanged except where 18.6 changes them |

**To confirm in implementation** (that no Core change is needed rests on these): the hold Core places on the PM for
`propose_plan` works while a run of that plan is open; which plan and task fields a step's brief carries.

**Operated by the owner** (paid runs need approval first):

| # | Check |
|---|---|
| H1 | While a phase runs, ask for a change that touches one branch of it: the other branch continues, the diff and effect are understandable, and after approval only the listed steps are redone (UC-08) |
| H2 | Pause a project, restart the PC's services, resume: nothing is lost or run twice (UC-11) |

**Exit:** T1 to T12 pass, earlier tests still pass, and the owner accepts H1 and H2.

## 18.11 Questions for the owner

| # | Question | Proposal |
|---|---|---|
| Q1 | A running step that a proposed change affects: let it finish, or cancel it at once? | **Let it finish** and hold the result, with a button to stop it. Cancelling wastes the work if the change is withdrawn; finishing wastes tokens if it is approved |
| Q2 | May a person keep the result of a passed step that depends on a changed one? | **Yes**, only where the step's own definition did not change. Redoing everything downstream costs the most tokens |
| Q3 | Should running phases be held while a change of the overall plan is only proposed? | **No.** Pause the project when in doubt |
| Q4 | Should cancel of one Task be able to leave its dependents to run? | **No.** A step would run without the input the plan gave it. Use a plan change |
