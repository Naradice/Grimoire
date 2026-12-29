# Isolated Obsidian workspace

On Windows, build Core in the development manifest's `artifactDirectory/rust-target` and
run `npm run build` with vault auto-deployment disabled. From the Grimoire checkout (the `next` branch),
run `node scripts/next-dev-core.cjs --workspace`. The launcher installs the plugin into
the dedicated development vault, starts Core with Antigravity ACP, and writes a local
connection file beside the plugin. Keep the launcher running across Obsidian restarts.

Open the development vault in Obsidian, enable Grimoire, and run **Open Core workspace**.
Use **New thread** and **Run** for a new conversation. Select a finished run with a
native session ID before choosing **Resume session**. **Inspect run configuration**
shows the Profile, Role, Project and Agent that Core resolved for the selected run.
The workspace reads its state from Core when the tab opens. Ctrl+C stops Core, and the
launcher retains the development database for the next launch.

A connected development vault also runs chat through Core: the Antigravity, Claude
and Codex tabs use it instead of their local backends, and a turn fails rather than
falling back when Core is unreachable. Approvals and questions raised by a provider
open in Core's inbox, appear in the chat and in the Core workspace, and the answer is
delivered to the live session. The permission mode is read-only, workspace write or
approval required, or full access. Chat uses full access for auto-approve: commands
then run without confirmation, anywhere on the machine. Core takes an exclusive lock beside its database, so a second Core
cannot use it.

Providers work in the development vault. To work on a repository instead, clone it
under `workspaces` in the development root and start the launcher with
`--workspace --work-dir <that clone>`. Only the vault and folders under `workspaces`
are accepted. Claude runs receive the clone's root `CLAUDE.md` and the files it
imports, but not its Claude settings, so those cannot approve tools ahead of Core.
Chat still attaches to the vault's notes; name repository files by their path.

Chat sends the picked model to all three; title generation and inline edit stay local.

Not yet covered: image attachments,
fork, rewind and steering from chat, and remote MCP servers.

Antigravity is enabled by default. To opt in to Codex app-server or the isolated
Claude SDK worker, set `GRIMOIRE_CORE_CODEX_BIN` or `GRIMOIRE_CORE_CLAUDE_BIN` to
the respective native executable. The launcher checks login status in
`config/codex` or `config/claude` under the development root. Authenticate in
that directory using `CODEX_HOME` or `CLAUDE_CONFIG_DIR` before launching. Core owns
a separate process for each run.

## Synthetic Core workflows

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

## Provider sessions

A provider that supports background tasks keeps its process while any task is running, and
later turns of the thread go to that process. See `docs/background-work.md`. Only the
Claude adapter and the synthetic `session-synthetic` provider do so for now.

## Plan usage

`GET /provider-usage` returns `providers`, what turns reported in the provider's own words, and
`plans`, what is left of each plan window as Core read it. `?fresh=1` first reads again what is
over a minute old, for three seconds at most.

| Provider | How Core knows |
| --- | --- |
| Codex | A `codex app-server` of its own, asked `account/rateLimits/read` with no thread open; also what turns report. |
| Antigravity | `agy --print /usage --output-format json`. |
| Claude | Only what its turns report. There is no way to ask. |

Each asked provider has one thread, which nothing in Core waits for. It asks at start, then every
five minutes; every minute while a window is within 15 points of its floor; just after a reset;
and, while it fails, at 5, 10, 20, 40 and then 60 minutes. A command that does not answer in 15
seconds is ended, and so is one whose answer is too large: `codex` may print 256 KB in one line and
1 MB in all, `agy` 128 KB, and a plan may have 64 windows. A failure leaves the last windows, with the time they were read, and the reason.
A Codex notice about another `limitId` than the plan's own (`codex`, unless a full answer names
another) is listed as a group of its own; the plan's windows stay unknown until something is said of them.
Several Cores of one account need not agree on anything: each reads the account's own numbers.

The optional `usage.json` beside the database is read again each time, so it needs no restart:

```json
{
  "mode": "refuse",
  "floors": {
    "codex": { "5h": 30, "weekly": 30 },
    "claude": { "5h": 10, "Opus weekly": 10 },
    "antigravity": { "5h": 10, "Gemini weekly": 10 }
  },
  "unknown": { "codex": "refuse", "claude": "warn", "antigravity": "warn" }
}
```

A floor is the percent the person wants left, and a window at or below it is below the floor.
Without a setting it is 30 for Codex and 10 for Claude and Antigravity, for every window.

| `mode` | Effect |
| --- | --- |
| `off` | Nothing is asked, and `plans` is left out. |
| `display` (default) | Shown only. |
| `warn` | New work below a floor is started; the answer carries a warning. |
| `refuse` | New work below a floor is refused with `usage`. |

`unknown` says what holds where a share cannot be told: never read, not said, past its reset, or
above the floor but over 30 minutes old. `refuse` there refuses only in `refuse` mode. An old share
below a floor with a reset still ahead stays below it.

New work is `start_thread`, `send_to_thread` and `delegate_task`/`delegate_tasks`, judged when it
is asked for. Running work is never stopped. Wakes, `message_task`, tasks already made (also those
waiting on others), plan steps, external clients and everything a person sends are not refused.
An Opus or Sonnet window, an Antigravity group and another Codex limit count only against their models.
`?judge=<provider>&model=<model>` adds `gate`, what holds for new work there.

A file with anything that cannot be read neither refuses nor warns; the reason is logged and given in
`settingsProblem`. A floor for a window that is neither known (`5h`, `weekly`, `daily`, the model
groups) nor read so far is named there too, but changes nothing else: a provider may name a window
Core has not read yet. Nothing is stored in the database.

A refusal can miss: a further Codex limit with no `limitName` whose id is not in the model's name
is not counted; a `5h` or weekly window missing altogether from an answer leaves the others to
judge; Claude work that names no model is not held to the Opus or Sonnet week; and where the
plugin cannot ask Core, a thread it runs itself starts. Claude is known only from its turns, so
30 minutes without one makes it unknown, which warns.

Two smaller limits: a person who switches the tab of a child while `send_to_thread` reads its role
note has the tab turned back to the child before the message goes; and the note about `usage.json`
that goes with a refusal or a warning is cut after 300 characters.

## Windows process ownership and handle audit

Core owns synthetic worker process trees via per-worker Windows Job Objects (`CreateJobObjectW` with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`). Each owned worker is spawned with `CREATE_SUSPENDED`, assigned to its dedicated Job Object via `AssignProcessToJobObject` before `ResumeThread` (terminated immediately if assignment fails), and launched with a sanitized environment block that strips all `GRIMOIRE_CORE_*` variables (including the Bearer token and DB path). Self-re-exec modes `--synthetic-worker` (which spawns `--synthetic-leaf`, reports `<childPid> <grandchildPid>` on stdout, and waits) and `--synthetic-leaf` avoid external shell dependencies.

Packaged (MSIX) executables, such as the Microsoft Store PowerShell 7, start outside the
job object of their creator and cannot be added to it. For provider runs Core therefore
also follows the processes started by the job's members, by parent process id, and stops
them itself on cancel, run completion and shutdown. Two cases are not covered: a parent
that starts a packaged process and exits within 100 ms can be missed, and if Core itself
is killed, processes outside the job keep running.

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
