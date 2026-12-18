# 06 - Collaboration Policy Design

Status: Phase 0 draft, 2026-12-18. All of this is Grimoire policy. None of it is part of A2A.

## 1. Policy model

One schema, seven policies, stored per layer (Core Security, Project, Role, Task; see ADR-009).
Constraints combine most-restrictive; defaults take the most specific layer.

| Policy | Kind | Fields (proposed) | Existing counterpart |
|---|---|---|---|
| Delegation | constraint | `allowed_roles[]` with `max` concurrent, `max_delegation_depth` | role frontmatter `spawn: [{role, max}]` |
| Communication | constraint | `allowed_targets[]` (agents/roles that may be messaged directly) | none (today only parent/child) |
| Execution budget | constraint | `max_parallel_tasks`, `max_retries`, `spawn_budget` (starts since last person input), `max_usage` (plan window %), `task_deadline`, `max_stall_resumes` | `spawn_budget`, `spawn_max_usage`; Core `MAX_CHILDREN=4`, `MAX_DEPTH=2` |
| Notification | default | per event: `store_only`, `notify_requester`, `notify:<agent>`, `person`, `escalate` | child-turn-end notice (fixed) |
| Wake-up | default | per event: `wake` / `no_wake`, `debounce_ms` | fixed |
| Synchronization | default | `immediate`, `any`, `all`, `manual`; `priority_events: [failed, input_required]` | none |
| Routing | default | `on_completed.target`, `on_failed.target`, artifact hand-off target | none |
| Escalation | default | `target`, `on_budget_exceeded`, `on_unrecoverable_failure`, `on_stalled` | none |

Existing role frontmatter stays valid and is read as the Delegation and Budget policies. New keys are added
under `communication`, `notification`, `synchronization`, `routing`, `escalation`, `execution` as in the
plan's example, which is adopted as the **shape** (the example in the plan was marked conceptual; it is
confirmed here with `spawn` kept as an alias of `delegation.allowed_roles`). A role note with none of the
new keys behaves like today **plus** the explicit-completion rule (doc 07).

## 2. Primitives the scheduler uses

- **Task Group**: `task_groups(group_id, owner_agent, policy, state)` and `task_group_members`. Created by
  the requester when delegating several tasks with `sync = all|any`. The group fires a *single* wake event.
- **Dependency**: `task_dependencies(task_id, depends_on_task_id, required_state)`. A task with unmet
  dependencies is created `SUBMITTED` and **held** (not started); the Scheduler starts it when satisfied.
  Cycle check at creation. If a dependency ends `FAILED/CANCELED/REJECTED`, the dependent is `CANCELED`
  with `grimoire.reason = "dependency"` and escalation applies.
- **Routing rule**: on a task event, name the next target (a new task with the finished artifacts
  attached, or a notification).

## 3. Scheduler decision function

`decide(event, task, policies, groups, budgets) -> [Action]` where an action is one of
`Wake(agent, compact_context)`, `StartHeldTask(task)`, `CreateRoutedTask(...)`, `Escalate(target, reason)`,
`Suppress(reason)`. It is deterministic over persisted state so it is testable without a provider and
replayable after a crash. Each result is recorded as a `policy_decision` event.

## 4. The four styles on the one model

Notation: T = task, `-> X` = wake X. "Store" = persisted + shown, no wake.

### Hierarchical (PM, Developer, Reviewer)
Policy: PM `sync = all` over the group, `priority_events: [failed, input_required]`; workers
`notification.progress = store_only`.

```
PM creates group G{T1->Developer, T2->Reviewer}
T1 SUBMITTED, T2 SUBMITTED        store
T1 WORKING, progress x N          store                       (no PM wake)
T1 COMPLETED                      group G: 1/2 done           suppress
T2 COMPLETED                      G satisfied                 -> PM once, compact results of T1+T2
T2 FAILED (any time)              priority event              -> PM
```

### Waterfall (Designer, Developer, QA, Reviewer)
Policy: `routing.on_completed.target` per role, or dependencies declared up front; PM not in the loop.

```
T1(Designer) COMPLETED  -> routing: create T2(Developer) with T1.artifacts   [PM not woken]
T2 COMPLETED            -> create T3(QA) with T2.artifacts
T3 COMPLETED            -> create T4(Reviewer)
T4 COMPLETED            -> notify PM (last stage: on_completed = requester)
Any FAILED / budget     -> escalation.target = PM
```
Equivalent with dependencies: T2 `depends_on T1:COMPLETED` held, and so on.

### Agile (PM assigns and re-plans)
Policy: PM `sync = any` or `manual` with a `debounce_ms`; workers store progress; `COMPLETED` wakes PM.

```
PM creates T1..T3 individually (no group)   T1 COMPLETED -> PM (debounce 5 s; T2 done within window -> one wake with both)
PM evaluates, creates T4 from results       T4 created as a new task referencing T1
```

### Peer-to-peer (Developer, QA direct)
Policy: Developer `communication.allowed_targets: [qa]`, QA `[developer]`; PM only on the root task.

```
T_root(PM -> Developer) WORKING
Developer creates T_a(QA review)  child of T_root     QA: COMPLETED with defects  -> Developer
Developer fixes, creates T_b(QA re-check)             ... loop counted in root budget (max_retries)
No defects: Developer reports T_root COMPLETED         -> PM once
Budget or depth exceeded                               -> escalation.target = PM
```

### Mixed
Layers compose because policy is per role and per task: project-level Agile for PM, a Waterfall chain
created as a dependency set inside one implementation task, Developer/QA peers inside it, and a final
Hierarchical approval group owned by PM. The Scheduler needs no per-style code; the mixture is only
different policy values on different tasks. (Phase 3 must prove this with a test for each style plus one
mixed case; see doc 08.)

## 5. Scenario coverage check

| Scenario | Covered by |
|---|---|
| A progress suppression | Notification default `store_only` + wake table |
| B all-sync of 3 tasks | Task Group `sync = all` |
| C waterfall | routing / dependencies |
| D peer review with budget | communication + `max_retries` + escalation |
| E human input | doc 05 section 6 |
| F local/remote | same `AgentEndpoint` and same policies |
| G recovery | doc 05 section 7 |
| H turn without completion | doc 05 section 3 stalled-task rule |

## 6. Open policy questions

1. Where role-note policy is parsed and validated (plugin or Core): ADR-008.
2. Whether `any` should count `INPUT_REQUIRED` as satisfying (proposal: only if listed in `priority_events`).
3. Per-task override syntax in `start_thread` arguments.
4. Debounce vs the existing 1500 ms gather: proposal is to keep 1500 ms as the default debounce.
