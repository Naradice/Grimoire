# D8. Verification plan

| Level | What | How |
|---|---|---|
| Unit (service) | State transitions, verdict routing, send-back and stale marking, join, round and concurrency limits, revision hashing | Table-driven tests of the evaluator, which is pure |
| Property | Random plans and verdict sequences never start a step early, never run two attempts of a step, always stop | Generated cases |
| Integration | Runner against a fake Core port; then against a real Core with a synthetic provider | Service tests and Core contract tests |
| Restart and failure | Stop Core or the Task service at each point between decision, outbox and dispatch; inbox server down; restore one database; duplicate and late results | Fault injection; assert no repeat and no loss |
| Security | Agent key cannot approve or edit a revision; sign-in, CSRF, origin | Tests and a security review |
| External waits | Old-commit approval, head moved after approval, duplicate and out-of-order observations, already satisfied, 401/404/rate limit, bridge job stuck or unposted | Fake GitHub and bridge in tests; one real pull request by the owner |
| Regression | Existing A2A, inbox and plugin suites | Existing gates |
| Real Obsidian | Role publication, labels, links | Isolated Obsidian harness |
| Human operation | Each phase's exit criteria | The owner, on a development Core and Vault |

## Measures

| Measure | Target |
|---|---|
| PM wakes during a phase with no exception | 0 between approval and phase end |
| Attempts per step without send-back | 1 |
| Repeated attempts after restart | 0 |
| Input tokens per PM wake | Compared with today's baseline (about 163k per call, measured 2026-12-07) |
| Person's actions to see what is waiting | 1 screen |
| Time for the owner to understand a phase plan | Recorded at each review |

While developing, only the affected tests run; the full suites run once, before merging to production and building.

All automated tests use synthetic providers. A paid run needs a separate approval with its cost stated.

## Coverage of the requested exit criteria

| Criterion | Verified in |
|---|---|
| Natural-language request, project plan, graph understanding, step detail and discussion, separate approvals, approved plan unchanged | P1 |
| Scheduler follows the plan, QA and review send-back, no needless PM wake, restart, no loops | P2 |
| Parallel Developers, waiting for people blocks only dependents, unplanned human task | P3 |
| Safe change, stop and resume | P4 |
| Different styles with unchanged roles, PM asked on exceptions | P5 (exceptions from P2) |
| No serious A2A regression | Every phase |
