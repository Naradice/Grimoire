# Human Inbox — Design Memo

Status: proposal, 2026-12-06. No code yet. This memo describes a feature that does not exist; every
statement about *current* code was read from the tree at commit `0b39c871` and names its file.

> **日本語の要約**
> AI が「人の回答が必要なこと」を登録し、人が Grimoire の受信箱ビューで選択肢を押すか文章で答え、
> 回答が登録したスレッドへ通常のユーザーメッセージとして届く仕組みの設計メモ。AI 側は内蔵ツール
> `ask_human`（登録してすぐ返る。待たない）、人側は Threads ビューと同じ流儀の右サイドバーの
> 受信箱ビュー。保存は `.grimoire/inbox/<id>.json`（1 件 1 ファイル）。スレッドのタブが閉じていても
> 会話を自動で再開して届ける。**受信箱ができたら、人のTodoをノートに書かせること自体をやめる**
> （2026-12-06 の決定。ノートへの書き出しは作らない。§8）。戻せない操作（削除・push・お金）の承認は
> 最初のスコープに入れず、実験計画だけ §10 に置く。決定済みの点と残りは §12。
>
> 追記（2026-12-07）：PM は Developer への回答を**押し込みでは受け取らず**、読み取りツール
> `inbox_status`（前回からの差分だけ）で必要なときに確認する（§4.5b）。回答のたびに PM が起きる
> コストを避けるため。見逃しが多ければ、まとめて 1 通送る方式を後から足す。
>
> 改訂（2026-12-06）：人の回答を反映した。上限は 1 スレッド 10 件、回答メッセージは「ユーザーの
> 回答/選択」と明記、`人のTodo.md` への書き出しは廃止、一覧はプロジェクトごとのスイムレーン、
> 再開は `plugin.activateView()` の規則に従う。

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
4. the inbox **replaces** the Todo notes: once it works, threads stop writing `人のTodo.md` lines
   at all (§8). The notes already written stay as they are.

### Non-goals (first scope)

- **Approvals of irreversible actions** (delete, push, spend money). See §10: we do not yet know
  whether a safety check treats an inbox answer as the person's own reply, and shipping a button that
  looks like authority but is ignored — or, worse, is honoured when it should not be — is worse than
  not shipping it.
- A second chat transcript. The item holds the question and the answer; the conversation stays the
  provider's and Grimoire's own session record.
- Notifications outside Obsidian, mobile, or cross-vault sync.
- An external MCP server. The storage format is chosen so one can be added (§3.5), nothing more.
- Any sync with, or writing to, the vault's Todo notes. Decided against (§8).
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
    "title": "Retry policy",             // short label for the row (§4.2); the question, shortened, when the thread gave none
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
      "roleNotePath": "Development/Process/Role PM.md",
      "parentConversationId": "…"        // the thread that started the origin (role.parent), when one did; a snapshot at registration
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
    "withdrawn": { "at": 0, "by": "thread" }      // by: "thread" | "person"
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
dismissed item is `withdrawn` with `by: "person"` and is delivered to the thread as a *dismissal*
notice (so the thread does not wait for ever), with the same delivery machine. Decided.

### 3.3 Delivery state

```
pending ──▶ delivering ──▶ delivered        (pending may be held: not sent until the person sends it, §6.6)
   ▲            │
   │            └──▶ failed ──(retry, manual or on next start)──▶ pending
   └──── skipped (origin gone: the answer stays on the item, nothing is sent)
```

Only `answered` items and items the person dismissed have a delivery. `delivering` is persisted **before** the send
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
  next plugin start. (Decided.) Long enough for the person to look back and
  for the person to look back; short enough that the folder does not become a second
  archive. `orphaned` is finished too, and is deleted 30 days after it ended the same way.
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
`start_thread`. **Every Claude thread gets it** (decided), behind a setting `Human inbox`, default on. Allowed outright, like `start_thread`: registering a question has no effect outside
Grimoire, and a permission prompt on it would defeat the point.

Plumbing mirrors the spawner, with a neutral port:

```
core/inbox/askHuman.ts       AskHumanArgs, AskHumanOutcome, HumanAsker   (like threadSpawn.ts)
                             ChildInboxReader (the port behind inbox_status, §4.5b)
Tab.ts interactionCallbacks  humanAsker: () => args => registerInboxItem(plugin, tab, args)
                             childInboxReader: () => tab.role?.notePath ? since => readChildInbox(plugin, tab, since) : null
ExecutionChatRuntimeAdapter  interactionCallbacks().humanAsker?
ClaudeExecutionComposition   humanAskerFor(adapter)           (like threadSpawnerFor)
ClaudeExecutionRequests      request.humanAsker
ClaudeQueryOptionsBuilder    ctx.humanAsker → server + allowedTools + fingerprint flag
```

`childInboxReader` follows the same chain under the same gate as `threadSpawner` (a role note).
The fingerprint must include `humanTools: ctx.humanAsker !== undefined` and the reader's presence, otherwise enabling the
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
| `limit-thread` | The conversation already has **10 open** items (decided; 5 was too few in use) | Wait for answers; withdraw one you no longer need. |
| `limit-vault` | **50 open** items in the vault | The inbox is full; tell the person in your reply instead. |
| `duplicate` | Same `question` text (normalised) already open from this conversation | Returns the existing id, not an error object the thread must handle twice. |
| `unavailable` | Inbox store not ready or opened read-only | Try again later; mention it in your reply. |

A refusal never throws into the model's turn; the model is told and can fall back to asking in its
reply.

### 4.5 A companion `withdraw_human_request` tool?

A thread that finds it no longer needs an answer retracts with `withdraw_human_request({ id })`:
the same server, part of step 1 (decided). It only works on an item of the calling conversation
that is still `open`; otherwise it says so and changes nothing.

### 4.5b `inbox_status` — how a parent learns what its children asked (decided 2026-12-07)

A PM must know what its Developers asked and what the person answered, **without** being woken by
every answer and without re-reading a note. So the parent **pulls** a compact delta; nothing is
pushed to it.

| | |
|---|---|
| Name | `mcp__grimoire__inbox_status`, read-only, same `grimoire` server |
| Offered to | A thread that may start children (the same condition that offers `start_thread`: a role note whose frontmatter has `spawn:`). Not to every thread: a tool's description is context the model re-reads each turn, and a thread with no children has nothing to read. |
| Arguments | `since` (optional: the `cursor` the previous call returned, passed back as it is — `<ms>;<id>@<revision>,…[;<id>=<n>@<mark>,…]`, the newest change shown, the items already seen at that millisecond, and how much of an item's talk was already shown with a short hash of all that talk (T-094, T-098, T-101, T-102); an older build's bare number is still read, showing that millisecond again and all the talk of the items it selects; absent means "everything not yet finished, plus anything finished in the last 24 h"). |
| Selects | Items whose `origin.parentConversationId` is the caller's own conversation, and whose `updatedAt` is newer than `since`. Direct children only: `parentConversationId` is one level, so a PMP does not see a Developer under a PM. |
| Returns | One line per item and a `cursor`. A line: `id · child thread title · kind · status · question (≤ 80 chars) · answer (≤ 120 chars, if any) · due · delivery state`, then, indented, the questions back and explanations not yet shown to this cursor (§6.7, T-094). At most 30 items (each with up to 5 lines of talk under it), then "N more; call again with this cursor"; a page is cut only where nothing is lost — not inside a millisecond — so it may hold fewer, or in that rare case more (talk needs no care at the cut since T-102: it is never picked by time). No `detail`, no links, no option descriptions: the child that asked has those. |
| Cost | A few dozen tokens per changed item, plus the cursor, which every reply carries — `No change since <cursor>.` too — and the next call passes back. The cursor is about 50 characters per child that has talk and is **not yet finished** (§6.7, T-104): a finished child's count is dropped once the cursor has passed it, so it does not grow with the record. That is the whole point against reading a note: the cost scales with what *changed* and what is still in progress, not with the size of the record. |
| Effects | None. It does not mark anything read, does not deliver, does not touch the item. |

Intended use: the PM calls it once each time it wakes for its own reasons (its watch cycle, a child's
finish notice), passes back the cursor it kept, and acts on the delta. The PM keeps the cursor in its
own working notes or context; losing it only costs a larger first reply.

**Why a pull and not a push.** Every message sent into an idle thread starts a turn, and a thread left
idle for a while may reload its whole context for it. Telling a parent about each answer would turn
N answers into N parent turns. A pull costs the parent nothing until it is awake anyway.

**What can be missed.** A PM that does not wake while a child waits on the person sees the item only at
its next wake. That is the accepted cost of the first scope. If misses turn out to be common, add one
batched push: a single message to the parent, through the route `notifyParentThread.ts` uses, when
every open item under that parent has been settled or after a quiet period of N minutes — never one
per answer. It needs a per-parent timer held in memory (lost at restart, which is safe because the
pull still works). Not built now; revisit with real use. §12.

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

- It is the person's **TODO list**, living in the sidebar (decided): the view is opened in the right
  sidebar by default and is what replaces the Todo notes. It does not need the chat view open.
- Split into **swimlanes by project** (`origin.projectId` → the label `getProjectLabel` gives; items
  without a project in a lane named for the vault, as `getThreadItems` does). A lane is a heading
  with its own open count, not a column: the sidebar is narrow, so lanes stack vertically. A lane
  with nothing open collapses.
- Inside a group: open items first, due date ascending (overdue marked, no due date last), then by
  `createdAt`. Answered and withdrawn items collapse behind one "N answered" button per view, the way
  Threads hides quiet chats behind "Show all".
- A row: state dot, `question`, a meta line `kind · thread title · due`. Decisions and tasks differ
  by glyph **and** word (`Decision`, `Task`), never by colour alone.
- **Unanswered count** appears (a) in the sidebar view itself — the heading, and each lane's heading;
  (b) as a count on an `Inbox` button in the chat header area, hidden at zero, which also opens the
  view — the way into it from the chat. The count is of *unanswered* items; unread (never opened) is
  a dot on the row, held in memory only, like `hasUnread`. Obsidian offers no badge on a sidebar tab
  icon, so (b) and the in-view headings are the places; a badge on the leaf's tab is not promised.
- A new item while the view is not visible raises one non-blocking `Notice` ("A thread asked you
  something") only when the setting is on; **default off** (decided), because a notice per item from
  a fleet of threads is the noise the Threads view exists to avoid.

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
[Grimoire inbox <id>] User's answer/choice to your question "<question>":
Chosen: <option label>
Written: <typed text>
```

The label is **"User's answer/choice"** (decided): it says whose reply this is, in words, so the
thread does not mistake it for a tool result or a note it read. `Chosen:` and `Written:` lines
appear only when there is one. For a task: `User's report: the task is done.` plus the optional note.
For a dismissal: `User's reply: this is not needed. You may stop waiting for it.` The text states
the facts and does not instruct; what the thread does next is its own role's business.

The label is the one claim in the message that matters for §10, and it is true only because the
Inbox view is a person's UI. Nothing else may produce a message with that line. It is not, by itself,
authority for an irreversible action (§10).

### 6.2 Finding where to deliver

`deliverInboxAnswer(plugin, item)` in `src/features/chat/inbox/`, in this order:

1. **Open tab.** Scan `plugin.getAllViews()` → `getAllTabs()` for the tab whose
   `state.currentConversationId ?? conversationId` equals `origin.conversationId` (the same scan as
   `notifyParentOfFinishedChild`). If found, `sendMessage`. A working tab queues it; an idle one
   takes a turn.
2. **Open in another view.** `plugin.findConversationAcrossViews(id)` — the existing guard that a
   conversation is mounted once. Use that view's manager.
3. **Closed: resume.** Check the conversation exists: `plugin.getConversationById(id)`; if `null`,
   the conversation was deleted → delivery `skipped`, item `orphaned`, no error shown beyond the row.
   Otherwise call `plugin.activateView()` and use the manager of the view it reveals, then
   `manager.createTab(conversationId, undefined, { activate: false, bypassTabLimit: true })` and
   `sendMessage`. This is the one new piece of behaviour; everything it calls exists.

   **Which view** (decided: "if Grimoire is not open, the view the settings say; if it is open, make
   that one active"). `plugin.activateView()` already does exactly this
   (`main.ts:780`): it reuses the first open chat view, and only when none is open creates one at the
   placement in `settings.chatViewPlacement`; either way it reveals the leaf. So resume needs no new
   rule and no new setting — it calls `activateView()` first. Revealing the chat view is the "make it
   active" part; the *resumed tab* is still opened with `activate: false`, so the person's current
   tab does not change. (If the person meant the resumed tab itself should come to the front, that
   is `activate: true` and one word in the code; the memo took the quieter reading.)

Properties of step 3, each from the code in §2:

- **Which conversation:** the stored one, by id. `createTab` reads it from
  `.grimoire/sessions/<id>.meta.json` even if only its header was cached at startup.
- **Which provider:** the conversation's own, because `createTab` skips the active-tab provider when
  a conversation is passed. The provider's process is relaunched and resumes its native session on the
  first turn, as it does after a reload or the idle suspend.
- **Which project:** the conversation's `projectId`; the tab is filed there.
- **Not stealing the current tab:** `activate: false`. The person was reading something else; the
  tab appears in the tab bar, working. It is reachable from the Threads view. Revealing the chat view
  itself is the `activateView()` call above.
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
- The queue is paused (T-033, added 2026-12-08): the turn before it failed, the person pressed Stop,
  or the answer's own turn failed as it began and was put back first. The queue then sends nothing
  until the person presses Resume. The delivery stays `delivering` — it is not failed, and Retry is
  not offered, which would queue a second copy — and the row says it waits in the thread's paused
  queue and goes on Resume. Only the running delivery knows this (in memory). Resumed, it is
  delivered as before; removed from the queue, it ends `failed` / `not-taken`.
- Process gone, conversation present: the resume path above; the provider relaunches.
- The provider is disabled in settings: `createTab` cannot bind; delivery `failed` with the reason
  shown ("Claude is turned off"). The answer waits on the item.

### 6.4b What the parent is told

Nothing, by push. A Developer's item is answered to the Developer (§6.2); the PM reads what changed
with `inbox_status` (§4.5b) when it next wakes. Delivery to the Developer sends no copy, notice or
digest to the PM, so an answer costs exactly one turn — the one that has to act on it.

### 6.5 Failure surface

Every failure ends as a visible row state with a reason in words and one action (`Retry`), never as a
console message and never as nothing. A failure never blocks answering other items.

### 6.6 Sending a thread's answers together (B1, added 2026-12-08)

Until now every answer was its own message, so three answers to one thread woke it three times, and
each turn re-read the whole conversation. The person chose (2026-12-08, "D-B: 案1") to hold answers
and send a thread's answers as **one message**, while still being able to send one at once.

**Held.** An answer or a dismissal is saved as before (`answered` / `withdrawn` by the person,
`delivery.state = pending`) and also marked `delivery.held: true` — "not sent yet". Nothing looks
for the thread while an answer is held. The row shows it quieted, as the step-2 "saved" row was, and
says *Not sent yet*.

`held` is an optional field on the delivery, not a new state, so a build that does not know it reads
a held answer as `pending` and sends it at its next start: what that build always did. The
schema version does not change.

**How held answers leave**, each a person's act or its direct consequence:

1. **Send N** beside the thread's name in the view: every held answer of that thread goes as
   one message. Lanes are projects, not threads, so the name is a line of its own at the top of
   the lane, drawn only while the thread has something held (design-system §11.6a).
2. **Send now** on a held row: that one answer goes alone, as the §6.1 message.
3. **Automatically when the thread has nothing open left**: the moment the thread's last open item
   is answered, dismissed, or withdrawn by the thread, its held answers go together. So a thread
   that asked one thing gets its answer at once, as before, and a person who answers everything
   never has to press anything.

Beginning a delivery (`delivering`, §6.3 step 2) clears `held`, in the same write.

**What does not send a held answer**: the start-up pass (§6.3) and a retry. The start-up pass
resends only what had begun (`delivering`) or failed; a held answer waits for the person even
across restarts. So that a held answer is not forgotten, the chat header's Inbox button counts
**unanswered items plus held answers** (the view's own heading still counts unanswered items).

**The message.** One answer is the §6.1 message, unchanged. Two or more:

```
[Grimoire inbox] User's answers to your questions (3):
1. [Grimoire inbox <id1>] "<question1>" — Chosen: A
2. [Grimoire inbox <id2>] "<question2>" — Written: ...
3. [Grimoire inbox <id3>] "<question3>" — the task is done.
```

- Each entry keeps its own `[Grimoire inbox <id>]`, so §6.3 works per item unchanged: each item
  is `delivering` before the send, `delivered` when its marker is in the transcript, and a restart
  in between is settled for each item by its own marker. The header line carries no id, so it
  matches no item.
- An entry says `Chosen: <label>`, `Written: <text>` (both, joined by `; `, when there are both),
  `the task is done.` for a task, or `not needed. You may stop waiting for it.` for a dismissal.
  Lines after the first of a written answer are indented, so the numbering stays readable.
- The header says "User's answers", in words, for the same reason §6.1 says "User's answer/choice".

**Order and locks.** A batch is one delivery: it takes the per-conversation turn of §6.2 once, and
holds the per-item lock of §6.3 for every item in it, so a Send now or Retry racing it shares it.
An item another delivery already holds is left out of the batch. If the batch fails, each item in
it is `failed` with the same reason and is retried one by one (Retry, or the next start).

**Not changed**: where the message goes (§6.2), the per-item record, what the parent is told
(§6.4b), and `TabManager`.

### 6.7 Asking the thread back about an open item (B2, added 2026-12-08)

Before this, a person who did not understand a choice could only write the question in the answer
field, which sent it as the *answer* and closed the item. The person chose (2026-12-08, "D-B: 案A")
a way to ask the thread first, with the item left open.

**The person asks.** The open item's card has *Ask back*. What the person writes goes to the thread
that asked, as:

```
[Grimoire inbox <id>] Question from the person about your question "<question>": <what they wrote>
The item is still open. Reply with clarify_human_request; the answer comes later as before.
```

- **Sent at once, alone.** A question is asked so that the person can answer, so it is never held
  (§6.6), and what is held for the thread does not go with it: the held answers keep waiting for
  their own Send, and the item stays open, so the thread is not "all answered" either.
- **The same way in as an answer.** It is looked for and its tab opened as §6.2 says, in the same
  per-conversation turn, so a question and an answer to one closed thread do not mount it twice. A
  provider that is off, a conversation that is gone, a tab that cannot be opened or loaded: nothing is
  sent, nothing is kept, the row says why in words and the person's text stays in the field.
- **No delivery state.** The item has no `delivery` while open, and the question gets none of its own.
  The question is written onto the item (below) once the tab has been handed it; from there it is any
  message the person sends — queued behind a working turn, or held in a paused queue until the person
  presses Resume (§6.4). Nothing watches the transcript for it, and it is never sent again on its
  own: a lost question costs the person one more question, not a decision.
- **Not an answer to §6.3.** It carries the item's marker, so the thread knows which item. The
  marker is what §6.3 reads as "the answer arrived", so a marker followed by
  ` Question from the person` is not counted, in the transcript or in the queue. Without that, a
  question asked back would mark the later answer delivered, and the answer would never be sent.
  (A build older than this one does count it. Going back to such a build while an answer is
  `delivering` across a restart could mark that answer delivered unsent; nothing else is affected.)

**The thread explains.** `clarify_human_request({ id, detail })`, on the same server, offered with
`ask_human` (every thread with the inbox on), allowed outright for the same reason (§4.1):

| | |
|---|---|
| Works on | An `open` item of the calling conversation. Otherwise it says so (`not-yours`, `not-open`, `not-found`) and changes nothing. |
| `detail` | 1–2000 characters, markdown, like `detail` itself. |
| Effect | Appends the explanation to the item. The item stays open; nothing is delivered. |
| Description | Two sentences. It is read on every turn of every thread with the inbox, so it says what it is for and that the item stays open, and nothing else; the message above says when to use it. |

**The record.** An optional list on the item, in order:

```jsonc
"clarifications": [
  { "by": "person", "text": "What does Never mean here?", "at": 1765000050000 },
  { "by": "thread", "text": "No retry at all: the job fails at the first error.", "at": 1765000080000 }
]
```

At most 20 entries per item, each at most 2000 characters, so one item cannot grow without end.
Only an open item takes one. The original `detail` is left as the thread wrote it; the explanation
is drawn after it, not merged into it, so what the thread first said and what it said when asked
both stay readable. Optional, like `held`: the schema version does not change, and a build that does
not know the field reads the item as before (and drops the list at its next write of that item).

**On the row.** The card draws the talk under the material; the row's meta line ends with what came
last: *You asked the thread* or *Explanation added* (design-system §11.6a).

**Unread again (T-078).** The view keeps, in memory, when the person last opened each row; an
explanation from the thread after that makes the row unread (the dot, "New." in its name) and counts
it in the heading's "N new". Opening the row, moving focus within its open card, or closing the card
reads it; focus put back by a redraw does not.

**What the heading calls new (T-083).** Only what came after the plugin started: an item made after
it, or one the thread explained after it, while unread. What was already waiting at the start keeps
the dot on its row but is not counted, so the heading right after a start reads "5 unanswered", not
"5 unanswered · 5 new". The person's own question never makes it unread. Nothing is saved
for this, and nothing about held answers or their sending changes.

**For the parent (T-078).** `inbox_status` puts the talk under the item's line, indented:
`person asked|thread explained <UTC minute>Z: <text, one line, ≤ 120 chars>`, only what was said
after the cursor — what the cursor has not counted as shown (below; until T-102 it was picked by
time) — at most the last 4 per item with `(N earlier)` above them.
Two writes can still share a millisecond, so the cursor also names the items (`id@revision`) it
had seen at its millisecond: an item saved again in that millisecond — an explanation recorded
right after the parent took the cursor — has a new revision and is shown on the next call, and
one not changed again is not (T-090).
Talk already shown is not shown again when its item changes later — a new explanation, or only a
new status (T-094). Talk is only ever appended (`addInboxClarification`; nothing removes or reorders
it), so the cursor counts, per item, how much talk it has shown (`id=n`) and the next call shows only
what comes after. On one device that holds; across devices a sync conflict can replace the item's file
with another copy whose talk differs — any of it, not only the last entry. So the count carries a
short hash of all the talk it counted (`id=n@<12 hex digits>`: every entry's time, side and text, in
order), and is used only while the item's first `n` entries still hash to it (T-098, T-101).
Otherwise all of the item's talk is shown again — never picked by time, because talk from another
copy can be timed before the cursor (`[A, B]` → `[X, B]` with X older than the cursor; T-102). The
same holds for a count larger than the item's talk, a part it cannot read (one without a mark, from
before T-098, or with T-098's `<at><p|t>` mark), and a cursor from an older build that names no
count: said twice rather than lost, still within the 4 lines and `(N earlier)`. So the cursor keeps
the count of every child whose talk it has shown, for as long as it still matches (it used to drop
it once the cursor had moved past the talk; T-102), and an item changed later — answered, say —
repeats none of it. A **finished** item (`isInboxItemFinished`: delivered, skipped, withdrawn,
orphaned) does not change again, so its count is dropped once the cursor has passed it
(`updatedAt <= cursor`), that is, once it has been shown finished; one the page cut leaves for the
next page keeps its count until then (T-104). The cursor therefore grows by one short part
(`<uuid>=<n>@<mark>`, about 50 characters) per child that has talk and is not yet finished — not per
child that ever had talk. If a dropped item does change after all (another device's copy), all of its
talk is shown again: repeated, never lost. The hash only tells one
talk from another (48 bits, no secrecy): a chance match could hide new talk, but the odds are
negligible. A part it cannot read is not passed on in the next cursor: it carries nothing that could
be trusted, and dropping it can only repeat talk, never lose it.

Limits that remain (T-102, not addressed): (1) another device's copy saved in the cursor's own
millisecond with the **same revision** as the one already seen is not selected at all — the item,
not only its talk, waits for its next change (`id@revision` assumes a revision is not reused).
(2) Clocks that differ between devices: item selection is by `updatedAt`, so a copy written by a
device whose clock runs behind can sort before the cursor and not be selected. (3) The same holds
for another device's **older copy** coming back through sync with an `updatedAt` before the cursor:
the item is not selected until it next changes (QA T-103).

## 7. Storage

### 7.1 Boundaries

Add to the Storage Boundaries table in `AGENTS.md`:

| Path | Owner |
|---|---|
| `.grimoire/inbox/<id>.json` | Grimoire-owned human inbox: one record per question or task a thread registered for a person, as a versioned envelope `{ schemaVersion, recordId, revision, updatedAt, payload }` — the question, its options, the person's answer, and the delivery state of that answer. Not a second transcript: it holds said text the product is about (the question and the answer), never prompts, tool output or secrets. Terminal items are deleted 30 days after they end; open items never expire. A build that does not read these files must neither depend on them nor break on their presence |
| `.grimoire/inbox-quarantine/` | Zero-byte inbox files moved aside before the store is first read, reported once |

`.grimoire/` is already Grimoire-owned; no legacy migration is involved (the repository rule).

### 7.2 Where the code sits

- `src/core/inbox/` — provider-neutral: item types, schema and validation, status/delivery
  transitions, the `InboxStore` contract, `HumanAsker` port, id and normalisation helpers. Pure
  functions are unit-testable without Obsidian.
- The store implementation reads and writes through the same generic filesystem adapter the session
  store uses (`src/core/storage/`) and the same atomic-write helper; it is built at plugin load
  beside the other stores and held on the plugin, reached with a plugin, never through a global.
- `src/features/chat/inbox/` — `InboxPanel` (the lanes and card), `deliverInboxAnswer`,
  `registerInboxItem` (the host half of `ask_human`).
- `src/features/chat/InboxView.ts` — the `ItemView`.
- `src/providers/claude/tools/` — the `ask_human` tool definition only (§11).

### 7.3 Connecting to the wordstation backend

The person enters one connection code, issued in the wordstation web UI. It yields two credentials
that stay apart (`wordstationHumanSession.ts`): the adapter token, which registers and delivers and
which the server refuses for answers so that no AI can approve its own question, and the person's own
session, which only `answer` and `dismiss` in the Inbox view use. Neither expires; disconnecting, or
revoking in the web UI, ends them.

- Both are kept in Obsidian SecretStorage. The person's session is bound to the server that issued it
  and has no environment fallback. A code that yields only one of the two is not kept.
- This is weaker than answering only in the web UI: a tool that can run commands on the same computer
  is not fully kept from a locally stored credential. The person chose this over a read-only view.
- `dangerConfirmed` is never sent and the session has no `dangerous:approve`, so a high-danger item is
  decided in the web UI.
- The Inbox view, its counts, the open-item limit and the new-item notice take only this vault's items;
  a request to run something, read in another vault or on another computer, would be carried out in the
  wrong place. The wordstation web UI lists every item. An item names its vault by `vaultName` and by
  `vaultId`, a random id in Obsidian's local storage, which is per vault and per computer and does not
  sync, so vaults of one name on two computers are told apart and a renamed vault keeps its items. The id
  decides when both sides have one, the name otherwise. Items Core raises itself (a task that needs a
  person, a reminder, a stopped service) name the vault of the thread they came from, or of the nearest
  thread that asked for the task or for one above it, or the only vault Core knows. With several it does
  not guess, and one name with an id and without one counts as two.
- An item that names no vault, from an older build, is listed where its conversation is, and otherwise
  only in the web UI. If the local id is lost (the vault folder was opened anew, or app data cleared),
  the items registered under the old one are in the web UI only, and their answers stay pending.
- The server tells every connected vault of every Grimoire delivery. A vault takes, fails or skips only
  one whose item names it, by the same rule, and leaves the others pending for their own
  vault (`deliversHere`). An item that names no vault is taken only where its conversation is, and
  one whose details cannot be read is left alone. A vault never takes an answer addressed to Core.
- The server keeps one item per source key, whoever registers it, and a synced vault has the same
  conversations on every computer. The key's hash therefore includes `vaultId`, and that of a task that
  needs a person includes an id of the Core that raised it.
- The server's list of waiting deliveries stops at 200, oldest first, with no cursor. When it is full,
  the plugin and Core look through the items instead, which are listed to the end, so answers nobody
  takes any more cannot hide a newer one.
- Core takes the answers to its own items (a task that needs a person) by the same principle: only an item
  it registered itself, by the server's item id. A task id would not do, since it is made from names an
  agent chose and may be the same on another computer.
- This needs every connected computer on a build that checks: an older build still takes any delivery, and
  its items carry no id, so vaults of the same name are not told apart until it is updated.

## 8. The Todo notes: replaced, not synced

### 8.1 Decision

The first draft proposed appending inbox items to the vault's `<project> 人のTodo.md`. That is
**dropped** (2026-12-06). The person's aim is the opposite: once the inbox exists, threads stop
writing Todo lines into notes at all, and the inbox view is the Todo list. So this feature writes
nothing to the vault's notes, reads nothing back from them, and has no per-project note setting, no
export ledger, no estimate and no automatic due date.

What follows from it:

- **No `export` field, no sanitiser, no write-target setting.** The record in §3.1 has none of them.
  This also removes the one place where the plugin would have written into a vault that has `deny`
  rules for the Claude tools; the inbox touches only `.grimoire/`.
- **Due dates mean something only when a thread says so.** `due` stays optional and is never
  filled in by Grimoire. An item with no date sorts last in its lane, which is true to what it is.
- **No time estimate** is added to the tool: the person found it of little use. If it is wanted
  later it is an optional `estimate_minutes` argument, not a fixed value.
- **Existing notes are left alone.** `Development/スレッド運用/書式.md` still describes the Todo line
  format; updating the role notes so threads call `ask_human` instead of writing a line is a vault
  edit for the person to make, outside this repository, and it should wait until step 3 is working.
  Until then both mechanisms can coexist; nothing here depends on the notes.

### 8.2 What the swimlane view replaces

The note's list gave: a line per ask, a type word (`判断：`/`作業：`), a link to the detail, a project
tag, a due date. The inbox row gives the same: kind word, question, `links`, project lane, `due`. The
lane (§5.2) is the project tag; the row is the line. Ticking the line is *Send answer* / *Mark done*.

### 8.3 Reopening the question later

If a one-way export is wanted after all — for a diary query or another tool — it can be added as a
reader of `.grimoire/inbox/` without changing any record, because the records carry everything the
line needed (§3.5). It is not planned.

## 9. Implementation plan

Each step is shippable on its own and has a check. Tests mirror `src/` under `tests/unit/`; for each
behaviour the failing test is written first.

### Step 1 — Storage and the tool

- `src/core/inbox/` types, schema, transitions; `InboxStore` with atomic write, revision check,
  quarantine, retention sweep at start.
- `ask_human`, `withdraw_human_request` and `inbox_status` in the `grimoire` server; `humanAsker`
  and `childInboxReader` ports through the chain in §4.1; the fingerprint flag. `inbox_status` is
  offered under the same condition as `start_thread`, so a thread with no `spawn:` list pays nothing
  for it.
- `registerInboxItem` host function: validation, limits, duplicate rule.
- No UI yet: items are visible as files.

Check: unit tests for validation, each refusal in §4.4, limits, duplicate, revision conflicts, future
version read-only, zero-byte quarantine, retention; for `inbox_status`: selects only the caller's
direct children's items, `since` returns only newer changes, an unchanged call returns the one-line
"no change", the 30-line cap and its continuation cursor, `parentConversationId` is recorded from
`role.parent` and absent when there is none. Integration: a Claude tab with the inbox enabled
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

### Step 4 — Retire the Todo notes (a vault change, not code)

- Update the role notes so threads register asks with `ask_human` and stop writing `人のTodo.md`
  lines; mark the Todo section of `書式.md` as legacy. Done by the person in the vault, after step 3
  has been used for a few real asks.

Check: a PM thread given a real question registers an item, the person answers it from the sidebar,
the PM receives it with its tab closed, and no note was written.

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
| Item types, schema, validation, status and delivery transitions, `InboxStore` contract, `HumanAsker` and `ChildInboxReader` ports and their argument/outcome types | `src/core/inbox/` | Needed by features and by every provider that will offer the tool; names no provider, imports no plugin type. Mirrors `src/core/threads/threadSpawn.ts`. |
| Store implementation over the generic filesystem adapter | `src/core/inbox/` (or `src/core/storage/` helpers) | Storage is Grimoire's, not a provider's. |
| `ask_human` tool definition, `createSdkMcpServer` wiring, `allowedTools` entry, tool-name constant | `src/providers/claude/tools/` and `ClaudeQueryOptionsBuilder` | The in-process SDK server is a Claude SDK mechanism. Same split as `start_thread`. |
| The plugin-aware host function (`registerInboxItem`) and the neutral callback on `interactionCallbacks()` | `src/features/chat/inbox/` and `Tab.ts` | It needs the plugin and the tab (origin, project). Providers receive only the neutral `HumanAsker`. |
| Delivery (open-tab lookup, resume, the message) | `src/features/chat/inbox/` | It is a chat-tab operation using `TabManager` and `InputController`; it never reads `Conversation.providerState`. |
| The view and its CSS | `src/features/chat/`, `src/style/features/` | Provider-neutral UI. |

Other providers later: a provider that can host an in-process or MCP tool adds its own
`ask_human` adapter calling the same `HumanAsker`; the ACP providers already read
`.grimoire/mcp/<provider>.json`, so an *external* `ask_human` MCP server over the same
`.grimoire/inbox/` files (§3.5) is how they would get it without an in-process hook. Delivery is
already provider-neutral: it sends a user message to a conversation, whatever its provider. The
Claude-first scope costs nothing in `core/`.

`AGENTS.md` gains one line in Architecture Rules only if the implementation sets a rule beyond
"provider-neutral contract in `core/`, tool in the provider"; today it does not.

## 12. Decisions

Answered by the person on 2026-12-06; each line is now part of the design above.

| # | Question | Decision |
|---|---|---|
| 1 | Who gets `ask_human`? | Every Claude thread, behind a setting `Human inbox` (default on). No role needed. |
| 2 | Open items per conversation / per vault | **10** / 50. (5 was too few in use.) The vault limit was not discussed; 50 stands until it is. |
| 3 | Label on the delivered answer | "User's answer/choice", in words (§6.1). Not a claim of authority for irreversible actions (§10). |
| 4 | Retention of terminal items | 30 days after the end; open items never expire. |
| 5 | Tick or edit a Todo line after answering | Not applicable: the Todo notes are no longer written (§8). |
| 6 | "Not needed" action that tells the thread | Yes (§3.2, §5.3). |
| 7 | `withdraw_human_request` tool | Yes, in step 1 (§4.5). |
| 15 | How a PM learns what its Developers asked and were answered | Answers go to the Developer only. The PM **pulls** a delta with `inbox_status` (§4.5b); no push to the PM. A batched push is held back until pull proves to miss too much. (Decided 2026-12-07.) |
| 8 | Time estimate | None. Optional argument later if wanted. |
| 9 | Automatic due date | None. `due` is only what a thread says. |
| 10 | Per-project Todo note | No notes. The project split is a swimlane in the view (§5.2). |
| 11 | When a Todo line is written | Never (§8). |
| 12 | Notice on a new item | Off by default (a setting). |
| 13 | Where the unanswered count shows | In the sidebar view (a TODO list) and on a chat-header button (§5.2). |
| 16 | How a person asks about a choice before answering | *Ask back* sends the question to the thread at once, the item stays open; the thread answers with `clarify_human_request`, which adds to the item (§6.7). Chosen 2026-12-08 ("D-B: 案A"). |
| 14 | Which view a resumed tab opens in | `plugin.activateView()`: the open chat view if there is one, else the placement in settings; it is revealed (§6.2). |

### Settled after the second pass

- **"Make it active"** means revealing the chat view with the resumed tab opened unfocused (§6.2).
- **The thread shows a waiting line.** After `ask_human` registers an item, the thread's column draws
  one line ("Waiting for the person: <question>") so a tab left open shows why it went quiet. It
  is a presentation of the item, cleared when the item is answered or withdrawn, and is built in
  step 2 with the view.
- **Vault limit of 50** stands for now. It is one constant and changing it later touches no records.

### Still open

0. **Revisit the batched push** after real use if PMs miss waiting items (§4.5b). The trigger to
   measure is "a PM learned of an answered item more than one watch cycle late".
1. **Updating the role notes** (§8.1) is a vault edit outside this repository; it is the person's.
2. **Irreversible-action approvals** wait for the §10 experiment.

Not decided here: the wording of translated strings (written with the view in step 2, English first),
and any non-Claude tool adapter.
