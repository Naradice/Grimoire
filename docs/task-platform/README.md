# Task-centred agent collaboration: design for review

Status: **the proposal of documents 01 to 12, followed by the phase plans.** P1a is implemented and deployed; P1b is
implemented and accepted, not deployed; P2a is designed (diff review pending), and P2a and later are not implemented. Each phase plan (13 to 15) carries its own status.
The survey and proposal describe the code before any of this, investigated at `27038bfb`
(`next`, not yet on the remote), 2026-12-20. Revised after the first design review.

The request: `タスク中心のAgent協調基盤の再設計.md` (in the owner's vault). The Phase 3 Waterfall handoff
(`handoff_to`) is withdrawn as a way to express a development process. A2A transport, execution, persistence and
notification control stay.

## Recommendation

| Topic | Recommendation |
|---|---|
| Management Task vs A2A Task | **A layer over A2A.** An A2A task is one execution attempt of one step |
| Where it lives | **An independent Task service** that drives Core over HTTP (changed from "module inside Core") |
| Source of truth | Plans, Tasks and approvals: the service. Execution: Core. Documents: Git or Vault, by version |
| Plan format | Structured data, immutable per revision, hashed |
| Who advances work | A deterministic runner for an approved revision; the PM agent only on exceptions |
| Roles | Permissions, limits, provider settings and instructions. No "who is next" |
| UI | **One web shell** (the inbox server) with Inbox, Plans and Tasks; back ends stay separate |
| Hierarchy | Project and phase are optional; a single Task can be started on its own |
| External events | A `wait` step; watched without any model by an adapter in the Task service ([12](12-external-waits.md)) |

```mermaid
flowchart LR
  H((Person)) --> UI[One web app<br/>Inbox · Plans · Tasks]
  UI --> I[Inbox server]
  I -->|proxy with signed identity| S[Task service<br/>plans · tasks · approvals · runner]
  S -->|start attempt, idempotent| C[Core<br/>A2A · runs]
  C --> AG[PM / Developer / QA / Reviewer]
  AG -->|work tools, proxied by Core| S
  G[(Git / Vault)] -.referenced by version.- S
```

## Approval rules

A person approves the overall plan, with what the PM may use. Inside that the PM details and starts the phases; **a phase
waits for a person only where the person marked it as important** ([21](21-pm-delegation-design.md), decided on 2026-12-27,
being implemented: until a project is left to its PM, each phase's detailed plan is approved before it starts).

What still waits for a person in a project left to its PM:

- a new revision of the overall plan;
- a phase plan outside what the PM may use, where the PM gives a reason (else it is refused);
- a change that redoes something already done outside the service, that touches a human or approval step, or that is of a run a
  person approved;
- every human or approval step of the approved human work, which only the person can take off;
- a merge, as the merge policy says ([16](16-p2b-detailed-design.md)).

Acceptance at the end of a phase is needed only where the plan has an approval step.

## Accepted trade-offs

1. A second process and database to run, back up and keep compatible with Core.
2. The Plans UI is unreachable while the inbox server is down.
3. The approval record is not a security boundary against a hostile local process ([10](10-approval-and-credentials.md)).
4. No expression language in plans.

## Open decisions

| # | Question | Proposed |
|---|---|---|
| 1 | Independent Task service | Approved |
| 2 | Code location | Packages in the inbox server's repository, own process |
| 3 | Does a standalone Task (no project or phase) need plan approval? | No: the person's request authorises it |
| 4 | In an Agile phase, may the PM add Tasks inside the approved goal and limits without re-approval? | Yes |
| 5 | Folder isolation per parallel Developer | Decide in P0 |
| 6 | Small change in review_pipelines (read token, job lookup) | Yes |

Decided: P1a (waiting for reviews) comes first; a separate GitHub account for the AI reviewer is not required.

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
| 09 | [Task service, Core boundary, web shell, existing scheduler features](09-task-service-and-shell.md) |
| 10 | [Approval and credentials](10-approval-and-credentials.md) |
| 11 | [P0 findings](11-p0-findings.md), including the restart behaviour and the lost wake |
| 12 | [Waiting for external events](12-external-waits.md) |
| 13 | [P1a detailed design and exit criteria](13-p1a-detailed-design.md) |
| 14 | [P1b detailed design: see and approve a plan](14-p1b-detailed-design.md) (implemented and accepted, not deployed) |
| 15 | [P2a detailed design: run an approved phase](15-p2a-detailed-design.md) (approved with corrections; awaiting diff review) |
| 16 | [P2b detailed design: Tasks on their own, waits in a run, merge policy](16-p2b-detailed-design.md) (design approved) |
| 17 | [P3 detailed design: parallel work and people](17-p3-detailed-design.md) (approved; implemented, real-machine checks pending) |
| 18 | [P4 detailed design: change and control](18-p4-detailed-design.md) (approved, being implemented) |
| 19 | [Work places outside the vault](19-work-places-design.md) (draft) |
| 20 | [Assignee definitions](20-assignee-definitions-design.md) (draft) |
| 21 | [The PM runs a project inside an approved overall plan](21-pm-delegation-design.md) (decided, being implemented) |
