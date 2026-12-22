# D7. Development plan

Each phase starts with its own detailed plan (scenarios, screens, exit criteria) that a person approves.

```mermaid
flowchart LR
  P0[P0 Groundwork] --> P1a[P1a Wait for a PR review] --> P1b[P1b Plan review] --> P2a[P2a Run one phase] --> P2b[P2b Waits and standalone Tasks] --> P3[P3 Parallel and people] --> P4[P4 Change and control] --> P5[P5 Agile, Mixed, retire handoff]
```

The order is mostly serial: each phase needs the one before. Inside P1a to P4, Core and web UI can be built in
parallel once the phase's API is agreed.

| Phase | Purpose | Deliverables | Exit criteria (a person operates) |
|---|---|---|---|
| P0 | Remove unknowns and design P1a in detail | R1 reproduced or ruled out; restart behaviour agreed; folder isolation decided; tool permission rules reviewed; service API, schema, P1a screen; marker echo and read-only token permissions verified | The owner approves the detailed design |
| P1a | **Stop losing review results** (added with [12](12-external-waits.md)) | Task service skeleton, standalone Task with `wait` steps, `await_review`, GitHub PR review, Issue comment review and merge adapter, C2, C3, C7, one Waits screen ([13](13-p1a-detailed-design.md)) | T1 to T10 automated, H1 to H3 by the owner ([13 §13.11](13-p1a-detailed-design.md)) |
| P1b | **See and approve a plan before anything runs** | Task service, C2 tool proxy, `propose_plan`, web shell with Plans and Inbox, approval record, graph review, ask about a step; this development plan loaded as sample data | The owner asks the PM for a feature, understands the plan from the graph, asks about a step, sends it back once, approves; the approved revision cannot be altered |
| P2a | Run an approved phase ([15](15-p2a-detailed-design.md)) | C1, C3, C5, C8; runner, role defaults and per-step models, `submit_step_result`, check steps, send-back, approval and human steps, progress on the graph, Stop | UC-01 and UC-03 with no PM wake between steps; restart of Core mid-phase loses nothing and repeats nothing |
| P2b | Tasks, waits and merge policy ([16](16-p2b-detailed-design.md), draft) | Tasks without a plan, start rules, `wait` steps, issue ingestion, merge policy, Task list | To be set in its plan |
| P3 | Parallel work and people | Work areas, join, partial rework, planned and unplanned human tasks, reminders | UC-02, 05, 06, 07: unrelated work continues while a person is away for a day |
| P4 | Change and control | Plan change proposals and diff, holds, pause, resume, cancel | UC-08 and UC-11 |
| P5 | Agile and Mixed | `create_task`, check flows on dynamic Tasks, batched PM wakes with change reads, plugin labels, `handoff_to` removed | UC-09, 10, 12 with one unchanged Developer role; wake count and tokens measured |

Later, to be planned: token accounting per phase, Task and step (from the Core run ids P2a stores on each attempt),
and cost budgets on it; external MCP servers for attempts (decide at the P3 plan).
Later, only if needed: phone access, summaries of long history, automatic conversation hand-over.

P1a is first (decided by the owner) because agents stopping after "I will act once it is approved" happens in daily work now. It runs only
standalone Tasks; plan review follows.

P1b comes before the runner on purpose: the last redesign failed on a difference in understanding about how the feature would be
used, and P1b puts the screen in front of the owner before the runner is built.

**Progress on the graph (owner's request from the P1b check, designed in P2a).** The same graph that shows a
plan also shows it while it runs: finished steps are dimmed, running steps show progress, and steps waiting for a
person stand out.

No time estimate is given; it will be given per phase in that phase's plan.
