# D3. Architecture comparison

## 3.1 Management Task and A2A Task

| Criterion | A: fully separate | B: add fields to A2A Task | **C: layer that references A2A** |
|---|---|---|---|
| A2A conformance | Good | Poor: needs non-terminal "done" states | Good |
| Lifecycle | Two unrelated ones | One, overloaded | Task over attempts |
| Human tasks | Natural | A person is not an A2A agent | Natural: a step with no attempt |
| Review and send-back | Natural, but results must be copied | Terminal tasks cannot reopen | New attempt per round |
| Parallel and dependencies | New | Existing ones cancel dependents irreversibly | New, reversible |
| External A2A agents | Separate adapter | Direct | Direct, through attempts |
| Existing scheduler | Duplicated | Heavily modified | Reused for delivery, one evaluator added |
| Double state | High if attempts are mirrored | None | Low: the layer stores links and verdicts, not attempt state |
| Cost | High | Medium, risky | Medium |
| Maintenance | Medium | Poor | Good |

## 3.2 Service separation

See [09 §9.1](09-task-service-and-shell.md). Recommended: an independent service.

## 3.3 Source of truth

| Information | Vault/Git text | Core database | **Task service database** |
|---|---|---|---|
| Requirements, designs, reports, results | **Source** (Git where an external repository is named, else Vault) | Reference + version | Reference |
| Tasks, assignee, dependencies, approvals, comments | Concurrent writes, no transaction, drifts | Possible, tied to Core releases | **Source** (run state stays in Core) |
| Plan revisions | Editable after approval | Possible | **Source**, immutable snapshot |

## 3.4 Plan representation

| Option | Branch, parallel, send-back, approval | Versioning and diff | Graph | Verdict |
|---|---|---|---|---|
| **Structured data (JSON graph)** | Explicit | By step id | Direct | Recommended |
| Text DSL or YAML note | Possible | Text diff; editing changes meaning silently | Needs a parser | Rejected as source; may be an export |
| Existing tasks, dependencies and policy | Dependencies only; no verdicts or rounds | Policy versions only | Partial | Rejected |
| Workflow engine or BPMN | Everything and more | Engine-specific | Engine-specific | Rejected: far beyond the need |

## 3.5 UI

See [09 §9.7](09-task-service-and-shell.md). Recommended: one web shell served by the inbox server, with the Task
service behind a proxy. A plugin-only UI stops working when Obsidian is closed; a separate app makes the person switch.
