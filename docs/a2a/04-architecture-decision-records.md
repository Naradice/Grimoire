# 04 - Architecture Decision Records

Status: all ADRs are **Proposed** until a person reviews Phase 0. Date: 2026-12-18.

## ADR-001 - A2A protocol version

**Decision.** Target A2A **1.0**, with the proto pinned at tag `v1.0.1` and the spec prose of 1.0.0. Do not
implement 0.3 (a 0.3 peer is out of scope until a need appears; it differs in enum spelling, `kind`,
card path and method names). Record the pin in `core/` as a constant and in the Agent Card.
**Why.** 1.0 is the released line; the Rust SDK targets it; the plan's lowercase names are the 0.3 form.
**Consequence.** Wire state names are `TASK_STATE_*`. Revisit if a peer in Phase 4 only speaks 0.3.

## ADR-002 - Internal data model

**Decision.** Core keeps Rust types that mirror the A2A 1.0 `Task`, `TaskStatus`, `Message`, `Part`,
`Artifact` and the two update events, serialized as ProtoJSON. Grimoire-only data (requester thread, serving
thread, group, budget, policy outcome, wake decisions) lives in **separate columns and tables**, never in
A2A field meanings. Where a standard object has a `metadata` map, Grimoire keys are namespaced
`grimoire.*` and are stripped or filtered at the remote boundary.
**Why.** The plan's rule: standard fields keep their meaning; extensions are explicit.

## ADR-003 - Protocol and transport separation

**Decision.** A Rust trait (working name `AgentEndpoint`) with the operations `send_message`, `get_task`,
`list_tasks`, `cancel_task`, `subscribe`, and a stream of the two update event types. Implementations:
`LocalEndpoint` (direct call into the Task Manager, no serialization, no socket) and, later,
`RemoteEndpoint` (A2A over HTTP+JSON, then JSON-RPC). A `ProtocolAdapter` converts between internal rows
and A2A JSON only at the remote boundary.
**Why.** Plan 3.2; Core is a small localhost axum service and must not start a server for local calls.
**Consequence.** The first remote binding is HTTP+JSON/SSE (fits axum, no new runtime); JSON-RPC second;
gRPC is not planned (it would add tonic and protobuf).

## ADR-004 - Local transport

**Decision.** In-process call through the Task Manager API, within one SQLite transaction where a state
change and its event are written together. No HTTP between agents on one Core.
**Why.** Latency, memory, no server (Phase 1 exit criterion).

## ADR-005 - Task and thread relation

**Decision.** `tasks(task_id, context_id, requester_agent, requester_thread, assignee_agent, serving_thread,
state, ...)`. A task is *served by* at most one thread at a time; a thread may serve tasks one after
another; a task survives its thread being closed or crashing. `context_id` is created by Core for the root
request and inherited by delegated tasks. Thread close does not complete a task; turn end does not complete
a task (plan 3.5). A thread can exist without a task (an ordinary chat).
**Open.** Whether one thread may serve several tasks *concurrently* (proposed: no, in Phase 1).

## ADR-006 - Event persistence

**Decision.** New table `task_events(event_id PRIMARY KEY, task_id, seq per task, kind, payload_json,
created_at_ms, source)` in the existing Core SQLite database, written in the same transaction as the task
row. `event_id` is a UUID made by the producer (local) or `(remote_agent, task_id, remote sequence/hash)`
for remote events; `INSERT ... ON CONFLICT DO NOTHING` is the duplicate filter. Out-of-order remote
events are applied by task state rules and, where a terminal state is already recorded, ignored but kept.
The existing `durable_events` is **reused only as the client-facing feed** (a `task_event` type pointing
at `task_events`); it is pruned by retention (`events::prune`) and so cannot be the history.
Retention of `task_events`: kept while the task is non-terminal and for a configurable period after
(proposal: 30 days, matching the inbox rule), then compacted to the terminal summary.
**Why.** Plan 5.4 asks for reuse where one exists; the existing one lacks ids, task keys and retention
that outlives the feed.

## ADR-007 - Agent identity and Agent Card

**Decision.** A logical `agent_id` (stable string, e.g. a role slug plus a vault-scoped id) is distinct from
thread id, provider session id and endpoint. Local agents extend the existing Core `agents` table;
remote agents are rows with `kind = remote`, card URL, cached card (with ETag) and credentials *reference*
(never the secret). The Agent Card is generated from an **explicit public subset** declared in the role
note (name, description, skills with tags, input/output modes); absent a declaration nothing is published.
System prompt, paths, tools, secrets and policy are never emitted.

## ADR-008 - Where Role Policy lives

**Decision (proposed).** Role notes remain the authoring source (existing frontmatter keeps working). Core
needs the policy at decision time without the plugin, so the plugin **publishes a resolved policy snapshot
to Core** with each thread/run (the snapshot idea already exists in Core as "immutable Run Snapshots").
Core enforces; the plugin does not.
**Open.** `profiles.rs` already models Profile and Role in Core. Whether policy attaches there or to a new
table was not decided because `profiles.rs` was not read in full (doc 02, "Not located").

## ADR-009 - Policy precedence

**Decision.** Two kinds of setting with different rules.
*Constraints* (deny lists, limits, budgets, allowed targets): combined from all layers, the **most
restrictive wins**; a lower layer can tighten, never loosen. *Defaults* (notification, wake-up, sync,
routing): the **most specific layer wins**: Task > Role > Project > Default. Core Security Policy is a
constraint layer that cannot be configured from a vault. Layer order for constraints: Core Security, Project,
Role, Task.
**Why.** Plan 8.3 left "normal vs. mandatory" to Phase 0. This resolves it without a conflict case.

## ADR-010 - Scheduler responsibility

**Decision.** The Scheduler is a Core module with one question: *given a committed event, which agent (if
any) is woken, with what context?* It never decides task state (the agent or transport does) and never
knows a provider. It owns: wake decisions, group/dependency evaluation, budgets and depth limits, retry and
timeout timers, and the "resume or fail" rule for a stopped agent with a non-terminal task. A wake creates a
run with `spawn_source = "task_event"` (the mechanism `background_task` already uses). It is a function over
persisted state plus one timer wheel, not a new process.

## ADR-011 - Provider compatibility

**Decision.** No provider adapter is rewritten. Agents reach the Task API through the existing `grimoire` MCP
tools: `start_thread`, `send_to_thread`, `close_thread` keep their names and arguments and are re-implemented
over tasks; new tools `report_task` (state/progress/artifact) and `get_task` are added. A provider that
cannot call tools gets completion by the old rule (turn end) only under an explicit per-role legacy flag, so
the behaviour is visible, not silent. The A2A concepts are not leaked into provider-specific code.

## ADR-012 - External A2A interoperability

**Decision.** Client first (Phase 4), server second (Phase 5). Remote content is untrusted data: a remote
`Message` or `Artifact` is shown to an agent quoted and labelled, never as instruction; remote agents act
only within a per-agent allowed scope and budget. Authentication uses the card's declared schemes;
credentials stay in the OS-protected store the plugin already uses for tokens (not in vault files).
Exactly-once is not claimed: on unknown remote state Core reads (`GetTask`) and never resubmits.

## Library comparison: `a2a-lf` vs minimal own implementation

| Criterion | `a2a-lf` (official SDK, `a2aproject/a2a-rs`) | Own minimal types |
|---|---|---|
| Spec conformance | Targets v1; tracks the proto; strongest for wire details | Only what we implement; risk of drift |
| Maintenance | 396 commits, 58 open issues, active (version/date unconfirmed) | Ours |
| Dependencies | Workspace includes client, server, tonic gRPC, slimrpc crates; footprint **not measured** | Today's Core deps suffice (serde, axum) |
| Licence | Apache-2.0; compatible subject to a licence review of transitive deps | n/a |
| Memory | Not measured | Smallest |
| Fit for internal transport | Types usable; server/client assume a network transport | Native |
| Future protocol updates | Free if we track releases | Manual |

**Recommendation.** Phase 1 uses **own minimal types** (about a dozen structs; no network). At the start of
Phase 4 run a time-boxed spike: depend on `a2a-lf` with only the core types and client, measure binary size,
RSS and `cargo tree`, and test the SDK's server against our adapter; adopt the types crate if the footprint
is acceptable. The plan said not to presume a library, and the data needed to choose does not exist yet.
