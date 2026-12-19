# 14. Core's wordstation token

Grimoire Core talks to wordstation with its own token: it registers and withdraws items, and reads the answers to
its tasks. It needs `items:register`, `items:read`, `items:write`, `deliveries:read` and `deliveries:ack`.

A token made before this was so has only the first and third. Questions still register, but the answer to a task
stays `pending` and the task waits. Grimoire says so: the row **Grimoire Core and this server** in settings, and a
notice, name the missing permissions. Core also reports it in `GET /inbox-tools/wordstation` as `access`.

## Recovery

Nothing needs a restart: Core reads its token file at every request, and the waiting answers are delivered once.

Either of:

1. **From Grimoire.** With the plugin connected by a Grimoire connection code, press **Give Core this connection's
   token** in that row. The connection's account has exactly the permissions above.
2. **A new token for Core.** Permissions belong to the account (the principal), not to the token, so another token
   for the old account is as narrow. Make one for a new principal with wordstation's `token create` and put it in
   Core's token file (`wordstation.token` in Core's data folder; see `scripts/core-ops.cjs`). For the development
   setup: `node scripts/next-dev-wordstation.cjs new-core-token`. Revoke the old one in wordstation.
