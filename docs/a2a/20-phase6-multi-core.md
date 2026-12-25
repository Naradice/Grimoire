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

Measured on 2026-12-25 with `scripts/a2a-core-baseline.ps1 -Runs 8 -IdleSeconds 15` (machine of
[baseline](baseline-2026-12.md)), against `next` at `8ceb351f`, both release builds. Limits: idle working set +10 %,
start +100 ms.

| Build | Start to live, median | Idle working set | Private |
|---|---|---|---|
| `next` before | 537–574 ms | 9.6 MiB | 2.6 MiB |
| Phases 4–6, HTTP client made at start | 538 ms | 11.8 MiB (+23 %) | 3.3 MiB |
| Client made when first needed | 536 ms | 10.9 MiB (+14 %) | 3.1 MiB |
| The same with link-time optimization (shipped) | 572 ms (`next`: 574 in the same pass) | 10.2 MiB (+6 %) | 3.0 MiB |

Both limits are met with the last build. It costs build time: one measured release build took 21 minutes while other
builds and tests were running on the machine. Listening for external clients did not change the idle figure
(10.8 MiB with the listener, 10.9 without, before the optimization). Memory and throughput **with many external tasks
open were not measured.**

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

Results on the head of this phase, with the review fixes merged: `cargo test --bins` 209 passed, 1 ignored;
`cargo test --test a2a -- --test-threads=4` 66 passed; `cargo test --test contract -- --test-threads=4` 99 passed.
The A2A and contract tests are run with four threads: with full parallelism some exceed their time limits.
