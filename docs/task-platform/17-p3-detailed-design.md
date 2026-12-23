# D17. P3 detailed design: parallel work and people

Status: **approved on 2026-12-23, with the decisions in 17.12. Implementation started with increment 1.**

Written against `next` (Core) and the Task service after P2b. The owner's decisions are in 17.12.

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
- **Starting is one transaction:** the free slot, the run limit, the area (17.4), the run's and the step's state are
  checked, and the attempt and its outbox row written, together. Parallel starts cannot pass a limit. One execution
  stays reserved for the final PM report.
- **Resumes first:** a step resumed after a person's answer (17.8) takes a free slot before steps not yet started.
- **Threads:** one per step, as in 15.6. No thread ever has two attempts at once.
- **Usage limits:** parallel runs use a provider's quota faster. A provider refusal is still `attention` with no
  automatic retry, so a limit that is too high shows as several items at once. The default is low for this reason.

## 17.4 Work areas

A work area is a **lock kept by the service**, not a sandbox.

### What a step locks

Every step locks its **assigned folder**. A step whose plan names a `workArea` locks that **name** as well. A name
only adds exclusion; it never takes the folder's away.

| Key | Normal form | Two keys conflict |
|---|---|---|
| Folder | Relative to Core's root, `/` between parts, no trailing `/`, compared without case; `.` is the root | Equal, or one contains the other; `.` contains every folder |
| Name | Trimmed, Unicode NFC, compared without case | Equal. A name is never compared with a folder |

So `worktree:core` and `worktree:web` on one folder still run one after the other, and one name on two folders does
too. Two paths that reach the same files through a link are not recognised.

`read_only` steps share a key with each other. Any other mode holds it alone.

### Who holds it

The holder is the **step** of a run, not an attempt. The hold is a stored record `{run, step, generation, keys, state}`,
with the generation of 17.6 and the state `held` or `releasing`. A `releasing` hold still excludes every other step,
and the next generation of its own.

| Moment | Hold |
|---|---|
| Start of an attempt | All the step's keys are taken at once, or none; in the start transaction (17.3) |
| Resume of the holder | Already its own: nothing is taken again, and no waiting writer goes before it |
| Retry | In the transaction that raises the generation, the `held` hold moves to the new generation: it is never released in between. A `releasing` hold stays so |
| Retry with another folder | Old keys released and new ones taken in one transaction, or neither; refused while an execution of the step is open |
| Waiting for a person's answer (17.8), then for a slot | **Kept** |
| "Cannot", a failed or interrupted writer, the run limit reached before a resume | Step in `attention`; **kept** until the person retries, uses the result or ends the run |
| Stop | Kept for every step with unfinished writing, until Continue finishes it or the run is ended |
| Result of the current generation final (`pass`, `done`, `changes`) | Released |
| Send-back or End | `releasing`, in the same transaction; released when no execution of the step is open, of any generation (at once if none is) |
| Core cannot say whether an execution is over | Kept, however long |

The end of an execution by itself releases nothing that is `held`. It closes its own attempt and frees that
attempt's slot; the hold is then released only if it is `releasing` and the step has no other open attempt. So a late
or repeated end notice of an old attempt cannot release what a newer generation holds.

### No step waits in a circle

A step takes all its keys at once and a holder never asks for more, and a step waiting for a person holds no slot.
Steps therefore cannot wait for each other. A circle can still pass through a person, who may need the result of a
step that the held area blocks. The screen shows what every hold blocks, and offers **Release this area** for a step
with no execution running: the step goes to `attention`, and takes its keys again when the person resumes it, with a
brief that says the folder may have changed.

- **Checks first:** a ready check step takes its area before a new writer does, so that it usually reads what it is
  checking.
- **Shown:** a ready step that waits for an area says which step holds it.

The approval screen lists each step's keys and marks the steps that can never run together.

**What this does not do.** A provider can write outside its folder, above all with shell commands. The lock
prevents the planned collision, not every possible one. Nor does it keep a folder as a step left it: another step may
write there between a work step and its check or its rework. Results are therefore named by version (a commit), and
a brief for check or rework says to verify the working copy first.

**Two developers on one repository** (UC-02) need two working copies. P0 found that an attempt's folder must be
inside Core's provider root, so a Git worktree elsewhere is refused. In P3 steps in one folder run one after the
other, whatever their area names. Separate copies in separate folders below the root, made outside the service, run
in parallel. See 17.12 Q1.

## 17.5 Join

A join is an ordinary step with several predecessors. It starts when all have passed; one that failed or waits
leaves it waiting while the others continue.

- Its brief carries each predecessor's summary and artifacts. Where the whole brief would pass 16,000 characters,
  the summaries are cut evenly and the artifact references are kept whole.
- Integration of branches or files is the work of that step's agent, as its instructions say. The service merges
  nothing here.
- The join is sent back like any step. Its `onChanges` target may be one of the parallel steps; only that step and
  its descendants are redone.

## 17.6 Partial rework, failure and races

### One order, and generations

Every change below is one transaction of the service's database, and **what commits first wins**. Each step has a
**generation**, raised by a send-back that resets it, by a retry and by End. An attempt, a held result, a person
request, an area hold and an inbox item carry the generation they were made under. A result, an answer or a request
that arrives with an older one is kept as history and changes no step.

**An execution's end is not a result.** That an execution is over is a fact about its attempt, and is applied
whatever its generation: the attempt is closed, its slot is freed, and a `releasing` hold is checked (17.4). The
generation discards what the attempt *said*, never that it has *ended*.

**Send-back.** In one transaction the target and every step depending on it become `waiting` and get a new
generation; unsent creates are voided; sent ones are marked to be cancelled by key; held results are discarded;
person requests and inbox items are withdrawn. Steps that do not depend on the target keep running and stay passed
(UC-05).

**A create with no reply.** Its attempt stays open, counted against the parallel limit and holding its area, until
Core confirms the cancel by key (C1: Core remembers the key, so a late create starts nothing). The step's new attempt
cannot be created before that. After a restart the cancel is sent again.

| Race | Outcome |
|---|---|
| Send-back commits, then a superseded result is submitted or final | Refused or discarded: old generation |
| Result submitted and held, then send-back | The held result is discarded |
| Two checks of one target both say `changes` | The first to commit resets both. The second's findings stay as history and it checks again after the rework |
| Stop, then a result | Held, and applied at Continue (15.7); a send-back in it is applied then, not while stopped |
| Send-back, then Stop | Both hold: the steps are reset, nothing starts until Continue |
| End against a result, a send-back or an answer | If End commits first, all are refused. It is final |
| Restart with several attempts open | Each is read by its key; nothing is created again |

**Failure.** `attention` is a state of a step. Its dependents wait; other steps start and finish as usual.

**Shown and allowed are separate.** A run is *shown* as needing attention when any step does. Whether steps *start*
depends on the run being `running` (not stopping, stopped, ending, ended or done) with no run-wide reason, such as
the run limit reached. The stored run state `attention` of P2 becomes the step's state at migration, and remains only
for run-wide reasons.

**Finishing once.** A run becomes `done` only in a transaction where every step has passed, no attempt is open and no
result is held; `ended` only when every execution is over. The final report to the PM is written in that same
transaction under one key per run and outcome, so it is recorded once. Delivery of a wake can still repeat around a
Core restart, as today (13.7). Neither state can be left.

One inbox item per step in `attention`, as today. The PM is not woken by itself; the person can ask it (17.12 Q3).

**Record of failures.** To judge later whether the PM should be woken by itself, every entry of a step into
`attention` is kept as a row that is never overwritten: run, step, generation, reason, time, how many other steps
were running or ready, and how many depended on it; and, when it is left, the time and what the person did (retry,
use the result, send back, end). No summary or log text of the agent is copied into it.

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

Each request is a record `{requestId, run, step, generation, round, attempt}` and is `open`, `answered`, `cannot` or
`withdrawn`.

| Moment | Behaviour |
|---|---|
| Submitted | Held like any result, and final when the execution is over |
| Final | The request is `open`; the step waits for a person; one inbox item; the area stays held (17.4) |
| Answered ("done", with a note) | In one transaction: the request is `answered`, the note stored and the step `ready` to resume. A later start transaction creates the attempt on the **same thread**, with request and answer as its brief. A restart in between loses nothing |
| "Cannot" | The request is `cannot`; `attention`; the area stays held |
| Send-back or End | `withdrawn`, with its item |

An answer, from the screen or the inbox, names the `requestId` and generation. It is taken **once**: the same answer
again is answered `ok` and does nothing; a different one, or one for a request that is no longer `open`, is refused.
An answer given while the run is stopped is stored and starts nothing until Continue.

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

**Data.** `attempt_one_open` is replaced by one open attempt per step. New: the area holds, the step generation, the
person requests, the reminder time, the record of failures (17.6). The database is copied before migration, as in P2b, and a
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
| T3 | Two writers of one name, one folder or nested folders never run at once, also when written differently (case, trailing `/`) or given different names; two readers do |
| T4 | A waiting writer is not passed over for ever by later readers |
| T5 | Send-back while three attempts run: exactly the dependent ones are cancelled; a late or held result changes nothing; two checks sending back at once reset once; send-back against a result and against Stop, in both orders |
| T6 | The area is free only when Core says the cancelled execution is over, also for a create with no reply, across a restart; after an answer no other writer takes it while the step waits for a slot; Release this area; the end of an old-generation execution closes it and frees its slot and `releasing` hold; a late or repeated end notice leaves a newer hold in place; Retry hands the hold over with no writer in between |
| T7 | Run limit with parallel starts is never passed |
| T8 | Stop with several attempts: all cancelled; `stopped` only when all are over; End against a result and an answer |
| T9* | Restart of the service and of Core with several attempts, between an answer and its resume, and before a cancel is confirmed: nothing started twice, nothing lost; holds, their generation and `releasing` state survive, and old executions still close and release afterwards |
| T10* | `needs_person`: held, asked once, answered, resumed on the same thread; a third request is `attention`; a repeated, different or outdated answer; an answer against send-back, Stop and End |
| T11 | A human step done early is asked again when its inputs differ |
| T12 | One reminder, only for an item that blocks something |
| T13 | Migration of a P2b database |
| T14 | With the limit at 1, the P2a and P2b tests pass unchanged except where 17.6 changes them |
| T15 | The run finishes and reports once, with a late event and a restart around the end |

**To confirm in implementation** (that no Core change is needed rests on these): two attempts of one agent can run at once on a real Core; `needs_person` passes
Core's attempt report as the other outcomes do; the inbox server can mark an existing item.

**Operated by the owner** (paid runs need approval first):

| # | Check |
|---|---|
| H1 | A phase with two independent steps and a join, plus one planned human step: approve, leave, and on return everything not depending on the person is done |
| H2 | A step that asks a question: answer it and see the same agent finish |

**Exit:** T1 to T15 pass, earlier tests still pass, and the owner accepts H1 and H2.

## 17.12 Decisions of the owner (2026-12-23)

| # | Question | Decision |
|---|---|---|
| Q1 | Should two developers work on one repository at once? | **Not in P3.** Separate repositories or folders run in parallel; one repository is serial. It is to be built later with the handling of Git worktrees thought through (it needs a second allowed root in Core, and code that creates and removes worktrees) |
| Q2 | Default parallel limit | **2** |
| Q3 | Wake the PM by itself when a step fails while others run? | **No.** One inbox item; "ask the PM" stays a person's action. **The failures are recorded** (17.6), so that waking the PM can be decided from data later |
| Q4 | While a writing step waits for a person, keep its area held? | **Yes** |
| Q5 | External MCP servers for attempts | **Not in P3.** Later, the tools an agent needs should be defined by policy rather than granted one by one |
