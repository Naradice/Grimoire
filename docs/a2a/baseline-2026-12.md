# Core baseline, December 2026

Machine: DESKTOP-FNBU991, Intel i9-10900F, Windows 11. Release builds. `scripts/a2a-core-baseline.ps1 -Runs 7
-IdleSeconds 15` (first run discarded): start of the exe to the first answer of `/health/live` (this includes
about 250 ms of probe latency from the PowerShell loop, so only differences mean anything) and the idle working
set after 15 s.

| Build | Start to live, median (max) | Idle working set | Private |
|---|---|---|---|
| `76562534` (before A2A) | 528 ms (544) | 9.2 MiB | 2.0 MiB |
| Phase 1, tables and recovery only | 545 ms (611) | 9.4 MiB | 2.1 MiB |
| Phase 1 complete (Wake, Escalate, dispatch, resolver, decider) | 522 ms (534) | 9.4 MiB | 2.1 MiB |

Limits: idle RSS +10 %, start +100 ms. Both met (+2 %, within noise of the probe).

Active path (`cargo test --release --bin grimoire-core active_path -- --ignored --nocapture`, fake runtime and
sink, 200 tasks of 7 events each, then drain; `tick` batches of 64):

| Measure | Value |
|---|---|
| One durable write (fsync) on this disk | about 7.6 ms |
| Create a task and its wake decision | about 11 ms |
| One event with the policy decision | about 10 ms (the decision itself is under 0.5 ms; the rest is the write) |
| Drain a wake: claim, effect, attempt, start, record | about 1.5 ms per wake (it was about 35 ms with one transaction per step) |
| Idle `tick` over 200 live runs (inspection fallback) | about 15 ms |
| Database for 200 tasks and 1 400 events | 1.5 MiB |

The one fix the measurement forced: `tick` first looked up every confirmed run and wrote each back on every pass
(about 4 s per pass at 500 runs). Confirmed runs are now looked up at most once a minute, written only when
something changed, and the answers are applied in one transaction.
