# 17. Integrating the A2A foundation into `next`

Status: **merged into `next`, not deployed.** With the user's approval, sections 2 and 6's full gate were carried
out on 2026-12-19: merge `94257a14`, way back `next/before-a2a-2026-12-19`. The gate passed on the merged tree: plugin
unit 11255 (8 skipped), integration 239 (231 skipped), typecheck, lint, release build, Core unit 170 (1 ignored),
`a2a.rs` 39, contract 99 (`--test-threads=4`). Nothing is pushed. Deploying, and anything on the everyday Core or
vault, still needs approval. `main` is not part of this.

## 1. What is integrated

| | |
|---|---|
| Source | `feat/a2a-phase3` (contains Phase 1, 2 and 3) |
| Target | `next` at `76562534` |
| Difference | `next` has no commit the source lacks: a fast-forward, no conflicts |
| Everyday build | Core built from `ff80c88d`; worker and launcher scripts from `76562534` |
| `origin/next` | at `ff80c88d`, five commits behind the local `next` |

Because the merged tree is the source tree, the source's test results are the merged tree's test results. If `next`
gets a commit first, merge `next` into the work branch and repeat section 6 before going on.

## 2. Merge

In the Grimoire folder, where `next` is checked out. Never `git update-ref`.

1. `git tag -a next/before-a2a-<date> next -m "..."`: the way back, saying what was and was not checked.
2. `git switch next`, then `git merge --no-ff feat/a2a-phase3`.
3. Run section 6.
4. Tag the result `next/a2a-foundation-<date>`. Push `next` and both tags only when asked to.

## 3. Build

The three parts come from one commit and are replaced together.

| Part | Command | Result |
|---|---|---|
| Core | `cargo build` in `core/` (the everyday copy uses `tmp\build-core.ps1`) | `grimoire-core.exe` |
| Plugin and tool server | `npm ci`, `npm run build` | `main.js`, `manifest.json`, `styles.css`, `dist/core-tools/grimoire-tools.cjs` |

`npm run build` builds the tool server too.

## 4. Deploying to the everyday vault

**Core must be stopped before `Grimoire-ops` moves to the new commit.** Core starts the worker and the tool server
from that folder for each run, so checking out there changes a running Core's parts under it.

Stopping Core stops every thread on it, so choose a quiet moment. Then:

1. Stop Core (the plugin's command, or Settings, Grimoire Core).
2. Back up, into a new folder under `C:\AIWS\backups`:
   * `%LOCALAPPDATA%\Grimoire-ops\db` (all files, with Core stopped) and `ops.json`;
   * `%LOCALAPPDATA%\Grimoire-ops\bin\grimoire-core.exe`;
   * the vault's `.obsidian\plugins\grimoire` and `.grimoire`;
   * the commit `Grimoire-ops` is at (`git -C Grimoire-ops rev-parse HEAD`).
3. Check `git -C Grimoire-ops reflog` and other running sessions, so two updates do not overlap.
4. In `Grimoire-ops`: check out the tagged commit, run `tmp\build-ops.ps1`, then `tmp\update-core.ps1`.
5. Copy `main.js`, `manifest.json` and `styles.css` into the vault's plugin folder. `tmp\install-ops.ps1` is for the
   first installation and must not be used here.
6. Restart Obsidian (not only the plugin: see section 7), and check Settings, Grimoire Core: Running, no warning.
7. Smoke test (section 6, last list).

The vault is synced to other devices, which receive the new plugin files without a new Core. Say so before opening
it elsewhere.

**Managed tasks stay off.** The setting is new and defaults to off: chats, `start_thread` and `ask_human` work as
before, and agents get no task tools from Core's own sessions. Turning them on (command "Turn on managed tasks") is
a separate decision, made with [the credential boundary](13-credential-boundary.md) in mind: agents run as the same
operating-system user as Core, and can read what it can.

## 5. Database, and going back

The schema changes only add: new tables, and `tasks.parent_task_id` on a table that is itself new. No existing row
is rewritten. Verified in an isolated copy (section 6).

To go back:

1. Stop Core.
2. Restore `bin\grimoire-core.exe` (also kept as `grimoire-core.previous.exe`), check out the recorded commit in
   `Grimoire-ops`, rebuild there with `tmp\build-ops.ps1`, and restore the three plugin files.
3. Keep the database. The old Core runs on the upgraded one, and chats written since stay.
4. Restore the database backup only if the old Core fails on the upgraded one. Everything since the backup is then
   lost from Core's records.

A task still open when going back is not acted on by the old Core. After a later upgrade its overdue reminders and
deadlines would run at once; cancel open tasks before going back. This case was not tested.

## 6. Checks

### Done on an isolated copy

Old parts built from `next` (`76562534`), new parts from `d0e180eb`, fake worker, evaluation vault, its own database,
the test wordstation.

| Core / plugin / tool server | Result |
|---|---|
| old / old / old | a chat spawned a thread; another asked a question |
| new / new / new on that database | the chats were in history; the open question was answered and delivered; with managed tasks turned on, a delegated group ran and woke its manager once |
| old / old / old on the upgraded database | started; earlier chats in history; spawn, question, answer and delivery worked |
| old / **new** / old | chats work; the plugin reports Core as older, in a notice and in settings |
| **new** / old / new | chats work as before; no task tools are offered; nothing warns |
| new / new / **old** | Core reports the tool server as older; the plugin shows the notice |

The startup notice needs `core-launch.json`, as the everyday vault has; a file was put there for the check.

### Before and after the merge

```
npm run test -- --selectProjects unit
npm run test -- --selectProjects integration
npm run typecheck
npm run lint
npm run build:release
cargo test --bins                                (in core/)
cargo test --test a2a                            (in core/)
cargo test --test contract -- --test-threads=4   (in core/)
```

The results for `d0e180eb` are in [the Phase 3 report](16-phase3-plan.md#7-phase-3-report).

### After deploying, managed tasks still off

1. An existing chat opens with its history.
2. A new chat answers.
3. A thread started by another reports back.
4. A question reaches the inbox, and its answer reaches the thread.
5. The inbox, plan mode and an image attachment behave as before.

## 7. Risks

| Risk | What limits it |
|---|---|
| Not tried on the real database or vault: the copy was small and made by a fake worker | the backup of section 4; section 5 |
| No real provider has run Phase 3 | managed tasks off after deploying |
| Once, changing the plugin from new to old by disabling and enabling it left the evaluation Obsidian's window unresponsive; it did not recur after a restart, and the cause is not known | restart Obsidian when replacing the plugin |
| An older plugin with a newer Core is not warned about | replace the three together |
| Other devices receive the plugin without Core | say so before opening the vault there |
| The everyday launcher now gives Core the tool server without a wordstation too | intended; it carries the task tools |
| `deliverInboxAnswer.test.ts` failed once, and the parallel contract suite is unstable | rerun and report; neither is shown to be unrelated to this work |

## After the integration (2026-12-19)

Deployed to the everyday version, then changed from what real use showed:

* A role note over 16,000 bytes was refused, so its thread silently had no task tools. The limit is now 256 KiB and a
  failed registration is said to the thread.
* A delegation from a chat without approvals was accepted and never started. It is now refused where it is asked for.
* A Core started with `GRIMOIRE_CORE_A2A=0` has no scheduler, yet `start_thread` and delegations were accepted and
  never ran. They are now refused, with no task made, and `GET /a2a/status` reports `scheduler`. Asking again for an
  operation Core already took still answers with its task. Attempts and wakes of the Task service are still queued.
* Tasks of one role shared one thread, so they queued behind each other and had no tab. Each task now has its own
  thread (`chat-conversation-conv-a2a-…`), and the plugin opens a tab for it (`GET /a2a/notices`, `taskThreads`).
* Settings, Advanced chooses how delegated work runs, threads or managed tasks, and each mode has its own answer to
  delegation without approvals: threads allow it unless turned off, as they did before; managed tasks refuse it until
  allowed. Before this, turning managed tasks on also took `start_thread` away from chats without approvals.
* A turn that ends with background work or a scheduled wake-up still live does not end the task. It ends with the last
  turn that work woke, or with the dispatched turn where nothing woke. Work that never ends (a server left running in a
  background shell) keeps the task open until the session is closed or the work is stopped.
* A delegation may name `provider`, `model` and `reasoning`. The plugin publishes with each delegable role what can be
  named and how a thread on each provider is run (`PUT /a2a/roles/{id}/choices`); Core only picks among them, so an
  agent cannot choose the permission mode. Named nothing, the work runs where the delegating thread does, as before.
* An ended task takes no message. `delegate_task` with `followsTaskId` makes a new task that references it, in its
  context and in the thread that did it, run as that thread is, so the same session carries on.
* The inbox receives only what an agent asks a person (`auth_required`, `input_required`). Every other escalation,
  including a role's `on_failed: person`, is listed in `GET /a2a/notices` as `alerts` and shown as a notice.
