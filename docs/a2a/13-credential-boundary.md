# 13. Credentials: what an agent can reach (Phase 2B)

## Finding

**Core does not isolate an agent from the person's authority.** An agent that can read files and make a local HTTP
request, running as the same Windows user as Core, can act as the operator.

| Credential | Where it is | Reachable by a provider process |
|---|---|---|
| Operator token (`GRIMOIRE_CORE_TOKEN`) | Core's environment | No: every `GRIMOIRE_CORE_*` variable is removed from child processes (`process_ownership::strip_core_env`) |
| Operator token | `core-connection.json` in the plugin folder inside the vault | **Yes.** It is an ordinary file of the same user. The path is also on the command line of the `grimoire` tool server |
| Thread key (agent authority) | Command line of that thread's tool server; `grimoire_tool_threads` in Core's database, in clear | Its own: yes. Others': yes for a process that can list processes or read the database |
| Wordstation token | The file named by `GRIMOIRE_CORE_WORDSTATION_TOKEN_FILE` | Yes, same reason as the connection file |

Moving the token to another file would not change this, so it was not done. Real isolation needs a different OS
identity or a sandbox for the provider, which is each provider's own feature and not something Core can promise.

| Permission mode | What stands between the agent and the token |
|---|---|
| `full_access` | Nothing |
| `approval_required`, `workspace_write` | The provider's own approval or sandbox of shell and network use, as far as that provider enforces it |
| `read_only`, `plan` | The provider's refusal to run commands. Reading the file may be allowed; using it needs a request the mode does not give |

None of these has been tested per provider as a security control, and none is claimed to be one.

## What was done

* Agent authority and operator authority are separate: agent routes take only a thread key and derive the agent from
  the thread; operator routes take only Core's token. A thread key cannot call an operator route.
* **Managed execution is off until the person turns it on** (`PUT /a2a/settings {"enabled": true}`). While it is off
  Core starts no run of its own.
* **A wake in `full_access` is refused** unless `allowFullAccess` is also set.
* **Thread keys expire** 30 days after the thread was last described or woken, and can be revoked
  (`DELETE /a2a/threads/{id}/key`). Rotation is revocation: the next description mints a new key. A key is not
  rotated on a schedule, because a provider process that stays alive holds the one it was started with.
* A thread of an archived agent loses its task tools.
* Core keeps in its database the last 12 prompts and answers of each agent-bound thread, to hand to a session that
  replaces one it cannot resume. MCP secrets are not among them; they are held in memory only.
* Operation-level authorization (12, P2-A) is unchanged; agents have no subscription route.

**This is an accepted limitation, not a security guarantee.** The second intermediate review (of `6a621aaf`)
accepted the same-user credential exposure for the current trusted-local model only. This implementation must not be
exposed to untrusted or external agents. Stronger operating-system isolation can be tracked separately.

## The trust boundary to state to a person

Turning managed execution on means: agents run without a person watching each turn, with the permission mode of
their thread, and an agent that runs commands is trusted as much as the person who started Core. It should not be
turned on for agents that read untrusted content and can run commands without approval.

## Not done

A stronger boundary (per-run OS identity, a named pipe that checks the caller's process, a token the plugin holds in
memory only) was not built. The investigation does not show that a larger authentication system would help while the
provider runs as the same user with a shell.
