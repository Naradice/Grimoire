# 01 - A2A Specification Analysis

Status: Phase 0 draft, 2026-12-18. Not yet reviewed by a person.
Source plan: `Support-A2A/Grimoire A2A Integration.md` v0.1 (in the notebooks vault).

## Provenance

| Item | Value |
|---|---|
| Spec page | https://a2a-protocol.org/latest/specification/ - states "Latest Released Version 1.0.0" |
| Normative source | `specification/a2a.proto` in https://github.com/a2aproject/A2A (spec section 1.4 makes the proto normative) |
| Newest GitHub release | v1.0.1, changelog dated 2026-05-26. The spec page is one patch behind it |
| Earlier releases | 0.3.0 (2025-07-30), 0.2.6 (2025-07-17), 0.1.0 |
| Read on | 2026-12-18 |
| Rust SDK | https://github.com/a2aproject/a2a-rs (published as crate `a2a-lf`), Apache-2.0, targets A2A v1 |

How it was read: the proto and the first and last parts of the spec page were read as published text.
The middle of the spec page (including section 7, Authentication and Authorization, and part of 4.6, Extensions)
was only summarized by the reading tool. Items marked **(unconfirmed)** need a second reading before
Phase 4. `latest` moves, so everything below is pinned to 1.0 (see ADR-001).

## What 1.0 defines

**Versions.** 1.0 is a breaking change from 0.3: enums are ProtoJSON strings, the `kind` discriminator is
gone, `canceled` is spelled American, `final` was removed from the status update event, push configs were
merged, `tasks/list` was added, the package is `lf.a2a.v1`. A client sends the `A2A-Version` service
parameter (`Major.Minor`); an unsupported value yields `VersionNotSupportedError`. An empty value is
treated as 0.3 **(summary)**. Each interface in an Agent Card declares its own `protocolVersion`.

**Task state** (proto, `TaskState`), JSON spelling is the enum name:

| Value | Class |
|---|---|
| `TASK_STATE_SUBMITTED` | active |
| `TASK_STATE_WORKING` | active |
| `TASK_STATE_INPUT_REQUIRED` | interrupted |
| `TASK_STATE_AUTH_REQUIRED` | interrupted |
| `TASK_STATE_COMPLETED` | terminal |
| `TASK_STATE_FAILED` | terminal |
| `TASK_STATE_CANCELED` | terminal |
| `TASK_STATE_REJECTED` | terminal |

The spec names the classes (terminal, interrupted) but, as far as read, gives no transition table.
The transition table in doc 05 is therefore a Grimoire definition, not a standard one.

**Messages.** `Message{messageId (client-made), contextId, taskId, role (ROLE_USER|ROLE_AGENT), parts,
metadata, extensions, referenceTaskIds}`. `Part` is one of `text`, `raw` (bytes), `url`, `data` (any JSON),
with `mediaType`, `filename`, `metadata`. A client must not supply a `taskId` for a new task: the server
creates `Task.id`. `contextId` is server-assigned when absent and opaque to the client. If both ids are
sent they must match.

**Artifact.** `artifactId` (unique within a task), `name`, `description`, `parts` (at least one),
`metadata`, `extensions`.

**Agent Card.** `name, description, supportedInterfaces[] {url, protocolBinding, protocolVersion, tenant},
provider, version, documentationUrl, capabilities {streaming, pushNotifications, extendedAgentCard,
extensions[]}, securitySchemes, securityRequirements, defaultInputModes, defaultOutputModes, skills[]
{id, name, description, tags, examples, ...}, signatures (JWS, JCS-canonicalized), iconUrl`. Discovery:
`/.well-known/agent-card.json` (`agent.json` is the pre-0.3 name). An authenticated extended card is
available through `GetExtendedAgentCard` when `capabilities.extendedAgentCard` is true.

**Operations.** `SendMessage`, `SendStreamingMessage`, `GetTask`, `ListTasks`, `CancelTask`,
`SubscribeToTask`, four push-notification-config operations, `GetExtendedAgentCard`. Streaming responses are
a oneof of `task`, `message`, `statusUpdate` (`TaskStatusUpdateEvent{taskId, contextId, status, metadata}`)
and `artifactUpdate` (`TaskArtifactUpdateEvent{taskId, contextId, artifact, append, lastChunk, metadata}`).
A blocking `SendMessage` returns at a terminal or interrupted state.
The proto declares `SubscribeToTask` as GET and the HTTP section of the spec says POST: an internal
inconsistency to settle against a real peer in Phase 4.

**Bindings.** JSON-RPC, gRPC and HTTP+JSON, declared per interface; `protocolBinding` is an open string,
so a deployment can add its own. Push notifications are plain HTTP POST webhooks.

**Authentication.** Declared in the card (`apiKey`, `http`, `oauth2` with authorizationCode,
clientCredentials, deviceCode, `openIdConnect`, `mtls`); the server must not reveal whether a resource
exists to an unauthorized caller. In-task authentication and the use of `AUTH_REQUIRED` **(unconfirmed,
section 7 not read)**.

**Extensions.** Declared in `capabilities.extensions` with `{uri, description, required, params}`;
requested per call with the `A2A-Extensions` parameter; messages and artifacts carry an `extensions` URI
list. A required extension the peer lacks is an error **(summary)**.

## What 1.0 does not define

As far as read, the specification has **no** notion of: scheduling or wake-up of an agent, task
dependencies or ordering, task groups, synchronization of several tasks (`all`/`any`), execution budgets,
retry policy, delegation depth limits, roles, or agent run state. `contextId` groups related tasks and
messages but has no defined group semantics; `referenceTaskIds` only points at other tasks as context.
Waiting is done by a blocking `SendMessage`, polling `GetTask`, `SubscribeToTask` or a push webhook.

Consequence: Sections 5.5 (Scheduler), 6.1 (wake-up table), 6.4 (synchronization), 7 (collaboration
policy), 8 (Role Policy) and the Agent execution state of the plan are **Grimoire design**, not A2A. They
must never be labelled A2A features in code, docs or an Agent Card.

## Differences from the plan text

| Plan says | Specification says | Proposed fix |
|---|---|---|
| Task states `submitted`, `working`, `input-required`, `auth-required`, `canceled`... (lowercase, hyphenated, plan 5.3) | 1.0 uses `TASK_STATE_*` enum names. The hyphenated lowercase form is 0.3 JSON. `canceled` is correct in both | Use `TASK_STATE_*` on the wire; the plan's short names are display labels only |
| Plan 5.3: states "to be fixed in Phase 0" | Fixed: 8 states plus `UNSPECIFIED`, 4 terminal, 2 interrupted | ADR-001 |
| Plan 12 / 15: "merge to `master` is forbidden" | The repository's default branch is `main` | Read as `main`; see AGENTS.md branch rules |
| Plan 6.1 table lists "Progress Update", "Artifact Update" as events | These are `statusUpdate` (with a message) and `artifactUpdate` stream events | Map them; "Progress Update" is a `statusUpdate` in `WORKING` carrying an optional message |
| Plan 8.4: Agent Card from Role Note | Card fields exist as listed above; `skills[].tags` is required | Role note needs a way to supply tags, or the generator derives them |

## Open specification questions

1. Pin 1.0.0 (spec page) or 1.0.1 (newest tag)? Phase 0 proposes pinning the **proto at tag v1.0.1** and
   recording any prose that disagrees.
2. Section 7 and 4.6 need a full read before Phase 4/5 design is frozen.
3. `SubscribeToTask` HTTP method (GET vs POST).
4. Whether `a2a-lf` is published at a version matching the pin: crates.io returned no content, so its
   latest version and publish date are unconfirmed.
