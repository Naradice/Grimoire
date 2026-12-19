# 12. Phase 2: what was built, checked and left open

Branch `feat/a2a-phase2`, from the approved Phase 1 head `b372110b`. **Approved: Phase 2 is complete** (section 12).
Nothing is merged. Sections 1 to 9 describe the
build as first accepted (code `c81a64e1`); section 10 is the real-provider evaluation, and section 11 the efficiency
iteration that followed its review.

**Short version.** With managed tasks on, `start_thread` and `send_to_thread` are run by Core, and the child's chat
tab draws the run live. The requester is woken once when it ends, in its own provider session. Real-provider
compatibility, the duplicate-notice fix, the handling of questions for a person, approval notices, session
continuity and task success were accepted at `45a79b65`, where token use was not. After the efficiency iteration
(section 11), the five-run reevaluation shows: on the small task, fewer requests and tokens than before and the same
total tokens as legacy; on the progress-heavy task, 78 % fewer parent tokens and 18 % fewer total tokens than legacy,
with the children using 13 % more. One run a side on the second task: not a benchmark.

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

Known limitations as first accepted (the real provider was exercised afterwards: sections 10 and 11; what remains
at closure is in section 12):

* The credential boundary (13): trusted local use only.
* Core keeps the last 12 prompts and answers of agent-bound threads in its database (`thread_said`).
* A chat that is closed when its thread is woken is drawn when it is next opened.
* Live drawing polls Core; a very long run reopened is redrawn from its start.
* A woken turn that needs an approval waits for a person who may not be looking. The fake worker asks for none, so
  approval prompts on Core-started turns are not exercised (Stage A covers them).
* The token notice is checked at start and every five minutes, so it can take that long to appear.
* Contract tests can leave `--synthetic-acp-provider` processes running on Windows; two had to be stopped by hand.

## 10. Real-provider evaluation

Authorized by the user. `claude-haiku-5-5` only (every session file names no other model), in the isolated vault,
Core and Claude configuration, through Claude Code 2.1.339. **Stage A found a defect, so Stage B was not run.**

### Stage A results

| | Run 1: continuity, streaming, task tools | Run 2: approvals and a question |
|---|---|---|
| Scenario | `real-continuity` | `real-approvals` |
| Task success | Yes: right sum, parent repeated its code word | Yes: approved command ran, refused one did not, answer used |
| Time | 20 s | 25 s |
| Parent turns woken | 1 (completion) | 3: input required, completion, **and a duplicate from the plugin** |
| Parent tokens: requests / input / cache write / cache read / output | 6 / 12 / 11,131 / 160,764 / 729 | 8 / 16 / 10,000 / 228,339 / 1,323 |
| All agents, same columns | 10 / 20 / 20,217 / 266,571 / 2,351 | 16 / 32 / 20,345 / 451,805 / 3,053 |
| Cost at API list prices | 0.0064 USD | 0.0086 USD |

The cost is computed from the provider's reported tokens. Whether the account is billed per token or by plan was
not inspected.

Seen working: the parent's provider session resumed (it recalled a token the child never had); the child's chat
drew the run as it grew; the deferred Grimoire tools were found and used; on a Core-started turn a permission card
appeared for each command, one allowed and one denied; an `ask_human` answer reached the child once.

Seen, not changed:

* The permission cards were in the child's tab, which was not in front, and no notice was raised. The scenario
  clicked them in the hidden tab; a person would have to open it.
* The child both asked the person and reported `INPUT_REQUIRED`, so its requester was woken although nothing was
  asked of it.
* After completing the task the child reported twice more. One completion notice resulted.

### The defect

A thread started by `start_thread` finished its task in a turn **the plugin** ran (the one carrying the inbox
answer). At the end of that turn the plugin asked Core whether the thread served a task; the task had just ended,
so Core said no, and the plugin told the parent the child had finished, after Core had already woken it. One
redundant parent turn; no work ran twice and nothing was lost.

Fixed: the plugin now names when the turn was asked (`/a2a/threads/{id}/managed?endedSince=`), and a task that
ended since then still counts as Core's to report. Covered by a Core end-to-end assertion and a plugin test.
**Not verified in Obsidian**: the fake worker does not reproduce this path, and a real rerun is a further paid run,
which needs approval.

Checks after the fix: Core unit 132 passed, 1 ignored; `tests/a2a.rs` 18 passed; contract 99 passed
(`--test-threads=4`); plugin unit 11241 passed, 8 skipped; integration 239 passed, 231 skipped; typecheck, lint
and release build clean.

### After the Stage A review

No paid run was made. Each item was reproduced and checked in real Obsidian with the fake worker, which now asks for
an approval, asks the person and finishes in the turn that carries the answer (`scenarios/approval-and-question.js`,
`approval-panel-closed.js`, `legacy-notice.js`).

| Finding | Change | Seen in Obsidian (fake worker) |
|---|---|---|
| Duplicate completion notice | As above | One completion wake, no plugin notice. With managed tasks off the plugin notice still arrives once. Confirmed with the real provider below |
| Requester woken by a question for a person | Core holds the `INPUT_REQUIRED` wake when the child has asked a person during this run, unless the requester's policy sets `notification.input_required`. A question for the requester wakes it as before | The parent ran no turn before the answer |
| No notice for a background approval | `GET /a2a/notices` also lists approvals that Core-started task runs wait on. The plugin opens the child's tab behind, raises a `Notice` naming the thread (click: go to the card) and takes it away when the wait ends | Background tab, closed tab and closed chat panel: the click showed the card |

The last case needed one more fix: a request raised while no tab was attached to its chat was dropped, so the card
never appeared. The chat coordinator now keeps it and offers it to the next tab that attaches. This applies to any
provider, not only Core tasks.

Checks: Core unit 132 passed, 1 ignored; `tests/a2a.rs` 19 passed; contract 99 passed (`--test-threads=4`; default
parallelism not run); plugin unit 11245 passed, 8 skipped; integration 239 passed, 231 skipped; typecheck, lint and
release build clean.

### Retest and Stage B

Authorized by the user. `claude-haiku-5-5` only, same isolated setup, runs one at a time. The Core database and chat
records left by the fake-worker runs were moved aside first, so that no old task could start a paid turn.

**Stage A run 2, repeated (`real-approvals`, managed): passed.** One command allowed and one refused as chosen; the
answer resumed the child; the child completed in that turn; **the parent was woken once, with no plugin notice and no
wake for the question**, although the child did report `INPUT_REQUIRED`. The duplicate notice is closed. The run's
time is not comparable: the script first answered a leftover question from a fake run (fixed in the script), and the
real one was answered by hand about five minutes later, within the same run. 15 requests, 0.0102 USD.

**Stage B (`real-stage-b`): one child runs a command that needs approval, asks the person a colour, and reports.** All
six runs succeeded: file written, colour repeated by the parent. Each approval card was answered after a fixed 17 s.

| Run | Parent wakes | Parent tokens | All agents' tokens | Requests (all) | Cost USD | Time |
|---|---|---|---|---|---|---|
| Legacy 1 | 2 | 142,763 | 256,181 | 9 | 0.0051 | 47 s |
| Legacy 2 | 2 | 142,750 | 256,229 | 9 | 0.0051 | 44 s |
| Legacy 3 | 2 | 142,437 | 256,051 | 9 | 0.0050 | 43 s |
| Managed 1 | 1 | 143,540 | 354,556 | 12 | 0.0070 | 44 s |
| Managed 2 | 1 | 172,590 | 382,832 | 13 | 0.0071 | 44 s |
| Managed 3 | 1 | 113,295 | 327,544 | 11 | 0.0068 | 49 s |
| **Legacy mean** | 2 | 142,650 | 256,154 | 9 | 0.0051 | 45 s |
| **Managed mean** | 1 | 143,142 | 354,977 | 12 | 0.0069 | 46 s |

Tokens are input, cache write, cache read and output added; cache reads are most of them. Three runs a side on one
small task: a comparison, not a benchmark.

**What it shows.** Managed tasks halve the parent's wakes. They do **not** yet reduce the parent's tokens (+0.3 %),
and the whole run costs more (+39 % tokens, +37 % cost). Two causes, both seen in the session files:

1. The completion wake says "read what you need with get_task", so the parent usually spends two requests
   (tool search, `get_task`) on a report it already has. Managed 3 did not, and used 21 % fewer parent tokens.
2. The child reports state several times, and in all three runs first tried `COMPLETED` from `INPUT_REQUIRED`, which
   Core refuses, costing two further requests.

Also seen with the real provider: the background approval notice appeared in all three managed runs (the legacy path
raises none).

### Cumulative use

104 requests; 208 input, 180,611 cache write, 2,834,840 cache read and 20,714 output tokens; about **0.061 USD at
list prices**, over nine runs. Whether the account is billed per token or by plan was not inspected. The 3 USD figure
is an operational target and not an enforced limit.

## 11. Efficiency iteration (after the final evaluation review)

The changes were made without paid runs; the reevaluation that followed is at the end of this section.
Nothing in the communication foundation changed.

### Where the overhead was

Read from the session files of the Stage B runs and the Stage A rerun.

| Overhead | Seen | Cost each time | Change |
|---|---|---|---|
| Parent reads a report it already has (tool search, then `get_task`) | 3 of 4 managed runs | 2 parent requests, about 29,000 tokens each, mostly cache read | The wake carries the report |
| `COMPLETED` refused from `INPUT_REQUIRED`, retried through `WORKING` | 4 of 4 | 2 child requests (1 where both calls came in one reply) | Core resumes the task |
| Report of `WORKING` on a task already working, `INPUT_REQUIRED` in a reply of its own | 1 of 4 | 1 child request each | Tool description; neither report is needed now |
| `report_task` and `message_task` answered with the whole task, the agent's own words included | every call | about 900 characters, then re-read in every later request | Answer is task id and state |
| Grimoire tools loaded on first use (tool search) | every child, both modes; the parent's first `start_thread` also fails once | 1 request | Not changed: the provider's tool loading, the same in legacy |
| Task tool definitions, assignee wake | loaded once, a few hundred characters | small | Unchanged but for two descriptions |

### What changed

* **Completion wake.** It gives the task id, state, the result up to 4,000 characters (the plugin's own notice gives
  the same), the failure reason, the names of artifacts, and what is required. Where anything was cut or not included
  it says so and names `get_task`; otherwise it says `get_task` is not needed. `get_task` is unchanged.
* **Resume.** `ask_human` answers reach a thread as an ordinary new turn, which Core did not connect to the task.
  Core now moves a task from `INPUT_REQUIRED` to `WORKING` when a turn starts on its thread whose prompt delivers an
  answer to an inbox item of that thread, asked since the task began to wait. No new transition is allowed. A question
  the person asks back, another thread's item, a typed message, a canceled task and a repeated delivery change nothing.
  When that turn ends without a report it is treated as a woken turn is, so the task is not left working.
* **A turn that asked the person waits.** A started thread that asked and ended its turn without reporting was marked
  `COMPLETED` with its question as the result. Core now records it as `INPUT_REQUIRED`.
* **Delegated tasks.** A task made with `delegate_task` names no serving thread, so the earlier rule that a question
  for a person does not wake the requester never applied to it. It does now.

### Checks

| Suite | Result |
|---|---|
| Core unit tests | 132 passed, 1 ignored |
| `tests/a2a.rs` | 25 passed (6 new: wake content, resume with duplicate delivery and completion, a started thread ending unreported, asking again, an unanswered question, a canceled task) |
| Contract suite, `--test-threads=4` | 99 passed (default parallelism not run) |
| Plugin unit / integration | 11248 passed, 8 skipped / 239 passed, 231 skipped |
| Typecheck, lint, release build | Clean |

In real Obsidian with the fake worker (no model is called):

| Scenario | Seen |
|---|---|
| `approval-and-question` | The answer resumed the task with no report from the agent; one approval notice; parent woken once |
| `real-stage-p`, managed | 20 checkpoints answered, 10 progress reports stored per task with no wake, no refused transition, parent woken 2 times (once per child) |
| `real-stage-p`, legacy | 20 checkpoints answered, parent woken 10 times (notices of the two children merged) |

The fake worker shows that the paths work. It says nothing about tokens or about what a model does with the new text.

### Lifecycle points of the efficiency review

**`ask_human` blocks the task in Phase 2.** A thread that reports tasks is offered the tool with that said in its
description. Other threads see the description unchanged.

**Deadlines and escalation do not reach an unanswered question.** The review asked to confirm that they remain
effective; they do not, and did not before this change:

* No production code registers a wait (`task_waits`), so wait expiry has nothing to act on.
* `task_deadline_ms` and `max_wait_ms` in a role policy are refused at publication as not yet enforced, and the task
  deadline column is read only when a stalled `WORKING` task is recovered.
* The inbox item does not expire (open items never do). The design's human wait with reminders and a seven-day limit
  ([05](05-task-and-event-lifecycle.md)) is not built.

So the task stays `INPUT_REQUIRED` until something ends the wait, and its requester is not told unless its role policy
says `notification.input_required: notify:requester` (tested: it is told, and the task still waits). The ways out are
answering or dismissing the inbox item, asking the requester to `cancel_task`, or the operator cancel route. The plugin
has no button that cancels a waiting task. A waiting task does not count against the role's `max` for starting threads.

**Closing a chat does not cancel its task.** It did: closing the chat of a started thread while the answer's turn ran
canceled the task, because a force close stopped the turn. A chat whose thread serves a managed task now only stops
drawing the turn (also a delegated task, found through its wake), and the task completed in real Obsidian with the fake
worker. A chat reopened while that turn runs does not show it as running and has no Stop button for it; whether text the
agent writes after the close appears in the reopened chat was not checked. Other chats close as before.

**Stop is the same for a woken turn and an answer turn.** Stop cancels a started thread's task in both (checked for the
answer turn in real Obsidian). For a delegated task both lead to stalled recovery (read from the code, not run). A turn
the person typed is not tied to a task, so stopping it changes none.

### Scenarios for the reevaluation

* **S, small task:** `real-stage-b`, unchanged. The three legacy runs of section 10 are reused as the baseline if the
  CLI version (2.1.339), model and setup are the same; the legacy path did not change.
* **P, progress-heavy:** `real-stage-p`. Two children, ten steps each, the same words in both modes. Legacy tells a
  parent only when a child's turn ends, so each step ends its turn with a checkpoint question, answered after 10 s.
  This is a workload with many intermediate notifications, the case managed tasks are meant for; a child that reports
  progress inside one long turn wakes a legacy parent once, and would show no saving. No group synchronization.

`usage.cjs` reports input, cache write, cache read and output per session, with the prompt size of the first, last and
largest request (context growth, apart from the cumulative totals).

### Proposed paid runs (authorized and run, results below)

| Runs | Count | Estimated cost, each |
|---|---|---|
| S, managed | 3 | 0.005 to 0.007 USD |
| P, legacy | 1 | 0.03 to 0.06 USD |
| P, managed | 1 | 0.03 to 0.06 USD |

Five runs, about **0.08 to 0.15 USD** at list prices; 0.5 USD as an operational target, not an enforced limit. The
P estimate rests on about 60 to 80 requests at Stage B's cost per request and is the less certain one. `claude-haiku-5-5`
only, one at a time, stop on a significant defect, record usage after each, no extra retries or comparisons. One run a
side of P gives no measure of spread.

P is built to produce intermediate notifications. It does not represent a task that completes within one
uninterrupted turn, its result must not be generalized to such tasks, and neither scenario supports a claim of
statistical significance.

| Measurement | From |
|---|---|
| Task success, parent wakes, duplicate notifications, completion time | the scenario's result and `tasks.cjs` (state, runs per thread) |
| Provider requests; input, cache write, cache read and output, parent and child apart; first, last and largest request; API-equivalent cost | `usage.cjs` |
| Redundant retrievals, retries | `usage.cjs` tool calls by name and tool errors |
| Refused state transitions (agent's and Core's own apart), duplicate executions | `tasks.cjs` |

Core's own end-of-turn attempt to complete a task that is waiting is recorded as a refused transition; it costs no
request and is counted apart. The five runs are compared with the earlier managed runs and the legacy baseline.

### Reevaluation results

Authorized by the user and run on 2026-12-19 at `9a7e4d04`: five runs, `claude-haiku-5-5` only, the isolated setup,
Claude Code 2.1.339, one at a time. All succeeded. No run was repeated or added, no permission card beyond the
expected one appeared, and no task or child turn ran twice.

**S, small task** (means; tokens are input, cache write, cache read and output added)

| | Legacy (L1-L3) | Managed before (M1-M3) | Managed now (M4-M6) |
|---|---|---|---|
| Parent wakes | 2 | 1 | 1 |
| Requests, parent + child | 5 + 4 | 5 + 7 | 4 + 5 |
| Parent tokens | 142,650 | 143,142 | 113,228 |
| All tokens | 256,154 | 354,977 | 259,251 |
| Cost USD | 0.0051 | 0.0069 | 0.0061 |
| Time | 45 s | 46 s | 37 s |
| `get_task` calls in three runs | n/a | 2 | 0 |
| Refused transitions retried by the agent | n/a | 3 | 0 |

The managed cost mean includes the first run of the day, which wrote the parent's prompt cache anew (28,756 cache
write against about 7,000): 0.0078, then 0.0053 and 0.0052. By tokens managed is now level with legacy (+1 %); the
two warm runs cost 1 to 4 % more. Each child still reported `INPUT_REQUIRED` after
`ask_human`, which the description calls unnecessary. Each run also has one refused transition that is Core's own
end-of-turn attempt, and one failed `start_thread` before the provider loaded the tool, as before.

**P, progress-heavy** (one run a side)

| | Legacy (PL1) | Managed (PM1) |
|---|---|---|
| Checkpoints answered | 18 | 18 |
| Parent wakes | 17 | 2 |
| Progress reports stored, no wake | n/a | 19 |
| Requests, parent + children | 20 + 40 | 5 + 43 |
| Parent tokens | 668,341 | 146,992 (-78 %) |
| Children tokens | 1,267,042 | 1,433,353 (+13 %) |
| All tokens | 1,935,383 | 1,580,345 (-18 %) |
| Cost USD | 0.0293 | 0.0251 (-14 %) |
| Time | 167 s | 167 s |

| Usage by kind | Input | Cache write | Cache read | Output |
|---|---|---|---|---|
| PL1 parent | 40 | 15,886 | 648,197 | 4,218 |
| PL1 children | 80 | 26,581 | 1,234,197 | 6,184 |
| PM1 parent | 10 | 8,358 | 137,384 | 1,240 |
| PM1 children | 86 | 32,094 | 1,392,903 | 8,270 |

| Request prompt size | First | Last (also the largest) |
|---|---|---|
| Parent, legacy / managed | 27,554 / 27,710 | 37,593 / 30,065 |
| Children, legacy | 27,234 | 35,201 and 34,794 |
| Children, managed | 27,182 and 27,185 | 37,465 and 38,043 |

No tool call failed and no transition was refused. The saving is the parent's; reporting progress is what the
children pay for it. One child reported nine of its ten steps as progress (the tenth went straight to completion).
P is built to produce intermediate notifications, so it says nothing about a task that completes in one
uninterrupted turn, and one run a side gives no measure of spread.

**Use of these five runs:** 135 requests; 270 input, 151,071 cache write, 4,116,872 cache read and 25,269 output
tokens; about 0.073 USD at list prices. With the earlier nine runs: 239 requests, about 0.134 USD.

### Limitations

* A started thread that asks the person anything, even something it does not need to wait for, now leaves its task
  waiting until the question is answered. A legacy parent would have been told when the turn ended. An unanswered
  question means the requester is not told.
* A typed reply in the child's chat, or `send_to_thread`, does not resume the task; the agent reports `WORKING` first,
  as before.
* With several questions open, the first answer delivered resumes the task.
* Stopping the turn that carries an answer now cancels a started thread's task, as stopping its first turn does.

## 12. Closure

The final review approved Phase 2 on 2026-12-19 (reviewed head `c6b43373`, evaluated code `9a7e4d04`) and
authorized Phase 3 planning and development. It authorized no merge into the production branch, no external A2A
transport, no Phase 4 work and no further paid run.

**Final evaluation** (section 11). Every task succeeded and nothing was notified or executed twice.

| | Against legacy |
|---|---|
| S, small task | parent wakes 2 to 1, parent tokens -20.6 %, all tokens about level |
| P, progress-heavy | parent wakes 17 to 2, parent tokens -78 %, all tokens -18 %, cost -14 %, same time, far less parent context growth |

This is an engineering validation, not a statistically conclusive benchmark: one small task three times a side, and
one run a side of a workload built to notify often, which says nothing about a task that completes in one
uninterrupted turn. Cumulative tokens (what a run consumed) and context size (the largest single request) are
different measures and are reported apart.

**Trusted-local credential boundary** (13). The documented same-user credential exposure is accepted as a limit of
the current trusted-local execution model, not as a security guarantee. Task operations must not be exposed to
untrusted or external callers before authentication and authorization are built for them.

**Paid use in Phase 2:** 239 provider requests, about 0.134 USD at API list prices, `claude-haiku-5-5` only. Whether
the account is billed per token or by plan was not inspected.

**Carried into Phase 3**

High priority: **an unanswered human-input request has no effective deadline and no automatic escalation.** Neither
production wait expiry nor human-input escalation is implemented. To address: durable registration of waits,
deadlines and expiry, reminders and escalation, several questions open at once, cancelling a waiting task, and
recovery without duplicates across Core restarts.

Also tracked: reopening a chat during a turn that carries an answer; the same, documented Stop behaviour for started
and delegated tasks; the remaining cost of progress reporting (not blocking).

Found while planning Phase 3, read from the code and not run: the delegation depth limit is checked only when a
delegating agent names the task it is working on (`parentTaskId`). One that leaves it out starts a new root, so
neither the depth limit nor the root budget bounds a chain of delegations.

The other open items are in [15](15-phase2-known-issues.md). The evaluation scripts
([`scripts/eval/a2a`](../../scripts/eval/a2a/README.md)) and the results above are kept as they are.
