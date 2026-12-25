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
