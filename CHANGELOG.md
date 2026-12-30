# Changelog

User-facing changes by release.

## 2.0.17 - Unreleased

### Claude Code CLI version

- Refreshing Claude models now shows the version of the Claude Code CLI that answered. When a newer one is published, an **Update CLI** button runs `claude update` and lists the models again. A CLI older than a new model cannot list it.

### Fixed

- On Windows, testing an MCP server started by a `.cmd` or `.bat` file passes its arguments through unchanged. A crafted argument could run another command, and one with repeated backslashes could be split or joined to the next (`cross-spawn` security update).
- With Grimoire Core managed tasks, a delegated agent that waits for a permission approval now says so: its task shows as waiting for authorization, the agent that delegated it is told, and the inbox gets a notice saying where to allow or deny it. Such a wait could last for hours with nobody told. Nothing is allowed automatically. An operation you refused is refused again in that task without asking you, and the agent goes on with what else it can do.
- With Grimoire Core on several computers sharing one wordstation, an answer to a managed task no longer goes missing: a Core took the answers to another computer's tasks and reported them as answers to a task that was gone. Update Grimoire Core on every computer.
- With several vaults or computers connected to one wordstation server, a vault no longer takes an answer meant for a vault of another name. It could take the answer first, not find the thread, and drop it as `target_missing`. Update Grimoire on every connected computer, and give the vaults different names: vaults of the same name are not told apart.
- A message that failed before it was sent to the provider is marked as not sent and removed, with its error, when you send the next one. It stayed in the chat as though the agent had read it.
- With Grimoire Core, a turn Core was slow to accept is no longer lost. The plugin gave up after ten seconds and Core left the run waiting to start, which held every later turn of that conversation. Core now starts the run even when the caller has gone, and the plugin waits longer, asks again, and says so when the turn may or may not have started.
- Grimoire Core uses much less processor time while agents are open: it read the whole process list once per agent about seven times a second, and now reads it once for all of them.
- With Grimoire Core, chats no longer slow down as threads add up. Every open chat asked Core every two seconds for its background work, and Core read every session it had ever run to answer, which kept its database busy for everyone else.
- With Grimoire Core, a turn is no longer shown as “Blocked: Grimoire could not establish what this run changed” because Core was too busy to answer. The chat keeps watching the run.
- Grimoire Core records where it was slow (long requests, long waits for its database, a stalled server) in `slow.log` beside its database. The lines hold no prompts, paths or tokens.
- Embeds in chat messages are unloaded when the message is drawn again or taken off screen. Each redraw used to leave the earlier ones loaded.
- With Grimoire Core managed tasks, a notice for a thread that is still in a turn (for example, a finished task's report to a parent that is still working) waits until the turn ends. It was given up after about a minute and a half, and the thread never heard of it.
- With Grimoire Core managed tasks, an agent that finishes at once is no longer told that its result is "not allowed", and an agent that has handed part of its task on is no longer woken as stalled while it waits for that part.

### Changed

- With a wordstation shared by several vaults or computers, the Inbox shows, counts and announces only the questions of its own vault on its own computer, also where two vaults have the same name. The wordstation web UI still lists them all. Update Grimoire on every computer, and Grimoire Core, for this to hold.
- Long chats stay responsive. While an answer is being written only its unfinished end is drawn again, and an unfinished code block or very long table shows as plain text until it ends; the finished answer is drawn as before. A column left at its end goes back to the latest 20 messages (scrolling up draws the older ones again), which keeps switching tabs and resizing quick.
- In a Claude chat run by Grimoire Core with “Enable Chrome extension” on, Claude is told to open a page straight away instead of leaving an empty tab, and the tool that only creates a blank tab is turned off (opening a URL in a new tab still works). Core's Claude process exits when a turn ends, and Chrome then removes a tab group holding only an empty tab, so Claude could report a tab you could not see.
- In a chat run by Grimoire Core, the context meter empties after `/compact` instead of keeping the size from before it, and the next message shows the real one. If the provider has lost the session a chat was resuming, the message is sent again in a new session with the recent messages in front of it, and the chat says so, instead of ending in an error.
- Obsidian no longer waits for Grimoire to finish starting before it shows your files; the chat view says it is starting until then. Long chats appear from their newest messages first, and startup no longer reads finished run records again.

### Added

- A thread that may start others now sees, in `list_thread_models`, how much of each plan window is left, the floor you set for it, when it resets and when that was read. Grimoire Core reads the Codex and Antigravity plans by itself, also before a turn of theirs has run; Claude's is known once a Claude turn has. By default it is only shown. Floors (30% for Codex, 10% for Claude and Antigravity unless set), turning this off, and `"mode": "warn"` or `"refuse"`, which warns about or refuses new threads and tasks on a plan at or below its floor, go in `usage.json` beside Core's database. Update Grimoire Core and the plugin together.
- Grimoire Core can send its questions to a wordstation on another computer over `https://`, for example through Tailscale. After changing the address, press “Give Core this connection’s token”: Core does not show one server's token to another computer. If this device was connected to wordstation before this version, on this computer or another, disconnect and connect it again with a connection code before pressing it. Update Grimoire Core together with the plugin.
- With Grimoire Core managed tasks, each delegated task runs in its own tab, so it can be watched and stopped, and tasks given to one role no longer wait for each other. Settings, Advanced chooses whether delegated work runs as threads or as managed tasks, and for each whether chats set to Auto may delegate (on for threads, off for managed tasks, by default). The inbox now receives only what an agent asks a person; a task that could not start or failed is shown as an Obsidian notice. A managed task whose turn leaves background work or a scheduled wake-up running now stays open until that work and the turn it wakes have ended, instead of completing with the earlier answer. `delegate_task` and `delegate_tasks` take `provider`, `model` and `reasoning`, as `start_thread` does. `delegate_task` takes `followsTaskId` to ask the agent of an ended task for more, in the same thread.

- Plan mode works in Claude chats run by Grimoire Core as it does in a local chat: Claude drafts a plan without changing anything, the chat shows it for approval, and approving carries on in the mode the chat returns to, while writing words back sends the plan to Claude to revise. Core keeps the plan whole and relays it as a question, so it can be answered while Obsidian is closed to the Core workspace. Codex and Antigravity chats still treat plan mode as read-only, with no approval step.
- Chats run by Grimoire Core now show tool calls (name, input, result), thinking and todo lists, drawn as in a local chat, with subagent work nested under its agent. Claude and Codex report them; Antigravity still shows only its words. Core keeps them on the run as an ordered list, so a long run loses none between the plugin's polls, and each is cut to a few thousand characters so a run's record stays small.
- Claude chats run by Grimoire Core now use the remote (HTTP and SSE) MCP servers you manage, with their headers, as a local chat does, instead of only the ones that start a local command. Core accepts only `http` and `https` addresses with well-formed headers, keeps no address or header in its records, and offers Codex only the HTTP servers (Codex has no SSE transport). Codex still reads its MCP servers from its own configuration.
- Chats run by Grimoire Core can carry image attachments to Claude and Codex, as a local chat does. Core reads the stored picture itself and refuses anything that is not an image of the vault's attachment store. Antigravity still takes none, and says so instead of failing.
- Claude chats run by Grimoire Core now run the vault's own slash commands, skills and agents (`.claude/commands`, `.claude/skills`, `.claude/agents`), as a local chat does: choosing one in the composer menu now does what it says instead of sending its name as text. This loads the vault's Claude project settings, with its CLAUDE.md, permission rules and hooks, as a local chat already does; the vault's deny and ask rules still apply, and `GRIMOIRE_CLAUDE_PROJECT_SETTINGS=0` turns it off. Codex skills (`$name`) already worked in Core; Antigravity has no commands.

- Chats run by Grimoire Core show how full the context is, as a local chat does. Claude and Codex report it after each call; the figure is the prompt the last call carried, against the model's window (Claude names its own window when it knows it). Antigravity reports nothing yet.
- Claude and Codex settings have an "Auto-compact size": the context size at which the provider compacts a conversation run by Grimoire Core by itself (for example `400k`). Left empty, each provider keeps its own default. The context meter counts against that size, since that is where the conversation shrinks. Claude accepts 100k to 1m. Antigravity has no setting.

- `/compact` now works in chats run by Grimoire Core. Core sends the bare command to Claude, or asks Codex to compact the thread, instead of sending it to the model as a message with your current note and search results appended; a chat Core has no session for yet says so rather than spending a turn on it. The chat marks where the conversation was compacted. Antigravity has no compaction.

- Changing the wordstation server URL in Settings now moves Grimoire Core's `ask_human` to the same server, and Settings shows whether Core is following it and how many questions are unsent because the server is unreachable or refuses Core's token. The default URL is now `http://127.0.0.1:3841`, wordstation's own port; a URL you saved is kept. If Core's wordstation token is refused or missing, a button in that row gives Core this connection's token, so `wordstation.token` is never edited by hand and Core needs no restart for it. Core and the plugin need updating together.
- With the wordstation inbox, answer and dismiss items in the Inbox view. Settings now takes one connection code, issued by “Grimoire connection code” in the wordstation web UI, instead of an adapter token; the connection does not expire. Needs a wordstation that issues these codes.
- A thread that may start others can look up the providers, models and reasoning levels it may name (`list_thread_models`), instead of learning them only from a refusal.
- `list_thread_models` shows how much of each provider's plan is used. A role note can set `spawn_max_usage: 90` so that no thread is started on a provider that has used that percentage of a plan window; the refusal lists what the other providers have used. Claude and Codex threads run by Grimoire Core report their limits to Core, which also brings back their plan meters; Core and the plugin need updating together. A provider nothing is known about, including one not used since Core started, is not refused.
- A thread can send a follow-up to one it started (`send_to_thread`), so what a review found goes back to the thread that did the work. It counts toward the role's `max` and `spawn_budget` like a start.
- On Core threads, the notice that a child finished quotes only the child's last message, not everything it said between tools, and those messages no longer run together in the chat.
- `start_thread` can name the provider and model the new thread runs on. Without them it behaves as before: the caller's provider, with the model a new chat of it starts with. `model` takes a name from the model list or the id an alias such as `opus` stands for. The choice applies to that thread only and does not change your saved model. For Claude and Codex threads run by Grimoire Core it can also name a reasoning level (`reasoning`), which the thread keeps.
- Connect Grimoire's local MCP tools (`start_thread`, `close_thread`, `ask_human`, `inbox_status`, `withdraw_human_request`, and `clarify_human_request`) to Antigravity ACP sessions, so Antigravity threads can spawn and manage child threads and use the human inbox.
- Manual inbox backend switching and connection feedback for wordstation: the Inbox view shows a disconnected banner (with server URL, reason, pending queue count, Reconnect, and Switch back to built-in actions) without ever switching or syncing backends automatically, and Settings adds a Test connection check plus a note that local and wordstation inboxes are not synced automatically.
- An Inbox view (command “Open inbox view”, in the right sidebar) lists what Claude threads asked you with `ask_human`: decisions to make and tasks to do, in a lane per project, open ones first by due date. Open one to read its material, pick a numbered choice or write an answer, or mark it not needed — by mouse or keyboard alone. The answer is saved and then sent to the thread that asked, as a message beginning `[Grimoire inbox <id>]`; if that thread's tab is closed, its conversation is reopened in a tab that does not take the focus. The row says where the answer stands — waiting, sending, sent, or could not be delivered with the reason and a Retry button; a row still on its way is greyed out, since nothing is left for you to do — and an answer that had not arrived when Obsidian closed is sent at the next start, once, after checking the conversation so it is never sent twice. A count of unanswered items sits on an inbox button in the chat header while something waits, and a thread with an open question shows “Waiting for the person” in its column. Inbox files that could not be read are reported once in the view. The “Human inbox” setting under Conversations turns the tools off, and “Notify on new inbox items” (off by default) shows a notice when a thread asks something while the Inbox view is out of sight.
- Ask back from an open Inbox item: write a question about it, and it goes to the thread that asked at once, as a message beginning `[Grimoire inbox <id>]` that says the item is still open. The item stays open for your answer. The thread replies with `clarify_human_request`, and its explanation appears in the item’s card under your question; the row says “Explanation added” and is marked new again, counted as new in the Inbox heading, until you open or close it. The heading counts as new only what came after Obsidian started — a new item, or an explanation — so it no longer says “5 unanswered · 5 new” right after a start. Your own question does not mark it new. A thread that started others reads these questions and explanations in `inbox_status`, each only once.
- Give a thread a role from its tab's menu: a note in the vault that describes it, additional instructions, or both. The role goes with the next message in full, and again after it changes; later messages only name it. It stays with the conversation, is copied to duplicates and forks, and a role note that cannot be found stops the message. Every message of a thread with a role also carries the current local date and time, so an agent no longer has to guess the hour.
- A Claude thread whose role note lists `spawn` roles in its frontmatter can start threads below it with the `start_thread` tool. Each one opens as a background tab with that role and a first message, and a role is refused beyond its `max` working at once. A thread with no `spawn` list starts nothing, so a Developer cannot start more Developers. `start_thread` can also name the project folder to start the thread in, which must already have a project tab. A role note may also set `spawn_budget`, the most threads a thread may start between one message from you and the next; past it, starting is refused until you write to the thread. When a started thread finishes its turn, the thread that started it is sent a message saying so, with the thread's last reply (long replies are cut). Threads that finish together are reported in one message, and a thread that is still working hears of them when it stops. The new Threads view (command “Open threads view”, in the right sidebar) lists the chats of every project that are working, waiting on you, or finished while you were in another tab, and opens one on click. A thread is listed under the one that started it, the list can be limited to the project you are in, and a thread that is not working can be closed from its row. A Claude thread whose command or sub agent keeps running after its turn ended is listed as working in the background, and the thread that started it is told only when that work is over and the thread has answered it.
- Editing a project from its tab now offers the same fields as the settings page, including its working folder, vault folders and external paths.
- With the main area split, a note opened from a chat in one of the panes now opens in another pane, in the tab already showing it or a new one, instead of covering the conversation. A chat in a sidebar, or a main area without a second pane, opens notes as before.
- An Agents view beside Chat, Sources and Context lists the sub agents a Claude chat has started: whether each is running or finished, when it last wrote, what it is doing, and its report. Older ones fold away behind a button. It reads Claude Code's own records, so it still answers after the reply that started them has ended, and after a reload.
- Pass external folders to Antigravity (`--add-dir`) and Gemini CLI (`--include-directories`), as Claude Code and Codex already received them. Changing the folders restarts the CLI process. An Antigravity CLI without `--add-dir` gets none, and Gemini cannot be given a folder whose path contains a comma.
- Show each chat tab's shortened title in place of its number when the pane is wide, such as in a main tab. A narrow sidebar keeps the numbers.
- Add "Add path to Grimoire chat" to the menu of files and folders in the file explorer. It writes the `@` path into the composer; a folder is named, not expanded into its files.
- Add project tabs above the conversation tabs: one for the whole vault and one per project folder, with their own chat tabs and history. Each keeps at least one chat tab and counts the tab limit on its own. A narrow pane shows them as a menu.
- Give a project workspace a working folder to group chats under it. History and `/resume` list the selected project's chats, with an option to show all.
- Run Claude Code in a project's folder, so the folder's own `CLAUDE.md` and `.claude` settings apply. The vault root's `deny` and `ask` rules are inherited and its `allow` rules are not; root hooks do not run there. "Always allow" is saved to the folder's `.claude/settings.local.json`. A missing folder or a root rule that cannot be applied stops the turn and says why.
- Run Codex and Antigravity in a project's folder too. The vault root's instructions and skills are still read. Codex reads elsewhere in the vault without asking. In Plan mode Codex may write only in the folder, and when it may write it records the folder as trusted in `~/.codex/config.toml`. Other providers still run at the vault root.
- Run Gemini CLI in a project's folder too, with the vault included where its root has a `GEMINI.md` or `AGENTS.md`. Chats started before keep running at the vault root, where the CLI saved them. The vault root's `.gemini` skills, commands, agents and settings do not apply in the folder; where its settings or `.geminiignore` restrict anything, the turn is stopped and says why. This follows the CLI's source and has not been measured against a running Gemini CLI.
- A project workspace's vault folders are now readable to Claude Code, Antigravity and Gemini CLI running in the project's folder, and depending on the permission mode writable. Antigravity and Gemini CLI get the whole vault only where its root has instructions of theirs; otherwise the rest of the vault is outside their workspace, where Antigravity asks before reading. Vault files are still only named in the prompt, excluded folders are left out, and Codex, which already reads the vault, gets no more writable folders.
- Add a "Silent turn timeout" advanced setting for how long a turn may go without any response before it is stopped, for every provider. It stays at 10 minutes unless you change it; 0 never stops a silent turn. The turn time limit still applies, and Antigravity keeps its fixed 30-minute limit.

### Fixed

- With Grimoire Core, Claude threads now honor “Enable Chrome extension”. It takes effect in a new thread; read-only threads stay without it.
- Threads run through Grimoire Core now work in their project's folder. Before, every Core turn ran at the vault root, so the folder's `CLAUDE.md` and `.claude` settings were not applied. Claude turns still inherit the vault root's `deny` and `ask` rules. Grimoire and Core have to be updated together.
- Antigravity now honours the "Maximum turn duration" setting in both ACP and print fallback modes (including `0` for no limit, forwarded to `--print-timeout` as `0s`) instead of stopping after a fixed 30 minutes.
- A Claude thread stopped with Stop Response no longer stays listed as working in the Threads view. A sub agent the stopped reply was waiting on, or the last words of that reply, kept counting as work in the background; a command left running in the background is still listed until it ends. That sub agent also no longer keeps Claude from restarting for changed settings or from closing an idle process.
- The notice about a project folder's own allow rules is shorter, naming two rules cut to a line each, and appears once per folder instead of each time the rules change.
- A new chat now keeps its provider session once its first reply is saved, rather than only after a restart. Without it a Claude chat could not see that its sub agents had finished, refused to end its turns until the CLI gave up with "The provider ended the turn without producing a result", and listed no sub agents.
- A background sub agent that finished after the reply which started it no longer stays recorded as running, which kept Claude from ending later turns and showed it as failed after a reload. An agent whose end nobody saw now reads as outcome unknown.
- Coming back to Chat from another view keeps your place in the conversation instead of landing on the first message.
- The context gauge keeps the window Claude reported while the next reply is written, rather than falling back to a smaller guess and reading near full.
- A Claude answer that starts on its own, after a background command or subagent finishes, is now kept in the conversation. Before, it was dropped, and one that was being written while you sent a message ended your turn, so the reply to your message never appeared.
- Apply each streamed event once when writing control records is slow, such as in a synced folder. Earlier tool calls and thoughts could be applied again during an answer, which broke its text into fragments.
- Wait and retry when another program, such as a sync client or a virus scanner, briefly holds one of Grimoire's vault files, instead of failing with `EBUSY`. A leftover backup that stays held no longer fails a write that was saved.
- Start normally when an interrupted write has left an empty file in the execution control store, instead of refusing every turn with "Execution control store requires migration". The empty file is moved to `.grimoire/control-quarantine/` and a notice says so.
- Keep a long pasted draft inside the composer after its height has been changed by dragging. The dragged height is now a minimum, so the box grows with the text and then scrolls instead of spilling over the chat.
- Show the selector for workspaces without a folder in the composer, where it had been hidden, and keep it current when workspaces change.
- Restore every tab that was open after a restart, even after the tab limit is lowered.
- Delete the Claude transcript of a chat that was stored under a different working folder.
- Keep the name you give a blank chat tab after restarting Obsidian.

### Improved

- The Inbox follows the shared inbox rules (`@naradice/inbox`), the same ones the wordstation inbox server uses; its files are read and written as before. An answer whose delivery failed because its provider is turned off, or that failed five times, is no longer sent again at every start: it waits for your Retry.
- Ask before deleting a single conversation from history. The history search now stays in place while you delete, and answering a dialog or using a menu no longer closes the panel.

## 2.0.16 - 2026-11-28

### Fixed

- Refresh the Antigravity model catalog on demand. The picker uses native model IDs and preserves saved model selections and aliases when upgrading from display names (#301, #302).
- Explain ACP launch failures when Windows blocks the executable or macOS and Linux deny execute permission (#295).

### Improved

- Update the Claude Agent SDK to 0.3.325 and the OpenCode client to 2.3.0.

## 2.0.15 - 2026-11-19

### Fixed

- Explain when an ACP provider disconnects before a chat message is sent (#295).
- Update Hono dependencies to address security advisories (#296).

### Improved

- With debug logging enabled, Grok Build on Windows now records when its process wrapper starts, becomes ready, and exits. Chat and metadata launches are labeled separately, and the log records when Grok answers the chat's ACP handshake (#295).
- Update the Claude Agent SDK to 0.3.319 and the OpenCode client to 2.2.6 (#293, #294).

## 2.0.14 - 2026-11-12

### Added

- Attach files and folders by dragging them from Obsidian's file explorer, Finder or Windows File Explorer onto chat. Vault folders expand into their files, overlapping selections are deduplicated, and external paths use the chat's context selector (#286, #288).

### Fixed

- Open exact vault-relative file paths written in inline code in chat, including paths with spaces. Missing files and fenced code examples remain plain text (#286, #288).
- Prevent late or duplicate Claude results from a previous turn from clearing the current response or restarting its inactivity timer (#285, #287).
- Restore Safe mode for Command Code 1.88.5 and update its setup guidance. Native subagents and codemode batches remain unavailable in Safe because their nested tool calls cannot receive individual Grimoire approvals (#290).

### Improved

- Update the Claude Agent SDK to 0.3.316, tslib to 2.9.1, and development dependencies (#280–#284, #289).

## 2.0.13 - 2026-11-08

### Added

- Antigravity now uses native ACP chat when the installed CLI supports `agy acp`. You can review tool requests in Safe mode, use Plan mode, attach images directly, and resume the same conversation after restarting Obsidian. Older CLIs still use print mode with Auto-approve (#275, #278).

### Fixed

- On Windows, Grimoire preserves the bytes sent to a CLI’s standard input. This fixes Antigravity rejecting the first JSON message because of an extra byte-order mark. Grimoire also launches `agy.exe` directly when it cannot detect the full path (#276, #277).
- Restored Antigravity vault skills in the slash-command menu (#262).
- Claude Code now keeps follow-up instructions sent during a response attached to the running turn. Cancelling the turn also withdraws queued instructions (#274).
- CLI discovery now checks your configured paths and `PATH` before common installation directories, so an older Homebrew copy no longer takes precedence over a CLI selected through `PATH` (#279).

### Improved

- Updated provider setup and troubleshooting guidance across all ten supported languages, including Antigravity ACP, Reasonix 2.58, OpenCode V2 and image support (#279).
- Updated the Claude Agent SDK to 0.3.310, the OpenCode client to 2.1.4 and the MCP SDK to 1.32.2 (#269, #270, #271).

## 2.0.12 - 2026-10-30

### Fixed

- Use the native Node launcher for Command Code Safe mode on Windows.
- Deliver stdin EOF to Windows CLI processes and preserve their exit codes.
- Update the transitive Hono server dependency to fix a static-path middleware bypass.

### Improved

- Update the Claude Agent SDK to 0.3.303 and the OpenCode client to 2.0.32 (#263, #264).

## 2.0.11 - 2026-10-24

### Fixed

- Prevent IME candidate keys from triggering composer actions, and defer context updates and resize measurements until composition ends (#260, #261).
- Keep slash-command filtering and selection consistent while provider commands load, and prevent dismissed menus from reopening (#260, #261).
- Preserve MCP server selection updates when the mention menu is dismissed (#261).
- Update vulnerable transitive dependencies (#261).

### Improved

- Update the Claude Agent SDK to 0.3.300 and the OpenCode client to 2.0.29 (#257, #258).

## 2.0.10 - 2026-10-18

### Fixed

- OpenCode V2 model discovery uses saved Console credentials, restoring eligible OpenCode Go and paid OpenCode models without creating metadata chat sessions. Restart Grimoire after updating, then click **Refresh all models** in its OpenCode settings (#253, #254).
- Keep OpenCode native question replies and cancellation compatible with client 2.0.24 (#252).
- Update dependencies to resolve security advisories (#250).

### Improved

- Update the Claude Agent SDK to 0.3.291 and the MCP SDK to 1.31.0 (#239, #248, #250).

## 2.0.9 - 2026-10-03

### Fixed

- Completed reasoning blocks with zero or unknown duration show "Thought" without seconds, both live and in reopened chats. Positive durations keep their existing labels (#237, #238).
- Update the vulnerable transitive Hono dependency to 4.13.9 (#238).

## 2.0.8 - 2026-09-30

### Fixed

- Claude Code discovers all models from custom Anthropic-compatible endpoints, uses endpoint display names, and keeps configured defaults and custom IDs available. Refresh falls back to native discovery when model listing is unavailable (#235, #236).
- Claude Code rereads user, project, and local settings when refreshing models. Changing profiles, removing stale selections, and switching back to an earlier configuration update the picker without restarting Obsidian (#235, #236).
- Update vulnerable transitive dependencies (`fast-uri`, `ip-address`, and `brace-expansion`) and use a patched Moment version for the development-only Obsidian SDK (#236).

### Improved

- Update the Claude Agent SDK to 0.3.278 (#234).

## 2.0.6 - 2026-09-26

### Fixed

- Claude has a separate 60-second startup and configuration budget, avoiding premature turn rejection while the CLI initializes. Startup failures include sanitized diagnostics; cancellation remains bounded (#225, #226).
- Command Code Safe mode supports the verified 1.66.0 npm release alongside 1.53.0, including tool approval, denial and cancellation (#227).
- Pi displays context occupancy reported by pi-acp 0.0.34 or newer, preserving the model's reported window size across turns and restored sessions (#228, #229).

## 2.0.5 - 2026-09-24

### Added

- OpenCode V2 support alongside V1, with persistent sessions, native history, permission prompts, question cards, model controls, and cancellation. Verified with OpenCode 2.0.15 and 2.0.16 (#220, #223).

### Fixed

- Codex model refresh discovers the current CLI catalog and updates existing chat tabs while preserving their selected model and turn options. Failed refreshes no longer show a success notice (#219).
- Qwen session configuration has its own 30-second budget for model, mode, and effort changes, avoiding premature turn rejection without extending cancellation deadlines (#218, #221).
- Claude loads user settings, including `apiKeyHelper`, in Safe and Plan as well as Auto-approve. Authentication no longer depends on the selected work mode (#222, #224).
- OpenCode V2 waits for managed permission modes to load instead of retaining an incomplete ACP catalog. V2 history and spend use its native storage format (#220, #223).
- OpenCode and MiMoCode use the new model's reasoning options after a model switch instead of applying options from the previous model (#223).

### Known limitations

- OpenCode V2 external and conditional forms and SSE MCP transports are not supported. See the [OpenCode V2 setup and compatibility guide](https://github.com/sandsaber/Grimoire/blob/main/docs/opencode-v2-compatibility.md) for setup steps and verification boundaries.

## 2.0.4 - 2026-09-21

### Fixed

- Idle provider processes are released when the last tab leaves a conversation. An admitted turn continues in the background and releases its process after its result is saved; native background tasks remain protected. Adapter-owned sessions also force cleanup when cancellation outlasts the bounded wait (#216).

### Added

- Advanced → "Idle process timeout": a conversation with no turn running lets its provider process go after this many minutes (default 30) and resumes it on the next turn. Set 0 to keep processes for as long as their tab is open (#216).

## 2.0.3 - 2026-09-21

### Added

- Pi provider through separately installed Pi and pi-acp, with model selection, native images and session resume (#207). pi-acp 0.0.33 does not support `max` effort; see the README.

### Fixed

- Reasonix image attachments can be sent as vault file references when enabled in provider settings (#206).

## 2.0.2 - 2026-09-19

### Fixed

- Reasonix restores the saved conversation when a successful native session load returns an empty history after a restart.
- Restored chats keep readable model names when their provider is disabled in the model picker.
- Reasonix no longer displays per-turn token totals as context occupancy. The header shows an unknown reading instead of a percentage when the CLI reports no occupancy, including for saved readings from older builds (#201, #203).
- Custom context limits refresh and persist remembered non-authoritative usage in open and restored chats (#203).
- Repeated approval events no longer reopen resolved interactions. Startup recovers stale interaction-create transactions without overwriting answers, and unexpected startup failures show their cause (#202).

## 2.0.1 - 2026-09-18

### Added

- Command Code image attachments through vault file references, enabled in provider settings for models that can read images (#198).
- A searchable Command Code model selection in settings. The CLI catalog stays dynamic; refresh preserves the models chosen for the chat picker (#114).
- One model selection design for OpenCode, MiMoCode, Kimi Code, Grok Build and Command Code: selected rows with aliases, a searchable catalog, and Refresh all models. Command Code aliases are shown in chat and survive refresh (#114).

### Improved

- Load full transcripts only for restored or opened chats and initialize provider workspaces on first use, reducing startup work in larger vaults (#196).
- Batch Markdown updates during long streamed responses while preserving immediate first output and the final answer (#196).

### Fixed

- Missing saved images now stop a send with a visible explanation and preserve the draft. Queued sends and steering hydrate their own attachments before provider dispatch (#198).
- Queued text messages no longer borrow image attachments from a newer composer draft. Grok Build no longer advertises image input unsupported by its current ACP handshake; saved image requests receive an explicit error (#198).
- Reasonix 1.38.10 can start turns with its new permission presets while older CLI versions remain supported. Configuration failures now show their actual cause instead of suggesting a missing session (#197).
- Reasonix keeps the current session model when none was explicitly selected and avoids reapplying an unchanged model or thinking level, which could discard conversation context between turns.

### Known limitations

- Devin CLI 3000.10.31 with `swe-1-6-slow` can report image attachments as unavailable despite advertising image support. This was reproduced both through Grimoire and directly through the CLI; text, tools, session resume and cancellation passed live checks.

## 2.0.0 - 2026-09-17

A redesigned workspace that follows your Obsidian theme, with more reliable agent runs and easier context management. Existing conversations, settings, and provider files carry over without migration.

### Added

- Devin and Reasonix as opt-in providers, with live model discovery, permission controls, native resume, and managed MCP servers. Reasonix also reports turn usage and model-specific reasoning effort (#108).
- Command Code as an opt-in provider, with streamed answers and tools, live models, reasoning effort, native resume, context estimates, and host-specific CLI settings. Safe mode requires the verified 1.53.0 npm installation and disables native subagents; Auto-approve retains the CLI's native rules. Images, Plan mode, slash commands, auxiliary tasks, fork, and rewind are not exposed.
- One searchable context manager for notes, mentions, and external files, with multi-select removal and estimated token costs. Missing files and context overflows remain visible; the Add picker supports attaching several notes in one visit.
- Recovery records for interrupted runs and agent work after a restart. Stored locally in `.grimoire/control/`, they contain no prompts, transcripts, secrets, or raw provider payloads.
- A configurable turn duration limit: 30 minutes by default, or 0 for no ceiling, separate from the 10-minute inactivity timeout (#145).
- Optional labels for all Chat, Sources, and Context panels, plus title-origin markers and a Regenerate title action in history (#161).

### Improved

- The Nordic interface follows the vault's theme and accent throughout: quieter message cards, compact tool steps, underlined tabs, provider marks, and native settings controls.
- Chat history opens beside its button. Two-line rows keep titles clear of hover actions; conversation navigation lives in the panel rail.
- Plans, questions, and permissions share numbered decision cards. Tab actions and previously mouse-only controls are keyboard accessible.
- Every turn records one outcome. Dropped connections, rejected starts, and unconfirmed results are shown explicitly; cancellation waits for provider confirmation before its outcome is saved.
- Session updates preserve changes made by other views of the same conversation. Earlier metadata remains readable and is updated in place on the next save.
- The bundled changelog is compressed to help keep the plugin within Obsidian Sync Standard's 5 MB asset limit.

### Fixed

- Stop is available for ordinary turns, and active output resets the inactivity timer instead of healthy runs timing out (#145).
- Multi-choice permissions no longer select the first answer through generic approval shortcuts. Command Code blocked tools settle correctly, and work-mode menus retain provider-specific labels.
- Restored readable code-block sizing and current-turn context usage for Grok Build, Kimi Code, and Qwen Code.
- OpenCode resumes saved sessions correctly. Cancelling title generation affects only its own tab, and history no longer leaves completed, failed, or interrupted title jobs spinning (#161).

## 1.3.2 - 2026-09-06

### Added

- Image attachments for Antigravity, passed as temporary files and removed after the turn. Reattach an image for follow-up questions because print-mode history does not retain it.
- Auto-rename from tab controls, with generated titles in the interface language (#120, #123).
- Refresh models in Codex, Gemini CLI, and Qwen Code settings (#129, #131).

### Improved

- Images are resized to at most 2000 px and stored once by content in `.grimoire/attachments/`. Existing attachments remain readable; closing the viewer with Escape leaves the running turn intact (#126).
- More distinctive fallback titles, no leaked context wrappers, and consistent 100-character limits that preserve emoji (#118, #124).

### Fixed

- Reopening Claude chats no longer duplicates messages; existing duplicates are repaired on open (#127, #128).
- Restored ACP session resume when providers omit the session ID from their reply, and preserved image attachments when rebuilding native history.
- Codex retains attachment names and thumbnails without exposing internal image wrappers.
- Model catalogs refresh after in-place CLI upgrades, and model labels containing bracketed slashes remain intact (#129, #131, #132).
- Grok Build respects locally configured models in both chat and auxiliary tasks (#121, #122).
- Unsupported Claude question dialogs remain unanswered instead of being reported as dismissed (#109).
- Updated Claude Agent SDK to 0.3.241 and resolved production `fast-uri` and `qs` advisories.

## 1.3.1 - 2026-08-31

### Fixed

- Restored Codex questions in Safe and Auto modes without breaking older CLIs (#110).
- Rendered Claude's native user-dialog questions in the shared question UI, preserving denied permissions and explicit dismissal outcomes (#109).

## 1.3.0 - 2026-08-29

### Added

- Editable follow-up queues with remove, clear, steer, and resume controls.
- A visible notice when a saved session cannot resume and its replacement starts without earlier context.
- Manual refresh for Claude models and slash commands.

### Improved

- Antigravity streams answers and tool activity as they arrive.
- Grok Build offers the selected model's native effort levels, including `xhigh` where supported.
- Cached catalogs and Claude commands avoid repeated discovery sessions; they refresh when configuration changes or on request.

### Fixed

- Failed resumes no longer resend the entire transcript or mistake authentication errors for missing sessions (#99).
- Queued messages stay in their conversation and original order, and remain recoverable after a failed or cancelled turn.
- Rendered LaTeX-delimited math correctly (#81).
- Model caches remain scoped to their CLI configuration and populate when CLI paths resolve after startup (#98).
- Removed redundant Claude command-cache writes and completed localized Grok subagent labels.


## 1.1.10 - 2026-08-25

### Improved

- Stopped the Gemini and Qwen model pickers from launching their CLI every time the dropdown opens. Discovery booted the real CLI over ACP and created a session on each open, which stalled the menu for seconds and flashed a console window on Windows; both providers now reuse the cached catalog like Codex and OpenCode already did, and rediscover immediately when the resolved CLI path or environment changes.

### Fixed

- Stopped Claude from starting a billable Claude Code session on every plugin load just to list models. The ten-minute throttle lived only in memory and nothing seeded it from the catalog already on disk, so each start probed again even with no Claude tab open (#84).
- Restored the plan panel in Claude chats. Claude Code 2.1.233 retired the TodoWrite tool in favour of incremental task tracking, so plans silently stopped appearing - nothing errored, the panel simply never filled. Grimoire now follows the task calls and rebuilds the plan from them.
- Updated the Claude Agent SDK to 0.3.233.

## 1.1.9 - 2026-08-22

### Fixed

- Fixed Antigravity turns failing with `spawn ENAMETOOLONG` on Windows once the conversation grew past roughly 32k characters: when `agy` supports it, the prompt now travels over stdin as stream-json instead of one oversized command-line argument (#69).
- Stopped Antigravity from killing healthy turns at the five-minute mark: the print run now follows a 10-minute inactivity timer refreshed by CLI output and `agy` log-file growth, with a 30-minute absolute ceiling and `--print-timeout 29m` so the CLI self-terminates with a structured result first (#70).
- Kept a fully streamed Antigravity answer even when `agy` flags a run-level error after the agent has already responded — refused tool arguments, stale task kills, scheduler conflicts, and cancellations now surface as a trailing warning note instead of discarding the reply.
- Fixed OpenCode, MiMoCode, and Kimi Code being fully broken on Windows (empty model list, no chat turns): a file-based `OPENCODE_CONFIG`-style env var makes the CLIs' ACP mode hang or crash, so the managed config now travels as config content only and the system prompt is inlined into the config.

## 1.1.8 - 2026-08-20

### Fixed

- Fixed Antigravity on Windows hanging until timeout with no output when the CLI resolves to a `.cmd`/`.bat` wrapper or a bare command name: the multi-line print prompt now reaches `agy` intact through an explicitly quoted `cmd.exe` invocation instead of Node's unquoted `shell: true`.
- Added the vault root to the Antigravity agent workspace: Grimoire probes `agy --help` once for `--add-dir` support and passes `--add-dir <vault>` to `agy --print`, so the agent works directly on your notes and `.cmd` wrapper workarounds are no longer needed.
- Honored Stop while Antigravity is still starting up: a cancelled turn now ends immediately instead of launching the CLI anyway and running to completion.
- Made Antigravity vault skills appear in the slash menu and expand reliably when invoked, instead of silently passing the raw `/skill` text to the model.
- Serialized concurrent Grok Build runtime restarts so rapidly opening chats no longer races the agent startup and interrupts the first turn.

## 1.1.7 - 2026-08-15

### Improved

- Refresh Grok Build models from the live `grok models` list when chat opens or you open the model picker, so new models appear without disabling and re-enabling the provider.

### Fixed

- Stopped OpenCode, MiMoCode, and Kimi Code from flipping Auto-approve to Safe when the first message creates a session.
- Stopped Grok Build from aborting later turns with a raw `Invalid params` error, leaking MCP stderr into the chat, and dropping the question when you reopen the conversation.
- Surfaced Grok 4.6 from the live CLI catalog (with the on-disk cache as fallback) instead of staying stuck on a previously seeded Grok 4.5 default.
- Hid Grok Build's injected workspace `<rules>` dump (AGENTS.md / user rules) when reopening a conversation, so it no longer appears as the first chat message.

## 1.1.6 - 2026-08-14

### Fixed

- Kept non-Latin CLI output intact when a multibyte character is split across process output chunks, so Chinese and other non-ASCII text no longer shows replacement characters in Antigravity responses and model names or in ACP provider error details.
- Recovered Grok Build answers from Grok's own session log when a finished turn never delivered its final message, instead of failing the turn with a misleading "no response" error.

## 1.1.5 - 2026-08-10

### Improved

- Kept recently used provider runtimes warm in a bounded cache so switching tabs avoids unnecessary restarts while older inactive runtimes are reclaimed predictably.
- Made model catalog refreshes responsive with stale-while-revalidate caching keyed to provider configuration, so menus stay usable while updated models load.
- Moved OpenCode, MiMoCode, and Kimi Code history, usage, and session-error reads to shared asynchronous SQLite access to avoid blocking the Obsidian UI.
- Respected custom Claude Code configuration directories across agents, plugins, history, and sidecar data, and safely discovered relocated SDK sessions without scanning outside the configured roots.

### Fixed

- Restored Grok Build responses that arrived through alternate session notifications and deduplicated mirrored events, fixing turns that could appear to return no answer.
- Recovered Codex turns when the app server reports completion before the expected terminal stream event, while preserving genuine empty-response failures.
- Treated missing saved sessions consistently for OpenCode, MiMoCode, and Kimi Code so stale session IDs fall back to a fresh session without surfacing misleading errors.
- Kept provider usage details in the compact accessible tooltip and removed the oversized duplicate message that could overflow narrow chat panes.

## 1.1.4 - 2026-08-09

### Improved

- Improved Obsidian community-review compatibility by allowing scanner dependency installation across npm versions, replacing the flagged YAML parser, and avoiding partially supported CSS features.
- Kept recoverable ACP session-resume failures in debug logs instead of showing alarming notices when Grimoire can safely start a fresh provider session.

### Fixed

- Restored Antigravity model selection by parsing the tab-separated `agy models` output correctly and repairing affected saved model entries automatically.
- Prevented the compact composer toolbar from overflowing when the input is resized to its minimum height, including when themes change the wrapped toolbar size.
- Hid Grok Build's internal `user_info` and `user_query` wrappers when importing or hydrating conversation history.
- Prevented ACP session loading from crashing when a provider reports a tool call without an optional location path.

## 1.1.3 - 2026-08-08

### Added

- Redesigned Settings into four stable top-level tabs (General, Providers, Advanced, About) with a compact provider card grid, inline enable toggles, and a full-width provider details panel instead of one top-level tab per provider.
- Added Advanced hub management for provider skills, subagents/agents, MCP servers, environment variables, and commands, including vault skill catalog entries and Gemini/Qwen agent and command editors.
- Added Grimoire-owned ACP MCP storage under `.grimoire/mcp/<provider>.json` and inject those servers into ACP provider sessions.

### Improved

- Report provider card status as CLI detected or not detected only, without starting model-catalog discovery just to fill the settings overview.
- Resolve Gemini, Qwen, Grok Build, OpenCode, MiMoCode, and Kimi Code CLIs from configured paths, provider `PATH`, the enhanced GUI process `PATH`, and provider-specific fallbacks so PATH-installed binaries are detected reliably.
- Rebuild the live Settings UI immediately when the language changes so tab labels and lazy content switch without reopening the settings window.
- Harden ACP session resume for OpenCode-family providers and Grok Build: failed `session/load` keeps native store paths for history hydrate, notifies the user, and starts a fresh session instead of wiping recoverable state.
- Split the large chat tab implementation into focused settings, DOM, scroll, context, and provider UI modules for clearer ownership and safer maintenance.
- Derive `TranslationKey` types from the English locale catalog so every UI string stays type-checked as translations grow.
- Refresh README settings screenshots to match the current settings hub.

### Fixed

- Close symlink-based workspace path escapes in ACP containment checks by resolving symlink ancestors and path segments with realpath-aware checks.
- Route Gemini ACP permission requests through the shared approval UI and keep write approvals consistent across ACP providers.
- Prefer built-in/default model ownership when several providers claim the same model id, and set Codex as the product default chat provider.
- Invalidate in-flight tab and stream work on teardown so abandoned turns cannot write into the wrong surface.
- Scope bang-bash to the active tab provider and tighten related safety and accessibility edge cases.
- Prevent `path` unit tests from leaking a `realpathSync` mock into later suites.

## 1.1.2 - 2026-08-04

### Added

- Added Grok Build subagent lifecycle rendering from native spawn, wait, completion, failure, and asynchronous activity.

### Improved

- Migrated the primary compiler and typecheck path to native TypeScript 7.0.2 while retaining the TypeScript 6 compatibility API required by current ESLint and Jest tooling.
- Synced the English and localized README documentation with the 1.1.0 tab, history, navigation, completion-time, Parallel workers, settings, and composer experience; added Korean and Portuguese variants.
- Clarified all provider account, network, storage, and dependency-review boundaries, including the current MCP SDK and patched dependency targets used by the release gate.
- Updated direct and transitive dependencies to their latest compatible releases, refreshed tracked advisory floors, and kept the Obsidian-pinned CodeMirror packages on their required peer-compatible versions.
- Refined chat history, navigation, tool-call, tab, composer, context-usage, and subagent surfaces for more consistent responsive behavior and accessibility; kept the plugin version in Settings instead of the chat header.
- Redesigned permission requests with a clear full action or target, readable long-command previews, separate project and user persistence choices, compact vertical actions, keyboard shortcuts, and accessible labeling while preserving provider-native decision values.
- Showed the Stop control while a parent turn has detected subagent activity and kept Escape available as the general active-turn interrupt without presenting the control as individual background-agent cancellation.

### Fixed

- Completed localization for plugin commands, the ribbon, resume and instruction surfaces, What's New, inline editing, storage, and common file/context notices across all ten UI languages; registered command and ribbon labels now refresh immediately when the language changes.
- Kept every permission decision reachable in short panes, preserved full requested-action labels, and prevented long permission content from clipping the dialog.
- Kept TODO and progress summaries from appearing complete while work remains, and normalized Grok subagent labels and lifecycle states from native tool activity.
- Prevented Qwen child-agent streams from leaking into the parent response and restored parent-session context-window reporting for turns that use subagents.

## 1.1.1 - 2026-08-03

### Improved

- Shortened Qwen Token Plan model names in the compact composer toolbar while preserving the full account-plan label in the model menu, search, accessibility name, and tooltip.
- Updated GitHub release automation and shared MCP dependencies to their current compatible releases.

### Fixed

- Loaded every model reported by the signed-in Qwen Code account, including Token Plan and DeepSeek models, instead of keeping an older GLM-only visibility cache.
- Applied the same authoritative live-catalog reconciliation to Gemini CLI (Legacy) and Antigravity so newly reported models cannot remain hidden behind stale saved model lists.

## 1.1.0 - 2026-08-03

### Added

- Completed the Grimoire interface translation catalog across all ten supported languages, covering chat controls, tool activity, plans, permissions, background tasks, history, settings, provider configuration, notices, and accessibility labels.
- Added browser-style tab management with right-click actions to close, close others, close tabs to the right, rename, or duplicate a tab; middle-click closing; and a timed Undo action that restores closed tabs with their drafts and position.
- Added direct open-in-new-tab actions to chat history, including modifier-click and middle-click workflows, while keeping renamed conversations synchronized across open Grimoire views.
- Added a five-way floating navigator for long conversations with top, previous prompt, conversation directory, next prompt, and bottom controls.
- Added localized completion timestamps beside message copy actions, with compact same-day formatting and full date/time tooltips.
- Added a redesigned **Parallel workers** approval card that shows the inherited model, lets users choose which proposed tasks to run, and launches only the selected worker tabs.

### Improved

- Rebuilt Settings on Obsidian's declarative Setting API with native settings search, theme-aware sections, consistent control sizing, accessible provider-tab overflow, and a permanent What's new entry.
- Unified provider settings across Claude Code, Codex, OpenCode, Grok Build, MiMoCode, Kimi Code, Antigravity, Gemini CLI (Legacy), and Qwen Code, including provider-local enable controls, model search and aliases, and consistent agent, command, environment, and CLI-path editors where supported.
- Reworked the composer into a compact responsive toolbar with consistent model, reasoning, permission, service-tier, MCP, external-context, workspace, usage, and Parallel workers controls.
- Kept model menus usable while live catalogs refresh or fail by preserving fallback choices, grouped provider search, account usage readouts, and provider branding.
- Unified spacing, typography, copy feedback, status treatment, and accessibility across messages, thinking, tool calls, diffs, questions, permissions, plans, progress, and subagent blocks.
- Used each provider's registered display name and color for model groups, tab activity, runtime-context activity, and diagnostics instead of falling back to Claude styling for newer providers.

### Fixed

- Kept long What's New cards compact with an independently scrollable release-notes body while leaving the title and actions visible.
- Reported missing or unlaunchable Codex and ACP provider CLIs immediately with the real command or working-directory error instead of hanging until the 30-second initialization timeout.
- Preserved terminal process failures for late transport subscribers, rejected requests against already-closed transports, and made Windows command-shim startup and shutdown handling more reliable.
- Prevented the same stored conversation from opening in multiple tabs or Grimoire views, avoiding competing saves and stale message overwrites.
- Localized common startup, runtime-readiness, session-creation, and request failures for Gemini CLI (Legacy), Qwen Code, OpenCode, MiMoCode, Kimi Code, and Grok Build; localized empty-response failures for OpenCode, MiMoCode, and Kimi Code; and localized provider-specific Claude and Antigravity failures across every supported language.
- Standardized the user-facing **MiMoCode** name in settings, commands, permissions, and diagnostics.
- Rejected unknown provider identifiers when loading stored sessions while preserving legacy sessions that predate provider metadata.

### Compatibility

- Grimoire now requires Obsidian 1.13.0 or newer.

## 1.0.40 - 2026-07-31

### Added

- Added the opt-in Qwen Code ACP provider with native persistent sessions and resume, live model and mode discovery, streaming activity, image input, commands, file approvals, and usage metadata when Qwen reports it.
- Added Qwen reasoning effort controls and structured Qwen questions in the shared inline question UI.

### Improved

- Made long provider waits visible after 10 seconds without output by showing the active provider and elapsed time; the indicator pauses for questions and permissions.
- Made horizontally scrolling provider settings tabs easier to use.

### Fixed

- Applied Qwen's selected effort with its native `/effort` command before the next normal turn and retained it for the active session.
- Rendered Qwen's actual structured questions and answer controls instead of showing a generic permission request.

## 1.0.39 - 2026-07-27

### Improved

- Loaded Claude models, context metadata, and supported effort levels from the authenticated Claude Code runtime, with saved, API, and built-in fallbacks when live discovery is unavailable.
- Recognized Claude Sonnet 5 as a native 1M-context model and removed the obsolete manual Opus and Sonnet 1M toggles.

### Fixed

- Preserved each conversation's selected model across tab switches, reloads, forks, and sends for every provider, including explicit conversation-model selection in Gemini and Antigravity.

## 1.0.37 - 2026-07-25

### Fixed

- Resolved the `@hono/node-server` dependency advisory reported by Obsidian community-plugin review by pinning its patched 2.0.11 release. The server adapter remains excluded from Grimoire's bundled plugin runtime.

## 1.0.36 - 2026-07-25

### Added

- Added a global **Excluded folders** setting next to excluded tags. Notes inside these folders are kept out of automatic context, search, linked-note loading, editor selection, Canvas context, and project workspaces unless the user explicitly includes a path with `@`.

### Improved

- Streamlined Grimoire's shared agent prompt to reduce context overhead, preserve provider-native project instructions, and clarify vault paths, turn context, excluded-folder boundaries, Obsidian conventions, and image handling.
- Updated compatible production and development dependencies, including Claude Agent SDK 0.3.220 and patched transitive releases for Hono, Fast URI, and Express body parsing.
- This update changes foundational agent guidance. If tasks start working worse or you notice a provider-specific regression, please [open an issue on GitHub](https://github.com/sandsaber/Grimoire/issues).

## 1.0.35 - 2026-07-20

### Improved

- Made Grimoire settings discoverable through Obsidian 1.13 settings search while preserving the existing settings UI on Obsidian 1.12.7.
- Refreshed compatible project dependencies and aligned the minimum supported Obsidian version with the tested 1.12.7 stable release.
- Updated localized Grok Build documentation for Grok 4.5 model discovery and unified weekly usage reporting.

### Fixed

- Aligned HTML and SVG creation with Obsidian's DOM helpers and removed the partially supported completed-task decoration color flagged by community-plugin review.

## 1.0.34 - 2026-07-19

### Added

- Added repository contribution guidelines and a pull request template covering architecture, security, testing, attribution, and release expectations.

### Improved

- Aligned Grok permission modes with native Grok Build launch behavior while keeping the user's saved Safe, Auto-approve, or Plan choice authoritative.

### Fixed

- Launched Grok Build with its native `--always-approve` flag in Auto-approve mode so approved write operations do not prompt again. (#10)
- Reconciled saved Grok models with the account's current ACP catalog and stopped sending retired model IDs through `session/set_model`.
- Restored Grok's unified weekly usage indicator, reset date, and extra-credit balance through the native billing contract with authenticated compatibility fallbacks.
- Kept Grok's synthetic skills reminders out of visible chat history, including reminders already imported into failed conversations.
- Loaded older Grok sessions whose ACP model records omit display names or the current model instead of failing during normalization.

## 1.0.33 - 2026-07-12

### Added

- Added task-level progress updates for Codex reasoning summaries and ACP plans from OpenCode, MiMoCode, and Kimi Code.
- Added shared provider-error classification for authentication, quota, rate-limit, unavailable-model, and transport failures.

### Improved

- Asked every main agent to communicate meaningful phase changes, recovery attempts, and completion outcomes without exposing private reasoning.
- Reworked permission requests with semantic command summaries, full-command tooltips, clearer shell copy, responsive actions, and readable multi-line commands.
- Reduced Codex tool noise by keeping typed tool activity while suppressing duplicate raw execution wrappers.

### Fixed

- Reconnected OpenCode, MiMoCode, and Kimi Code after early JSON-RPC transport closures without reviving stale turns during runtime cleanup.
- Recovered hidden MiMoCode API errors from native session metadata, preserved them in restored history, and switched unsupported Ultraspeed selections to an available base model.
- Replaced empty ACP turns with actionable errors and recorded successful prompt enqueue metadata consistently.
- Normalized Grok execute approvals as shell commands and prevented long permission titles from breaking the dialog layout.

## 1.0.32 - 2026-07-12

### Improved

- Documented Grimoire's composer keyboard shortcuts across every localized README.

### Fixed

- Made `Shift+Tab` cycle the complete Safe, Auto-approve, and Plan permission sequence instead of skipping Auto-approve. (#6)

## 1.0.31 - 2026-07-12

### Added

- Added a translated **Delete all** action to History, with a confirmation dialog before clearing every saved conversation.

### Improved

- Made the Codex plan-usage indicator explicitly show used quota and the time of its last successful refresh.

### Fixed

- Restored complete Grimoire chat history when a Codex replacement session persists only a replayed suffix.
- Kept Codex replay prompts, selected-file context, and injected plugin instructions out of visible user message bubbles.
- Correctly marked context files as loaded when a shell command reads the file successfully before a later command segment fails.

## 1.0.30 - 2026-07-11

### Fixed

- Preserved the visible Grimoire conversation when Codex or Gemini must create a replacement native session, while avoiding duplicate history during normal session continuation.
- Restored prior conversation context when OpenCode, MiMoCode, Kimi Code, or Grok retries a turn in a newly created ACP session after a transport failure.

## 1.0.29 - 2026-07-10

### Fixed

- Loaded Codex model options from the signed-in CLI account and kept the last successful catalog, so account-specific GPT-5.6 variants remain available in the picker after restarting Obsidian.
- Added diagnostic logging for Codex model catalog refreshes instead of silently falling back to the static model list when discovery fails.

## 1.0.28 - 2026-07-09

### Fixed

- Restored visible chat history after restarting Obsidian by keeping a Grimoire display fallback when provider-native transcripts are unavailable.
- Passed pinned vault `@` files into provider prompts so instructions selected with `@instructions.md` are available to Codex, OpenCode, Grok, MiMoCode, Kimi Code, Antigravity, and Gemini turns.
- Marked the current note chip as the default edit target when users ask to apply instructions without naming another target file.
- Aligned Codex turn context with Grimoire's shared XML context format and kept appended context out of restored user-message display text.

## 1.0.27 - 2026-07-07

### Fixed

- Fixed model picker search so multi-word queries such as `claude sonnet` match across provider names and model labels.
- Kept Claude Code's `Sonnet 5` alias discoverable when Antigravity also exposes older Claude Sonnet models.

## 1.0.26 - 2026-07-02

### Improved

- Redesigned the Plan complete approval surface with a collapsible card, rendered plan preview, permission summary, and keyboard-friendly approval rows.
- Kept plan approval in the current provider session so Claude Code exits Plan mode cleanly without starting a separate Grimoire session.
- Documented the new Plan complete approval behavior across the README set.

### Fixed

- Removed the unsupported Approve (new session) path from ExitPlanMode and the related pending new-session state.

## 1.0.25 - 2026-06-26

### Improved

- Added Plan mode to the shared permission control so supported providers can cycle through Safe, Auto-approve, and Plan from the composer.
- Documented both ways to enter or leave Plan mode: the permission control and the `Shift+Tab` shortcut.
- Documented how Claude Code `AskUserQuestion` and Codex `request_user_input` appear in Grimoire's shared inline question UI.

### Fixed

- Normalized the Plan permission label across Claude and Codex.
- Removed the Plan-only composer border so Plan mode uses the same inactive composer styling as Safe and Auto-approve.

## 1.0.24 - 2026-06-21

### Fixed

- Bundled What's New release notes into the plugin so Obsidian auto-updates can show them without downloading extra files.
- Removed the unsupported `CHANGELOG.md` release asset from the Obsidian release package.

### Improved

- Added a direct Full changelog link from What's New surfaces to the repository changelog.

## 1.0.23 - 2026-06-21

### Added

- Added a bundled changelog as the source of truth for Grimoire release notes.
- Added a one-time What's New card inside the Grimoire chat window after updates.
- Added a persistent What's new action in Settings for manually opening the current release notes.

### Improved

- Kept automatic release notes inside Grimoire's own window instead of showing a global Obsidian modal.

## 1.0.22 - 2026-06-20

### Added

- Added Antigravity CLI support with provider settings, launch handling, and model discovery.
- Added Gemini CLI (Legacy) as a provider option for users who still rely on the classic Gemini CLI.

### Improved

- Documented provider limitations and release tag expectations for safer Obsidian releases.

### Fixed

- Fixed Antigravity launch assertions and localized provider limitation copy.
