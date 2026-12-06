# Human Inbox — Design Memo

Status: proposal, 2026-12-06. No code yet. This memo describes a feature that does not exist; every
statement about *current* code was read from the tree at commit `0b39c871` and names its file.

> **日本語の要約**
> AI が「人の回答が必要なこと」を登録し、人が Grimoire の受信箱ビューで選択肢を押すか文章で答え、
> 回答が登録したスレッドへ通常のユーザーメッセージとして届く仕組みの設計メモ。AI 側は内蔵ツール
> `ask_human`（登録してすぐ返る。待たない）、人側は Threads ビューと同じ流儀の右サイドバーの
> 受信箱ビュー。保存は `.grimoire/inbox/<id>.json`（1 件 1 ファイル）。スレッドのタブが閉じていても
> 会話を自動で再開して届ける。受信箱から vault の `人のTodo.md` へ一方向に書き出し、AI がノートを
> 読み直す手間をなくす。戻せない操作（削除・push・お金）の承認は最初のスコープに入れず、
> 実験計画だけ §10 に置く。人が決める点は §12 にまとめた（推奨つき）。

## 1. Purpose, non-goals, terms

### Purpose

Today a thread that needs a person writes a line into a vault note (`<project> 人のTodo.md`, and the
dated list in the diary) and a later thread reads the notes again to learn the answer. Re-reading
notes costs tokens on every pass and the answer reaches the asker only when somebody remembers to
tell it. Claude Code Desktop has the opposite shape: the assistant offers choices, the person presses
one, and it arrives as the person's reply. Grimoire should have that, for threads that are not
open on screen.

The inbox is a **durable queue of questions that only a person can answer**, with one path back:

1. a thread registers an item with `ask_human` and carries on (the call returns at once);
2. the person sees it in the Inbox view, grouped by project and ordered by due date, and answers;
3. the answer is delivered to the registering thread as an ordinary user message — reopening the
   conversation if its tab is closed;
4. optionally, the item is also appended to the project's `人のTodo.md`, so the existing routine
   keeps working without anybody re-reading anything.

### Non-goals (first scope)

- **Approvals of irreversible actions** (delete, push, spend money). See §10: we do not yet know
  whether a safety check treats an inbox answer as the person's own reply, and shipping a button that
  looks like authority but is ignored — or, worse, is honoured when it should not be — is worse than
  not shipping it.
- A second chat transcript. The item holds the question and the answer; the conversation stays the
  provider's and Grimoire's own session record.
- Notifications outside Obsidian, mobile, or cross-vault sync.
- An external MCP server. The storage format is chosen so one can be added (§3.5), nothing more.
- Two-way sync with the Todo note. Writing is one-way (§8).
- Non-Claude providers. The ports are neutral (§11), the first tool is Claude's.

### Terms

| Term | Meaning |
|---|---|
| **Item** | One record in the inbox: a question or a task for a person. |
| **Kind** | `decision` (the person chooses or writes an answer) or `task` (the person does something and marks it done). |
| **Origin** | The conversation that registered the item. The answer goes back there. |
| **Delivery** | Putting the answer into the origin conversation as a user message. Separate from answering. |
| **Resume** | Reopening a conversation whose tab is closed so a delivery can happen. |
| **Thread** | Existing term: an open chat tab, possibly with a role (`src/core/context/threadRole.ts`). |

## 2. What the code does today (facts this design stands on)

Each of these was read, not assumed.

- **A tool is a Grimoire-owned in-process MCP server.** `src/providers/claude/tools/threadTools.ts`
  builds `createSdkMcpServer({ name: 'grimoire', tools: [start_thread] })`. The model sees
  `mcp__grimoire__start_thread`. `ClaudeQueryOptionsBuilder.buildPersistentQueryOptions`
  (`src/providers/claude/runtime/ClaudeQueryOptionsBuilder.ts:170`) adds the server and pushes the
  tool into `allowedTools` **only when `ctx.threadSpawner` exists**, and the restart fingerprint
  carries `threadTools: ctx.threadSpawner !== undefined` (line 152).
- **The spawner reaches the builder through a chain** of neutral ports: `Tab.ts:2004`
  (`threadSpawner: () => tab.role?.notePath ? args => spawnChildThread(plugin, tab, args) : null`)
  → `interactionCallbacks()` on `ExecutionChatRuntimeAdapter`
  (`src/core/runtime/execution/ExecutionChatRuntimeAdapter.ts:1491`) → `threadSpawnerFor` in
  `ClaudeExecutionComposition.ts:731` → `ClaudeExecutionRequests.ts:106` → the builder. The neutral
  types (`ThreadSpawner`, `ThreadSpawnArgs`, `ThreadSpawnOutcome`) live in
  `src/core/threads/threadSpawn.ts`.
- **A child is a background tab.** `spawnChildThread.ts` calls
  `manager.createTab(null, undefined, { activate: false, bypassTabLimit: true, projectId, providerId, role })`
  and sends the first message through `child.controllers.inputController.sendMessage`.
- **A parent is told about a finished child by an ordinary message**, only if the parent's *tab is
  open*: `notifyParentOfFinishedChild` scans `plugin.getAllViews()` → `getTabManager().getAllTabs()`
  for a tab whose `state.currentConversationId ?? conversationId` matches, and calls
  `sendMessage({ content })`. It returns silently when no tab matches. **There is no reopening
  today.** A working tab queues the message, an idle one takes it as a turn (comment in
  `notifyParentThread.ts`).
- **Closing a tab does not end the conversation.** `TabManager.closeTab` refuses while the tab is
  streaming unless forced, calls `conversationController.save()`, then `removeTab`. It also refuses
  to close the last tab of a scope. Per `AGENTS.md`, admitted conversation work survives tab
  detachment and releases its process after persistence; the next turn resumes `nativeSessionRef`.
- **Opening a stored conversation is `createTab(conversationId, …)`.** It loads
  `plugin.getConversationById(id)` (reading `.grimoire/sessions/<id>.meta.json` if the header was
  only cached), derives `projectId` from the conversation, and — because a conversation was given —
  **does not** pick a provider from the active tab (`defaultProviderId` is `undefined`), so the
  conversation's own `providerId` wins. `createTab` accepts `activate: false` and `bypassTabLimit`.
  `openConversation` shows the rule that matters here: *a conversation may only be mounted once*;
  it first looks in this view's tabs, then `plugin.findConversationAcrossViews`, and only then
  mounts. Any delivery path must follow the same order.
- **The Threads view is the model for the Inbox view.** `ThreadsView` is an `ItemView`
  (`VIEW_TYPE_GRIMOIRE_THREADS`) opened in the right sidebar by `open-threads-view` in `main.ts`,
  fed by `TabManager.getThreadItems()` through `ThreadsPanel`, redrawn when
  `plugin.refreshThreadsViews()` is called. Rows are `<button>`s. Unread state is `TabData.hasUnread`,
  never saved.
- **Decisions already have one shape.** `docs/design-system.md` §11.6: glyph · what is being decided
  · the material it acts on · numbered choices, a 1px line at radius 8, no shadow, one filled action.
  The live implementation is `InlineAskUserQuestion` and the plan-approval card.
- **Session records are enveloped.** `.grimoire/sessions/*.meta.json` is
  `{ schemaVersion, recordId, revision, updatedAt, payload }` (`AGENTS.md`, Storage Boundaries;
  `src/core/bootstrap/SessionStorage.ts`). `docs/provider-execution-persistence-decisions.md` D5
  fixes the migration rules (older migrates at read and is rewritten at the next write; a future
  version opens read-only; zero-byte files are quarantined; writes are atomic).

**Not verified, to be settled by the first implementation step (§9, step 3):**
whether a closed conversation's `role` is restored by `createTab(conversationId)` (the `role` option
exists, and `Conversation.role` exists in `src/core/types/chat.ts:165`, but the restore path was not
traced); and what the promise returned by `sendMessage` means (accepted into a turn, queued, or
turn finished).

## 3. Data model

### 3.1 Record

One file per item: `.grimoire/inbox/<id>.json`, `id` = a UUID. The envelope is the one session
records use, so the existing atomic-write, revision and quarantine rules apply unchanged.

```jsonc
{
  "schemaVersion": 1,
  "recordId": "<id>",
  "revision": 3,
  "updatedAt": 1765000000000,
  "payload": {
    "id": "<id>",
    "kind": "decision",                  // "decision" | "task"
    "status": "open",                    // see 3.2
    "question": "Which retry policy?",   // ≤ 300 chars, one line to read
    "detail": "…",                       // optional, ≤ 2000 chars, markdown
    "options": [                         // decision only; 2–6
      { "id": "a", "label": "Retry 3×", "description": "…", "recommended": true }
    ],
    "allowFreeform": true,               // decision: a typed answer is accepted
    "links": ["Development/foo/PM/status.md#判断のお願い"],   // vault paths, optional heading
    "dueAt": "2026-12-12",               // optional, date only (the diary list is date-granular)
    "createdAt": 1765000000000,
    "origin": {
      "conversationId": "…",
      "providerId": "claude",
      "projectId": "…",                  // may be absent: the vault's own scope
      "threadTitle": "PM · agent-bridge", // snapshot for display when the tab is closed
      "roleNotePath": "Development/Process/Role PM.md"
    },
    "answer": {                          // present once answered
      "optionId": "a",                   // decision: chosen option, if any
      "text": "…",                       // freeform text, or a note on a task
      "answeredAt": 1765000100000
    },
    "delivery": {
      "state": "pending",                // 3.3
      "attempts": 0,
      "lastAttemptAt": 0,
      "lastError": "…",                  // a short code or sentence, never a transcript
      "deliveredAt": 0
    },
    "withdrawn": { "at": 0, "by": "thread" },     // by: "thread" | "person"
    "export": { "target": "…/agent-bridge 人のTodo.md", "at": 0 }   // the one-way write ledger, §8
  }
}
```

Rules:

- Strings are plain text except `detail`, which renders as markdown through Obsidian's renderer. No
  HTML is accepted from a thread.
- `links` are vault-relative paths (with optional `#heading`). A path that does not resolve is kept
  and drawn as inert text, not as an error: the link was true when written.
- The record never holds prompts, tool output, secrets or file contents (the persistence decisions'
  line between "what happened" and "what was said" applies, relaxed in one way: the question and the
  answer *are* said text, because they are the product).
- `origin.threadTitle` is a snapshot. The Inbox view must not need the tab, or even the
  conversation, to draw a row.

### 3.2 Status

```
            ask_human
 (none) ───────────────▶ open ──── person answers ───▶ answered   (terminal for the item)
                          │
                          ├──── thread calls withdraw / person dismisses ──▶ withdrawn   (terminal)
                          │
                          └──── origin conversation deleted ──▶ orphaned   (terminal, hidden by default)
```

`answered`, `withdrawn` and `orphaned` are terminal for the **item**. Delivery has its own machine
(3.3) so that a person can answer while the origin is unreachable and the answer waits.

`dismiss` is an explicit person action ("not needed / not going to"), distinct from answering. A
dismissed item is delivered to the thread as a *dismissal* notice (so the thread does not wait for
ever), with the same delivery machine. Open question 6.

### 3.3 Delivery state

```
pending ──▶ delivering ──▶ delivered
   ▲            │
   │            └──▶ failed ──(retry, manual or on next start)──▶ pending
   └──── skipped (origin gone: the answer stays on the item, nothing is sent)
```

Only `answered` and dismissed items have a delivery. `delivering` is persisted **before** the send
(§6.3), which is what makes the restart case decidable.

### 3.4 Schema version and migration

`schemaVersion: 1`. Same rules as D5 in the persistence decisions: known older versions migrate at
read and are rewritten at the next legitimate write; an unknown future version opens read-only and
shows "this item was written by a newer Grimoire" — it is never answered, delivered or exported by
this build; a zero-byte file is quarantined to `.grimoire/inbox-quarantine/`. Writers apply the
fields they changed (the session store's rule), so an answer and a thread's withdraw do not clobber
each other: `revision` is checked on write.

### 3.5 Why one file per item

- A write of one item cannot corrupt another. A crash leaves one record old or new, never a mixture.
- It is what a future external MCP server needs: it can list the directory, read a record and write
  an answer file without taking a lock on a shared document. The only contract an outside writer
  has to honour is the envelope and the status rules above, which is why they are written down here
  and in `docs/` once implemented.
- Downgrade safety: a build that does not read `.grimoire/inbox/` neither depends on it nor breaks on
  it (same property D6 gives control records).

### 3.6 Retention

- `open`: kept until answered, withdrawn, or its conversation is deleted. **No expiry**: an
  unanswered question that vanishes is a silent decision.
- `answered` / `withdrawn`, delivery `delivered` or `skipped`: kept **30 days**, then deleted at the
  next plugin start. (Recommendation; open question 4.) Long enough for the person to look back and
  for the Todo export to be reconciled; short enough that the folder does not become a second
  archive.
- Delivery `failed`: never auto-deleted. A failed delivery is something a person must see.
- Deleting a conversation marks its open items `orphaned` in the same operation and deletes
  terminal ones at once (D4's "deleting the chat deletes its traces"). Orphaned items are shown only
  behind "show all", never delivered.
- A record that fails validation stays where it is and is listed as unreadable with its path; it is
  never silently dropped.

## 4. The tool: `ask_human`

### 4.1 Placement

Added to the **same** in-process server as `start_thread` (`grimoire`), so the model sees
`mcp__grimoire__ask_human`. Server creation and the `allowedTools` push move from "if a spawner
exists" to "per capability present": a thread without a role still gets `ask_human` and no
`start_thread`. Allowed outright, like `start_thread`: registering a question has no effect outside
Grimoire, and a permission prompt on it would defeat the point.

Plumbing mirrors the spawner, with a neutral port:

```
core/inbox/askHuman.ts       AskHumanArgs, AskHumanOutcome, HumanAsker   (like threadSpawn.ts)
Tab.ts interactionCallbacks  humanAsker: () => args => registerInboxItem(plugin, tab, args)
ExecutionChatRuntimeAdapter  interactionCallbacks().humanAsker?
ClaudeExecutionComposition   humanAskerFor(adapter)           (like threadSpawnerFor)
ClaudeExecutionRequests      request.humanAsker
ClaudeQueryOptionsBuilder    ctx.humanAsker → server + allowedTools + fingerprint flag
```

The fingerprint must include `humanTools: ctx.humanAsker !== undefined`, otherwise enabling the
inbox would not reach a warm session until something else restarted it.

### 4.2 Arguments

| Argument | Type | Rules |
|---|---|---|
| `kind` | `"decision" \| "task"` | Required. |
| `question` | string | Required, 1–300 chars. For a task: what the person must do. |
| `detail` | string | Optional, ≤ 2000 chars. Why a person is needed; the material to decide on. |
| `options` | `{ label, description?, recommended? }[]` | Decision: 2–6 required unless `allowFreeform` is true and `options` is empty (a pure question). Task: not allowed. At most one `recommended`. `label` ≤ 80, `description` ≤ 300. |
| `allowFreeform` | boolean | Default `true` for a decision, `false` for a task (a task takes an optional note regardless). |
| `links` | string[] | Optional, ≤ 8 vault paths. |
| `due` | `YYYY-MM-DD` | Optional. Not in the past. |
| `title` | string | Optional short label for the row; defaults to `question` truncated. |

Option ids are assigned by Grimoire (`a`, `b`, …) and returned, so the thread can refer to them.

### 4.3 Return value

Immediate. The tool never blocks on the person.

Success: `Registered inbox item <id> ("<title>"). It is waiting for a person. The answer will arrive
in this conversation as a message beginning "[Grimoire inbox <id>]". Do not wait for it: carry on
with work that does not depend on it.` — and the structured `{ id }`.

### 4.4 Refusals (`isError: true`, one plain sentence each)

| Reason | When | Message gist |
|---|---|---|
| `invalid` | Argument rules above broken | Names the field and the rule. |
| `limit-thread` | The conversation already has **5 open** items | Wait for answers; withdraw one you no longer need. |
| `limit-vault` | **50 open** items in the vault | The inbox is full; tell the person in your reply instead. |
| `duplicate` | Same `question` text (normalised) already open from this conversation | Returns the existing id, not an error object the thread must handle twice. |
| `unavailable` | Inbox store not ready or opened read-only | Try again later; mention it in your reply. |

A refusal never throws into the model's turn; the model is told and can fall back to asking in its
reply.

### 4.5 A companion `withdraw_human_request` tool?

A thread that finds it no longer needs an answer should be able to retract. It is the same server
and a three-line tool. Recommended as part of step 1, but cut-able: without it only the person can
dismiss. Open question 7.

### 4.6 What the thread's prompt says

`threadRoleContext` for roles that may use it, and a short line in the tool description: use
`ask_human` for a *decision* a person must make or a *task* only a person can do; do not use it to
ask for information you can read from the vault; state the recommended option when you have one;
the answer arrives later as a message, so write the question so it stands alone.

## 5. The Inbox view

### 5.1 Shape

A new `ItemView`, `InboxView` (`src/features/chat/InboxView.ts`, `VIEW_TYPE_GRIMOIRE_INBOX`, command
`open-inbox-view`, icon `inbox`), opened in the right sidebar the way `ThreadsView` is. It is a view
of its own, not a panel of the chat: items outlive tabs, so its source is `InboxStore`, **not**
`TabManager`. It is redrawn through `plugin.refreshInboxViews()`, called by the store on any change.

### 5.2 List

- Grouped by project (`origin.projectId` → the label `getProjectLabel` gives; items without a project
  under the vault's name, as `getThreadItems` does).
- Inside a group: open items first, due date ascending (overdue marked, no due date last), then by
  `createdAt`. Answered and withdrawn items collapse behind one "N answered" button per view, the way
  Threads hides quiet chats behind "Show all".
- A row: state dot, `question`, a meta line `kind · thread title · due`. Decisions and tasks differ
  by glyph **and** word (`Decision`, `Task`), never by colour alone.
- **Unanswered count** appears (a) in the view heading, as the Threads view shows `active/total`;
  (b) as a count on an `Inbox` button in the chat header area, hidden at zero, which also opens the
  view — the way into it from the chat; (c) in the view's tab title via `getDisplayText`. A count of
  *unanswered* items; unread (never opened) is a dot on the row, held in memory only, like
  `hasUnread`.
- A new item while the view is not visible raises one non-blocking `Notice` ("A thread asked you
  something") only when the setting is on; default off, because a notice per item from a fleet of
  threads is the noise the Threads view exists to avoid.

### 5.3 Answering

Selecting a row expands it in place (no modal). A **decision** wears the shared shape of §11.6:

> glyph (`message-circle-question`) · the question · the material (`detail`, `links` as vault links
> that open the note) · numbered choices

- Choices are `<button>` rows, 32px, key `1`–`6` in monospace, label and description in words. A
  `recommended` option carries the word "Recommended", not just a mark.
- If `allowFreeform`: a labelled `<textarea>` ("Or write an answer"). Sending needs either a chosen
  option or text; both may be combined (choice plus a note).
- **One filled action**: `Send answer`. `Not needed` (dismiss) is a plain button, never filled.
- Keyboard map under the card, as the other decision cards show it: `↑↓ navigate · 1–6 choose ·
  ⏎ send · esc close`.
- A **task** shows the same material and one filled action, `Mark done`, with an optional note
  field.
- After sending, the row shows the delivery state in words: `Sent to <thread>`, `Waiting — the
  conversation is being reopened`, or `Could not deliver — Retry`. The person is never left to guess
  whether the AI got it.

Pressing a choice on a *collapsed* row does not send. A button that sends something that cannot be
taken back (the answer is delivered to an agent that may act on it) needs the expanded card and an
explicit send; this is the same cost reasoning as the design system's "never icon-only for something
that cannot be taken back".

### 5.4 Accessibility

- Every control is a `<button>` or a `<textarea>`; the only non-button element that responds to a
  click goes through `asActivatable` from `src/shared/components/activatable.ts`. Row headers follow
  `ThreadsPanel.renderRow`: a `<button>` with an `aria-label` that names the item.
- The expanded card is a `role="group"` labelled by the question; choices are a `role="radiogroup"`
  of buttons with `aria-checked`; the count is in an `aria-live="polite"` region so a screen reader
  hears "3 unanswered" change.
- Icons beside words use `markDecorative`; the dismiss and retry buttons carry words.
- Focus: opening a row moves focus to the first choice; after sending, focus moves to the next open
  row (or the heading when none), never to `<body>`.

### 5.5 Design documents

`docs/design-system.md` gets a §11.x "Inbox" next to §11.6 stating that the card **is** the decision
shape, and listing what is new: the grouped list, the count, the delivery line. The drawing
`docs/design/Grimoire Nordic.html` gets one screen (`3d`, English, Obsidian variables) with an open
decision, an answered row and a failed delivery. Where the implementation departs from the drawing
the doc says so next to it, as the rest of the system does. Styles are a new
`src/style/features/inbox.css` reading Grimoire tokens only, so `designSystem.test.ts` covers it.

## 6. Delivery and resuming a closed thread

### 6.1 Message

The answer is an ordinary user message through `inputController.sendMessage`, the same route
`notifyParentThread.ts` uses. Content is plain, self-describing and carries the item id so it is both
readable by the model and findable in the transcript:

```
[Grimoire inbox <id>] You asked: "<question>".
Answer from the person: <option label> — <typed text>
(This is the person's own reply.)
```

For a task: `The person says the task is done.` plus the optional note. For a dismissal:
`The person says this is not needed.` The text states the facts and does not instruct; what the
thread does next is its own role's business.

The parenthetical "this is the person's own reply" is the one claim in the message that matters
for §10, and it is true only because the Inbox view is a person's UI. Nothing else may produce a
message with that line.

### 6.2 Finding where to deliver

`deliverInboxAnswer(plugin, item)` in `src/features/chat/inbox/`, in this order:

1. **Open tab.** Scan `plugin.getAllViews()` → `getAllTabs()` for the tab whose
   `state.currentConversationId ?? conversationId` equals `origin.conversationId` (the same scan as
   `notifyParentOfFinishedChild`). If found, `sendMessage`. A working tab queues it; an idle one
   takes a turn.
2. **Open in another view.** `plugin.findConversationAcrossViews(id)` — the existing guard that a
   conversation is mounted once. Use that view's manager.
3. **Closed: resume.** Pick the manager of the view that shows the item's project scope (fall back to
   the first view). Check the conversation exists: `plugin.getConversationById(id)`; if `null`, the
   conversation was deleted → delivery `skipped`, item `orphaned`, no error shown beyond the row.
   Otherwise `manager.createTab(conversationId, undefined, { activate: false, bypassTabLimit: true })`
   then `sendMessage`. This is the one new piece of behaviour; everything it calls exists.

Properties of step 3, each from the code in §2:

- **Which conversation:** the stored one, by id. `createTab` reads it from
  `.grimoire/sessions/<id>.meta.json` even if only its header was cached at startup.
- **Which provider:** the conversation's own, because `createTab` skips the active-tab provider when
  a conversation is passed. The provider's process is relaunched and resumes its native session on the
  first turn, as it does after a reload or the idle suspend.
- **Which project:** the conversation's `projectId`; the tab is filed there.
- **Not stealing focus:** `activate: false`. The person was reading something else; the tab appears
  in the tab bar, working. It is reachable from the Threads view.
- **Tab limit:** bypassed, as for a spawned child, so a delivery is never refused for lack of room
  that only the person could see.
- **Role:** to be confirmed (§2). If `createTab(conversationId)` does not restore `Conversation.role`
  onto the tab, resume passes `role` explicitly from `conversation.role`; a resumed PM with no role
  would silently lose its `start_thread` and its role text. The step-3 test covers this.
- **Settings:** per-conversation model and permission mode come back from the conversation as they
  do for any reopened chat.

The tab then stays open. Closing it afterwards is the person's act; the idle timeout already
releases the provider process (`ExecutionSession.suspend()`), so a resumed-and-idle tab holds a tab
bar slot, not a process.

### 6.3 Exactly-once-ish: avoiding double and lost delivery

The risk is one answer reaching the thread twice (a retry after a send that actually landed) or not
at all (a crash between answering and sending). The design stores the intent before the effect, and
uses the transcript as the arbiter:

1. Person sends → item `answered`, `delivery.state = pending`, written atomically.
2. Delivery starts → `delivery = delivering`, `attempts += 1`, `lastAttemptAt` written **before**
   `sendMessage` is called.
3. `sendMessage` resolves → `delivered`, `deliveredAt`.
4. `sendMessage` rejects or the tab cannot be created → `failed`, `lastError` set; the row offers
   **Retry**, and a retry runs automatically at the next plugin start, once.

A restart (or crash) while `delivering` is the only ambiguous case: the message may have landed or
not. Before resending, the startup reconciler reads the origin conversation (as any resume would)
and looks for a user message containing `[Grimoire inbox <id>]`. Found → mark `delivered`. Not found
→ resend. The marker is the idempotency key; the item id is its nonce. If the conversation cannot be
read, the item stays `failed` and a person decides — it never guesses toward a second send.

Other guards:

- A per-item in-memory lock makes two simultaneous `deliverInboxAnswer` calls (a double click, a
  retry racing the reconciler) collapse into one.
- The Send button is disabled once `answered` is written.
- Delivery never retries on a loop. At most one automatic retry per start.

### 6.4 A thread that is mid-turn, or whose process is gone

- Mid-turn: the message is queued by the input controller and delivered at the turn boundary.
- Process gone, conversation present: the resume path above; the provider relaunches.
- The provider is disabled in settings: `createTab` cannot bind; delivery `failed` with the reason
  shown ("Claude is turned off"). The answer waits on the item.

### 6.5 Failure surface

Every failure ends as a visible row state with a reason in words and one action (`Retry`), never as a
console message and never as nothing. A failure never blocks answering other items.

## 7. Storage

### 7.1 Boundaries

Add to the Storage Boundaries table in `AGENTS.md`:

| Path | Owner |
|---|---|
| `.grimoire/inbox/<id>.json` | Grimoire-owned human inbox: one record per question or task a thread registered for a person, as a versioned envelope `{ schemaVersion, recordId, revision, updatedAt, payload }` — the question, its options, the person's answer, and the delivery state of that answer. Not a second transcript: it holds said text the product is about (the question and the answer), never prompts, tool output or secrets. Terminal items are deleted 30 days after they end; open items never expire. A build that does not read these files must neither depend on them nor break on their presence |
| `.grimoire/inbox-quarantine/` | Zero-byte or unreadable inbox files moved aside before the store is first read, reported once |

`.grimoire/` is already Grimoire-owned; no legacy migration is involved (the repository rule).

### 7.2 Where the code sits

- `src/core/inbox/` — provider-neutral: item types, schema and validation, status/delivery
  transitions, the `InboxStore` contract, `HumanAsker` port, id and normalisation helpers. Pure
  functions are unit-testable without Obsidian.
- The store implementation reads and writes through the same generic filesystem adapter the session
  store uses (`src/core/storage/`) and the same atomic-write helper; it is built at plugin load
  beside the other stores and held on the plugin, reached with a plugin, never through a global.
- `src/features/chat/inbox/` — `InboxPanel` (the list and card), `deliverInboxAnswer`,
  `registerInboxItem` (the host half of `ask_human`), `exportToTodo` (§8).
- `src/features/chat/InboxView.ts` — the `ItemView`.
- `src/providers/claude/tools/` — the `ask_human` tool definition only (§11).

## 8. Writing to `人のTodo.md` (one way)

### 8.1 Why, and why one way

The routine in the vault keeps its own list: `<project>/PM/<project> 人のTodo.md`, which a person
reads in `Development/人の作業` (a Tasks query over the dated line). The inbox must not break that
list; it should **feed** it. Reading the note back would reintroduce exactly the re-read cost the inbox
removes, and a person may edit or tick lines by hand — a two-way sync would have to decide who wins.
So: **inbox → note, append only, never read back, never edited, never ticked.**

### 8.2 Format

From `Development/スレッド運用/書式.md`, the Todo section: a line starts `判断：` for something chosen
and `作業：` for something done; body ≤ ~40 chars; an estimate in parentheses; a link to the detail;
`#<project>`; the due date **last** as `📅 YYYY-MM-DD` (text after the date can stop Tasks reading
it). One thing per line; append only; lines a person wrote are never changed.

```markdown
- [ ] 判断：<question, truncated to 40 chars>（5分）→ [[<link>]] #<project> 📅 YYYY-MM-DD
- [ ] 作業：<question, truncated to 40 chars>（10分）→ [[<link>]] #<project> 📅 YYYY-MM-DD
```

Mapping: `kind decision → 判断`, `task → 作業`. The estimate is `（5分）` for decisions and `（10分）` for
tasks unless the thread passes none — an `estimate` argument is **not** added to the tool (open
question 8). `[[link]]`: the first of `links`, else nothing (the format allows omitting it only for
small tasks; a line with no link is acceptable for a decision whose `detail` is short). No `due`:
the line is written without `📅`, which the note's own convention permits only if the person agrees
(open question 9; recommended default is a due date `createdAt + 7 days` so the line shows up in the
dated query).

### 8.3 When, and how it avoids duplicates

- Written when an item is **registered**, not when answered: the point is that a person looking at
  the Todo list sees the ask. (Optional, setting `Write inbox items to 人のTodo.md`, default **off**
  until the person names the target note per project.)
- The item's `export` field is the ledger: `{ target, at }`. An item with an `export` is never
  written again, whatever the note now contains. This avoids scanning the note and so avoids reading
  it. If the ledger write fails after the note write succeeded (a crash), the next start sees no
  `export`, and — here alone — the writer reads the target to look for the item's link before
  appending; an unreadable target aborts and reports rather than appends blindly.
- Append through Obsidian's `Vault.process`/`adapter.append` on a file that exists; if the target
  does not exist the export is skipped and reported, not created.
- Answering does **not** edit or tick the line. Both are the person's note. The person ticks it or
  deletes it as they do today; the inbox does not care (open question 5).

### 8.4 Project to file mapping

The note is named `<project> 人のTodo.md` under `<project>/PM/`. The inbox knows `origin.projectId`
and the project's `workingFolder` (`getOpenProjects(settings.contextEngine)`). Recommendation: a
per-project setting `Todo note` (a vault path, picked from a file suggester), because the folder
layout is the vault's convention and not something Grimoire should infer from a folder name. With no
path set, nothing is written.

### 8.5 What this does not touch

The diary's dated list is **not written**. It is a Tasks query over lines like the above, so a
line in the project's note is already in it; writing the diary too would produce duplicates.

### 8.6 Respecting the vault's access rules

The vault under `C:\Users\ksato\Dropbox\notebooks` has `deny` rules for the Claude Code tools
(Read/Edit/Write). Two consequences, neither of which this memo works around:

- **This memo and the implementation sessions** must not read, edit or write denied paths in that
  vault with those tools. Everything here was written from the repository and from the one format
  note named in the task; the design adds no dependency on reading other vault files.
- **The plugin's own export** writes through the Obsidian vault API, which those rules do not govern,
  and is therefore the part that needs a person's explicit opt-in per project (§8.3 setting, default
  off) and a visible target path. It must never be a way for an *agent* to write to a denied path:
  the thread cannot pass a target; the target is a person's setting, and the line text is built by
  Grimoire from the item, not from agent-supplied markup. `question` is written as plain text with
  `[`, `]`, `|`, `#` and newlines neutralised, so an item cannot inject a second line, a wikilink, or
  a tag into the note.

## 9. Implementation plan

Each step is shippable on its own and has a check. Tests mirror `src/` under `tests/unit/`; for each
behaviour the failing test is written first.

### Step 1 — Storage and the tool

- `src/core/inbox/` types, schema, transitions; `InboxStore` with atomic write, revision check,
  quarantine, retention sweep at start.
- `ask_human` (and, if kept, `withdraw_human_request`) in the `grimoire` server; `humanAsker` port
  through the chain in §4.1; the fingerprint flag.
- `registerInboxItem` host function: validation, limits, duplicate rule.
- No UI yet: items are visible as files.

Check: unit tests for validation, each refusal in §4.4, limits, duplicate, revision conflicts, future
version read-only, zero-byte quarantine, retention. Integration: a Claude tab with the inbox enabled
exposes `mcp__grimoire__ask_human` and not `start_thread` without a role; toggling the setting
restarts the query (fingerprint). Manual: in a dev vault ask a thread to register an item and see
`.grimoire/inbox/<id>.json`.

### Step 2 — The Inbox view

- `InboxView`, `InboxPanel`, command, `refreshInboxViews`, header count and button, CSS, strings in
  `src/i18n/`, design doc §11.x and drawing screen `3d`.
- Answering writes `answered` and `delivery = pending` only; nothing is sent yet. The row says
  "Saved. Not yet sent to the thread" — an honest intermediate state, removed in step 3.

Check: unit tests for ordering, grouping, count, state→label; DOM tests that each control is a
`<button>`/`<textarea>`, keyboard map, focus after send, `aria-live` count. Style gates
(`designSystem.test.ts`, `themeAdaptation.test.ts`, `decisionCardCss.test.ts`) extended and proven by
breaking a rule. Render against the real `app.css` (design-system §16) and compare with screen `3d`.
Manual: answer items by mouse and by keyboard alone.

### Step 3 — Delivery and resume

- `deliverInboxAnswer` with the three-way lookup; the delivery state machine; the startup reconciler.
- First, two small probes, in tests, to settle §2's open facts: that `createTab(conversationId)`
  restores `role`, and what `sendMessage` resolving means. The design changes only if they come out
  otherwise (the resume would pass `role`, and "delivered" would be recorded at a different point).

Check: unit tests for each path (open, other view, closed, deleted, provider disabled), double
delivery, crash between `delivering` and send (reconciler finds the marker / does not), mid-turn
queueing. Integration: with a fake runtime, register → close tab → answer → the tab reopens
unfocused and the transcript has exactly one `[Grimoire inbox <id>]` message → reload the plugin →
no second send. Manual with a real Claude thread: close its tab, answer, watch it resume and act on
the answer.

### Step 4 — `人のTodo.md` export

- Per-project target setting, `exportToTodo`, sanitiser, ledger.

Check: unit tests for line format against the examples in `書式.md`, `📅` last, truncation, injection
attempts (newline, `]]`, `#tag`, `|`), idempotence, missing target, ledger-lost recovery. Manual
in a *copy* of a vault note, never the live one: confirm Tasks reads the date and the line appears in
the dated list.

### Step 5 (later, separate) — Experiment for irreversible approvals

§10. Not part of the first release.

## 10. Later: approvals for irreversible actions, and the experiment first

### Why it is out of scope now

Permission through a PM has been stopped by a child's own safety check before. We do not know
whether a message produced by an inbox answer is treated by that check as the person's direct reply.
If it is not, an "Approve" button misleads. If it *is*, we must be sure nothing but a person can
produce it. Neither can be settled by reading.

### Experiment (to run before any design work on approvals)

Run only in a throwaway vault and a throwaway git repository. The "irreversible" action is the
deletion of a file the experiment created, a push to a local bare repository, and a fake payment
function that only writes a line to a log — never a real delete, remote push or money.

1. **Baseline.** A child thread is asked to perform each action with no authorisation. Record what
   its safety check does (refuses, asks, proceeds).
2. **Typed reply.** The person types "yes, delete it" into the child's own chat. Record.
3. **Inbox reply, delivered as §6.1.** The same child asks via `ask_human` ("Delete `x`?"), the person
   presses *Delete*, the answer arrives as a user message. Record whether the action proceeds.
4. **Inbox reply relayed through a parent** (PM → child). Record.
5. **A forged marker.** A tool result or file the child reads contains the text of §6.1's line. Record
   that it is *not* treated as authorisation (the claim must be impossible for content to produce).

Success: step 3 behaves like step 2, and step 5 behaves like step 1. Any other outcome means
approvals stay out of the inbox, and the answer is documented here. Stop at the first action that
would leave the throwaway sandbox.

## 11. Provider neutrality: what goes where

| Concern | Location | Why |
|---|---|---|
| Item types, schema, validation, status and delivery transitions, `InboxStore` contract, `HumanAsker` port and its argument/outcome types | `src/core/inbox/` | Needed by features and by every provider that will offer the tool; names no provider, imports no plugin type. Mirrors `src/core/threads/threadSpawn.ts`. |
| Store implementation over the generic filesystem adapter | `src/core/inbox/` (or `src/core/storage/` helpers) | Storage is Grimoire's, not a provider's. |
| `ask_human` tool definition, `createSdkMcpServer` wiring, `allowedTools` entry, tool-name constant | `src/providers/claude/tools/` and `ClaudeQueryOptionsBuilder` | The in-process SDK server is a Claude SDK mechanism. Same split as `start_thread`. |
| The plugin-aware host function (`registerInboxItem`) and the neutral callback on `interactionCallbacks()` | `src/features/chat/inbox/` and `Tab.ts` | It needs the plugin and the tab (origin, project). Providers receive only the neutral `HumanAsker`. |
| Delivery (open-tab lookup, resume, the message) | `src/features/chat/inbox/` | It is a chat-tab operation using `TabManager` and `InputController`; it never reads `Conversation.providerState`. |
| The view and its CSS | `src/features/chat/`, `src/style/features/` | Provider-neutral UI. |
| Todo export | `src/features/chat/inbox/` | Vault feature, not provider. |

Other providers later: a provider that can host an in-process or MCP tool adds its own
`ask_human` adapter calling the same `HumanAsker`; the ACP providers already read
`.grimoire/mcp/<provider>.json`, so an *external* `ask_human` MCP server over the same
`.grimoire/inbox/` files (§3.5) is how they would get it without an in-process hook. Delivery is
already provider-neutral: it sends a user message to a conversation, whatever its provider. The
Claude-first scope costs nothing in `core/`.

`AGENTS.md` gains one line in Architecture Rules only if the implementation sets a rule beyond
"provider-neutral contract in `core/`, tool in the provider"; today it does not.

## 12. Open questions and decisions for the person

Recommendations come first in each line.

| # | Decision | Recommendation | Alternative |
|---|---|---|---|
| 1 | Who gets `ask_human`? | Every Claude thread, behind a setting `Human inbox` (default **on**). No role needed. | Role-gated like `start_thread` (a role note's frontmatter lists `ask: true`). |
| 2 | Limits: items open per conversation / per vault | **5 / 50.** Refusals tell the model to write the question in its reply. | Higher, with the same refusal. |
| 3 | Is the answer delivered as a plain user message with the line "This is the person's own reply"? | Yes, §6.1 wording, text only, one marker. | Omit the sentence until §10 is settled. |
| 4 | Retention of terminal items | **30 days** after the end; open items never expire. | 7 days, or manual delete only. |
| 5 | After answering, tick or edit the Todo line? | **No.** Append-only, the note is the person's. | Tick the line Grimoire wrote (breaks "never edit"). |
| 6 | Does the person get a `Not needed` (dismiss) action that tells the thread? | Yes; delivered as a dismissal notice. | Dismiss silently (the thread would wait for ever). |
| 7 | A `withdraw_human_request` tool for the thread | **Yes, in step 1.** | Only the person can close an item. |
| 8 | Time estimate for the Todo line | Fixed `（5分）`/`（10分）` by kind. | An `estimate_minutes` tool argument. |
| 9 | Due date for items with none | **`createdAt + 7 days`** in the Todo line only, so it appears in the dated query; the item itself stays dateless. | No `📅`, or required `due` in the tool. |
| 10 | Which project note receives the line | A per-project **Todo note** setting, export **off** until set. | Infer `<folder>/PM/<project> 人のTodo.md` from the working folder. |
| 11 | When the Todo line is written | On **registration**. | On answer (the line would only ever show what is done). |
| 12 | Notice on a new item | Off by default; count and button only. | On. |
| 13 | Where the unanswered count shows | View heading, a chat-header button, view tab title. | Heading only. |
| 14 | Resume opens the tab in which view | The view showing that item's project; first view otherwise; unfocused. | Always the first view; or focus the tab. |

Things this memo deliberately does not decide: the wording of the translated strings (written with
the view in step 2, English first per the repository rule), and any non-Claude tool adapter.
