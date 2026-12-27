import {
  inboxAskBackMessage,
  inboxBatchMessage,
  inboxDeliveryErrorCode,
  inboxDeliveryWaitsForPerson,
  type InboxTranscriptMessage,
  textCarriesInboxAnswer,
  transcriptHasInboxMarker,
} from '../../../core/inbox/delivery';
import { heldInboxItems, inboxDeliveryIsHeld, threadHasOpenInboxItems } from '../../../core/inbox/held';
import type { InboxBackend } from '../../../core/inbox/InboxBackend';
import { inboxItemAwaitsDelivery } from '../../../core/inbox/transitions';
import type { InboxDeliveryError, InboxDeliveryState, InboxItem } from '../../../core/inbox/types';
import { INBOX_LIMITS } from '../../../core/inbox/validation';
import { type BindOutcome, bindTabToConversation } from '../tabs/bindTabToConversation';

/**
 * Puts the person's answer into the conversation that asked
 * (`docs/inbox-design.md` §6).
 *
 * Where to: the tab that has the conversation open, in this view or another;
 * otherwise the conversation is reopened in a tab that does not take the focus
 * (§6.2). What counts as delivered is read from the tab's transcript, not from
 * `sendMessage` resolving: that resolves at the end of a whole turn on an idle
 * tab, right after queuing on a working one, and having done nothing while a
 * tab loads its conversation (the step-3 probe). So the attempt is written
 * before the send, and "delivered" when a user message carrying
 * `[Grimoire inbox <id>]` is in the transcript (§6.3).
 */

/** The part of a chat tab delivery uses. `TabData` fits it. */
export interface InboxDeliveryTab {
  readonly id: string;
  readonly conversationId: string | null;
  readonly state: {
    readonly currentConversationId: string | null;
    readonly messages: readonly InboxTranscriptMessage[];
    readonly queue: {
      readonly items: readonly { readonly content: string }[];
      /** Held after a failed or stopped turn until the person presses Resume (`MessageQueue`). */
      readonly isPaused?: boolean;
    };
    readonly isStreaming: boolean;
    readonly isSwitchingConversation: boolean;
    readonly isCreatingConversation: boolean;
  };
  readonly controllers: {
    readonly inputController: { sendMessage(options: { content: string }): Promise<void> } | null;
    readonly conversationController: { switchTo(id: string): Promise<void> } | null;
  };
}

export interface InboxDeliveryTabManager {
  getAllTabs(): readonly InboxDeliveryTab[];
  /**
   * The conversation's tab, opened without showing it when no view has it, as
   * an opening of it (`TabManager.openForInbox`): it waits for an opening or a
   * mounting of it under way in any view rather than mounting it beside that
   * (§2). `null` when none could be opened within the opening's limit.
   */
  openForInbox(conversationId: string): Promise<InboxDeliveryTab | null>;
  /**
   * Resolves once no opening or mounting of the conversation is under way in
   * any view, with whether a tab holds it then (`TabManager.whenOpeningEnds`).
   * Without it, a delivery that gave up at the limit waits for a person.
   */
  whenOpeningEnds?(conversationId: string): Promise<boolean>;
}

export interface InboxDeliveryView {
  getTabManager(): InboxDeliveryTabManager | null;
}

/** What delivery needs from the plugin. */
export interface InboxDeliveryHost {
  readonly inbox: InboxBackend | null;
  getAllViews(): readonly InboxDeliveryView[];
  findConversationAcrossViews(conversationId: string): { view: InboxDeliveryView; tabId: string } | null;
  getConversationById(id: string): Promise<{ readonly messages: readonly InboxTranscriptMessage[] } | null>;
  /** What happened when the conversation's transcript was last loaded; `complete` is the only sure reading. */
  getHistoryHydration(id: string): { readonly outcome: string } | undefined;
  /** Reveals the chat view, creating one where the settings place it when none is open (§6.2). */
  activateView(): Promise<void>;
  /** Resolves once every chat view has finished bringing back the tabs it had. */
  whenChatViewsReady(): Promise<void>;
  /**
   * Loads every chat view Obsidian has deferred (a view in the background is
   * not loaded until it is shown, so its tabs are not open and it is not among
   * `getAllViews()`), without showing it, and resolves once each has brought
   * back its tabs.
   */
  loadChatViews(): Promise<void>;
  isProviderEnabled(providerId: string): boolean;
  /**
   * What an error said, for the debug log. The record keeps only the kind
   * (`InboxDeliveryError`): an error's text is in no one's language, and may
   * be long.
   */
  reportError?(id: string, kind: InboxDeliveryError, error: unknown): void;
  /** Which deliveries wait in a paused queue changed (`waitsInPausedQueue`); the rows redraw. */
  onPausedQueueChange?(): void;
}

export interface InboxDeliveryOptions {
  /** How often a delivery under way looks at the tab. */
  readonly pollMs?: number;
}

export type InboxDeliveryOutcome = InboxDeliveryState | 'none';

/**
 * Why a question asked back did not go (§6.7). Nothing was sent or kept; the
 * person's text stays in the field.
 */
export type InboxAskBackError = 'not-open' | 'invalid' | 'provider-off' | 'gone' | 'no-tab' | 'not-bound' | 'no-input';

export type InboxAskBackOutcome = { readonly ok: true } | { readonly ok: false; readonly reason: InboxAskBackError };

const DEFAULT_POLL_MS = 500;

export class InboxDeliverer {
  private readonly inFlight = new Map<string, Promise<InboxDeliveryOutcome>>();
  /** Per conversation, the delivery that is finding or opening its tab now. */
  private readonly opening = new Map<string, Promise<void>>();
  private readonly pollMs: number;
  /** Items whose message waits in a chat queue that is paused. In memory: only a running watch knows it. */
  private readonly inPausedQueue = new Set<string>();
  /**
   * Items whose delivery ended `no-tab` because the opening of their
   * conversation did not end within its limit, waiting for it to end to be
   * tried once more (T-109). In memory, as the wait is.
   */
  private readonly awaitingOpening = new Set<string>();
  /** Items being delivered as that one more try: a `no-tab` there waits for a person. */
  private readonly retrying = new Set<string>();
  private disposed = false;

  constructor(private readonly host: InboxDeliveryHost, options: InboxDeliveryOptions = {}) {
    this.pollMs = options.pollMs ?? DEFAULT_POLL_MS;
  }

  /**
   * Delivers the item's answer or dismissal, if it is waiting for one: alone,
   * as the §6.1 message. A held answer goes too — this is *Send now* (§6.6).
   *
   * Two calls for the same item while one runs — a double click, a Retry racing
   * the start-up pass, a Send now racing the thread's batch — share the one
   * delivery (§6.3).
   */
  deliver(id: string): Promise<InboxDeliveryOutcome> {
    const running = this.inFlight.get(id);
    if (running) return running;
    const run = this.run(id).finally(() => this.inFlight.delete(id));
    this.inFlight.set(id, run);
    return run;
  }

  /**
   * Sends every held answer of the thread as one message (§6.6). An answer
   * another delivery already holds is left to it.
   */
  async sendHeld(conversationId: string): Promise<void> {
    const store = this.host.inbox;
    if (!store?.isReady()) return;
    const ids = heldInboxItems(store.entries().map(entry => entry.item), conversationId)
      .map(item => item.id)
      .filter(id => !this.inFlight.has(id) && store.deliversHere?.(id) !== false);
    if (ids.length === 0) return;
    if (ids.length === 1) {
      await this.deliver(ids[0]);
      return;
    }
    // Every item of the batch is locked before the first await, so a Send
    // now or a Retry of one of them shares it.
    const batch = this.runMany(store, conversationId, ids);
    for (const id of ids) {
      const mine = batch.then(outcomes => outcomes.get(id) ?? 'none').finally(() => {
        if (this.inFlight.get(id) === mine) this.inFlight.delete(id);
      });
      this.inFlight.set(id, mine);
    }
    await batch;
  }

  /**
   * The thread has nothing open left — its last item was answered, dismissed
   * or withdrawn — so what is held for it goes now, together (§6.6).
   */
  async sendHeldIfAllAnswered(conversationId: string, excludingItemId?: string): Promise<void> {
    const store = this.host.inbox;
    if (!store?.isReady()) return;
    if (threadHasOpenInboxItems(store.entries().map(entry => entry.item), conversationId, excludingItemId)) return;
    await this.sendHeld(conversationId);
  }

  /**
   * Once per plugin start: every answer that has not reached its thread is
   * tried again, once (§6.3). One whose send a restart cut off is checked in
   * the transcript first; it is sent again only when the marker is not there.
   * One that could not be checked waits for a person's Retry, at this start
   * and every later one: the transcript that could not be read usually still
   * cannot, and sending on would be a guess toward a second send. A held
   * answer waits for the person too: it was never sent (§6.6). So does a
   * failure the shared retry rules leave to a person (the provider turned off,
   * or five attempts). This is the only automatic retry: the shared back-off
   * times (`isRetryDue`) are not used, so nothing is sent twice.
   */
  async deliverWaiting(): Promise<void> {
    const store = this.host.inbox;
    if (!store?.isReady()) return;
    const waiting = store.entries()
      .map(entry => entry.item)
      .filter(item => inboxItemAwaitsDelivery(item)
        && !inboxDeliveryWaitsForPerson(item)
        && !inboxDeliveryIsHeld(item))
      .sort((a, b) => (a.answer?.answeredAt ?? a.createdAt) - (b.answer?.answeredAt ?? b.createdAt));
    for (const item of waiting) {
      if (this.disposed) return;
      await this.deliver(item.id);
    }
  }

  /**
   * The person's question about an open item, to the thread that asked it
   * (§6.7). Sent at once and alone: it is asked so that the person can answer,
   * so it is never held, and what is held for the thread does not go with it.
   * The item stays open and gets no delivery. The question is kept on the item
   * once the tab has it; from there it is any message the person sends —
   * queued behind a working turn, or in a paused queue until Resume — and
   * nothing watches the transcript for it or sends it twice.
   */
  async askBack(id: string, question: string): Promise<InboxAskBackOutcome> {
    const store = this.host.inbox;
    const item = store?.isReady() ? store.get(id) : undefined;
    if (!store || !item || item.status !== 'open') return { ok: false, reason: 'not-open' };
    const text = question.trim();
    if (!text || text.length > INBOX_LIMITS.clarification) return { ok: false, reason: 'invalid' };
    if (!this.host.isProviderEnabled(item.origin.providerId)) return { ok: false, reason: 'provider-off' };
    const conversationId = item.origin.conversationId;
    // In the conversation's turn, as an answer's delivery is: two would otherwise mount it twice.
    return this.oneAtATime(conversationId, async (): Promise<InboxAskBackOutcome> => {
      const located = await this.locateTab(conversationId);
      if (located === 'gone') return { ok: false, reason: 'gone' };
      if (!located) return { ok: false, reason: 'no-tab' };
      if (!(await this.bind(located, conversationId)).ok) return { ok: false, reason: 'not-bound' };
      const input = located.controllers.inputController;
      if (!input || located.state.isSwitchingConversation || located.state.isCreatingConversation) {
        return { ok: false, reason: 'no-input' };
      }
      const recorded = await store.recordAskBack(id, text);
      if (!recorded.ok) return { ok: false, reason: recorded.reason === 'invalid' ? 'invalid' : 'not-open' };
      const sending = input.sendMessage({ content: inboxAskBackMessage(recorded.item, text) });
      sending.catch((error: unknown) => this.host.reportError?.(id, 'send-failed', error));
      return { ok: true };
    });
  }

  /**
   * Whether the item's message waits in a chat queue that is paused — after a
   * failed turn, a Stop, or its own turn failing as it began (T-033). It stays
   * `delivering`: the queue sends it when the person presses Resume, and it is
   * neither failed nor sent again. Removed from the queue, it ends `not-taken`.
   */
  waitsInPausedQueue(id: string): boolean {
    return this.inPausedQueue.has(id);
  }

  /** Stops watching. A delivery left `delivering` is settled at the next start. */
  dispose(): void {
    this.disposed = true;
  }

  private async run(id: string): Promise<InboxDeliveryOutcome> {
    const store = this.host.inbox;
    const item = store?.get(id);
    if (!store || !item || !inboxItemAwaitsDelivery(item)) return item?.delivery?.state ?? 'none';
    // Another vault's answer: not finding its conversation here says nothing about it.
    if (store.deliversHere?.(id) === false) return item.delivery?.state ?? 'none';
    const conversationId = item.origin.conversationId;

    if (item.delivery?.state === 'delivering') {
      // Not this session's (it would hold the lock), so a restart cut it off.
      const settled = await this.settleInterrupted(store, id, conversationId);
      if (settled) return settled;
    }

    const outcomes = await this.runMany(store, conversationId, [id]);
    return outcomes.get(id) ?? 'none';
  }

  /**
   * One delivery of one or more items of one conversation, as one message.
   * Each item keeps its own record: begun before the send, settled by its own
   * marker.
   */
  private async runMany(
    store: InboxBackend,
    conversationId: string,
    ids: readonly string[],
  ): Promise<Map<string, InboxDeliveryOutcome>> {
    const outcomes = new Map<string, InboxDeliveryOutcome>();
    const providerId = store.get(ids[0])?.origin.providerId;
    if (providerId !== undefined && !this.host.isProviderEnabled(providerId)) {
      return this.failAll(store, ids, 'provider-off', undefined, outcomes);
    }

    // One delivery at a time per conversation, from looking for its tab until
    // the send has begun: two items of one thread answered together would
    // otherwise both find it closed and mount it twice (§2).
    const started = await this.oneAtATime(conversationId, () => this.begin(store, ids, conversationId, outcomes));
    if (!started) return outcomes;
    return this.watch(store, started.ids, started.tab, started.sending, outcomes);
  }

  private async oneAtATime<T>(conversationId: string, work: () => Promise<T>): Promise<T> {
    const before = this.opening.get(conversationId);
    const mine = (before ?? Promise.resolve()).then(work);
    const settled = mine.then(() => undefined, () => undefined);
    this.opening.set(conversationId, settled);
    try {
      return await mine;
    } finally {
      if (this.opening.get(conversationId) === settled) this.opening.delete(conversationId);
    }
  }

  /**
   * Finds or opens the tab, binds it, and starts the send. What ends here is in
   * `outcomes`; what was sent is returned, to be watched.
   */
  private async begin(
    store: InboxBackend,
    ids: readonly string[],
    conversationId: string,
    outcomes: Map<string, InboxDeliveryOutcome>,
  ): Promise<{ tab: InboxDeliveryTab; ids: string[]; sending: Promise<void> } | null> {
    const located = await this.locateTab(conversationId);
    if (located === 'gone') {
      for (const id of ids) {
        await store.skipDelivery(id);
        outcomes.set(id, 'skipped');
      }
      return null;
    }
    if (!located) {
      await this.failAll(store, ids, 'no-tab', undefined, outcomes);
      this.tryAgainOnceOpened(conversationId, ids.filter(id => !this.retrying.has(id)));
      return null;
    }
    const tab = located;

    const bound = await this.bind(tab, conversationId);
    if (!bound.ok) {
      await this.failAll(store, ids, 'not-bound', bound.error, outcomes);
      return null;
    }

    const unsent: string[] = [];
    for (const id of ids) {
      if (transcriptHasInboxMarker(tab.state.messages, id)) {
        await store.markDelivered(id);
        outcomes.set(id, 'delivered');
      } else {
        unsent.push(id);
      }
    }
    if (unsent.length === 0) return null;
    const input = tab.controllers.inputController;
    if (!input || tab.state.isSwitchingConversation || tab.state.isCreatingConversation) {
      await this.failAll(store, unsent, 'no-input', undefined, outcomes);
      return null;
    }

    const begun: InboxItem[] = [];
    for (const id of unsent) {
      const result = await store.beginDelivery(id);
      if (result.ok) begun.push(result.item);
      else outcomes.set(id, store.get(id)?.delivery?.state ?? 'none');
    }
    if (begun.length === 0) return null;
    const sending = input.sendMessage({ content: inboxBatchMessage(begun) });
    // `watch` reads how it ended; this only keeps a rejection on the way there from going unhandled.
    sending.catch(() => undefined);
    return { tab, ids: begun.map(item => item.id), sending };
  }

  /**
   * A delivery that found no tab — usually an opening or mounting of the
   * conversation that did not end within the limit — is tried once more when
   * that ends with a tab (T-109). Through `deliver`, so a person's Retry or the
   * start-up pass at the same moment shares the one delivery, and only an item
   * still failed `no-tab` goes: one a person retried meanwhile is left as it
   * is. The one more try does not wait again: a second `no-tab`, or an opening
   * that gave no tab, stays failed for a person's Retry.
   */
  private tryAgainOnceOpened(conversationId: string, ids: readonly string[]): void {
    const fresh = ids.filter(id => !this.awaitingOpening.has(id));
    if (fresh.length === 0 || this.disposed) return;
    const manager = this.firstTabManager();
    if (!manager?.whenOpeningEnds) return;
    for (const id of fresh) this.awaitingOpening.add(id);
    void manager.whenOpeningEnds(conversationId)
      .catch(() => false)
      .then(async opened => {
        for (const id of fresh) this.awaitingOpening.delete(id);
        if (!opened) return;
        for (const id of fresh) {
          if (this.disposed) return;
          const item = this.host.inbox?.get(id);
          if (item?.delivery?.state !== 'failed' || inboxDeliveryErrorCode(item.delivery.lastError) !== 'no-tab') continue;
          this.retrying.add(id);
          try {
            await this.deliver(id);
          } catch (error) {
            this.host.reportError?.(id, 'no-tab', error);
          } finally {
            this.retrying.delete(id);
          }
        }
      });
  }

  private firstTabManager(): InboxDeliveryTabManager | null {
    return this.host.getAllViews()
      .map(view => view.getTabManager())
      .find((candidate): candidate is InboxDeliveryTabManager => candidate !== null) ?? null;
  }

  /** Loads the conversation into the tab without showing it (`bindTabToConversation`). */
  private bind(tab: InboxDeliveryTab, conversationId: string): Promise<BindOutcome> {
    return bindTabToConversation(tab, conversationId);
  }

  /**
   * The transcript decides a send a restart cut off: the marker there means it
   * arrived. Not there in a transcript that loaded completely means it did not,
   * and it is sent again. A transcript that could not be read settles nothing,
   * and a person decides — never a guess toward a second send.
   */
  private async settleInterrupted(
    store: InboxBackend,
    id: string,
    conversationId: string,
  ): Promise<InboxDeliveryOutcome | null> {
    const conversation = await this.host.getConversationById(conversationId);
    if (!conversation) {
      await store.skipDelivery(id);
      return 'skipped';
    }
    const open = this.findOpenTab(conversationId);
    if (transcriptHasInboxMarker(conversation.messages, id)
      || (open && transcriptHasInboxMarker(open.state.messages, id))) {
      await store.markDelivered(id);
      return 'delivered';
    }
    if (this.host.getHistoryHydration(conversationId)?.outcome !== 'complete') {
      return this.fail(store, id, 'unreadable');
    }
    // Not there: the interrupted attempt becomes a failed one, which may begin again.
    await store.markDeliveryFailed(id, 'interrupted');
    return null;
  }

  private findOpenTab(conversationId: string): InboxDeliveryTab | null {
    for (const view of this.host.getAllViews()) {
      const tab = view.getTabManager()?.getAllTabs().find(candidate => (
        (candidate.state.currentConversationId ?? candidate.conversationId) === conversationId
      ));
      if (tab) return tab;
    }
    return null;
  }

  /**
   * §6.2, in order: an open tab, the tab another view has it in, or a resumed
   * one. A chat view Obsidian deferred is loaded before resuming: the
   * conversation may be one of the tabs it brings back, and a conversation is
   * mounted once (§2).
   */
  private async locateTab(conversationId: string): Promise<InboxDeliveryTab | 'gone' | null> {
    const mounted = this.findMountedTab(conversationId);
    if (mounted) return mounted;
    if (!await this.host.getConversationById(conversationId)) return 'gone';
    await this.host.loadChatViews();
    const loaded = this.findMountedTab(conversationId);
    if (loaded) return loaded;
    await this.host.activateView();
    // A view revealed just now may still be restoring its tabs, and this
    // conversation may be one of them: a conversation is mounted once.
    await this.host.whenChatViewsReady();
    const restored = this.findOpenTab(conversationId);
    if (restored) return restored;
    const manager = this.firstTabManager();
    if (!manager) return null;
    // An opening of it under way, or a view mounting it, gives its tab; one
    // that has not within the limit ends this delivery `no-tab`, kept for Retry.
    return manager.openForInbox(conversationId);
  }

  private findMountedTab(conversationId: string): InboxDeliveryTab | null {
    const open = this.findOpenTab(conversationId);
    if (open) return open;
    const across = this.host.findConversationAcrossViews(conversationId);
    if (!across) return null;
    return across.view.getTabManager()?.getAllTabs().find(candidate => candidate.id === across.tabId) ?? null;
  }

  private isTabOpen(tab: InboxDeliveryTab): boolean {
    return this.host.getAllViews().some(view => view.getTabManager()?.getAllTabs().includes(tab) ?? false);
  }

  /**
   * Watches the tab until the message is in its transcript, or cannot get
   * there. A working tab holds it in its queue until the turn ends, so the
   * watch waits as long as it is queued or a turn is going in. The items of
   * one message arrive together; each is settled by its own marker.
   */
  private async watch(
    store: InboxBackend,
    ids: readonly string[],
    tab: InboxDeliveryTab,
    sending: Promise<void>,
    outcomes: Map<string, InboxDeliveryOutcome>,
  ): Promise<Map<string, InboxDeliveryOutcome>> {
    let settled = false;
    let failure: unknown = null;
    sending.then(
      () => { settled = true; },
      (error: unknown) => { settled = true; failure = error ?? new Error('send failed'); },
    );
    // Every item of the message carries its marker; the first finds it in the
    // queue. A question asked back carries it too, and is not this message (§6.7).
    const first = ids[0];
    let waiting = [...ids];
    try {
      for (;;) {
        await this.pause();
        const arrived = waiting.filter(id => transcriptHasInboxMarker(tab.state.messages, id));
        for (const id of arrived) {
          await store.markDelivered(id);
          outcomes.set(id, 'delivered');
        }
        waiting = waiting.filter(id => !arrived.includes(id));
        if (waiting.length === 0) return outcomes;
        // Left as `delivering`: the next start reads the transcript.
        if (this.disposed) {
          for (const id of waiting) outcomes.set(id, 'delivering');
          return outcomes;
        }
        if (!this.isTabOpen(tab)) return await this.failAll(store, waiting, 'closed', undefined, outcomes);
        if (!settled) continue;
        if (failure) return await this.failAll(store, waiting, 'send-failed', failure, outcomes);
        const queued = tab.state.queue.items.some(item => textCarriesInboxAnswer(item.content, first));
        if (!queued && !tab.state.isStreaming) {
          return await this.failAll(store, waiting, 'not-taken', undefined, outcomes);
        }
        // Queued in a paused queue: it goes on Resume, or ends `not-taken` if
        // the person removes it. Nothing to do but say so on the row (T-033).
        this.setInPausedQueue(waiting, queued && tab.state.queue.isPaused === true);
      }
    } finally {
      this.setInPausedQueue(ids, false);
    }
  }

  private setInPausedQueue(ids: readonly string[], paused: boolean): void {
    let changed = false;
    for (const id of ids) {
      if (this.inPausedQueue.has(id) === paused) continue;
      if (paused) this.inPausedQueue.add(id);
      else this.inPausedQueue.delete(id);
      changed = true;
    }
    if (changed) this.host.onPausedQueueChange?.();
  }

  private pause(): Promise<void> {
    return new Promise(resolve => window.setTimeout(resolve, this.pollMs));
  }

  private async failAll(
    store: InboxBackend,
    ids: readonly string[],
    kind: InboxDeliveryError,
    error: unknown,
    outcomes: Map<string, InboxDeliveryOutcome>,
  ): Promise<Map<string, InboxDeliveryOutcome>> {
    for (const id of ids) outcomes.set(id, await this.fail(store, id, kind, error));
    return outcomes;
  }

  private async fail(
    store: InboxBackend,
    id: string,
    kind: InboxDeliveryError,
    error?: unknown,
  ): Promise<InboxDeliveryOutcome> {
    if (error !== undefined) this.host.reportError?.(id, kind, error);
    await store.markDeliveryFailed(id, kind);
    return store.get(id)?.delivery?.state ?? 'failed';
  }
}
