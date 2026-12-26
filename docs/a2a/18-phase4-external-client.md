# 18. Phase 4: delegating to external A2A agents

Status: implemented, awaiting review. The person authorized Phases 4 to 6 to be built in one go on 2026-12-25 and
reviewed as pull requests; the decisions below were made during that work and are open to that review.

## 1. What it does

A person registers an external agent in Settings, Delegation (managed tasks). A role note allows delegating to it
with a `spawn` rule, and `delegate_task` then works as it does for a local agent:

```yaml
spawn:
  - role: a2a:reviewer
    max: 2
```

The external task is an ordinary Grimoire task. Its status, artifacts, questions, failure and cancellation go
through the same Task Manager, so notification, wake, groups, dependencies, routing and budgets apply unchanged.

## 2. Decisions

| # | Decision | Why |
|---|---|---|
| 1 | HTTP+JSON binding, protocol 1.x only | ADR-009. A card without such an interface is refused at registration |
| 2 | Own minimal client over `reqwest` (rustls), not `a2a-lf` | Core needs five calls; the SDK brings server, gRPC and more. The interoperability tests use the official Python SDK as the independent peer instead |
| 3 | Registration is a person's operation (Core's token). A role note only names an agent | A note can be edited by an agent with write access; if a note could add an address, it could send task text anywhere |
| 4 | A secret is referenced (`file:` path, or `env:GRIMOIRE_CORE_A2A_*`), never stored, and sent only to the origin of the card the person named. No redirects are followed | `GRIMOIRE_CORE_*` variables are removed from provider processes |
| 5 | `https`, or `http` to this computer. Other `http` needs `allowHttp` at registration (operator API only) | |
| 6 | The agent's own record is the truth. An SSE event only says "read the task"; polling (1 s to 30 s) covers a lost stream | A2A events carry no id or sequence number |
| 7 | A send of unknown fate is never repeated. Core reads the task (or lists the context) for the message id after 60 s; if it cannot be found, the task fails `delivery_unknown` and a person is told | A2A defines no idempotent send (ADR-013) |
| 8 | A send that certainly did not leave is retried with back-off; unreachable for 1 h alerts a person, for 24 h fails `remote_unreachable`. No external task stays open beyond 7 days | No task is left open forever |
| 9 | External content is data: the requester's wake context and `get_task` say so. Parts are bounded and stripped of metadata; `url` parts are kept as references and never fetched by Core | Prompt injection, SSRF |
| 10 | No provider, model or reasoning choice for an external delegation, and the "without approvals" check does not apply: nothing runs on this computer | |
| 11 | A task keeps the address and credential it was given under. Removing the agent, or registering it again with another of them, fails its open tasks here; they are only read and canceled, over there, with what they were given | A registration change must not send work or a credential to somebody else |
| 12 | After a task ends here: find it if a send's fate is unknown, cancel, and wait to be told it ended. What cannot be confirmed is said to a person | A cancel that was only accepted is not a stop |
| 13 | HTTP 408, 425, 429 and 5xx leave a send's fate unknown | None of them proves the request was not taken |

**Removing an agent.** What was given to it is still looked up and canceled, at the address and with the credential it
was given under. Where the credential has leaked and must not be used again, first make it unreadable (delete the file
or unset the variable) and revoke it at the agent, then remove: no request is made with it, and after the retries a
person is told that the end is not confirmed. A send already under way when the agent is removed cannot be taken back.

**What a person sees.** The turn that wakes the requester is drawn as a card per external task, from a
snapshot Core keeps with that run (`external` on the thread's background runs: the first 4,000
characters of the answer). "Show all" reads the task from Core (`GET /a2a/tasks/{id}`). Only the message the snapshot was made from
(`messageId`) completes the card; a later message, and the artifacts, are shown as the task's present. The card is
never sent to a model. A wake that does not happen (a `manual` group) draws none.

## 3. Not done

* OAuth 2, OpenID Connect and mTLS. Bearer tokens and API-key headers only.
* Push notifications (webhooks): Core has no public address to receive them.
* Signed Agent Cards are not verified. The card is trusted as far as the TLS connection it came over.
* The `AUTH_REQUIRED` state escalates to a person; there is no in-band credential exchange.
* JSON-RPC and gRPC bindings.

## 4. Checks

* `cargo test --bins`: the failure rules with a scripted remote (`core/src/a2a_remote/tests.rs`).
* `cargo test --test a2a`: four scenarios against an agent built on the official Python SDK
  (`core/tests/interop/a2a_agent.py`). They need `GRIMOIRE_A2A_INTEROP_PYTHON` to name a Python with
  `a2a-sdk[http-server]` and `uvicorn`, and print `skipped` without it. Run with `a2a-sdk` 1.4.1.
