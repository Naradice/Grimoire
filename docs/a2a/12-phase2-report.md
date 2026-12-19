# 12. Phase 2: what was built, checked and left open

Branch `feat/a2a-phase2`, from the approved Phase 1 head `b372110b`. Nothing is merged. This replaces the report
reviewed at `6e9343f9`. The code under test is `c81a64e1`; the commit after it changes only documents and the
evaluation scripts (the preparation step and its instructions).

**Short version.** With managed tasks on, `start_thread` and `send_to_thread` are run by Core, and the child's chat
tab draws the run live. The requester is woken once when it ends, in its own provider session. This was run inside
a real Obsidian (1.15.1) against the real Core with a synthetic Claude worker, and the inbox paths against a real
wordstation. **Still open:** anything with a real provider (sections 9 and 10), which waits for authorization.

## 1. `start_thread` in Core

The `start_thread` tool is unchanged for the agent. The plugin resolves the role, model, project and tool setup as
before, opens the child's conversation and tab, and asks Core to start the run (`POST /a2a/spawn`). Core admits it,
creates the task and owns the execution. The tab watches that run through the existing run-polling stream: a turn
marked `observedRunId` follows a run instead of starting one, so it draws text, tool calls, state and failures as
a plugin turn does. Nothing per token is written as a task event, and drawing never wakes anyone.

| Behaviour | Result in Obsidian |
|---|---|
| Child created by `start_thread`, streaming in its tab | Passed |
| Closing the tab | Stops the watching only; the run goes on. The Stop button still cancels |
| Reopening while running | Drawn again from the start, live; no new run |
| Reopening after it ended | One question, one whole answer |
| Plugin reload mid-run | Child restored and streaming; no new run; one wake |
| Core restart mid-run | Task failed `core_restarted_before_completion`; requester told once, on its session |
| Follow-up with `send_to_thread` | Child's session resumed; one wake |

## 2. Inbox independence

Delegation, reports, messages and task queries need no wordstation: the tool server is given to Core whether or
not one is configured (`grimoire_tasks` when a thread has only task tools). The inbox is used only for questions
to a person.

## 3. Spawn constraints

The per-role `max`, `spawn_budget` and `spawn_max_usage` are published with the role's policy and enforced by
Core. A limit is never dropped. Core cannot read plan usage, so a `delegate_task` to a role with a usage cap is
refused; `start_thread` checks usage in the plugin first and passes. `max` was seen refusing a third child in
Obsidian; budget and usage are covered by tests.

## 4. Migration

| Control | Effect |
|---|---|
| Turn managed tasks off | New work takes the old path. Managed tasks carry on as managed |
| Pause / resume | Core starts no task turn while paused |
| Hand back | Open tasks move to the old path under a new epoch; one notice each; managed goes off |
| Shadow | With managed off, Core records what it would have done and runs nothing; a report compares wakes with notices |

The plugin suppresses its own notice only for a turn Core owns (`ownsCompletion`). Notices for a closed chat open
it in the background. Obsidian checks: hand-off with the requester's tab closed gave one notice and no second one;
shadow recorded one wake against one notice.

## 5. Sessions, recovery, settings

A wake resumes the thread's session; where it cannot, the new session is given the thread's last kept exchanges (12
turns) and told so. A turn that cannot start because its MCP configuration was lost at restart is reported as
`blocked: …`, shown once in Obsidian and retried, never dropped. A delegated role's agent runs with its own
settings, else the role's published ones, else the requester's without model, reasoning, compaction, profile or
memory.

## 6. Defects the real app found

Stand-in tests passed while these were wrong:

1. The plugin's loopback transport could not take a `204` answer, so publishing a role policy timed out and **no
   role thread was ever registered in a real Obsidian** (present since `ac0b1994`).
2. Closing a tab canceled the Core run it was watching.
3. A reopened chat kept a half answer, or showed it twice.
4. The plugin's tool list was quoted back to the requester inside its own request.

## 7. Real wordstation

Isolated Obsidian, real Core, a throwaway wordstation set up and paired by the person, fake provider. The Core token
was the one the updated setup script issues; the plugin's token was not substituted.

| Check | Result |
|---|---|
| `ask_human` from a Core-run chat (earlier run) | Delivered once; the chat's session resumed |
| Task in `AUTH_REQUIRED`, fresh script token | Delivered once; assignee resumed once; requester woken once |
| Token with the old permissions, after a plugin reload | Status and a notice named `items:read`, `deliveries:read`, `deliveries:ack`; answer stayed `pending` |
| Recovery with the Settings action | The pending answer delivered once |
| Recovery with `new-core-token` (run by the person) | The pending answer delivered once; one message on the task; requester woken once |

Recovery for existing installations: [14](14-core-wordstation-token.md). Permissions belong to the wordstation
account, so re-issuing a token for the same account does not help.

Defects found on the way, all fixed: the setup script's narrow token; the narrow token failing silently; the item
for the person giving only the reason code, without the agent's words.

## 8. The two intermittent errors

**`Destination file already exists!` on plugin reload: cause reproduced in a test and fixed.** `onunload` cannot
await, so the unloading instance could still be writing a control record while the new instance "recovered" it. The
per-file write queues lived in the module, which a reload evaluates again. They are now kept on the vault object.
The same race could discard the unloading instance's last write of a record; the fix covers that. The test fails
with the exact message without the fix (`VaultDurableStorage.reload.test.ts`). That this was what happened in the
app is an inference. Seven reloads in the app afterwards, five of them with a child running, raised no error; one
run and one wake resulted. A reload from a version without the fix to one with it is still exposed once.

**`Authentication required` just after pairing: not reproduced; known issue.** A second fresh pairing connected at
once. A debug-log entry, `inbox.unauthorized`, now records whether a credential existed when the inbox started and
exists now. Reloading the inbox recovers it, and no item is lost: items are held by wordstation.

## 9. Tests, reproduction, limitations

| Suite | Result |
|---|---|
| Core unit tests | 132 passed, 1 ignored |
| `tests/a2a.rs` end to end | 18 passed |
| Contract suite, `--test-threads=4` | 99 passed (default parallelism not run, not claimed) |
| Plugin unit | 11240 passed, 8 skipped |
| Plugin integration | 239 passed, 231 skipped (27 of 38 suites are skipped by the project) |
| Typecheck, lint, release build | Clean |

The Obsidian evaluation is in [`scripts/eval/a2a`](../../scripts/eval/a2a/README.md), with its instructions. It
keeps no credential in the repository; they are made in the evaluation folder. The streaming, reload, restart,
shadow and hand-off scenarios were run before the scripts were moved there and were not rerun from their new
place; `first-run`, `task-permission` and its check were.

Known limitations:

* Nothing has run with a real provider: resume, tool-server start-up and session ids there are unproven.
* The credential boundary (13): trusted local use only.
* Core keeps the last 12 prompts and answers of agent-bound threads in its database (`thread_said`).
* A chat that is closed when its thread is woken is drawn when it is next opened.
* Live drawing polls Core; a very long run reopened is redrawn from its start.
* A woken turn that needs an approval waits for a person who may not be looking. The fake worker asks for none, so
  approval prompts on Core-started turns are not exercised (Stage A covers them).
* The token notice is checked at start and every five minutes, so it can take that long to appear.
* Contract tests can leave `--synthetic-acp-provider` processes running on Windows; two had to be stopped by hand.

## 10. Real-provider evaluation (not run; needs explicit authorization)

The final acceptance review accepted the implementation and the synthetic-provider results, and approved this plan
technically. Paid execution still needs the user's explicit authorization. The known issues it accepted are in
[15](15-phase2-known-issues.md). Nothing is merged and Phase 3 is not begun until the evaluation has been reviewed.

Conditions: the isolated environment only; `claude-haiku-5-5` only; runs one at a time, with the provider's usage
recorded after each; stop on a significant defect in Stage A, or when what remains of the budget does not cover the
next run; no extra retries or model comparisons without approval. Under a subscription login, plan usage is
reported separately from the estimated API-equivalent cost.

Claude through the Claude Code worker, in the isolated vault and Core, `claude-haiku-5-5` only. No Sonnet run
without a separate approval.

| Stage | Runs | What |
|---|---|---|
| A. Behaviour | 2 | Session continuity after a wake; live stream in a Core-created child; task tools; one completion wake; an inbox question answered; an approval prompt on a Core-started turn, approved once and rejected once. Stop here on a significant defect |
| B. Comparison | 3 old + 3 managed | One manager, two developers, the same two-file job with ten progress notes each, same settings |

Recorded per run: requester wakes; requester input, output, cached and uncached tokens; tokens of all agents; job
success; time; duplicate notices or runs. An engineering comparison, not a statistical benchmark.

**Price, checked on the Claude API pricing page on 2026-12-19:** `claude-haiku-5-5` costs 0.10 USD per million
input tokens, 0.125 to write the 5-minute cache, 0.01 to read it and 0.50 output, for prompts up to 100,000 tokens
(five times that above). The estimate, from assumed rather than measured sizes (about 40 model requests a run,
30k-token prompts mostly read from cache, 500 output tokens), is under 1 USD for all eight runs. Budget: 3 USD.

**The budget is an operational target, not an enforced limit or a guarantee.** Core passes the worker no spending limit. It would be followed by running one
run at a time, adding up the provider's reported usage after each, and stopping when the next run could pass 3 USD.
A workspace spend limit set by the account holder would be the firm guard.

**Still needed before running:** authorization; a way for the isolated Core's worker to sign in, which the person
provides (under a subscription login the cost is plan usage, not dollars); and a check that the installed Claude
Code serves this model.
