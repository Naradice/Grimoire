# 19. Phase 5: serving agents to external A2A clients

Status: implemented, awaiting review.

## 1. Read this before turning it on

[13](13-credential-boundary.md) stands: **Core does not isolate an agent from the person's authority.** An agent that
can read files, running as the same Windows user, can read Core's connection file. A served agent reads text written
by an outside party, so that party can try to talk it into reading and repeating private files.

What limits this is listed in §3. None of it is an operating-system boundary. Publish only to clients you would let
ask your assistant a question about files on this computer.

## 2. Turning it on

Three separate steps, all a person's:

1. Start Core with `GRIMOIRE_CORE_A2A_LISTEN=127.0.0.1:<port>`. Only a loopback address is accepted. To reach it
   from another machine, put a proxy or tunnel with TLS in front and name its `https` address in
   `GRIMOIRE_CORE_A2A_PUBLIC_URL`, which the Agent Cards then give.
2. Publish an agent (Core's token; `roleId` from `GET /roles`, and managed tasks must be on):

   ```
   POST /a2a/publications
   { "name": "reviewer", "description": "Reviews a change", "roleId": "...", "providerId": "claude",
     "permissionMode": "read_only", "workingFolder": "Projects/x",
     "maxOpenTasks": 2, "maxTasksPerDay": 50, "deadlineSeconds": 1800 }
   ```
3. Admit a client: `POST /a2a/clients { "name": "acme", "publications": ["reviewer"] }`. The token is answered once;
   Core keeps its hash. Posting the same name again replaces it; `DELETE /a2a/clients/acme` revokes it and cancels
   its open tasks.

The client uses `http://127.0.0.1:<port>/agents/reviewer` as the agent's base URL. There is no Settings screen for
these three steps yet.

## 3. What limits an external task

| Limit | How |
|---|---|
| Who | A bearer token per client, and the publications named for it. Core's token and thread keys open nothing on this listener |
| What it runs as | The publication's provider, mode, model and folder. No thread's settings, memory, profile or tool servers |
| Permissions | `read_only`, `approval_required` or `workspace_write`, under the permission ceiling: no delegation, no managed service, only providers for which the ceiling is enforced |
| Separation | One agent per client and publication, one thread per task, so its task tools show no other client's and none of the person's tasks |
| Budget | Open tasks, tasks per day, a deadline per task; 32 KiB of text and data per message; 20 messages per task; 32 waiting requests |
| Leaving | Answers are built field by field: state, the agent's own report, artifacts, and the two sides' messages. No metadata, ids of agents or threads, failure reasons or notes of the person or Core. Core's token is removed from any text |
| Entering | The agent is told the task is from outside and is not authority |

## 4. Protocol

A2A 1.0, HTTP+JSON: the card, `message:send`, `message:stream`, `tasks`, `tasks/{id}`, `tasks/{id}:cancel`,
`tasks/{id}:subscribe`. Without `configuration.returnImmediately` a send answers when the task ends or needs input,
or after 10 minutes. A stream sends the task, then changes, and closes on the same condition. The same `messageId`
from the same client makes one task.

Not supported: push notifications, extended card, signed cards, file parts from a client, `referenceTaskIds`. A new
`contextId` is a name of the client's own, per client and publication: the same name used by another is another
context, and no answer depends on it. Core keeps it under an id of its own. A new
task in an existing `contextId` is grouped with it but does not continue the earlier agent's session.

## 5. Checks

`cargo test --test a2a`: two scenarios over raw HTTP (authentication, separation, budget, cancel, publication rules)
and one with the official Python SDK client (`core/tests/interop/a2a_client.py`, `GRIMOIRE_A2A_INTEROP_PYTHON`).
The provider in them is the synthetic fixture: **no run with a real CLI provider has been made.**

## 6. A publication that names a thread

For a client that should reach one running conversation (for example a project manager's thread) and not
a new isolated agent:

```
POST /a2a/publications { "name": "pm", "description": "The project manager", "targetThreadId": "<thread>" }
```

### 6.1 Trust boundary

What turning this on means. The code does not decide for the person whether this is acceptable, and no
acceptance is recorded by Core: publishing and admitting (Core's token) are the only acts it asks for.

- Text from outside starts turns of a thread the person uses, **with the permissions that thread already
  has** (`full_access` excepted). There is no permission ceiling.
- In such a turn the agent can do what it can do in any other: read files, run commands, use its tools,
  delegate. Delegated work runs with the settings of delegation, not under any limit set for the client.
- **Neither the header that names the sender nor the `> ` marks authorize or prevent anything.** They tell
  the model where words came from. A model may still follow them.
- Revoking the client or removing the publication stops the client's own tasks and a turn running for
  one. It undoes nothing already done and **does not cancel delegated work**.
- Nothing is on until the three steps of §2 are taken; no publication names a thread by default.

Before admitting a client the person should have accepted each point above for that thread and client,
and chosen a thread whose mode, folder and tools they would let that client influence.

The thread must be bound to an agent (`PUT /a2a/threads/{id}/agent`). `roleId`, `providerId`,
`permissionMode`, `model`, `reasoning` and `workingFolder` are refused with it: the thread runs as it
does anyway. A publication changes from one kind to the other only after it is removed.

**Admission does not follow a name.** Publishing a name for a thread it did not name before (a new
publication, or another thread) and removing a publication that names a thread take that name from every
client's admission; a client is admitted again with `POST /a2a/clients`. Naming another thread also cancels
the open tasks sent to the one before.

**A thread that takes nothing.** A thread that would run with `full_access` (whatever `allowFullAccess`
says), is retired (deleted or archived) or whose agent is archived:

- cannot be published (`thread_full_access`, `unknown_thread`);
- refuses new tasks and messages (503), while a repeat of one already taken is still answered;
- fails what waits on it, at the wake or when the thread is retired. The client reads
  `metadata.grimoire.failureReason` (`thread_full_access`, `thread_retired`, `wake_refused`); the person
  sees the same reason on the task, and `GET /a2a/publications` shows `unavailable`.

The mode is judged from what Core keeps for the thread and its agent's profile. A thread changed to
`full_access` while a turn for a client is already running keeps that turn.

**This gives the client more than §3 says. Admit one only as a decision of that weight.** There is no
permission ceiling: text from outside is read by a thread with the permissions it already has. What limits it:

| Limit | How |
|---|---|
| Where | The one thread. The client names no thread, agent or folder |
| What the thread is told | The message is from an external client, grants no authority, its sender and when it was sent (Core's clock). Each line of the client's words starts with `> `, so none passes for Core's. This marks them; it does not make a model obey |
| What the client sees | Only the tasks it made through this publication; what the agent said with `report_task` on them. **That free text is not filtered**: paths or anything else the agent writes reach the client. Only Core's own token is removed |
| Repeats | The same `messageId` is the same task; with other content it is refused (409) |
| Budget | `maxOpenTasks`, `maxTasksPerDay` (this client's tasks here), `deadlineSeconds` (86400 unless given) |
| Stopping | The client cannot cancel. Removing the client or the publication cancels its open tasks, which stops a turn running for one. Work the agent delegated in such a turn is not canceled: it goes on, and the person stops it if it should not |

The state of a task says what Core did, not what the agent understood: `SUBMITTED` no turn yet (a busy
thread is waited for), `WORKING` a turn was given it, then what the agent reported. A client answers
`INPUT_REQUIRED` by sending a message with that `taskId`; a new message without it is another task and
counts against `maxOpenTasks`. An agent that ends
its turn without reporting is resumed like any other, and in the end the task fails as stalled.

Delegations made in a turn woken for such a task belong under it. The thread's other turns are not
affected by its open tasks.

### 6.2 After a client or publication is removed

| What | Then |
|---|---|
| The client's open tasks | `CANCELED`; a turn running for one is stopped |
| Work the agent had delegated under one | Goes on, may finish, and reports to the agent, not to the client. The person stops it |
| The client's token | Client removed: refused (401). Publication removed: that name is refused (404) |
| What the thread already did or wrote | Stays |

### 6.3 Admission audit

For publications that name a thread only, Core adds a row per request that asks for something to be done
(send, stream, cancel), in the table `served_audit`: time, publication name, client name, thread id, task
id (only one of that client's own) and an outcome: `accepted`, `follow_up`, `repeated`, or
`refused_not_admitted`, `refused_invalid`, `refused_other_content`, `refused_no_task`, `refused_thread`,
`refused_not_taking`, `refused_budget`, `refused_message_limit`, `refused_waiting`, `refused_cancel`,
`failed`. No token, message text or `messageId`. An accepted request and its row are one transaction: if the
row cannot be written the request is not taken. A refusal whose row cannot be written stays refused.

`GET /a2a/publications/{name}/audit?after=<seq>` (Core's token) answers 200 rows with `nextAfter`, each with
the task's state and failure reason **as they are now**; the row itself records admission, not the result.

Why a new table: a task row has the client, thread, time and state, but the publication name is only inside
a hash, publications are overwritten when republished, and refusals were written nowhere.

Limits:

- Not recorded: reads (`tasks`, `tasks/{id}`, `:subscribe`), requests whose token names no client (a revoked
  client's among them), a body over the size limit, publish/admit/remove by the person.
- Append only by database triggers. Whoever can open the file can drop them; this is not tamper proof.
- **Not bounded and never pruned.** An admitted client that keeps asking adds a row each time, refused ones
  too. How much to keep, for how long, and whether to limit the rate is the person's decision and is not
  implemented.

### 6.4 Open question: should a turn started from outside be limited?

Not decided; the behavior today is A. Sizes are estimates from reading the code; B and C are not built.

| Option | Size | Effect and limits |
|---|---|---|
| A. As now: the thread's own permissions | none | The agent stays as useful as ever; the whole of the thread's power is reachable by the client's words |
| B. Lower the mode of turns woken for the client to `read_only` or `workspace_write` | small for the mode alone; larger to also stop delegation and services | Mode alone leaves delegation, so it is not a boundary. Whether a kept provider session honors a lower mode for one turn is unverified. Stopping delegation for one turn needs a per-run limit: today's ceiling is per thread, permanent and inherited, so it cannot be used |
| C. The person sets the limit per publication | B plus a column, a field of `POST /a2a/publications` and its listing | The person chooses for each client; same limits as B |

A related, smaller change that is also not built: require an explicit field at publish (for example
`acceptNoCeiling: true`), so that the acceptance of 6.1 is an act Core records.

A Core from before this runs nothing for such a publication: it is kept with a provider that does not exist.
