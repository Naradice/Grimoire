# 10. Approval and credentials

## Roles of the credentials (target design)

| Credential | Held by | May | May not |
|---|---|---|---|
| Person's browser session | Browser, issued by pairing | Read, approve, reject, finish human steps, pause, cancel | — |
| Agent thread key | An agent's tool process | Through Core: propose a plan, submit a result, request a human task, add references, read its context | Approve, edit a revision, pause or cancel other work |
| Task service credential (new) | Task service | Create with a key, read and cancel its own A2A tasks, read events | Runs with chosen permissions, settings, other tasks |
| Core operator token | Obsidian plugin | What it does today | Approve a plan: approval does not live in Core |
| Inbox service token | Task service | Register, update and close its own items | Answer an item |
| Assertion signing key | Inbox server | Vouch for a signed-in person | — |

## Required properties

| Requirement | Mechanism |
|---|---|
| Executed content equals the approved version | Attempts are built only from the stored snapshot of the approved revision, and carry its hash |
| Editing a plan changes nothing approved | A revision is immutable; an edit is a new, unapproved revision |
| An agent cannot approve with its ordinary tools | No agent tool or proxied route approves; the approval route requires a person assertion |
| Who, what, when is recorded | `approval` row: principal, device, method, revision, hash, time |
| No start from a missing or outdated approval | Approving names revision and hash and is refused unless it is the latest proposal; a step starts only if its revision is the currently approved one; phase steps also need the phase's own approval, not only the overall plan's |

## Two different limits

- **Not a security boundary.** A process running as the same operating-system user that goes looking for key files can
  forge requests. Accepted for the first release.
- **Mistaken approval by normal operation is prevented** by the table above. It also relies on each run's tool
  permission rules, which P0 reviews before P1 ships.
