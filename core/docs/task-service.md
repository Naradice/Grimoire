# Task service interface (P1a)

The Task service is a separate local process that waits for review results. Core holds tasks and delivers wakes; it
never talks to GitHub. All calls are HTTP on 127.0.0.1 with JSON bodies. Errors are
`{"error":{"code":"snake_case","message":"..."}}` with a matching status.

## Configuration

The service's `setup` command writes `task-service.json` into Core's data directory, readable by the current user only:

```json
{ "url": "http://127.0.0.1:49170", "toolToken": "<Core presents this to the service>",
  "coreToken": "<the service presents this to Core>" }
```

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

## Core routes

`Authorization: Bearer <coreToken>`.

### Holds

A hold keeps the thread's open A2A task in `INPUT_REQUIRED`: no "input required" notice to the requester, and a turn
ending neither stall-resumes, fails nor completes it.

- `PUT /a2a/threads/{threadId}/holds/{waitId}` → `{ "waitId", "threadId", "a2aTaskId": string|null }`.
  Core finds the task itself. Idempotent. `404 thread_not_found` (also deleted or archived),
  `409 thread_not_resumable` (no stored settings to resume with).
- `GET /a2a/holds` → `{ "holds": [ { "waitId", "threadId", "a2aTaskId", "createdAt" } ] }`
- `POST /a2a/threads/{threadId}/holds/{waitId}/release`

```json
{ "action": "resume" | "complete", "completionText": "only for complete",
  "wakes": [ { "threadId": "...", "idempotencyKey": "...", "text": "..." } ] }
```

  **One transaction:** the hold is released, the task changes state and every wake is stored, or nothing happens, so a
  crash cannot lose a wake between the two. `resume` returns the task to `WORKING`. `complete` completes it, recorded
  as written by the system, with the ordinary completion notice. Repeating a release is harmless and returns the same
  answer. With no task, only the wakes are stored.

### Wakes

A wake resumes a thread's last provider session with `text`, outside any task state machine.

- `POST /a2a/threads/{threadId}/wakes` `{ "idempotencyKey", "text" }` → wake. Same key with another body:
  `409 idempotency_conflict`.
- `GET /a2a/threads/{threadId}/wakes/{key}` → wake.
- `POST /a2a/threads/{threadId}/wakes/{key}/invalidate` → wake plus `"invalidated": boolean`. It is atomic against the
  start of the run: either the wake never runs (`true`), or it had started (`false`).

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

### Who may be woken

`GET /a2a/threads/{threadId}/notify-targets` →
`{ "targets": [ { "threadId", "relation": "self"|"requester"|"root"|"parent" } ] }`, from Core's own lineage.

## Bridge (review_pipelines) to service

`GET {bridge}/api/v1/jobs?source_url=<html URL of the request post>` (or `source_event_key=`), with the bridge's
read-only token as `Authorization: Bearer`:

```json
{ "jobs": [ { "id": "rev-...", "status": "...", "merged_into": null, "source_url": "...",
  "source_event_key": "...", "created_at": "...", "updated_at": "...",
  "effective": { "id": "rev-...", "status": "...", "answer_url": null, "wait_reason": null } } ] }
```

`effective` follows `merged_into`.
