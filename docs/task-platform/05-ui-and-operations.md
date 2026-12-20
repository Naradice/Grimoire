# D5. UI and operations

The clickable mock-up is [`prototype/index.html`](prototype/index.html). It is static sample data, not product code,
and decides no library. Its phase graph is drawn from the same plan data the panels show, which is the rule for the
product: one plan, executed and displayed.

The screens are routes of one web app with one sign-in ([09 §9.7](09-task-service-and-shell.md)).

| Screen | What it answers |
|---|---|
| Overall plan | Phases, order, what can run together, where a person approves, how far it is |
| Phase plan | Tasks and steps, roles, parallel work, send-back routes (dashed), human tasks |
| Step detail | Purpose, deliverables, exit criteria, verdict routes, references |
| Ask about a step | A question with the step id and revision attached |
| Plan change | Added, removed and changed steps; which running work is held |
| Tasks | State, assignee, what each is waiting for |
| Waiting for you | Approvals and human tasks, oldest first |

## Operations

- **Review:** open the link from the inbox; read the graph; select only what is unclear; approve, reject with a
  comment, or ask.
- **Ask about a step:** the Task service has Core send the question, with the plan revision and step, to the PM's project thread. The answer
  appears under that step. A change that comes out of it is a new proposal, never an edit.
- **Hover** shows a one-line summary; **selecting** shows the same and more, so touch devices lose nothing.
- **Status** is a shape and a word, not colour alone.
- **Large plans:** phases and task groups fold; only the active phase is open.
- **In Obsidian:** the Threads view gains a Task label and state per thread and a link to the web screen.
- **In the inbox:** one item per approval or human task, with a link. Approval items use `external-screen`, so the
  answer is given on the screen that shows what is being approved.

## Library candidates (to decide in Phase 1)

A React front end with a layered-layout graph (for example React Flow with ELK, or Dagre with hand-drawn SVG).
Mermaid is not proposed for the main view: per-node hover, selection and state updates are weak.
