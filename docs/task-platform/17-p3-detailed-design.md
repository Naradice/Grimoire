# D17. P3 detailed design: parallel work and people

Status: **draft, awaiting the owner's review. Nothing here is implemented or approved.**

Written against `next` (Core) and the Task service after P2b. The decisions that need the owner are in 17.12.

## 17.1 Goal and scope

A person approves a plan with several parts, goes away for a day, and finds that everything which did not need
them has been done (UC-02, 05, 06, 07).

| In P3 | Not in P3 |
|---|---|
| Several agent attempts at once, within one run and across runs | Plan changes while running, pause and cancel of projects (P4) |
| Work areas: two writers never run in the same area | Isolation that the service enforces (17.4) |
| A join step after parallel work | Automatic merging of branches inside a join |
| Partial rework while other steps run | PM-created Tasks and batched PM wakes (P5) |
| Planned human work visible from the start | Phone access |
| An agent asking a person in the middle of a step | External MCP servers for attempts (17.12 Q5) |
| One reminder for work that is blocking others | |

## 17.2 What exists today, and what must change

| Today | Source | Change |
|---|---|---|
| One open attempt over all runs | unique index `attempt_one_open`, `Runner.openAttempt()` | One open attempt per step; a limit over all runs |
| A step in `attention` puts the run in `attention`, where nothing new starts | `Runner.settleSteps`, `startReady` | Only that step and what depends on it wait |
| Rework cancels "the" open attempt if it belongs to a reset step | `Runner` send-back | Every open attempt of a reset step |
| `needs` and `links` already form the graph, and a step starts when all of them passed | `predecessorsOf` | None: the join needs no new construct |
| `workArea` is accepted in a phase plan and does nothing | `plan.ts` | It names a lock (17.4) |
| A human step is shown as waiting only when its predecessors passed | `reachHuman` | Listed from approval (17.7) |
| An attempt ends with `done`, `blocked`, `pass` or `changes` | `submit_step_result` | Also `needs_person` (17.8) |

**Core:** no change is expected. Core puts no limit on the number of attempts, each attempt has its own thread, and
the attempt report is already allowed in `read_only`. Both points are to be confirmed (17.11).

## 17.3 Parallel execution

- **Limit:** agent attempts running at once, over all runs. A person sets it on the web screen; the default is 2.
  A limit of 1 is today's behaviour. Lowering it cancels nothing.
- **Order:** as today (runs a person started first, then plan order). A step whose area is held is passed over, and
  the next ready step is taken. To keep a writer from being passed over for ever, once it is the oldest ready step
  of its area, no later step may take that area.
- **Run limit:** still counted per run at the moment of starting, so parallel starts cannot pass it. One execution
  stays reserved for the final PM report.
- **Threads:** one per step, as in 15.6. No thread ever has two attempts at once.
- **Usage limits:** parallel runs use a provider's quota faster. A provider refusal is still `attention` with no
  automatic retry, so a limit that is too high shows as several items at once. The default is low for this reason.

## 17.4 Work areas

A work area is a **lock kept by the service**, not a sandbox.

| Rule | |
|---|---|
| Name | `workArea` of the step, when the plan names one; otherwise the assigned folder |
| Overlap | Equal names conflict. Folders also conflict when one contains the other; `.` conflicts with every folder |
| Readers and writers | `read_only` steps share an area with each other. Any other mode holds it alone |
| Held from | The start of the attempt until the execution is over (15.5), also after Stop, End or a superseding send-back |
| Kept while | The step waits for a person in the middle of its work (17.8), or is in `attention` after an attempt that could have changed something. It is released when the person acts |
| Released also | When a send-back resets the step that holds it, once any execution is over |
| Checks first | A ready check step takes its area before a new writer does, so that it usually reads what it is checking |
| Shown | A ready step that waits for an area says which step holds it |

The approval screen lists each step's area and marks the steps that can never run together.

**What this does not do.** A provider can write outside its folder, above all with shell commands. The lock
prevents the planned collision, not every possible one. A plan that names two areas for one checkout is trusted as
approved. Nor does it keep a folder as a step left it: another step may write there between a work step and its check or
its rework. Results are therefore named by version (a commit), and a brief for check or rework says to verify the
working copy first.

**Two developers on one repository** (UC-02) need two working copies. P0 found that an attempt's folder must be
inside Core's provider root, so a Git worktree elsewhere is refused. In P3 such steps share one area and run one
after the other. See 17.12 Q1.

## 17.5 Join

A join is an ordinary step with several predecessors. It starts when all have passed; one that failed or waits
leaves it waiting while the others continue.

- Its brief carries each predecessor's summary and artifacts. Where the whole brief would pass 16,000 characters,
  the summaries are cut evenly and the artifact references are kept whole.
- Integration of branches or files is the work of that step's agent, as its instructions say. The service merges
  nothing here.
- The join is sent back like any step. Its `onChanges` target may be one of the parallel steps; only that step and
  its descendants are redone.

## 17.6 Partial rework and failure

**Send-back.** The target and every step depending on it become `waiting` (as today). In the same transaction every
open attempt of those steps is cancelled as superseded, unsent creates are voided, held results are discarded and
their inbox items withdrawn. Steps that do not depend on the target keep running and stay passed (UC-05).

A superseded writer keeps its area until Core confirms that the execution is over, so the rework cannot start on
top of it.

**Failure.** `attention` is a state of a step. Its dependents wait; other steps start and finish as usual. The run
is shown as needing attention and lists what still runs.

These still stop every new start in the run, as today: the run limit reached, Stop, and End.

One inbox item per step in `attention`, as today. The PM is not woken by itself; the person can ask it (17.12 Q3).

## 17.7 Planned human work

- From approval, the run page and the Tasks tab list **every human and approval step** of the run: ready now, or
  waiting and for what. `neededBefore` is shown with it.
- A person may report a human step **done early**. It is recorded with the inputs as unknown, so when the step is
  reached the existing rule asks: still valid, check again, or do again (15.6). Approvals cannot be given early.
- When a phase with human steps is approved, one inbox item lists them. It is dismissed by the person or withdrawn
  when all of them are done. It is not repeated.
- "Cannot" is `attention`, as today. Time alone never fails a step.

## 17.8 A question in the middle of a step

An agent that needs a person reports it with the tool it already has:

```
submit_step_result(outcome: "needs_person", summary, request: { what, doneWhen })
```

| Moment | Behaviour |
|---|---|
| Submitted | Held like any result, and final when the execution is over |
| Final | The step waits for a person, with the request; one inbox item; the area stays held (17.4) |
| Answered ("done", with a note) | A new attempt on the **same thread**; the brief is the request and the answer |
| "Cannot" | `attention` |
| Send-back reaches the step while it waits | The item is withdrawn; the answer, if it comes, is refused |

- It is neither a round nor the automatic re-run. It counts against the run limit.
- At most 2 requests per step and round; the next is `attention`.
- The agent ends its turn. Nothing waits inside a running provider process, and the waiting step takes no place under
  the parallel limit.
- The request gives no permission. Where the answer would change scope, budget or permission, the agent reports
  `blocked`; changing the plan is P4.
- UC-07 named a separate tool, `request_human_task`. An outcome of the existing report is proposed instead: it needs
  no new permission and no change to Core.

## 17.9 Reminders

One reminder per waiting item, only where something else is blocked by it, after 24 hours (a person may change
the time or turn it off). The existing inbox item is marked; no second item is created. Steps that block nothing get
none. Whether the inbox server can mark an item this way is to be confirmed (17.11).

## 17.10 Screens, data, increments

| Area | Change |
|---|---|
| Graph | Several running steps; a waiting step says what it waits for: a step, an area, a person, or a free slot |
| Run page | "What is running", "What waits for you" (now and later), areas held |
| Approval screen | Area per step, steps that cannot run together, the limit in use |
| Settings on the web | Parallel limit, reminder time |

**Data.** `attempt_one_open` is replaced by one open attempt per step. New: the area of each attempt, the held area of
a waiting step, the person requests, the reminder time. The database is copied before migration, as in P2b, and a
test migrates a P2b database with a run in each state.

| # | Increment | Usable by itself |
|---|---|---|
| 1 | Attention per step; several open attempts with the limit still 1 | Unrelated steps continue after a failure |
| 2 | Work areas, the limit, superseding several attempts, screens | Parallel work and join |
| 3 | `needs_person` | Unplanned human work |
| 4 | Human work listed early, done early, reminders | Planned human work |

## 17.11 Verification and exit criteria

| # | Scenario (fake Core unless starred) |
|---|---|
| T1* | Three independent steps start together up to the limit; the join starts only after all passed |
| T2 | One fails: the other two finish, the join waits, one item |
| T3 | Two writers of one area, or of nested folders, never run at once; two readers do |
| T4 | A waiting writer is not passed over for ever by later readers |
| T5 | Send-back while three attempts run: exactly the dependent ones are cancelled; a late result is refused |
| T6 | The area is free only when Core says the cancelled execution is over |
| T7 | Run limit with parallel starts is never passed |
| T8 | Stop with several attempts: all cancelled; `stopped` only when all are over |
| T9* | Restart of the service and of Core with several attempts: nothing started twice |
| T10* | `needs_person`: held, asked once, answered, resumed on the same thread; a third request is `attention` |
| T11 | A human step done early is asked again when its inputs differ |
| T12 | One reminder, only for an item that blocks something |
| T13 | Migration of a P2b database |
| T14 | With the limit at 1, the P2a and P2b tests pass unchanged except where 17.6 changes them |

**To confirm in implementation:** two attempts of one agent can run at once on a real Core; `needs_person` passes
Core's attempt report as the other outcomes do; the inbox server can mark an existing item.

**Operated by the owner** (paid runs need approval first):

| # | Check |
|---|---|
| H1 | A phase with two independent steps and a join, plus one planned human step: approve, leave, and on return everything not depending on the person is done |
| H2 | A step that asks a question: answer it and see the same agent finish |

**Exit:** T1 to T14 pass, earlier tests still pass, and the owner accepts H1 and H2.

## 17.12 To be decided by the owner

| # | Question | Proposal |
|---|---|---|
| Q1 | Should two developers work on one repository at once? It needs a Core change (a second allowed root for working copies) and code that creates and removes Git worktrees | **Not in P3.** Separate repositories or folders run in parallel; one repository is serial. Add it later if the waiting is felt |
| Q2 | Default parallel limit | **2** |
| Q3 | Wake the PM by itself when a step fails while others run? (UC-02 said yes) | **No.** One inbox item; "ask the PM" stays a person's action, so no paid turn happens unasked |
| Q4 | While a writing step waits for a person, keep its area held? | **Yes.** Half-done work is not written over; the screen shows what it blocks |
| Q5 | External MCP servers for attempts, deferred to this plan by P2a | **Not in P3.** It concerns secrets and is separate from parallel work |
