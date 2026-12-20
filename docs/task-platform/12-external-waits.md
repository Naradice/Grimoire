# 12. Waiting for external events

Added requirement: a Task can wait for something outside (a PR review, a merge, a CI result) without any agent
running, and continue by itself. Today an agent says it will act after an approval, and then nothing watches.

## 12.1 What exists today

| Piece | Finding | Use |
|---|---|---|
| Pull request reviews in daily work | Real GitHub reviews with `APPROVED` or `CHANGES_REQUESTED` and a `commit_id` (recent pull requests checked) | The verdict of record |
| Who posts them | The AI reviewer posts through **the owner's own account**; the developer account opens the pull request | The account alone cannot tell the AI reviewer from the person |
| Asking for a review | A local bridge (`review_pipelines`) picks up new posts and sends them to a ChatGPT web tab, with job states such as queued for browser, waiting for a person, completed, and a check that the answer was posted | Keep for asking; read its job state for health |
| Its GitHub watcher | Watches the developer's posts, to create review jobs. It does not watch for review results | Reuse its ideas: watermark, de-duplication ledger, last error, circuit breaker |
| Core A2A | `task_waits` has kinds and deadlines but no production caller; outbox and wake coalescing work | Reuse delivery; waits for plans live in the Task service |
| Agent Hub | Lets agents read pages of a signed-in browser under approval | Not an event source |

## 12.2 A wait is a step

`wait` is a step kind, not a pull request feature. A `check` step can also name an external reviewer, in which case the
observed result is its verdict.

```json
{ "id": "review", "kind": "wait", "needs": ["impl"],
  "source": "github.review", "review": "code",
  "subject": { "repo": "owner/name", "number": "from:impl" },
  "reviewer": "configured reviewer account",
  "onOutcome": { "changes_requested": { "sendBack": "impl" }, "approved": "pass", "closed": "attention" },
  "maxRounds": 3, "remindAfter": "4h", "attentionAfter": "24h" }
```

`review` is `code`, `plan` or `result`. The same fields are what `await_review` records dynamically
([13](13-p1a-detailed-design.md), which also has the matching rules and supersedes the sketches below where they differ).

| Style | Who registers it |
|---|---|
| Waterfall | Written in the approved plan |
| Agile or standalone | The agent calls `await_review`, then ends its turn. On an outcome the same session is resumed, or the PM is woken, as registered |

Registering, changing and removing: the plan changes through revisions; a dynamic wait is changed or cancelled by its
owner agent, the PM or a person. Cancelling or finishing the Task removes its waits. Agents may only name repositories
a person has allowed.

## 12.3 Observing is separate from deciding

```mermaid
flowchart LR
  G[GitHub] --> A[Source adapter<br/>no LLM]
  R[review_pipelines] --> A
  A -->|observation| E[Wait evaluator]
  E -->|outcome| Run[Runner: send back, pass, wake, ask a person]
```

An **observation** is a fact: source, subject, event id, commit, actor, state, time, link, and the health of the check.
The adapter knows nothing of Tasks. The evaluator matches observations to waits and decides nothing beyond the
declared outcomes.

## 12.4 Where the watcher runs

| Placement | For | Against | Verdict |
|---|---|---|---|
| Core | Already runs | A restart stops all agents and watching together; Core would learn about plans and GitHub | No |
| **Adapter module inside the Task service** | Waits are its steps; one process; watching survives a Core restart | A fault in the adapter touches the service | **Yes** |
| Independent watcher service | Cleanest separation, own updates | A third process and another protocol for one source | Later, if other consumers appear; the observation interface allows it |
| `review_pipelines` | Already polls GitHub | Its job is carrying requests to ChatGPT; unrelated changes would share a release | No; used through its API |
| Agent Hub | — | Built for agents reading browser pages | No |

## 12.5 GitHub access

| Method | Notes | Use |
|---|---|---|
| REST polling with `ETag` | An authenticated `304` does not count against the primary rate limit. Serial requests, fixed interval, honour `retry-after` and `x-ratelimit-reset` | **First release**, about once a minute per active subject |
| Webhooks | Need a public address; failed deliveries are not redelivered automatically | Not now |
| `gh webhook forward` | Documented as not for production | No |
| `gh event listen` | A preview feature of the CLI: outbound, events carry no detail and are not replayed | Possible accelerator; polling stays the source of truth |

Credential: a fine-grained, **read-only** token for the chosen repositories (pull requests, issues, checks, commit
statuses), held by the Task service and never given to agents. The exact permission list is to be verified in P0.
Asking for a review goes through the bridge's own token.

## 12.6 Rules

| Concern | Rule |
|---|---|
| Already satisfied when registered | Every check reads current state, so it completes at once, subject to the rules below |
| Bound to a commit | An approval counts only if its `commit_id` equals the current head. A push after approval makes it stale and the wait continues. Merge only with the approved head |
| Linking | Only an explicit link to the request ([13 §13.4](13-p1a-detailed-design.md)); never time or commit alone |
| Old reviews after a fix | A consumed review id is never used again; a new round needs a review of the new head |
| Which reviewer | Configured account, and a match to the request ([13 §13.4](13-p1a-detailed-design.md)): one account serves two parties |
| Comments instead of reviews | A plan or result review, or a repeated request. Matched to its request and read with a fixed verdict table ([13 §13.4](13-p1a-detailed-design.md)); anything else goes to a person or the PM. No model reads it |
| `COMMENTED`, `PENDING`, dismissed | Not a verdict |
| Duplicates | Observation key: source, subject, event id, state. A step transition happens once |
| Agent busy when it arrives | The outcome is stored first; the wake waits for the thread (needs the lost-wake fix, [11](11-p0-findings.md)) |
| Restart | Waits are persisted; on start every active subject is read again. Nothing depends on a live event stream |
| Waiting vs cannot check | Each wait shows last successful check and last error. `401`, `403`, `404` ask for attention at once; network errors after several tries |
| Request went nowhere | Bridge job stuck, waiting for a person, or answered but not posted → attention, not silent waiting |
| Deadline | Reminder, then attention. Time alone never fails the step |
| A person's approval | A merge approval is given in an inbox approval item in P1a, on the Task screens later. A GitHub `APPROVED` from the owner's account is **not** treated as the person's approval |

## 12.7 The review loop

```mermaid
stateDiagram-v2
  [*] --> requesting
  requesting --> watching: post verified, head recorded
  watching --> fixing: changes requested
  fixing --> requesting: new commit
  watching --> stale: head moved
  stale --> requesting
  watching --> attention: cannot check, overdue, unrecognised, closed
  watching --> passed: approved on head
  passed --> merge_approval: plan asks a person
  merge_approval --> wait_merge
  wait_merge --> [*]: merged
```

The developer agent posts the request (as today, and the bridge picks it up); the wait starts only when the service
has verified that post.

## 12.8 Screens

A wait shows: what it waits for, watching / cannot check / overdue, last check, what happens on each outcome, the
round, and a link. Actions: check now, stop watching, change the deadline.

## 12.9 Later sources

CI (`check_suite` of the head commit), deployment, Study Manager experiment completion: each is another adapter that
produces observations. **None is in P1a or otherwise scheduled**; the interface only leaves room for them.
