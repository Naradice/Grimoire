# Managed services in Grimoire Core

Status: phase 1 built on `feat/managed-services` (2026-12-15), not merged. Phases 2-4 are not built.

## Problem

A run owns every process it starts. Each run gets a Windows job object with
`KILL_ON_JOB_CLOSE`, and when the run ends `terminate_and_reap` stops the job's members and
then every descendant found by parent process id, including those outside the job
(`process_ownership.rs`, `process_descendants.rs`; see "Phase 0.5" in
[`background-work.md`](background-work.md)).

That is right for work a thread does. It means a thread can never leave a long-lived
service behind. Seen on 2026-12-15: an Operator thread restarted the review_pipelines server
with `Start-Process cmd /c run.bat`, confirmed it listening on 8765, and finished. The server
(reloader 35464 and child 16684) was gone when the PM thread checked. Its log ends at the last
request, with no shutdown line, which is a forced stop. Detaching with `Start-Process` or
`start` does not help: the tracker follows the parent process id.

`background-work.md` covers tasks a model waits for inside a provider session. This is the
other case: a process that is supposed to outlive the thread that started it.

## Goals

1. A thread can start a service that survives the end of its run and of the thread.
2. Core knows every such process, can stop it, and records how it ended. Goal 3 of
   `background-work.md` still holds: nothing alive without Core knowing it.
3. Run containment is unchanged. A run still cannot leave a process behind by accident.

## Rejected

- **A marker that exempts a process from the run.** The tracker cannot tell intent from a leak,
  and a marker can be put on anything.
- **Stopping descendant tracking.** Cancel and run end would leak again.
- **Starting through WMI or a scheduled task** (`Win32_Process.Create` gives a parent of
  `WmiPrvSE.exe`, outside the tree; checked 2026-12-15). It works today and is the stopgap, but
  Core cannot see, list or stop the process, so it breaks goal 2.

## Decision: Core starts services, outside any run

A service is started by Core itself, on behalf of a thread. Its parent is Core and it is in no
run's job, so run-end containment never reaches it.

### Tools

Served by the same Grimoire tool server as `ask_human` (`inbox_tools.rs`), so every provider
that can reach it gets them.

| Tool | Arguments | Result |
|---|---|---|
| `start_service` | `name`, `executable`, `args[]`, `cwd`, optional `ports[]`, optional `replace` | service id, pid, state |
| `stop_service` | `name` | final state |
| `service_status` | optional `name` | services of the project |
| `service_logs` | `name`, `tail` | last lines of the service's log |

- The command is an executable and an argument array, never a shell string.
- `name` is unique within the project. If it is `running`, `start_service` refuses unless
  `replace` is true, which stops the old one first. A restart is one call.
- With `ports`, `start_service` returns `running` only when every port accepts a TCP
  connection, and `failed_to_listen` after a bounded wait. The process stays in the ledger either
  way.
- The environment goes through the existing `strip_core_env`; Core secrets are never passed.

### Ledger

Table `managed_services`: id, project, name, starting thread and run, pid and creation time,
state (`starting`, `running`, `exited`, `stopped`, `lost`), started and ended times, exit code,
stop reason. It holds no environment values and no output.

Output goes to `services/<id>.log` beside Core's database (Core has no vault to put it in), stdout and
stderr together. `service_logs` reads at most the last 256 KiB. The file is not capped or rotated yet.

### Process ownership

- One **named** job object per service, `Grimoire-service-<id>`, **without**
  `KILL_ON_JOB_CLOSE`. The service's own children are grouped, and a stop is
  `TerminateJobObject` followed by the existing `Descendants` pass for processes that escaped the
  job (Store `pwsh`).
- `shutdown_all` and `Drop` do not stop services. Core exiting or being redeployed leaves them
  running.
- On start, Core reads the ledger and matches each `running` row by pid **and** creation time,
  then reopens its job with `OpenJobObject`. A row with no matching process is recorded `lost`.
  A pid reused by another process never matches.

### Permissions and control

- `start_service` is a tool call like any other: it goes through the run's permission mode.
- A service can be stopped by a thread of the same project, or by a person. Never by pid.
- The plugin shows the project's services with a Stop control. An exit nobody asked for goes to
  the inbox. There is no automatic restart.

## Phases

Each phase ships with contract tests against the synthetic worker, and a test that fails
without the change.

1. **Ledger and tools.** Tables, the four tools, named jobs, log file, `replace`, port check.
   Tests: a service outlives its run's end and cancel; `replace` swaps it; stop reaps its
   children, including a process outside the job.
2. **Adoption.** Core restart keeps services and re-adopts them by pid and creation time; a gone
   process is `lost`; a reused pid is not adopted.
3. **Plugin.** Service list, Stop, inbox item on unexpected exit.
4. **Handover.** Operator and PM role instructions use `start_service`; drop the WMI stopgap.

## Phase 1 as built

- Routes `POST /tools/services/{start,stop,status,logs}` behind a thread's key; the tool script relays
  them (`src/coreTools/serviceTools.ts`). The project is the key's `origin.project_id`; a thread with
  no project is refused. Names are 1-64 of letters, digits, `-`, `_`, `.`. At most 16 running per project.
- `executable` is an absolute path or a bare name searched on `PATH` (`.exe` added); never relative.
- `ports` are waited on at 127.0.0.1 for up to 20 s. A process that never listens stays `running` in
  the ledger and the call answers `failed_to_listen`; one that exits meanwhile answers `exited`.
- Core tries `CREATE_BREAKAWAY_FROM_JOB` and falls back without it when its own job forbids that.
  In that fallback the service lives in Core's job, so a job that kills on close would still take it.
  Not yet checked under the real launcher.
- Adoption mostly comes free: status and stop find a service by pid, creation time and its named job
  (`OpenJobObject`), so a new Core can list and stop what the old one started. A `running` row whose
  process is gone becomes `lost`; one that exited while Core watched becomes `exited` with its code
  (the code is lost if Core was not running). A `starting` row left by a crash becomes `lost` at start.
  Phase 2 is tests only, since adoption needed no new code: a process with a reused id but another
  creation time is not adopted and not touched, and a service that died while Core was down is `lost`.
- A service's processes that escaped the job (Store `pwsh`) are followed only while Core watches
  them during a stop; after a Core restart a stop cannot see them.
- Tests: `a_service_*` and `services_need_*` in `tests/contract.rs`. Not tested: surviving a run's end
  or cancel, which holds by construction (the parent is Core and the process is in no run's job).

## Phase 3 as built

- Core routes behind Core's token: `GET /projects/{project}/services` and
  `POST /projects/{project}/services/{name}/stop` (recorded as "stopped by a person"). A thread's key does not open them.
- The plugin's Core workspace view has a Services section: list for the selected project, and Stop by name.
- An exit nobody asked for becomes an inbox item (`task`, "Service <name> stopped", the exit code and the
  last five output lines). A background sweep every 2 s notices exits, so the item does not wait for
  anyone to ask. It is addressed to the **parent conversation** of the thread that started the service
  (`origin.parentConversationId`, stored in the ledger at start), and to that thread itself when it has
  none. A stop by a thread, a person or `replace` raises nothing. Raised once per service
  (operation `service-exit-<id>`), and retried like any inbox item while wordstation is away.
  The parent's provider is not known to Core, so a parent target carries the conversation id only.
  Without a wordstation configured, nothing is raised and the row stays unannounced until one is.
- A `lost` row (process gone, exit unseen) is announced too. A row left `starting` by a crash is not.

## Stopgap until phase 1

Start the service through WMI so it is outside the run's tree:

```powershell
Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{
  CommandLine = 'cmd.exe /c C:\path\to\run.bat'; CurrentDirectory = 'C:\path\to' }
```

Checked outside a Core run only: the parent is `WmiPrvSE.exe`. Whether it survives run end under
Core has not been tested. Core cannot see or stop such a process.

## Open questions

- Whether a service may be stopped only by the thread that started it, rather than any thread of
  the project. This design says the project.
- Whether `adopt_service` is needed to take over a process a person started (the review_pipelines
  server on 8765 today). Left out of phase 1.
- Log cap and rotation values; the cap on services per project.
