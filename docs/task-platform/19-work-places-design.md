# D19. Work places outside the vault

Status: **draft. The owner decided the questions of 19.10 on 2026-12-24; approval of the design waits for its review.**
Nothing here is implemented. Sections 19.11 to 19.13 were added on 2026-12-25 after a trial on a real machine; they
need approval too.

Written against `next` (Core) and the Task service after P4.

## 19.1 Goal and scope

A step of a plan, and a Task, can work in a folder that is not part of the vault: a source repository elsewhere on the
machine, for example. The vault stays one place work can happen, not the only one. The Task service gets no dependency
on the vault.

| In scope | Not in scope |
|---|---|
| Folders a person has registered, for attempts (plan runs and Tasks) | Any absolute path typed into an assignment |
| Choosing a registered folder on the assignment table and in start rules | Chat threads and plugin projects outside the vault |
| A Git worktree per Task, made and removed by the system (19.11) | Other worktree layouts chosen by an agent |
| Claude, on Windows | Other providers, until what they load from a folder is confirmed (19.8); other platforms |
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
{ "places": [ { "name": "wordstation", "path": "<absolute path>", "projectSettings": false,
                "worktrees": "<absolute path, optional>" } ] }
```

- **Where.** `work-places.json` in Core's data directory, written by the person with an editor and read afresh for each
  use, like `task-service.json`. No file means no places, which is today's behaviour.
- **Name.** `[a-z0-9][a-z0-9-]{0,31}`, unique.
- **Path.** An existing local directory, written as an absolute path.
- **Worktrees.** Optional, for a Git repository (19.11): the absolute path of the folder that holds its worktrees.
  Left out, it is the sibling of the repository named `<repository folder>.worktrees`. Either way it is written out in
  full before any check: it is resolved and compared like `path`, and the checks below apply to it.
- **Platform.** Places are read on Windows only. Elsewhere `:` is a valid file name character, and the form of 19.4
  would not be unambiguous.

### What protects the file, and what does not

No route, agent tool or screen of Core, the plugin or the Task service adds or changes a place. The service's token in
particular cannot widen the boundary that holds the service's own agents.

That is a statement about the interfaces, not about the operating system. **Places are not a sandbox.** Agents run as
the person's own user. An agent in full access, or one whose allowed command runs code from a repository (tests, a
build), can write any file the person can, this one included. What holds back the others is the provider's permission
mode: a file tool outside the working folder needs an approval, which an attempt has nobody to give (checked by T4).

What follows from that:

- A change to an **existing** place stops the work approved for it (19.4), so editing the file cannot redirect or
  widen an approval already given.
- A place **added** by such an agent is offered to later approvals; the assignment table shows its full path.
- The remaining risk is accepted and written in the guide: whoever can write files as the person can widen places, and
  a link swapped between Core's check and the provider's use of a path is not detected.

### Checks at each use

Every use reads the file and resolves each path to its canonical form; all comparisons use that form, without case.
An entry is ignored, and reported with its reason, when:

- the path is missing, is not a directory, is not local, or passes through a symbolic link or junction (its canonical
  form differs from what was written);
- it is a drive or file system root, or the person's home folder or an ancestor of it;
- it contains, or is inside, Core's data directory, its installation, the Task service's data directory, the person's
  application data, or the vault;
- its name appears more than once, or one of its folders (`path` or `worktrees`) equals, contains or is inside a folder
  of another entry. **Every** entry involved is ignored: none wins by its position;
- its worktree folder equals, contains or is inside its own `path`. A worktree folder that does not exist yet is
  checked from its nearest existing parent and again after Core makes it.

So every folder belongs to at most one place. A file that cannot be parsed, or has an unknown field, gives no places.
Below a place, the rules of today apply to the rest of the path: no `..`, and no link that leads out.

## 19.4 How a folder is written

| Written | Means |
|---|---|
| `.`, `Development/finance` | As today: below the vault |
| `wordstation:.` | The place itself |
| `wordstation:packages/web` | Below the place |
| `wordstation@<id>:packages/web` | Below one worktree of the place (19.11). The id is issued by Core |

`:` cannot be part of a file name on Windows and is already refused in every component, so no existing value changes
meaning, and a Core without this design refuses the new form instead of putting the run somewhere else.

`resolve` splits off the name, takes that place's path as the root and applies the rules of today to the rest. A missing
folder below a place is made under the same conditions as below the vault; a place itself is never made.

### What an approval binds

A place's **reference** is a digest of its name, its canonical path, `projectSettings` and its canonical worktree folder. Core's directory answer
gives it with each place. A person's decision is bound to the reference, not to the name:

| Decision | Kept with | When the reference differs |
|---|---|---|
| Approval of an assignment (run or Task) | the stored assignment | The step stops with "the place changed"; a person approves again |
| A start rule with a folder in a place | the stored rule | The rule starts nothing by itself until a person saves it again |
| A role default | nothing: it only fills the table | The approval of the table binds it |

**Core enforces it.** A request for an attempt in a place carries the reference the person approved. Core compares it
with the current one in the same transaction that admits the attempt, and refuses (`place_changed`) on any difference,
including a missing reference. The reference is stored with the attempt's thread, and every later start of that thread
(a wake, a resume, a retry, a continued thread) compares it again. So a change between the Task service's check and the
start, or between two turns of one run, is caught by Core. The Task service's own comparison only says it early.

A turn already running is not stopped by an edit; the next one is refused. Removing an entry and writing it again with
the same path and setting gives the same reference: it is the same grant. A new path or a change of `projectSettings`
under an old name inherits nothing, and neither does a new worktree folder. Another repository put at the same path is not detected.

## 19.5 What a run in a place may load

In the vault, the files that widen an agent's rights were written by the person. In a repository they are repository
content: a merged pull request can add an `allow` rule or a hook that runs a command.

| For a run in a place | `projectSettings: false` (default) | `true` |
|---|---|---|
| The folder's `CLAUDE.md` | Read, as text | Read |
| Setting sources `project` and `local`: the folder's and its parents' `allow` rules, hooks, plugins | **Not loaded** | Loaded |
| The folder's skills, commands and agents | Not loaded | Loaded |
| MCP servers | **Only those Core passes** (strict). `.mcp.json` and the person's own are not read | The same |
| The person's own Claude settings (`user`): rules and hooks | As today: they are the person's | As today |
| The vault's instructions and settings | Not added | Not added |

In `read_only` and `plan`, `projectSettings` changes nothing that would answer for those modes: no setting source is
loaded. The step's permission mode and allowed commands apply as they do today.

The assignment table shows, under a step in a place, the place's full path and, when `true`, that the repository's own
settings are trusted. A folder that a running service is started from should not be registered: an agent would be
editing the program that runs it. Core cannot know this, so the guide says it.

### Refuse when it cannot be held

A run in a place starts only if every one of these holds. Otherwise it is refused with the reason and creates nothing;
there is no fallback to a weaker setting or to the vault.

| Condition | Refusal |
|---|---|
| The provider is Claude | `place_not_supported` |
| The worker declared, when it connected, that it applies the column above. An older worker would ignore the request and load project settings | `place_not_supported` |
| The role has **no** deny or ask rules. Their patterns are published against the vault, and the first version does not translate them | `folder_rules_not_applicable` |
| The entry is valid (19.3) and its reference is the approved one | `place_changed`, `working_folder_unavailable` |

Lifting the third condition later needs a test showing that each deny and ask rule takes effect in a place.

## 19.6 Changes

| Part | Change |
|---|---|
| Core | Read and check `work-places.json`; the directory answer lists `places` (name, path, `projectSettings`, reference) and ignored entries; the attempt request carries the reference; the reference is kept with the thread; the refusals of 19.5 |
| Claude worker | Declares support; for a turn in a place: setting sources as in 19.5, the folder's instructions added as text, MCP strict |
| Task service | Accepts a place's name only if Core's answer lists it; keeps the reference in the stored assignment and rule; `workAreas` compares name first, then path, and the vault's `.` covers the vault only; `covers` likewise |
| Web | The folder field offers the vault and the places; the full path is shown. Ignored entries are listed with their reason |

No table changes in the Task service: the folder stays one string, and the reference is part of the stored JSON.
Stored values keep their meaning.

### Which callers may use a place

`resolve` is shared, so the caller says whether a place is allowed. It is refused unless named here.

| Caller | A `name:rest` folder |
|---|---|
| Attempt creation (`attempts.rs`), with a matching reference | Allowed |
| Wake and resume of a thread Core created as an attempt in a place (`a2a_service.rs`, `task_waits.rs`) | Allowed, reference compared |
| A chat turn or thread from a client (`provider_http.rs`), also on an attempt's thread | Refused |
| Any caller with a `name@id` folder whose run and Task are not the ones Core recorded for that id | Refused |
| A project sent with a role publication, or a thread spawned by an agent, including from a thread in a place | Refused; the place is not inherited |
| Any wake of another thread | Refused |

A person can read the thread of an attempt in a place; writing a turn into it from chat is not in this version.

### Mixed versions

- **Worktrees.** A `name@id:rest` folder holds `:`, so a Core without this design refuses it. A worker that did not
  declare worktree support is refused (`place_not_supported`). Nothing falls back to the place itself or to the vault.
- **Older Core, newer Task service.** Its answer lists no places, so the service offers and accepts none. A stored
  assignment that names one is refused before the start. If a request reaches it anyway, the unknown reference field
  is refused (`deny_unknown_fields`), and on Windows `:` is not a valid name, so nothing falls back to the vault and
  nothing is created.
- **Core downgraded with places in use.** A stored thread's `name:rest` folder is not a valid folder there: the turn
  is blocked as `working_folder_unavailable`.
- **Newer Core, older Task service.** It sends no `name:` folder; nothing changes.

## 19.7 Tests and exit

| # | Check |
|---|---|
| T1 | Each ignored entry of 19.3 is reported, including a junction, a duplicate name and overlapping folders (all dropped); an unknown or ignored name refuses the run and creates nothing |
| T2 | `name:..`, an absolute rest, and a link leading out of the place are refused |
| T3 | With no file, every existing test passes unchanged |
| T4 | Without trust: an `allow` rule and a hook in the place and in its parent have no effect; a server in `.mcp.json` and one of the person's own are not offered; a role with a deny or ask rule is refused; in a restricted mode, a file tool writing outside the place is refused (full access has no such limit: 19.12); `read_only` with `true` loads no setting source |
| T5 | A changed path or `projectSettings` under the same name refuses the start, the retry, the wake and the resume, also when changed after the Task service's check; a start rule stops starting by itself |
| T6 | Locks: two steps in the same place overlap as folders do; the same relative path in two places does not; vault `.` does not hold a place. A start rule for `name:sub` does not cover `name:.`, another place or the vault |
| T7 | Regression: every caller that 19.6 refuses refuses a `name:` folder; an older worker is refused; existing stored values behave as before |
| T8 | Against an older Core: no place is offered, and a request naming one creates nothing, in the vault either |
| T9 | An automatic start never exceeds its ceiling (19.12): with the permission unset, set by a role default or a step, and on retry, send-back, resume and a continued thread. The delegation setting alone does not raise it |
| T10 | A restriction that cannot be held refuses the start, also with deny or ask rules and in full access; nothing is weakened or dropped |
| T11 | A changed permission or folder at retry is recorded as a new approval; the screen says how many steps run in full access |
| T12 | A `worktrees` folder that is a junction, a forbidden folder or overlaps another entry ignores the entry; a changed one changes the reference. Core refuses a worktree id for another run, Task or caller; an older Core and an older worker refuse it |
| T13 | Removal keeps a worktree that is dirty, has untracked files or submodules, is locked, is on another branch or cannot be read; never forces; leaves no target of a junction or link touched |
| T14 | Removal and retry or resume exclude each other; a failed removal and a Core restart in the middle are checked again, never assumed done |
| T15 | Two worktree operations on one repository are serialised; a direct writing step and worktree Tasks of one place do not run together; a dependent Task records its base commit, and one that does not contain every predecessor's final commit waits for a person |
| H1 | The owner registers a test repository, runs one work step and one check step in it, and sees the edits there and nothing in the vault |

Exit: T1 to T15 pass, earlier tests pass, and the owner accepts H1. H1 is a paid run and needs approval first.

**Gate.** Core allows no run in a place until T1, T2, T4, T5, T7, T9, T10 and T12 pass, and makes no worktree until T13,
T14 and T15 pass too.

## 19.8 To confirm in implementation

None of these decides whether a run is allowed: where one is not confirmed, the refusals of 19.5 and 19.6 stand.

- How the worker declares support, and that the SDK's setting sources and strict MCP configuration behave as T4
  expects. If they cannot be made to, runs in places stay refused.
- What Codex and the ACP providers load from a working folder. Each is allowed only after that is known.
- How the plugin shows an attempt's thread whose folder is in a place.

## 19.9 Order

1. Core: places, resolution, directory answer, refusals, the worker's setting sources.
2. Core: worktrees (19.11).
3. Task service and web, including 19.12 and 19.13.

## 19.10 The owner's decisions (2026-12-24)

| # | Question | Decision |
|---|---|---|
| W1 | Load a place's project settings by default? | No; per place, by the person |
| W2 | How are places registered: a file, or a screen? | The file first. A screen in the plugin can follow; not in the Task service |
| W3 | Which providers in the first version? | Claude only |
| W4 | Before P5, or after it? | Before: without it, plans cannot work on repositories outside the vault |
| W5 | What may an agent step do by default? (2026-12-25) | Everything: full access. Restrictions are set only where wanted |
| W6 | Where does development work happen? (2026-12-25) | In repositories outside the vault, in worktrees |

## 19.11 Worktrees

A registered repository is one folder, and two steps that write to one folder run one after the other (17). Work on a
repository therefore uses a worktree per Task.

**Who chooses what.** A person chooses the place. Where the place is a Git repository, each Task of a phase run, and each
Task of its own, gets one worktree and one branch. All its steps use them: work, check, send-back, retry, resume.
Working directly in the place stays a choice on the assignment, and is the only one for a folder that is no repository.

**Who makes it.** Core, on the service's request, because Core is what resolves and checks folders. The service never
passes a path.

| Matter | Rule |
|---|---|
| Location | A worktree folder of the place: `worktrees` in its entry, or by default a sibling of the repository named `<repository folder>.worktrees`. It follows the checks of 19.3 and belongs to that place |
| Written as | `name@<worktree id>:rest`. Core issues the id; a path is never written |
| What Core binds | Id, place and its reference, run, Task, path, branch and base commit, kept in Core. A request is admitted only for that run and Task |
| Branch | `task/<run>/<task>`, from the repository's default branch; the start commit is recorded |
| Git hooks | Core's own Git commands run with hooks disabled |
| Approval | The reference of 19.4 covers the place; its worktrees need no further approval |
| Locks | A step holds its Task's worktree, not the repository: Tasks of one repository run side by side. Steps of one Task still run one at a time where they write |
| Direct work | A writing step that works in the place itself holds the whole place: it does not run beside any worktree Task of that place |
| Shared Git data | Core's own worktree and branch operations on one repository run one at a time. An agent's Git commands can still collide there; such a failure is reported, not forced through |
| Isolation | A worktree keeps work apart. It is not a sandbox: an agent in full access can write other worktrees, the main checkout and `.git` |
| Settings and instructions | As 19.5, read from the worktree |

**A Task that needs another Task's change** in the same repository starts from the default branch where that change was
merged before it starts, and from that Task's branch otherwise (19.14). It gets a worktree of its own. The base is recorded as a commit, not a branch
name. Before the Task starts, Core confirms that this commit contains the final commit of every predecessor (or its
recorded merge commit). If it does not, or that cannot be told (a squash merge without a record, uncommitted work, two
unmerged predecessors on different branches), the Task stops for a person. Nothing is merged for them.

**Removal.** After the run or the Task has ended, and only then:

1. Every attempt that used the worktree has ended and its worker process is confirmed gone. If that cannot be told, the
   worktree is kept.
2. Core marks the worktree as being removed. While it is marked, a start, retry or resume in it is refused, and a
   worktree with a running or starting attempt cannot be marked.
3. Core confirms it is still what it recorded: same canonical path, registered as a worktree of that repository, on the
   recorded branch, not reached through a link.
4. It is kept, and reported with the reason, when it has uncommitted changes, untracked files that are not ignored, a
   submodule, a Git lock, another or a detached branch, or a state that cannot be read. Removal is never forced and does
   not follow links or junctions out of the worktree.

A removal that fails or is cut off by a restart stays pending and is checked again from step 1; it is never assumed
done. **Ignored files are deleted with the worktree** (installed packages, build output, but also a local settings or
data file); the approval screen and the removal report say so. The branch and its commits are never removed, and a later
retry makes the worktree again from the branch.

**Cost.** A new worktree has no installed dependencies; a step that needs them installs them, which takes time on each
Task.

## 19.12 Full access by default

This replaces the preset of 15.4 and 15.18 once approved.

- A step is given full access unless something restricts it. A check step too: it must be able to run tests.
- A restriction is set by a person where wanted: on a role default or on one step (read-only, write in the folder, listed
  commands). A folder rule or an agent profile still limits as before.
- The assignment table does not ask for a permission. It shows restricted steps and steps with something missing; the
  full table can be opened.
- The plugin's setting that allows delegation without approvals stays, and a person turns it on. While it is off, the
  service says so before approval; it does not fall back to a weaker mode by itself.
- A folder is where the step works and what it locks. In full access it is **not a limit on what the agent can touch**.

**Which permission is in force.** The most restrictive of all that apply: the agent's profile, folder rules, the role
default, the step's restriction, the start rule (for an automatic start) and what the provider and worker can hold.
"No restriction means full access" holds only for a run or Task that a person approved.

**Ceiling of an automatic start.** A run or Task that no person approved never has more than write in the folder with
the listed commands of its rule, whatever is unset or whatever a role default or step says. The ceiling stays for its
retries, send-backs, resumes and continued threads, and for anything an agent proposes. Going above it needs a person's
explicit approval on that Task, recorded as such; the delegation setting is not one. The service sends the ceiling with
the request, and Core keeps it with the thread and applies it at every start.

**Fail closed.** A restriction that cannot be shown to hold refuses the start; it is never dropped or weakened to let
work go on. Until it is confirmed that deny and ask rules hold in full access, a role that has any is not given full
access, and in a place it is refused as in 19.5.

**Retry.** Changing the permission or the folder is an approval of the new values, recorded with who and when. The screen
says how many steps run in full access, also when the table is not opened.

**Accepted risk.** An agent in full access with nobody watching can delete or rewrite any file the person can, run any
command and use the network. What Git does not hold may not be recoverable. The owner accepted this on 2026-12-25.
Whether Claude's deny rules hold in full access is to be confirmed before it is stated to a person.

**Not changed: start rules.** A rule can still never grant full access (16.6). A rule can start work from a GitHub issue,
whose text others may write, with no person looking. See Q1 in 19.14.

## 19.13 What the trial asks of the screens

- A folder for the whole phase is required only where a step has none.
- A deliverable outside the step's folder is shown before approval.
- A request for a value cannot be answered "done" with an empty note. The agent says whether it needs one.
- A step stopped by a refused permission offers changing the permission or folder and retrying. Proposals that only ask
  for permission are not shown as retries, because a note grants nothing.
- A retry or resume on the same thread sends what changed, not the whole brief again.

## 19.14 The owner's decisions on 19.11 and 19.12 (2026-12-25)

| # | Question | Decision |
|---|---|---|
| Q1 | May an automatic start rule run in full access? | Not for now: the ceiling of 19.12 holds. To be looked at again when the start of work can be verified, for example by a temporary token issued for it |
| Q2 | Should a Task start from an unmerged predecessor's branch, or wait for the merge? | From the branch, unless the plan already waits for the merge |
| Q3 | May a following Task take over its predecessor's worktree? | No. Each Task has its own, because a plan change can add or remove the Tasks that follow |

The tests for 19.11 and 19.12 are T9 to T15 in 19.7.
