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

| Criterion | Inside Core, mixed | **Module inside Core** | Separate service | Module now, split later |
|---|---|---|---|---|
| Boundary | None | Code and table boundary | Process boundary | As module |
| Atomicity of plan state and attempt creation | Yes | Yes | No: needs its own outbox and reconciliation | Yes, until split |
| Scheduler | Shared | Shared tick and outbox | Second one, or remote calls | Shared |
| Auth | Existing | Existing plus browser session | Holds the operator token, needs own auth | As module |
| Failure modes | One process | One process | Partial outage and divergence | One process |
| Start, stop, update, backup | One | One | Two | One |
| CPU and memory | Lowest | Lowest | Higher | Lowest |
| Development and test cost | Low, then rising | Medium | High | Medium |

The owner leans towards a separate service for long-term maintenance. The module gets most of that (own tables, own
API, one narrow port to A2A) without the consistency cost. Split later if the module needs to serve something other
than this Core, or its release cadence has to differ.

## 3.3 Source of truth

| Information | Vault/Git text | **Core database** | Own task service |
|---|---|---|---|
| Requirements, designs, reports, results | **Source** (Git where an external repository is named, else Vault) | Reference + version | Reference |
| Tasks, assignee, dependencies, approvals, comments, run state | Concurrent writes, no transaction, drifts | **Source** | Source, with sync to Core |
| Plan revisions | Editable after approval | **Source**, immutable snapshot | Source |

## 3.4 Plan representation

| Option | Branch, parallel, send-back, approval | Versioning and diff | Graph | Verdict |
|---|---|---|---|---|
| **Structured data (JSON graph)** | Explicit | By step id | Direct | Recommended |
| Text DSL or YAML note | Possible | Text diff; editing changes meaning silently | Needs a parser | Rejected as source; may be an export |
| Existing tasks, dependencies and policy | Dependencies only; no verdicts or rounds | Policy versions only | Partial | Rejected |
| Workflow engine or BPMN | Everything and more | Engine-specific | Engine-specific | Rejected: far beyond the need |

## 3.5 UI

| Criterion | Obsidian plugin | Inbox server (wordstation) | **Web UI served by Core** | Separate web app |
|---|---|---|---|---|
| Works with Obsidian closed | No | Yes | Yes | Yes |
| Graph libraries | Limited by plugin review and design gates | Free | Free | Free |
| Auth | Reuses the token | Has sessions; needs a proxy holding Core rights | New pairing sign-in in Core | All new |
| Scope | Fits | Changes its purpose (it is for what an AI asks a person) | Fits | Fits |
| Repositories touched | One | Two | One | One or two |
| Phone | No | Yes | Later | Later |

Several UIs over one API stays possible with any choice, because the API is built first.
