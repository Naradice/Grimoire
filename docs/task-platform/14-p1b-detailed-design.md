# 14. P1b detailed design: see and approve a plan

Status: **proposal, awaiting review.** Nothing in this document is implemented.

## 14.1 Goal and scope

A person asks a PM thread for a feature, understands the proposed plan from a graph, asks about a step, sends it back
once, and approves it. The approved revision cannot be altered.

| In P1b | Not in P1b |
|---|---|
| `propose_plan`, `answer_plan_question`, `get_plan` tools | Running a plan: no runner, attempts or step states (P2) |
| Overall plan and phase plan revisions, approved separately | `submit_step_result`, check execution, send-back execution (P2) |
| Plans screen with graph, step detail, comments, questions | Task list, progress display (P2) |
| Approve / send back, recorded against revision and hash | Holding running work on a plan change (P4) |
| Marks for added, changed and removed steps between revisions (proposed addition, 14.9) | Obsidian plugin changes |
| Sample plan (this development plan) loaded without any agent | Phone layout tuning |

**After approval nothing starts by itself.** The PM is woken once and told so. This changes in P2.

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
  Note over PM: the turn ends
  P->>W: read the graph, open a step
  P->>W: write questions, press Send once
  W->>S: questions
  S->>PM: one wake with the questions and those steps only
  PM->>S: answer_plan_question
  W->>P: answers under the steps
  P->>W: send back (comment, per-step comments)
  S->>PM: one wake
  PM->>S: propose_plan(revision 2)
  P->>W: see only what changed, approve
  S->>PM: one wake: approved, nothing runs yet
```

The phase plan follows the same path. It is refused unless the overall plan is approved and names that phase.

### Failure behaviour

| Case | Behaviour |
|---|---|
| The plan is invalid (cycle, unknown id, send-back to a later step, too large) | `propose_plan` refuses and names the field; nothing is stored |
| A newer revision exists, or the hash differs, when the person decides | Refused; the screen reloads |
| The same decision is sent twice | Recorded once |
| The PM thread cannot be woken (deleted, full access, session not resumable) | The screen says so next to the plan; the decision stays recorded |
| The PM does not answer a question | The question stays "waiting", with the time; it can be sent again |
| Task service down | The screen says it cannot reach the service; nothing is lost |
| The thread is in plan or read-only mode | Core refuses the tool; the role note tells the PM to leave that mode |

## 14.3 Plan content

```json
{ "scope": "overall", "title": "…", "goal": "…", "requirements": ["…"], "constraints": ["…"],
  "phases": [{ "id": "p1", "title": "…", "purpose": "…", "deliverables": ["…"], "exitCriteria": ["…"],
    "needs": [], "approval": "person", "humanWork": ["…"] }] }
```

```json
{ "scope": "phase", "phaseId": "p1", "title": "…", "scenarios": ["…"], "outOfScope": ["…"],
  "tasks": [{ "id": "core", "title": "…", "purpose": "…", "exitCriteria": ["…"],
    "references": [{ "kind": "git", "path": "…", "commit": "…", "why": "…" }],
    "steps": [
      { "id": "impl", "kind": "work", "role": "Developer", "title": "…", "summary": "…" },
      { "id": "qa", "kind": "check", "role": "QA", "title": "…", "summary": "…", "needs": ["impl"],
        "onChanges": { "sendBack": "impl", "maxRounds": 3 } }
    ] }],
  "links": [{ "from": "core.qa", "to": "integration.impl" }] }
```

Kinds: `work`, `check`, `wait`, `human`, `approval` (04). `title` and `summary` are required and short (80 and 300
characters): they are what the graph and hover show. Limit: 128 KiB per revision. The hash is SHA-256 of the canonical
JSON. References are stored as given; pinned versions are part of the hash.

## 14.4 Data

New tables only, so no migration is needed.

| Table | Columns |
|---|---|
| `plan` | id, project_title, scope, phase_id, pm_thread_id, created_at |
| `plan_revision` | plan_id, number, content, hash, state (`proposed`, `approved`, `sent_back`, `replaced`), note, created_at |
| `plan_decision` | plan_id, number, hash, decision, principal, comment, step_comments, decided_at |
| `plan_question` | id, plan_id, number, step_id, question, answer, state, asked_at, answered_at |
| `plan_wake` | key, plan_id, thread_id, purpose, text, state, reason |

Database triggers refuse any update of `content` or `hash`, and any update or delete of a decision.

A plan belongs to the thread that first proposed it. Only that thread may add revisions or answer; a person can move
it to another thread from the screen.

## 14.5 Interfaces

| Tool (through Core's proxy) | Writes | Returns |
|---|---|---|
| `propose_plan` (planId? , baseRevision?, content) | yes | planId, revision, link |
| `answer_plan_question` (questionId, answer) | yes | ok |
| `get_plan` (planId) | no | current revision summary, state, open questions, decision comment |

Wake texts carry ids, comments and only the steps concerned, never the whole plan (`get_plan` returns it on demand).

| Route (`/api/work`, human session only) | Purpose |
|---|---|
| `GET /plans`, `GET /plans/{id}`, `GET /plans/{id}/revisions/{n}` | Read |
| `POST /plans/{id}/revisions/{n}/decision` (hash, decision, comment, stepComments) | Approve or send back |
| `POST /plans/{id}/questions` (hash, questions[]) | Send questions together |
| `POST /plans/{id}/thread` | Move to another thread |

The existing proxy supplies sign-in, CSRF, Origin and the signed person assertion; each route is added to its
allowlist, and writes need the same scope as other approvals.

**Inbox:** one item per proposed revision, `approvalMode: external-screen`, linking to `<web URL>/#plan/<id>`; the
service withdraws it after the decision. The service configuration gains the web URL. A replaced revision's item is
withdrawn when the next one arrives.

## 14.6 Screen

A third tab, 計画, beside 受信箱 and 待機.

| Area | Content |
|---|---|
| List | Plans, what is waiting for the person first |
| Graph | Phases, or tasks containing steps; solid arrows for order, dashed for send-back; shape and word for kind; approval and human steps stand out |
| Hover | One-line summary (also shown on selection, so touch loses nothing) |
| Side panel | Purpose, deliverables, exit criteria, references with why, questions and answers, comment box |
| Bottom bar | Pending questions (send), approve, send back |
| Revision 2+ | Added, changed, removed marks; a switch to show only those |

Layout: `@dagrejs/dagre` for positions and our own SVG. React Flow with ELK is larger and styles elements inline,
which the server's content security policy may not allow (not verified).

## 14.7 Token use

A PM is woken only by: questions sent (once per send, however many), send-back, approval. Answers and proposals wake
nobody. There is no progress notice. Each wake is one PM turn over its whole context, so the screen collects
questions before sending them.

## 14.8 Increments and checks

| # | Content | Check |
|---|---|---|
| 1 | Schema, read routes, Plans screen, sample plan command | **H1 (person, no agent, no tokens):** open the sample plan and say the order, what runs together and where a person approves. Screen changes are made here |
| 2 | `propose_plan`, decisions, inbox item, wakes | Automated |
| 3 | Questions and answers, revision marks | Automated, then **H2 (person, a real PM, light model):** ask for a feature, ask about a step, send back once, approve |

Automated: T1 invalid plans are refused; T2 revision content and decisions cannot be updated (through the service and
in the database); T3 a stale or mismatching decision is refused; T4 an agent caller reaches no decision route or tool;
T5 one wake per send and per decision, also after a restart and a lost reply; T6 a phase plan needs an approved overall
plan naming the phase; T7 only the owning thread revises or answers; T8 revision marks.

During development only affected tests run; the full suites once, before the release.

**Exit criteria:** T1 to T8 pass; H1 and H2 done by the owner; the approved revision in H2 is unchanged afterwards.

**Deployment:** Task service, inbox server and web. No Core or plugin change is planned, so Obsidian stays open. New
tools may only reach threads started after the Task service restarts, and Core caches the tool list (refresh behaviour
to be verified in increment 2).

**Effort:** roughly 2 to 4 hours of agent work, not counting the person's checks and review. H2 uses a paid model and
is run only with the owner's approval.

### To verify first

1. A wake without a release is delivered to a thread whose task is held, so a question can reach a waiting PM. If not,
   the service does not hold the PM's task while a plan is under review, or Core needs a small change.
2. The service's inbox credential may create an `external-screen` item.

## 14.9 Decisions for the owner

| # | Question | Proposed |
|---|---|---|
| 1 | Show added, changed and removed steps between revisions in P1b (the diff view was planned for P4) | Yes, marks only: without it a send-back means re-reading the whole plan |
| 2 | After approval, may the PM start work by itself before P2? | No. It reports that the plan is approved and waits for the person |
| 3 | Check the screen with the sample plan (H1) before the agent side is built | Yes |
