# 16. P2b detailed design: waits in a run, small work, and the task list

Status: **draft for the owner's review.** Nothing is implemented. Paid model runs, replacing the production Core and
production deployment each need their own approval. The decisions the owner is asked to make are in 16.12; every one has
a recommendation, and the text below follows it.

P2a runs an approved phase one step at a time. Two things stop it from covering daily work: a plan containing a `wait`
step cannot be approved for running, and every piece of work needs a project and a phase plan. P2b removes both, and gives
the person one place to see everything that runs or waits.

## 16.1 Goal and scope

| In P2b | Not in P2b |
|---|---|
| A `wait` step with `source: github_review` runs inside a plan's run: the review is watched without any agent, and its verdict moves the run | `wait` with `source: external` (nothing to observe; see 16.4) |
| Small work without a project or phase: a plan whose content is one Task, approved and run like a phase | `create_task` by the PM without a person's approval, check flows on dynamic Tasks (P5) |
| Review outcomes: approved, changes requested (send-back with the review text), closed, stale head, overdue | Attaching an existing Task to a project (a later plan revision; see 16.5) |
| Merge by a person, observed by the service (`until: merged`) | Agents or the service merging (never) |
| A task list: every run, standalone or in a phase, with what it needs from a person | Parallel steps, work areas (P3); plan changes while running (P4) |

**Changes from P2a**

- A plan containing a `github_review` wait **can now be approved for running**. A plan containing an `external` wait still
  cannot, and the screen says why.
- Plans have a third scope, `task`, beside `overall` and `phase`.
- Attempts may call `prepare_review_request` and `await_review`; in an attempt the second only records and verifies the
  post (16.4).

## 16.2 What exists today

Read in the code at `origin/main` (wordstation) and `origin/next` (Grimoire), not run.

| Finding | Where | Effect |
|---|---|---|
| A review wait is bound to an agent thread: its row names the thread to wake and a registration (`me` or `pm`) | `db.ts` `wait`, `watcher.ts` | The engine already observes, matches and decides; only the delivery target is thread-shaped |
| The engine's outcomes are `approved`, `changes`, `limit`, `merged`, `rejected`, with stages `review`, `merge_approval`, `merging`, `done` | `watcher.ts` | Reusable as they are; a run needs a different consumer |
| Observations are keyed by source, subject, event id and state; a consumed review is never used twice | `observation`, `consumed` | Repeats and restarts are already safe |
| A plan with a `wait` step is stored, shown, and refused for running | `runner.ts` (the refusal at the start check), P2a 15.1 | The refusal is the one thing to lift |
| A step of kind `wait` already exists in the plan schema: `source`, `awaits`, optional `onChanges {sendBack, maxRounds}`, `expectedBy` | `plan.ts` | The sample plan already has one; no schema break for the common case |
| `prepare_review_request` and `await_review` are refused for an attempt | P2a 15.5 | They are what a work step needs to hand a review to the next step |
| Plan scopes are `overall` and `phase`; a phase plan names a parent overall revision, and at most one run per plan exists | `plan.ts`, `planStore.ts`, `planReviews.ts` | A task plan is a phase plan without a parent |
| One agent attempt runs at a time over all runs; a step waiting for a person does not hold the slot | P2a 15.6 | A watching step needs no slot either |
| The Plans screen shows a plan's run on its graph; the Waits screen shows thread waits of P1a | `PlansScreen`, `WaitsScreen` | There is no list of runs, only a run reached through its plan |
| An inbox item carries run, step and round; End withdraws them | P2a 15.7 | Wait items follow the same rule |

## 16.3 Scenarios

| # | Scenario | What happens |
|---|---|---|
| S1 | Work, review, next step | The developer attempt opens a pull request, asks for a review, and ends. The wait step watches it with no agent running. On approval the next step starts by itself |
| S2 | Changes requested | The wait step sends the work step back, with the review's text in the brief, in the developer's own session. After a new commit the request is made again; the round count is on the step |
| S3 | Merge by a person | `until: merged`: after approval an inbox item asks the person to merge. The service watches the merge and passes the step. Closed without merge asks for attention |
| S4 | Small work | The person asks the PM for a small fix. The PM proposes a task plan of one Task with a work step and a check step. The person approves it with an assignment; it runs |
| S5 | Task list | The person opens the list: what needs them first, then what runs, then what finished |
| S6 | Trouble | The request was never posted, the repository cannot be read, the head moved, the limit was reached, nobody answered for a day: each shows on the step and in the list, and nothing is silent |
| S7 | Restart and stop | Stop keeps watching but applies nothing; Continue applies what arrived. A restart of Core or the service loses no review and repeats no transition |

## 16.4 A wait step inside a run

The step keeps its plan form. `until` is added (optional, default `approved`); `awaits` stays the sentence a person reads.

```json
{ "id": "review", "kind": "wait", "needs": ["impl"], "source": "github_review",
  "awaits": "review of the pull request", "until": "approved",
  "onChanges": { "sendBack": "api.impl", "maxRounds": 3 }, "expectedBy": "24h" }
```

**Who asks for the review.** The step before it, an ordinary work step. Its attempt calls `prepare_review_request`, posts
the marker block with `gh` (as developers do today; the review bridge picks the post up), and calls `await_review` with
the post URL. In an attempt `await_review` registers no wait and wakes nobody. It verifies the post (author, marker, head)
as P1a does and answers `recorded`, or an error, so the agent learns at once that the post is wrong. The attempt then ends
with `submit_step_result`. The request is bound to the attempt, hence to the run, step and round.

**Where the wait starts.** When the wait step becomes ready it takes the latest request recorded by an attempt of its
predecessors. If there is none the step goes to `attention` with `request_not_posted`: the person sees what to do (retry
the work step) and nothing waits silently. Otherwise it is `watching`.

**Reusing the engine.** The P1a wait row gains a second kind of registration, `runner` (run, step, round), beside `me` and
`pm`. Observing, matching, the commit rule, the consumed ledger, polling and backoff are unchanged. Only delivery differs:
the outcome is written in the **same transaction** that records the observation, and it calls the runner's transition for
that step. No wake is sent and no thread is involved.

| Outcome | Step | Run |
|---|---|---|
| `approved` on the current head | `passed` (with `until: merged`, a person's item first, see below) | Next steps ready |
| `changes` | The `sendBack` target and everything depending on it go to `waiting`, one round is added, the review body is stored as the findings | Runs on; limit reached → `attention` |
| Head moved after approval | The approval is stale; the step stays `watching` | Nothing |
| Closed without merge, repository unreadable (401, 403, 404), more errors than the limit | `attention` with the cause | `attention` |
| `expectedBy` reached | One reminder as an inbox notice; `attention` a day later. Time alone never fails the step | Unchanged |

**Send-back text.** What the developer needs is what the reviewer wrote. The service keeps the review body, cut at 6,000
characters with a link to the full text, and passes it as the findings, the same way a check step's findings travel (15.5).
The attempt does not need to read GitHub for it.

**`until: merged`.** After approval an inbox item (type task) asks the person to merge the pull request when ready; the
service watches the pull request and passes the step when it is merged. Agents never merge and the service never merges.
Pressing a button in the inbox is not a merge: it only acknowledges, and the step still waits for GitHub to say merged.

**Rounds.** The step's `maxRounds` is the limit for this wait. A review wait uses no run limit; only attempts count there.
The limit a person can raise on the run applies as in P2a.

**`source: external`.** There is nothing to observe, so the runner cannot know it happened. P2b keeps refusing such plans
for running and says so. A person who needs one writes a `human` step.

**Stop and End.** A stopped run keeps watching and records observations, and applies nothing, exactly as a decision made
while stopped (15.7 and the fix made after review of P2a): Continue applies what arrived, once. End cancels the wait and
withdraws its items. A watch never starts a new attempt by itself while stopped.

## 16.5 Small work: the task plan

A small piece of work uses the same objects as a phase, so it needs no second runner.

| Aspect | Rule |
|---|---|
| Content | The phase plan's content with exactly one Task (one to six steps) and no `phaseId`; the parent is absent |
| Who proposes | The PM, with `propose_plan` and `scope: task`. The same hold and wake as any plan |
| Approval | Always by a person, with the assignment (agent, model, permission, folder, commands) in the same decision, as P2a |
| Run | One run per plan, in the same slot, with the same limits, Stop, Continue and End |
| Parent | None. P2b does not attach it to a project later; that is a new revision of a phase plan that includes it, proposed by the PM (as the use cases already say) |
| Screens | The plan screen's graph, with one to six nodes; nothing new |

**Why not run it on the PM's word.** An approved assignment is what lets an unattended paid agent start. Skipping it for
small work would make the smallest request the least controlled. The cost to the person is one approval per request, on a
plan of two nodes. If that proves too heavy in use, a standing approval is a P5 question (`create_task`), not a P2b one.

## 16.6 The task list

A new **Tasks** tab beside Inbox and Plans. One row per run: phase runs and task runs alike.

| Column | Content |
|---|---|
| Title | Plan title; for a phase, its project |
| Kind | Task or phase |
| State | Needs you, running, watching a review, stopped, finished, ended |
| Now | The current step and what it is doing ("reviewing", "waiting for the review of #47, round 2") |
| Progress | Steps passed of all; runs used of the limit |
| Since | When it last changed |

- Ordered with **needs you** first (a person's step, an approval, attention), then running, watching, stopped, finished.
- A filter for each state group and a search by title; finished runs are folded after seven days.
- A row opens the run on its plan's graph (nothing new to learn). A row that needs a person says what to do in one line and
  has the same buttons as its inbox item, or a link to it.
- The service already knows all of this (runs, steps, items); the list needs one read endpoint, `GET /api/runs`, returning a
  summary per run, with the person's pending step computed from the same table the inbox items come from.
- The P1a Waits screen stays for waits that belong to agent threads outside a run.

## 16.7 Interfaces and changes

| Where | Change |
|---|---|
| Task service, plans | Scope `task` and its validation; `until` on a wait step; the check at approval accepts `github_review` waits and still refuses `external` |
| Task service, waits | Registration kind `runner`; delivery into the runner's transition in the observation's transaction; reminder and overdue per step |
| Task service, runner | Step state `watching` (no slot); attention codes `request_not_posted`, `source_unreadable`, `closed`, `round_limit`, `overdue`; findings from a review |
| Task service, tools | `prepare_review_request` and `await_review` allowed for an attempt, bound to its run, step and round; `await_review` in an attempt records only |
| Task service, API | `GET /api/runs` (summary), the existing run view gains the wait's request, round, last check, last error |
| Web | Tasks tab; a wait step's node and detail (watching, link, round, last check, last error); the `until: merged` item |
| Core | **None expected.** An attempt's tool calls already reach the service through the tool proxy with the caller filled in; an assignment already lists the commands (`gh`). To confirm in 16.13 |
| Documents | `07-development-plan.md` row P2b; this file in the README |

## 16.8 State

```mermaid
stateDiagram-v2
  [*] --> waiting
  waiting --> ready: needs passed
  ready --> watching: request found and verified
  ready --> attention: request_not_posted
  watching --> passed: approved on head (until approved)
  watching --> merge_pending: approved (until merged)
  merge_pending --> passed: merged
  watching --> waiting: changes, sent back
  watching --> attention: closed, unreadable, limit
  merge_pending --> attention: closed without merge
  attention --> ready: person retries
```

`watching` and `merge_pending` hold no execution slot. A step that passed goes back to `waiting` if an upstream step is sent
back, as any other step (15.6); its wait is closed, and a new request is made after the new attempt.

## 16.9 Races and recovery

| Moment | Behaviour |
|---|---|
| The same review seen twice, or after a restart | The consumed ledger and the observation key make the transition happen once |
| A review arrives while the run is stopped | Recorded; applied once at Continue, in arrival order |
| A review arrives for a round that was sent back meanwhile | Ignored: the wait carries its round, and a closed wait consumes nothing |
| Head moves while the request is being posted | The request names the head it was made for; a review of another head is not a verdict |
| Service restarts | Waits are persisted; every active subject is read again at start |
| Core restarts | A watching step has no attempt, so nothing is repeated or lost |
| GitHub or the bridge is down | Last error is shown; after the error limit the step asks for attention. It resumes by itself when reads succeed |
| End during `watching` | The wait is closed, its items withdrawn; a verdict that arrives later is refused |
| Two runs ask for a review of the same pull request | Each wait has its own request id, so each matches its own marker |

## 16.10 Increments, tests and exit criteria

**Order of work** (each increment passes its tests before the next starts):

1. Task scope: plan validation, approval, run, one-run-per-plan, no parent. Smallest, and gives small work at once.
2. Review waits in a run: registration `runner`, state `watching`, outcomes, send-back text, attempts' two tools.
3. The task list: `GET /api/runs`, the Tasks tab, wait nodes.
4. `until: merged`, reminders and overdue.

**Automated (fake Core and fake GitHub; a real Core with the synthetic provider for the starred ones)**

| # | Scenario |
|---|---|
| T1 | A task plan is proposed, approved with an assignment and run; it has no parent and a second run for it is refused |
| T2 | A phase plan with a `github_review` wait is approved and runs; with an `external` wait it is refused with the reason |
| T3 | A work step records a request; the wait watches it with no attempt open, and the next step starts at approval, without waking the PM |
| T4 | A work step ends with no recorded request: the wait asks for attention (`request_not_posted`) |
| T5 | Changes requested: the target is sent back in its own session with the review text; a new commit and a new request pass the second round |
| T6 | An approval of an older head is stale; the step stays watching |
| T7 | The round limit asks for attention, and raising it continues |
| T8* | Restart of the service and of Core while watching: nothing lost or repeated |
| T9 | Stop while watching: the verdict is recorded, nothing opens; Continue applies it once |
| T10 | End while watching: wait closed, items withdrawn, a late verdict refused |
| T11 | `until: merged`: approval opens a person's item; merge passes the step; closed without merge asks for attention |
| T12 | Repository unreadable (404) asks for attention at once; network errors after the limit; recovery by itself |
| T13 | `expectedBy`: one reminder, attention a day later, and the verdict still counts afterward |
| T14 | `GET /api/runs`: order, states, the person's pending step, folded finished runs; the list agrees with the inbox |
| T15 | Two runs watching the same pull request each take their own review |
| T16* | A task plan with a work step and a check step runs end to end on a real Core |

**Operated by the owner**

| # | Check |
|---|---|
| H1 | Small work: ask the PM for a small fix, approve its task plan, see it run and finish in the list |
| H2 | A review in daily use: a work step opens a pull request, the reviewer sends it back once, then approves; the step passes without any agent being woken; the owner merges and the step finishes |

H2 uses real GitHub and the real review bridge, and H1 and H2 use a paid model: each needs the owner's approval before it
runs, as in P2a.

## 16.11 Risks

| Risk | Handling |
|---|---|
| The attempt's post is wrong (no marker, wrong head) and the agent does not notice | `await_review` verifies in the attempt and answers with an error; the wait step also verifies before it starts |
| `gh` must be among the step's commands, and it acts with the owner's credentials | The assignment screen already lists commands per step; the plan states it; the owner approves it. An attempt that cannot post ends with a result saying so and the wait asks for attention |
| One account posts both the developer's and the reviewer's items | The matching rules of P1a (13.4) are reused without change |
| A long review text in the brief | Cut at 6,000 characters with a link |
| The list is slow with many runs | Summary query only, finished runs folded; measured in T14 |

## 16.12 Decided by the owner (recommendation first)

| # | Question | Recommendation | Alternative |
|---|---|---|---|
| D1 | Does small work need a plan approval? | **Yes: a task plan, approved with its assignment** | The PM starts it on request: faster, no control over a paid start |
| D2 | `source: external` waits | **Not in P2b**; use a `human` step | A person marks "arrived" on the Tasks screen |
| D3 | Who merges | **A person; the service only observes** | A merge button that acts through the service |
| D4 | Where the list lives | **A Tasks tab beside Inbox and Plans** | Merged into the Plans screen |
| D5 | Review text in a send-back | **Kept by the service (cut at 6,000)** | The agent reads GitHub with `gh` |

## 16.13 To confirm in implementation

1. That an attempt's calls to `prepare_review_request` and `await_review` need no change in Core, only in the service's
   tool allow-list (read at the tool proxy).
2. The exact cut of the review body and whether inline review comments are included (the review's own body is the minimum).
3. Whether `gh` works unattended inside an attempt in `workspace_write` with the commands list, on the owner's machine,
   before H2.
4. The wording of the person's item for `until: merged`, and whether it needs the pull request's title.

## 16.14 Status of the decisions after review

(To be filled in when the owner reviews this document.)
