# D7. Development plan

Each phase starts with its own detailed plan (scenarios, screens, exit criteria) that a person approves.

```mermaid
flowchart LR
  P0[P0 Groundwork] --> P1[P1 Plan review] --> P2[P2 Run one phase] --> P3[P3 Parallel and people] --> P4[P4 Change and control] --> P5[P5 Agile, Mixed, retire handoff]
```

The order is mostly serial: each phase needs the one before. Inside P1 to P4, Core and web UI can be built in
parallel once the phase's API is agreed.

| Phase | Purpose | Deliverables | Exit criteria (a person operates) |
|---|---|---|---|
| P0 | Remove unknowns and design P1 in detail | R1 reproduced or ruled out; restart behaviour agreed; folder isolation decided; tool permission rules reviewed; service API, schema and P1 screens | The owner approves the detailed design |
| P1 | **See and approve a plan before anything runs** | Task service, C2 tool proxy, `propose_plan`, web shell with Plans and Inbox, approval record, graph review, ask about a step; this development plan loaded as sample data | The owner asks the PM for a feature, understands the plan from the graph, asks about a step, sends it back once, approves; the approved revision cannot be altered |
| P2 | Run an approved phase | C1, C3, C4; runner, `submit_step_result`, check steps, send-back, approval steps, Task list, standalone Tasks | UC-01 and UC-03 with no PM wake between steps; restart of Core mid-phase loses nothing and repeats nothing |
| P3 | Parallel work and people | Work areas, join, partial rework, planned and unplanned human tasks, reminders | UC-02, 05, 06, 07: unrelated work continues while a person is away for a day |
| P4 | Change and control | Plan change proposals and diff, holds, pause, resume, cancel | UC-08 and UC-11 |
| P5 | Agile and Mixed | `create_task`, check flows on dynamic Tasks, batched PM wakes with change reads, plugin labels, `handoff_to` removed | UC-09, 10, 12 with one unchanged Developer role; wake count and tokens measured |

Later, only if needed: phone access, cost budgets, summaries of long history, automatic conversation hand-over.

P1 comes first on purpose: the last redesign failed on a difference in understanding about how the feature would be
used, and P1 puts the screen in front of the owner before the runner is built.

No time estimate is given; it will be given per phase in that phase's plan.
