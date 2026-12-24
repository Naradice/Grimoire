# D19. Work places outside the vault

Status: **draft. The owner decided the questions of 19.10 on 2026-12-24; approval of the design waits for its review.**
Nothing here is implemented.

Written against `next` (Core) and the Task service after P4.

## 19.1 Goal and scope

A step of a plan, and a Task, can work in a folder that is not part of the vault: a source repository elsewhere on the
machine, for example. The vault stays one place work can happen, not the only one. The Task service gets no dependency
on the vault.

| In scope | Not in scope |
|---|---|
| Folders a person has registered, for attempts (plan runs and Tasks) | Any absolute path typed into an assignment |
| Choosing a registered folder on the assignment table and in start rules | Chat threads and plugin projects outside the vault |
| Claude | Other providers, until what they load from a folder is confirmed (19.8) |
| | Additional folders for one step, creating or cloning repositories |

## 19.2 What exists today

| Today | Where |
|---|---|
| A working folder is relative to the one root Core serves (everyday use: the vault). `..`, absolute paths and links that leave the root are refused | `project_launch.rs` `resolve`, `folder_inside` |
| The same function serves attempts, wakes, resumes and chat turns | `attempts.rs`, `a2a_service.rs`, `task_waits.rs`, `provider_http.rs` |
| The Task service repeats the rule before approval, to say so early | `assignment.ts` `isRelativeFolder` |
| Steps are kept apart by folder: equal, or one containing the other | `workAreas.ts` |
| A start rule grants a folder and everything below it | `startRules.ts` `covers` |
| The Claude worker loads the working folder's project settings (instructions, `allow` rules, hooks) | `next-dev-claude-worker.mjs` `settingSources` |

So the limit is Core's. Removing only the Task service's check would change nothing but the place of the refusal.

## 19.3 Places

A **place** is a name a person gives to a folder outside the vault.

```json
{ "places": [ { "name": "wordstation", "path": "<absolute path>", "projectSettings": false } ] }
```

- **Where.** `work-places.json` in Core's data directory, written by the person with an editor and read afresh for each
  use, like `task-service.json`. No file means no places, which is today's behaviour.
- **Who.** Only the person. No route, no agent tool and no screen of the Task service adds or changes a place: the
  service's token must not be able to widen the boundary that holds the service's own agents.
- **Name.** `[a-z0-9][a-z0-9-]{0,31}`, unique.
- **Path.** An existing directory, stored as the person wrote it and judged after links are followed.

Core ignores an entry, and reports why, when the folder:

- is a drive or file system root, or the person's home folder or an ancestor of it;
- contains, or is inside, Core's data directory, its installation, the Task service's data directory, or the person's
  application data;
- contains, or is inside, the vault or another place.

The last rule keeps every folder in exactly one place, so two names can never mean the same files.

## 19.4 How a folder is written

| Written | Means |
|---|---|
| `.`, `Development/finance` | As today: below the vault |
| `wordstation:.` | The place itself |
| `wordstation:packages/web` | Below the place |

`:` cannot be part of a file name on Windows and is already refused in every component, so no existing value changes
meaning, and a Core without this design refuses the new form instead of putting the run somewhere else.

`resolve` splits off the name, takes that place's path as the root and applies the rules of today to the rest. A missing
folder below a place is made under the same conditions as below the vault; a place itself is never made.

**A place that moved.** An approval keeps the path each named place had. Before a start or a resume the Task service
compares it with Core's answer; a difference stops the step with "the place changed", and a person approves again.

## 19.5 What a run in a place may load

In the vault, the files that widen an agent's rights were written by the person. In a repository they are repository
content: a merged pull request can add an `allow` rule or a hook that runs a command.

| For a run in a place | `projectSettings: false` (default) | `true` |
|---|---|---|
| The folder's `CLAUDE.md` | Read, as text | Read |
| The folder's `.claude/settings*.json`: `allow` rules, hooks | **Not loaded** | Loaded |
| The folder's skills, commands and agents | Not loaded | Loaded |
| The folder's `.mcp.json` | Not read | Not read |
| The person's own Claude settings | As today | As today |
| The vault's instructions | Not added | Not added |
| The role's deny and ask rules | Applied; see 19.8 | Applied |

The step's permission mode and allowed commands apply as they do today.

The assignment table shows, under a step in a place, the place's full path and, when `true`, that the repository's own
settings are trusted. A folder that a running service is started from should not be registered: an agent would be
editing the program that runs it. Core cannot know this, so the guide says it.

## 19.6 Changes

| Part | Change |
|---|---|
| Core | Read and check `work-places.json`; `resolve` accepts `name:rest`; the directory answer lists `places` (name, path, `projectSettings`) and the ignored entries; the turn tells the worker whether to load project settings; a provider that is not supported in a place is refused (`place_not_supported`) |
| Claude worker | For a turn in a place without trust: no `project` or `local` setting source, the folder's instructions added as text |
| Task service | `isRelativeFolder` accepts a known place's name; unknown names are a problem on the assignment; `workAreas` compares name first, then path, and the vault's `.` covers the vault only; `covers` likewise; the approval keeps the paths |
| Web | The folder field offers the vault and the places; the full path is shown. Ignored entries are listed with their reason |

No table changes: the folder stays one string. Stored values keep their meaning.

## 19.7 Tests and exit

| # | Check |
|---|---|
| T1 | Each refused entry of 19.3 is ignored and reported; an unknown or ignored name refuses the run and creates nothing |
| T2 | `name:..`, an absolute rest, and a link leading out of the place are refused |
| T3 | With no file, every existing test passes unchanged |
| T4 | Without trust, a settings file in the place with an `allow` rule and a hook has no effect |
| T5 | Locks: two steps in the same place overlap as folders do; the same relative path in two places does not; vault `.` does not hold a place |
| T6 | A start rule for `name:sub` does not cover `name:.`, another place or the vault |
| T7 | A changed path stops the step before start and before resume |
| H1 | The owner registers a test repository, runs one work step and one check step in it, and sees the edits there and nothing in the vault |

Exit: T1 to T7 pass, earlier tests pass, and the owner accepts H1. H1 is a paid run and needs approval first.

## 19.8 To confirm in implementation

- Where a role's deny and ask rules with relative patterns point when the working folder is outside the vault. If they
  cannot be applied as published, a run with such rules in a place is refused.
- Whether the worker reads a folder's `.mcp.json` when the person's own settings are loaded. If it does, the MCP
  configuration is strict for runs in a place.
- What Codex and the ACP providers load from a working folder. Each is allowed in places only after that is known.
- How the plugin shows an attempt's thread whose folder is in a place, and that it can be opened and resumed.

## 19.9 Order

1. Core: places, resolution, directory answer, refusals, the worker's setting sources.
2. Task service and web.

## 19.10 The owner's decisions (2026-12-24)

| # | Question | Decision |
|---|---|---|
| W1 | Load a place's project settings by default? | No; per place, by the person |
| W2 | How are places registered: a file, or a screen? | The file first. A screen in the plugin can follow; not in the Task service |
| W3 | Which providers in the first version? | Claude only |
| W4 | Before P5, or after it? | Before: without it, plans cannot work on repositories outside the vault |
