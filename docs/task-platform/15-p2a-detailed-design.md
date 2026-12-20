# 15. P2a detailed design: run an approved phase

Status: **proposed, for review.** Nothing is implemented. No time or paid run is approved by this document.

A person approves a phase plan, sees which agent and model will run each step, and the service then runs the steps one
at a time: work, check, send-back, approval and human steps, with progress on the plan graph.

## 15.1 Goal and scope

| In P2a | Not in P2a |
|---|---|
| Run `work`, `check`, `approval` and `human` steps of an approved phase plan | **P2b** (listed, not designed): `wait` steps, standalone Tasks without a plan, task list |
| Send-back with round limits | Parallel execution, work areas, worktrees (P3) |
| Agent, model, permission and folder per step, shown before approval | Plan changes while running, pause and cancel of projects (P4) |
| `submit_step_result`; progress on the graph | Token or cost accounting (15.9) |
| Minimal Stop and Continue | Retiring thread tools (not touched), Obsidian plugin changes |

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
| Claude runs outside `read_only` and `plan` ask a person when the CLI asks permission | `provider_sdk_worker.rs` | An unattended run can stall on a prompt only Obsidian shows (Q1) |

## 15.3 Scenario and failures

```mermaid
sequenceDiagram
  actor P as Person
  participant W as Plans screen
  participant S as Task service
  participant C as Core
  participant A as Developer / QA
  P->>W: open the proposed phase plan
  W->>P: table: step, agent, model, mode; folder, limits
  P->>W: approve
  W->>S: decision with plan hash and assignment
  S->>C: create attempt (key, agent, execution, brief)
  C->>A: run
  A->>S: submit_step_result(done)
  S->>C: create attempt for the check step (own thread)
  A->>S: submit_step_result(changes, findings)
  S->>C: create attempt for work, same thread, with findings
  Note over S,A: ... until the check passes
  S->>P: one inbox item: your approval is needed
  P->>W: approve the step
  S->>P: one inbox item: phase finished
  S->>C: wake the PM once
```

| Case | Behaviour |
|---|---|
| Turn ends with no result | One reminder attempt in the same thread; then `attention` |
| Run fails (provider error, usage limit, missing sign-in) | `attention` at once; **no automatic retry** |
| Result is `blocked` | `attention`, with the agent's reason |
| Check says `changes` at the last allowed round | `attention`; the person may allow one more |
| Approval rejected | Sent back along `onReject`; without one, `attention` |
| Human step "cannot" | `attention` |
| Attempt passes its time limit | Cancelled, `attention` |
| Run limit reached | Nothing more starts, `attention` |
| Core cannot start it (folder missing, settings, full access not allowed) | Refused on the approval screen where checkable, else `attention` with Core's reason |
| Run waits for a tool approval | The step shows "waiting for approval in Obsidian" |
| A new revision of the running plan is approved | Refused until the run is stopped |

`attention` means: nothing new starts, one inbox item links to the step, and the person chooses **retry** (may change
agent or model), **allow more** (rounds or runs) or **end the run**. The PM is woken only when the run is ended or
finished.

## 15.4 Assignment: who runs what

The plan names roles in free text (14.3). The models are not part of the plan.

- **Role default:** `{role, agent, provider, model, reasoning, permission mode, working folder}`, registered once on a web
  screen. The agent is picked from Core's agents, or created there with a name and project. No console.
- **Approval screen:** one row per agent step with the values that will be used, each changeable, plus the run limit and
  time limit. A role without a default disables Approve and opens the registration in place.
- The assignment is checked (agent active, profile allows provider and mode, full access allowed) and stored with the
  decision in the same transaction. Its hash is recorded beside the plan hash.
- An agent with a Core profile keeps that profile's provider and cannot exceed its permission mode.
- Model names are offered from what the plugin has published for roles, and can be typed. Core cannot validate a model
  name: a wrong one fails on the first run and becomes `attention`.
- A phase plan approved in P1b never starts by itself. It offers **Start**, with the same table.

## 15.5 A step as an A2A task, and its result

An **attempt** is one A2A task and its single turn. Key: `run:step:round:n`. The service builds the brief from the
approved snapshot only (limit 16,000 characters, Core's limit for a wake brief):

| Part | Content |
|---|---|
| Header | Plan, revision, hash, step, round |
| The step | Instructions or criteria, deliverables, exit criteria, references with `why` |
| Inputs | For each direct predecessor: its summary (cut to 1,000 characters) and artifact references |
| Send-back only | The findings and who sent it back |
| Ending | "Finish with `submit_step_result`, then end your turn. Do not delegate." |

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
- The tool is listed with `readOnly: true`, so a reviewer in `read_only` can report. It writes only to the service.
- The service record decides the step. The A2A task state says only whether the turn is over. The next step starts
  after the turn has ended, so two agents never work in the folder at once.
- `await_review` and `prepare_review_request` are refused for an attempt (they belong to P2b).

## 15.6 State

```mermaid
stateDiagram-v2
  [*] --> waiting
  waiting --> ready: needs passed
  ready --> running: agent step, slot free
  ready --> waiting_person: approval or human step
  running --> passed: done / pass
  running --> waiting: changes (target and descendants)
  running --> attention: blocked, failed, limit
  waiting_person --> passed: approved / done
  waiting_person --> waiting: rejected with send-back
  waiting_person --> attention: cannot, rejected
  attention --> ready: person retries
  passed --> waiting: upstream sent back
```

A run is `running`, `attention`, `stopped`, `done` or `ended`.

- **One agent attempt at a time**, over all runs. Ready steps go in plan order. A step waiting for a person does not
  occupy the slot, so steps not depending on it continue.
- **Send-back** sets the target and everything depending on it to `waiting`, adds one round to that edge, keeps earlier
  results as history and withdraws their inbox items.
- **Approval step:** recorded against a subject hash over the latest results of its `subject` steps and references. If
  those change, the item is withdrawn and asked again.
- **Stop** cancels the running attempt and starts nothing. **Continue** resumes at the same step with a new attempt.
  **End** releases the PM.

### Sessions

| Attempt | Thread |
|---|---|
| First attempt of a step | Its own new thread |
| Work sent back | The thread of that step's previous attempt (same session; findings in full) |
| Check after a send-back | The checker's own previous thread: it knows its findings, and it is still not the worker's |
| Check or approval | Never the thread that did the work, even with the same agent |
| Retry with another agent or provider | A new thread; earlier results go into the brief |

## 15.7 Recovery: nothing lost, nothing repeated

| Moment | Behaviour |
|---|---|
| Intent to start | Attempt row and outbox row in one transaction; sent until Core answers |
| Lost reply to create | Same key returns the same task (C1); a different body is refused |
| Core restarts before the run exists | Core's dispatcher starts it, as today |
| Core restarts during the run, result recorded | The result stands; nothing is rerun |
| …no result | **One** automatic new attempt in the same thread, told to check what was already done; a second interruption is `attention` |
| Lost reply to `submit_step_result` | The agent repeats it: `ok` |
| Task service restarts | Reads its database, resends the outbox, reads the open attempt. A running turn is unaffected |
| Task service down when the agent submits | Core answers "unreachable"; the turn ends; the reminder attempt asks again |
| Inbox server down | Items retried from the outbox |

As in 13.7, an interrupted turn may already have changed files or pushed. The service promises that a step is not
*started* twice by itself, not that external effects happen once.

## 15.8 Changes to Core

| # | Change | Size |
|---|---|---|
| C1 | Idempotency key on attempt creation | Small |
| C3 | Routes for the service credential: create, read and cancel **its own** attempts; list agents with provider and mode; create an agent | Medium |
| C5 | Execution on creation (provider, model, reasoning, permission mode, folder), stored per task, taking precedence over the thread's and role's settings; refuses full access that is not allowed | Medium |
| C8 | For service attempts: the end of the turn is the outcome (no stall resume), no Core escalation, the whole brief even in a resumed session, the closing instruction names `submit_step_result` instead of `report_task`, delegation refused | Medium |

The read answer: task state, run status, `interrupted`, failure or blocked reason, thread, last activity time, waiting
for an approval. Core still knows nothing of plans.

**The service credential becomes stronger:** today it can only wake threads; with C3 it can start agent runs. Core
bounds them by the agent's profile and the full-access setting.

## 15.9 Token use and limits

| Control | Value |
|---|---|
| Parallel agent runs | 1 |
| Turns per attempt started by Core | 1 |
| Rounds per send-back edge | From the plan (1 to 10) |
| Runs per phase run | Set at approval; proposed 2 × agent steps |
| Time per attempt | Set at approval; proposed 30 minutes |
| Automatic repeats | One reminder, one after interruption; none after errors |
| PM turns during a run | 0; one at the end |

The PM keeps the hold placed by `propose_plan` until the run finishes or is ended, so approving a phase plan no longer
wakes it. That wake carries counts, each step's one-line summary and artifact references.

**Not available:** token totals. Core's runs report context size for some providers, not a cumulative cost
(unverified whether any provider event could give it). The screen shows runs, rounds, durations and models.

Notifications: one inbox item per step waiting for a person, per `attention`, and per finished phase. No progress or
start notice.

## 15.10 Data and interfaces

New tables only. `role_default`, `plan_run` (plan, revision, hash, assignment hash, state, limits, PM hold),
`run_step` (reference, state, round, assignment), `attempt` (key, A2A task, thread, state, times), `step_result` and
`person_decision` (both immutable).

| Route (`/api/work`, human session only) | Purpose |
|---|---|
| `GET`/`PUT /roles`, `GET`/`POST /agents` | Role defaults; agents through Core |
| `GET /plans/{id}/revisions/{n}/assignment` | The proposed table and what blocks approval |
| `POST /plans/{id}/revisions/{n}/decision` | Now also takes `assignment` and limits |
| `POST /plans/{id}/runs` | Start an earlier approval |
| `GET /runs/{id}` | Step states, attempts, results |
| `POST /runs/{id}/stop`, `/continue`, `/end` | Control |
| `POST /runs/{id}/steps/{ref}/decision`, `/retry` | Approve, reject, done, cannot, retry |

Agent tool: `submit_step_result`. No agent tool approves, starts or continues a run.

## 15.11 Screens

On the existing 計画 tab; no new tab (the task list is P2b).

| Element | Shown |
|---|---|
| Finished step | Dimmed, with a check mark |
| Running step | Animated outline, elapsed time, round `n/max`, model |
| Waiting for the person | The strongest mark: thick border, label, listed at the top with its button |
| Attention | Warning shape and the reason |
| Waiting step | Normal |
| Run header | Steps done out of all, runs used out of the limit, Stop / Continue / End |
| Side panel | Attempts, results, findings, artifacts, buttons for person steps |
| Overall graph | Each phase: done/total and whether it waits for the person |

State is a shape and a word, not colour alone. "Progress" of a running step is time and last activity: asking agents
for percentages would cost turns. The screen re-reads every 5 seconds while a run is active.

**Obsidian.** Nothing new is required. Core must be running (the plugin starts it, and it stays after Obsidian closes;
after a reboot it needs one start, as today) with managed tasks on. Obsidian is needed only to answer a tool approval
(Q1). Threads created for attempts are drawn there as other task threads are.

## 15.12 Increments, tests and exit criteria

| # | Content | Check |
|---|---|---|
| 1 | Runner against a fake Core, role defaults, assignment table, progress graph, a rehearsal command that submits canned results | T1 to T6; **H1** (person, no tokens) |
| 2 | Core C1, C3, C5, C8 with a synthetic provider | T7 to T11 |
| 3 | Real connection, recovery, inbox items, PM wake | T12 to T14; then **H2** (person, small real phase, light models) |

**H1.** On the sample plan: register role defaults, read the table, approve, watch the graph through a send-back, answer
the approval and human steps. Screen changes are made here.

**H2.** A real small phase: work, check with one send-back, approval. A paid run, only with the owner's approval.

| Test | Checks |
|---|---|
| T1 | Approval without a complete, valid assignment, or of a plan with `wait`, starts nothing |
| T2 | Every outcome of 15.3 and the send-back reset, on a plan with two branches |
| T3 | Results from another thread, an old attempt or a second different result are refused |
| T4 | Round, run and time limits stop new attempts |
| T5 | Stop, Continue and End; no agent tool reaches them |
| T6 | Only one attempt is ever open |
| T7 | Same key: one task; other body: refused |
| T8 | The run uses the assigned provider, model, mode and folder, also after a Core restart |
| T9 | One turn per attempt: no stall resume, no Core escalation, no requester wake, no delegation |
| T10 | A resumed send-back gets the whole brief |
| T11 | The credential cannot read or cancel tasks it did not create |
| T12 | Core and service restarts at each row of 15.7 |
| T13 | One inbox item per event of 15.9, withdrawn when answered |
| T14 | UC-01 and UC-03: no PM turn between approval and the end |

During development only affected tests run; the full suites once, before the release.

**Exit criteria:** T1 to T14 pass; H1 and H2 done by the owner; H2 ends with the approved plan hash unchanged and the run
count within its limit.

**Deployment:** Core, Task service, inbox server and web. Replacing Core needs it stopped, so running agents end.

**Effort:** a rough 6 to 10 hours of agent work, not counting the person's checks and reviews.

## 15.13 Risks

| Risk | Handling |
|---|---|
| Unattended runs stall on tool approvals | Q1; the screen shows it; the time limit ends it |
| Attempts lack the folder rules and MCP servers a plugin turn has | Stated on the approval screen; folder rules published for a role are reused where present (to confirm) |
| Core's behaviour read but not run: caller task binding, settling an interrupted attempt, stop by cancel | T8, T9, T12 with a real Core before H2 |
| Both changes to Core and service must match | The service checks Core's version and refuses to start runs on an old one |

## 15.14 Open questions

| # | Question | Recommendation |
|---|---|---|
| 1 | With what permission do unattended steps run? | Full access, behind the existing "Allow delegation without approvals" setting, shown on every row. Otherwise a run can wait for a click in Obsidian |
| 2 | Default limits | 2 × agent steps runs per phase; 30 minutes per attempt; both changeable at approval |
| 3 | Where do steps work? | One folder per run, chosen at approval, from the role default. No isolation before P3, which is why steps run one at a time |
| 4 | Is a finished phase announced? | One inbox item, plus the single PM turn that reports it |
