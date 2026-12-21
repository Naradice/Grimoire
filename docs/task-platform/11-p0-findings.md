# 11. P0 findings so far

From reading the code at `27038bfb`; nothing was run unless stated.

| Question | Finding | Effect on the design |
|---|---|---|
| Can a delegated task's agent ask a person? | Normally no: a thread Core creates gets task tools only, although its wake text tells it to call `ask_human` | Human work goes through `request_human_task` (proxied), for every step. The mismatch is a defect to fix on its own |
| Can an attempt have its own Git worktree? | A run's folder must exist inside Core's single provider root. A worktree outside it is refused | Work areas are recorded and locked by the service; enforcing a folder needs a Core change. **Undecided** |
| Role with a usage cap | `delegate_task` is refused when the role has `max_usage > 0`, because usage is not checked on that path | Defect to fix on its own; C1 to C5 must check usage |
| Operator-created A2A tasks | Have no requesting agent. Whether any notice is sent on completion is to be confirmed in P2 | |

## Remaining before P1a

State of each item: [13 §13.12](13-p1a-detailed-design.md).

## Core restart with a run in flight

| Case | Today | Expected for this design |
|---|---|---|
| Ordinary managed task | Run marked failed; the task gets a stall resume charged to its recovery budget; third time `stalled` | Marked interrupted; resumed once in the same session without charging the stall budget |
| …and the turn had asked a person | Resumed while the question is still open | Stays waiting for the answer |
| Thread started with `start_thread` | Task fails, `run_failed` | As above |
| Dispatch attempted, no run | Re-dispatched after a grace period, bounded | Keep |
| Queued wake of a failed run | The requeue function never matches (run id compared with dispatch id); its test uses a fake that hides it | Fix or remove |

Also: `docs/a2a/11-phase1-decisions.md` says a queued wake returns to pending, which the code does not do. No test
covers restart followed by task state for the first two cases. Restarting Core ends provider processes, their runs and
sessions; managed services survive.

For planned work the Task service treats an interrupted attempt as *interrupted*, never as a failed verdict.

## Busy-thread wake loss (R1): reproduced, fix proposed

Handled separately from this redesign. Reproduced with the real Core and a synthetic provider: a child task finished
while its parent was still in a turn, and the completion notice was dropped after 5 attempts (`thread_busy`).

The proposed fix (local commit `ddf50add`, not merged or pushed) retries a busy thread or session every 5 seconds
without counting it against the 5 attempts. Still open, not reproduced: `session_settings_changed` and
`session_lease_conflict` also use up attempts, and a turn that never ends now holds its wake indefinitely.
