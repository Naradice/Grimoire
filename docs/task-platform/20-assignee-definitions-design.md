# D20. Assignee definitions

Status: **draft. The owner approved the shape on a screen mock on 2026-12-25; approval of this design waits for its
review.** Nothing here is implemented.

Written against the Task service after D19 increment 3. Core does not change.

## 20.1 Problem

The default for a step is stored per role name (`role_default`). Role names come from whoever proposes the plan and
differ from plan to plan (`write`, `writer`, `ask`, `asker`, ...), so a person registers much the same values again and
again, and the assignment table is where they find out. The person wants to define an assignee once, then pick it and
fill in only what differs per step, which is the working folder.

## 20.2 Model

**Assignee definition** (`assignee`): what a person registers once.

| Field | Meaning |
|---|---|
| `id` | Stable id |
| `name` | Unique, shown in the picker |
| `agentId` | The agent |
| `provider` | Provider |
| `model` | A model, or empty: chosen from the step's complexity |
| `models` | Used when `model` is empty: per complexity, the built-in suggestion where left out |
| `reasoning` | Optional |
| `permissionMode`, `commands` | The restriction; none means full access |

A definition holds no folder.

**Initial choice.** For a step, the first that exists:

1. The assignee last approved for this role name (`role_choice`: role, assignee id, folder).
2. The default assignee for the step's kind (one for work, one for check), set on the definitions screen.
3. The only definition that could take the step, if exactly one could.
4. Nothing: the person picks.

`role_choice` is written when a person approves; nobody edits it. It also keeps the folder approved for that role name,
which prefills the folder field, as the folder of a role default does today.

**A candidate that cannot be used.** A remembered or default definition that was deleted, or that could not be approved
for this step (20.4), is skipped and the next candidate is taken; the row says which was skipped and why. Deleting a
definition also removes the `role_choice` rows and the default that point to it. A remembered folder is checked like a
typed one and is shown as a problem where it is no longer usable.

## 20.3 What is approved

Unchanged. Picking a definition copies its values into the step's values, the screen shows those concrete values (the
model chosen included), and the approval sends and stores exactly them, not the definition's id. A definition edited or
deleted after the screen was shown does not replace them: the person approves what was shown, or picks again. Editing or
deleting a definition changes no approved run, start rule or change already proposed.

At approval the service checks the sent values again, as now: that the agent, provider and model can take them, the
folder, and the limits below. It refuses; it does not adjust.

**A definition never widens.** What a step is given is the strictest of the definition's restriction and every limit that
already applies: the agent profile's maximum, the role's folder rules, the ceiling of a run no person started (D19
19.12), and, for an automatic start, what the start rule grants.

- Modes are only lowered. The ceiling takes the stricter of the definition and `workspace_write`: a `read_only`
  definition stays `read_only`.
- Allowed commands are only narrowed: a definition adds no command that a limit does not already allow.
- Retry, resume and plan change keep the limits of the run. Picking another definition cannot lift them.
- Where it cannot be told that the provider holds a limit, the start is refused.

## 20.4 Screens

- **Assignment table**: steps grouped by Task with the Task's name. Each step has one picker (name, model, restriction)
  and one folder field. A step with a problem shows it in its row, and approval cannot be pressed while there is one.
  A registered place keeps its existing block (D19).
- **Definitions**: list, add, edit, delete, and which one is the default for work and for check. The agent can be
  created there, as in today's role form.
- **Retry, plan change and start rule forms** use the same picker.
- There is no per-step override of model or restriction. To differ, add a definition.

A step whose stored values match no definition (an older run, or a definition edited since) shows them as
"current values" and keeps them unless another is picked.

## 20.5 API

`GET /api/assignees` returns the definitions and the two defaults. `PUT /api/assignees/{id}` creates or replaces one,
`DELETE /api/assignees/{id}` removes one, `PUT /api/assignee-defaults` sets the defaults. All need a person, as
`/api/roles` does. `/api/roles` is removed with the role form. The suggestion answers each step with `assigneeId`
beside its values.

## 20.6 Migration

Once, in one transaction, when the database is opened. The same transaction records that the migration was done, so
opening the database again does nothing. If any part fails, nothing is written and the service does not start:

- Each distinct combination of agent, provider, models, reasoning, restriction and commands in `role_default` becomes a
  definition named after the first of its roles; a number is added where a name is taken.
- Each old role writes a `role_choice` with its definition and folder.
- The roles `worker` and `reviewer`, where present, set the defaults for work and check.
- `role_default` is left in place and no longer read, so that the previous build still starts after a rollback.

**Rollback and upgrade again.** There is no synchronisation in either direction.

- The previous build reads `role_default` as it was at the migration: definitions made or edited since are not there.
- What is changed in `role_default` while rolled back is not imported on the next upgrade: the definitions stay the
  source, and the migration does not run again.
- Approved runs, start rules and proposed changes hold their own values and limits, which both builds read as before.

A restriction that is no longer offered stays as stored, and the definition cannot be picked until a person fixes it: it
must not read as no restriction.

## 20.7 Tests

| Id | What is shown |
|---|---|
| A1 | A new role name gets the default for its kind without any registration |
| A2 | A role name approved before gets the same assignee and folder |
| A3 | Editing or deleting a definition leaves approved runs and start rules as they were |
| A4 | A ceiled suggestion lowers a definition without a restriction, and says so |
| A5 | An agent with folder rules is never offered full access through a definition |
| A6 | Migration: duplicates merge, choices and defaults are kept, an unoffered restriction stays refused |
| A7 | The table cannot be approved while a row has a problem, and the problem is in the row |
| A8 | A deleted or unfit remembered or default definition is skipped, and the row says why |
| A9 | A definition edited or deleted after the screen was shown does not change what is approved; an unfit value or folder is refused at approval |
| A10 | A definition widens nothing: `read_only` stays under a ceiling, no command is added, and retry, resume and change keep the limits |
| A11 | Opening again does not migrate twice; a failed migration writes nothing; `role_default` changed after a rollback is not imported; approved values stay |

## 20.8 Open for review

- A definition with an empty model keeps the per-complexity suggestion, so that light steps still get a light model.
- One increment: service, migration and screens together.
