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

How it was read: first pass (2026-12-18) read the proto and parts of the spec page. Second pass
(2026-12-18, after review) read the **whole** spec page (257,811 characters, seven segments) and the whole
proto (47,833 characters) as published text. The "(unconfirmed)" marks of the first pass are resolved in
the section "Full-read findings" below. `latest` moves, so everything is pinned to 1.0 (see ADR-001).
Classification used on this page and in the other documents: **N** = normative A2A statement (MUST/SHOULD/MAY
in the spec or the proto), **G** = Grimoire design decision, **D** = deferred remote-interoperability question.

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
exists to an unauthorized caller. In-task authorization: see "Full-read findings".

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

## Full-read findings (second pass)

Section numbers are those of the spec page. "Silent" and "ambiguous" are stated where the text is.

| Topic | Finding | Class |
|---|---|---|
| AUTH_REQUIRED (7.6.1) | The agent MUST use a Task, MUST set `TASK_STATE_AUTH_REQUIRED` and MUST include a status message saying what authorization is needed. It MUST arrange to receive credentials out of band unless an in-band mechanism was negotiated, SHOULD accept messages to the task while in this state | N |
| AUTH_REQUIRED resume | No resume operation or message format is defined. The "same taskId" continuation is written only for INPUT_REQUIRED (3.4.3) | N, ambiguous -> D |
| Credentials (7.6.3, 7.6.4) | Out of band over a secure channel is preferred; A2A defines no scope, validity or revocation; the state change is not itself authorization | N |
| Unauthorized access (3.3.2, 7.4) | Server MUST authenticate every request, MUST reject missing/invalid credentials, MUST return an authorization error for forbidden access and MUST NOT reveal that an unauthorized resource exists. No A2A-named error exists for authn/authz | N |
| Errors (3.3.2, 5.4) | TaskNotFound -32001 (404), TaskNotCancelable -32002, PushNotificationNotSupported -32003, UnsupportedOperation -32004, ContentTypeNotSupported -32005, InvalidAgentResponse -32006, ExtendedAgentCardNotConfigured -32007, ExtensionSupportRequired -32008, VersionNotSupported -32009; standard JSON-RPC errors -32700..-32603. Payload carries `google.rpc.ErrorInfo` with reason in UPPER_SNAKE_CASE, domain `a2a-protocol.org` (9.5, 11.6) | N. 6.4/6.5 examples use `application/problem+json`, contradicting 11.6 -> D |
| Idempotency (3.3.1) | Get is idempotent. Send Message MAY be idempotent and agents MAY use `messageId` to detect duplicates; **no required duplicate behaviour and no defined response to a duplicate**. Cancel is idempotent per 3.3.1 but 3.1.5 makes a repeated cancel of a CANCELED task an error | N, silent/conflicting -> G (Grimoire sets its own rules, doc 05) |
| Messages to terminal tasks (3.1.1, 3.1.2) | Refused with `UnsupportedOperationError` | N |
| Messages to non-terminal tasks (3.3.3) | Agents MAY accept them | N |
| INPUT_REQUIRED resume (3.4.3) | Client sends a new message with the same taskId (and contextId); mismatched ids MUST be rejected; transition back to WORKING is shown only by example | N, partly ambiguous |
| `referenceTaskIds` (4.1.4, 3.4.3) | Clients SHOULD use it to point at related tasks, agents SHOULD use the referenced tasks; silent on whether they must share a contextId and on unknown references | N |
| Ids (3.4.1, 3.4.2, 4.1.4) | Server MUST generate a unique taskId; server MAY generate a contextId and then MUST return it; `messageId` is made by the message's creator | N |
| **Event identity (4.2, 9.4.2, 11.7)** | **Streamed events have no event id and no sequence number.** `TaskStatusUpdateEvent` has taskId, contextId, status, metadata; `TaskArtifactUpdateEvent` has taskId, contextId, artifact, append, lastChunk, metadata. SSE examples carry no `id:` field and there is no Last-Event-ID resume. Recovery is `SubscribeToTask`, whose first event is a Task snapshot | N |
| Ordering (3.5.2, 3.7) | Within one stream events MUST be delivered in generation order. After a disconnect a client MAY miss status updates. Ordering across tasks, or between stream and push, is not stated | N, silent |
| Push delivery (4.3.3, 13.2) | HTTP POST of a `StreamResponse`; at-least-once delivery MUST be attempted, backoff MAY be used, delivery MAY stop after repeated failures; clients MUST answer 2xx, validate the task id and authenticity; duplicates can occur; ordering of webhook deliveries not stated; agents SHOULD reject private/loopback targets | N |
| Cancel (3.1.5) | "Attempted"; may be refused; `TaskNotCancelableError` for a task already completed, failed or canceled; no "cancelling" state | N |
| ListTasks (3.1.4) | Cursor pagination, page size default 50 (1-100), `totalSize` required, sorted by status timestamp descending, filters contextId/status/statusTimestampAfter/historyLength/includeArtifacts, only tasks visible to the caller | N |
| Tenant (3.1.x, 4.4.6) | Opaque routing id; not defined as a security boundary | N |
| Extensions (4.4.4, 4.6) | `required: true` means a client must understand and comply. A requested version the agent does not support SHOULD be ignored unless the extension is required, then an error MUST be returned and it MUST NOT fall back to an older version. 3.3.4 and 4.6.3 trigger `ExtensionSupportRequiredError` differently | N, ambiguous -> D |
| `SubscribeToTask` verb | Spec 5.3 and 11.3.2: POST. Proto: GET. 1.4 makes the proto normative for objects and messages but does not say the proto's verb mapping is normative | D |
| Version header | Several spec examples still show `A2A-Version: 0.3`; cards show `protocolVersion` 1.0 | D |

### Does any unresolved item invalidate the Phase 1 internal data model?

No. The unresolved items are all at the binding (HTTP verb, error body format, extension errors) or in the
authorization flow. The Phase 1 model needs only: the eight task states, `Message`/`Part`/`Artifact`, task,
context and message identifiers, and the two update-event shapes - all normative and stable in the proto.
The two facts that *do* shape the model are now known: remote events have **no ids or sequence numbers**
(so internal event identity must be Grimoire's own, ADR-016) and A2A defines **no idempotent send**
(so Grimoire must own its duplicate rules, ADR-013). Phase 1 therefore reserves nullable remote-identity
columns and does not depend on any D item.

## Deferred remote-interoperability questions (D)

1. Which `SubscribeToTask` verb a real peer accepts; implement both and observe.
2. Error body format (`ErrorInfo` vs `problem+json`) emitted by real peers.
3. AUTH_REQUIRED resume mechanics; Grimoire will use INPUT_REQUIRED-style "message with same taskId" and
   verify with a peer.
4. Required-extension error behaviour.
5. Pin choice: proto at v1.0.1, spec prose of 1.0.0 (ADR-001). The v1.0.1 changelog was not diffed
   against the 1.0.0 page in Phase 0.
6. `a2a-lf` crate version and publish date (crates.io returned no content).
