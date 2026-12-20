# 13. P1a detailed design: waiting for review results

Status: **implemented and deployed (2026-12-20).** The text below is the design as approved with corrections (R7 to R10
included) and is kept as that record; "will" statements describe the plan at that time. In the owner's trial the two
review flows passed; the report of a review-bridge problem was not verified.

## 13.1 Scope

| In | Out |
|---|---|
| Pull request reviews (`APPROVED`, `CHANGES_REQUESTED`) | CI and check results |
| Plan and result reviews written as Issue comments | Sources other than GitHub |
| Merge approval by a person, and observing the merge | Plans, the runner, parallel work (P1b, P2 and later) |
| A standalone Task holding `wait` steps, resuming existing agent threads | Starting new A2A tasks from the service |
| A waits screen and inbox notices | Chats on providers Core does not run |

In P1a the agents keep working as they do today. The service only takes over *waiting* and *waking*.

## 13.2 Parts

```mermaid
flowchart LR
  A[Agent thread] -->|work tools via Core proxy C2| S[Task service]
  S -->|thread wake C7| C[Core]
  C --> A
  A -->|posts the request with gh| GH[GitHub]
  RP[review_pipelines] -->|picks up the post, sends to ChatGPT| GPT[ChatGPT]
  GPT -->|review or comment| GH
  S -->|read only| GH
  S -->|read job| RP
  S <-->|approval items| I[Inbox server]
```

| Change | Where |
|---|---|
| Task service: database, tools, GitHub adapter, evaluator, wake outbox | New |
| C2 tool proxy; C3 a credential limited to thread wakes; C7 thread wake | Core |
| `/api/work` proxy, signed assertion, Waits screen | Inbox server |
| Read-only token and lookup of a job by source post | review_pipelines (small) |

## 13.3 Registering and waking (R1)

```mermaid
sequenceDiagram
  participant A as Developer or PM thread
  participant S as Task service
  participant G as GitHub
  participant C as Core
  A->>S: prepare_review_request(repo, number, kind, head)
  S-->>A: requestId and a marker block
  A->>G: open the PR or comment, with the block
  A->>S: await_review(requestId, post URL, then: resume me / wake PM)
  S->>G: check: post exists, right author, marker, head
  S-->>A: watching (or an error: you are NOT waiting)
  Note over A: the turn ends; no agent runs
  S->>G: poll
  G-->>S: review
  S->>S: transaction: observation, outcome, wake in outbox
  S->>C: wake thread (key)
  C->>A: same conversation, when idle
  S->>C: wake status until completed
```

| Rule | Design |
|---|---|
| A wait exists only if registration returned `watching` | The tool returns success only after the wait is committed and a first read of GitHub worked. Any failure returns an error saying nothing is being waited for |
| Retried registration | `requestId` is the idempotency key: the same wait is returned |
| Result already there | The first read finds it and the outcome is queued at once |
| Agent still running when the result arrives | The wake waits in Core until the thread is idle, with no attempt limit for a busy thread |
| Thread working on an A2A task | Core places a hold on it, see 13.3.1 |
| Which thread can be resumed | A Core thread (Claude, Codex, Antigravity) with stored settings. Others get an error at registration |
| Session | Core resumes the thread's last provider session. If the provider lost it, the wake text carries the Task summary, so the agent can continue |
| Agent says it will wait but does not call the tool | Cannot be forced. Role instructions require the tool, and the waits screen shows what is really watched |

Wait states: `registering → watching → triggered → delivering → done`, with `aborting`, `attention`, `cancelled` and
`superseded`.

### 13.3.1 Two databases (R8)

The service coordinates; Core keeps a **hold** `{waitId, thread, A2A task?}`. While a hold exists Core moves the task
to `INPUT_REQUIRED` in the same transaction, sends no "input required" notice to the requester, and neither stall
resumes, fails nor completes the task when a turn ends.

Order of `await_review`: (1) the service stores the wait as `registering`; (2) it places the hold, idempotent by
`waitId`; (3) it reads GitHub and verifies the post; (4) it commits `watching` and answers. Nothing is delivered before
step 4.

| Failure | Recovery |
|---|---|
| Service unreachable | Error to the agent; nothing exists |
| Hold refused, or its reply lost and a retry cannot confirm it | Error; the wait becomes `aborting` until Core confirms the release |
| GitHub read or post check fails | Release the hold; error |
| Committed, but the reply to the agent is lost | The same `requestId` returns the same wait. If the agent never retries, the hold and the wait agree and watching continues |
| The tool call times out and the turn ends | A wait still `registering` after 2 minutes is aborted: the task returns to `WORKING` and the thread is told it is **not** waiting |
| Review arrives during registration | Read at step 3, stored, delivered after step 4 and after the turn ends |
| Either side restarts | Holds and waits are compared. A hold without a wait is released with that notice; a wait without a hold places it again, or asks for attention if the thread is gone |

### 13.3.2 When only the PM is told

Each outcome names who is woken and what happens to the waiting thread's A2A task.

| Outcome | Waiting task (developer) | Wake |
|---|---|---|
| Changes requested | Back to `WORKING` | The developer |
| Approved, developer continues (for example merges) | Back to `WORKING` | The developer |
| Approved, only the PM is told, and the PM requested the task | **Completed** by Core on release, result "approved: URL", recorded as written by the system | The ordinary completion notice; no second wake |
| Approved, only the PM is told, and someone else requested it | Completed the same way | Completion notice to the requester and one wake to the PM |
| Limit reached, or attention | Stays `INPUT_REQUIRED` | The PM |
| Wait cancelled | Back to `WORKING` | The developer, saying why |

A thread with no A2A task has only the wake.

## 13.4 Matching a result to a request (R2, R7)

The request record: `requestId`, Task, wait, round, kind (`code`, `plan`, `result`), repository, number, head SHA
(code), **versions of the reviewed material** (plan, result), developer and reviewer accounts, request post id and
hash, time, bridge job ids, consumed review or comment id.

Reviewed material is what the verdict is about: an Issue body (hash), a comment (id and hash), a file at a commit, or a
pull request head. The service reads and hashes each at registration and on every poll; a changed version supersedes
the request and its verdict. In P1a material must be readable from GitHub; anything else is refused at registration.

The marker block at the top of the post:

```text
<!-- task-review req=<requestId> head=<sha or none> material=<hash> -->
Copy the line above as the first line of your review, and state the verdict as
"判定: APPROVE" or "判定: REQUEST_CHANGES". For a pull request add "Reviewed-Commit: <sha>".
```

A candidate needs an **explicit link** to the request, one of:

1. it echoes the marker with this `requestId`;
2. the bridge job made from the request post (following `merged_into`) reports this review or comment URL.

There is no third rule: position in time or a matching commit never links a result. And it must pass **every** check:

| Check | Requirement |
|---|---|
| Author | The configured reviewer account |
| Repository and number | Those of the request |
| Time | Posted after the request post |
| Commit (code) | Review `commit_id`, and `Reviewed-Commit` in the body, equal the requested head. A comment must state it |
| Material (plan, result) | Unchanged since registration |
| Verdict | A formal review's GitHub state. For a comment, the fixed table: `APPROVE`, `approved`, `承認` → approved; `REQUEST_CHANGES`, `revisions_requested`, `要修正`, `concerns` → changes requested |
| Not used | The id was never consumed |

A failed or missing check, both rules pointing at different requests, or two different verdicts → attention. Nothing is
guessed. A newer request for the same subject supersedes the older one, whose late answer is recorded and not used. A
plan review by ChatGPT is a reviewer's verdict, never a person's approval.

The bridge already reports a URL for 54 of 55 completed GitHub jobs in its history, so rule 2 does not depend on
ChatGPT copying the marker. When the bridge merges unsent posts into one job, the combined prompt contains them all,
and the answer is linked to the newest open request only.

## 13.5 Head changes before the merge (R3)

```mermaid
stateDiagram-v2
  [*] --> review
  review --> merge_approval: approved on head H
  merge_approval --> merging: person approves H
  merging --> done: merged with head H
  review --> review: head moved, ask again
  merge_approval --> review: head moved
  merging --> review: head moved
  merging --> attention: closed, or merged with another head
```

- The head is read on every poll until the pull request is closed.
- A new head marks the review verdict and any merge approval as superseded (kept as history), withdraws the open inbox
  item, and returns to review.
- The inbox approval item carries `H` as its subject hash. An answer for another hash is refused.
- The merge is asked with `gh pr merge --match-head-commit H`, by the agent or the person.
- After the merge, the merged head is compared with `H`; a difference is reported. Nothing in this design can stop a
  person or an agent with `gh` from merging anyway; branch protection with stale-approval dismissal would.
- A moving base branch with an unchanged head is not handled in P1a.

## 13.6 Loss, duplicates, restart (R4)

| Hop | Against loss | Against duplicates |
|---|---|---|
| Agent → service | Error returned to the agent; it retries | `requestId` |
| GitHub → service | State is read, not events; full pagination | Observation key: subject, event id, state |
| Service → Core | Outbox until Core reports the wake's run completed | Wake key `wait:round:outcome`, unique in Core |
| Post → bridge → ChatGPT | No job for the post after 5 minutes, a stuck or waiting job, or completed without a post → attention | A second job's answer is a second candidate, handled by 13.4 |
| Service ↔ inbox | Item registered from the outbox; answers claimed with a lease | Item key per Task and head |

The bridge can lose a request today (watermark saved before the job is queued; `triaging` never resumed after a
restart; only 30 comments read per poll; 100 jobs kept). These are its defects, to fix there; P1a detects the loss
instead of relying on them.

| On a Core restart | Behaviour |
|---|---|
| A running turn | Ends. A wake's run is re-queued once, telling the agent to check what was already done; an A2A task is *interrupted* |
| Waiting for a person's answer | The inbox item and the wait stay; nothing is resumed |
| Waiting for an external event | Unaffected: the wait is in the service. Queued wakes are kept |
| Thread whose tool servers need secrets | Cannot be woken until the plugin gives it a turn: shown as attention |

The existing lost wake to a busy thread is a separate defect with its own fix; C7 does not use that path.

## 13.7 Wake lifecycle (R9)

Core's wake has its own states; the service tracks them and never treats one as another.

| State | Meaning |
|---|---|
| `registered` | Core stored it. It is not running yet |
| `starting`, `running` | A run was started for it |
| `completed` | The run ended. It does **not** mean the agent did what was asked |
| `failed`, `invalidated`, `undeliverable` | Not delivered; the reason is kept |

| Situation | Behaviour |
|---|---|
| Head moved or wait cancelled, wake not started | Invalidated in Core; it never runs |
| …already running | Core says so. A second wake says the first notice is void |
| Any tool call quoting a superseded request or wait | Refused. The service advances only from its own observations, never from what an agent did after a notice |
| Thread deleted or archived | Core does not know this today. The plugin must tell Core (part of C7); the wake becomes `undeliverable` → attention. No new thread is created in its place |
| Thread busy for a long time | The wake waits without using attempts. Shown after 30 minutes, attention after 4 hours; never forced in |
| Core restarts during a wake's run | Re-queued once, with "check what was already done before acting". A second interruption → attention |

**Limit.** A wake can be delivered more than once around a restart, and nothing here makes `git push`, a GitHub post or
a merge happen exactly once. The request marker lets an agent find a post it already made, and
`--match-head-commit` stops a merge of the wrong commit; other external effects are not guaranteed.

## 13.8 Review limit and permissions (R10)

- The limit is counted on the **Management Task**: every consumed "changes requested" verdict, default 3. New request
  ids, new posts and a new pull request from the same thread stay in the same open Task and do not reset it. A second
  cap, 10 requests per Task, stops loops made of re-requests.
- At either limit nothing more is sent to the developer. The PM is woken with the history, and decides to stop, change
  the work, or extend once by 2. Anything beyond needs a person.
- Starting a fresh Task for the same pull request or Issue needs the PM or a person.

| Who may be woken by a wait | Checked |
|---|---|
| The waiting thread itself | — |
| The requester or root of its A2A task, or the thread that started it | By Core from its own lineage, at registration and again at delivery |
| A project PM thread | Only one a person designated |

Any other target is refused. Waits can be listed and cancelled by their owner, the notified PM and a person.
Repositories are allowed by a person only.

## 13.9 Interfaces

Agent tools (proxied; the caller's thread, agent and task come from Core):

| Tool | Result |
|---|---|
| `prepare_review_request(repo, number?, kind, head?, materials?, taskId?)` | `requestId`, marker block |
| `await_review(requestId, postUrl, onApproved, onChanges)` | `watching` or an error |
| `list_waits()`, `cancel_wait(waitId)`, `extend_review_limit(taskId)` | As permitted above |

| Core route (service credential only) | Purpose |
|---|---|
| `PUT`/`DELETE /a2a/threads/{id}/holds/{waitId}`, `GET /a2a/holds` | Hold, release (with `resume` or `complete`), reconcile |
| `POST /a2a/threads/{id}/wakes`, `GET .../wakes/{key}`, `POST .../wakes/{key}/invalidate` | Durable wake |

Bridge (read-only token, this call only): `GET /api/v1/jobs?source_event_key=` returning job id, state,
`merged_into` and the answer URL.

Tables: `task`, `wait`, `review_request`, `material`, `observation`, `candidate`, `approval`, `wake_outbox`,
`work_event`, `repository_allowed`, `thread_designation`, `source_health`.

Credentials: a read-only GitHub token **per repository owner** (a fine-grained token reaches one owner only) with read
access to pull requests, issues and contents, confirmed at setup from GitHub's `X-Accepted-GitHub-Permissions` header;
the bridge's read token; the inbox service token; the Core service credential. None is given to agents.

Polling: every 60 s per active subject with `ETag`, serial, honouring `retry-after`. `401`, `403`, `404`: attention at
once. Other errors: after 5 in a row. A reminder after 4 h, attention after 24 h; time never fails a wait.

Screen (one route in the shared shell): each wait with what it waits for, watching / cannot check / overdue, last
successful check, next action, round out of the limit, links, and check now / stop.

## 13.10 Order of work

1. Core: C7 holds and wakes. 2. Core: C2 proxy and C3 credential. 3. Task service with a fake GitHub and bridge.
4. Bridge: read token and job lookup. 5. Inbox server: proxy, assertion, Waits screen. 6. Role instructions.
7. The three human trials.

While developing, run only the affected tests; full suites run once, before merging to production and building.

## 13.11 Exit criteria

### Automated (fake GitHub, bridge and Core where noted)

| # | Verifies |
|---|---|
| T1 | A late answer to a superseded request, an old-head review, an unlinked review and a consumed id are never used |
| T2 | Every partial failure of 13.3.1 ends either watching or clearly not waiting, with no orphan hold |
| T3 | An invalidated or superseded wake advances nothing; a running one is followed by the void notice |
| T4 | The limit holds across new request ids, posts and pull requests; extension rules |
| T5 | Disallowed repositories and notify targets are refused, at registration and delivery |
| T6 | A changed Issue body, comment or file supersedes the verdict |
| T7 | No agent run while waiting; result already present; result during a turn: delivered once |
| T8 | Restart of Core or the service while waiting, registering and delivering (real Core, synthetic provider) |
| T9 | Head moves after approval and after merge approval; merged head differs |
| T10 | Revoked token, missing or stuck bridge job: shown as a problem, not as waiting |

### Operated by the owner (three)

| # | Scenario | Passes when |
|---|---|---|
| H1 | A real pull request: changes requested, fix, approval, merge approval in the inbox, merge | The developer resumes by itself, the PM is told, the merged commit is the approved one |
| H2 | A real plan review on an Issue | The verdict reaches the right thread |
| H3 | Close the ChatGPT tab, then look at the Waits screen | It says the request was not sent, and what to do |

## 13.12 P0 items

| Item | State |
|---|---|
| Linking without ChatGPT's help | **Resolved**: the bridge records the answer URL (54 of 55) |
| Token permissions | Narrowed to pull requests, issues, contents (read), one token per owner; confirmed when the tokens are made |
| Thread deletion and archive | **Resolved**: Core does not know; added to C7 |
| review_pipelines read lookup | **Agreed**; specified in 13.9 |
| Lost wake fix | **Agreed** as independent; committed on its own branch, not merged |
| Read-only tokens, ChatGPT project instructions | Owner, before H1 |
| Worktree isolation | Deferred to P3 |
