# Gemini Provider Agent Instructions

`src/providers/gemini/` adapts Gemini CLI through ACP using `gemini --acp` over stdio JSON-RPC.

## Current Scope

- Gemini is opt-in and disabled by default.
- Chat execution runs through the kernel: `GeminiExecution` (`src/providers/gemini/execution/`) owns the backend, the permission bridge and the isolated metadata session, and `ApplicationRuntime.createRuntimeFor('gemini')` reaches it through the composition.
- Per-turn prompts include Grimoire context from the active note, editor selection, browser selection, canvas selection, vault search, and project workspace.
- Model and mode discovery come from the reply to `session/new`, which answers with `models` and `modes` and no config options at all, and are stored in provider settings for the UI. Grimoire's three permission modes and the CLI's four (`default`, `autoEdit`, `yolo`, `plan`) are translated in `modes.ts`; neither set may be forwarded as the other.
- Auxiliary workflows such as title generation, instruction refinement, and inline edit are unsupported until a Gemini auxiliary runner exists.
- Plan indicators are spend-only today. `GeminiPlanUsageStore` records ACP cost when Gemini CLI reports it; daily quota remains unavailable until a reliable CLI/API source is wired.

## Boundaries

- Keep Gemini-specific runtime behavior in `src/providers/gemini/`.
- Keep protocol-generic JSON-RPC behavior in `src/providers/acp/`.
- Grimoire-owned MCP servers live in `.grimoire/mcp/gemini.json` and are injected into ACP session creation and loading. Do not rewrite Gemini's native MCP configuration.
- Gemini project skills, commands, and agents use `.gemini/skills/`, `.agents/skills/`, `.gemini/commands/**/*.toml`, and `.gemini/agents/*.md`. Use structured TOML/YAML parsing and preserve unknown fields when editing managed files.
- Prefer live ACP wire traces over guessed event shapes when expanding support.

## Launch

The runtime launches:

```bash
gemini --acp
```

A turn's external folders follow as one `--include-directories <path>` each and are part of the restart fingerprint. The CLI splits a value at commas, so a path containing one is left out. The CLI source applies the flag to ACP sessions too (`acpSessionManager.ts`); this has not been measured against a running CLI. `GeminiAcpFileSystem` admits the same folders for the session that was given them.

Custom CLI paths are stored per host under `providerConfigs.gemini.cliPathsByHost`. If no custom path exists, Grimoire launches `gemini` from PATH.

## Project Folders

Read from the CLI's source (0.72.0), **not measured against a running CLI**.

- A chat in a project with a working folder opens its session there. The whole vault is added with `--include-directories` only when its root has `GEMINI.md` or `AGENTS.md`, which is what keeps them readable: the CLI looks upward only as far as a `.git`.
- The project workspace's vault folders are included the same way, beside the external folders. Vault files are only named in the prompt. Delegated ACP reads and writes are confined to the same folders outside Full access.
- Sessions are saved per directory. `providerState.sessionFolder` records where one was opened and a resumed chat returns there; one without it stays at the vault root.
- Workspace settings, skills, commands and agents come from the folder only. A vault-root `.gemini/settings.json` that restricts tools, MCP servers, security or policies, or a `.geminiignore` with rules, refuses the turn rather than being dropped silently.

## Folder trust and MCP servers (T-127)

Read from the CLI's source (0.73.0), **not measured against a running CLI**.

- Gemini CLI starts no stdio MCP server in a folder it does not trust (`McpClientManager` returns early), and says nothing over ACP. Servers passed to `session/new` / `session/load` are dropped the same way, which is what kept the Grimoire tool relay from the model in an untrusted vault.
- `runtime/geminiFolderTrust.ts` reads the trust the way the CLI does, from the environment Grimoire launches it with: `security.folderTrust.enabled` merged schema default < `system-defaults.json` < user < system, and `trustedFolders.json` from the CLI's global runtime folder (`~/.cache/.gemini` under `SANDBOX=sandbox-exec`), rules compared by their normalised length. In an untrusted folder the relay is not offered and the prompt says the tools are unavailable instead of describing them. Trusting the folder changes the restart fingerprint, so the next turn's process gets the relay.
- Where Grimoire's reading could differ from the CLI's, the trust is `unknown` (T-129): a `trustedFolders.json` the CLI stops on (broken, unreadable, an unknown trust level), a broken settings file, a non-boolean `folderTrust.enabled`, a sandbox the CLI would start and relaunch itself in, and a system or system-defaults file that changes `folderTrust.enabled` (T-131: the CLI skips one whose owner or write access is unsafe, always so under Windows' default `C:\ProgramData`; Grimoire does not check the ACLs). Then the relay is still offered, and the prompt tells the model to say the tools are unavailable if they are not in its function list. A person whose tools work keeps them.
- Grimoire does not trust a folder on the person's behalf (no `--skip-trust`, no `GEMINI_CLI_TRUST_WORKSPACE`); trusting also turns on workspace settings, hooks and other modes the CLI guards with it.

## Session resume

- On `session/load` failure, decide with `isAcpSessionGone` rather than treating any failure as proof the session is gone. Gemini CLI reports a missing session as `-32603 Internal error` with `data.details` naming the reason, which the shared message patterns recognise; it exposes no session listing, so anything unrecognised - transport, authentication, configuration - propagates with the binding intact.
- A dropped session is recorded in `providerState.sessionDropped` and read back on load, because the in-memory flag is consumed by the first save. Never replay the transcript into a replacement session: history bootstrap is for a cold resume that never held a session id.

- **Both halves are wired, since 2026-08-31.** `ManagedAcpExecutionBackend` asks
  `isAcpSessionGone` on every failed `session/load`, so a refusal whose words say nothing
  is settled by asking the agent through `session/list`, and a session it no longer lists
  soft-fails into a fresh one. `isMissingSessionError` overrides that decision and takes
  the whole probe, so a provider adds what its own CLI says and defers to the shared
  question for everything else. The surface follows it now: the presenter's
  `session-resume` branch feeds a `sessionDropped` flag the composition answers
  `sessionDropped()` from, and `buildSessionPatch` writes it into `providerState` — whole,
  including the empty object a successful resume leaves, because the surface replaces
  that record rather than merging it. `GeminiProviderState` exists for that one field and
  nothing else: a session id is otherwise this provider's whole binding. This was the last
  of the six providers on this transport to get it, certified live on row 9.
