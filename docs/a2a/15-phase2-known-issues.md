# 15. Phase 2 known issues

Accepted as non-blocking by the Phase 2 final acceptance review (code `c81a64e1`, head `2acce793`). Each is tracked
here until it is fixed or closed.

| Issue | What is known | To close |
|---|---|---|
| `Authentication required` just after pairing | Seen once; a second fresh pairing did not reproduce it. Reloading the inbox recovers; no item is lost | Read the `inbox.unauthorized` debug-log entry when it recurs |
| Contract suite under default parallelism | Unstable. It passed with `--test-threads=4`; it is not claimed as passing by default | Find what the tests share |
| Synthetic-provider processes left on Windows | `grimoire-core.exe --synthetic-acp-provider` can outlive some contract tests and lock the next build | Make the fixtures end with their test |
| Moved evaluation scripts | The streaming, reload, restart, shadow and hand-off scenarios were not rerun from `scripts/eval/a2a` | Rerun them |
