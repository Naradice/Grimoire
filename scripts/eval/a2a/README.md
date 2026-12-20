# A2A evaluation in a real Obsidian

Runs the built plugin in an isolated Obsidian against its own Core and a fake Claude worker that calls no model. It
has found defects the automated suites passed over. Windows only as written (paths to Obsidian and Core).

Nothing here touches a real vault, the everyday Core or a paid provider. No credential is kept in the repository:
they are made under the evaluation folder at run time.

## Set up

The evaluation folder is `%TEMP%\grimoire-a2a-eval`, or `GRIMOIRE_EVAL_HOME`.

1. Build: `npm run build:release`, `npm run build:core-tools` (the tool server Core gives its runs), and `cargo build`
   in `core/`.
2. `node scripts/eval/a2a/prepare.cjs` makes the vault and Obsidian profile and copies the plugin and Core into them.
3. For the inbox scenarios, in your own terminal (it prints a pairing code): `node scripts/eval/a2a/wordstation.cjs`.
   It expects wordstation beside this repository's parent folder, built; otherwise set `WORDSTATION_REPO`.
4. Start Core: `node scripts/eval/a2a/start-core.cjs` (port 49399).
5. Start Obsidian on the evaluation profile:

   ```
   Obsidian.exe --user-data-dir=<evaluation folder>\userData --remote-debugging-port=9333
   ```

   A new profile first runs the Obsidian version the installer carries while it downloads the current one. If the
   window title shows a version below the plugin's `minAppVersion`, close it and start it again.

6. From `scripts/eval/a2a/`: `node cdp.mjs file lib.js`, then `node cdp.mjs file scenarios/first-run.js`. Run
   `lib.js` again after the plugin or window reloads.
7. For the inbox, open `http://127.0.0.1:3843`, pair, issue a Grimoire connection code, and enter it in the
   evaluation vault's Grimoire settings.

## Scenarios

`node cdp.mjs file scenarios/<name>.js` prints what the tabs show. `node summarize.cjs` prints the turns and tool
calls the fake worker saw, which is where wake counts and resumed sessions are read.

| Scenario | What should be seen |
|---|---|
| `spawn` | Two children stream; ten progress reports wake the parent zero times; completion wakes it once, resumed |
| `close-and-reopen`, then `.check`, `.parent` | Closing tabs cancels nothing; one question and one whole answer |
| `reopen-running-and-finished` | A running child is drawn live, a finished one once |
| `plugin-reload` | No new run, one wake |
| `core-restart` (restart Core after it returns), then `.check` | Task failed `core_restarted_before_completion`, parent told once |
| `send-to-thread` | The child's session resumed, one wake |
| `shadow` | One notice recorded against one wake |
| `handoff` | One notice to a parent whose tab was closed, no second one |
| `delegate-provider` | The delegation naming an unknown provider is refused with those available; the one naming a model and reasoning runs on them (`turns`, `models`) |
| `follow-up-task` | The second task runs in the developer's thread and tab, resuming its session; no third tab |
| `ask-human` | The answer arrives once in the same session |
| `real-stage-p` | Two children, ten turns each with a checkpoint question; `window.evalRun={tag:'FM1',fake:true}` for the fake worker. Parent woken twice with managed tasks on, about ten times off |
| `waiting-and-stop` | A waiting task offers Cancel and closes its question; a chat opened again offers Stop |
| `task-permission`, then `.check` | The question carries the agent's words; answered, the task completes, the requester is told once |
| `styles` | Hierarchical, waterfall, agile, peer to peer and mixed, set up by role notes: the manager is woken once in each. The worker plays `play.json` |
| `human-wait`, restart Core, then `.check` | Needs the wordstation of step 3 and the vault connected to it. Two reminders per question, one escalation; the unanswered task fails and its question is withdrawn, an answer before expiry is delivered once, a cancelled task's question is withdrawn |
| `styles` with `window.evalStyles = ['broken']` | A next stage that cannot be made, inside a group: the manager hears of the failure and of the group, once each |

The role `PM` allows two working children and six starts before a person writes again; a scenario that exceeds
that shows the refusal.

## Core's wordstation permissions

`node wordstation.cjs use-narrow` gives the running Core a token with the old scopes; `use-full` puts the set-up
one back, and `new-core-token` issues a new one as the recovery step does. With the narrow one, `task-permission`
should leave the answer `pending`, and Grimoire should say which scopes are missing. After recovery the answer
should be delivered exactly once.

## With a real provider

This costs money or plan usage, and needs authorization for each evaluation.

1. Sign the isolated configuration in, in your own terminal:
   `$env:CLAUDE_CONFIG_DIR = '<evaluation folder>\claude-config'; claude auth login`.
2. In the evaluation vault, choose Haiku and turn automatic titles and "load user settings" off.
3. Start Core with `GRIMOIRE_EVAL_REAL_CLAUDE` naming the Claude Code executable, and Obsidian with
   `CLAUDE_CONFIG_DIR` set to the same folder. `real-worker.mjs` holds every Core turn to `claude-haiku-5-5`.
4. After each run, `node usage.cjs <ISO start time>` adds up what the provider reported, with API list prices, and
   gives each session's prompt size (first, last, largest request), tool calls and errors. `node tasks.cjs <ISO start
   time>` adds what Core kept: tasks, progress, refused transitions and runs per thread.

With a real provider, `real-continuity` should wake the parent once and have it repeat its code word, and
`real-approvals` shows two permission cards (it allows the first and denies the second), answers the inbox
question, and should end with no `[Grimoire]` notice after Core's completion wake.

