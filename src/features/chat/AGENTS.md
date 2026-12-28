# Chat Feature Agent Instructions

`src/features/chat/` assembles the sidebar chat workspace around provider-neutral runtime contracts. It owns tab lifecycle, chat state, rendering, input orchestration, and provider-neutral UI.

## Boundaries

- `GrimoireView` assembles tabs, controllers, renderers, and shared UI.
- `TabManager`, `Tab`, and `TabBar` own multi-tab lifecycle and tab-level provider coordination.
- Prefer extracting cohesive helpers from `tabs/Tab.ts` into focused modules rather than growing it further:
  - `tabSettings.ts` — draft/model snapshots, provider capabilities, command catalogs
  - `tabDOM.ts` — shell DOM construction and input resize handle
  - `tabScroll.ts` — per-tab auto-scroll helpers
- `ChatState` is per-tab. Do not move per-tab runtime or scroll state into globals.
- `InputController` builds provider-neutral `ChatTurnRequest` values. Providers own prompt encoding through `prepareTurn()`.
- `StreamController` consumes provider-neutral `StreamChunk` values and updates DOM state.
- Provider-owned services must be resolved through `ProviderCatalog` declarations or `ApplicationRuntime.workspaceFor()`. Never by importing a provider directly, and never through a global — there is no provider registry.

## Rendering

- `MessageRenderer` owns message orchestration, markdown rendering, rewind/fork affordances, images, and copy buttons.
- How a long chat stays cheap to draw, and what to keep when changing it, is in [`docs/chat-rendering.md`](../../../docs/chat-rendering.md): markdown is drawn only through `renderContent` / `renderStreamingContent`, so that what it loads can be unloaded.
- `ToolCallRenderer`, `ThinkingBlockRenderer`, `WriteEditRenderer`, `DiffRenderer`, and `SubagentRenderer` own specialized render surfaces. Todo lists are parsed by `core/tools/todo` and presented through `rendering/todoUtils.ts`.
- `toolRunFold.ts` folds a run of finished tool steps into one "Tools · N calls" row, over the rows already drawn. `MessageRenderer` calls it once per stored answer and `StreamController` whenever a step is drawn or settles. A step that is running, failed, refused, unfinished or awaiting permission is never folded, and neither is a step that changed a file (Write/Edit blocks, `apply_patch` calls), finished or not; each ends the run before it. The agent's prose ends a run.
- Keep provider-specific tool normalization in provider code. Chat rendering should consume normalized `ToolCallInfo` and related shared types.
- A control here is a `<button>`, or it goes through `asActivatable` from `shared/components/activatable.ts`. A `<span>` with a click listener is reachable by mouse and by nothing else; nineteen of them were. Icon plus label where a choice has a cost, icon only in dense repeating chrome and never without an accessible name, and never icon-only for something that cannot be taken back. An icon beside its own label takes `markDecorative`, or it announces as its Lucide file name. See the Design System section in the root `AGENTS.md`.
- Long tool outputs and tables must remain readable in the chat column. Prefer contained scrolling/truncation over widening the chat.
- The session-restart notice marks the end of the thread when a provider could not resume its saved session, so the history above is not mistaken for the agent's memory. Ask the runtime through the neutral `isSessionDropped()`; never read `providerState` from feature code. It is drawn before the user types - after a turn has been spent the warning has already cost what it was meant to save - and comes down as soon as a message joins the thread.

## Context

`ui/context-manager/` is what is attached to the next message, as one list. Before it the open note,
the mentioned vault paths and the external paths were drawn by three views that could not see each
other, so "what is attached, and what does it cost" had no answer past four chips.

- `ContextStore` is the single list. It owns order — insertion order inside a group, nothing
  re-sorted under the reader — and identity, so adding the same path twice flashes the row that is
  already there. Every surface reads it; none of them keeps its own copy.
- `ContextAttachments` binds the store to its three sources and mounts the three surfaces.
  `sync()` rebuilds the list from those sources, so anything a surface removes is detached at
  source rather than dropped from a copy. A thing with no source has nowhere to live: that is why
  an attached *folder* is expanded to its files at attach time, and why "current selection" and
  "clipboard" are not offered here — the selection is already carried by `SelectionController` on
  every turn, and pasting already works.
- `ContextComposerView` draws the composer's end. `CHIP_THRESHOLD` is 1: one chip always fits, and
  past it a summary line that never wraps. It is the same height as a chip row, deliberately —
  what is attached must not change how much room there is to write about it.
- `ContextManagerModal` and `ContextAddPicker` are the dialog and the quick picker. The picker is
  mounted **inside** the dialog when opened from it; a modal is its own stacking context.

The dialog is reachable from every state: the `☰` control pinned in the chip row's corner, `Manage`
in the summary row, `Review` on the over-budget row, and the `manage-context` command in
`src/main.ts`, which is the only one of the four a keyboard shortcut can reach. Do not add a state
that can attach something without also being able to open the dialog — the reason the control and
the command exist is that with two files attached there was no way in at all.

Costs are estimates by construction (`stat.size / 4`) and every surface labels them "est.". An
unknown cost is an em dash, never zero.

## Thread Roles

A thread's role (`core/context/threadRole.ts`) is a vault note, extra instructions, or both. It lives on the tab and its conversation, like orchestrator mode. `InputController` reads it as each turn goes out, so a queued message carries the current one. The whole text goes until the agent has answered a turn that carried that revision; after that only its name and path. Removing a role sends nothing: the agent still has the earlier text. Every provider prompt builder that appends `projectWorkspaceContext` appends `threadRoleContext` beside it. Every turn of a thread with a role also carries `<current_time>` (`ThreadRoleTurnContext.now`, the local date, minute and offset): an agent is given the date and no clock, so it guesses the hour, and a long turn makes the guess worse.

A role note's frontmatter says what its thread may start: `spawn:` is a list of `role` (a vault path) and `max` (how many may be working at once). Claude offers such a thread the in-process `start_thread` tool (`providers/claude/tools/threadTools.ts`); `roles/spawnChildThread.ts` checks the note, counts the children that are streaming plus those being started, and, where the note says `spawn_budget`, the threads it has started since a person last wrote to it (counted in memory; `InputController` resets it on any message that is not a `[Grimoire]` notice), opens the child as a background tab that ignores the tab limit, and files the child under the project of the `folder` it names (an open project, never one it creates) or else its parent's, and records the parent in the child's role (`role.parent`), which is what a list of a thread's children is built from. The child runs on its parent's provider with the model a new chat of it starts with, unless the call names `provider`, `model` or `reasoning` (`roles/resolveChildModel.ts`). A reasoning level is accepted only for Claude and Codex under Core, is kept on the conversation (`Conversation.reasoning`) and travels with each turn; without one Core sends none, and the CLI keeps its own default. Such a choice is the child's alone and is never saved as the person's; a provider that is not enabled, a model its picker does not list, and a choice that conflicts with what the child's project fixes are refused before a tab is opened. The same threads are offered `list_thread_models`, which answers with those choices (`describeChildModels`); it travels as `ThreadSpawner.listModels`, so a provider's composition needs no wiring of its own. A note's `spawn_max_usage` (percent) refuses a start whose provider has a plan window that full (`core/threads/threadUsage.ts`, `roles/childUsage.ts`): usage nobody has reported is room, a window past its reset is ignored, an Opus or Sonnet window counts only against that family, and an Antigravity group's window only against the models of that group. Where Core runs a provider, those limits come from `providers` in Core's `GET /provider-usage`, which keeps the provider's own words in memory and leaves the parsing to the usage stores. `list_thread_models` shows something else: what is left of each window, the floor the person set, the reset and when it was read (`readEnabledPlans`, `describeCorePlan`). That comes from `plans` in the same answer, which Core reads by itself even while no turn runs (`core/README.md`, Plan usage). It is display only: nothing is refused or warned about by a floor, and what Core read by asking is not given to `spawn_max_usage`. An older or unreachable Core shows as `left unknown`; Core's `off` mode restores the former line. `send_to_thread` is not held to the cap. The role note still sets who may be started and how many, not on what; a child on a provider that is not offered the Grimoire tools has its role text but cannot start threads or ask through the inbox from there. The child's first message must carry everything it needs: it knows nothing of the conversation above it. Only Claude offers the tool so far. When a child's turn ends, `TabManager` has `roles/notifyParentThread.ts` tell its parent so in an ordinary message, which quotes the child's last reply (4000 characters each, 12000 in all). Children that end within 1.5 seconds are told as one, and a parent that is itself working is told when it stops, never queued behind its turn, so a parent answers once with the whole picture rather than once per child; a child with no parent, or whose parent tab is closed, says nothing. A parent tab restored at start and never shown has not loaded its conversation, and a message sent from it would start a new one without the parent's session; it is loaded first without being shown (`tabs/bindTabToConversation.ts`, the same step an inbox answer's tab takes), and a notice whose tab cannot be loaded is kept for the next child to finish or the parent's next turn to end. Where it is offered `start_thread` it is also offered `close_thread` (`roles/closeChildThread.ts`), which closes the tab of one of its own children, named by the id `start_thread` returned or by title, and never one that is streaming, holding a queued message, or working in the background (`TabManager.isWorkingInBackground`). It closes the tab only, without force: the conversation stays, the Threads view and the history open it again, and an inbox answer to a closed child reopens it (`docs/inbox-design.md` §6.2), so open items do not stop a close. `spawn.max` counts only streaming children, so a finished child never counted against it. The same threads are offered `send_to_thread` (`roles/sendToChildThread.ts`), which sends a follow-up into an open child's own conversation as a `[Grimoire]` notice, so a review's findings reach the thread that did the work. It is admitted as a start is (`admitChildTurn`): the parent's role must still allow the child's, `max` holds, and it spends `spawn_budget`. A child that is working is refused, and a closed one is not reopened.

The Threads view (`ThreadsView.ts`, command `open-threads-view`) is a view of its own, opened in the right sidebar, and not one of the chat's panels: those are about the thread open in them, and this lists every open chat of every project that is working, waiting on the reader, or finished unseen, the rest behind one button (`ui/ThreadsPanel.ts` draws it). A thread is drawn under the one that started it (`buildThreadRows`, to a depth of three); a quiet parent stays for the sake of a working child; "This project only" narrows the list to the project the reader is in, and a thread that is not working and not the last in its project has a close button. `TabManager.getThreadItems()` is its source, per view, and `TabData.hasUnread` its only new state: set when a turn ends in a tab that is not the open one, cleared when the tab is opened, and never saved. `TabManager` tells the plugin (`refreshThreadsViews`) whenever a state it lists changes. A turn is not the end of a thread's work: the Claude backend reports how many background commands, sub agents and self-started turns a conversation still has (`reportBackgroundWork` → `plugin.setBackgroundWork`), and while that is above zero the thread is listed as working in the background, cannot be closed, and does not yet tell its parent it finished or count as unread. `backgroundWorkChanged` decides when such a thread has finished: the agent is called back to report on what ended, and a parent told before that reply reads a half-written report. That reply is a turn the CLI begins by itself, held by the backend and never streamed in the tab, so it shows only as the count rising again with `answering` set. When work ends and no reply has begun, the thread waits up to 60 seconds for one; when the reply ends with nothing left, it is finished 4 seconds later, unless more work ended during the reply, which calls for another. The session's last report is kept as one state, the count with `answering` (`plugin.getBackgroundWork`), so a reply that began before the tab's own turn finished ending is not missed. While it waits the thread is still listed as working in the background; a thread closed while it waits is not told to its parent. An answer the CLI gives on its own after the thread was already counted finished (its turn ended with no work counted, so nothing waits for it) is saved as a message and never streams, so `ChatExecutionCoordinator` reports it once saved (`onBackgroundTurnSaved` → `plugin.backgroundTurnSaved` → `TabManager.backgroundTurnSaved`) and the thread tells its parent again; a thread that is still waiting is left to `backgroundWorkChanged`.

A project is edited with the same fields (`shared/components/projectWorkspaceFields.ts`) in settings and from its tab.

## Auto-Scroll

- Auto-scroll is per-tab.
- User scroll-up disables auto-follow for that tab.
- Jump-to-latest re-enables auto-follow.
- When returning to an inactive tab, scroll to latest only if that tab was still following the bottom before it was hidden.

## Gotchas

- `GrimoireView.onClose()` must abort active tabs and dispose runtimes.
- Blank tabs stay cold until first send.
- Title generation runs concurrently per conversation and routes by the global title-generation model selection.
- `/compact` is provider-owned: Claude relies on native command behavior; Codex routes through `thread/compact/start`.
- `/image [prompt]` is provider-neutral orchestration. Grimoire does not call image APIs directly; the active CLI/provider is responsible for generating a vault file and returning an Obsidian image embed.
- Bang-bash mode bypasses provider runtimes and is available only when an enabled provider exposes it in `ProviderChatUIConfig`.
- `projections/`, `application/` and `rendering/ChatProjection*` are the chat path, and **every chat runs on it**. The composition is constructed at plugin load and each tab builds its end of it; `InputController.sendMessage` has one path, and a tab without a projection refuses to send rather than falling back, because there is nothing to fall back to.
- `ChatProjection` is what a conversation looks like derived from what the kernel recorded; `ChatExecutionCoordinator` owns turn acceptance, dispatch, the persistence barrier and queued-input release; `ChatProjectionRenderer` turns successive projections into the calls a surface makes; `ChatProjectionAttachment` binds one tab to one conversation's projection. Those four are held to the plan's stop condition by `executionCompositionBoundaries.test.ts`: no DOM types, CSS class names, element structure or layout vocabulary, so a UI redesign stays a target swap.
- `rendering/ChatSurfaceRenderTarget.ts` is the one piece of that path allowed to touch a DOM. It implements `ChatRenderTarget` over `StreamController`, `MessageRenderer` and `ChatState`, and every operation it performs goes through a queue — the column's work is asynchronous, and the renderer's order is only kept if the target keeps it. `settled()` is how a caller waits for the column before doing anything else to it.
