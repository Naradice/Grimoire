# Claude Provider Agent Instructions

`src/providers/claude/` wraps `@anthropic-ai/claude-agent-sdk` behind Grimoire's execution kernel — `ClaudeExecutionBackend`, presented by `ExecutionChatRuntimeAdapter` — and maintains Claude Code-compatible vault files.

## Runtime Rules

- Preserve provider-native SDK semantics before adding Grimoire-side behavior.
- Persistent query stays alive across turns when possible. Restart only when effective prompt, disabled tools, plugin set, settings source set, CLI path, Chrome enablement, or external context paths require it. The kernel closes it through `suspend()` after the idle timeout and when the tab lets the session go; the next turn resumes `nativeSessionRef`, so the session survives the process.
- Dynamic changes such as model, permission mode, MCP servers, and effort level should use SDK update APIs when supported.
- `createCustomSpawnFunction()` works around Obsidian/Electron process issues. Be careful with Node path resolution and AbortSignal realms. Every SDK launch must go through it: `claudeProcessGate` uses it to keep launches and a CLI update apart.

## Stream and History Gotchas

- The CLI starts turns of its own when background work finishes. Their result names no message of ours and carries a non-human `origin`: it must never end a waiting run. One that runs with no run waiting is held and published whole as `background-turn`; its tool cards are not kept. A turn stopped before its result is not one of them: what it still says naming its own sends is dropped; what names no send is held without counting as a reply until a result says whose it was, then published or dropped as above. The CLI names a send only on a turn's first frames, so a stopped turn's tail normally names none, and a `task_notification` does not end this: the tail may still be coming after it. The tasks the stopped turn was waiting on that are not in the `background_tasks_changed` level stop counting as background work, since the CLI need not report their end, and no longer keep `prepareRun()` from restarting the query or `suspend()` from closing it; their owners stay in `tasks` and `liveTaskIds`, so a notification that comes late still closes them for the run that started them. Known limits: (1) after a stop, until the next result, a reply the CLI begins by itself is not counted while it is written, even one that begins after a notification, so the thread reads as done and a parent may be told before the reply ends (its text is still published at its result); (2) where a stopped turn's tail gets no result, it stays held, and `suspend()` declines meanwhile: a turn the CLI begins by itself is published with the tail's words in front, and a message sent next takes the tail into its own turn; (3) on a CLI that sends no `background_tasks_changed`, a command the stopped turn left running in the background stops counting too, so the thread reads as waiting early.
- The SDK can deliver assistant text twice: streamed deltas and complete assistant messages. Keep deduplication based on whether stream text was seen.
- Usage combines assistant-message input counts with result-message context-window authority. Do not aggregate subagent usage into main-agent context usage.
- Plan indicators come from `ClaudePlanUsageStore`: SDK `rate_limit_event` windows, optional `.grimoire/claude/statusline-usage.json`, and SDK result `modelUsage` cost. Keep quota windows and spend as separate readouts when both exist.
- SDK amnesia is detected when the returned session ID differs from the requested resume ID. The next turn may need full conversation history injection.
- Forks legitimately return new session IDs. Do not treat the first fork session init as amnesia.
- SDK session files are tree-structured. Rewind and re-prompt create branches; branch filtering must preserve tool results belonging to retained ancestors.

## Project Folders

- A chat in a project with a working folder runs there (`runtime/claudeProjectLaunch.ts`). Claude Code reads permission settings from the working directory only, so the vault root's `deny` and `ask` rules are passed through the SDK's `settings`, with path rules re-anchored to the root. `allow`, hooks, `env` and modes are not inherited.
- The CLI accepts a malformed rule in silence. A root settings file or rule that cannot be read or converted must refuse the launch, never be skipped.
- The folder and inherited rules are part of the restart fingerprint.
- In a folder, "Always allow" is saved to `localSettings`: the CLI ignores the folder's shared settings until the workspace is trusted.
- A transcript stays under the directory its session was created in, even when resumed elsewhere. Locate it; do not derive its path from the current folder.
- Auxiliary queries (titles, inline edit) and runtime probes stay at the vault root.

## Storage Rules

- `.claude/settings.json` is Claude Code-compatible. Grimoire manages permissions but must preserve Claude CLI-owned fields.
- `.claude/mcp.json` stores CLI-compatible `mcpServers` plus Grimoire metadata in `_grimoire.servers`.
- Grimoire reads Claude Code plugin discovery state but does not write plugin enablement. Users manage Claude plugins through Claude CLI.
- Slash command IDs use reversible encoding: dashes as `-_`, slashes as `--`.

## Known Exceptions

- `DISABLED_BUILTIN_SUBAGENTS = ['Task(statusline-setup)']` because the statusline setup agent has no meaning in Obsidian.
- `EnterPlanMode` is auto-approved by the SDK and never reaches `canUseTool`; `ExitPlanMode` does go through approval.
