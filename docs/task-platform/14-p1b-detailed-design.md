# 14. P1b detailed design: see and approve a plan

Status: **implemented; accepted by the owner (H1 and H2).** Not deployed. In H2 the owner did not send a question:
questions and answers are checked by T7, T12 and a browser run with a synthetic provider only. Production deployment, P2 features and
removal of old tools are not part of this approval. The paid model run of H2 needs the owner's approval first.

## 14.1 Goal and scope

A person asks a PM thread for a feature, understands the proposed plan from a graph, asks about a part of it, sends
it back once, and approves it. The approved revision cannot be altered.

| In P1b | Not in P1b |
|---|---|
| `propose_plan`, `answer_plan_question`, `get_plan` tools | Running a plan: no runner, attempts or step states (P2) |
| Overall plan and phase plan revisions, approved separately | `submit_step_result`, check execution, send-back execution (P2) |
| Plans screen with graph, detail, comments, questions | Task list, progress display (P2), parallel execution (P3) |
| Approve / send back, recorded against revision and hash | Changing a plan that is running (P4) |
| What changed between two revisions, as marks and field values | Advanced change management screens (P4) |
| Sample plan loaded without any agent | Obsidian plugin changes; retiring thread tools (06) |

**After approval nothing starts by itself.** The PM is woken once, told so, and waits for the person. This changes
in P2.

## 14.2 Scenario

```mermaid
sequenceDiagram
  actor P as Person
  participant PM as PM thread
  participant S as Task service
  participant W as Plans screen
  P->>PM: "I want feature X"
  PM->>S: propose_plan(overall)
  S->>P: one inbox item with a link
  Note over PM: the turn ends; the thread is held
  P->>W: read the graph, open a step
  P->>W: write questions, press Send once
  W->>S: questions
  S->>PM: one wake with the questions and their targets only
  PM->>S: answer_plan_question
  W->>P: answers under the targets
  P->>W: send back (comment, comments on targets)
  S->>PM: one wake
  PM->>S: propose_plan(revision 2)
  P->>W: see only what changed, approve
  S->>PM: one wake: approved, nothing runs yet
```

The phase plan follows the same path.

### Failure behaviour

| Case | Behaviour |
|---|---|
| The plan is invalid (14.3) | `propose_plan` refuses and names the field; nothing is stored |
| The thread cannot be held (full access not allowed, not resumable, deleted) | `propose_plan` refuses; nothing is stored, so no plan waits for a thread that cannot be woken |
| The thread stops being wakeable later | The screen says so next to the plan; the decision stays recorded |
| A decision on a revision that is no longer the latest, or with another hash | Refused; the screen reloads |
| The PM does not answer a question | It stays "waiting", with the time; it can be sent again |
| Inbox server down when creating or withdrawing an item | Retried from the outbox, also after a restart |
| Task service down | The screen says it cannot reach the service; nothing is lost |
| The thread is in plan or read-only mode | Core refuses the tool; the role note tells the PM to leave that mode |

## 14.3 Plan content and validation (R2)

A revision is one JSON document with `schemaVersion: 1`. Unknown fields are refused. Limit 128 KiB. The hash is
SHA-256 of the canonical JSON; pinned reference versions are part of it.

**Overall plan:** `title`, `goal`, `requirements[]`, `constraints[]`, `phases[]`. A phase has `id`, `title`,
`purpose`, `deliverables[]`, `exitCriteria[]`, `needs[]` (phase ids), `humanWork[]`, `references[]`.

**Phase plan:** `title`, `phaseId`, `parent {planId, revision, hash}`, `scenarios[]`, `outOfScope[]`, `tasks[]`,
`links[]`. A task has `id`, `title`, `purpose`, `exitCriteria[]`, `references[]`, `steps[]`.

**Steps.** Common: `id`, `kind`, `title` (80 characters), `summary` (300), `needs[]`, `references[]`. Roles are free
text naming a role, not a model: execution settings are chosen when work is run (P2).

| Kind | Required in addition | Optional |
|---|---|---|
| `work` | `role`, `instructions`, `deliverables[]`, `exitCriteria[]` | `workArea` |
| `check` | `role`, `criteria[]`, `onChanges {sendBack, maxRounds}`, at least one predecessor | |
| `wait` | `source` (`github_review`, `external`), `awaits` (what result, about what) | `onChanges {sendBack, maxRounds}`, `expectedBy` |
| `human` | `request` (what the person does), `doneWhen` | `neededBefore` |
| `approval` | `subject` (what is approved: step refs or references), at least one predecessor | `onReject {sendBack, maxRounds}` |

A reference has `kind` (`git`, `url`, `vault`), its location, an optional version, and `why`.

**Identity and graph rules**

- Phase and task ids are unique in the plan; step ids are unique **within their task**. Anything outside the task
  names a step as `taskId.stepId`, in `links`, `sendBack`, `subject`, comments and questions.
- `needs` and `links` are the ordinary dependencies. Together they must be acyclic.
- `sendBack` is a separate, declared edge. It is not part of the cycle check; its target must be an ordinary
  ancestor of the step, of kind `work`, and `maxRounds` is 1 to 10.

This keeps what P2 needs to run the steps. Nothing here executes.

## 14.4 Overall and phase plans (R1)

- A phase plan is bound to one overall revision by `parent {planId, revision, hash}`. It is accepted only if that is
  the **currently approved** overall revision and it contains `phaseId`.
- Approving a phase plan checks the same thing again, inside the decision transaction.
- When a new overall revision is approved, proposed phase revisions bound to an older one become `outdated` and
  cannot be approved. Approved ones keep their record and are shown as "approved against an older overall plan"; a
  new phase revision is needed. There is nothing running to stop.
- A proposed but unapproved overall revision changes nothing: the approved one stays current.

## 14.5 Revisions, decisions and races (R4)

States of a revision: `proposed` → `approved` | `sent_back` | `replaced` | `outdated`. None goes back.

A decision is **one SQLite transaction** (`BEGIN IMMEDIATE`): check that the revision is the latest and `proposed`,
that the hash matches and, for a phase plan, that the parent is current; change the state; insert the decision; insert
the outbox rows (release of the hold with its wake, inbox withdrawal). Either all of it happens or none.

| Race or repeat | Result |
|---|---|
| A new revision arrives before the decision | The old one is `replaced`; the decision is refused |
| The decision commits before the new proposal | The decision stands; the new revision is `proposed` beside it |
| The same decision twice | The recorded decision is returned; no second wake |
| Approve against send back | The first wins, the second is refused |
| `propose_plan` with an old `baseRevision` | Refused |
| A new overall approval against a phase approval | Whichever commits first; the phase one is then either bound and later marked old, or refused |

Decisions are never updated or deleted (database triggers), nor is the content or hash of a revision.

## 14.6 Waiting and waking (R5)

No second wake or hold machinery is built. The P1a outbox, wake and notice tables already identify their subject by
an id without a foreign key; a plan review uses its own id (`pv_…`) there, and the code that looks up a subject gets
an implementation for review waits and one for plan reviews.

| Moment | P1a mechanism used |
|---|---|
| `propose_plan` | Place a hold on the calling thread (with or without a managed task) |
| Questions | Register a wake without releasing the hold |
| Decision | Release the hold with its wake, atomically |
| Restart, lost reply | Existing outbox retry and reconciliation |

**Checked in the code before implementation** (to be covered by tests in increment 2):

| Question | Finding |
|---|---|
| Is a wake delivered to a held thread? | Yes. Core picks the oldest registered wake of any thread without a queued or running run; holds are not a condition. A wake therefore also waits while the PM is working |
| Do existing threads get the new tools? | The tool server asks the service on each listing and each call, so Core needs no restart. A thread sees them from its next tool-server start; an open Obsidian tab may need to be reopened |
| May the service create an `external-screen` item? | Yes. Creation checks only that the adapter writes its own source system; `external-screen` only refuses answers given in the inbox |

## 14.7 Data and interfaces

New tables only.

| Table | Columns |
|---|---|
| `plan` | id, project_title, scope, phase_id, pm_thread_id, created_at |
| `plan_revision` | plan_id, number, content, hash, state, parent_plan_id, parent_number, parent_hash, note, created_at |
| `plan_decision` | plan_id, number (unique together), hash, decision, principal, comment, comments, decided_at |
| `plan_question` | id, plan_id, number, target_type, target_id, question, answer, state, asked_at, answered_at |

**Comments and questions (R6)** target `{type: plan | phase | task | step, id}` of one revision; a step id is
`taskId.stepId`. They stay with that revision.

A plan belongs to the thread that first proposed it. Only that thread may add revisions or answer; a person can move
it to another thread from the screen.

| Tool (through Core's proxy) | Writes | Returns |
|---|---|---|
| `propose_plan` (planId?, baseRevision?, content) | yes | planId, revision, link |
| `answer_plan_question` (questionId, answer) | yes | ok |
| `get_plan` (planId) | no | current revision summary, states, open questions, decision comments |

Wake texts carry ids, comments and only the parts concerned, never the whole plan.

| Route (`/api/work`, human session only) | Purpose |
|---|---|
| `GET /plans`, `GET /plans/{id}`, `GET /plans/{id}/revisions/{n}` | Read |
| `GET /plans/{id}/revisions/{n}/changes?from={m}` | Differences |
| `POST /plans/{id}/revisions/{n}/decision` (hash, decision, comment, comments) | Approve or send back |
| `POST /plans/{id}/questions` (revision, hash, questions[]) | Send questions together |
| `POST /plans/{id}/thread` | Move to another thread |

The existing proxy supplies sign-in, CSRF, Origin and the signed person assertion; each route is added to its
allowlist, and writes need the same scope as other approvals. No agent tool decides.

**Inbox:** one item per proposed revision, `approvalMode: external-screen`, linking to `<web URL>/#plan/<id>`,
withdrawn after the decision or when replaced. The service configuration gains the web URL.

## 14.8 What changed (R3)

Two revisions of one plan are compared by id: plan, phase, task, step, link and send-back edge. Every field counts,
in particular purpose, requirements, constraints, exit criteria, dependencies, role, approval steps and references.
The screen marks added, changed and removed elements (removed ones listed, since they are not in the graph), shows
old and new values of a changed field, and lists plan-level changes above the graph so that none is visible only on a
node. A switch shows only what changed.

## 14.9 Screen

A third tab, 計画, beside 受信箱 and 待機.

| Area | Content |
|---|---|
| List | Plans, what is waiting for the person first |
| Overall graph | Phases; a phase opens its phase plan, and there is a way back |
| Phase graph | Tasks, foldable, containing steps; solid arrows for order, dashed for send-back; shape and word for kind; approval and human steps stand out; steps that may run together sit side by side |
| Hover | One-line summary (also on selection, so touch loses nothing) |
| Side panel | All fields of the selection, references with why, questions, answers, comment box |
| Bottom bar | Pending questions (send), approve, send back |

Layout: `@dagrejs/dagre` for positions and our own SVG. React Flow with ELK is larger and styles elements inline,
which the server's content security policy may not allow (not verified).

## 14.10 Token use

A PM is woken only by: questions sent (once per send, however many), send-back, approval. Answers and proposals wake
nobody. There is no progress notice. Each wake is one PM turn over its whole context, so the screen collects
questions before sending them.

## 14.11 Increments, tests and exit criteria

| # | Content | Check |
|---|---|---|
| 1 | Schema and validation, differences, read routes, Plans screen, sample plan command | T1, T8, T11, T15; then **H1** (person, no agent, no tokens) |
| 2 | `propose_plan`, decisions, parent binding, inbox item, holds and wakes | T2 to T6, T9, T10, T13, T14, with a real Core and inbox server |
| 3 | Questions, answers, comments | T7, T12; then **H2** (person, a real PM, light model) |

**H1.** The sample is this Task Platform's overall plan with a P1b phase plan containing parallel steps, an approval
step, a human step and a send-back. The person goes from the overall plan to the phase plan, folds a task, and says
what runs together, where a person approves and where rejected work returns. Screen changes are made here.

**H2.** Ask for a feature, ask about a step, send back once, approve.

| Test | Checks |
|---|---|
| T1 | Each kind's missing or unknown fields, cycles, a send-back to a non-ancestor, size: refused, nothing stored |
| T2 | Revision content, hash and decisions cannot be changed, through the service or in the database |
| T3 | A stale or mismatching decision is refused |
| T4 | An agent caller reaches no decision route or tool |
| T5 | One wake per send and per decision, also after a restart and a lost reply |
| T6 | A phase plan needs the approved overall revision naming the phase |
| T7 | Only the owning thread revises or answers |
| T8 | Added, changed and removed steps |
| T9 | After a new overall approval, an older phase proposal cannot be approved |
| T10 | Approve, send back and new revision racing each other: one outcome, per 14.5 |
| T11 | Changes outside steps (goal, requirements, constraints, exit criteria, needs, role, approval, references) are reported |
| T12 | A wake for a running PM is kept and delivered when its turn ends |
| T13 | Failed inbox create or withdraw recovers, also after a restart |
| T14 | An approval starts no task, run or thread |
| T15 | The same step id in two tasks: links, send-back, comments, questions and differences point at the right one |

During development only affected tests run; the full suites once, before the release.

**Exit criteria:** T1 to T15 pass; H1 and H2 done by the owner; the approved revision of H2 is unchanged afterwards.

**Deployment:** Task service, inbox server and web. No Core or plugin change is planned, so Obsidian stays open.

**Effort:** roughly 3 to 5 hours of agent work, not counting the person's checks and reviews. H2 uses a paid model
and is run only with the owner's approval.

## 14.12 Decided by the review

| Question | Decision |
|---|---|
| Show differences between revisions in P1b | Yes |
| May the PM start work after approval, before P2 | No |
| Check the screen with a sample plan before the agent side | Yes |

## 14.13 To confirm in implementation and result review

- Recovery when a failure falls between storing a proposal and Core registering the hold.
- The inbox item and hold of a phase proposal that becomes `outdated` through a new overall approval.
- The old thread's hold and undelivered wakes when a person moves a plan to another thread.
- T14: waking the PM to tell it of the approval is allowed; starting any work named in the approved plan is not.
