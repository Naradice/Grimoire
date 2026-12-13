# Synthetic Core workflows

These loopback fixtures use the launcher's existing Bearer token. Create the root with `POST /fixtures/thread-run`. The workflow routes below are relative to `/fixtures/threads/{threadId}`.

| Method and route | JSON body or result |
| --- | --- |
| `POST /children` | `operationId`. Creates a child thread and queued run. |
| `POST /children/{runId}/advance` | Advances a direct child's synthetic run up to `finalizing`. |
| `POST /children/{runId}/complete` | `operationId`. Completes a finalizing child and queues the parent notification. |
| `GET /inbox` | Lists the thread's questions, external IDs, revisions, and answers. |
| `POST /inbox` | `operationId` and `question`. Opens a question at revision 1. |
| `POST /inbox/{externalId}/answer` | `operationId`, `expectedRevision`, and `answer`. Accepts one answer and queues delivery to the thread. |
| `GET /deliveries` | Lists the thread's delivery intents, outcomes, and send attempt counts. |

Retain the same operation ID when replaying a request. Reusing it for a different mutation returns HTTP 409. A stale or competing answer also returns HTTP 409. Child mutations require the direct parent in the route, and Inbox answers require the owning thread. The synthetic hierarchy allows four direct children per thread and two levels below the root. The existing snapshot and event routes are Core-wide for the authenticated fixture operator.

Restart Core with the same database to reconcile outstanding work. The worker checks every 250 ms independently of HTTP and SSE clients. A delivery is marked `unknown` before sending. Receipt lookup can confirm it after a crash. An inconclusive lookup leaves it `unknown` for further lookup or operator review. The worker only retries sends the backend identifies as safe, up to four attempts. `thread_delivery_received` records confirmed delivery to the synthetic thread. Run advancement remains explicit through the fixture run routes.

To exercise failures on an isolated database, start Core with `GRIMOIRE_CORE_FIXTURE_DELIVERY_BACKEND=synthetic`. Set `GRIMOIRE_CORE_FIXTURE_DELIVERY_FAULTS` to a comma-separated sequence of `read_timeout`, `timeout`, `500`, `network_drop_after_write`, or `conflict`. The synthetic receiver commits its receipt separately from the journal update, and the drop fixture hides that receipt from lookup. Each intent retains its backend choice on restart. The receiver is SQLite-backed fixture code and uses no provider or external service.

## Windows process ownership and handle audit

Core owns synthetic worker process trees via per-worker Windows Job Objects (`CreateJobObjectW` with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`). Each owned worker is spawned with `CREATE_SUSPENDED`, assigned to its dedicated Job Object via `AssignProcessToJobObject` before `ResumeThread` (terminated immediately if assignment fails), and launched with a sanitized environment block that strips all `GRIMOIRE_CORE_*` variables (including the Bearer token and DB path). Self-re-exec modes `--synthetic-worker` (which spawns `--synthetic-leaf`, reports `<childPid> <grandchildPid>` on stdout, and waits) and `--synthetic-leaf` avoid external shell dependencies.

All fixture process and diagnostics routes require the existing Bearer token:

| Method and route | Result |
| --- | --- |
| `POST /fixtures/processes` | Spawns an owned synthetic worker + grandchild inside a new Job Object and returns `{ id, childPid, grandchildPid }`. |
| `POST /fixtures/processes/{id}/cancel` | Terminates and reaps only the targeted Job Object and its descendants, returning `{ id, status: "cancelled" }`. |
| `GET /fixtures/diagnostics/handles` | Returns Core's current `GetProcessHandleCount` and `activeJobs`. |

Normal shutdown (`POST /admin/shutdown`) explicitly terminates and reaps all active owned Job Objects before exiting with code 0. Forced termination (`kill()`) relies on `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so Windows reclaims all owned descendants. Non-owned peer processes outside Core's Job Objects are never touched.

### Handle categories, measured counts, and reclamation conditions (Gate 2 follow-up)

| Handle category | Held during | Reclamation condition |
| --- | --- | --- |
| Windows Job Object (`hJob`) | Active owned worker (1 per Job) | `TerminateJobObject` + wait for `ActiveProcesses == 0` + `CloseHandle` on cancel, graceful shutdown, or `Drop`; OS closes and kills descendants on Core crash. |
| Process / Thread / Pipe (`hProcess`, `hThread`, stdout pipe) | `hThread` and pipe handles only during spawn handshake; `hProcess` while worker is active | `hThread` closed immediately after `ResumeThread`; pipe write end closed immediately after `CreateProcessW`; pipe read end closed after handshake line; `hProcess` closed on cancel/shutdown/`Drop`. |
| SQLite file / WAL / sync handles | Core lifetime (single `Runs` connection) | Closed cleanly when `Runs` drops on Core exit; bounded to the single connection. |
| Tokio IOCP / blocking thread pool / TCP sockets | Runtime lifetime and active HTTP/SSE requests | Listener and IOCP stay fixed; blocking worker threads warm up and stabilize; per-request TCP sockets close on response completion. |

Measured in `handle_count_stays_bounded_across_repeated_process_cycles_and_idle` (3 warmup cycles followed by 25 `POST /fixtures/processes` -> `GET /health/ready` -> `POST /fixtures/processes/{id}/cancel` cycles):

- Startup idle (`activeJobs = 0`): **81** handles
- Post-warmup idle (`activeJobs = 0`): **87** handles
- Peak active (`activeJobs = 1`): **90** handles
- Post-25-cycle idle (`activeJobs = 0`): **88** handles (`+1` vs. post-warmup baseline, within `±10`, no monotonic growth)
