import {
  inboxDeliveryMessage,
  inboxDeliveryWaitsForPerson,
  inboxMarker,
  type InboxTranscriptMessage,
  transcriptHasInboxMarker,
} from '../../../core/inbox/delivery';
import type { InboxStore } from '../../../core/inbox/InboxStore';
import { inboxItemAwaitsDelivery } from '../../../core/inbox/transitions';
import type { InboxDeliveryError, InboxDeliveryState } from '../../../core/inbox/types';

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
    readonly queue: { readonly items: readonly { readonly content: string }[] };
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
  createTab(
    conversationId: string,
    tabId: undefined,
    options: { activate: false; bypassTabLimit: true },
  ): Promise<InboxDeliveryTab | null>;
}

export interface InboxDeliveryView {
  getTabManager(): InboxDeliveryTabManager | null;
}

/** What delivery needs from the plugin. */
export interface InboxDeliveryHost {
  readonly inbox: InboxStore | null;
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
}

export interface InboxDeliveryOptions {
  /** How often a delivery under way looks at the tab. */
  readonly pollMs?: number;
}

export type InboxDeliveryOutcome = InboxDeliveryState | 'none';

const DEFAULT_POLL_MS = 500;

export class InboxDeliverer {
  private readonly inFlight = new Map<string, Promise<InboxDeliveryOutcome>>();
  /** Per conversation, the delivery that is finding or opening its tab now. */
  private readonly opening = new Map<string, Promise<void>>();
  private readonly pollMs: number;
  private disposed = false;

  constructor(private readonly host: InboxDeliveryHost, options: InboxDeliveryOptions = {}) {
    this.pollMs = options.pollMs ?? DEFAULT_POLL_MS;
  }

  /**
   * Delivers the item's answer or dismissal, if it is waiting for one.
   *
   * Two calls for the same item while one runs — a double click, a Retry racing
   * the start-up pass — share the one delivery (§6.3).
   */
  deliver(id: string): Promise<InboxDeliveryOutcome> {
    const running = this.inFlight.get(id);
    if (running) return running;
    const run = this.run(id).finally(() => this.inFlight.delete(id));
    this.inFlight.set(id, run);
    return run;
  }

  /**
   * Once per plugin start: every answer that has not reached its thread is
   * tried again, once (§6.3). One whose send a restart cut off is checked in
   * the transcript first; it is sent again only when the marker is not there.
   * One that could not be checked waits for a person's Retry, at this start
   * and every later one: the transcript that could not be read usually still
   * cannot, and sending on would be a guess toward a second send.
   */
  async deliverWaiting(): Promise<void> {
    const store = this.host.inbox;
    if (!store?.isReady()) return;
    const waiting = store.entries()
      .map(entry => entry.item)
      .filter(item => inboxItemAwaitsDelivery(item) && !inboxDeliveryWaitsForPerson(item))
      .sort((a, b) => (a.answer?.answeredAt ?? a.createdAt) - (b.answer?.answeredAt ?? b.createdAt));
    for (const item of waiting) {
      if (this.disposed) return;
      await this.deliver(item.id);
    }
  }

  /** Stops watching. A delivery left `delivering` is settled at the next start. */
  dispose(): void {
    this.disposed = true;
  }

  private async run(id: string): Promise<InboxDeliveryOutcome> {
    const store = this.host.inbox;
    const item = store?.get(id);
    if (!store || !item || !inboxItemAwaitsDelivery(item)) return item?.delivery?.state ?? 'none';
    const conversationId = item.origin.conversationId;

    if (item.delivery?.state === 'delivering') {
      // Not this session's (it would hold the lock), so a restart cut it off.
      const settled = await this.settleInterrupted(store, id, conversationId);
      if (settled) return settled;
    }

    if (!this.host.isProviderEnabled(item.origin.providerId)) {
      return this.fail(store, id, 'provider-off');
    }

    // One delivery at a time per conversation, from looking for its tab until
    // the send has begun: two items of one thread answered together would
    // otherwise both find it closed and mount it twice (§2).
    const started = await this.oneAtATime(conversationId, () => this.begin(store, id, conversationId));
    if (!('tab' in started)) return started.outcome;
    return this.watch(store, id, started.tab, started.sending);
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

  /** Finds or opens the tab, binds it, and starts the send. */
  private async begin(
    store: InboxStore,
    id: string,
    conversationId: string,
  ): Promise<{ tab: InboxDeliveryTab; sending: Promise<void> } | { outcome: InboxDeliveryOutcome }> {
    const located = await this.locateTab(conversationId);
    if (located === 'gone') {
      await store.skipDelivery(id);
      return { outcome: 'skipped' };
    }
    if (!located) return { outcome: await this.fail(store, id, 'no-tab') };
    const tab = located;

    if (tab.state.currentConversationId !== conversationId) {
      // A tab opened without the focus — resumed here, or restored at start and
      // never shown — has not loaded its conversation, and a send from it would
      // not continue the provider's session. Showing it is what loads it;
      // this does the loading without showing it.
      try {
        await tab.controllers.conversationController?.switchTo(conversationId);
      } catch (error) {
        return { outcome: await this.fail(store, id, 'not-bound', error) };
      }
      if (tab.state.currentConversationId !== conversationId) {
        return { outcome: await this.fail(store, id, 'not-bound') };
      }
    }

    if (transcriptHasInboxMarker(tab.state.messages, id)) {
      await store.markDelivered(id);
      return { outcome: 'delivered' };
    }
    const input = tab.controllers.inputController;
    if (!input || tab.state.isSwitchingConversation || tab.state.isCreatingConversation) {
      return { outcome: await this.fail(store, id, 'no-input') };
    }

    const begun = await store.beginDelivery(id);
    if (!begun.ok) return { outcome: store.get(id)?.delivery?.state ?? 'none' };
    const sending = input.sendMessage({ content: inboxDeliveryMessage(begun.item) });
    // `watch` reads how it ended; this only keeps a rejection on the way there from going unhandled.
    sending.catch(() => undefined);
    return { tab, sending };
  }

  /**
   * The transcript decides a send a restart cut off: the marker there means it
   * arrived. Not there in a transcript that loaded completely means it did not,
   * and it is sent again. A transcript that could not be read settles nothing,
   * and a person decides — never a guess toward a second send.
   */
  private async settleInterrupted(
    store: InboxStore,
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
    const manager = this.host.getAllViews()
      .map(view => view.getTabManager())
      .find((candidate): candidate is InboxDeliveryTabManager => candidate !== null);
    if (!manager) return null;
    return manager.createTab(conversationId, undefined, { activate: false, bypassTabLimit: true });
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
   * watch waits as long as it is queued or a turn is going in.
   */
  private async watch(
    store: InboxStore,
    id: string,
    tab: InboxDeliveryTab,
    sending: Promise<void>,
  ): Promise<InboxDeliveryOutcome> {
    let settled = false;
    let failure: unknown = null;
    sending.then(
      () => { settled = true; },
      (error: unknown) => { settled = true; failure = error ?? new Error('send failed'); },
    );
    const marker = inboxMarker(id);
    for (;;) {
      await this.pause();
      if (transcriptHasInboxMarker(tab.state.messages, id)) {
        await store.markDelivered(id);
        return 'delivered';
      }
      // Left as `delivering`: the next start reads the transcript.
      if (this.disposed) return 'delivering';
      if (!this.isTabOpen(tab)) return this.fail(store, id, 'closed');
      if (!settled) continue;
      if (failure) return this.fail(store, id, 'send-failed', failure);
      const queued = tab.state.queue.items.some(item => item.content.includes(marker));
      if (!queued && !tab.state.isStreaming) return this.fail(store, id, 'not-taken');
    }
  }

  private pause(): Promise<void> {
    return new Promise(resolve => window.setTimeout(resolve, this.pollMs));
  }

  private async fail(
    store: InboxStore,
    id: string,
    kind: InboxDeliveryError,
    error?: unknown,
  ): Promise<InboxDeliveryOutcome> {
    if (error !== undefined) this.host.reportError?.(id, kind, error);
    await store.markDeliveryFailed(id, kind);
    return store.get(id)?.delivery?.state ?? 'failed';
  }
}
