# 12. Phase 2: what was built, checked and left open

Branch `feat/a2a-phase2`, from the approved Phase 1 head `b372110b`. Nothing is merged. This replaces the report
reviewed at `6a621aaf`.

**Short version.** With managed tasks on, `start_thread` and `send_to_thread` are run by Core, and the child's chat
tab draws the run live. The requester is woken once when it ends, in its own provider session. This was run inside
a real Obsidian (1.15.1) against the real Core with a synthetic Claude worker. Answers from a real wordstation now resume
both a chat and a task (section 7). **Still open:** anything with a real provider (section 9).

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

Checked in the isolated Obsidian with the real Core and a throwaway wordstation that the person set up and paired by
hand. The provider was the fake one.

| Path | Result |
|---|---|
| `ask_human` from a Core-run chat, answered in the plugin | Delivered once; the chat's session resumed with the answer |
| A delegated task in `AUTH_REQUIRED`, answered in the plugin | Failed first (below). Then: assignee resumed once, task completed, requester told once |

Defects found and fixed:

1. The setup script gave Core a token that could only register and write items. Core also takes a task's answer
   back, so the answer stayed `pending`, the task stayed waiting, and nothing said why. The script now grants
   `items:read`, `deliveries:read` and `deliveries:ack`. The working run used the plugin's token, handed to Core
   with `giveCoreWordstationToken`; a token issued by the changed script was not tried against a real server.
2. The item for the person said only `Task … needs you: auth_required.` It now carries the agent's own words.

Open:

- A Core token made before this change is still too narrow. Core does not report a refused read, and Settings shows
  an `unauthorized` state only while registrations are waiting, so the answer is lost from view. Re-run the setup,
  or give Core a token with the scopes above.
- Once, just after pairing, the inbox showed `Authentication required` until it was reloaded. The cause was not
  found.
- Once, when the plugin was reloaded after a Core restart, a notice said `Execution startup failed: Destination
  file already exists!`. A second reload worked. The cause was not found.

## 8. Tests

| Suite | Result |
|---|---|
| Core unit tests | 132 passed, 1 ignored |
| `tests/a2a.rs` end to end | 18 passed |
| Contract suite, `--test-threads=4` | 99 passed (default parallelism not run, not claimed) |
| Plugin unit | 11236 passed, 8 skipped (before the last one-line change to the notice poll; rerun passed) |
| Plugin integration | 239 passed, 231 skipped (27 of 38 suites are skipped by the project) |
| Typecheck, lint, release build | Clean |

The Obsidian checks used an isolated vault, profile, Core (own port and database) and a fake Claude worker that
calls no model. They were driven by hand-written scripts that are not in the repository.

## 9. Limitations and risks

* Nothing has run with a real provider: resume, tool-server start-up and session ids there are unproven.
* The credential boundary (13): trusted local use only.
* Core keeps the last 12 prompts and answers of agent-bound threads in its database (`thread_said`).
* A chat that is closed when its thread is woken is drawn when it is next opened.
* Live drawing polls Core; a very long run reopened is redrawn from its start.
* A woken turn that needs an approval waits for a person who may not be looking.
* The fake worker does not ask for approvals, so approval prompts on Core-started turns were not exercised.

## 10. Proposed paid evaluation (not run; needs approval)

Claude through the Claude Code worker, in the isolated vault and Core.

| Stage | Model | Runs | What |
|---|---|---|---|
| A. Behaviour | `claude-haiku-5-5` | 2 | Resume after wake (recall a token); live stream and one wake; a question escalated and answered |
| B. Comparison | `claude-haiku-5-5` | 3 old + 3 managed | One manager, two developers, a fixed two-file job with ten progress notes each |

Compared per run: requester turns, requester input/output/cache tokens (from the provider's own usage reports),
all tokens, job success, duplicate notices.

Estimate, from assumed rather than measured sizes (about 40 model requests a run, 30k-token prompts mostly read
from cache, 500 output tokens): about 10M input and 0.2M output tokens in all, **under 1 USD at API list prices**
(Haiku 5.5: 0.10 input, 0.01 cache read, 0.50 output USD per million). Proposed cap: 3 USD. Repeating B on
`claude-sonnet-5-5` would be about 5 USD (cap 10 USD). Under a subscription login the cost is plan usage instead.
