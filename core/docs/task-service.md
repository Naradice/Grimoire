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
- `attemptReport: true` marks the report of an attempt (`submit_step_result`). Core lets it through in `plan` and
  `read_only` too, and only when it finds itself that the caller's task is an attempt.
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
  refused attempts, the refusal's code. With `GRIMOIRE_CORE_A2A=0` nothing is woken: wakes and attempts are recorded
  and start once Core runs without it. `start_thread`, `delegate_task(s)`, `POST /a2a/tasks` and external clients are
  refused instead, since they would be told of work that nothing runs. An operation or an external client's message that
  Core took before is still answered with its task. `GET /a2a/status` gives `"scheduler": false`.

### Who may be woken

`GET /a2a/threads/{threadId}/notify-targets` →
`{ "targets": [ { "threadId", "relation": "self"|"requester"|"root"|"parent" } ] }`, from Core's own lineage.

### Attempts

An attempt is one managed A2A task with one turn. The service reaches only the attempts it created.

`POST /a2a/attempts`

```json
{ "key": "run:step:1:1", "agentId": "dev-a", "brief": "... (at most 16000 characters)", "threadId": null,
  "execution": { "providerId": "claude", "permissionMode": "workspace_write",
                 "model": null, "reasoning": null, "workingFolder": "path/below/the/root" } }
```

An attempt runs unattended. `permissionMode` `plan` and `approval_required` are refused (`mode_not_allowed`), and
whatever a provider would ask a person (a tool approval, a question, a plan) is refused at once, never put to anyone,
so `waitingForApproval` stays false.

`execution.commands` (optional, at most 20) lists shell commands that run without asking. It goes with
`workspace_write` on Claude only (`409 commands_not_applicable` for another provider, or when the role's folder `ask`
rules name `Bash` or `PowerShell`). An entry allows the whole command exactly, or with a final ` *` also plain
arguments after it. Entries and arguments hold ASCII letters, digits, space and `_-./:=+` only, so chaining,
redirection, substitution, quoting, escapes, globs, variables and line breaks never match; a call with
`dangerouslyDisableSandbox` never matches. Folder and vault `deny` rules are applied by Claude before this and win.
What the provider runs without asking at all (with `workspace_write`, Claude's file edits and some basic and
read-only commands, and the vault's own allow rules) is not limited by the list. A listed command runs what the
files it reads say, and the attempt can edit those files.

`threadId` names an earlier attempt's thread, to carry on in it. The answer is the view below. The same key with
the same body answers the same attempt; with another body, `409 idempotency_conflict`. The execution is kept with
the attempt and takes precedence over the thread's and the role's settings. Of a role's published settings only the
folder `deny` and `ask` rules are taken; with no `workingFolder`, those rules keep the folder they were published
for. Refusals (`409`): `managed_tasks_are_off`, `agent_not_available`, `provider_not_available`,
`provider_not_allowed`, `mode_not_allowed`, `full_access_not_allowed`, `folder_rules_not_applicable` (deny or ask
rules on a provider other than Claude, or on a run that would have full access), `ceiling_not_enforced`,
`working_folder_unavailable`, `thread_not_bound`, `task_refused`.

A `workingFolder` (or the folder of the role's rules) that does not exist is made when the attempt is created, after
every other check: each missing level below the root Core serves, never over a file, through a link that leaves the
root, or in or below a folder whose name starts with `.`. A `read_only` attempt is accepted only from a provider known to hold a run to it (Claude); others are refused with `read_only_not_enforced`, and `GET /a2a/agents` does not offer the mode for them. A `read_only` attempt makes nothing and is refused with
`working_folder_unavailable`; so is a folder that cannot be made.

`GET /a2a/attempts/{key}` (`404 attempt_not_found`) and `POST /a2a/attempts/{key}/cancel`:

```json
{ "key": "...", "taskId": "...", "threadId": "...", "cancelled": false, "ended": false,
  "state": "TASK_STATE_WORKING",
  "runs": [ { "id": "...", "status": "completed", "error": null,
              "usage": { "inputTokens": 1, "outputTokens": 2, "cacheWriteTokens": 3, "cacheReadTokens": 4,
                         "costUsd": 0.5 } } ],
  "backgroundRunning": 0, "interrupted": false, "failureReason": null, "blockedReason": null,
  "lastActivityAt": "...", "waitingForApproval": false,
  "execution": { }, "folderRules": { "deny": 0, "ask": 0 } }
```

- `ended`: the task is over, no run of it is queued or running and its thread has no background task. Submitting a
  result is not ending.
- `interrupted`: Core restarted during a run. A provider failure is `TASK_STATE_FAILED` without it.
- `usage`: null where the provider reports none. `mainLoopOnly: true` marks the first turn of a resumed Claude
  session when it counts the main agent only and no cost.
- A cancel is remembered by key, also before the create arrives: that create then starts nothing and answers a
  view with `cancelled: true` and `taskId: null`. Cancel stops the run and the session's background tasks; it does
  not promise that every process the agent started outside them has ended.
- For attempts Core resumes nothing, escalates nothing, wakes no requester and refuses delegation.

#### History

`GET /a2a/attempts/{key}/history?after=<cursor>&limit=<n>` reads what the attempt's runs did and said, for a person to
follow. It reads Core's own records each time: nothing is copied or kept for it, so it reads the same after a restart.

```json
{ "key": "...", "state": "TASK_STATE_COMPLETED", "ended": true, "cancelled": false,
  "runs": [ { "id": "...", "status": "completed", "interrupted": false } ],
  "entries": [
    { "run": "...", "kind": "thinking", "seq": 1, "outputAt": 0 },
    { "run": "...", "kind": "tool_use", "seq": 2, "outputAt": 0, "tool": "Read" },
    { "run": "...", "kind": "tool_result", "seq": 3, "outputAt": 12, "isError": false },
    { "run": "...", "kind": "text", "offset": 0, "text": "..." } ],
  "cursor": "...", "more": false }
```

- The runs are those of the attempt view, in the order they were made: its own turns and those its background work
  woke. A person's turn or another attempt's on the same thread is not among them. `runs` gives the newest 200.
- Entries come run by run: a run's events, then its text. `outputAt` and `offset` count UTF-16 units of that text, so
  events can be placed among the words.
- **The text of a run is given only once the run has ended** (`completed`, `failed`, `cancelled`). Until then its
  words can still be replaced, so a page has the events so far and the cursor stays in that run.
- `after` is the `cursor` of an earlier answer; without it, reading starts at the beginning. Every answer has a cursor,
  also an empty one: poll with it. `more: true` says there is more to read now. Reading with each cursor in turn gives
  every entry once, whatever `limit` each request names.
- `limit` is the entries of a page: 100 unless given, at most 200 (a higher one is read as 200; `0` and anything that
  is not a number are `400 invalid_request`, as is any other query parameter). A `text` entry holds at most 8,000
  UTF-16 units and a page at most 32,000. A run keeps at most 1,000 events (see the operator API); later ones were
  never stored.
- **Only the first 262,144 UTF-16 units of a run's text are given** (one less where the cut would halve a
  character). The last `text` entry of a run that said more carries `"truncated": true`; no other entry has the
  field, and a run that said exactly that much is not cut. The rest is not available from this route: no cursor leads
  into it (one that points there is `400 invalid_cursor`), and reading goes on with what follows. So `more: false`
  means there is nothing further to read now, not that a run's text was whole. An event's `outputAt` counts in the
  whole text and can be beyond what is given.
- A page also looks at no more than 400 kept events and 200 runs. When that stops it, it says `more: true` and may
  hold few entries or none; its cursor has moved on. A reader goes on until `more` is `false`, not until a page is
  empty.
- Refusals: `401` for any credential but `coreToken`, before anything is looked up; `404 attempt_not_found` for a key
  that is no attempt, and for an attempt whose conversation a person deleted (an archived one is still read);
  `400 invalid_cursor` for a cursor that is not this attempt's.

**What a read may cost is bounded.** The database is one connection that all of Core shares, so a page reads the
text of a run from its start, a few database pages at a time, and no further than 270,336 units (what is given and a
margin for the mask): at most 811,008 bytes, however long the text is. A page reads such a start for at most two long
runs. Masking runs after the database is free, on that much alone, and Core reads at most two histories at once; further
requests wait their turn. Each page masks the start of its run again, so reading a cut run to its end (9 pages) costs
more than reading it once.

**What is left out.** Answers are built field by field. No thread or session id, error message, provider, brief or
prompt, tool input, tool result or thinking is in one. A tool's name is given only when it is a plain name (ASCII
letters, digits, `_-.`).

**What the text is masked for.** The words of a run are the model's own, and it may quote anything. These are replaced
by `*`, one for each UTF-16 unit, so positions do not move:

- Core's token, the service's tokens, the keys of the attempt's threads' tools, the session ids their providers gave
  (of 8 bytes or more), the thread ids, and ids shaped like Core's thread ids.
- The folders Core serves (its root, work places, their worktree folders, its data directory), from the folder to the
  next space, quote, bracket or comma after it. They are found with either slash, several slashes as one, ASCII letters
  of either case, as Git Bash (`/c/…`) and WSL (`/mnt/c/…`) write a drive, and with spaces escaped by `\`, `` ` `` or
  `^`. Also: absolute folders that an unusable entry of `work-places.json` names, the folders worktrees were made in,
  and, where such a folder has the default name `<place>.worktrees`, that place.
- What looks like an absolute path of a machine: `X:\…`, `\\server\…`, `\\?\…`, `//server/share`, `/home/`, `/users/`
  (either case), `/root/`, `~\`, `/c/Users/`, `/mnt/c/`, `/cygdrive/`, `//wsl$/`. After a letter or digit only `X:\Users\…` is taken, except
  after a written `\n`, `\t`, `\r` or a one-letter option (`-I`).

**The mask is best effort, not a guarantee, and it is not an authority**: that a text came through it says nothing
about who may see it. It is known not to hide:

- what follows a space in a path, below a folder Core knows too (`…\vault\Diary of Jiro\…` gives ` of Jiro\…`); outside
  those folders, `C:\Program Files (x86)\…` and a person's folder such as `C:\Users\First Last\…` among them;
- a work place that has been removed from `work-places.json` or moved, unless a worktree made in it tells of it, and any
  folder named by a `work-places.json` that cannot be parsed;
- a path written URL-encoded (`C%3A%5C…`), relative paths and `~/…`;
- a folder written with non-ASCII letters in another case, as a short (8.3) name, or through a link or another mount;
- a path or secret written longer than 8,192 units (with thousands of slashes, say) that begins just before a cut;
- a secret Core does not know (an API key the model read in a file, say), or one that is broken up or re-encoded.

It also hides some words that are no path of this machine, such as a route `/users/123` or `/root/path` standing alone,
a protocol-relative address `//host.example/…`, a comment written right after `//` (`//TODO/later`), and doubled
escapes (`\\d+\\s*`, `\\begin`). That is accepted.

**So the service, which relays this route (B2-2), must check for each attempt that the person asking is authorised to
see that attempt, before it shows any of it.** This is a condition of using the route. `coreToken` says only that the
service asks, and the mask lowers what slips through and does not replace that check.

#### Permission ceiling (19.12)

`permissionCeiling` is an optional field of the request, beside `execution`; its only value is `"workspace_write"`.
The service sends it for every run or Task that no person approved. A Core without it refuses the request.

- A higher `permissionMode` is lowered to `workspace_write`, not refused: the attempt's `execution` in the view says
  what it runs with. `commands` are checked against that mode.
- Core gives a ceiling to a new thread only, at its first run: no earlier run, background work, child thread,
  delegated task or managed service (`ceiling_not_enforced`). A request with the field whose `threadId` has no
  ceiling yet is refused the same way; send it without `threadId`.
- Core keeps the ceiling and the request's `commands` with the thread. Every later run there, and on a thread made
  below it, is held to them: a later attempt (with or without the field), a wake, a turn a client starts. Nothing
  raises or removes it, and a later request adds no command. An approval to go above it needs a new thread.
- On such a run nobody is asked anything: what is not a listed command is refused, also in a client's turn.
- Such a thread delegates nothing, starts no child thread and no managed service.
- Only Claude can be held to it. Any other provider is refused with `ceiling_not_enforced`, at creation (403 for a
  client's turn, `failed` for a wake).
- A role with deny or ask rules is not given full access on an attempt's thread, also when the rules are published
  after the attempt: the start is refused with `folder_rules_not_applicable`.
- What the provider runs without asking in `workspace_write` (above) is not limited by the ceiling.

**Conditions before the ceiling is relied on in operation.** None of these is met yet:

- What the real Claude SDK allows without asking in `workspace_write` is confirmed (tested against a stand-in only),
  including what the vault's and the person's own allow rules and hooks add.
- What a work place with `projectSettings: true` may add under a ceiling (the repository's allow rules and hooks)
  is decided.
- The Task service applies the ceiling to what a thread under one proposes: Core does not tell it which threads are.
- The Task service does not start automatically against an older Core: that Core refuses the field, and leaving it
  out would run with no ceiling.

The closed gate of work places (below) does not by itself stop automatic starts in the vault, so enabling them in the
Task service must not depend on that gate.

#### Work places outside the vault

Design: [`docs/task-platform/19-work-places-design.md`](../../docs/task-platform/19-work-places-design.md). **This
Core starts no run in a place yet** (`409 places_not_enabled`): the tests the design asks for first are not all there.

A person registers folders in `work-places.json` in the data directory (Windows only), read afresh for each use. No
route writes it.

```json
{ "places": [ { "name": "repo", "path": "<absolute path>", "projectSettings": false,
                "worktrees": "<absolute path, optional>" } ] }
```

An attempt names one as `"workingFolder": "repo:."` or `"repo:packages/web"`, with `"placeReference"` set to the
`reference` the person approved. Core keeps both with the thread and compares the reference again at every later start
of it. Refusals (`409`): `places_not_enabled`, `place_not_supported` (not Claude, a worker that does not declare
places or, for a worktree, worktrees), `folder_rules_not_applicable` (the role has deny or ask rules), `place_changed`,
`working_folder_unavailable`. A wake that is refused ends `failed` with the same code; while the folder is
unavailable it stays `registered`. A client's turn on such a thread is `403 place_not_supported`.

##### Worktrees (19.11)

A Task in a place that is a Git repository works in a worktree of its own, which Core makes and removes. The same gate
applies: **this Core makes no worktree yet** (`409 places_not_enabled`). `run` and `task` are the service's ids: at most
64 of `A-Za-z0-9_-`.

`POST /a2a/worktrees` ensures the Task's worktree, the same one each time it is asked:

```json
{ "place": "repo", "placeReference": "...", "run": "r1", "task": "t2",
  "predecessors": [ { "run": "r1", "task": "t1", "mergeCommit": "<full id, optional>", "merged": false } ] }
```

The answer is `{ "id", "folder": "repo@<id>:.", "place", "run", "task", "path", "branch": "task/r1/t2", "baseCommit",
"state": "ready", "reason", "ignored", "filtersDisabled" }`.

- The place is the top folder of a repository. The base is the first of these that contains, for **every**
  predecessor, the final commit of its worktree's branch or its `mergeCommit`: the default branch (`origin/HEAD`'s
  name, else `main` or `master`; its local branch and the fetched one, the newer first), then each predecessor's branch.
  `merged: true` (the plan waits for the merge) needs the base to contain what the default branch contains of it: the
  `mergeCommit` where one is given. `mergeCommit` is a trusted record from the service: Core checks that the commit
  is in the repository, not that it is the merge of that Task's change. A predecessor's worktree that is still there
  is held to what a removal holds it to (hidden index flags and submodules count as uncommitted). Nothing is merged or
  fetched. A predecessor with no worktree of Core's is named with its `mergeCommit`.
- A later call checks the predecessors against the Task's branch, and makes a removed worktree again from it.
- `409`: `place_changed`, `working_folder_unavailable`, `not_a_repository`, `branch_exists`, `branch_missing`,
  `no_default_branch`, `predecessor_unknown`, `predecessor_not_ended`, `predecessor_uncommitted`,
  `base_missing_predecessor`, `worktree_removing`, `worktree_not_as_recorded`, `git_failed`.

An attempt works in it with `"workingFolder": "repo@<id>:rest"`, `"placeReference"` and
`"worktree": { "run": "r1", "task": "t2" }`. It is admitted only for that run and Task
(`worktree_not_for_this_task`), and not while it is being removed (`worktree_removing`). The thread is held to that
worktree as it is to a place.

`GET /a2a/worktrees/{id}` reads the record. `POST /a2a/worktrees/{id}/remove` `{ "run", "task" }`, after the run or the
Task has ended, answers the record with `outcome`:

- `removed`: the folder is gone; the branch and its commits stay.
- `kept`, with `reason`, usable as before: `attempt_not_ended`, `process_not_gone`, `place_changed`,
  `uncommitted_changes`, `untracked_files`, `hidden_changes` (assume-unchanged or skip-worktree), `submodule`,
  `git_locked`, `branch_changed`, `detached_head`, `unreadable`, `not_the_recorded_worktree`, `working_folder_unavailable`,
  `incomplete` (an ensure was cut off; ensure it first).
- `pending`, with `reason`: Core began to delete and did not finish, or found a change afterwards
  (`changed_during_removal`: something appeared or changed after the look). Every start in it
  stays refused. Ask again; a restarted Core also tries again by itself.

Core deletes only what it looked at, one file and empty folder at a time, and looks at the registration again before
it deletes. A process of the same user that races it on purpose is not defended against.

**Ignored files are deleted with the worktree.** `ignored` is `{ "count", "entries" }` (at most 200 entries). Links and
junctions are removed, never followed.

**What Core's Git runs of a repository:** no hooks, no `core.fsmonitor`, no filter driver (the person's own, such as
LFS, too: such files are checked out as they are stored, and `filtersDisabled` names the drivers), no protocol (a
partial clone fetches nothing), no submodule recursion, no replace refs or grafts. A configuration written between
Core's look for filters and its command is not seen.

**Unresolved, and to be settled before the gate opens** (conditions of the gate):

- **Direct work and worktrees exclude each other in the Task service** (19.11 "Direct work", T15). Core only serialises
  its own Git commands. The service has to implement the exclusion and test it against Core.
- **The filter-enumeration race.** A configuration written between Core's look for filter drivers and its command is
  run.
- **The real Claude SDK.** That it honours strict MCP configuration and `settingSources` as 19.5 expects, and that run
  in a worktree it reads no settings from the main checkout when `projectSettings` is false (and what it reads there
  when true). Tested against a stand-in only; it needs a paid run.
- **An older Core** (T8): a request that names a place creating nothing there has not been run.
- **Escaped worker descendants.** One that left its job object and outlived a Core crash is not among the processes a
  removal waits for. One that holds a file makes the removal `pending`; one that writes is not seen.
- The Task service writing `dataDir` (its data directory) into `task-service.json`. Core refuses a place that overlaps
  it only when it is named there; a service that keeps its data inside a repository is otherwise not protected.

Places are not a sandbox: agents run as the person's own user. Do not register a folder that a running service is
started from, or one that holds a service's data.

`GET /a2a/agents` → `{ "managedTasks", "allowFullAccess", "providers": [ { "id", "permissionModes",
"appliesFolderRules",
"allowsCommands", "models" } ], "projects": [ { "id", "name" } ], "agents": [ { "id", "name", "projectId", "roleId",
"status", "providerId", "permissionMode", "folderRules": { "deny", "ask" } | null } ] }`. `providerId` and
`permissionMode` are what the agent's profile holds it to, null without a profile. `models` lists the model names
published for roles of that provider. A `workingFolder` of `.` is the root itself (refused for a
role with folder rules).
`places` lists the usable work places as `{ "name", "path", "projectSettings", "reference" }`, and `ignoredPlaces`
the entries that are not used, as `{ "name", "reason" }` (`name` null when the file itself cannot be used).

`POST /a2a/agents` `{ "id"?, "name", "projectId" }` → `201 { "agent": { ... } }`, with no role and no profile.

A Core without these routes answers `404`.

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
