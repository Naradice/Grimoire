# 06 - Collaboration Policy Design

Status: revision 2 (review of `53cddc64`). All of this is Grimoire (G). None of it is A2A.
Changed: sections 2-3 (formal resolution), 4 (groups), 5-6 (ownership, routing), 8 (messaging) are new or rewritten.

## 1. Policy kinds

Two kinds with different resolution rules (ADR-009):

- **Constraints** limit what is allowed: allowed/denied targets, delegation, communication, limits, budgets,
  deadlines, security.
- **Defaults** choose behaviour: notification, wake, synchronization, routing, escalation, `human_wait`.

| Policy | Kind | Fields |
|---|---|---|
| Delegation | constraint | `delegation.allowed_roles[]` (`role`, `max`), `delegation.denied_roles[]`, `max_delegation_depth` |
| Communication | constraint | `communication.allowed_targets[]`, `communication.denied_targets[]` |
| Execution budget | constraint | `max_parallel_tasks`, `max_retries`, `spawn_budget`, `max_usage`, `task_deadline`, `max_wait`, `max_stall_resumes`, `root_budget` |
| Notification | default | per event: `store_only`, `notify:<target>`, `person`, `escalate` |
| Wake-up | default | per event: `wake` / `no_wake`, `debounce_ms` |
| Synchronization | default | `immediate`, `any`, `all`, `manual`; `priority_events` |
| Routing | default | `on_completed`, `on_failed`: `target`, `artifacts: attach|none` |
| Escalation | default | `target`, `on_budget_exceeded`, `on_unrecoverable_failure`, `on_stalled`, `on_wait_expired` |

Existing frontmatter (`spawn`, `spawn_budget`, `spawn_max_usage`) stays valid and maps to `delegation` and
`execution` (ADR-008).

## 2. Layers

`Core Security` (Core configuration, compiled limits such as `GLOBAL_MAX_CHILDREN`, `GLOBAL_MAX_SPAWN_DEPTH`,
`max_wait` caps; never settable from a vault) -> `Project` -> `Role` -> `Task` (overrides given when a task or
group is created). A layer may be absent. A layer is stored as a versioned policy document (ADR-008).

## 3. Formal resolution, field by field

Notation: a field is **missing** if the key is absent or its YAML value is `null`; **empty** if it is an
explicit `[]` or `{}`; otherwise **set**. `null` is treated as missing and produces a validation warning.

| Field type | Missing | Empty | Set | Effective value across layers |
|---|---|---|---|---|
| Allow-list (`allowed_roles`, `allowed_targets`) | layer has no opinion | layer allows **nothing** | layer allows exactly these | **intersection** of all layers that are set or empty. If no layer is set, the closed default of the field applies: delegation = none (preserves today's "a role with no `spawn` starts nothing"); communication = own requester and own children only |
| Deny-list (`denied_*`) | no opinion | no denies | these denied | **union** over all layers; deny beats allow |
| Numeric limit (`max_*`, `*_budget`, `*_deadline`) | no opinion | n/a (invalid) | the limit | **minimum** over layers that set it, and the Core security cap. `0` means "none allowed". Negative, non-integer or non-numeric -> invalid |
| Counter-based budget (`spawn_budget`, `root_budget`) | no opinion | n/a | allowance | minimum of allowances; the **count of use** is kept per scope (since last person input / per root task) and is never reset by a policy change |
| Default (notification, wake, sync, routing, escalation, `human_wait`) | inherit the less specific layer's value | an empty map means "no override at this layer", same as missing | the layer's value | **field-level** most specific wins: Task > Role > Project > built-in default. Merged per key, not per document |
| Boolean flags (`legacy_turn_end_completes`) | built-in default | n/a | value | most specific wins; a flag cannot be set at Project/Task level if the schema marks it role-only |

**Conflicts.**

- *Notification vs routing:* independent. A routed task and a notification to the same agent are one
  `Wake` (action id includes the target agent, so it is deduplicated, ADR-013).
- *A resolved target the communication constraint forbids:* the action is dropped with a `policy_decision`
  event, and `escalation.target` is tried; if that is also forbidden, the action goes to **`person`**, which is
  never blockable by a role or task policy (security floor).
- *Two defaults at equal specificity* cannot occur: each layer holds one value per field; within a layer a
  duplicate key is a validation error.
- *`any`/`all` with `priority_events`:* priority events always win over group satisfaction (section 5).

**Mandatory constraints at execution time.** Constraints are **not** snapshotted. The delegation,
communication, depth, root-budget and deadline checks are evaluated again when an action executes (and when a
task is created), with the *current* Security and Project layers and the **minimum** of the snapshot and
current Role values. Tightening applies immediately; loosening a Role applies to tasks created afterwards.
Defaults **are** snapshotted: a task records `policy_ref` (role id + version, project version, hash of
task overrides) at creation and uses that resolved default set for its whole life.

**Validation.** Core validates every published document (JSON schema + semantic checks: types, ranges,
known keys, role ids exist, no duplicate keys, roles in `allowed_*` not self-referential cycles beyond
`max_delegation_depth`). Unknown keys are preserved and warned, except in the `security` namespace where they
are rejected.

**Invalid configuration handling.** Rejected as a whole at publication; the previous accepted version stays
in force; if the role has no accepted version, delegation and routing for it **fail closed** with reason
`policy-invalid`. A running task never loses its snapshot because a later edit was invalid.

**Policy changes during active tasks.** See "Mandatory constraints at execution time". Role removed:
active tasks keep their snapshot; new delegation to the role is refused.

**Snapshots and versions.** `roles.version` increments on every accepted publication; `policy_snapshots`
holds the immutable document per version (ADR-008). `tasks.policy_ref` points at it. `policy_decision` events
record which version decided.

## 4. Primitives

- **Task Group**: section 5.
- **Dependency** `task_dependencies(task_id, depends_on_task_id, required_state)`: the dependent is created
  `SUBMITTED` with `hold_reason = "dependency"` and released by `StartHeldTask` when satisfied. Cycle check at
  creation. A dependency that ends `FAILED/CANCELED/REJECTED` cancels the dependent with
  `grimoire.reason = "dependency"` and escalation applies.
- **Routing rule** `routing_rule_id` on a role policy entry: on a task event, create a next task (section 6).

## 5. Task groups (review P2-01)

`task_groups(group_id, owner, workflow_id, sync, state, required_states, priority_events, open_deadline,
epoch)`; `task_group_members(group_id, task_id)`.

| State | Meaning | Membership |
|---|---|---|
| `open` | being assembled | members may be added by the owner |
| `sealed` | membership final | no additions; an addition is refused (`group-sealed`) |
| `satisfied` | sync condition met | final |
| `cancelled` | owner cancelled the group, or it was sealed empty | members that are non-terminal are cancelled (`cancel_task` on each) |

- **Finality.** Membership is final when the group is **sealed**. Creating a group with its full member list
  in one call (the batch `start_thread` form) seals it at creation. Incremental creation requires an
  explicit `seal_group`. An `open` group is never evaluated, so `all` cannot be satisfied while tasks are
  still being added. An `open` group not sealed within `open_deadline` (default 60 s) is sealed as it stands
  and a `policy_decision` records it.
- **Satisfaction.** `all`: every member is in `required_states` (default `COMPLETED`). `any`: the first member
  reaches `required_states`. `manual`: never evaluated; the owner reads with `get_task`. `immediate`: no group
  logic, each event is decided on its own.
- **Priority events.** A member entering a state in `priority_events` (default `FAILED`, `REJECTED`,
  `INPUT_REQUIRED`, `AUTH_REQUIRED`) wakes the owner once for that event with the compact status, without
  waiting for the group; the group stays sealed and keeps counting unless `fail_fast: true`, which cancels
  the remaining members.
- **Wake counts.** Satisfaction wakes the owner **exactly once** (action id = `group_id + epoch +
  "satisfied"`). Priority events wake once per (member, event). Wakes within `debounce_ms` for one owner
  merge into one `Wake` whose context lists all of them.
- **After the wake.** If the owner adds more tasks it creates a **new group** (new epoch); a satisfied group
  is never reopened. A member that is *terminal* at seal time counts at once, so an all-terminal group
  satisfies at seal.
- **Cancellation.** `cancel_task` on one member removes it from the satisfaction requirement only if
  `required_states` includes `CANCELED`; otherwise the group continues to wait on the remaining members and
  the cancelled member is reported as a priority-class event (`CANCELED` is listed when the cancel was
  not made by the owner).

## 6. Ownership and routing inheritance (review P2-02)

| Identifier | Meaning | Set |
|---|---|---|
| `requester` | immediate delegator of this task | at creation |
| `root_task_id` | first task of the delegation tree | inherited |
| `workflow_id`, `workflow_owner` | optional named workflow and the agent/thread that gets its final outcome | at root creation; inherited; default owner = root's requester |
| `assignee` | agent serving this task | at creation / `reassign_task` |
| `routed_from_task_id` | provenance of a routed task | at routing |
| `notification_targets` | resolved per event from policy using symbolic targets | at decision time |

Symbolic targets: `requester`, `workflow_owner`, `root_requester`, `previous_assignee`, `agent:<id>`,
`person`. `notify_requester` of the first draft is retired.

**A routed task** (created by a routing rule on task T1 completion) inherits:

| Inherited unchanged | Set new | Computed |
|---|---|---|
| `context_id`, `root_task_id`, `workflow_id`, `workflow_owner`, root budget counters, task-level policy overrides of the workflow | `task_id` (derived from the action id), `assignee` (routing target), `routed_from_task_id = T1` | `requester`: by `routed_requester` rule, default **`workflow_owner`** (so the next stage's failures and questions reach the owner rather than a finished stage); `depth + 1`; inputs = T1 artifacts as `referenceTaskIds` and artifact parts; constraints = intersection of the assignee's and workflow's constraints |

**Final-stage notification.** In a Waterfall, the last stage's policy is `on_completed: notify:workflow_owner`.
Because `workflow_owner` is inherited unchanged through any number of routing stages, the final stage
reaches the same owner without chain walking and without an ambiguous "requester". The PM is not woken
between stages because intermediate stages set `on_completed: route` and `notification.completed: store_only`.

## 7. The four styles on the one model

Notation: `T` task, `->X` wake X, "store" = persisted and shown, no wake.

**Hierarchical** - PM creates a sealed group `G{T1->Developer, T2->Reviewer}`, `sync = all`,
`priority_events` default.
```
T1,T2 SUBMITTED; progress x N           store
T1 COMPLETED                            G: 1/2             no wake
T2 COMPLETED                            G satisfied        ->PM once
T2 FAILED at any time                   priority           ->PM (once for this event)
```

**Waterfall** - routing rules, `workflow_owner = PM`.
```
T1(Designer) COMPLETED   rule: route -> create T2(Developer), requester = PM, inputs = T1 artifacts   (PM not woken)
T2 COMPLETED             route -> T3(QA)
T3 COMPLETED             route -> T4(Reviewer)
T4 COMPLETED             on_completed: notify:workflow_owner           ->PM once
any FAILED / budget      escalation.target                              ->PM
```

**Agile** - PM individual tasks (no group), `notification.completed: notify:requester`, `debounce_ms: 5000`:
two completions within 5 s merge into one wake.

**Peer-to-peer** - Developer and QA each list the other in `communication.allowed_targets`; QA review
requests are messages/tasks under the Developer's root task.
```
T_root(PM -> Developer) WORKING
Developer -> QA: message{intent: revision_request?/question} in task T_a   ->QA
QA -> Developer: message{intent: answer} / T_a status          ->Developer      (PM not woken)
loop counted by root_budget / max_retries; exceeded           escalation.target ->PM
Developer reports T_root COMPLETED                            on_completed: requester ->PM once
```

**Mixed** - policy differs per role and per task (project-level Agile for PM; a Waterfall chain inside one
implementation task, a peer loop inside its Developer/QA stage, a final Hierarchical approval group). The
Scheduler has no per-style code.

## 8. General agent-to-agent messaging (review P2-03)

Ordinary communication is an A2A `Message` with `taskId` set (the task is the conversation anchor; a
free-floating chat without a task is outside this design). `send_to_thread` becomes `send_message` on the
child's task with the same arguments. Direction: requester <-> assignee, plus peers allowed by
`communication.allowed_targets`. The sender's intent is a hint in `metadata["grimoire.intent"]`; absent means
`info`.

| Intent | Stored | Wakes recipient | Wait interaction |
|---|---|---|---|
| `question` | yes | **yes** (unless policy says `store_only` for a role pair) | sender may register `message_from` wait for the answer |
| `answer` | yes | **only if** an active wait of the recipient matches this sender/task, or the recipient's policy says so; otherwise stored | satisfies a matching wait (once) |
| `info` | yes | **no** (visible via `get_task`, appears in the next wake's compact context) | none |
| `revision_request` | yes | **yes**, and the assignee's task returns to `WORKING` if it was `INPUT_REQUIRED` | on a **terminal** task: refused as in A2A; the sender creates a new task referencing it |
| `stand_by` | yes | **no**, and an `INPUT_REQUIRED` task stays so; a `WORKING` one becomes `INPUT_REQUIRED` when its turn ends without a result, instead of being resumed as stalled, and the requester is not told | none; refused for a task not yet started or a remote assignee (use `cancel_task`) |
| `artifact_ref` | yes (artifact id + task reference in a part) | no | none; the recipient fetches the artifact |

Rules shared by all: duplicates dropped by `messageId` (the sender's, scoped to the task); a wake is an
ordinary `Wake` action (ADR-013) and is debounced; a message from an agent outside the communication
constraint is dropped and escalated (section 3); the recipient never receives raw history, only the
compact context. A **bidirectional** exchange inside one task therefore needs no extra protocol: each
`question` wakes its recipient, each matching `answer` satisfies the asker's wait, and the **requester of the
root is not woken** by messages between two other agents (Acceptance scenario I, doc 08).

## 9. Scenario coverage

A progress suppression: defaults (section 3). B `all`-sync: groups (5). C waterfall: routing + inheritance
(6, 7). D peer review: communication + budgets + escalation (7, 8). E human input: doc 05 section 8.
F local/remote: same endpoint and policy. G recovery: doc 05 sections 4, 5, 9. H turn without completion:
doc 05 section 4. I bidirectional messaging: section 8.
