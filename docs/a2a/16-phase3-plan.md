# 16. Phase 3 plan: Scheduler and Collaboration Policy

Status: **complete and approved** by the final review of `d0e180eb` (section 8). The plan was approved with conditions
by the review of `0a951dfa`; the conditions are in the milestones and section 4.
M0 to M6 are built in order without a separate approval between them, unless a significant architecture, security or
lifecycle decision is needed or an exit criterion cannot be met. Final Phase 3 review follows M6.

Branch `feat/a2a-phase3`, from the approved Phase 2 head (`6fbb1b54`: the reviewed `c6b43373` plus the closure
record). `next` had no commit that this head lacks when the branch was made. The design is
[05](05-task-and-event-lifecycle.md) and [06](06-collaboration-policy-design.md); this plan says what of it exists,
what is built in which order, and when each part is done.

Unchanged rules: one Rust Core, one task model, event store, scheduler, outbox and runtime for every collaboration
style; TypeScript presents and integrates and does not schedule; deterministic and synthetic-provider tests only, no
paid run without a new authorization; no merge into the production branch; no external A2A transport or Phase 4 work.

## 1. Where Phase 3 starts

Read from the code at the branch point.

| Area | Exists | Missing |
|---|---|---|
| Waits | `task_waits` with kinds, a required deadline, `wake_assignee` / `escalate` / `fail_task`, expiry on each pass, recovery at start | Nothing in production registers one. The `inbox_answer` kind looks at run questions (`local_inbox`), not at `ask_human` items. One 24 h cap; no reminders |
| Escalation | Durable, idempotent delivery of a person item through the inbox | No escalation for an unanswered question |
| Groups, dependencies | `hold_reason` and the start-held action | No group or dependency tables |
| Synchronization | `immediate` | `any`, `all`, `manual`, debounce (refused at publication) |
| Routing, notification | `notification.*` per event; one-step `routing.on_complete` to an agent id | A role as target, inheritance for chains, failure handling over a chain |
| Budgets | `spawn_budget`, `max_usage`, role `max` for `start_thread`, stall and recovery limits, `root_budget` over recoveries | `max_parallel_tasks`, `max_retries`, `task_deadline_ms`, `max_wait_ms`, `max_children` (refused at publication) |
| Delegation depth | Core's limit of 2, checked when `parentTaskId` is given | Not checked otherwise, so a chain of delegations is unbounded. `max_delegation_depth` cannot be published |

## 2. Order of work

The review's sequence, with one proposed addition: **milestone 0** comes first because the unbounded delegation
chain is open today and groups and routing would widen it.

Each milestone ends with its exit criteria met, the local regression gate run, the implementation and tests pushed, and
a short report of results, deviations and remaining risks.

### M0. Delegation lineage (small)

Core derives the lineage of a new task from the caller's execution context. What the agent names is not authoritative.

Exit:

1. Omitting `parentTaskId`, or giving a misleading one, does not bypass a delegation limit.
2. `start_thread` and `delegate_task` enforce the same constraints.
3. Root identity and depth survive restart.
4. A caller whose task is ambiguous is refused; it never silently starts a new root.
5. Concurrent delegations cannot exceed a limit.
6. Recursive delegation cycles are refused. Messages in both directions between two agents stay allowed.
7. A thread working on no task still starts a root task.

Full root-budget accounting is M5.

### M1. Durable waits, deadlines, recovery, escalation

* A question asked with `ask_human` on a task thread registers one wait per inbox item, in the transaction that
  keeps the item. Several open questions are several waits.
* Each answer delivered satisfies its own wait and may resume the task; the other questions stay registered. A turn
  that ends with a question still open returns the task to `INPUT_REQUIRED`.
* An answer that arrives during a turn is kept and delivered without a second turn on the thread; answers are merged
  into one resumed turn where practical.
* A local transaction does not cover the inbox server. Registration, reminder, escalation, answer and withdrawal go
  through durable outbox actions, idempotent and reconciled after a crash.
* While the inbox server cannot be read no task is failed, and a prolonged outage is shown as an infrastructure
  problem; it is never a silent endless wait.
* A human wait goes: reminder, repeated a bounded number of times, then escalation, then `FAILED` with
  `grimoire.reason = "unanswered"`. `human_wait: no_expiry` only turns off the failure: reminders stay bounded and
  escalation still happens. A reminder and a deadline check need no model call.
* Before any expiry action Core asks the inbox server for the item's state. An item answered but not yet delivered
  (Obsidian closed) is not reminded about, escalated or failed; if the server cannot be read, the action waits.
* Cancelling a task cancels its waits, withdraws its open items and prevents further automatic wakes. A person can
  cancel a waiting task from the plugin.
* An explicit Stop on a turn that works on a task **cancels** it, started or delegated. Closing a tab or a chat,
  restarting the plugin or losing a UI observer is not a Stop.
* A chat reopened during such a turn shows it running and offers Stop.

Defaults (approved), in Core configuration; a role may only shorten them: first reminder after 24 h, then every 24 h,
at most 3; escalate after the third; fail at 7 days.

Exit (deterministic, with an injected clock and a fake inbox server):

1. Every question of a task thread has an active wait with a deadline, and no other thread gets one.
2. Reminder, escalation and failure each happen once, at their time, with no model call for a reminder.
3. A crash at each point of register, remind, escalate, expire and answer, then restart: no lost and no duplicated
   reminder, escalation, wake or withdrawal.
4. Two open questions: answering one leaves the other's wait; the task ends `INPUT_REQUIRED` or `WORKING` as above.
5. Answer racing expiry, and answer while Obsidian is closed: the answer wins.
6. Cancel of a waiting task: waits cancelled, items withdrawn, a later answer changes nothing.
7. In real Obsidian with the fake worker: cancel a waiting task, reopen a running chat, Stop for both task kinds.

### M2. Task groups and dependencies

Groups with sealing (doc 06 section 5), a batch form on the delegating tools that seals at creation, `task_dependencies`
with cycle rejection, and release or cancellation of held tasks. How a failure propagates to dependants and group
members is stated explicitly.

Exit: **T7**; a dependency cycle is refused; a failed dependency cancels its dependants once; membership and holds
survive restart.

### M3. Synchronization: immediate, any, all, manual

`any` does not cancel the remaining tasks. Completion synchronization is separate from exceptional notification:
failures and actionable input or authorization requests are never hidden by it, and an agent with nothing to do is not
woken unless a policy asks for that.

Exit: with `all`, N members give one requester wake; with `any`, one wake at the first; `manual` none; priority events
(failure, input, authorization) wake once per member and event; wakes within the debounce merge; each holds across a
restart. Every earlier Phase 2 scenario behaves as before under `immediate`.

### M4. Routing and notification

A role as routing target, resolved by Core; inheritance of workflow owner, root identity, authorization and lineage;
notification targets of doc 06 section 6. Routing cycles and duplicate routed tasks are prevented.

Exit: **T9** (a four-stage chain wakes the owner once; a failing stage reaches the escalation target); a routed task
is created at most once; a forbidden target is dropped and escalated, and `person` is never blocked.

### M5. Execution budgets and bounded retries

`max_parallel_tasks`, `max_retries`, `task_deadline_ms`, `max_wait_ms`, and a root
budget that counts tasks created as well as recoveries. Enforcement is atomic under concurrent creation; retries and
routing never reset a root budget; no policy field is accepted that is not enforced.

Exit: **T8** extended to each field; each limit is accepted at publication only once enforced; a limit tightened
mid-task applies at the next action; every retry and every delegation loop ends in a recorded refusal or an
escalation.

### M6. Collaboration scenarios

Hierarchical, waterfall, agile, peer to peer and a mixed configuration, each as policy and tool calls only.

Exit: each runs end to end in Rust with a fake runtime and in real Obsidian with the fake worker; **T10** for peer
messaging; no progress report wakes anyone; no scheduler branch names a style.

## 3. Exit criteria of Phase 3

1. M0 to M6 exit criteria met, each with its tests.
2. The five styles run on one scheduler; changing style changes policy only.
3. `all` synchronization works, progress causes no wake, and no delegation chain or retry is unbounded.
4. No human wait can stay open without reminder or escalation, except under an explicit `no_expiry`.
5. Restart at any point neither loses nor repeats a wake, notification, escalation or task creation.
6. Full local gate: Core unit, `a2a.rs` and contract tests (`--test-threads=4`; the default-parallel suite is not
   claimed), plugin unit and integration, typecheck, lint, release build.
7. Trusted-local boundary unchanged and documented; no new surface for untrusted callers.
8. A report stating what was built, checked and left open. A paid evaluation only if separately authorized.

## 4. Decided by the plan review

| | Decision |
|---|---|
| M0 before the waits | Approved |
| Human waits | Reminder after 24 h, then every 24 h, at most three, then escalation; `FAILED` (`unanswered`) at 7 days; configurable |
| `no_expiry` | No automatic failure; reminders stay bounded and escalation happens |
| Explicit Stop on a delegated task | Cancels it, as for a started task |
| Several open questions | One durable wait each; each answer may resume; no concurrent turns |
| M6 | No scheduler code specific to a collaboration style |

Not authorized: paid execution, production merge, external A2A transport, Phase 4.

## 5. Not in Phase 3

External A2A transport, agent cards and authentication for outside callers (Phase 4 and 5); further token tuning of
progress reports (tracked, not blocking); paid runs.

## 6. Progress

### M0: done

Core now says where a delegation stands (`a2a/lineage.rs`): under the task the calling run is about (the wake that
started it, or the answer that resumed it), else under the one task the thread is serving, else it is a root. A
woken requester's new delegation stands beside the one it was woken about. What the agent names is checked and only
counts where Core's records say nothing. `tasks.parent_task_id` keeps the chain. `start_thread` and `delegate_task`
go through the same check, and the role limits are now checked and counted inside the transaction that creates the
task.

Exit criteria met, each by a test: omitted and misleading parent, both tools, restart, ambiguous caller refused,
eight concurrent delegations against a limit of one, cycle refused with messages still allowed, root for a thread on
no task. Gate at this milestone: Core unit 135 passed (1 ignored), `a2a.rs` 27, contract 99 (`--test-threads=4`).

Deviations:

* **A cycle is judged by role as well as by agent.** `start_thread` makes a new agent each time, so only the role can
  show a loop. A role therefore cannot delegate to its own role, or back to any role above it, even within the depth
  limit; doc 06 section 3 had allowed bounded self-reference.
* The design's "role `max` is not held for `delegate_task`" was wrong: it was already held. Now also atomic.

Remaining risks: a thread serving two or more tasks can delegate only from a run Core started for one of them; tasks
made before this change have no recorded parent; a routed stage counts one level deeper than its source, which M4
must revisit so that a long chain can still delegate.

### M1: done

A question asked from a task's thread now has a wait, kept in the transaction that keeps the item
(`a2a/human.rs`, table `human_waits`). Defaults: a reminder every 24 h, three at most, escalation a step after the
third, `FAILED` / `unanswered` at 7 days. `PUT /a2a/settings/human-wait` changes them; a role may shorten the wait
with `human_wait.fail_after_ms` or set `human_wait: no_expiry`. Reminders and withdrawals go through the inbox
queue that already retries; a task fails only after the server has accepted the question's withdrawal, which it
refuses once an answer is recorded. A thread's background state reports a waiting task, and its chat shows it with
**Cancel task**. A chat opened again shows a turn still running behind it, with Stop.

Exit criteria: 1-6 by tests with an injected clock and a fake inbox server (`a2a/tests_human.rs`, `tests/a2a.rs`);
7 in real Obsidian with the fake worker (`scenarios/waiting-and-stop.js`): cancel a waiting task, reopen a running
chat, Stop. Gate: Core unit 143 passed (1 ignored), `a2a.rs` 29, contract 99 (`--test-threads=4`), plugin unit
11250 passed, integration 239, typecheck, lint, release build.

Deviations:

* **A Stop is named by the plugin** (`POST /runs/{id}/cancel?stop=person`). Without it the route ends a run and
  leaves the task, so ending a run for any other reason cannot cancel work. An older plugin keeps the old
  behaviour.
* **Stop on a delegated task from a chat was not run in Obsidian:** its thread belongs to Core and has no chat.
  Covered by the Core test.
* A question the person dismisses without answering is escalated once and no longer waited for.
* Registration uses the inbox queue and escalation the existing outbox action, not a new outbox kind for each step.

Remaining risks: an escalation raised for another reason (authorization required, a task failing) still has no
deadline of its own; reminders and expiry do not run while managed tasks are paused; the inbox outage is shown only
on the waiting task's chat; reminders were checked against the fake server, not against wordstation.

### M2 and M3: done

`a2a/groups.rs` holds `task_groups`, `task_group_members` and `task_dependencies`. `delegate_task` takes `groupId`,
`sync`, `failFast` and `dependsOn`; `delegate_tasks` makes up to 16 tasks in one transaction as a sealed group, with
`after` for the order inside the list; `seal_group` seals one filled task by task, and a group nobody seals is sealed
60 s after its last task. A role's `synchronization.default` and `wake.debounce_ms` are now enforced, so they are
accepted.

**How a failure spreads.** A dependency that ends `FAILED`, `REJECTED` or `CANCELED` cancels what depends on it,
down the chain, with reason `dependency`. A group spreads nothing unless `failFast`, which cancels the other members
when one fails or is rejected. A success never cancels anything. The requester gets one wake for the failure, and it
lists what was cancelled with it.

**What synchronization does not hold back.** Failures, rejections, requests for input and cancellations by others
wake as before; a request for authorization goes to the person as before. Only the news of a completion waits.

Exit criteria, by deterministic tests (`a2a/tests_groups.rs`, one end to end in `tests/a2a.rs`): all, any, manual,
sealing, the deadline, dependency release and failure, debounce, and state across a restart. A cycle cannot be made:
a task may wait only for tasks that already exist or come earlier in its list, and never for one it is part of.
Under `immediate`, the earlier scenarios pass unchanged. Gate: Core unit 153 passed (1 ignored), `a2a.rs` 30,
contract 99 (`--test-threads=4`), plugin unit 11250 passed, integration 239, typecheck, lint, release build.

Deviations from document 06:

* `all` is satisfied when every member has **ended**, not when every member has completed: otherwise one failure
  would keep the finished results from ever being announced. With nothing completed there is no group wake, because
  each end was already told.
* A canceled member counts as ended.
* `required_states` and `priority_events` are fixed, not configurable, and a policy that names the second is rejected.
* A dependency cycle is excluded by construction, so there is no separate check over the graph.

Remaining risks: not run in real Obsidian or with a real provider; a dependent's assignee is given the result of
what it waited for, which shares that text with another role; dependencies cancelled by the requester's own
`cancel_task` wake nobody; a dependent that the dependency rule cancels is not escalated to the person.

### M4: done

A role's `routing.on_complete` names the next stage by `assigneeAgent` or `assigneeRole`, with an optional
`instruction`. Core picks the agent of a role (same project first, then the fewest open tasks), gives it the
instruction, the earlier brief and the last result, and keeps the root, context, workflow owner and requester. A next
stage stands at the depth of the finished one, so a long chain does not use up delegation depth. A stage that hands on
wakes nobody; the last one does. A group waits for the chain, not for its first stage. `notify:agent:<id>` is told
only where the assignee may message that agent; otherwise it is escalated.

A rule that returns to an agent or role already in the chain, names a role the finishing stage may not delegate to,
or finds no live agent makes nothing and is escalated to the person.

**Behaviour change:** before, a routing completion also woke the requester. A role that names
`notification.completed` still hears of every stage.

### M5: done

| Limit | Where it is enforced |
|---|---|
| `root_budget` | tasks made below a root plus recoveries, counted in the transaction that adds one (default 20) |
| `max_parallel_tasks` | open tasks the agent has asked for, checked with the other role limits at creation |
| `task_deadline_ms` | at creation and on every pass, so a limit published later applies; the task fails `deadline` and its run is stopped |
| `max_retries` | how often a start that failed is tried again, at most the default five |
| `max_wait_ms` | the longest process wait that can be registered |

A refused delegation is recorded (`a2a_refusals`). Gate after M4 and M5: Core unit 161 passed (1 ignored), `a2a.rs`
30, contract 99 (`--test-threads=4`), plugin unit and integration, typecheck, lint, release build.

Deviations: document 06's `previous_assignee` and `root_requester` targets are not added; a next stage receives the
last result as text, not `referenceTaskIds`, because it may not read the earlier task; no agent tool registers a
process wait, so `max_wait_ms` binds only the registration point.

The three risks recorded here (a group never satisfied after a failed routing rule, a dependency released by a
first stage, 20 as a fixed ceiling) were raised by the final review and are corrected below.

### M6: done

The five styles run on one scheduler and differ only in what is published.

| Style | Configured by | Manager woken |
|---|---|---|
| Hierarchical | one `delegate_tasks` group | once, when both pieces end |
| Waterfall | `handoff_to` in the developer's role | once, after the last stage |
| Agile | `wake_debounce_ms` in the manager's role, separate tasks | once for both completions |
| Peer to peer | the developer's role may delegate to QA; `message_task` | once; the two agents' exchange does not reach it |
| Mixed | a group whose one member hands on | once, with every result |

In Rust each runs through the real Core with the synthetic provider and tool calls (`tests/a2a.rs`, `style_*`); T10 is
the peer test. In real Obsidian with the fake worker, set up by role notes (`scenarios/styles.js`): one manager wake
in each, 11 tasks all completed, no refused call. No scheduler code names a style.

**Role notes** gained `handoff_to`, `handoff_brief`, `group_sync` and `wake_debounce_ms`. Registering a role thread now
publishes the policy of **every** role it can reach, not only its own, and a role that may delegate is told whom in the
instructions Core's sessions read. So a delegated agent can delegate as its own note says, within depth 2 and the
budgets; before, it could not.

Defects found and fixed here: a task whose delegated pieces had all ended could stay `WORKING` for ever; an answer to
a question woke nobody unless the asker was waiting for input (`message_task` has the intent `answer`).

### Corrections after the final review (P3-01 to P3-05)

**P3-01, routing chains.** A stage's state says how the stage ended; the chain's outcome says how the work ended
(`a2a/chains.rs`, table `task_chains`). A next stage that cannot be made (forbidden target, no live agent, a cycle, an
exhausted budget, exhausted retries) records the chain as `FAILED` with a `routing:` reason. The finished stage stays
`COMPLETED`. The requester gets one failure notice saying the work was not handed on, the person gets the escalation,
the group counts the member as ended and fails fast if it asks to, and dependents are cancelled. The record is made in
one transaction from what is stored, so a restart repeats nothing. `get_task` shows a chain that goes beyond its task
in `grimoire.chain`. A group's member stays the first stage; before, membership moved to each new stage.

**P3-02, dependencies.** A dependency waits for the outcome of the whole chain that starts at the task it names. It is
released only when the last stage completes with nothing more to hand on. A chain that fails at any stage, cannot be
handed on, or is cancelled, cancels its dependents; a new task that names it is refused with `dependency_ended`.
Cancelling a finished stage of unfinished work cancels the open stage, or stops the next one from being made.

**P3-03, budget ceiling.** `PUT /a2a/settings/root-budget {"ceiling": n}` with Core's token sets the ceiling of every
tree, 1 to 10000; 20 where nothing is set. A thread's key does not open it. Roles only lower it. Creation and recovery
are counted against it inside the transaction that adds one. There is no setting for it in Obsidian.

**P3-04, compatibility.** `/version` now carries `capabilities` (`tasks.v3`) and `toolServer` (`ok`, `outdated` with
the missing tools, or `none`), which Core learns by asking the tool server on disk (`--capabilities`).

| Older part | How it is found | What is said |
|---|---|---|
| Core | the plugin finds no `tasks.v3` | notice at start and in the Core settings row |
| Tool server | Core asks it | the same, naming `npm run build:core-tools` |
| Plugin | a role note is published without the client header | a `warning` in the answer to `delegate_task` and `delegate_tasks`, for the agent to relay |

**Deploying.** The three parts are built from one commit and replaced together:

1. `cargo build --release` in `core/`.
2. `npm run deploy` (builds the plugin and the tool server, and copies the plugin into the vault).
3. Stop Core, put the new binary in place, start Core; reload the plugin in Obsidian.
4. Check that Settings, Grimoire Core shows Running with no warning after it.

**P3-05, real wordstation.** `scenarios/human-wait.js` and `.check.js` in the isolated evaluation vault, against the
test wordstation with a fake worker and shortened times (40 s reminders, 180 s expiry), Core restarted in between.
Three questions were asked. The one left to expire got two reminders, the other two got one before they were
answered or cancelled. One escalation was sent, for the unanswered one; it failed `unanswered` and its question and reminders were withdrawn; an answer before expiry was delivered once and
the task completed; a cancelled task's question was withdrawn; nothing was sent twice. The escalation item stays in the
inbox after the task has ended.

**Found while correcting.** Two tasks waiting on the same one were released only one: both release actions had the
same identity. A role's `max_stall_resumes` and `max_recovery_total` were accepted but not applied to running tasks.
Both are fixed and tested.

**Scope of waiting, as it stands.**

* Only a thread the plugin started (`start_thread`) has `ask_human`. A delegated task's thread does not; it reports
  `INPUT_REQUIRED` to its requester.
* An escalation for authorization, a failure or a failed action has no deadline of its own. The task's deadline
  (`task_deadline_ms`, none unless a role sets it) and cancellation by the operator still apply.
* While managed tasks are paused, Core starts nothing: no reminder, escalation or expiry, no group seal deadline and
  no task deadline runs. Cancelling works. They run again on resume.
* While the inbox server cannot be reached, a question's reminders and expiry do not advance, because a task fails
  only after its question is withdrawn. The outage is shown on the waiting task's chat and nowhere else; a task
  deadline and cancellation still apply.

## 7. Phase 3 report

Exit criteria of section 3:

1. M0 to M6: met, each with its tests.
2. Five styles on one scheduler: met.
3. `all` synchronization, no wake for progress, bounded delegation and retry: met.
4. No human wait without reminder or escalation: met for questions asked from a task's thread. An escalation raised
   for another reason has no deadline of its own.
5. Restart neither loses nor repeats: covered by restarts in the deterministic tests. Not every step was interrupted
   inside its transaction.
6. Local gate after the corrections: Core unit 170 passed (1 ignored), `a2a.rs` 39, contract 99
   (`--test-threads=4`; the default-parallel suite is not claimed), plugin unit 11255 passed (8 skipped),
   integration 239 passed (231 skipped), typecheck, lint, release build. The first unit run had one failure, in
   `deliverInboxAnswer.test.ts` (T-109), which these changes do not touch; that file then passed three times alone
   and the whole unit suite passed on the next run, so it is taken to depend on timing
7. Trusted-local boundary unchanged: the new routes are behind a thread's key, the new settings behind Core's token.
8. No paid run, no merge, no external transport, no Phase 4.

In real Obsidian after the corrections: the five styles (one manager wake each), a next stage that cannot be made
inside a group, and the waiting check above. In the broken case the manager is woken twice, once for the failed
hand-over and once for the group, and each wake carries both members' outcomes.

Accepted deviations (final review): `all` resolves when every member has ended; routing suppresses the requester's
wake between stages; stages add no delegation depth; delegation cycles are judged by role; synchronization states and
priority events are fixed; further notification targets are deferred; no more token optimization; no real-model
evaluation of the new collaboration policies.

Not checked: anything of Phase 3 with a real provider or model; a role note with the new keys edited by a person; an
actually older Core, plugin or tool server installed against the new ones (each is stood in for by a test).

## 8. Closure

**Final approval:** reviewed head `d0e180eb`, decision APPROVED, Phase 3 complete. No further correction cycle.

**Accepted:** P3-01 and P3-02 (chain outcomes apart from stage states; a failed hand-over resolves groups and reaches
dependencies; a dependency waits for the whole chain), P3-03 (operator's ceiling on a task tree), P3-04
(compatibility diagnostics and coordinated deployment), P3-05 (waiting checked against an isolated real wordstation),
and the five collaboration styles on one scheduler.

**Final test results** are in section 7, item 6. The styles were run with a fake worker: they are not validated with a
real model, and not statistically.

**Non-blocking follow-up items:**

* In the failed-hand-over group case the requester is woken twice, with overlapping content.
* A delegated task's thread cannot ask the person directly.
* Authorization and other escalation types have no deadline of their own.
* No deadline is processed while scheduling is paused.
* A long inbox outage is hard to see.
* Mixed-version deployment had not been tested at the review. It was then tried on an isolated copy
  ([17](17-integration-plan.md) section 6); the everyday deployment itself is untested.
* The collaboration policies have not been evaluated with a real model.
* `deliverInboxAnswer.test.ts` failed once, intermittently, and the parallel contract suite is unstable. Neither is
  proven unrelated to this work.

**Trusted-local credential boundary:** unchanged and accepted as a limitation, not a security guarantee
([13](13-credential-boundary.md)). This is not for untrusted or external agents.

**Deployment:** Core, plugin and tool server from one commit, together. Integration into `next` is prepared in
[17](17-integration-plan.md) and awaits the user's approval. Phase 4 is not authorized.
