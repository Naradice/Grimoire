# 15. Phase 2 known issues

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

Costs found in Stage B (report section 10), not yet changed:

| Issue | What is known | To close |
|---|---|---|
| The parent reads a report it was already given | The completion wake says to read with `get_task`; two extra parent requests in most runs | Reword the wake to read more only when the text given is not enough |
| `INPUT_REQUIRED` cannot go straight to `COMPLETED` | The child is refused once per question and retries through `WORKING` | Allow the transition, or move the task to `WORKING` when the answer reaches the child |

