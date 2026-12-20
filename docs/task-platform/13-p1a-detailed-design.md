# 13. P1a detailed design: waiting for review results

Status: **for review; not implemented.** Answers review points R1 to R4.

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
| Thread working on an A2A task | Registration moves that task to `INPUT_REQUIRED` in the same proxied call, so ending the turn neither fails nor completes it. Delivering the wake moves it back to `WORKING` |
| Which thread can be resumed | A Core thread (Claude, Codex, Antigravity) with stored settings. Others get an error at registration |
| Session | Core resumes the thread's last provider session. If the provider lost it, the wake text carries the Task summary, so the agent can continue |
| Agent says it will wait but does not call the tool | Cannot be forced. Role instructions require the tool, and the waits screen shows what is really watched |

Wait states: `preparing → watching → triggered → delivering → done`, with `attention`, `cancelled` and `superseded`.

## 13.4 Matching a result to a request (R2)

The request record: `requestId`, Task, wait, round, kind (`code`, `plan`, `result`), repository, number, head SHA
(code) or hash of the request post (plan, result), developer and reviewer accounts, request post id, time, bridge job
id once found, consumed review or comment id.

The marker block at the top of the post:

```text
<!-- task-review req=<requestId> head=<sha or none> -->
Copy the line above as the first line of your review, and state the verdict as
"判定: APPROVE" or "判定: REQUEST_CHANGES".
```

A candidate is accepted by the first rule that holds:

1. It echoes the marker with this `requestId`.
2. The bridge job made from the request post (following `merged_into`) reports this review or comment URL.
3. Formal reviews only: `commit_id` equals the requested head, the body's `Reviewed-Commit` equals it, it was
   submitted after the request post, and this is the only open request for that head.

Nothing matching → it is shown as an unmatched review and the Task asks for attention. It is never guessed.

| Case | Behaviour |
|---|---|
| Second request on the same head | The new request supersedes the old one. ChatGPT may answer with a comment keeping its earlier verdict: rules 1 and 2 cover comments |
| An id already consumed | Never used again |
| Two answers to one request | The first is used; a later, different verdict raises attention |
| Review of an older head | Stale; ignored and recorded |
| The owner's own comment from the same account | Matches no rule |
| Verdict text in a comment | Fixed table only: `APPROVE`, `approved`, `承認` → approved; `REQUEST_CHANGES`, `revisions_requested`, `要修正`, `concerns` → changes requested. Missing, conflicting or anything else (for example a withheld draft approval) → attention |

A formal review's verdict is its GitHub state, not its text. A plan review by ChatGPT is a reviewer's verdict; it
never stands in for a person's approval.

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

## 13.7 Interfaces

Agent tools (proxied; the caller's thread, agent and task come from Core):

| Tool | Result |
|---|---|
| `prepare_review_request(repo, number?, kind, head?)` | `requestId`, marker block |
| `await_review(requestId, postUrl, onApproved, onChanges)` | `watching` or an error. Targets: this thread, or a named PM thread |
| `list_waits()` / `cancel_wait(waitId)` | Own Task's waits |

Core: `POST /a2a/threads/{id}/wakes {idempotencyKey, text, taskId?}` and `GET .../wakes/{key}`, accepted with the
service credential only.

Tables: `task`, `wait`, `review_request`, `observation`, `candidate`, `approval`, `wake_outbox`, `work_event`,
`repository_allowed`, `source_health`.

Credentials: a read-only GitHub token (the service only), the bridge's read token, the inbox service token, the Core
wake credential. None is given to agents.

Polling: every 60 s per active subject with `ETag`, serial, honouring `retry-after`. `401`, `403`, `404`: attention at
once. Other errors: after 5 in a row. A reminder after 4 h, attention after 24 h; time never fails a wait.

Screen (one route in the shared shell): each wait with what it waits for, watching / cannot check / overdue, last
successful check, next action, round, links, and check now / stop.

## 13.8 Order of work

1. Core: C7 thread wake. 2. Core: C2 proxy and C3 credential. 3. Task service with a fake GitHub.
4. Bridge: read token and job lookup. 5. Inbox server: proxy, assertion, Waits screen. 6. Role instructions.
7. Trial on a real pull request and Issue.

While developing, run only the affected tests; full suites run once, before merging to production and building.

## 13.9 Exit criteria (operated by the owner)

| # | Scenario | Passes when |
|---|---|---|
| E1 | Pull request: request, changes requested, fix, re-request, approval | The developer is resumed in the same conversation; the PM is woken on approval; no one restarts an agent by hand |
| E2 | While waiting | No agent run and no tokens used |
| E3 | Issue plan review by comment | Changes requested and approval each reach the right thread |
| E4 | Result already posted before registering; result arriving while the agent runs | Both delivered exactly once |
| E5 | Re-request on the same head; old-head review; owner's unrelated comment | None consumed wrongly |
| E6 | Push after approval, and after merge approval | Both approvals superseded; review asked again |
| E7 | Merge approval in the inbox, then merge | Merged head equals the approved head, and is reported |
| E8 | Stop and start Core, then the service, while waiting and during delivery | Nothing lost or repeated |
| E9 | Token revoked; bridge tab closed | Shows "cannot check" or "request not sent", not normal waiting |
| E10 | Registration fails (service stopped) | The agent is told it is not waiting and reports it |

Measure: agent runs per review round (one per outcome), and the time from a posted result to the wake (about a minute).

## 13.10 Left in P0 before building

| Item | Who |
|---|---|
| Try whether ChatGPT echoes the marker and the verdict line (one real review) | Owner and agent |
| Put the verdict line and marker rule in the ChatGPT project instructions | Owner |
| Create the read-only GitHub token; confirm the exact permissions | Owner |
| Agree the small review_pipelines change (read token, job lookup, optional marker in its footer) | Owner |
| Merge the lost-wake and tool-permission fixes into `next` | Owner approval |

Folder isolation for parallel developers stays open; it blocks P3, not P1a.
