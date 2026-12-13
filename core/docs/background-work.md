# Background work in Grimoire Core

Status: design accepted; phases 0, 0.5, 2, 3 and 4 done, and phase 5 for Codex. Phase 1
was dropped. Phase 5 is also done for Antigravity (2026-12-14).

## Problem

A run owns its provider process. The SDK worker returns on the first `result`
(`scripts/next-dev-claude-worker.mjs`), and Core then reaps the process and marks the
run `completed`. A background command that finishes later has nowhere to report, so
the model's "I will be notified" is never true under Core.

Seen in live testing on 2026-12-13: a 600 s poll started in the background, the run
completed about 4 s later, the poll finished 10 minutes after, and nothing resumed.

## Goals

1. A background task's completion reaches the model and the person.
2. The person can keep talking in the same thread while a task runs.
3. No process or task is ever alive without Core knowing it, being able to stop it,
   and recording how it ended.

## Decision: separate the session from the run

A **run** stays one turn: one input, one answer, one terminal status.
A new **provider session** owns the process and outlives runs.

| | Run | Provider session |
|---|---|---|
| Starts | A person sends a turn, or the provider wakes itself | First run of a thread that needs a process |
| Ends | The turn's `result` | No live task and no active run, after an idle grace period |
| Owns | Output, turn status | Process, job object, session lease, live tasks, MCP servers |

A provider that wakes itself creates a new run in the same thread with
`spawn_source = "background_task"`. A person's turn sent while tasks are live goes to
the same process. Turns on one session are serialized; a second process never resumes
a session that has a live one.

Rejected: keeping the first run `running` until tasks finish. It is much smaller, but
it blocks the thread for the whole wait (goal 2), and "running" would stop meaning
"the model is answering".

## State

- `provider_sessions`: id, thread, provider, native session id, state
  (`active`, `waiting`, `closed`), launch settings, opened and closed times, close reason.
- `background_tasks`: session, task id, originating run, status (`running`,
  `completed`, `failed`, `stopped`, `lost`), times. No command text or output.
- `session_leases` move from the run to the provider session.
- Events: `session_state_changed`, `task_status_changed`.

## Rules

| Case | Behaviour |
|---|---|
| Cancel a run | Interrupt the turn. Background tasks keep running. The interrupted request must not be carried out by a later woken turn (see phase 0). |
| Stop a task | New operation; stops that task only. |
| Close a session, delete a thread, shut Core down | Stop all tasks, reap the job object, record `stopped`. |
| Core or worker dies | The job object kills the tree. On restart, tasks are recorded `lost` and the thread shows it. Never resent. |
| Permission mode lowered while tasks live | Applies from the next turn. If the provider cannot change it in place, ask the person to stop the tasks first. Never keep the wider mode silently. |
| Model or MCP change while tasks live | Same as above. |
| Approval or question from a woken turn | Lands in the inbox as usual. It must survive the person not looking at the chat. |
| Child thread completes a run with live tasks | Do not queue `child_completed` until the session has no live task. |
| Limits | A cap on waiting sessions and a maximum session lifetime. Hitting either is recorded and shown, never silent. |

## Provider interface

`ProviderAdapter::execute` is one-shot. It becomes: open a session, send a turn,
receive events, stop a task, close. Capabilities gain `supportsBackgroundTasks`.
An adapter without it keeps today's one-run-one-process behaviour, and must disable
background execution in its CLI, or say that completion will not be reported, so the
model cannot promise it. Codex and ACP have not been checked.

## Plugin

`CoreExecutionBackend` only follows runs it started (it polls `getRun`). It needs to
follow a thread's events from a saved cursor, so that a woken run appears in the chat
and in the conversation record, including one that happened while Obsidian was closed.
The tab shows that a task is running and offers to stop it. Grimoire's MCP server
registration for the conversation must live as long as the session, not the turn.

## Decided

- A woken turn runs under auto-approve like any other, and the UI says so.

## Phases

Each phase ships with contract tests against the synthetic worker, and a test that
breaks without the change.

0. **Facts first.** Done, see below.
0.5. **Containment.** Make cancel, close and shutdown stop every process a run started,
   including packaged ones. Comes first: every later phase depends on it.
1. **Stopgap.** Not done, by decision: no temporary disabling of background tasks. Until
   phase 3, the model may promise a notification that will not arrive.
2. **Sessions in Core.** Tables, lease move, adapter interface, one-shot adapters
   unchanged in behaviour.
3. **Claude background tasks.** Streaming worker, task events, woken runs, stop and
   recovery rules.
4. **Plugin.** Thread event following, task status and stop, catch-up after restart.
5. **Other providers**, one at a time, after checking what each CLI does.

## Phase 0 results (2026-12-13)

### Streaming input

Probe: SDK with an input stream held open, Claude Haiku, Claude Code from
`~/.local/bin`, one 40 s background `sleep`. Run twice; the second run was read in full.

- The first turn ends with a normal `result` while the task is live.
- A second user turn is accepted while the task runs.
- `interrupt()` ends only that turn (`error_during_execution`). The task keeps running.
- On completion the CLI sends `task_notification` and starts a turn by itself. Its
  `result` carries `origin.kind = "task-notification"`, so Core can tell a woken run apart.
- **The woken turn carried out the interrupted request** instead of only reporting the
  task. Under auto-approve this can redo work a person had just stopped. Phase 3 must
  settle how an interrupted request is closed off, and test it. One observation.
- The worker treats any non-success `result` as a crash. It must accept interrupted turns.

### Processes that escape the job object

Reproduced through an isolated Core with one run that started two background commands:

| Command | After the run completed |
|---|---|
| Bash tool | Killed |
| PowerShell tool | Kept running and wrote its file; Core reported `activeJobs: 0` |

Cause: PowerShell 7 here is the Microsoft Store (MSIX) package. In a direct job object
test, `pwsh.exe` started by its alias or package path from a process in a job was **not**
in that job, survived `TerminateJobObject`, and could not be assigned to it afterwards.
Windows PowerShell 5.1 under the same test was killed.

So the guarantee in `README.md` does not hold for packaged executables. This is not
specific to background work: any process started this way is outside cancel and shutdown,
for every provider that can run a shell.

### Phase 0.5 as built

A desktop app breakaway policy (`PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY`, values 1, 2,
5 and 6) did not keep the Store `pwsh` inside the job. Core follows descendants by parent
process id instead (`core/src/process_descendants.rs`), sampling every 100 ms and holding
a handle on each process so its id cannot be reused. Limits are listed in `README.md`.

Consequence: a background PowerShell command now ends with its run, as a Bash one
already did. Long
background work is unusable under Core until phase 3.

## Phase 2 as built

Core has provider sessions (`sessions.rs`, `sessions_http.rs`, `provider_session.rs`),
exercised only by the `session-synthetic` provider. Every other adapter still runs one
process per run.

- `GET /provider-sessions`, `POST /provider-sessions/{id}/close`,
  `POST /provider-sessions/{id}/tasks/{taskId}/stop`.
- A run is refused with `session_busy` or `session_settings_changed` when the thread's live
  session cannot serve it.
- A session with no live task closes as soon as its turn ends; there is no idle grace period.
- At most 8 sessions wait at once. One more is closed with `session_limit`.

Left for phase 3, because nothing can report a task's progress between turns yet:

- Task completion, failure and woken turns. A task ends only when a turn no longer lists
  it, or when it is stopped, closed or lost.
- The maximum session lifetime.
- Noticing a process that dies while waiting, other than when the next run or the session
  list looks.

## Phase 3 as built

The Claude adapter keeps a session (`scripts/next-dev-claude-worker.mjs`).

- Core reads a session's output all the time. A turn the process begins by itself is
  announced by `woken_started` and recorded as a new run with
  `spawnSource = "background_task"`, under the settings of the run before it.
- The worker lists a task until the turn that answers its end has finished. If no such turn
  comes within 15 seconds, it reports the task as ended with `task_status`.
- Cancelling a run interrupts its turn and appends a note to the conversation, with
  `shouldQuery: false`, that the request was cancelled. Checked with Claude Haiku: without
  the note the woken turn carried out the cancelled request in 2 of 2 tries, with it in 0
  of 3. The note lowers the risk; it is not a guarantee.
- A session that ends for lack of tasks is asked to `close` and given 2 seconds, so the
  conversation is written before it is resumed.

Known gaps:

- No maximum session lifetime yet. A task that never ends keeps its session until it is
  stopped, closed or Core shuts down. Only the cap of 8 waiting sessions applies.
- A tool request made between turns, by a background subagent outside full access, is
  refused: Core has no run to attach the question to.
- A turn that fails ends the worker, and with it the session's tasks (recorded `lost`).

## Phase 4 as built

- An open tab asks `GET /threads/{id}/background` every 2 seconds. A completed woken run is
  saved into the conversation under `assistant-core-{runId}`, so it is added once, also
  after Obsidian was closed. It polls; it does not follow the event cursor.
- What a woken turn wants approved or asked is shown with the chat's own prompts.
- A line above the composer counts running tasks and stops them.
- A turn refused with `session_busy` waits and is sent again. One refused with
  `session_settings_changed` says so.

Known gaps:

- Only conversations open in a tab are followed. An answer found later is added at the end.
- A woken answer shows its text only, not its tool calls, and appears when it is complete.
- The chat cannot cancel a woken turn, and tasks can be stopped only between turns.
- Reloading the plugin changes the Grimoire MCP address. While a task is running, the next
  message is then refused until the task is stopped.

## Phase 5 facts (2026-12-13)

Core routes three providers from the plugin: Claude, Codex (`codex app-server`) and
Antigravity (`agy acp`). The two others were probed directly, outside Core, with a 45 s
PowerShell command left in the background. One run each unless noted.

| | Codex 0.166.0 | Antigravity |
|---|---|---|
| Turn ends while the command runs | Yes, `turn/completed` | Yes, `stopReason: end_turn` |
| What is still listed | `thread/backgroundTerminals/list` | The `execute` tool call is still `in_progress` |
| Completion | `item/completed` with the exit code | `tool_call_update` `completed` |
| Model wakes by itself | **No**. It learned the result only when asked | **Yes**, it sent a message with no prompt |
| End of a woken turn | Not applicable | **No marker**: no prompt response follows |
| Stop one task | `thread/backgroundTerminals/terminate` | ACP has no operation; only the session |

Today Core ends both processes when the turn ends, so neither completion can arrive. In a
separate Codex run the model detached the command with `Start-Process` instead: the
terminal list was empty, so no adapter can report such a process.

## Phase 5 design (proposed)

- **Codex first.** A session per thread, kept while the terminal list is not empty. Each
  terminal is a task; `item/completed` ends it; stop uses `terminate`. Because Codex does
  not wake itself, Core starts a turn that names the finished command and its exit code, as
  a woken run under the previous run's settings.
- **Antigravity second.** A session kept while an `execute` tool call is unfinished. Text
  outside a prompt opens a woken run, closed after a quiet period (a heuristic, to be
  measured first). Stopping a task closes the session, and the UI says so.

## Phase 5 as built: Codex

- `provider_codex_session.rs` keeps one `app-server` per thread. At the end of a turn it
  asks `thread/backgroundTerminals/list`; each terminal is a task. Under approval the
  `item/started` event has no process id yet, so the list is what is trusted.
- When a tracked terminal's item completes and the session is idle, Core starts a turn
  naming the command, its exit code and the end of its output. Decided: it starts
  automatically, under the settings of the thread.
- Cancelling a turn sends `turn/interrupt`; the terminal keeps running. Stopping a task
  sends `thread/backgroundTerminals/terminate`.
- Checked with Codex 0.166.0 through an isolated Core under approval: the report, the
  cancel and the stop.

Known gaps:

- A command that ends before its own turn does is not reported, even if the model did not
  see the result.
- A command that ends during a later turn is reported after it, even if the model already
  read the result there.
- A process the model detaches (`Start-Process`) is not a terminal, so nothing reports it.
  The thread's `developerInstructions` ask Codex to leave the command in `exec_command`
  instead (checked with Codex 0.166.0, one run each of 10 s and 30 s). They replace any
  `developer_instructions` of the person's own Codex config for these threads.
- `exec_command` waits about ten seconds before it hands a running command back, whatever
  `yield_time_ms` asks for. A command shorter than that wait, or ending just after it,
  falls under the first gap.
- A turn that fails ends the process, and with it the session's tasks (recorded `lost`).

## Phase 5 as built: Antigravity

Measured with `agy acp` (2026-12-14). There is no signal for the end of a turn the agent
begins by itself, and no single behaviour:

| Case | Observed |
| --- | --- |
| Asked to start a command and reply at once, probed directly | The prompt returned at once; about 43 s later the command ended, words followed within 3 to 5 s, then one `usage_update` within 0.6 s and nothing else |
| The same through Core (5 runs, 45 s and 180 s commands) | The prompt was held until the command ended and its report was written, so it all arrived in one run |
| Asked to act "later, when it has finished" | The prompt was held |
| A second prompt while a command runs | Answered normally; the report came later, unasked |
| `session/cancel` | The prompt returns `cancelled` and the running command is reported `failed`: the command dies with the turn |

Why it holds the prompt under Core and not when probed directly is not known. Client info,
working directory and environment filtering were ruled out.

- `provider_acp_session::AcpSession` keeps the process while an `execute` tool call is
  unfinished.
- Words, thoughts, tool calls or permission requests that follow a task's end, outside a
  prompt, open a woken run.
- The woken run ends 5 s after the `usage_update` that follows its words, or after 120 s of
  silence when no command of its own is running.
- A task that ends and is not answered for within 20 s is recorded as ended, and the session
  closes.
- ACP cannot stop one command, so stopping one closes the session and every task in it. The
  chat has a single Stop control for all tasks, and treats tasks already ended as stopped.

Known gaps:

- The path where the prompt returns early was checked against the synthetic agent only. The
  real runs through Core all took the held path.
- A report that pauses for more than 5 s right after a `usage_update` would be cut, and the
  rest would be lost.
- Cancelling a turn ends the commands it started.
- A held prompt keeps the run, and so the chat, busy until the command ends.

## Open questions

- Lifetime cap and waiting-session cap values.
