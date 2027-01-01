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
POST /a2a/publications { "name": "pm", "description": "The project manager", "targetThreadId": "<thread>",
                         "maxPermissionMode": "read_only" }
```

`maxPermissionMode` is the **permission limit** (§6.4) and is required: `read_only`, `approval_required` or
`workspace_write`. There is no default; without a limit nothing is taken.

### 6.1 Trust boundary

What turning this on means. The code does not decide for the person whether this is acceptable, and no
acceptance is recorded by Core: publishing and admitting (Core's token) are the only acts it asks for.

- Text from outside starts turns of a thread the person uses, with its conversation, folder and tools.
  Their mode is the lesser of the thread's own and the publication's limit; `full_access` takes nothing.
- The limit is a permission mode, as Core's provider enforces it. It is not an operating-system boundary,
  and it does not narrow what the thread may read, its tool servers, or its task tools.
- **Neither the header that names the sender nor the `> ` marks authorize or prevent anything.** They tell
  the model where words came from. A model may still follow them.
- Revoking the client or removing the publication stops the client's own tasks and a turn running for
  one. It undoes nothing already done and **does not cancel delegated work**.
- Nothing is on until the three steps of §2 are taken; no publication names a thread by default.

Setting the limit is the person's explicit acceptance of it; Core asks for no other. Before admitting a
client they should choose a thread whose folder, memory and tools they would let that client influence.

The thread must be bound to an agent (`PUT /a2a/threads/{id}/agent`). `roleId`, `providerId`,
`permissionMode`, `model`, `reasoning` and `workingFolder` are refused with it: the thread runs as it
does anyway. A publication changes from one kind to the other only after it is removed.

**Admission does not follow a name.** Publishing a name for a thread it did not name before (a new
publication, or another thread) and removing a publication that names a thread take that name from every
client's admission; a client is admitted again with `POST /a2a/clients`. Naming another thread also cancels
the open tasks sent to the one before.

**A publication that takes nothing.** Where the thread would run with `full_access` (whatever
`allowFullAccess` says), is retired (deleted or archived) or its agent is archived, where its provider
cannot be held to a limit, or where no limit is set:

- it cannot be published (`thread_full_access`, `unknown_thread`, `permission_limit_not_enforced`,
  `missing_permission_limit`);
- it refuses new tasks and messages (503, with the code in the error's `metadata.grimoire.reason`:
  `thread_full_access`, `thread_retired`, `permission_limit_unset`, `permission_limit_not_enforced`), while a
  repeat of one already taken is still answered;
- what waits on it fails, at the wake or when the thread is retired. The client reads
  `metadata.grimoire.failureReason` (the codes above or `wake_refused`); the person sees the same reason on
  the task, and `GET /a2a/publications` shows `unavailable`.

The mode is judged from what Core keeps for the thread and its agent's profile. A thread changed to
`full_access` while a turn for a client is already running keeps that turn.

**This gives the client more than §3 says. Admit one only as a decision of that weight.** What limits it:

| Limit | How |
|---|---|
| Where | The one thread. The client names no thread, agent or folder |
| How much | The publication's permission limit (§6.4) |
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
| Work the agent had delegated under one | Goes on, may finish, and reports to the agent, not to the client. The turns Core starts for it keep the limit (6.4 says which, and which not). The person stops it |
| The client's token | Client removed: refused (401). Publication removed: that name is refused (404) |
| What the thread already did or wrote | Stays |

### 6.3 Admission audit

For publications that name a thread only, Core adds a row per request that asks for something to be done
(send, stream, cancel), in the table `served_audit`: time, publication name, client name, thread id, task
id (only one of that client's own) and an outcome: `accepted`, `follow_up`, `repeated`, or
`refused_not_admitted`, `refused_invalid`, `refused_other_content`, `refused_no_task`, `refused_thread`,
`refused_limit`,
`refused_not_taking`, `refused_budget`, `refused_message_limit`, `refused_waiting`, `refused_cancel`,
`failed`; and `maxPermissionMode`, the publication's limit at that time. No token, message text or
`messageId`. The rows are of what the client asked. Work the thread does otherwise, and what is delegated,
is not in them. An accepted request and its row are one transaction: if the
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

### 6.4 The permission limit

A permission mode the person sets per publication, in the words publications and the permission ceiling
already use. Core adds no permission and no approval with it; it only takes away.

**Which turns are held to it**

| Held to the limit | Not held |
|---|---|
| A turn Core wakes for a task a client sent | The person's own turns on the same thread, also one that answers a question of such a task |
| A turn Core wakes for work delegated under such a task, at any depth, and one that tells of that work | Work that already existed, including what a limited turn says to it (`message_task`) |
| A turn Core wakes after a hold is released, where the hold was placed during a limited turn or on such a task | A hold placed while no turn runs on a thread that is then doing no such task, and a wake registered for a thread that is about none |
| A turn the provider process begins by itself after a limited turn, or while or after background work a limited turn of the same session started, whether or not the task has ended | What the process reports of that work inside a turn the person started |

- The mode of a run is the lesser of what it would have had and the limit (`read_only` <
  `approval_required` < `workspace_write`). A limit above the thread's mode gives it nothing.
- A turn held to a limit starts no managed service, as under the ceiling: a service is any command, run with
  nobody asked. Delegation is allowed. What is delegated from it by the task's requester or assignee is
  under the task and so under the limit, also after the task was reported. An agent that is neither, woken
  by such a release, runs within the limit, but what it delegates is not under the task.
- Only providers Core can hold to the ceiling are taken (Claude, and the synthetic fixture). Others are
  refused (`permission_limit_not_enforced`), also for delegated work; a wake of a thread that cannot be
  held ends as failed.
- A task keeps the limit it was taken under after the client or publication is removed. Publishing the
  same name again with a lower limit lowers it for the tasks already taken, and it stays lowered; a higher
  one changes nothing for them.
- **Lowering does not change a turn that is running**, and the turns a provider process begins by itself
  have the mode of that process. Cancel the run or the task to stop it.
- What was checked is the synthetic providers of the tests. No real provider process was run against it.

**Values.** Core suggests none and has no default. As a proposal for a project manager's thread: start with
`read_only` (it reads and answers; it changes nothing itself and neither does what it delegates), and raise
it only for a client that is meant to have work done.

A Core from before this runs nothing for such a publication: it is kept with a provider that does not exist.
