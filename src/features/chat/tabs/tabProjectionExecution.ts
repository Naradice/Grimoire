import { Notice } from 'obsidian';

import { ChatTabExecution } from '../../../app/chat/ChatTabExecution';
import type { CoreObservedRun, CoreWorkingRun } from '../../../app/execution/core/CoreChatExecution';
import { resolveProjectScope } from '../../../core/context/projectScope';
import { providerCatalog } from '../../../core/providers/ProviderCatalog';
import type { ExecutionChatRuntimeAdapter } from '../../../core/runtime/execution/ExecutionChatRuntimeAdapter';
import { describeRunFailure } from '../../../core/runtime/execution/ExecutionChatRuntimeAdapter';
import type { ChatMessage } from '../../../core/types';
import type { ProviderId } from '../../../core/types/provider';
import { t } from '../../../i18n/i18n';
import type GrimoirePlugin from '../../../main';
import type { ChatExecutionCoordinator } from '../application/ChatExecutionCoordinator';
import { observedMessageId } from '../controllers/InputController';
import { isChatContent } from '../rendering/chatContentChunks';
import { createTurnStatus } from '../rendering/turnStatus';
import { buildAssistantResponseMetadata } from '../utils/assistantResponseMetadata';
import { getTabSettingsSnapshot } from './tabSettings';
import type { TabData } from './types';

/**
 * A tab's end of the projection path for the provider it is on *now*.
 *
 * Resolved on every use rather than built once, because a tab's provider is not
 * fixed: a blank tab derives it from the model that is picked, and a bound one
 * changes with the conversation. Built once, a tab that switched provider would
 * keep submitting turns under the provider it left — its composition, its
 * ports, its backend. Which provider a tab is on is the whole of what this
 * builds from, so it is asked each time.
 */
export function resolveTabProjectionExecution(
  tab: TabData,
  plugin: GrimoirePlugin,
): ChatTabExecution | null {
  const current = tab.execution;
  if (current && current.providerId === tab.providerId) {
    return current;
  }
  current?.detach();
  tab.execution = createTabProjectionExecution(tab, plugin);
  // A restored tab not shown yet opens its projection when it is bound, not
  // here: asked for its binding early — to stop a turn, say — it must not read
  // and draw the conversation it is deferring.
  if (tab.execution && tab.conversationId && !tab.projectionDeferred) {
    void tab.execution.open(tab.conversationId);
  }
  return tab.execution;
}

/**
 * A tab's end of the projection path.
 *
 * **There is no switch any more.** `projectionChatProviders` gated this one
 * provider at a time until all nine were on it, and by then the list was a
 * lever that could no longer do what it claimed: with the legacy send path
 * gone, removing a provider from it did not revert that provider's flip, it
 * stopped the provider from sending at all. A flag whose only remaining setting
 * is `true` is deleted rather than left as a trap.
 *
 * `null` only where the kernel has not started yet — see below.
 *
 * What it assembles is what only a tab knows — its own column, its own
 * streaming cursor, and the provider ports its runtime was built with. Every
 * one of those is read *late*, through the tab, because a cold tab has no
 * runtime until it first sends and a conversation switch replaces the renderer.
 */
export function createTabProjectionExecution(
  tab: TabData,
  plugin: GrimoirePlugin,
): ChatTabExecution | null {
  const module = providerCatalog().get(tab.providerId);
  if (!module) {
    return null;
  }
  const backendId = module.execution.descriptor.backendId;
  // A tab can be created before the kernel has started — a restored workspace
  // builds its tabs while `loadSettings` is still running — and asking for a
  // composition that does not exist yet throws. **There is no legacy path to
  // fall back to any more**: a tab without one refuses to send, with the
  // message it was already typed into restored to the composer, and resolves on
  // the next attempt because this is asked again every time.
  const composition = chatExecutionOrNull(plugin);
  if (!composition) {
    return null;
  }
  const providerId = tab.providerId;
  return new ChatTabExecution({
    followConversation: conversationId => plugin.followCoreConversation?.(providerId, conversationId, {
      saveAnswer: answer => composition.coordinator.saveBackgroundAnswer(conversationId, answer),
      showTasks: (count, stop) => showCoreTasks(tab, count, stop),
      showWorking: run => showCoreWorking(tab, providerId, run),
      callbacks: () => adapterOf(tab)?.interactionCallbacks() ?? {},
      observeRun: run => observeCoreRun(tab, run, composition.coordinator, conversationId),
      deliverNotice: async text => {
        const input = tab.controllers.inputController;
        if (!input || tab.state.isStreaming) return false;
        await input.sendMessage({ content: text });
        return true;
      },
    }) ?? null,
    composition,
    providerId: tab.providerId,
    backendId,
    surface: {
      state: tab.state,
      // Read through the tab rather than captured: a conversation switch
      // replaces the renderer, and a binding holding the old one would draw
      // into a column that is no longer mounted.
      get renderer() {
        return requireRenderer(tab);
      },
      get stream() {
        return requireStream(tab);
      },
      // Content only. The presenter returns the whole `StreamChunk` union and
      // two normalizers still put framing in it; a turn's shape is what the
      // projection states here, so framing arriving as content would be a
      // second opinion about where this turn begins and ends. Why the emission
      // is still there rather than deleted is written at `isChatContent`.
      presentProviderContent: payload => (
        adapterOf(tab)?.surfacePorts.presentProviderContent?.(payload) ?? []
      ).filter(isChatContent),
      createAssistantMessage: (messageId): ChatMessage => ({
        id: messageId,
        role: 'assistant',
        content: '',
        timestamp: Date.now(),
        toolCalls: [],
        contentBlocks: [],
        responseMetadata: buildAssistantResponseMetadata(
          tab.providerId,
          getTabSettingsSnapshot(tab, plugin),
          {},
        ),
      }),
      describeTerminal: terminal => (
        adapterOf(tab)?.surfacePorts.describeFailure?.(terminal.reason)
        ?? describeRunFailure(terminal.reason)
      ),
      getGreeting: () => tab.controllers.conversationController?.getGreeting() ?? '',
      getProviderId: () => tab.providerId,
      updateQueueIndicator: () => tab.controllers.inputController?.updateQueueIndicator(),
      setTitle: () => undefined,
    },
    turnEncoder: () => adapterOf(tab)?.turnEncoder ?? null,
    // The provider's own dialog, read through the tab for the same reason as
    // the encoder: a cold tab has no runtime until it first sends. Handed to
    // the coordinator rather than driven here, because the question belongs to
    // the conversation and two tabs on one chat must not both present it.
    interactionPresenter: () => adapterOf(tab)?.surfacePorts.interactionPresenter ?? null,
    // The provider's own reading of the turn that just ended, read through the
    // tab for the same reason. It carries the one fact the projection cannot:
    // whether the turn completed a plan, which is what puts the approval on
    // screen — and Codex, the one provider that answers it, was saying so to
    // nobody.
    turnMetadata: () => adapterOf(tab)?.consumeTurnMetadata() ?? null,
    createConversation: async () => {
      // Whatever already bound this tab wins. Title generation creates the
      // conversation before the first turn is sent — that is where the fallback
      // title comes from — and creating a second one here would leave the turn
      // running in a conversation the tab is not showing.
      const existing = tab.conversationId ?? tab.state.currentConversationId;
      if (existing) {
        return existing;
      }
      const conversation = await plugin.createConversation({
        providerId: tab.providerId,
        ...(tab.projectId !== undefined
          ? { projectId: resolveProjectScope(plugin.settings.contextEngine, tab.projectId) }
          : {}),
        ...(tab.service?.getSessionId?.() ? { sessionId: tab.service.getSessionId() as string } : {}),
      });
      tab.conversationId = conversation.id;
      tab.state.currentConversationId = conversation.id;
      return conversation.id;
    },
    nextCommandId: () => `turn-${tab.id}-${Date.now().toString(36)}`,
  });
}

/** How often drawing a run is tried before its answer is kept without it. */
const CORE_DRAW_ATTEMPTS = 3;

/**
 * Draws a run Core began on this tab's thread, and keeps looking until the chat holds it once and
 * whole. The run is Core's: a turn made here only watches it, so showing a thread again never
 * starts it again. `true` once there is nothing left to do.
 */
export function observeCoreRun(
  tab: TabData,
  run: CoreObservedRun,
  coordinator: ChatExecutionCoordinator,
  conversationId: string,
): boolean {
  const id = observedMessageId(run.runId);
  if (run.ownsCompletion) (tab.coreOwnedTurns ??= new Set()).add(id);
  const watched = tab.coreWatchedTurns ??= new Set();
  if (tab.state.isStreaming || tab.state.isSwitchingConversation || tab.state.isCreatingConversation) return false;
  const messages = tab.state.messages;
  const at = messages.findIndex(message => message.id === id);
  const sending = tab.coreSendingTurns ??= new Set();
  const attempts = tab.coreDrawAttempts ??= new Map();
  // Kept without its question, after drawing it failed: nothing more to do.
  if (at < 0 && messages.some(message => message.id === `assistant-core-${run.runId}`)) return true;
  if (at < 0 && watched.has(id)) {
    if (sending.has(id)) return false;
    // The send ended and added nothing, so the run is not in the chat.
    if ((attempts.get(id) ?? 0) < CORE_DRAW_ATTEMPTS) watched.delete(id);
    else if (!run.running) {
      if (!run.output) return true;
      void coordinator.saveBackgroundAnswer(conversationId, {
        messageId: `assistant-core-${run.runId}`,
        text: run.output.split('\n\n\u001e\n\n').join('\n\n'),
        occurredAt: run.createdAtMs,
      }).catch(() => undefined);
    }
    return false;
  }
  if (!watched.has(id)) {
    // A chat closed part way kept only what it had seen: drawn again from the start.
    if (run.running && at >= 0) {
      const after = messages[at + 1]?.role === 'assistant' ? [messages[at + 1].id] : [];
      void coordinator.dropMessages(conversationId, [id, ...after]).catch(() => undefined);
      return false;
    }
    const input = tab.controllers.inputController;
    if (at < 0) {
      if (!input) return false;
      watched.add(id);
      sending.add(id);
      attempts.set(id, (attempts.get(id) ?? 0) + 1);
      const asked = run.display || t('chat.ui.coreTasks.ran');
      void input.sendMessage({
        content: asked,
        skipBuiltInCommandDetection: true,
        turnRequestOverride: {
          text: asked,
          observedRunId: run.runId,
          observedAskedAtMs: run.createdAtMs,
          ...(run.external ? { observedExternalReports: run.external } : {}),
          ...(run.running ? {} : { observedAnsweredAtMs: run.createdAtMs }),
        },
      }).catch(() => undefined).finally(() => sending.delete(id));
      return false;
    }
  }
  if (run.running) return false;
  // A run that failed or was stopped keeps what was seen of it.
  const whole = run.output?.split('\u001e').pop()?.trim().slice(-80);
  if (!whole || !run.output || at < 0) return true;
  const answer = messages[at + 1]?.role === 'assistant' ? messages[at + 1] : undefined;
  const complete = answer?.content.includes(whole) === true;
  // A watcher left behind by a closed chat saves the same answer again, with no question.
  const strays = messages.filter((message, index) => message.role === 'assistant' && message !== answer
    && messages[index - 1]?.role !== 'user' && message.content.includes(whole)).map(message => message.id);
  if (complete && !strays.length) return true;
  void coordinator.dropMessages(conversationId, complete || !answer ? strays : [...strays, answer.id])
    .then(() => complete ? true : coordinator.saveBackgroundAnswer(conversationId, {
      messageId: `assistant-core-${run.runId}`,
      text: run.output!.split('\n\n\u001e\n\n').join('\n\n'),
      occurredAt: run.createdAtMs,
    }))
    .catch(() => undefined);
  return false;
}

/** The line above the composer that says background tasks are running. */
function showCoreTasks(tab: TabData, count: number, stop: () => Promise<void>): void {
  const host = tab.dom.inputContainerEl;
  host.querySelector('.grimoire-core-tasks')?.remove();
  if (!count) return;
  const row = host.createDiv({ cls: 'grimoire-core-tasks' });
  host.prepend(row);
  row.createSpan({ text: t('chat.ui.coreTasks.running', { count }) });
  const button = row.createEl('button', { text: t('chat.ui.coreTasks.stop') });
  button.addEventListener('click', () => {
    button.disabled = true;
    stop().catch(() => {
      button.disabled = false;
      new Notice(t('chat.ui.coreTasks.stopFailed'));
    });
  });
}

/**
 * Says Core is still on a turn this tab is not drawing: one that was running
 * when Obsidian closed, or one that reports a finished task. It stands where a
 * live turn's status does, at the end of the chat column.
 */
function showCoreWorking(tab: TabData, providerId: ProviderId, asked: CoreWorkingRun | null): void {
  const run = asked?.watched && tab.state.isStreaming ? null : asked;
  const host = tab.dom.messagesEl;
  const kind = run?.waiting ? (run.waiting.inboxDown ? 'inbox-down' : 'waiting') : 'working';
  let existing = host.querySelector<HTMLElement>('.grimoire-core-working');
  if (existing && run && existing.getAttribute('data-kind') !== kind) {
    existing.remove();
    existing = null;
  }
  if (existing) {
    // A redraw or a saved answer lands after it; the status stays last.
    if (run && existing !== host.lastElementChild) host.appendChild(existing);
    if (!run) existing.remove();
    return;
  }
  if (!run) return;
  const status = createTurnStatus(host, providerId);
  status.el.addClass('grimoire-core-working');
  status.el.setAttribute('data-kind', kind);
  if (run.waiting) {
    status.el.querySelector('span')?.setText(t(run.waiting.inboxDown
      ? 'chat.ui.coreTasks.waitingInboxDown'
      : 'chat.ui.coreTasks.waiting'));
  }
  const button = status.el.createEl('button', {
    text: t(run.waiting ? 'chat.ui.coreTasks.cancelTask' : 'chat.ui.coreTasks.stop'),
  });
  button.addEventListener('click', () => {
    button.disabled = true;
    run.stop().catch(() => {
      button.disabled = false;
      new Notice(t('chat.ui.coreTasks.stopFailed'));
    });
  });
  // A wait is measured in days, and its reminders are Core's: no clock to run here.
  if (run.waiting) return;
  status.setElapsed(run.startedAtMs);
  const timers = status.el.ownerDocument.defaultView ?? window;
  const tick = timers.setInterval(() => {
    if (!status.el.isConnected) timers.clearInterval(tick);
    else status.setElapsed(run.startedAtMs);
  }, 1000);
}

/**
 * The tab's runtime, or `null` while the tab is cold.
 *
 * **It used to ask by shape.** The field was typed as the frozen `ChatRuntime`,
 * which carries none of what this path needs, so a provider's adapter had to be
 * recognized by two members it happens to have. The seam deletion typed the
 * field as the adapter — all nine compositions build one — so the question is
 * just whether the tab has a runtime.
 */
function adapterOf(tab: TabData): ExecutionChatRuntimeAdapter | null {
  return tab.service;
}

function chatExecutionOrNull(plugin: GrimoirePlugin) {
  try {
    return plugin.getChatExecution();
  } catch {
    return null;
  }
}

function requireRenderer(tab: TabData) {
  const renderer = tab.renderer;
  if (!renderer) {
    throw new Error('This tab has no renderer to draw a turn into.');
  }
  return renderer;
}

function requireStream(tab: TabData) {
  const stream = tab.controllers.streamController;
  if (!stream) {
    throw new Error('This tab has no stream controller to draw a turn with.');
  }
  return stream;
}
