# Questions asked while Obsidian is closed

Status: steps 1 to 3 are implemented. On 2026-12-14 a Codex thread in the
development vault asked with Obsidian closed, against a real test wordstation,
and got the answer after reopening. The everyday copy is not updated.

## Problem

A run owned by Core goes on after Obsidian closes, but Grimoire's tools do not:
the `grimoire` MCP server lives in the plugin. An agent that calls `ask_human`
then gets an error, and the question is lost unless the agent repeats it in its
reply. A plugin reload also moves the server's address and token.

## Goal

With the wordstation backend, `ask_human` and `withdraw_human_request` succeed
whether or not the plugin is loaded. The item is on the server at once, so it can
be read and answered in wordstation's own screen; the answer reaches the thread
when Obsidian next runs.

Not goals: starting a turn while Obsidian is closed; starting or closing threads
without the plugin; local (non-Core) providers, which stop with Obsidian anyway;
the vault-file backend (see "Not built").

## Choice: Core registers with wordstation itself

wordstation runs apart from Obsidian, and the plugin already delivers whatever
delivery the server holds for the `grimoire` adapter, whoever registered the
item. So nothing needs to pass through the plugin.

| Alternative | Why not |
|---|---|
| Core holds a mailbox the plugin imports | The question stays unseen until Obsidian is opened, though the server was there all along. |
| The tool script calls wordstation itself | The server token would be in the environment or arguments of a process the agent's CLI starts. |
| Give the plugin's server a fixed port and token | Survives a reload, not a closed Obsidian. |

## Design

### The tool server moves out of the plugin

For a Core run, `grimoire` is a small Node script started by the provider CLI,
built from the same TypeScript as the plugin: tool definitions
(`grimoireToolDefinitions`), the argument and limit rules
(`planInboxRegistration`) and the request body
(`buildWordstationCreateItemPayload`, `deriveSourceKey`). Rust forwards
requests and does not learn the rules.

- `ask_human` and `withdraw_human_request` go to Core.
- `start_thread`, `close_thread` and `inbox_status` need the plugin. The script
  forwards them to the plugin's server when it answers, and otherwise says that
  Obsidian is closed.
- `clarify_human_request` is not offered: the wordstation backend does not
  support it.

### What a run carries

The plugin stops passing a ready-made `grimoire` MCP server. Before a run it
describes the thread with `PUT /threads/{id}/grimoire-tools` and gets the
thread's key back:

- which tools this thread may have (as `GrimoireToolCapabilities` decides now);
- `origin` (`InboxOrigin`) and the vault name;
- the conversation's open items (id, question) and the vault's open count. The
  server does not enforce these limits, so the script does, against this
  snapshot and what it has added since.

Core stores this per thread and, once the script exists, builds the MCP server
entry itself. It writes
`source.system`, the parent reference and the conversation into each request
from what it stored, so a model cannot ask in another thread's name.

The entry's arguments must not change between turns: Core fingerprints a run's
MCP servers, and a changed fingerprint restarts the live session. They are the
script, the path of `core-connection.json` and a per-thread key that Core
keeps. The key opens Core's two tool routes for that thread and nothing else.

### Core's side

| Route | Does |
|---|---|
| `GET /tools/inbox/context` | Returns the stored description and what was added since. |
| `POST /tools/inbox/items` | Registers one item. |
| `POST /tools/inbox/items/{id}/withdraw` | Withdraws an item this thread registered. |

Core calls wordstation with a token of its own, so the plugin's token is never
copied out of Obsidian's secret storage:

```
wordstation-cli token create --principal grimoire-core --type adapter
  --source-system grimoire --scopes items:register,items:write
```

The person runs this once and puts the token in a file in Core's data folder
(`%LOCALAPPDATA%\Grimoire-ops`), not in the vault, which syncs. The server URL
goes in `ops.json`. Core reads them from `GRIMOIRE_CORE_WORDSTATION_URL` and
`GRIMOIRE_CORE_WORDSTATION_TOKEN_FILE`; the launcher does not set these yet.

The address in the environment is only where Core starts. The plugin's "Wordstation server URL" setting is the one a person changes, so the plugin sends it with `PUT /inbox-tools/wordstation` when Core starts, when the setting changes and on Test connection. Core keeps the last one it was given (in `grimoire_tool_settings`), so it still holds with Obsidian closed and after a restart, and it wins over `ops.json`. `http://<loopback ip>:<port>` and `https://<host>` are accepted: plain HTTP never leaves this machine. An HTTPS server's certificate must be one the system trusts, redirects are not followed and no proxy is used. A token is made for one server, so after a move to another server it is refused. Core therefore keeps the server's address in the token file itself, as `{ "endpoint": "https://<host>", "token": "…" }`, replaced in one rename, and sends the token to no other server, on this machine or elsewhere; it reports `token-missing` instead. A file holding only a token goes to a loopback address and nowhere else, so a token written by hand for another computer needs that form. Settings then offers "Give Core this connection's token", which sends the plugin's own adapter token (the one a Grimoire connection code issued) to `PUT /inbox-tools/wordstation/token` with the server it is for (`{ token, url }`; `409` when Core follows another by then). The plugin gives only a token its pairing with that server issued: the pairing record keeps the token's SHA-256, a token from the environment or one that does not match is not given, and a pairing from before the record had it counts only for a server on this machine; Core writes it to its token file, which it re-reads on every request, so no restart is needed. Core answers `204` and never repeats the value; it is not logged. Departure from the `wordstation-cli token create --principal grimoire-core` route above: wordstation issues no second token through the connection code, so Core acts as the same `grimoire` adapter principal as the plugin (scopes include `items:register` and `items:write`, but also `items:read` and `deliveries:*`, which Core does not use). The CLI token still works if a person prefers a narrower one, by writing the file.

`GET /inbox-tools/wordstation` says where Core sends, how many items wait and the outcome of its last attempt (`ok`, `unreachable`, `unavailable`, `unauthorized`, `token-missing`). The plugin shows it under the URL setting, because Core treats 401 as "try again later" and nothing else would show that items are stuck.
Neither the token nor a question is logged.

`items:write` can withdraw any open `grimoire` item. Core narrows that to the
ids it registered for the calling thread.

The script is built by `npm run build:core-tools` into
`dist/core-tools/grimoire-tools.cjs`, beside the launcher that names it.

### When the server is down

Core keeps the request and retries, and tells the agent that the question is
saved and not yet on the server. `deriveSourceKey` is made from the conversation
and the question, and the server keeps one item per source key, so a retry after
any delay cannot make a second one. A record is deleted once the server has it.

The id an agent gets in this case is Core's own; Core keeps the pair so that a
later withdraw reaches the server's item.

### What does not change

The plugin's `InboxBackend` sees these items through the server's events and
pending deliveries, as it sees its own. An answer needs Obsidian to start a turn
in the origin conversation.

## A risk to settle before testing

Pending deliveries are read by adapter, not by vault. A second vault connected to
the same server receives the first vault's answers, finds no such conversation
and marks them orphaned. So the development vault must not be pointed at the
everyday server: verify against a second wordstation with its own data. Filtering
delivery by vault name is worth doing on its own, whatever becomes of this
proposal.

## Steps

1. Core: tool routes, thread keys, retry store, the wordstation call. Contract
   tests against a stand-in server, including a key refused for another thread.
2. Script: bundle it, with tests that run it against a real Core with the plugin
   absent.
3. Plugin: send `grimoireTools` when the backend is wordstation.
4. Verify with a second wordstation: ask, close Obsidian before the call, answer
   on the server's screen, reopen, see the answer arrive. Then update the
   everyday copy.

## Not built

The vault-file backend keeps today's behaviour: the tools need the plugin. If it
ever needs this too, the retry store can become a mailbox the plugin imports.

## Open questions

- Whether an item registered without the plugin is delivered as expected. The
  code reads that way; step 4 is the proof.
- The development launcher sets up the tool server only after
  `scripts/next-dev-wordstation.cjs` has created a test wordstation. A person
  runs that script: its first run prints the access it creates.
- Core and the plugin are each told where wordstation is. Nothing checks that
  they name the same server.
