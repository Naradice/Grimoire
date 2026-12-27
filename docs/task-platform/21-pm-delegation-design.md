# D21. The PM runs a project inside an approved overall plan

Status: **the owner decided the questions of 21.13 on 2026-12-27.** Increment 1 is in review
([wordstation#49](https://github.com/Naradice-lab/wordstation/pull/49)); increment 2 is written and not yet proposed. Neither
is merged or was tried with a real PM.

Written against the Task service after D20. It takes the Agile part of P5 forward and replaces the rule "each phase's
detailed plan is approved before that phase starts" as the default. Core is not expected to change (21.12).

## 21.1 Problem

The owner used the service for a real plan ("Grimoire Desktop Stable", 7 phases) and stopped wanting to use it.

| Seen in the real data (2026-12-26) | What it shows |
|---|---|
| Phase S0 waits for approval. Its first Task only reads pull requests and issues; the next builds on a separate branch | Work that can be undone waits for a person |
| The same phase already has an approval step for what matters: changes to `main`/`next` | The phase approval is a second gate in front of the real one |
| The overall plan was sent back once, to cut the person's work to sign-in, money, what cannot be undone, and decisions | The person has already said what they want to be asked |
| In the earlier trial projects, 5 of 7 `blocked` steps went on after a retry | A person is asked first about trouble that a PM might settle. The numbers are small and from trials |

The [README](README.md) already proposes "Yes" to: may the PM add Tasks inside the approved goal and limits without
re-approval? This document says how.

## 21.2 Goal and scope

A person approves the overall plan **once, together with what the PM may use**. Inside that, the PM details phases,
starts them, adds and reorders Tasks, and deals with trouble. The person is asked only for what the overall plan names as
human work, and for what lies outside the limits.

| In | Not in |
|---|---|
| A delegation on an overall plan: values, limits, revoking | The PM changing the overall plan by itself |
| Approval of phase plans and their changes by the delegation | A delegation without an overall plan (start rules stay for that) |
| Trouble goes to the PM first | The PM approving, or answering for a person |
| Finishing a phase, and starting the next | A schedule, or cost budgets in money |
| Approval of a phase, only where the person marks it as important | Migrating projects by themselves |

## 21.3 The choice: phase plans, not loose Tasks

| | A. The delegation approves phase plans | B. `create_task` gets a phase, an order and a grant |
|---|---|---|
| Order and parallel work | Exists (`needs`, `links`) | To be built between Tasks |
| Human and approval steps | Exist | A Task has only the shapes work, check, wait |
| Progress per phase, report against exit criteria | Exists | To be built |
| Changing what runs | Exists (18.5, 18.6) | To be built |
| Without a repository | Works | Start rules match only a repository |
| Agility | A phase plan may be one Task; more are added by a revision | Natural |

**A.** One run mechanism stays, and a start is still made only from a stored, hashed revision. What changes is **who may
approve it**. `create_task` and start rules stay as they are, for work outside any project.

**Increments of a phase.** The PM need not plan a phase to its end:

- While the phase runs, a new revision adds Tasks. Steps it does not affect go on (18.5).
- After its run is done, a new revision of the same plan starts another run. It holds **only the new work**: today's code
  runs every step of the revision again. Under a delegation, a revision that names a Task already finished in an earlier
  run is refused with that reason. Finished Tasks stay in the list as done.

## 21.4 The delegation

Given by a person on the screen, bound to one overall plan. Every change is a new version, never edited. No agent tool
gives, widens or restores one.

| Part | Content |
|---|---|
| Assignees | The definitions (D20) the PM may use, each with its **concrete values as shown**, and which is the default for work and for check. A definition edited later changes nothing here |
| Permission | Per assignee, never above its definition. Full access: 21.13 Q2 |
| Folders | Folders or places. A step's folder is one of them or below it |
| Limits | Agent runs per phase run, in 24 hours, and in total; minutes per attempt; rounds per send-back; recoveries by the PM per step |
| Bound to | The overall plan's id, revision and hash, and the PM thread |

Proposed limits, prefilled and changeable: 40 runs per phase run, 60 in 24 hours, 300 in total, 30 minutes per attempt, 5
rounds, 2 recoveries per step. The PM's own wakes count in the two project-wide limits.

**What it never covers**, whatever it says: the overall plan and its revisions; a human or approval step; accepting an
unreviewed commit; the merge policy, allowed repositories, start rules, assignee definitions; cancelling the project.
Merging keeps its own rules (16.8).

**Life of a delegation**

| Event | Effect |
|---|---|
| Overall plan approved with "Leave it to the PM" | Given in the same transaction |
| Given later, on a plan already approved | The same form on the overall page. A waiting phase proposal is judged by it at once; one outside is sent back to the PM with the reasons, not left to the person. (S0 as proposed has an approval step without `covers`, so it comes back once) |
| New overall revision proposed | Nothing changes until a person decides |
| New overall revision approved | The form is shown again, filled in; the approval gives a new version. Changed phases pause as in 18.7 |
| Person changes values | A new version, for later decisions. A run keeps the version it started under; lowering a limit applies to it as well |
| Person takes it back | Nothing further is approved by it. Runs go on, or are paused, as the person chooses there |
| Plan moved to another thread | Taken back; the screen offers to give it to the new thread |

### Only the person makes a phase wait for approval

A PM left to choose tends to the safe side and asks. So a person is asked only where the person said so.

- **Important phases.** On the overall plan the person can mark a phase, or all of them, as "I approve this one". None is
  marked at first. The mark is part of the delegation, can be set or removed at any time, and applies to plans and changes
  decided after that. A marked phase works as today: its plan and its changes wait for the person.
- **The PM cannot set, ask for or suggest a mark.** No tool has a field for it. `get_plan` shows which phases are marked.
- **The PM cannot add approvals of its own.** Under a delegation, a human or approval step is taken only if it `covers` an
  entry of the phase's `humanWork` that the person approved (21.7). Any other is refused: "decide this yourself, or have a
  check step do it".
- **The person can strike human work.** The approval form lists every `humanWork` entry with a tick. An entry unticked is
  the PM's to decide; no step for it is taken, and the overall plan need not be sent back for it. The struck entries are
  kept in the delegation and told to the PM. Striking one gives no permission that the delegation does not.

## 21.5 Deciding on a phase plan

`propose_plan` is called as today. For a project with a delegation the service checks, after the checks of today:

1. The caller is the plan's PM thread, not a step's thread or one that descends from it, and neither the plan nor the
   thread is held to the ceiling (19.12).
2. The parent is the approved overall revision the delegation is bound to.
3. Every phase this one `needs` is finished (21.7).
4. Every agent step has an assignee and a folder inside the delegation, and Core accepts the values.
5. The steps, runs, minutes and rounds lie inside the limits.
6. No blocker of today applies (waits that cannot run, areas, worktrees).
7. Every human and approval step covers approved human work that was not struck (21.4).

A plan of a marked phase is stored as a proposal for the person instead; 1 to 3 still apply.

| Result | What happens |
|---|---|
| Inside | The revision is stored, approved and started in one transaction. The decision's principal is `delegation:<planId>@<version>` |
| Outside | **Refused, nothing stored.** The reply names each value and its limit, so the PM can correct it without a person |
| Outside a value or limit (4, 5), and the PM says why it is needed (`askPerson`) | Stored as a proposal. The person sees the reasons first, and approves this one, or sends it back. For a plan that is inside, `askPerson` is ignored: it starts |
| Automation or project paused, or a 24-hour limit reached | Stored and queued. Judged again, whole, when that ends. A person can still decide by hand |

Core is asked before the transaction. Inside it the delegation's version, the pause, the limits and the parent are read
again; if one changed, the check is repeated. A plan that waited or was queued passes the same check of the thread that
proposed it (1) before it starts. Where that fails, it waits for the person.

**Assignment.** The plan's content still names roles, not models. `propose_plan` takes an optional
`assignments: {"task.step": {assignee?, folder?}}`; what is left out takes the default for the step's kind and the
delegation's first folder. `get_plan` tells the PM the assignees, folders, limits and what is left.
A start by a delegation writes no `role_choice`: that is what a person approved.

**A change of a running phase** is judged the same way and applied at once with the effect computed in that transaction
(18.6). Passed results are kept only where the PM names them and 18.6 allows it. A change goes to a person, whatever the
delegation says, when it redoes or removes a step that already did something outside the service (a posted review request,
a merge), or removes or changes a human or approval step.

## 21.6 Trouble goes to the PM first

Today every step in `attention` is an inbox item. In a run started by a delegation, the PM is woken first where it can do
something:

| Cause | First | What the PM may do |
|---|---|---|
| `failed`, `no_result` | PM | Retry with a note, or with another allowed assignee |
| `interrupted`, `time`, `held`: the step may have done part of its work | PM | The same, but `note` must say what was found already done; where the PM cannot tell, `ask_person` |
| `blocked`, not by a permission | PM | Retry with an answer (one of the agent's proposals, or its own), or change the plan |
| `blocked` by a permission; `start` | PM, if another allowed assignee could do it; else person | Retry with that assignee |
| `rounds` | PM, up to the limit of rounds; then person | Allow one more round, or change the plan |
| `request_not_posted`, `closed`, `head_moved` | PM | Have the work step ask for a review again. Never accept the new commits |
| `rejected`, `cannot` (a person said no, or cannot) | PM, with the person's words | Change the plan |
| `needs_person` (an agent needs a sign-in, a physical test); human and approval steps; a merge that needs a person | Person | — |
| `source_unreadable`, `repository_not_allowed`, `merge_refused`, `merge_unknown`, `merged_unreviewed`, `merged_outside_conditions`, `overdue`, `run_limit`, `released`, `requests`, `stopped` | Person | — |

A cause not in this table goes to the person.

- **New tool `resolve_step`** `{runId, ref, generation, action: "retry" | "allow_round" | "ask_person", note?, assignee?,
  options?, why?}`, for the PM thread of that run only. The PM can call `propose_plan` instead.
- **`ask_person` is not for reassurance.** It needs the question in `note`, 2 to 4 `options` with one recommended, and `why`:
  `sign_in`, `money`, `cannot_be_undone`, `physical`, or `changes_goal`. Without one of these it is refused, and the PM
  decides. The service cannot check that the reason is true, so the inbox item shows it, with a button **"Decide this
  yourself"** that sends the step back to the PM, and the project page counts these questions.
- **One wake at a time per run.** Trouble that comes while a wake is unread or being worked on is told in the next one.
- **It cannot get stuck.** The item goes to the person when the PM's turn ends with the step unresolved and no change
  proposed, when the wake cannot be delivered or has not started after 30 minutes, or when the step's recoveries are used
  up. A retry by the PM counts as a recovery; `ask_person` does not.
- **The person may act first.** The project page shows such a step as "with the PM", with today's buttons. The step's
  generation decides: what comes second is refused.
- Every action is recorded with the PM thread as principal. `step_failure.left_how` gets `pm_retry`, `pm_change` and
  `pm_asked`.

- **An answer goes to the PM, which then acts.** Nothing is retried by the answer itself. After "Decide this yourself" the PM
  cannot ask about the same trouble again.
- While the run is stopped or paused the PM is not woken; it is told when the run goes on. When the project is taken back or
  moved to another thread, what the PM had goes to the person.

This replaces decision Q3 of 17.12 ("the PM is not woken by itself") for delegated runs only.

## 21.7 Human work, and finishing a phase

**Human work of the overall plan.** Each entry of a phase's `humanWork` must be met by a step a person does. Human and
approval steps get an optional field `covers: [n]`, the entries' numbers as shown. A phase plan need not cover all of them
at once, as it may be one increment.

**New tool `finish_phase`** `{planId, phaseId, criteria: [{n, evidence}], humanWorkNotNeeded?: [{n, why}]}`, for the PM
thread. Refused unless:

- the phase has no unfinished run and no waiting proposal, and at least one finished run;
- every exit criterion has evidence;
- every `humanWork` entry was struck by the person, was covered by a step that passed, or is given in
  `humanWorkNotNeeded`.

The phase is then finished, phases that need it may start, and the person gets **one notice, not a question**: evidence per
criterion, and first of all any human work the PM says was not needed. The person can **reopen** the phase with a comment,
which wakes the PM; phases already running are not stopped by it, and the screen says so. After the last phase the notice
says that the project is finished.

**What this guards, and what it does not.** The service can check that a person did a step. It cannot check that the step
really is the human work it claims, that evidence is true, or that a dangerous action did not come before it. What an agent
can actually do is set by the permission, commands, credentials and merge policy. In full access those are weak: such an
agent could push or delete without any step for it (19.12). The form says this where full access is offered.

## 21.8 The usual flow

```mermaid
sequenceDiagram
  actor P as Person
  participant PM
  participant S as Task service
  participant X as Developer / QA
  PM->>S: propose overall plan
  P->>S: approve, "leave it to the PM" + limits
  S->>PM: wake: approved, plan the first phase
  loop each phase, one or more increments
    PM->>S: propose_plan (phase)
    S-->>PM: inside the limits: started
    S->>X: steps, checks, send-backs
    opt trouble
      S->>PM: wake
      PM->>S: resolve_step or propose_plan
    end
    opt human work
      S->>P: inbox item
      P->>S: done or approved
    end
    S->>PM: wake: run finished
    PM->>S: finish_phase, or the next increment
    S->>P: notice
  end
```

For S0 the person would be asked once, at "changes to `main`/`next`", instead of also before the survey starts.

The texts sent to the PM change with it: today the approval wake says to propose a phase "if they asked for it", and the
finish wake to tell the person. With a delegation they say to go on, to stay inside the overall plan, and to propose a new
overall revision (which a person decides) when the goal, a requirement, a constraint or the phases themselves have to
change.

## 21.9 Screens

| Screen | Change |
|---|---|
| Approving an overall plan | One button, **Approve and leave it to the PM**, with the form of 21.4 filled from the last delegation, else from the default assignees. Under it, "You will be asked for": the human work of all phases, each with a tick. On each phase, a switch "I approve this one (important)", off at first |
| Overall plan page | A list of phases (not started, running, waiting for you, with the PM, finished), limits used, **Pause**, **Take back**, **Change limits**, the switch per phase, and a log of what the PM decided |
| Phase plan page | "Approved by the delegation, version n" in place of a person's name. Diff, graph, stop, and ask for a change as today |
| A proposal outside the limits | First the reasons and the PM's explanation, then the plan |
| Inbox | No item for what the delegation approves. Items for human work, for what the PM hands over, for limits, and the notice per phase |

## 21.10 Data and API

| Table | Content |
|---|---|
| `delegation` | `plan_id`, `version`, `overall_number`, `overall_hash`, `thread_id`, `content` (values, limits, marked phases, struck human work), `given_by`, `given_at`, `ended_at`, `ended_by`. Content immutable by trigger, as `start_rule_version` |
| `run_delegation` | `run_id`, `plan_id`, `version` |
| `phase_finish` | `plan_id`, `phase_id`, `overall_number`, `content`, `thread_id`, `at`, `reopened_at`, `reopened_by`, `comment` |
| `proposal_reason` | `plan_id`, `number`, `kind` (`outside`, `queued`), `reasons`, `explanation` |
| `pm_turn` | `run_id`, `wake_key`, the steps told with their generations, `closed_at` |
| `step_trouble` | Per failure of a step: who has it (`pm`, `asked`, `person`), why, and the turn it was told in |
| `pm_question` | What the PM asks, with its reason and options, and the answer |

A finished phase and its notice are stored in one transaction. The human work a passed step covered is stored as text, so that a new overall revision that renumbers entries loses none.

| Route (a person) | |
|---|---|
| `POST /api/plans/:id/revisions/:n/decision` | Takes `delegation` with the approval of an overall plan |
| `PUT /api/plans/:id/delegation` `{version, content}` | Gives or changes it. Refused where the version shown is not the latest |
| `DELETE /api/plans/:id/delegation` `{version, pauseRuns}` | Takes it back |
| `POST /api/plans/:id/phases/:phaseId/reopen` `{comment}` | |
| `POST /api/runs/:id/steps/:ref/pm-question` `{epoch, questionId, option?, text?, decideYourself?}` | Answers a question of the PM, or hands it back. Allowed from a phone |

Giving, widening or restoring a delegation is allowed only from a PC session, as start rules are. Taking it back and
pausing are allowed from a phone. An overall plan approved from a phone therefore gets no delegation: the screen says so, and
it is given later on a PC (21.4).

**Existing projects** have no delegation and work as today until a person gives one. **Rollback:** the build before does not
read the new tables. Its runs go on, trouble goes to the inbox, and a queued proposal waits for a person. A plan whose
steps have `covers` cannot be proposed again there until the field is removed, since the schema refuses unknown fields.

## 21.11 Increments, tests and exit

| Increment | Content | Usable for |
|---|---|---|
| 1 | Delegation, marked phases, struck human work, decision on new phase plans and further increments, `covers`, `finish_phase`, screens | Running S0 without a phase approval. Trouble still goes to the person |
| 2 | Changes of a running phase, trouble to the PM, `resolve_step` | The whole of this design |

| Id | What is shown |
|---|---|
| G1 | A phase plan inside the delegation starts with no person, and its decision names the delegation's version |
| G2 | Each value outside (assignee, folder, permission, every limit) is refused with its reason, and nothing is stored |
| G3 | With `askPerson` the same plan waits for a person, with the reasons |
| G4 | A step's thread, a descendant of one, another thread and a plan held to the ceiling are never approved by a delegation |
| G5 | Taking it back, a pause, a lower limit or a new overall approval committed first wins over a start being decided |
| G6 | A definition edited after the delegation was given changes nothing |
| G7 | A second increment runs only its own Tasks; one naming a finished Task is refused |
| G8 | A phase does not start before those it needs are finished; `finish_phase` refuses missing evidence and uncovered human work |
| G9 | Every attention code goes where 21.6 says; an unknown one goes to the person |
| G10 | A PM that does nothing, cannot be woken, or has used its recoveries leaves an item for the person, once |
| G11 | Person and PM acting on one step: the second is refused |
| G12 | A change that touches a step with outside effects, or a human or approval step, waits for a person |
| G13 | Restart between decision, start and wake: nothing is started twice or lost |
| G14 | Projects without a delegation behave as before: the existing tests pass unchanged |
| G15 | No agent tool gives or widens a delegation; the routes refuse a phone session for it |
| G16 | A phase waits for approval only where a person marked it; no tool call can mark one or make an inside plan wait |
| G17 | A human or approval step that covers no approved entry, or a struck one, is refused |
| G18 | `ask_person` without an allowed reason is refused; "Decide this yourself" wakes the PM and counts no recovery |

**Exit, by the owner:** increment 1 with a small project, then S0. After each: how often a person was asked and for what,
how many of those the owner found needless, the PM's wakes and their tokens. The target is that a person is asked **only**
for listed human work and for what is outside the limits.

**Cost.** Waking the PM on trouble costs a turn of a long thread (about 163k input tokens per call when measured on
2026-12-07; not measured since). The recoveries and the project-wide limits bound it.

## 21.12 To confirm in implementation

- A wake to the PM thread is delivered while the run's hold stands. The question a person asks the PM about a step
  (17.12 Q3) does this today; the same way is to be used.
- That the two new tools reach the PM. Core reads the tool list from the service (`GET /core/tools`), so no change is
  expected there; the plugin's permission rules are to be looked at.
- `propose_plan` places the hold on the calling thread and then starts the run in the same call: the reply must still say
  "end your turn", and the finish wake must come after that turn.
- That the ceiling (19.12) is not lifted for anything a step of a delegated run registers or proposes.

## 21.13 Decided by the owner (2026-12-27)

| # | Question | Decision |
|---|---|---|
| Q1 | When does a phase need approval? | **Only where the person judged it important and marked it.** The PM can neither ask for it nor suggest it, because a PM left to choose tends to ask (21.4) |
| Q2 | May a delegation include full access? | **Yes, by a separate tick per assignee, off at first.** No person sees each step first, so the risk accepted in 19.12 then holds for the whole project |
| Q3 | Is a finished phase a question or a notice? | **A notice**, with "reopen" |
| Q4 | Does trouble go to the PM first? | **Yes**, at most twice per step, then to the person |
| Q5 | The limits prefilled in 21.4 | As proposed, to be corrected after S0 |

Following from Q1, and written by the designer rather than asked for: a PM's own approval steps are refused, a person can
strike human work, and `ask_person` needs a reason (21.4, 21.6).
