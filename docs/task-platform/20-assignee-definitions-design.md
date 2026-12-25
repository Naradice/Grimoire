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

## 20.3 What is approved

Unchanged. Picking a definition copies its values into the step's values, and the approval stores those values as now.
Editing or deleting a definition changes no approved run, start rule or change already proposed.

The limits of D19 19.12 apply to the copied values: a run no person started is lowered to `workspace_write`, and an agent
with folder rules is never given full access. Where a value is lowered or refused, the row says which and why.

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

In one transaction, when the database is opened:

- Each distinct combination of agent, provider, models, reasoning, restriction and commands in `role_default` becomes a
  definition named after the first of its roles; a number is added where a name is taken.
- Each old role writes a `role_choice` with its definition and folder.
- The roles `worker` and `reviewer`, where present, set the defaults for work and check.
- `role_default` is left in place and no longer read, so that the previous build still starts after a rollback.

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

## 20.8 Open for review

- A definition with an empty model keeps the per-complexity suggestion, so that light steps still get a light model.
- One increment: service, migration and screens together.
