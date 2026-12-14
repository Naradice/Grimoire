# Questions asked while Obsidian is closed

Status: proposal (2026-12-14). Not implemented.

## Problem

A run owned by Core goes on after Obsidian closes, but Grimoire's tools do not:
the `grimoire` MCP server lives in the plugin. An agent that calls `ask_human`
then gets an error, and the question is lost unless the agent repeats it in its
reply. A plugin reload also moves the server's address and token.

## Goal

`ask_human`, `withdraw_human_request` and `clarify_human_request` succeed
whether or not the plugin is loaded, and the item reaches the Inbox view the
next time it is.

Not goals: reading or answering the inbox while Obsidian is closed; starting or
closing threads without the plugin; local (non-Core) providers, which stop with
Obsidian anyway.

## Choice: Core holds a mailbox, the inbox stays where it is

The plugin's `InboxBackend` (vault files, or wordstation) remains the only
inbox. Core stores what an agent asked until the plugin has taken it.

| Alternative | Why not |
|---|---|
| Core writes `.grimoire/inbox/*.json` | Two writers of one record, the rules repeated in Rust, and nothing for the wordstation backend. |
| Core becomes the inbox | A second inbox to migrate to and from, against the plan for one inbox server. |
| Give the plugin's server a fixed port and token | Survives a reload, not a closed Obsidian. |

## Design

### The tool server moves out of the plugin

For a Core run, `grimoire` is a small Node script started by the provider CLI,
built from the same TypeScript as the plugin: tool definitions
(`grimoireToolDefinitions`) and registration rules (`planInboxRegistration`,
which already is pure). Rust stores records and does not learn the rules.

- Inbox tools are decided by the script and deposited in Core.
- `start_thread`, `close_thread` and `inbox_status` need the plugin. The script
  forwards them to the plugin's server when it answers, and otherwise returns
  "Obsidian is closed; try again later or say so in your reply."

### What a run carries

The plugin stops passing a ready-made `grimoire` MCP server and sends
`grimoireTools` with the run:

- which tools this thread may have (as `GrimoireToolCapabilities` decides now);
- `origin` (`InboxOrigin`: conversation, title, project, role, parent);
- the conversation's open items (id, question) and the vault's open count, for
  the limits and duplicate check.

Core stores this per thread and builds the MCP server entry itself. The model
never supplies the origin, so it cannot ask in another thread's name.

The entry's arguments must not change between turns: Core fingerprints a run's
MCP servers, and a changed fingerprint restarts the live session. They are
therefore the path of `core-connection.json` (which follows Core's address and
token across restarts), the thread id and a per-thread key that Core keeps.

### Mailbox

| Route | Caller | Does |
|---|---|---|
| `GET /mailbox/context` | script (thread key) | Returns the stored context and what waits undelivered. |
| `POST /mailbox` | script (thread key) | Appends one operation: `register`, `withdraw` or `clarify`, with an operation id. |
| `GET /mailbox` | plugin (bearer) | Lists operations in order. |
| `POST /mailbox/{id}/ack` | plugin (bearer) | Removes an operation the inbox has taken. |

A thread key opens the two script routes for that thread only. It can add a
question and nothing else.

A record holds the question as the inbox would and is deleted on
acknowledgement. It is never logged.

### Taking items in

The plugin reads the mailbox on load and while it follows Core. For each
operation it applies it to the `InboxBackend`, then acknowledges it.

- The script gives each question an id, and the agent is told that id. The
  local store keeps it, so a repeated import changes nothing. `InboxBackend`
  needs a way to register with a given id.
- The wordstation server assigns its own item ids. There the mailbox id is the
  registration's idempotency key, and Core keeps the pair of ids so a later
  `withdraw` or `clarify` naming the mailbox id reaches the right item.
- `createdAt` is the time of the deposit, not of the import.
- The limits are checked against a snapshot. The person may have answered since;
  an import is never refused for a limit the script already passed.
- An operation the inbox cannot take (the item is already answered, say) is
  acknowledged and written to the debug log without its text. A failure to save
  is retried.

With the plugin loaded this is also the path, so there is one behaviour: the
item appears within one follow interval.

### Waiting is not new

Delivery of an answer is unchanged: it needs Obsidian, and starts a turn in the
origin conversation. Approvals and questions a Core run itself raises already
wait in Core and are shown on reopening.

## Steps

1. Core: mailbox table and routes, thread keys, `grimoireTools` on a run.
   Contract tests, including a key refused for another thread.
2. Script: bundle it, with tests that run it against a real Core with the plugin
   absent.
3. Plugin: send `grimoireTools`, import the mailbox, register with a given id.
   Both backends.
4. Verify in the dev vault: ask, close Obsidian before the call, reopen, answer,
   see the answer arrive. Then update the everyday copy.

Steps 1 and 2 change nothing for the plugin until step 3 uses them.

## Later, not designed here

Answering from a phone while Obsidian is closed needs the items on a server.
Core could then forward the mailbox to wordstation itself. The mailbox records
are what it would send, so nothing above has to be undone.

## Open questions

- How long the wordstation server remembers an idempotency key: a mailbox may
  have waited for days.
- Where the script is built to, so that the everyday copy of Core and its script
  are updated together.
