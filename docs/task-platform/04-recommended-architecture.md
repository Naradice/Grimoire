# D4. Recommended architecture

## Objects

```mermaid
erDiagram
  PROJECT ||--o{ PLAN_REVISION : "overall and per phase"
  PROJECT ||--o{ TASK : has
  PLAN_REVISION ||--o{ APPROVAL : receives
  PLAN_REVISION ||--o{ TASK : defines
  TASK ||--o{ STEP : has
  STEP ||--o{ STEP : needs
  STEP ||--o{ ATTEMPT : runs
  ATTEMPT ||--|| A2A_TASK : is
  TASK ||--o{ REFERENCE : cites
  TASK ||--o{ COMMENT : has
  PROJECT ||--o{ WORK_EVENT : records
```

A `TASK` may exist without a plan (Agile). It then has whatever steps the PM gave it, often one.

## Plan content

```json
{
  "tasks": [{ "id": "core", "title": "Rust Core", "purpose": "…", "exitCriteria": ["…"],
    "references": [{ "kind": "git", "repo": "…", "commit": "…", "path": "docs/x.md", "why": "interface" }],
    "steps": [
      { "id": "impl", "kind": "work",  "role": "Developer", "workArea": "worktree:core" },
      { "id": "qa",   "kind": "check", "role": "QA", "needs": ["impl"],
        "onVerdict": { "changes": { "sendBack": "impl" } }, "maxRounds": 3 }
    ] }],
  "links": [{ "from": "core.qa", "to": "integration.qa" }]
}
```

| Step kind | Executed by | Ends with |
|---|---|---|
| `work` | an agent | deliverables and `done` or `blocked` |
| `check` | a different agent session | verdict `pass` or `changes` (with an issue kind) or `blocked` |
| `wait` | nobody: an adapter watches an external source ([12](12-external-waits.md)) | a declared outcome, or attention |
| `human` | a person | done or cannot |
| `approval` | a person | approve, reject, send back; recorded against a subject hash |

Rules: forward edges form a DAG; send-back is a separate, declared edge with a round limit; steps with no path between
them run in parallel; a step starts when everything it needs has passed. There are no expressions.

## States

```mermaid
stateDiagram-v2
  [*] --> waiting
  waiting --> ready: needs passed
  ready --> running: attempt started
  running --> suspended: human task or question
  suspended --> running: answered, same session
  running --> passed
  running --> returned: verdict changes
  running --> attention: failed or no transition
  returned --> waiting
  passed --> stale: upstream sent back or plan changed
  stale --> waiting
  attention --> ready: PM or person decides
  passed --> [*]
```

A Task's state is derived from its steps (waiting, in progress, in review, waiting for a person, needs attention,
done, cancelled); pause is a flag beside it. A phase is done when all its Tasks are done and its exit approvals are
given. An agent's turn ending, or an A2A task completing, changes none of these by itself: a step passes only when
`submit_step_result` is accepted. A `work` step whose A2A task completes without it gets one reminder, then
`attention`.

## The runner

Deterministic, in the Task service. On each work event it, in one transaction:

1. applies the verdict or outcome to the step;
2. marks dependents `stale` on a send-back;
3. moves satisfied steps to `ready`;
4. writes one outbox action per start, keyed `(step, revision, round)`.

Starting an attempt creates a managed A2A task as its own root, with that key. Claims, leases, dispatch ids and
recovery of the run are Core's existing ones.

**PM wakes**, batched per project, with reason, ids and what changed: planning requested; phase to be detailed; a
verdict or failure with no transition; round or budget limit; a change requested by a person; phase or project
complete. Nothing else.

## Plan revisions and approval

- A revision is immutable once submitted; its hash covers the canonical JSON and pinned reference versions.
- Only the approved revision is executed. A proposal holds the affected steps and changes nothing else.
- An approval stores principal, device, time, revision and hash. Agents have no approval tool.
- Completed attempts and verdicts keep the revision they ran under.

## Agent tools

`prepare_review_request`, `await_review`, `list_waits`, `cancel_wait` (P1a), `propose_plan`, `propose_plan_change`, `create_task` (Agile), `get_task_context`, `submit_step_result`,
`request_human_task`, `add_task_reference`, `comment_task`.

`get_task_context` returns the short state, the wake reason, references with their `why`, the last result and what
changed since this agent last read. Full history is a separate call.

## Limits against loops and cost

Round limit per send-back; one running attempt per step; per-project cap on concurrent and total attempts; PM wakes
coalesced; a paused or over-limit project starts nothing.

## Where this runs

The objects, runner and tools above belong to an independent Task service. Its boundary with Core, failure behaviour
and Core changes are in [09](09-task-service-and-shell.md); approval in [10](10-approval-and-credentials.md).

`Project` and `Phase` are optional: a `Task` can exist alone. A planned phase is Tasks created from an approved
revision; an Agile Task is created directly. The runner sees only steps, so both use one model.

## Remaining risks

| Risk | Handling |
|---|---|
| Two databases disagree | One owner per datum, idempotent starts, reconciliation, restore procedure |
| Core and service versions drift | Versioned contract and contract tests |
| Agents report a wrong verdict | Separate check session, exit criteria, approval steps at key points |
| Plans too large to review | Phase folding, diff view, ask about a step |
| Parallel work collides | Work areas; integration as its own Task |
