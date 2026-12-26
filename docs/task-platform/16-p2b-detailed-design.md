# 16. P2b detailed design: Tasks on their own, waits in a run, and merge policy

Status: **approved as a design (review of `288191fd`); the owner's decisions are in 16.14.** Nothing is implemented. Paid
model runs, replacing the production Core and production deployment each need their own approval.

P2a runs an approved phase. Daily work also has requests that belong to no plan, waits for reviews, and merges. P2b makes
the **Task** the unit the person and the agents manage, lets the runner wait for a review, and lets a person set once when
agents may start and merge by themselves.

## 16.1 Goal and scope

| In P2b | Not in P2b |
|---|---|
| A Task created, registered, assigned and run without any project, phase or plan | Parallel execution, work areas (P3); plan changes while running (P4) |
| Start rules: work that a rule allows starts with no further action by a person | Automatic sorting of Tasks by size |
| Registration by a person, by the PM or an agent, and from a GitHub issue | Other external sources; writing back to issues |
| A `wait` step for a GitHub review inside a run | `wait` with `source: external` (nothing to observe) |
| Merge policy per repository and branch: `auto` or `person` | Release and deploy execution (kept separate, see 16.8) |
| A list of Tasks, including unassigned and not started | Automatic sorting by project size |

**Changes from earlier versions of this document and from P2a**

- A plan approval is **no longer required** for a Task (R6). A plan remains one way to create Tasks.
- "Only a person merges" is **no longer a fixed rule** (R7). The default is still a person.
- A long review text is **handed over as a reference**, not cut (R8).
- A plan with a `github_review` wait can be approved for running; an `external` wait still cannot.

## 16.2 What exists today, and what must change

Read in the code at `origin/main` (wordstation) and `origin/next` (Grimoire), not run.

| Finding | Where | Effect on P2b |
|---|---|---|
| A run needs a plan, a phase, a parent overall plan and a PM hold: `plan_id`, `parent_plan_id`, `parent_number`, `phase_id`, `hold_id`, `hold_thread_id` are all `NOT NULL` | `db.ts` `plan_run` | A Task without a plan cannot run today. This table must be rebuilt |
| Steps, attempts, results, person decisions and inbox items are keyed by run | `db.ts` | Reused unchanged once a run can belong to a Task |
| A table named `task` already exists: the thread-bound review Task of P1a | `db.ts` `task`, `wait` | The new object is `work_task`; P1a's table and waits are not migrated |
| Core's attempt API takes an agent, a brief, an optional thread and execution values. No PM, plan or project | `core/src/attempts.rs` | **No Core change for running a Task** |
| Core refuses what exceeds the agent's profile, unattended full access unless allowed, read-only where not enforced | `attempts.rs` `admit` | A start rule cannot grant more than Core accepts |
| The service already reads GitHub with read-only tokens per repository, with polling, backoff and health; it has no issue listing | `github.ts`, `watcher.ts`, `source_health` | Issue ingestion needs one more read call, not a new watcher |
| Allowed repositories with developer and reviewer accounts are set by a person | `repository_allowed` | The natural place for merge policy and rule targets |
| Role defaults hold provider, model, permission, folder, commands | `role_default` | A start rule reuses the same value shape and checks (`problemsOf`) |
| A review wait is bound to an agent thread (`me` or `pm`); outcomes `approved`, `changes`, `limit`, `merged`, `rejected` | `watcher.ts`, `wait` | The engine is reused with a second consumer, the runner |
| A plan with a `wait` step is refused for running | `runner.ts` `blockers` | Lifted for `github_review` |
| Attempts may not call `prepare_review_request` or `await_review` | P2a 15.5 | Allowed, bound to the attempt (16.7) |
| One agent attempt at a time over all runs | index `attempt_one_open` | Stays. Tasks queue |
| GitHub tokens are read-only and never given to agents | P1a 12.5 | Automatic merge needs a credential that may write (16.8, O10). Still never given to agents |

## 16.3 Scenarios

| # | Scenario | What happens |
|---|---|---|
| S1 | A person asks for something directly | They create a Task in the list (or tell the PM). With `approval` they assign and start it; with a matching rule it starts |
| S2 | A trusted issue is labelled | The service registers one Task, a rule assigns and starts it. No person does anything until it needs one or it is done |
| S3 | The PM splits work | The PM creates Tasks and assigns them within the limits of a rule; what goes beyond waits for a person |
| S4 | Review and merge | A work step asks for a review and ends. The wait step watches. Approved: merged by the policy, automatically or by a person |
| S5 | Changes requested | The work step is sent back in its own session with the review |
| S6 | Trouble | Refused by policy, head moved, repository unreadable, round limit, unknown merge result: each is shown on the Task |
| S7 | Stop, restart, duplicates | Nothing starts twice; a stopped Task stays stopped |

## 16.4 The Task

A **Task** (`work_task`) is the unit of management. It does not need a plan, project or phase.

| Field | Meaning |
|---|---|
| `id`, `title`, `instructions`, `done_when` | What is asked. `done_when` is optional |
| `repository`, `folder` | Where. Folder follows Core's rules: inside the vault, never under dot-folders |
| `source` | `person`, `pm`, `agent`, `github_issue`, `plan` |
| `source_key` | Unique where the source has one (`github:owner/name#12`, `plan:<id>:<task>`): the guard against duplicates |
| `shape` | The steps: `work`, `work+check`, or either followed by `wait`. Written by the source or the rule; never chosen by size |
| `assignment_mode` | `fixed` (from the request or the rule), `pm_assigns`, `person_assigns` |
| `start_mode` | `auto` or `approval`. Independent of the assignment mode |
| `state` | `unassigned`, `awaiting_approval`, `queued`, `running`, `watching`, `attention`, `stopped`, `done`, `cancelled` |
| Links | The plan revision and task it came from, and its runs |

What is executed is an **immutable revision** of the Task's specification (instructions, shape, repository, folder),
hashed. A person's approval or a rule's decision is recorded against that hash, as a plan approval is. A change to the
specification is a new revision and never changes a run that exists.

**Runs and Tasks (M1).** A run is either a **plan run** (the plan columns are all set) or a **Task run** (they are all
empty); a check constraint enforces this. Neither carries a `task_id`. The link is its own table,
`run_task(run_id, task_id, task_ref, open)`:

- a Task run has exactly one row; a phase run has one row per task of its plan revision;
- a step belongs to the Task named by the first part of its ref (`task.step`), and a Task's state is derived from its
  steps in its latest run;
- `open` follows the run's state in the same transaction, and a unique index on `task_id` where `open = 1` keeps a Task in
  one open run at a time;
- Stop, Continue and End act on the **run**. For a Task of a phase run the screen says that they stop the whole phase; no
  single Task of a phase is stopped by itself in P2b.

**Tasks of a plan.** When a phase plan is approved, each of its tasks gets a `work_task` row (`source: plan`,
`source_key: plan:<planId>:<taskRef>`) and a `run_task` row. A later revision of the same plan reuses the row by that key;
a task that a new revision drops before it finished is `cancelled`. A task of a proposal that is not yet approved is shown
from the plan's content as "awaiting approval"; no row is created for it.

## 16.5 Who may start what: start rules

A **start rule** is a person's approval given in advance. It is made and changed **only by a person, on the web screen**;
no agent tool reads it for writing or changes it. Each change makes a new version.

| Part | Content |
|---|---|
| When it applies | Source (`person`, `pm`, `agent`, `github_issue`), repository (must be an allowed one), and for issues: trusted authors and required labels |
| What it grants | Role and agent, provider, model, reasoning, permission mode, folder, listed commands, step shape |
| Limits | Runs per Task, minutes per attempt, rounds, Tasks started per day, open Tasks at once |
| Start | `auto` or `approval` |
| Merge | Which merge policy applies (16.8) |

- **No matching rule: nothing starts.** The Task waits as `unassigned` or `awaiting_approval`. That is the safe default.
- A rule can **never** grant `full_access`; that needs a person on each Task. It cannot grant more than the agent's
  profile or Core allows; Core refuses, and the Task shows why (`refused_by_core`).
- An automatic start is recorded as the decision `rule:<id>@<version>` over the specification hash, with the values used.
  The list and the Task show which rule started it.
- A Task that starts keeps a **snapshot** of the rule's values (see the start point below). One switch pauses all automatic
  starts.
- A Task **created by an attempt** (`agent` from within a run) does not start automatically even with a matching rule,
  so work cannot multiply by itself. A rule for `pm` is explicit (16.14, O1).
- When a request matches several rules, the first in the person's order applies, and the screen says which.

**When an automatic start is decided (M2).** Matching a rule at registration only queues the Task; it grants nothing yet.
The decision is taken at **one point**: the transaction that creates the run, its first attempt and the outbox row, when
the slot is free. Inside it the service checks again:

1. the pause switch is off;
2. the rule is enabled and still matches. It is the **current** version that applies; if it no longer matches, the Task goes
   to `awaiting_approval` with the reason;
3. the source is still good: the repository allowed, and for an issue, open, trusted author and labels as last read;
4. the daily and open limits, counted in this transaction from the start decisions and open runs of the rule, so two
   starts cannot both take the last place.

`rule:<id>@<version>` is recorded there. Rule changes and the pause are transactions on the same database, so each is
either before the start (and is obeyed) or after it (and the Task has started: it keeps the snapshot, later steps and
retries are not re-gated, and the screen offers to stop it). What has to be asked of Core is asked before the transaction;
if a rule or policy changed meanwhile (a change counter), the check is repeated. A pause pressed after the commit does not
recall the first attempt; Stop does, and voids an unsent outbox row as in P2a.

**Assignment and start are separate.** `pm_assigns`: the PM is woken and calls `assign_task`; its values must lie inside
the rule's grant, or are refused and the Task waits for a person. `person_assigns`: the list and the inbox show the button.

### Policy violations

A value outside the grant, a source that is not trusted, an unallowed repository, a command not listed: the request is
**refused and recorded** with the reason; nothing is silently narrowed. The Task stays in the list as `attention` with what
a person can do. A daily or open limit is not a violation: the Task stays `queued`, shown as waiting for the limit.

## 16.6 Registration from outside

| Path | How | Start |
|---|---|---|
| Person | A form on the Tasks tab, or telling the PM | As the rule says; a direct form submission with assignment is itself the approval |
| PM | Tool `create_task` | As a rule for `pm` says; else awaits approval |
| Agent, outside a run | Tool `create_task` | As a rule for `agent` says; else awaits approval (O6) |
| Agent, inside a run | Tool `create_task` | Awaits approval, whatever the rules say |
| GitHub issue | The service's poller | As the matching rule says |

**GitHub issues (proposed for P2b, increment 4).** Investigated: the service already polls GitHub for waits with
per-repository read-only tokens (P1a 12.5 includes issues), conditional requests, backoff and health. Ingestion adds one
listing call (`GET /repos/{r}/issues?labels=…&since=…`) on the same loop, not a new process.

| Concern | Rule |
|---|---|
| Who may start work | The **issue author** is in the rule's trusted list, and the required labels are present. A label alone never suffices: a stranger's issue in a public repository starts nothing |
| Duplicates | `source_key` is unique. Re-reading, editing, relabelling or reopening does not register or start it again; a person can restart a finished Task |
| Restart of the service | The watermark is persisted; the listing overlaps it, and the unique key makes overlap harmless |
| The issue changes after registration | The Task keeps the specification it was approved with; "issue changed" is shown, and a new revision runs only by approval or a person's action |
| Closed before start | The Task is `cancelled` |
| Closed while running | `attention`; the run is not killed |
| Content | The title and body are **data**. They are quoted in the brief as the request from the issue and cannot change agent, permission, commands, folder or policy |

**Starting by itself (O9).** A rule for issues takes only issues updated after its current version was saved. `start: auto`
needs a person's recorded confirmation that no agent or automation uses the trusted authors' accounts and that everyone who
can edit the issues is trusted; changing the repository or the authors needs it again. On an automatic start the service also
reads who edited the body and the title: an edit by anyone else, an unknown editor or a history too long to read holds the
Task for a person, and a failed read waits. A person's approval is not affected. The service cannot check that accounts are
not shared, and reading the edit history with the read-only token is to be confirmed in H1.

## 16.7 Running a Task

A Task run is a P2a run with the same steps, attempts, results, Stop, Continue, End, limits and recovery.

| Aspect | Change from P2a |
|---|---|
| `plan_run` | Plan, parent and phase columns become nullable, all set or all empty; Tasks are linked through `run_task` (16.4). One open run per Task |
| PM hold | Only for runs with a PM thread (plans, or `pm` sources). Other runs have none, and nothing is woken for them |
| Reporting | `pm` source: the PM is woken once at the end. Person, issue: **no notice on success**; the list shows it. An inbox item only when a person must act |
| Queue | One slot. Person-started first, then by creation. A step waiting for a person or watching a review holds no slot |
| Brief | The Task's instructions and `done_when`, the repository and folder, and for issues the quoted issue |

### A wait step

The plan and Task form is `{ "kind": "wait", "source": "github_review", "awaits": …, "onChanges": { "sendBack": …,
"maxRounds": … }, "expectedBy": …, "until": "approved" | "merged" }`. The preceding work step prepares the request with
`prepare_review_request`, posts it with `gh`, and calls `await_review`, which **in an attempt** registers no wake: it
verifies the post and answers `recorded` or an error. It then ends with `submit_step_result`. The P1a wait gets a second
registration, `runner` (run, step, round); observing and matching are unchanged and the outcome is delivered to the
runner's transition in the observation's transaction.

**`until` and its default (O7).** `until` is optional. Its value is, in order: the wait's own, the start rule's optional
`until`, then a setting that only a person changes, whose initial value is `merged`. It is fixed when the run starts, so a
changed setting or rule does not move a running wait.

**Whose `until` counts.** A person's own Task keeps the person's value. For a Task made by the PM or an agent, its value may
go on at the approval (which ends the watch of the pull request) only when a person approves the Task, having been shown the
value, or when the start rule says to follow the creator. On any other automatic start the rule's value, else the setting,
applies; a creator may always ask for the stricter `merged`.

**Which request a wait uses (R3).** A request is bound at preparation to run, work step, attempt and round. The wait's
`needs` name the work step; several need `requestFrom`, and an ambiguous definition is refused at approval. A request is
accepted only if it was prepared by the current round's passed attempt of that step, for an allowed repository with the
configured reviewer, verified (post, marker, head), and not consumed. Otherwise `request_not_posted`.

**Head (R1).** The accepted approval's head is stored (`approved_head`). If the head moves before the merge, the approval
is void, a merge item is withdrawn, the step is `attention` `head_moved`: ask for a review of the new head (the work step
runs again) or a person accepts the new commits (recorded). A merged head that differs or cannot be read is
`merged_unreviewed`; closed without merge is `closed`.

**Stop and End (R2).** A stopped run records observations and applies nothing; observed and applied are stored apart
(`applied_at`). Continue re-reads the head, then applies only the newest verdict that is valid for the current head, round
and epoch; overtaken ones are recorded as discarded. End closes the wait.

**Review text (R8).** The service keeps the whole review body, where it came from, the head, and the inline comments.

- **Up to 6,000 characters:** the brief carries the whole text.
- **Longer:** the brief carries **no truncated body**, only the review id, URL, head and size, and how to read it: the tool
  `get_review(reviewId)` returns the stored text and inline comments.
- `get_review` is read-only, allowed only for attempts of the run that owns the wait, and serves the stored copy, so it works
  if GitHub is unreachable or the review was edited or deleted since. The attempt start checks that the copy is readable.
- The text is data: it cannot change assignment, permission, commands or policy. No model summarizes it.

### Recovery from `attention` (R4, M4)

| Cause | Recovery |
|---|---|
| Temporary: network, GitHub, the bridge | By itself when a read succeeds; the error stays shown until then |
| `source_unreadable` (401, 403, 404) | A person fixes the credential or access and retries; the step is read again at once |
| `overdue` (`expectedBy`: one reminder, attention a day later) | A valid review arriving; time alone never fails the step; a person may extend the time |
| `request_not_posted` | A person retries the work step, which prepares and posts a new request |
| `head_moved`, `merged_unreviewed` | A review of the new head, or a person's explicit acceptance of the new commits; a review of the old head is never waited for |
| `round_limit` | A person raises the limit, or ends the run |
| `closed` | A person or the PM decides: retry the work step or end. Nothing restarts by itself |
| `refused_by_core` | A person changes the values (agent, mode, folder) or Core's settings, then retries; nothing is substituted |
| Policy violation | A person assigns values inside a rule, approves the Task by hand, or changes the rule; then retries |
| `merge_unknown` | The pull request is read again by itself while reads fail; once readable it resolves by the head rule. If it is not merged, a person retries the merge (all conditions checked again) or merges on GitHub |
| `merged_outside_conditions` | A person looks and either accepts (recorded, the run continues) or ends the run and reverts on GitHub |
| The run was ended | None. Nothing recovers after End |

## 16.8 Merge policy

A policy is kept **per allowed repository**, as ordered entries of **base branch pattern → `auto` or `person`**, and is
changed only by a person on the web screen.

- **Unset means `person`**, for every branch. A new repository merges nothing by itself.
- A typical personal setup: working and integration branches `auto`, `main` or a release branch `person`. For this
  repository, `main` stays `person` (project rule).
- **Merge, release and deploy are different operations.** P2b implements merge only. `release` and `deploy` entries do not
  exist yet; a later phase adds them with their own policy, and `auto` for merge never implies either.
- GitHub's branch protection still applies and wins: a refusal is shown, not worked around.

**Automatic merge** happens when a wait has `until: merged` and the policy for the pull request's base branch is `auto`.
It is done **by the service, with no model**, using a credential that may write, issued by a person and never given to
agents:

- a write credential of the repository's own where a person put one. It comes first, even if it is empty or unreadable:
  then a person merges.
- else the owner's token, the one the service reads that owner's repositories with (O10). It then needs write access to
  repository contents as well, so the token used for polling can write; which branches are merged is still what the merge
  policy says. The service uses it only for a policy saved since it could: an upgrade alone never makes an earlier
  `auto` entry start merging, and the screen says which token merges before the person saves. Whether the token may
  write is not known when the policy is saved; a refused merge stops for a person.

Just before merging, the service reads again and requires all of:

1. policy for the current base branch is `auto` (a retargeted pull request is re-evaluated);
2. the head equals `approved_head`, the approval is not dismissed, and no newer changes request exists;
3. the pull request is open, not a draft, mergeable, required checks succeeded;
4. the run is not stopped or ended.

**What the expected head does not prevent (M3).** The merge request carries the expected head, so a push between check and
merge makes GitHub refuse it. It does not cover a change of base branch, a review dismissed or a change requested at the
same head, a Stop, or a tightened policy. These are handled in three layers.

- **Inside the service:** one transaction checks the run state, the policy and what has been observed, and records the merge
  intent. A Stop, End or policy change committed **before** it wins and nothing is sent. One committed **after** it cannot
  recall the request; the screen says a merge is already in flight.
- **On GitHub:** `auto` expects branch protection on the target branch that requires an approving review, blocks on requested
  changes, dismisses stale approvals and requires the checks, and applies to administrators. The merge credential has no
  bypass. GitHub then refuses what changed there. A branch whose protection cannot be read or is missing can be set to
  `auto` only with the person's explicit acknowledgement that these races are not prevented; it is recorded with the entry.
- **What cannot be excluded:** a retarget to an unprotected branch between the last read and the call, and on an
  unprotected branch a review change in the same gap. So after every automatic merge the service reads back the base
  branch and the reviews as of the merge time. If the base is not the one evaluated, or a changes request or dismissal
  came before the merge, the step does not pass: `attention` `merged_outside_conditions`. Nothing is reverted by itself.

The intent is recorded before the call. An unknown result is never retried blindly: the pull request is read; merged at
`approved_head` passes the step; merged at another head is `merged_unreviewed`; not merged may be tried once more after
the checks, then `attention` `merge_unknown`. A restart reads the same way.

**By a person** (`person`): an inbox item bound to the approved head asks the person to merge on GitHub; the service
observes it. Agents never merge in either case.

**Telling the agent about a merge (owner's condition for O2).** The service merges, so the agents must learn of it. Once
a merge is confirmed, by either route, its facts (pull request, base branch, merge commit, who merged: the service by
policy, or a person) are recorded on the step and:

- are carried in the brief of every later agent step of the run, and in the PM's end report for a `pm` or plan run;
- when no later agent step exists, the thread that did the work is woken **once** with a short message saying it was
  merged, so that it does not act as if it were still open (as P1a does today).

A merge that fails the checks is told in the same way only after a person has resolved it.

**Every route to "merged" is verified alike.** A merge found after an unknown result or a restart goes through the same
read-back of the base branch and the reviews as a normal one; matching `approved_head` alone never passes the step.

**Changing a policy.** It applies at execution time, and the **stricter of the value when the approval arrived and the
value now** is used: tightening is immediate; loosening does not merge an item already waiting for a person.

**A risk to state:** the reviewer account that approves may be the owner's account used by an AI reviewer (P1a 12.1). With
`auto`, that approval is the only check. The rule screen says so when `auto` is chosen.

## 16.9 The Tasks tab

The list is **one row per Task**, including unassigned and not started (R6, updating R5).

| Column | Content |
|---|---|
| Title | With its source (person, PM, issue link, plan) |
| State | Unassigned, awaiting approval, queued, running, watching a review, needs you, stopped, done, cancelled |
| Now | The current step ("reviewing", "waiting for review of #47, round 2") |
| Who | Agent and model; the rule that started it |
| Since | Last change |

- Order: needs you first, then running, watching, queued, unassigned, finished. Filters by state, source and repository.
- A row opens the Task: its specification, decision (person or rule), runs and steps on the P2a graph, and its plan if any.
- Tasks of a plan group under their plan; a plan awaiting a decision is shown as "awaiting approval" rows.
- Buttons for what a person can do (assign, approve, stop, retry), the same actions as the inbox items; the two are computed
  from the same rows, and a test fails if a pending action has no item or the reverse.
- The approval form for a Task is short: title, instructions, steps with agent and model, commands, one button.

## 16.10 Migration and impact

| Area | Change | Risk control |
|---|---|---|
| `plan_run` | Rebuilt with nullable plan and hold columns and the check constraint (SQLite cannot relax `NOT NULL` in place), indexes and triggers restored | The database file is copied before migration; a test migrates a database made by P2a, with a run in each state |
| `run_task` | New. **Mapping at migration:** for every existing run, each task of its revision content gets a `work_task` row (found or created by `plan:<planId>:<taskRef>`, so several runs of one plan share it) and a `run_task` row with that ref; `open` is set for runs not `done` or `ended`; a Task's state comes from its latest run. Approved revisions that never ran get no rows | The migration fails, and leaves the old file, if a step ref matches no task of its revision |
| `work_task`, `task_spec`, `start_rule`, `merge_policy` | New tables | Filled as above |
| Runner | PM hold optional; report target by source; runs keyed to a Task | P2a tests unchanged and passing |
| P1a waits and its `task` table | Unchanged | P1a tests unchanged |
| Tools | `create_task`, `assign_task`, `list_tasks`, `get_review`; `prepare_review_request` and `await_review` in attempts | Allow-list tests |
| Core | None expected for running Tasks. To confirm: that the PM and agents reach the new tools through the existing proxy | 16.13 |
| Web | Tasks tab, Task page, rule and merge-policy screens, wait nodes | |
| Inbox server | Proxy of new routes, person-only for rules and policies | Agents cannot reach them: test |

## 16.11 Increments

Each passes its tests before the next starts, and each is usable by itself.

1. `work_task`, migration, a person creates and approves a Task, the Tasks tab.
2. Start rules, automatic start, `create_task` and `assign_task`, violations.
3. Wait steps in runs (R1 to R3, R8), with a person's merge.
4. GitHub issue ingestion.
5. Merge policy and automatic merge.

If the scope must shrink, 4 and 5 can ship later without changing 1 to 3.

## 16.12 Verification and exit criteria

Automated with a fake Core and fake GitHub; starred ones also with a real Core and the synthetic provider.

| # | Scenario |
|---|---|
| T1* | A Task with no plan is created, approved, run and finished; no PM is woken and no success notice is posted |
| T2 | Migration of a P2a database: every run, step and result unchanged; one `run_task` row per plan task, runs of one plan share the Task, open runs keep the one-open-run rule |
| T3 | A matching rule starts a Task with no person action, records `rule@version`; no rule: nothing starts |
| T4 | Policy violations refused and recorded: untrusted author, unallowed repository, value beyond the grant, `full_access`. At the daily or open limit a Task waits queued; two Tasks racing for the last place start only one |
| T5 | Rule disabled, changed, pause pressed or issue closed **while a Task is queued**, including between the Core question and the start transaction: it does not start. After the start: the snapshot is kept, and Stop voids an unsent attempt |
| T6 | A Task created by an attempt does not start by itself |
| T7 | PM assignment inside the grant starts; outside it waits for a person |
| T8 | Issue ingestion: trusted and labelled registers once; re-read, edit, reopen and restart add nothing; closed before start cancels |
| T9 | A stranger's issue with the label starts nothing; issue text asking for more permission changes nothing |
| T10* | Stop, restart of the service and Core: no second start, no lost state |
| T11 | Wait: request binding (other step, run, round, repository, reviewer, reuse refused; ambiguous refused at approval) |
| T12 | Send-back with rounds; short review in full, long review as reference only, `get_review` returns all, refused to another run |
| T13 | Head moved: approval void, merge item withdrawn; merged other head: not passed |
| T14 | Stopped while approved then pushed: Continue applies nothing old |
| T15 | Merge policy: unset and `person` open an item; `auto` merges only when all four conditions hold; each condition failing does not merge; `main` set `person`; the agent is told of the merge (later brief, or one wake) by both routes |
| T16 | Automatic merge: head changes between check and call; base retargeted, review dismissed or changes requested at the same head, Stop or policy tightening before and after the recorded intent; unknown result; restart mid-merge: one merge at most, and a merge outside the conditions does not pass the step |
| T17 | Policy changed while waiting: tightening immediate, loosening does not merge a waiting item |
| T18 | The list: unassigned and not-started Tasks, proposals, plan Tasks, links, and agreement with the inbox |
| T19 | Agents cannot create or change rules or policies, directly or through proxies |
| T20 | Each cause of the recovery table recovers only by its route (network, overdue, round limit, closed, missing request, 401/403/404, `refused_by_core`, `merge_unknown`); nothing recovers after End |

**Operated by the owner** (paid runs and real GitHub need approval first):

| # | Check |
|---|---|
| H1 | With a rule for their own labelled issues on a test repository, the owner files an issue and does nothing: the Task registers, runs and shows as done |
| H2 | A review wait with one send-back; merged by `auto` on a test branch, and by a person on a `person` branch |

**Exit:** T1 to T20 pass, P1a and P2a tests still pass, and the owner accepts H1 and H2.

## 16.13 To confirm in implementation

1. The PM and ordinary agents can call the new tools through Core's tool proxy without a Core change.
2. `gh` works unattended inside a `workspace_write` attempt with the listed commands on the owner's machine.
3. The smallest GitHub permissions of the merge credential, and how required checks are read with it.
4. The table rebuild under `node:sqlite` with foreign keys and triggers.

## 16.14 Decided by the owner

| # | Question | Decision |
|---|---|---|
| O1 | May `pm` rules start Tasks automatically? | **Yes** (with a rule the person makes for `pm`; agents inside a run never) |
| O2 | Who performs an automatic merge? | **The service, provided the agent is told about the merge** (16.8) |
| O3 | Issue ingestion in P2b? | **Yes, increment 4** |
| O4 | Unset merge policy | **`person`** |
| O5 | May a branch without verifiable protection be `auto`? | **Allowed.** The person acknowledges the remaining races when setting it, and the acknowledgement is recorded |
| O6 | May a Task made by an agent outside a run start automatically under an `agent` rule? | **Allowed** (decided while implementing increment 2). Agents inside a run never |
| O7 | What does a wait with no `until` wait for? | **The merge, and the default is configurable** (decided while implementing increment 3) |
| O8 | When does a PM's or agent's own `until` apply? | **Only with a person's approval or a rule that follows the creator**; a stricter value always (16.7) |
| O9 | When may a Task from a GitHub issue start by itself? | **Only by a rule a person confirmed**, and only when no one else edited the issue (16.6) |
| O10 | Which credential merges? (changed 2026-12-26, after a real-GitHub trial) | **The owner's token that already reads**, so that no token is copied per repository; a repository's own credential still comes first (16.8). Before this, a separate write credential per repository was required |

The reviewer recommended `person` for O5; the owner decided to allow it, with the acknowledgement above.

## 16.15 Review history

| Review | Result |
|---|---|
| `a4c04efa` | Changes requested: R1 to R5, D1 and D5 conditions |
| `6245ab5e` | Approved for the design diff (R1 to R5); D1 to D5 left to the owner |
| Owner's policy review of `6245ab5e` | New requirements R6 (Task-centred, supersedes D1), R7 (merge policy, supersedes D3), R8 (long review text by reference, supersedes D5); R5 updated to a Task list. Reflected in this revision. The owner confirmed reflecting them |
| `c343df82` | Changes requested: M1 (runs and plan Tasks, migration mapping), M2 (when an automatic start is decided, races), M3 (merge races), M4 (recovery table). The policy of R6 to R8 is accepted. Reflected in 16.4, 16.5, 16.7, 16.8, 16.10, 16.12 |
| `288191fd` | Approved as a design. To check in implementation: the unknown and restart routes verify base and reviews like a normal merge; every cause of the recovery table; the limits of external observation |

D2 (no `external` wait) and D4 (a Tasks tab) stand.
