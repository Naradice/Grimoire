# Task service interface (P1a)

The Task service is a separate local process that waits for review results. Core holds tasks and delivers wakes; it
never talks to GitHub. All calls are HTTP on 127.0.0.1 with JSON bodies. Errors are
`{"error":{"code":"snake_case","message":"..."}}` with a matching status.

## Configuration

The service's `setup` command writes `task-service.json` into Core's data directory, readable by the current user only.
Core reads it afresh for each call, so no restart is needed:

```json
{ "url": "http://127.0.0.1:49170", "toolToken": "<Core presents this to the service>",
  "coreToken": "<the service presents this to Core>" }
```

**Where the data directory is.** The directory that holds Core's database (`GRIMOIRE_CORE_DB_PATH`):
`%LOCALAPPDATA%\Grimoire-ops\db` for everyday use, `%LOCALAPPDATA%\Grimoire-next-dev\db` for the development
environment. This is what `setup` takes as `--core-data-dir`.

**Core's URL** (`--core-url`) is `http://127.0.0.1:<port>`, and the port does not change between Core restarts: it is
`port` in `%LOCALAPPDATA%\Grimoire-ops\ops.json` for everyday use, and `listener.port` in
`%LOCALAPPDATA%\Grimoire-next-dev\environment.json` for development. Neither file holds a token. Core's token is new
at each start and the service never needs it. After changing the port, run `setup` again.

Without the file the feature is off: no tools, and the routes below answer 404. `coreToken` is accepted **only** on the
routes under "Core routes"; it opens nothing else, and Core's own token is not given to the service.

## Core to service: agent tools

`GET {url}/core/tools` with `Authorization: Bearer <toolToken>`:

```json
{ "tools": [ { "name": "await_review", "description": "...", "inputSchema": {}, "readOnly": false } ] }
```

`POST {url}/core/tools/{name}`:

```json
{ "arguments": {}, "caller": { "threadId": "...", "agentId": null, "a2aTaskId": null } }
```

`200 {"result": {}}` or an error body. Core fills `caller` from the thread key; arguments can never set it.

- Core offers these tools on threads it runs, under the Grimoire tool server, with the last list it fetched even when
  the service is down.
- Tools with `readOnly: false` are refused in `plan` and `read_only`, and run without a prompt otherwise.
- **The agent must be able to tell the two failures apart.** Not sent (connection refused):
  `task_service_unreachable`, "nothing was registered; you are not waiting". Sent but no usable reply (timeout,
  dropped connection, 5xx without a body): `task_service_unknown`, "the outcome is unknown; call list_waits or repeat
  the same call, it is idempotent".
- Core waits 90 seconds for the answer to a call, and serves the Core routes meanwhile, so the service may place a
  hold while it handles `await_review`. The tool script waits longer than Core, and Core asks Codex to do the same;
  other providers apply their own tool time limits.
- Core's own refusals use the same error shape: `404 task_service_off` or `unknown_tool`, `403 permission_mode`,
  `502 task_service_unreachable`, `task_service_unknown`, or `task_service_refused` (a 4xx without a body). An error
  body from the service is passed on with its status.

## Core routes

`Authorization: Bearer <coreToken>`. Times are ISO-8601 UTC. A `waitId` is at most 128 characters of
`A-Za-z0-9-_.:`, an idempotency key at most 256 without control characters, a wake text at most 64 KiB and never
containing Core's token. Other errors: `400 invalid_request`, `409 thread_busy` or `task_refused`, `500 database`.

### Holds

A hold keeps the thread's open A2A task in `INPUT_REQUIRED`: no "input required" notice to the requester, and a turn
ending neither stall-resumes, fails nor completes it. A thread can have several holds, and the task stays held while any
of them remains. To replace a hold, place the newer one before releasing the older.

- `PUT /a2a/threads/{threadId}/holds/{waitId}` → `{ "waitId", "threadId", "a2aTaskId": string|null }`.
  Core finds the task itself. Idempotent. `404 thread_not_found` (also deleted or archived),
  `409 thread_not_resumable` (no stored settings to resume with, or full access while Core's settings do not allow
  unattended full access), `409 hold_conflict` (the wait holds another thread), `409 hold_released` (a `PUT` that
  arrives after the release holds nothing).
- `GET /a2a/holds` → `{ "holds": [ { "waitId", "threadId", "a2aTaskId", "createdAt" } ] }`
- `POST /a2a/threads/{threadId}/holds/{waitId}/release`

```json
{ "action": "resume" | "complete", "completionText": "only for complete",
  "wakes": [ { "threadId": "...", "idempotencyKey": "...", "text": "..." } ] }
```

  **One transaction:** the hold is released, the task changes state and every wake is stored, or nothing happens, so a
  crash cannot lose a wake between the two. `resume` returns the task to `WORKING`. `complete` completes it, recorded
  as written by the system, with the ordinary completion notice. While another hold remains, either action releases
  this hold and stores the wakes, and the task stays `INPUT_REQUIRED`; a `complete` is not remembered, so the last
  release decides. Repeating a release is harmless and returns the first answer, whatever the repeated body says (it
  may carry fewer wakes). To withdraw a wake already stored, invalidate it. With no task, only the wakes are stored. `completionText` defaults to `approved`.
- The answer is `{ "waitId", "threadId", "a2aTaskId", "action", "wakes": [ { "threadId", "key" } ] }`.
- A release is never answered `404` while the service is set up. Releasing a `waitId` Core never stored (the `PUT`
  was lost) succeeds and stores the wakes. A wake for a thread Core does not know is stored `undeliverable`, reason
  `thread_not_found`. A key already used with another text (`409 idempotency_conflict`) fails the whole release.
- A turn of a resumed task does not end it while a wake of that release to the held thread is still to be acted on. If
  that wake is invalidated or undeliverable, the task stays `WORKING` until another wake or its deadline.
- Nor does a turn end it while a wake sent on its own (`POST .../wakes`) has not started, for a thread a wait held for
  that task. The woken turn is then a turn of the task.

### Wakes

A wake resumes a thread's last provider session with `text`, outside any task state machine.

- `POST /a2a/threads/{threadId}/wakes` `{ "idempotencyKey", "text" }` → wake, or `404 thread_not_found`. Same key with another body:
  `409 idempotency_conflict`.
- `GET /a2a/threads/{threadId}/wakes/{key}` → wake, or `404 wake_not_found`.
- `POST /a2a/threads/{threadId}/wakes/{key}/invalidate` → wake plus `"invalidated": boolean`. It is atomic against the
  start of the run: either the wake never runs (`true`), or it had started (`false`).
  An optional body `{ "ifInvalidated": { "idempotencyKey", "text" }, "ifStarted": { ... } }` stores the one for the
  answer, on the same thread and **in the same transaction**: a replacement for a notice that never ran, or word that
  a started one is void. It takes the place of the invalidated wake for the task, so no turn ends the task between
  them. Send the same body when repeating the call. Replace a notice this way, never with a second request.

```json
{ "key": "...", "state": "registered|starting|running|completed|failed|invalidated|undeliverable",
  "reason": null, "registeredAt": "...", "startedAt": null, "endedAt": null, "interruptions": 0 }
```

- A busy thread does not consume attempts.
- A wake is not started while another run of the thread is live.
- Core restarting during a wake's run re-queues it once, with a line telling the agent to check what was already done
  before acting; a second interruption is `failed`, reason `interrupted`.
- A thread deleted or archived: `undeliverable`. No replacement thread is created. The plugin tells Core.
- A thread whose tool servers need secrets Core does not hold after a restart: stays `registered` with reason
  `waiting_for_settings`.
- Also `registered`, with a reason, while Core is paused (`paused`) or the working folder is missing
  (`working_folder_unavailable`). `failed` reasons include `full_access_not_allowed`, `not_resumable` and, after five
  refused attempts, the refusal's code. With `GRIMOIRE_CORE_A2A=0` nothing is woken.

### Who may be woken

`GET /a2a/threads/{threadId}/notify-targets` →
`{ "targets": [ { "threadId", "relation": "self"|"requester"|"root"|"parent" } ] }`, from Core's own lineage.

## Plugin to Core

With Core's own token: `PUT /a2a/threads/{threadId}/retired` `{ "reason": "deleted" | "archived" }` → `204`. Queued
wakes become `undeliverable`, reason `thread_deleted` or `thread_archived`. A thread of an archived agent counts as
archived.

## Bridge (review_pipelines) to service

`GET {bridge}/api/v1/jobs?source_url=<html URL of the request post>` (or `source_event_key=`), with the bridge's
read-only token as `Authorization: Bearer`:

```json
{ "jobs": [ { "id": "rev-...", "status": "...", "merged_into": null, "source_url": "...",
  "source_event_key": "...", "created_at": "...", "updated_at": "...",
  "effective": { "id": "rev-...", "status": "...", "answer_url": null, "wait_reason": null } } ] }
```

`effective` follows `merged_into`.
