# 15. P2a detailed design: run an approved phase

Status: **approved (re-review of `2cdab38a`); stage 1 in implementation.** Paid model runs, replacing the production Core and
production deployment each need their own approval. Points to confirm in implementation are in 15.16.

A person approves a phase plan, sees which agent and model will run each step, and the service then runs the steps one
at a time: work, check, send-back, approval and human steps, with progress on the plan graph.

## 15.1 Goal and scope

| In P2a | Not in P2a |
|---|---|
| Run `work`, `check`, `approval` and `human` steps of an approved phase plan | **P2b** (listed, not designed): `wait` steps, standalone Tasks without a plan, task list |
| Send-back with round limits | Parallel execution, work areas, worktrees (P3) |
| Agent, model, permission and folder per step, shown before approval | Plan changes while running (also by the PM), pause and cancel of projects (P4) |
| `submit_step_result`; progress on the graph | Token or cost accounting (15.11) |
| Stop, Continue, End; asking the PM about a stopped step | Retiring thread tools (not touched), Obsidian plugin changes, external MCP servers |

**Changes from P1b and earlier documents**

- Approving a phase plan now starts it. Approving an overall plan is unchanged.
- A plan containing a `wait` step is stored as before but **cannot be approved for running**; the screen says why and the
  person sends it back.
- Structured results go to the Task service through a tool (15.5), not through `report_task` (C4 of
  [09](09-task-service-and-shell.md) is dropped).
- No event feed: with one attempt running at a time, the service reads that one attempt.

## 15.2 What exists today

Read in the code, not run. Core is `core/src` on `next` at `18c763d1`, which includes P1a (**the documentation branch
carries an older Core without the A2A module**). The service is `packages/task-service/src` in the inbox server's
repository, with P1b.

| Finding | Where | Effect |
|---|---|---|
| The service credential opens only holds, wakes and notify targets | `task_waits.rs` `routes`, `docs/task-service.md` | It cannot create, read or cancel an A2A task, or list agents |
| `POST /a2a/tasks` takes requester, assignee, serving thread and message; no key, provider or model; needs managed tasks on | `a2a_http.rs` `Create` | C1, C3, C5 |
| A served thread must be bound to the assignee; without one the task gets its own thread | `a2a/authz.rs` `thread_of`, `a2a_service.rs` `thread_for` | Session reuse and independent checks need no new mechanism |
| A wake's model comes from stored launch settings, not from the agent's profile (the profile's model is only recorded) | `a2a_service.rs` `start`, `profiles.rs` `insert_run_snapshot_tx` | Without C5 the screen could not promise a model |
| A resumed session gets the task text cut to 600 characters | `a2a_service.rs` `wake_context` | A send-back would lose its findings (C8) |
| A turn that ends with the task still working is resumed up to twice, then the task fails | `a2a_service.rs` `assignee_turn_ended`, `a2a/manager.rs` `turn_ended` | Unplanned paid turns (C8) |
| A failed task with no requester raises a person escalation from Core | `a2a/decider.rs` | A second notification beside the service's (C8) |
| For a thread started by `start_thread`, the end of the turn is the outcome | `a2a_spawn.rs` `finish_spawned` | The behaviour C8 needs already exists |
| Cancelling a task stops its run | `a2a/dispatch.rs` `revocable`, `a2a/scheduler.rs` | Stop needs only a route |
| At start, runs left running are marked failed with `core_restarted_before_completion` | `runs.rs` `reconcile_orphan_provider_runs` | Interruption can be told from failure |
| Tools listed as not read-only are refused in `plan` and `read_only`; the caller's A2A task is filled in by Core | `task_service.rs` `proxy` | The result is bound to its attempt, not to an argument |
| Secrets of MCP servers are not stored; launch settings that need them block after a restart | `thread_execution.rs` | Attempts carry no external MCP server, so they never block on this |
| Claude runs outside `read_only`, `plan` and full access ask a person when the CLI asks permission | `provider_sdk_worker.rs`, the Claude worker's `decide` | An unattended run can stall on a prompt only Obsidian shows |
| A `read_only` Claude run has only Read, Glob and Grep plus MCP tools; Grimoire's tools run unasked | the Claude worker (`scripts/next-dev-claude-worker.mjs`) | A read-only checker cannot run commands, but can report |
| Role instructions are stored per Core role and added only to a new session | `a2a_service.rs` `role_instructions`, `start` | 15.10 |
| Folder deny and ask rules reach only the Claude worker; Codex and ACP get the working folder | `project_launch.rs` `add_to_frame`, `provider_app_server.rs` | 15.10 |

## 15.3 Scenario and failures

```mermaid
sequenceDiagram
  actor P as Person
  participant W as Plans screen
  participant S as Task service
  participant C as Core
  participant A as Developer / QA
  P->>W: open the proposed phase plan
  W->>P: table: step, agent, model, mode, folder; limits
  P->>W: approve
  W->>S: decision with plan hash and assignment
  S->>C: create attempt (key, agent, execution, brief)
  C->>A: run
  A->>S: submit_step_result(done)
  Note over S: held until the run is over, then final
  S->>C: create attempt for the check step (own thread)
  A->>S: submit_step_result(changes, findings)
  S->>C: create attempt for work, same thread, with findings
  Note over S,A: ... until the check passes
  S->>P: one inbox item: your approval is needed
  P->>W: approve the step
  S->>P: one inbox item: phase finished
  S->>C: wake the PM once: evaluate, then plan the next phase
```

| Case | Behaviour |
|---|---|
| Turn ends with no result | The one automatic re-run (15.8), asking only for the report; else `attention` |
| Run fails (provider error, usage limit, missing sign-in) | `attention` at once; no automatic retry |
| Result is `blocked` | `attention`, with the agent's reason |
| Check says `changes` at the last allowed round | `attention`; the person may allow one more |
| Approval rejected | Sent back along `onReject`; without one, `attention` |
| Human step "cannot" | `attention` |
| Attempt passes its time limit | Cancelled, `attention` |
| Run limit reached | Nothing more starts, `attention` |
| Agent no longer valid, profile no longer allows the values, full access no longer allowed | Checked before every start: `attention`; nothing is substituted |
| Core cannot start it (folder missing, settings) | Refused on the approval screen where checkable, else `attention` with Core's reason |
| Run waits for a tool approval | The step shows "waiting for approval in Obsidian" |

`attention` means: nothing new starts, one inbox item links to the step, and the person chooses **retry** (may change
agent, model, mode or folder, and add a note), **use the submitted result** (where one is held), **allow more** (rounds
or runs), **ask the PM** or **end the run**.

**Asking the PM** is the way not every technical or plan problem falls on the person. The person writes a question on
the step; the service wakes the PM, whose hold stays, with the question, the reason and the latest result summaries.
The PM answers with `answer_plan_question` and the answer is shown under the step. The PM cannot change the run or the
plan: the person acts, for example by retrying with a note taken from the answer. A plan change is P4; until then, end
the run and have a new revision approved. In normal flow the PM is not woken.

## 15.4 Assignment: who runs what

The plan names roles in free text (14.3). The models are not part of the plan.

- **Role default:** `{role, agent, provider, model, reasoning, permission mode, working folder?}`, registered once on a
  web screen. The agent is picked from Core's agents, or created there with a name and project. No console.
- **Approval screen:** one row per agent step with the values that will be used, each changeable, plus the run limit and
  time limit. A role without a default disables Approve and opens the registration in place.
- **Permission is the least that does the step.** A check step is preset to `read_only`: it can read and search, not run
  commands, so a check that must run tests has to be raised by the person. A work step has no preset. Full access is
  selectable where the existing "Allow delegation without approvals" setting is on, and is marked on its row. A limited
  mode that can ask for approval is marked "may wait for a click in Obsidian". A person approves all of it.
- **Folder:** one per attempt. The phase run has a default folder, changeable per step. No worktree or other isolation.
- **Immutable:** the approved assignment is stored with the decision, with its own hash, and never edited. A change at
  retry (agent, model, mode, folder, note) and a change of a limit are **separate records** with who and when. The values
  used are the approved ones with those records applied; each attempt stores what it used. Changing a role default
  affects only approvals made later.
- **Checked again at every start:** the agent is active, its profile still allows the provider and mode, and full access
  is still allowed.
- An agent with a Core profile keeps that profile's provider and cannot exceed its permission mode.
- Model names are offered from what the plugin has published for roles, and can be typed. Core cannot validate a model
  name: a wrong one fails on the first run and becomes `attention`.
- A phase plan approved in P1b never starts by itself. It offers **Start**, with the same table and the checks of 15.7.

## 15.5 A step as an A2A task, and its result

An **attempt** is one A2A task and its single turn. Key: `run:step:round:n`. The service builds the brief from the
approved snapshot only (limit 16,000 characters, Core's limit for a wake brief):

| Part | Content |
|---|---|
| Header | Plan, revision, hash, step, round |
| The step | Instructions or criteria, deliverables, exit criteria, references with `why` |
| Inputs | For each direct predecessor: its summary (cut to 1,000 characters) and artifact references |
| Send-back only | The findings and who sent it back |
| Retry note | The person's note, labelled as such; it does not change the criteria |
| Ending | "Call `submit_step_result` as your last action, then end your turn. Do not delegate." |

Never the whole plan, and never another agent's transcript. Role instructions are added by Core to new sessions as today.

```
submit_step_result(outcome, summary, artifacts[]?, findings[]?)
```

| Step | Accepted `outcome` | Required |
|---|---|---|
| `work` | `done`, `blocked` | `done`: `summary` and at least one artifact `{kind, location, version?}` |
| `check` | `pass`, `changes`, `blocked` | `changes`: `findings[]` |

- Accepted only from the thread and A2A task of the running attempt of that step. Anything else is refused.
- A repeat of the same result is answered `ok`; a different one is refused. A result is never updated.
- `await_review` and `prepare_review_request` are refused for an attempt (they belong to P2b).

**Reporting from `read_only`.** The tool stays listed as changing something. Core lets it through in `read_only` and
`plan` only when the service marks it as the attempt report **and** Core finds that the caller's task is a service
attempt (C8). It is a narrow state update: fixed fields, stored in the service; it writes no file, runs nothing and never
opens an artifact reference. It gives no other write permission.

**Submitting is not finishing.** A submitted result is **held**. The execution is over when Core reports the task ended,
no run queued or running, and no background task on the thread. Only then, in one service transaction that also checks
that the run is not stopped or ended and the attempt is current, does the result become final and the step move.

| How the execution ended after a submission | The held result |
|---|---|
| Completed | Final |
| Failed or interrupted, check step run in `read_only` | Final: it could change nothing |
| Failed or interrupted, any other | `attention`: the person uses it or runs the step again |
| Cancelled by Stop or the time limit | Held: the person uses it or runs again |
| Run ended by the person | Discarded, kept as history |

## 15.6 State

```mermaid
stateDiagram-v2
  [*] --> waiting
  waiting --> ready: needs passed
  ready --> running: agent step, slot free
  ready --> waiting_person: approval or human step
  running --> passed: result final (done / pass)
  running --> waiting: changes (target and descendants)
  running --> attention: blocked, failed, limit
  waiting_person --> passed: approved / done / still valid
  waiting_person --> waiting: rejected with send-back
  waiting_person --> attention: cannot, rejected
  attention --> ready: person retries
  passed --> waiting: upstream sent back
```

A run is `running`, `attention`, `stopping`, `stopped`, `ending`, `ended` or `done`.

- **One agent attempt at a time**, over all runs. Ready steps go in plan order. A step waiting for a person does not
  occupy the slot, so steps not depending on it continue.
- **Send-back** sets the target and everything depending on it to `waiting`, adds one round to that edge, keeps earlier
  results as history and withdraws their inbox items.
- **Approval step:** recorded against a subject hash over the latest results of its `subject` steps and references. If
  those change, the item is withdrawn and asked again.

**A completed human step after a send-back.** External work is never simply requested again.

| When the step is reached again | Behaviour |
|---|---|
| Its inputs (predecessor results and references) are unchanged | **Reused**, without asking |
| They changed, or this cannot be told | The person is shown what was done, when, and what changed, and chooses: **still valid** (reuse), **check again** (verify and confirm, recorded as a new confirmation) or **do again** (then, and only then, it is a new request) |

### Sessions

| Attempt | Thread |
|---|---|
| First attempt of a step | Its own new thread |
| Work sent back | The thread of that step's previous attempt (same session; findings in full) |
| Check after a send-back | The checker's own previous thread: it knows its findings, and it is still not the worker's |
| Check or approval | Never the thread that did the work, even with the same agent |
| Retry with another agent, provider or folder | A new thread; earlier results go into the brief |

## 15.7 Starting, stopping and races

**One start.** The decision, the phase run, its assignment and the first attempt's outbox row are written in one
transaction. At most one run that is not `done` or `ended` exists per plan and per phase (a unique index). A repeated
approve or Start returns the existing run. Approving a new revision of a plan with such a run is refused: end it first.

**Start of an earlier approval** (P1b) checks, in that transaction, that the revision is the plan's approved one and
that its parent overall revision is still the approved one. It first places a new PM hold; if Core refuses, there is no
run. For a new approval the hold of `propose_plan` passes to the run. A new overall approval does not stop a running
phase; the run is marked "approved against an older overall plan".

Every control request names the run's current epoch; a stale one is refused and the screen reloads. Stop and End are
`stopping` and `ending` **until the execution is over** (15.5). Until then the slot stays taken, Continue is disabled and
no new attempt of any run starts.

| Race | Outcome |
|---|---|
| Stop or End before the create was sent | The outbox row is voided in the same transaction |
| …create sent, reply unknown | The service cancels **by key**; Core remembers the key, so a late or repeated create starts nothing |
| …run in progress | Cancelled; confirmed when the execution is over |
| Result arrives while stopping | Held (15.5) |
| Result against time limit or Stop | The service transaction that commits first; a submitted result is kept as held |
| Continue twice, or Continue against End | The first commits; End is final |
| Person decides a step while stopped | Recorded; nothing starts until Continue |
| After End: a result, a decision, an answer to an old inbox item | Refused. Items carry run, step and round; End withdraws them |
| Restart while `stopping` or `ending` | State is stored; the cancel is sent again |
| Core unreachable | Stays `stopping`; the screen says the stop is not confirmed |

Cancelling interrupts a session provider's turn; Core cannot prove that every process an agent started has ended.

## 15.8 Recovery and repeats

**One automatic re-run per step and round, whatever the cause.** A missing result, a failed submission and an
interruption share it; a different cause or a person's retry does not give it back.

| Moment | Behaviour |
|---|---|
| Intent to start | Attempt row and outbox row in one transaction; sent until Core answers |
| Lost reply to create | Same key returns the same task (C1); a different body is refused |
| Core restarts before the run exists | Core's dispatcher starts it, as today |
| Core restarts during the run, result held | By the table in 15.5 |
| …no result, attempt in `read_only` | The automatic re-run, same thread |
| …no result, attempt that could change something | `attention`: the person checks external effects before retrying |
| Turn completed without a result (also: service down at submission) | The automatic re-run, same thread: "report what you did; do not do the work again" |
| Lost reply to `submit_step_result` | The agent repeats it: `ok` |
| Task service restarts | Reads its database, resends the outbox, reads the open attempt. A running turn is unaffected |
| Inbox server down | Items retried from the outbox |

The brief of any repeated attempt says to check what was already done (files, commits, posts). The service promises
that a step is not *started* twice by itself, not that external effects happen once (13.7).

## 15.9 Changes to Core

| # | Change | Size |
|---|---|---|
| C1 | Idempotency key on attempt creation; cancel by key, also before the create arrives | Small |
| C3 | Routes for the service credential: create, read and cancel **its own** attempts; list agents with provider and mode; create an agent | Medium |
| C5 | Execution on creation (provider, model, reasoning, permission mode, folder), stored per task, taking precedence over the thread's and role's settings; takes only the folder rules of a role's published settings; refuses full access that is not allowed | Medium |
| C8 | For service attempts: the end of the turn is the outcome (no stall resume), after background tasks; no Core escalation; the whole brief even in a resumed session; the closing instruction names `submit_step_result`; delegation refused; the attempt report allowed in `read_only` and `plan` | Medium |

The read answer: task state, run ids and status, background tasks, `interrupted`, failure or blocked reason, thread,
last activity time, waiting for an approval. Core still knows nothing of plans.

**The service credential becomes stronger:** today it can only wake threads; with C3 it can start agent runs. Core
bounds them by the agent's profile and the full-access setting.

## 15.10 What an attempt inherits

| Item | In an attempt |
|---|---|
| Role instructions | Those of the Core agent's role, in a new session. A resumed session keeps what it was told. An agent created on the web screen has no Core role, so **none**; the screen says so. The plan's role name is only text in the brief |
| Folder | The assigned one (C5) |
| Folder deny and ask rules | From the role's published settings, Claude only. Without a published role there are none, and Codex and other providers never receive them: the screen warns |
| Project files | Claude by default reads the vault's `CLAUDE.md`, skills, allow rules and hooks. Other providers load their own files (unverified) |
| Provider session | Resumed per thread and provider; a lost one is replaced, with the recent exchange and the whole brief |
| Tools | The provider's own, by permission mode, and Grimoire's task and service tools |

**External MCP servers are not available.** Their settings come from the plugin with each thread or role, secrets are
held in memory only, attempts are built without them, and Claude is run with a strict MCP configuration (unless it is set
to use its own settings; what other CLIs load from their own configuration is unverified). Do not plan these as agent
steps in P2a: work needing an external MCP server (connectors, custom tool servers), a question to a person in the middle
of a step (no `ask_human`), or a process that must outlive the run. Use a human step, or do it outside the run.
Direction: at the P3 plan, decide how an assignment can name MCP servers with secrets held outside the plan and the
service.

## 15.11 Limits, tokens and interfaces

| Control | Value |
|---|---|
| Parallel agent runs | 1 |
| Turns Core starts per attempt | 1 |
| Automatic re-runs | 1 per step and round |
| Rounds per send-back edge | From the plan (1 to 10) |
| Runs per phase run | Set at approval; proposed 2 × agent steps |
| Time per attempt | Set at approval; proposed 30 minutes, changeable |
| PM turns in normal flow | 0 during the run; one at the end |

**Every agent execution the run causes counts:** attempts of any kind (retries and re-runs too) and PM consultations; one
run is kept back for the final PM report. Turns a provider starts itself for background work belong to their attempt
and are bounded by its time.

The approval screen shows the plan's need next to the limit: **planned** = the agent steps once; **with all rounds** =
planned plus, for each send-back edge, `maxRounds` × the agent steps on the paths from its target to the step that sends
back. If the limit is below that number it warns: "the plan's rounds can need N runs; the run will stop at L". Re-runs
and retries are on top.

**PM at the end.** The one wake asks the PM to judge the results against the phase's exit criteria, report, and propose
the next phase's plan (or what to fix), not merely to pass the notice on. It carries counts, each step's one-line summary
and artifact references. Ending a run wakes it once as well.

**Tokens.** P2a shows runs, rounds, durations and models, not tokens: Core's runs report context size for some providers,
not a cumulative cost (unverified whether a provider event could give it). Each attempt stores its Core run ids, provider
and model, so usage can later be summed per phase, Task and step.

Notifications: one inbox item per step waiting for a person, per `attention`, and per finished phase (15.19). No progress or
start notice.

New tables only: `role_default`, `plan_run` (plan, revision, hash, state, epoch, PM hold), `run_assignment` (immutable),
`run_change` (overrides and limit changes), `run_step` (reference, state, round, re-run used), `attempt` (key, A2A task,
thread, run ids, values used, state, times), `step_result` and `person_decision` (both immutable). PM consultations use
the plan question table.

| Route (`/api/work`, human session only) | Purpose |
|---|---|
| `GET`/`PUT /roles`, `GET`/`POST /agents` | Role defaults; agents through Core |
| `GET /plans/{id}/revisions/{n}/assignment` | The proposed table, need against limit, what blocks approval |
| `POST /plans/{id}/revisions/{n}/decision` | Now also takes `assignment` and limits |
| `POST /plans/{id}/runs` | Start an earlier approval |
| `GET /runs/{id}` | Step states, attempts, results |
| `POST /runs/{id}/stop`, `/continue`, `/end`, `/limits` | Control |
| `POST /runs/{id}/steps/{ref}/decision`, `/retry`, `/question` | Person steps, held results, retry, ask the PM |

Agent tool: `submit_step_result`. No agent tool approves, starts, continues or changes a run.

## 15.12 Screens

On the existing 計画 tab; no new tab (the task list is P2b).

| Element | Shown |
|---|---|
| Finished step | Dimmed, with a check mark |
| Running step | Animated outline, elapsed time, round `n/max`, model |
| Waiting for the person | The strongest mark: thick border, label, listed at the top with its button |
| Attention | Warning shape and the reason |
| Waiting step | Normal |
| Run header | Steps done out of all, runs used out of the limit, Stop / Continue / End, "stop not confirmed" |
| Side panel | Attempts, results, findings, artifacts, changes made, question and answer, buttons for person steps |
| Overall graph | Each phase: done/total and whether it waits for the person |

State is a shape and a word, not colour alone. "Progress" of a running step is time and last activity: asking agents
for percentages would cost turns. The screen re-reads every 5 seconds while a run is active.

**Obsidian.** Nothing new is required. Core must be running (the plugin starts it, and it stays after Obsidian closes;
after a reboot it needs one start, as today) with managed tasks on. Obsidian is needed only to answer a tool approval.
Threads created for attempts are drawn there as other task threads are.

## 15.13 Increments, tests and exit criteria

| # | Content | Check |
|---|---|---|
| 1 | Runner against a fake Core, role defaults, assignment table, progress graph, a rehearsal command that submits canned results | T1 to T6, T15 to T18; then **H1** (person, no tokens) |
| 2 | Core C1, C3, C5, C8 with a synthetic provider | T7 to T11 |
| 3 | Real connection, recovery, inbox items, PM wake and consultation | T12 to T14, T19; then **H2** (person, small real phase, light models) |

**H1.** On the sample plan: register role defaults, read the table and the need against the limit, approve, watch the
graph through a send-back, answer the approval and human steps including a repeated one. Screen changes are made here.

**H2.** A real small phase: work, check with one send-back, approval.

| Test | Checks |
|---|---|
| T1 | Approval or Start without a complete, valid assignment, of a plan with `wait`, or with an outdated parent starts nothing |
| T2 | Every outcome of 15.3 and the send-back reset, on a plan with two branches |
| T3 | Results from another thread, an old attempt, an ended run or a second different result are refused |
| T4 | Round, run and time limits stop new attempts; every attempt and consultation counts; the warning when the limit is below the plan's need |
| T5 | Stop, Continue and End against each other, stale epochs, and no new attempt before the stop is confirmed; no agent tool reaches them |
| T6 | Only one attempt is ever open |
| T7 | Same key: one task; other body: refused; cancel by key before and after the create |
| T8 | Assigned provider, model, mode and folder are used, also after a restart; changed role default has no effect on a run; lost agent or permission is found at start |
| T9 | One turn per attempt: no stall resume, no Core escalation, no requester wake, no delegation |
| T10 | A resumed send-back gets the whole brief |
| T11 | `read_only` can report and can change nothing else; the credential cannot reach tasks it did not create |
| T12 | Core and service restarts at each row of 15.7 and 15.8; each row of the held-result table |
| T13 | One inbox item per event, withdrawn when answered or ended; an old one does nothing |
| T14 | UC-01 and UC-03: no PM turn between approval and the end |
| T15 | Repeated and concurrent approve and Start make one run; a new revision needs End |
| T16 | The automatic re-run is used once, also across different causes and a person's retry |
| T17 | Human step after send-back: reused, asked (three choices), never re-requested by itself |
| T18 | Retry and limit changes are new records; the approved assignment cannot be altered, also in the database |
| T19 | A question to the PM and its answer change no run state; the PM has no tool that does |

During development only affected tests run; the full suites once, before the release.

**Exit criteria:** T1 to T19 pass; H1 and H2 done by the owner; H2 ends with the approved plan hash unchanged and the run
count within its limit. **H2's paid run, replacing the production Core and deployment each need a person's separate
approval.**

**Deployment:** Core, Task service, inbox server and web. Replacing Core needs it stopped, so running agents end.

**Effort:** a rough 8 to 13 hours of agent work, not counting the person's checks and reviews.

## 15.14 Risks

| Risk | Handling |
|---|---|
| Unattended runs stall on tool approvals in limited modes | Marked on the row; shown on the step; the time limit ends it |
| Attempts lack folder rules and external MCP servers | 15.10; warned on the approval screen |
| Core's behaviour read but not run: caller task binding, settling an interrupted attempt, stop by cancel, Grimoire tools in `read_only` outside Claude | T5, T9, T11, T12 with a real Core before H2 |
| Both changes to Core and service must match | The service checks Core's version and refuses to start runs on an old one |

## 15.15 Decided by the review

| Question | Decision |
|---|---|
| Permission of unattended steps | Full access selectable, not the blanket default; read-only steps get the least; the existing setting and a person's approval stay |
| Limits | 30 minutes per attempt, changeable; the run budget accounts for send-back rounds and warns |
| Folder | One per agent run; a phase default, changeable per step; no isolation before P3 |
| Finished phase | One inbox item and one PM turn, which evaluates and plans the next step |

## 15.16 To confirm in implementation

1. Stopping a provider run is not ending every external process the agent started; say what cannot be guaranteed.
2. A result submitted before an abnormal end is finalised for a read-only check only if the provider's read-only
   restriction really holds; otherwise the step goes to attention.
3. The approval screen says which folder rules a provider does not apply; a required deny rule that cannot be applied
   refuses the start.
4. A changed model or permission at retry must reach a continued session; if that cannot be guaranteed, use a new one.
5. External MCP stays out of P2a and is to be considered when P3 is planned.

## 15.17 Added after H1 (owner's requests)

**Suggested model.** `work` and `check` steps take an optional `complexity`: `low`, `medium` or `high`, written by the
PM when it proposes the plan (missing counts as `medium`). The assignment table is pre-filled with a suggestion, so
that no row starts empty: the role's default for that complexity if the person set one, otherwise a built-in one for
the provider (Claude: low Haiku, medium Sonnet, high Opus). The person can change it; only what is approved is used.
The suggestion costs no model call.

**Token records.** New Core change **C9** (with increment 2): a run keeps the tokens it used, as far as the provider
reports them: input, output, cache write, cache read, and cost if given. Claude's result carries them; other
providers are unverified and record nothing rather than a guess. The service stores them on the attempt with
provider, model, role, step kind and complexity.

**Estimate.** When a model is chosen, the table shows the median of earlier attempts with the same step kind,
complexity and model, and how many there were; with none it says so. Nothing is converted from one model to another.

## 15.18 Permissions, after the first real trial (owner's requests)

This replaces what 15.4, 15.10, 15.12 and 15.14 say about modes that may wait for a click.

**Modes.** A step is given `read_only`, `workspace_write` or full access. `plan` and `approval_required` are not
offered and are refused by the service and by Core: they wait for a person who is never shown the request. A stored
role default with one reads as none chosen; an already approved step with one stops at its next start and says why. An
agent profile may still limit an agent to one.

**Nothing is asked in an attempt (C10).** Whatever a provider would ask a person (tool approval, question, plan) Core
refuses at once. An unattended step no longer stalls; it goes on without the tool or reports `blocked`.

**Listed commands.** With `workspace_write`, a step (and a role default) can list shell commands that run without
asking. They are part of the assignment and its hash and are shown before approval. An entry is the whole command, or
with a final ` *` allows plain arguments after it. Entries and arguments hold ASCII letters, digits, space and
`_-./:=+` only, so chaining, redirection, substitution, quoting, variables, globs and line breaks never match. Claude
only; other providers are refused, as is a role whose folder `ask` rules name a shell tool. Deny rules still win.

Limits of this: what Claude runs without asking in `workspace_write` (file edits, some basic and read-only commands)
and what the vault's own allow rules permit is not restricted by the list; a listed command runs what the files it
reads say, and the step can edit those files. Not yet seen with a real Claude run.

**Shown.** Each choice has a one-line explanation where it is selected. A step stopped while it waited for an approval
says so on the screen and in its item. Approval and human-step items open the plan
screen and take no answer; the finished-phase notice has a button that closes it. What needs attention can be answered
from the inbox (15.19). Deploy the inbox server with the service.

## 15.19 Answering what needs attention (owner's requests, after the second trial)

**Proposed answers.** `blocked` carries 2 to 4 proposals (`label`, `note`, at most one `recommended`), or it is refused
with the shape. A proposal is model output: pressing one retries the step with its `note` as the retry note and does
nothing else, so it cannot change agent, model, permission, commands, folder, limits or criteria. The whole note is
shown before it is pressed. Typing one's own note stays.

**Inbox.** Attention items are now answered in the inbox, with the buttons of the plan screen's choices:

| What needs attention | Buttons |
|---|---|
| Blocked | The proposals, recommended first; or a typed note |
| Run limit | Raise the limit to a stated number and go on (recommended); end the run, after a confirmation |
| Round limit | Allow one more send-back |
| Time limit, interrupted, failed, no result, stopped, refused start, not approved, cannot be done | Retry |

A stopped run's items say that pressing resumes it. Approvals, using a held result, and changing agent, permission or
folder stay on the plan screen. Only a person can answer an inbox item (the server refuses adapters). The service
reads the answer and acts only if the run still asks for exactly that item; otherwise nothing happens and the item is
marked stale with the reason. The confirmation before ending is the web screen's: another client that answers the item
is not asked, so the option's own label says that the run cannot be started again.

**Finished-phase notice.** Posted only when the agents' work finished the phase. When a person's approval or human
step was the last thing, they are not told what they have just done; the PM's end report is unchanged.


**読み取り専用の扱い（レビュー指摘、2026-12-22）**: 読み取り専用の attempt は、守れることが分かっている Provider（Claude）だけで受け付ける。ほかの Provider は `read_only_not_enforced` で拒否し、担当の選択肢にも出さない。確認ステップは既定で読み取り専用なので、実証するまで Claude が担当する。
