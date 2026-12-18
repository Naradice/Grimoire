# 12. Phase 2: what was built, measured and left out

Branch `feat/a2a-phase2`, from the approved Phase 1 head `b372110b`. Nothing is merged. This replaces the
intermediate report reviewed at `58349d82`.

**Short version.** With managed tasks turned on, a role thread in the plugin is registered as an agent, can
delegate to the roles its note allows, is woken in its own provider session with its own settings, and gets a
person's inbox answer to an escalation. **Phase 2 is not complete**: it has not been run inside Obsidian or with a
real provider, delegated role agents have no chat tab, `start_thread` still uses the old path, and there is no
shadow comparison or token measurement.

## 1. Milestones

| Milestone | State |
|---|---|
| 2B Runtime integration | Done, synthetic provider only |
| 2C Plugin integration | Partly |
| 2D Human interaction | Done against a stand-in inbox server |
| 2E Migration | Partly |
| 2F Integration evaluation | Not done through the plugin |

## 2. 2B Runtime integration

**Session continuity.** A wake resumes the last provider session of its thread. It starts a new one for a thread
that has none, and marks `replaced` (and tells the agent) when the thread had a conversation it cannot resume:
another provider, or a session the provider reports as gone. The `a2a_wake` event records `resumed`, `new` or
`replaced`. A plugin turn after a wake is moved to the session the wake ended in. Task, thread, run and provider
session ids stay separate. All real adapters declare resume. The plugin's transcript replay for a lost session is
**not** used by wakes: Core does not hold the transcript.

**Shared execution configuration.** Core keeps the launch settings of the last turn somebody started on a thread
(`thread_execution`): provider, model, reasoning, permission mode, compaction limit, profile, memory refs, project
folders and rules, MCP servers. Wakes use them. A delegated agent's own thread takes the delegating thread's
settings. Role-note words are published by the plugin and put in front of a wake that starts a new session.
MCP environment values, headers and URLs are kept in memory only: after a restart such a thread is not woken until
it has had a turn. Images are not carried.

**One turn per thread.** Run creation refuses a second queued or running run on a thread (`session_busy`), for
plugin turns, wakes and provider background turns alike. The plugin already retries that refusal.

**Credentials.** See `13-credential-boundary.md`. Core does not isolate an agent with a shell from the operator
token. Managed execution is off until turned on, `full_access` wakes need separate consent, and thread keys expire
and can be revoked.

## 3. 2C Plugin integration

| Item | State |
|---|---|
| Role-note publication, role mapping (by note path), policy from `spawn:` | Done |
| Agent registration with stable identities, thread binding | Done; an agent per conversation, and one per delegable role |
| Managed-thread task tools | Done, **only with the wordstation inbox**, whose tool server carries them |
| Commands to turn managed tasks on and off | Done, with a statement of the trust boundary |
| Core turns in chat | Partly: a woken run on a conversation's thread shows as working, then its final answer. No wake prompt, no live stream, failures are silent |
| Delegated role agents' threads | **No chat view** (`a2a-*` threads have no conversation) |
| Duplicate state in the plugin | None added beyond an in-memory set of registered conversations |

`spawn_budget`, `spawn_max_usage` and the per-role `max` are not enforced by Core for delegated tasks (Core
refuses a policy that carries the first two, so they are not published).

## 4. 2D Human interaction

Escalations are addressed to Core's own delivery adapter (`grimoire-core`) in the existing inbox. Core claims the
delivery, gives the answer to the task as the person's message (id = delivery id, so a repeat changes nothing),
and reports the result. The woken agent is shown the message. Pending deliveries are kept by the inbox server, so
they survive a Core restart. An answer for a task that has ended is reported `skipped`. A question asked by the
delegating agent with `ask_human` takes the plugin's existing path.

Tested with a stand-in server, **not** with the real wordstation: that Core's token may claim these deliveries is
read from its code, not observed.

## 5. 2E Migration

* **Ownership is per unit.** `delegate_task` makes a managed task; `start_thread` stays the old path. No unit has
  two notifiers.
* **Hand-off** (`POST /a2a/handoff`, one task or all): one transaction moves open tasks to `legacy` under a new
  epoch, abandons pending actions and waits, and leaves the requester one notice. Running turns finish. The plugin
  sends the notice into the thread and marks it delivered. Handing back everything turns managed tasks off.
* **Not done:** shadow comparison; moving `start_thread`'s spawn and parent notification into Core; a plugin
  command for the hand-off; finding notices for a thread whose chat is closed (they wait 30 days).
* **Deviation from doc 07:** one on/off switch instead of `off|shadow|on`, and turning it off **pauses** managed
  tasks instead of letting them finish.

**A decision for the reviewer.** Moving `start_thread` into Core means Core drives the child's turns. The child
tab would then show final answers only, not the live stream it shows today. That is a visible change to existing
behaviour, so it was not made.

## 6. 2F Evaluation

Shown with the real Core binary and a synthetic provider (`core/tests/a2a.rs`), **not** through Obsidian:

| Requirement | Evidence |
|---|---|
| Ten progress reports, zero parent wakes; one completion, one wake | Test |
| Parent keeps its context | Same session resumed (test; synthetic session) |
| Inbox answer resumes the right agent | Test with stand-in inbox |
| Folders, role instructions, permissions preserved | Instructions and permission mode tested; folders not tested |
| Plugin turns and wakes never overlap on a thread | Test |
| Restart and hand-off lose or duplicate nothing | Tests |
| Existing features | Plugin and Core suites below |

**Tokens.** Not measured. A synthetic provider reports none, and a real comparison needs paid runs, which need
approval. By size only: today's notice carries up to 12,000 characters of child replies; a wake here was under
2 kB. The number of parent wakes and task success were not compared against the old path.

## 7. Tests

| Suite | Result |
|---|---|
| Core unit tests | 132 passed, 1 ignored |
| `tests/a2a.rs` end to end | 12 passed |
| Contract suite, `--test-threads=4` | 99 passed (default parallelism not re-run, not claimed) |
| Plugin unit | 11225 passed, 8 skipped |
| Plugin integration | 239 passed, 231 skipped (27 of 38 suites are skipped by the project) |
| Typecheck, lint, release build | Clean |

Clippy reports unused-code warnings in Phase 1 modules.

## 8. Idle cost

Release build, managed tasks on, 60 s after 5 s of settling, one run each:

| Waiting tasks | Completed tasks | CPU ms | Working set MiB | Private MiB |
|---|---|---|---|---|
| 0 | 0 | 234 | 9.82 | 2.20 |
| 10 | 0 | 250 | 9.58 | 2.14 |
| 100 | 0 | 94 | 9.60 | 1.95 |
| 1,000 | 0 | 484 | 9.58 | 1.90 |
| 0 | 10,000 | 156 | 9.46 | 1.96 |
| 100 | 10,000 | 203 | 9.61 | 1.96 |

The spread below 300 ms is noise. 1,000 waiting tasks cost under 1% of one core. Rows were inserted directly, so
they carry no history, messages or actions; active-path cost under load was not measured.

## 9. Remaining risks

* Nothing has run with a real provider: resume behaviour, tool-server startup and session ids there are unproven.
* The credential boundary (13).
* A woken turn that needs an approval, in a mode that asks, waits for a person who may not be looking.
* A role agent's thread cannot be read from the chat; its work is visible only through its task.
* Recovery backoff is 30 s then 5 min.
