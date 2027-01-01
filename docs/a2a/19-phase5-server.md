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
thread is waited for, and so is a thread still at work on another task, which could not be reported on
until then), `WORKING` a turn was given it, then what the agent reported. A client answers
`INPUT_REQUIRED` by sending a message with that `taskId`; a new message without it is another task and
counts against `maxOpenTasks`. An agent that ends
its turn without reporting is resumed like any other, and in the end the task fails as stalled.

Delegations made in a turn woken for such a task belong under it. While such a task is open, every turn
Core starts on the thread is held to the limit, also one about something else (§6.4).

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
- Of refusals (`refused_*`, `failed`), at most 1,000 rows are added per client and publication in any 24
  hours; then one row `refused_more_not_recorded` says that more were left out, and the requests are refused
  as before. `accepted` and `follow_up` are always written. `repeated` is one row per task in 24 hours; the
  further ones are counted on it (`count`, `lastAt`), kept in `served_repeats` so that no row is changed. A
  repeat names a task of the client's, so these rows are bounded by the tasks it may make. The figure is a
  proposal.
- **Nothing is pruned.** The table grows with every client and day.

**Proposal for retention and limits (none of it is built, each figure is the person's to decide):**

| What | Proposal |
|---|---|
| How long rows are kept | 90 days. Removing them means replacing the delete trigger with one that allows only old rows |
| How many rows | 100,000 in all; at that point refuse new requests rather than take one that cannot be recorded |
| Repeated refusals | One row per client and outcome per minute, with a count, in place of one per request |
| Request rate | 60 requests a minute per client at the listener, answered 429 beyond |

### 6.4 The permission limit

A permission mode the person sets per publication, in the words publications and the permission ceiling
already use. Core adds no permission and no approval with it; it only takes away.

**Where it is decided**

A turn starts in two places, and both ask the same code (`a2a_serve::limit`): where a run is created because
Core or a caller asked for one (`admit_run`), and where a provider process begins a turn by itself
(`inherit`). A run created there is held unless it was asked for through `POST /threads/{id}/runs`. The
other rows Core writes into `runs` (the fixture run and a queued child of `/fixtures/threads/{thread}/children`) start no
provider, and the migration only copies old ones.

**Held**

- Every turn Core starts on a thread while a client's task sent to that thread is open, also one still
  waiting for its turn, and whatever the wake is about: a hold released, a registered wake, a task.
- A wake registered, or a hold placed, on the thread while such a task was open, also if the task has ended
  since.
- A turn about a task sent by a client, or delegated under one, or made from a held turn: its dispatch, a
  released hold of it, a wake of a thread that is doing it.
- A turn the provider process begins by itself after a held turn, or while or after background work that a
  held turn of the same session started.

**Not held**

- A run asked for through `POST /threads/{id}/runs`. Core takes it as the person's own, whoever holds the
  token and asks, also one that answers a question of a client's task, and also while a client's task is open.
- A turn the process begins by itself after a person's turn with no held work of that session running or just
  ended, and what it reports of held background work inside a person's turn. This holds also while a client's
  task is open: the process keeps the mode it was started with.
- A hold or wake that arrives when no client's task is open on the thread and that is about no held task. This
  includes a thread's wake about work delegated under a client's task that has since been reported, failed,
  cancelled or withdrawn, when it is not a release of a hold on that work.
- A turn dispatched for another task on a thread that is also doing delegated work under a client's task.
  (A task sent to the thread itself holds it: the first list.)
- Work that already existed, including what a held turn says to it (`message_task`), and a task made while no
  held turn runs on the maker's thread and that stands under no held task.

**What the exceptions are not for**

- The turns under "Not held" are exceptions of how the limit is applied, not a way to give an external request
  more. Neither a client, an agent acting for one nor an integration may use them to carry on that request
  with more than its limit: **what continues an external request is to be held to the limit**.
- A turn or a piece of work that the person has authorized by itself, independently of any external request,
  is not that request and is not meant to be limited by it. Core does not yet tell the two apart everywhere
  (6.5, A).
- Not measured, inferred from the code: work that a held turn starts through the Task service's own tools (a
  plan, an attempt) may not be held, since such a task names no requesting thread. With `read_only` the tools
  that change something are refused.

**How it holds**

- The mode of a run is the lesser of what it would have had and the limit (`read_only` <
  `approval_required` < `workspace_write`). A limit above the thread's mode gives it nothing.
- A turn held to a limit starts no managed service, as under the ceiling: a service is any command, run with
  nobody asked. Delegation is allowed, and every task made while such a turn runs is held to the same
  limit, wherever it stands in the tree.
- A turn held because a task is open on the thread may be about something else of the person's. It is held
  all the same, and its delegations with it.
- The following is for a client's work only: a wake that resumes a client's task or work under it, is
  released from a hold on one, or is joined to one. **Every other wake that cannot start for this reason
  waits as long as the work runs, with no reason, as it did before**, also on a thread a publication names
  and also when a client's task was open as it was registered (its turn is still held to the limit). Core
  cannot tell whether such a wake is about the client's request: one registered by itself to carry that
  request on waits the same way, and the client's task is then bounded only by its deadline.
- A thread's wake that cannot start because background work of the thread runs with other settings waits
  with the reason `waiting_for_background_work`, shown on the wake, on the task it is about
  (`metadata.grimoire.waiting`) and in `GET /a2a/publications` (`waiting`). After **one hour** from the first
  such refusal it ends `failed` with `background_work_timeout`; the time starts again once no background
  work is running. A client's open task the wake was about fails with it only where nothing else would carry
  the task on: it is working, with no hold, open question or approval, other wake, dispatch, turn or open
  delegated work. Where something else did, and that is gone too (a completion notice that used up its
  tries, say), the task fails with the same reason after ten minutes of having nothing, also while the
  background work goes on. Once that work has ended, Core's own stall handling may schedule a turn for the
  task, which then counts as something carrying it. A task's dispatch kept back the same way shows the same, and after its tries (minutes, not the
  hour) the client's task fails with `background_work_timeout`. The background work is not stopped. Nobody is
  notified beyond these places.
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
it only for a client that is meant to have work done:

| Client | Proposed limit | Why |
|---|---|---|
| Asks and reads answers | `read_only` | Nothing is changed |
| Has work planned with the person answering each step | `approval_required` | Every change is asked |
| Has work done unattended in the project's folder | `workspace_write`, only after the two above were used | Changes without asking, inside the folder |

With `maxOpenTasks` 2, `maxTasksPerDay` 20 (the default is 50) and `deadlineSeconds` 86400.

A Core from before this runs nothing for such a publication: it is kept with a provider that does not exist.

### 6.5 Record of the design agreement, and conditions before use

**Agreed, as a design:** a required limit on each such publication; the least permission that does the work;
off unless turned on; an audit of metadata only; revocation told apart from work already delegated; and the
limit's scope being only what 6.4 lists, with its exceptions written out.

| | |
|---|---|
| By whom | The integration PM |
| When | 2027-01-01 23:12 JST |
| Recorded in | Request `REQ-B-20270101-minimal-connection-next`, of the PM's records (not in this repository) |
| **Scope** | **Merging the code while it stays off. Nothing else** |
| Not covered, each the person's own decision, none given | Turning it on, granting real permissions, issuing a client, deployment, listening, real models |

The integration PM's agreement is **not the person's agreement**. Whether the person's is also needed for the
merge is for the owner's review to say. This record does not say that the permission boundary holds in real
use, and it changes no condition of testing or of review of the current head.

**Before it is turned on.**

- **A. Do not keep limiting work the person authorized independently,** while an external task is open or
  after it has ended. **Partly met.** What the person delegates from a turn of their own (`POST
  /threads/{id}/runs`) is not held, also while a client's task is open, and the held work is listed in
  `GET /a2a/publications` (`heldWork`; it is listed under an active publication only, so removing one hides
  the work that stays held). Not met: a task delegated from a turn that was held only because a
  client's task was open **stays held for good**, whatever it is about; the person can cancel it and delegate
  it again from their own turn. Core cannot tell by itself whether such a turn carried on the client's
  request, so lifting the limit on it would widen what an external request may do. A release by the person
  (with Core's token) is possible to build; **it changes the permission boundary and is not decided**.
- **B. Show why a wake is waiting, and do not leave it.** **Partly met:** for the wait on background work
  of wakes that Core can tie to a client's task (6.4). Not for other wakes, also ones registered while a
  client's task is open, and not for other waits (a busy thread, settings or a folder not available). A real
  connection must not count a wait, or a message not received, as a success.
- How long the audit is kept, and limits on the resources it and the requests take (6.3).
- The actual limit for each publication (none is decided; see "Values" in 6.4 for a proposal).
- The state of the real project manager's thread: it was not looked at. One that runs with `full_access`
  takes nothing.
