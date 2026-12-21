# 09. Task service, its boundary with Core, and one web shell

Added after the first design review. It replaces the earlier "module inside Core" recommendation.

## 9.1 Three ways to host Task management

| Criterion | A. Module inside Core | **B. Independent service** | C. Same process first, split later |
|---|---|---|---|
| Implementation cost | Lowest | Higher: second process and database, scoped credential, reconciliation, contract tests | B's boundary work, plus a later data move |
| Long-term maintainability | Boundary held by discipline only | Boundary enforced by the process | Depends on the discipline until split |
| Independent update | No. **A Core restart ends every running agent process and its runs** | Yes: update the Task service while agents work | No until split |
| Blast radius of a fault | A fault can take down all runs | Plans and Tasks stop advancing; runs continue | As A until split |
| Testability | Needs Core to test | Runner tested against a fake Core port | As A |
| Source of truth | One database | Two, with disjoint ownership | One, then migrated |
| API boundary | Internal calls | HTTP contract, versioned | Internal port, later HTTP |
| Consistency | One transaction | Outbox, idempotency key, reconciliation | One transaction, which the split must then undo |
| Operations | One process | Two to start, watch, back up and restore | One, then two |

**Recommendation: B, from P1a (approved in review).** The earlier argument for A was that plan state and task creation commit together.
An outbox plus an idempotent create gives the same outcome (no lost start, no double start) with a delay, and Core
already works this way between its own outbox and runs. C pays for B's boundary and then pays again to move data.
The strongest point for B is that it can be updated without stopping agents.

## 9.2 Ownership

| Data | Owner | Others |
|---|---|---|
| Projects, phases, Tasks, steps, plan revisions, approvals, verdicts, comments, references, human steps | **Task service** | Read through its API |
| A2A tasks, runs, sessions, dispatch, agents, roles, permissions, execution settings | **Core** | The service stores only the A2A task id and the outcome it read |
| Inbox items and answers | Inbox server | The service registers and closes its own items |
| Requirements, designs, reports, test results | Git, else Vault | Referenced with version |

The dependency points one way: the Task service calls Core. Core knows nothing of plans.

## 9.3 Starting an attempt

```mermaid
sequenceDiagram
  participant S as Task service
  participant C as Core
  S->>S: transaction: step ready → attempt row + outbox (key)
  S->>C: create A2A task (key, agent, instruction, execution)
  C-->>S: task id (same id for the same key)
  Note over S,C: lost reply: send again with the same key
  C->>C: dispatch and run
  S->>C: read events from cursor
  C-->>S: status, report, verdict
  S->>S: transaction: apply verdict, move cursor
```

| Failure | Behaviour |
|---|---|
| Task service down | Running attempts continue; reports stay in Core; the service reconciles on start |
| Core down | UI still shows plans and accepts approvals; starts wait in the outbox |
| Event cursor too old | The service re-reads every attempt it has open, then resumes from the new cursor |
| Restore of one database from backup | Attempts Core knows and the service does not are listed for a person; nothing is re-run by itself |

## 9.4 Changes Core needs

| # | Change | Size | Phase |
|---|---|---|---|
| C2 | Agent-tool proxy: Core authenticates the thread key and forwards `work` tools to the service with thread, agent and current A2A task. The service supplies the tool list, so later tool changes need no Core update | Medium | P1a |
| C3 | Scoped service credential. Core has a single token and no scopes today. First thread wakes only, later tasks and events | Medium | P1a, P2 |
| C7 | Task holds, and a durable thread wake: idempotent, waits while busy, can be invalidated, knows deleted threads | Medium | P1a |
| C1 | Idempotency key on `POST /a2a/tasks`; same key with a different body is refused | Small | P2 |
| C4 | Structured result (verdict, issue kind, artifacts) on `report_task`, returned on read | Medium | P2 |
| C5 | Execution settings (project, model) on task creation | Medium | P2, P3 |
| — | Event feed | None: use `/events` and the re-read rule above | P2 |

The service never receives an agent's thread key, so it cannot act as that agent.

## 9.5 First schema (service database, draft)

`project`, `phase`, `plan_revision(id, scope, number, content_json, hash, state)`,
`approval(revision_id, hash, principal, device, method, decided_at, decision)`,
`task(id, project_id NULL, phase_id NULL, title, state, paused)`,
`step(id, task_id, key, kind, role, state, round, revision_id NULL)`, `step_need(step_id, needs_step_id)`,
`attempt(id, step_id, round, idempotency_key, a2a_task_id, outcome, verdict)`, `reference`, `comment`,
`outbox`, `work_event`, `cursor`.

## 9.6 Runtime, supervision, location

- TypeScript on Node with SQLite, the same stack as the inbox server.
- Started and watched by the operating system (a scheduled task, as the inbox server is). Core's managed services are
  not a supervisor: no restart, no start at logon.
- Proposed location: new packages in the inbox server's repository (`work-server`, `work-shared`, web routes), in a
  process of its own. **Undecided**: a repository of its own instead.

## 9.7 One web shell

A person uses one application with one sign-in. The back ends stay separate.

```mermaid
flowchart LR
  B[Browser<br/>Inbox · Plans · Tasks] --> W[Inbox server<br/>sign-in, static UI, inbox API]
  W -->|/api/work, signed person assertion| S[Task service]
  S -->|register and close its items| W
  S --> C[Core]
  G[Obsidian plugin] --> C
  G --> W
```

| Concern | Design |
|---|---|
| Entry and navigation | Inbox, Plans, Tasks are routes of one app. An inbox item opens the plan screen in place |
| Sign-in | The inbox server's pairing and session. New scopes need a migration for existing sessions |
| To the Task service | The proxy checks session, CSRF and Origin, strips client credentials, and adds a signed, short-lived assertion (principal, device, method, body hash). The service holds only the public key |
| Notification | One inbox item per approval or human task, registered by the service |
| Approving a plan | On the plan screen, where the thing approved is visible. The item is answered elsewhere, so the inbox cannot approve it; the service records the approval and then closes the item |
| Approving a merge (P1a) | In the inbox item itself, bound to the head commit: there is no plan screen yet |
| Dismissing an item | Is neither approval nor rejection; the request stays open in the Task screens |
| Cost | If the inbox server is down the Plans UI is unreachable (the service keeps running). A UI change means releasing that server |

Rejected: two apps with links (switching, and a shared cookie exposes the session to the second app); the Task service
as front door (every existing client, sign-in origin and phone setup would have to move).

## 9.8 Existing scheduler features

| Feature | Fate | Why |
|---|---|---|
| `handoff_to`, `handoff_brief`, role `routing.on_complete` | **Abolish** after P5 | Process in roles; cannot send back |
| Task chains | **Undecided**: assess after the Task service exists | Exist for routing, but group and dependency code reads their outcomes |
| Task groups, `seal_group`, sync modes | **Keep for A2A only** (fan-out inside one step) | Owned by the requesting agent, one-shot |
| Task dependencies (`after`) | **Keep for A2A only** | Same requester required; a failure cancels dependents for good |
| `delegate_task(s)`, delegation limits | Keep for A2A only | Ad-hoc help inside a step |
| Dispatch and dispatch id, outbox, recovery, wake coalescing, execution settings, provider usage cap, cancel | **Reused through Core's API** | Starting and running an attempt stays entirely in Core |
| Order, join, send-back, phase and Task budgets, waiting for people in a plan | **Moved to the Task service** | They are plan meaning |

Two things exist twice on purpose: a join (plan graph vs A2A groups) and an outbox (one per database). Their meanings
differ, and with a separate service code cannot be shared anyway.
