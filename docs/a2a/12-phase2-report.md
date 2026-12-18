# 12. Phase 2: what was built, measured and left out

Branch `feat/a2a-phase2`, from the approved Phase 1 head `b372110b`. Nothing is merged to `main`.

**Short version.** Core now runs the whole managed path itself: a task made by a person or an agent wakes its
assignee as a real provider run, reports come back through agent tools, and the requester is woken once with a
compact context. **The Obsidian plugin does not use any of it yet**, so nothing changes for a person using the
plugin, and the parent-agent token saving has not been measured with a real provider.

## 1. Built

| Piece | Where | Notes |
|---|---|---|
| Scheduler worker | `core/src/a2a_service.rs`, started in `main.rs` | One tokio task; wakes on durable events (100 ms coalescing) and a 2 s timer; does nothing when there is no open work. `GRIMOIRE_CORE_A2A=0` turns it off |
| Real `AgentRuntime` | `CoreRuntime` | A wake is a provider run; the run's operation id is the dispatch id |
| Admission boundary (P2-B) | `dispatch::admission`, `Runs::create_provider_run_admitted` | Checked inside the transaction that creates the run |
| Cancellation and hand-off after admission | `dispatch::revocable`, `provider_http::stop_run` | Canceled or fenced tasks have their runs stopped |
| Per-dispatch revalidation | `scheduler::tick` | Record attempt, confirm, call, record, one dispatch at a time |
| Settling runs | `a2a_service::settle` | Run started: task `WORKING`. Run ended: dispatch complete; a task still `WORKING` with no open delegated task goes to `turn_ended` |
| Escalation to the inbox | `InboxSink` | Through `register_notice`; one item per escalation id |
| Wake context | `a2a_service::wake_context` | Task id, reasons, state, the brief (assignee) or its first 160 characters (requester), latest status, artifact ids. Under 2 kB in the end-to-end test |
| Operator routes (Core token) | `core/src/a2a_http.rs` `/a2a/...` | Create, list, query, read, message, cancel, reassign, publish a role policy, `threads/{id}/managed` |
| Agent routes (thread key) | `/tools/tasks/...` | delegate, report, get, list, message, cancel |
| Agent tools | `src/coreTools/taskTools.ts` | Offered only to threads whose context lists them; Core gives that to the threads it makes |

### P2-A authorization

* The agent of a tool call is `threads.agent_id` of the thread whose key is used. A thread with no agent is refused;
  nothing in a request names the caller.
* An agent cannot supply a task id, context, root, depth, workflow, owner or routing fields. Ancestry comes from a
  `parentTaskId` that the caller must be working on and that has not ended.
* A message is authorized against the recipient the scheduler will pick (`decider::message_recipient`, shared).
* Assignees must be registered and not archived; a named serving thread must be bound to that agent; reassignment
  checks the new assignee and, for an agent, delegation to its role.
* Agents have no subscription route.

### P2-B runtime admission

* The admission check and run creation are one transaction, so a cancellation or hand-off is ordered before or after
  it: before, the run is refused; after, the run exists and is revoked by the next pass.
* A cancellation that lands between run creation and process start is seen by `launch_run`.
* One queued or running turn per thread; a busy thread makes the dispatch retry.
* Duplicate-start prevention (the operation id) and cancellation enforcement (admission, revocation) are separate.
* `inspect` answers `NotFound` only when no operation record exists, which is written with the run before any
  process starts.

## 2. Tests

| Suite | Result |
|---|---|
| `cargo test --release --bin grimoire-core` | 131 passed, 1 ignored |
| `cargo test --release --test a2a` (new; real binary, real worker, synthetic provider) | 5 passed |
| `cargo test --release --test contract -- --test-threads=4` | 99 passed |
| Plugin unit tests (all), typecheck, lint, build | 11222 passed, 8 skipped; clean |

The default-parallelism contract suite was not re-run and is still **not** claimed to pass (doc 11, section 15).

The end-to-end tests show: ten progress reports wake no parent; one completion (reported twice) wakes it once, on
the delegating thread, without the child's transcript; a restart wakes nobody again; keys reach only their agent's
tasks; cancel stops the running provider process; a silent assignee is resumed without waking the parent; an input
request wakes the requester, an answer resumes the assignee, and a failure reaches the inbox exactly once.

## 3. Measurements

Release build, empty database, 90 s windows after 5 s of settling, two runs each:

| | worker off (`GRIMOIRE_CORE_A2A=0`) | worker on |
|---|---|---|
| CPU time in 90 s | 219 ms, 219 ms | 219 ms, 188 ms |
| Working set | 9.19 MiB | 9.21 to 9.25 MiB |
| Private | 2.14 MiB | 2.13 to 2.17 MiB |

No difference beyond noise. Not measured: idle cost with many open tasks or waits (while any are open the worker
makes a pass every 2 s; Phase 1 measured an idle pass of 8 to 10 ms over 200 tasks).

## 4. Requirements not met

| Requirement | State |
|---|---|
| Actual parent-agent input tokens reduced | **Not measured.** It needs paid runs of a real provider. By size only: today's notice carries up to 12,000 characters of child replies into an existing parent conversation; a wake here is under 2 kB in a fresh session. `scripts/token-usage.mjs` can count both for Claude |
| Human input and resumption through the existing Inbox | **Partly.** Escalations are registered in the inbox. An answer typed there cannot reach a Core-made thread: the plugin delivers answers, and only to its own conversations. Resumption works through `POST /a2a/tasks/{id}/messages` or an agent's `message_task` |
| Role-note publication | The route exists. The plugin does not publish role notes, and vault roles are not mapped to Core roles and agents |
| Compact wake in the plugin's chat | Not built. Core-made turns do not show in a chat tab, and plugin threads have no agent, so they cannot delegate tasks |
| `legacy_notices` and hand-off; migration of parent notification and spawn policy | Not built. The plugin's notification is unchanged. There can be no duplicate today because no plugin thread serves a task; a plugin that binds agents must first consult `threads/{id}/managed` |
| Shadow comparison | Not built |
| Legacy and managed paths produce no duplicates | Holds only by construction, as above; not tested with the plugin |

## 5. Risks and limits

* **No working folder.** A Core-made wake runs without a project folder or the role note's instructions, in the
  provider's default work directory, with the profile's permission mode. This is enough for the path, not for real
  work, and is the first thing to close before real use.
* **A fresh session per wake.** It keeps the parent's context small, and it means a woken agent knows only the wake
  context and what it reads with `get_task`.
* **Identity is as strong as the thread key and the sandbox.** Keys are stored in clear and do not expire. An agent
  that can run a shell may be able to read the connection file that holds Core's token, which is the person's
  authority. This predates A2A.
* A turn started by the plugin on a thread that a wake is using is not blocked for providers that keep no session:
  the one-turn-per-thread check is applied to wakes, not to `POST /threads/{id}/runs`.
* Recovery backoff is 30 s then 5 min, so a silent agent takes minutes to be failed; the full chain is covered by
  unit tests, the end-to-end test stops at the first resume.
