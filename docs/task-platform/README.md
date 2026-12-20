# Task-centred agent collaboration: design for review

Status: **proposal, awaiting human review.** No product code has been changed. Investigated at `27038bfb`
(`next`), 2026-12-20.

The request: `タスク中心のAgent協調基盤の再設計.md` (in the owner's vault). The Phase 3 Waterfall handoff
(`handoff_to`) is withdrawn as a way to express a development process. A2A transport, execution, persistence and
notification control stay.

## Recommendation

| Topic | Recommendation |
|---|---|
| Management Task vs A2A Task | **A layer over A2A** (option C). An A2A task is one execution attempt of one step |
| Where it lives | **A module inside Core** with its own tables and `/work` API; it can be split out later |
| Source of truth | State in Core's database. Documents stay in Git or the Vault and are referenced with a version |
| Plan format | **Structured data** (steps, dependencies, verdict transitions), immutable per revision, hashed |
| Who advances work | A deterministic runner for an approved revision. The PM agent is woken only on exceptions |
| Roles | Permissions, limits, provider settings and instructions only. No "who is next" |
| UI | **Web UI served by Core**; the inbox server only notifies and links; the plugin shows status |
| Graph | Generated from the executed plan data. Never drawn separately by an AI |

```mermaid
flowchart LR
  H((Person)) -->|request| PM[PM agent]
  PM -->|propose_plan| W
  H -->|review, approve, do human tasks| UI[Web UI]
  UI --> W
  subgraph Core
    W[Work module<br/>plans · tasks · runner] -->|start step, idempotent| A[A2A tasks<br/>dispatch · runs]
    A -->|events, verdicts| W
  end
  A --> AG[Developer / QA / Reviewer]
  W -->|approval or human task, with link| I[Inbox server]
  I --> H
  W -->|exceptions only| PM
  G[(Git / Vault documents)] -.referenced by path and version.- W
```

## What changes in the current implementation

| Keep | Change | Stop using for planned work |
|---|---|---|
| A2A task and its state machine, outbox, dispatch, recovery, task tools, inbox transport, role instructions and permissions | Role policy (drop `routing`, `synchronization`), human wait rules, root budget accounting, wake retry, answer routing | `handoff_to`, `handoff_brief`, task chains, task groups, task dependencies |

## Trade-offs to accept

1. **Core grows.** A separate service would be easier to maintain in isolation, but plan state and task creation could
   no longer commit together, A2A task creation is not idempotent over HTTP today, and the service would hold the full
   operator token.
2. **A new browser sign-in in Core.** This is the price of a web UI that works with Obsidian closed.
3. **An approval is a record, not a lock.** Agents run as the same OS user and can reach the operator token
   ([`13-credential-boundary`](../a2a/13-credential-boundary.md)). The design gives agents no tool to approve, but it
   cannot stop a process that goes looking for credentials.
4. **No expression language in plans.** Branches are limited to declared verdicts. Anything else wakes the PM.

## Decisions needed from a person

| # | Question | Proposed default |
|---|---|---|
| 1 | Where is the review and task UI? | Web UI served by Core |
| 2 | Is review from a phone needed in the first release? | No; loopback only first |
| 3 | Does every phase completion need a person's acceptance? | Only where the plan places an approval step |
| 4 | Module inside Core, or a separate service now? | Module |
| 5 | Is a trusted-local approval record enough? | Yes |

## Documents

| | |
|---|---|
| D1 | [Current state and gaps](01-current-state-and-gaps.md) |
| D2 | [Use cases and operation scenarios](02-use-cases.md) |
| D3 | [Architecture comparison](03-architecture-comparison.md) |
| D4 | [Recommended architecture](04-recommended-architecture.md) |
| D5 | [UI and operations](05-ui-and-operations.md), [non-product prototype](prototype/index.html) |
| D6 | [Migration](06-migration.md) |
| D7 | [Development plan](07-development-plan.md) |
| D8 | [Verification plan](08-verification-plan.md) |
