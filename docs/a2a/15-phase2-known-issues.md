# 15. Phase 2 known issues

Phase 2 is closed (report section 12). The unanswered-question and delegation-depth rows are Phase 3 work.
Accepted as non-blocking by the Phase 2 final acceptance review (code `c81a64e1`, head `2acce793`). Each is tracked
here until it is fixed or closed.

| Issue | What is known | To close |
|---|---|---|
| `Authentication required` just after pairing | Seen once; a second fresh pairing did not reproduce it. Reloading the inbox recovers; no item is lost | Read the `inbox.unauthorized` debug-log entry when it recurs |
| Contract suite under default parallelism | Unstable. It passed with `--test-threads=4`; it is not claimed as passing by default | Find what the tests share |
| Synthetic-provider processes left on Windows | `grimoire-core.exe --synthetic-acp-provider` can outlive some contract tests and lock the next build | Make the fixtures end with their test |
| Moved evaluation scripts | The streaming, reload, restart, shadow and hand-off scenarios were not rerun from `scripts/eval/a2a` | Rerun them |

Limits of the corrections made after the Stage A review (report section 10):

| Issue | What is known | To close |
|---|---|---|
| Report before the question | A child that reports `INPUT_REQUIRED` before it calls `ask_human` still wakes its requester. The tool description gives the order | Count a question asked later in the same run |
| A person and the requester at once | A child that has asked a person in this run does not wake its requester with `INPUT_REQUIRED`; it must use `message_task` for that | Phase 3 notification policy |
| Approval notice delay | The plugin looks every 15 s, so the notice can come that late | Push from Core |

Costs found in Stage B, after the efficiency iteration (report section 11):

| Issue | What is known | To close |
|---|---|---|
| Total-agent overhead remains | Small task: level with legacy in tokens. Progress-heavy: parent -78 %, all agents -18 %, children +13 % (report section 11; one run a side on the second) | Accepted as measured; no further tuning planned |
| A redundant `INPUT_REQUIRED` report | The model still reports it after `ask_human` in the small task, one request | Not changed |
| Tool search for Grimoire tools | One request per agent, both modes; a parent's first `start_thread` fails once for the same reason | The provider's tool loading; not changed |
| An unanswered question holds the task | A started thread's task waits for any question it asked the person, with no deadline, reminder or escalation; its requester is told only by a `notification.input_required` policy | Phase 3 notification policy and human-wait deadlines |
| No button cancels a waiting task | Answer or dismiss the item, or ask the requester to `cancel_task` | A task view with cancel |
| A chat closed and reopened mid-turn | The turn goes on; the reopened chat does not show it as running or offer Stop | Attach a reopened chat to the running turn |
| Only an inbox answer resumes | A typed reply or `send_to_thread` leaves the task waiting until the agent reports `WORKING` | Decide what else ends a wait |
| Delegation depth can be evaded | The limit is checked only when `parentTaskId` is given; read from the code, not run | Phase 3, step 1 of the budgets milestone |
| Stop differs by task kind | A stopped turn cancels a started task; a delegated task goes to stalled recovery (read from the code) | Phase 3 Stop semantics |
