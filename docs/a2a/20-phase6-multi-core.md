# 20. Phase 6: several Cores, recovery, performance

Status: implemented, awaiting review.

## 1. Several Cores

No new protocol between Cores: one serves its agents ([19](19-phase5-server.md)) and the other registers them as
external agents ([18](18-phase4-external-client.md)). Tasks on the other Core are ordinary tasks here, so local and
remote work mix in one group, depend on one another and notify the requester in the same way.

To connect Core A to Core B:

1. On B: listen, publish, admit a client for A (19 §2). Reaching another machine needs a TLS proxy or tunnel to B's
   loopback listener, and `GRIMOIRE_CORE_A2A_PUBLIC_URL` set to its address.
2. On A: put B's token in a file, then find what B serves to it and register what you want:

   ```
   POST /a2a/remote-agents/discover { "url": "https://b.example", "auth": { "type": "bearer", "secret": "file:..." } }
   POST /a2a/remote-agents          { "name": "b-reviewer", "cardUrl": "<cardUrl>", "auth": { ... } }
   ```
3. Allow it in a role note: `spawn: [{ role: a2a:b-reviewer }]`.

`GET /agents` on a listener is a **Grimoire extension**; A2A defines no listing. Discovery registers nothing, and
only cards of the origin the person named are offered.

Each Core keeps its own database and its own authority. Nothing is replicated: B knows a task and its client, not
A's tree, groups or people.

## 2. When something stops

| What | What happens |
|---|---|
| A stops | On start it reads each open external task again. Nothing is sent again |
| B stops | A concludes nothing from silence. It retries with back-off, alerts a person after 1 h, fails the task `remote_unreachable` after 24 h |
| B restarts during a turn | B's run is lost; B resumes the task itself after its 30 s back-off (the ordinary recovery limits), and A follows |
| A send's fate is unknown | A looks for the message on B and never sends it again (18, decision 7) |
| A revoked client, a removed publication | B cancels the open tasks. A's next call is refused and, after the grace period, fails the task and tells a person |

## 3. Performance

PERFORMANCE_PLACEHOLDER

## 4. Optimization and legacy cleanup: what was not changed

* **Event processing.** The measurement gave no reason to change it. With no external task open the new worker reads
  one small indexed query a second and makes no network call.
* **Context.** Wake context was already bounded (12); external results go through the same limits.
* **Legacy notification.** Not removed. `thread` mode is still the setting a person gets until they choose managed
  tasks ([17](17-integration-plan.md)), so its notices are in use. Removing them is a product decision.

## 5. Checks

`cargo test --test a2a`: two Cores with discovery, a remote task and a local task depending on it; and a remote task
across a restart of each Core. The provider is the synthetic fixture, and both Cores were on one machine over
loopback: **neither a second machine nor a TLS proxy has been tried.**
