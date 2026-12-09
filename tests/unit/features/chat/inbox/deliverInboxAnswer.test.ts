import { createDurableInMemoryVaultAdapter } from '@test/helpers/inMemoryVaultAdapter';

import { VaultDurableStorage } from '@/app/storage/VaultDurableStorage';
import { inboxAskBackMessage, inboxBatchMessage, inboxMarker } from '@/core/inbox/delivery';
import { InboxStore } from '@/core/inbox/InboxStore';
import type { InboxDeliveryError, InboxOrigin } from '@/core/inbox/types';
import {
  InboxDeliverer,
  type InboxDeliveryHost,
  type InboxDeliveryTab,
  type InboxDeliveryTabManager,
} from '@/features/chat/inbox/deliverInboxAnswer';

const TODAY = '2026-12-08';

/** How the first build of step 3 wrote the reason, before reasons became codes. */
const LEGACY_UNREADABLE = 'A send was cut off by a restart, and the conversation could not be read to see whether it arrived. '
  + 'Retry only if it did not.';

interface Message { role: string; content: string }

interface FakeTab extends InboxDeliveryTab {
  conversationId: string | null;
  state: {
    currentConversationId: string | null;
    messages: Message[];
    queue: { items: { content: string }[]; isPaused?: boolean; pauseReason?: 'failed' | 'cancelled' | null };
    isStreaming: boolean;
    isSwitchingConversation: boolean;
    isCreatingConversation: boolean;
  };
  controllers: {
    inputController: { sendMessage: jest.Mock<Promise<void>, [{ content: string }]> };
    conversationController: { switchTo: jest.Mock<Promise<void>, [string]> };
  };
}

/** Conversations as the vault holds them; a send that lands is written here too. */
type Conversations = Map<string, { messages: Message[] }>;

function fakeTab(conversations: Conversations, conversationId: string, options: { bound?: boolean } = {}): FakeTab {
  const tab: FakeTab = {
    id: `tab-${conversationId}`,
    conversationId,
    state: {
      currentConversationId: options.bound === false ? null : conversationId,
      messages: options.bound === false ? [] : [...(conversations.get(conversationId)?.messages ?? [])],
      queue: { items: [] },
      isStreaming: false,
      isSwitchingConversation: false,
      isCreatingConversation: false,
    },
    controllers: {
      inputController: {
        // What the probe found: a working tab queues; an idle one takes a turn,
        // whose question is in the transcript once it is durable.
        sendMessage: jest.fn(async ({ content }: { content: string }) => {
          if (tab.state.isStreaming) {
            tab.state.queue.items.push({ content });
            return;
          }
          const message = { role: 'user', content };
          tab.state.messages.push(message);
          conversations.get(conversationId)?.messages.push(message);
        }),
      },
      conversationController: {
        switchTo: jest.fn(async (id: string) => {
          tab.state.currentConversationId = id;
          tab.state.messages = [...(conversations.get(id)?.messages ?? [])];
        }),
      },
    },
  };
  return tab;
}

function fakeManager(conversations: Conversations, tabs: FakeTab[] = []) {
  const manager: InboxDeliveryTabManager & { tabs: FakeTab[]; openForInbox: jest.Mock; whenOpeningEnds?: jest.Mock } = {
    tabs,
    getAllTabs: () => manager.tabs,
    openForInbox: jest.fn(async (conversationId: string) => {
      const tab = fakeTab(conversations, conversationId, { bound: false });
      manager.tabs.push(tab);
      return tab;
    }),
  };
  return manager;
}

async function setup(options: { tabs?: FakeTab[]; conversations?: string[] } = {}) {
  const adapter = createDurableInMemoryVaultAdapter();
  let ids = 0;
  const store = new InboxStore(new VaultDurableStorage(adapter), { newId: () => `item-${ids++}` });
  await store.load();
  const conversations: Conversations = new Map(
    (options.conversations ?? ['conv-dev']).map(id => [id, { messages: [] }]),
  );
  const manager = fakeManager(conversations, options.tabs ?? []);
  const views: { getTabManager: () => InboxDeliveryTabManager | null }[] = [{ getTabManager: () => manager }];
  const enabled = new Set(['claude']);
  const host: InboxDeliveryHost & {
    activateView: jest.Mock; loadChatViews: jest.Mock; reportError: jest.Mock; onPausedQueueChange: jest.Mock;
  } = {
    inbox: store,
    getAllViews: () => views,
    findConversationAcrossViews: () => null,
    getConversationById: async id => conversations.get(id) ?? null,
    getHistoryHydration: () => ({ outcome: 'complete' }),
    activateView: jest.fn(async () => undefined),
    whenChatViewsReady: async () => undefined,
    loadChatViews: jest.fn(async () => undefined),
    isProviderEnabled: id => enabled.has(id),
    reportError: jest.fn(),
    onPausedQueueChange: jest.fn(),
  };
  const deliverer = new InboxDeliverer(host, { pollMs: 1 });
  return { adapter, store, conversations, manager, views, host, enabled, deliverer };
}

const origin: InboxOrigin = { conversationId: 'conv-dev', providerId: 'claude', threadTitle: 'Developer' };

async function answered(store: InboxStore, question = 'Which retry policy?', from: InboxOrigin = origin): Promise<string> {
  const registered = await store.register(
    { kind: 'decision', question, options: [{ label: 'Retry 3x' }, { label: 'Never' }] },
    from,
    TODAY,
  );
  if (!registered.ok) throw new Error(registered.message);
  await store.answer(registered.id, { optionId: 'a' });
  return registered.id;
}

function markerCount(messages: readonly Message[], id: string): number {
  return messages.filter(message => message.content.includes(inboxMarker(id))).length;
}

describe('delivering an answer (docs/inbox-design.md §6.2)', () => {
  it('sends to the open tab of the conversation, once, and records it delivered', async () => {
    const conversations: Conversations = new Map([['conv-dev', { messages: [] }]]);
    const tab = fakeTab(conversations, 'conv-dev');
    const env = await setup({ tabs: [tab] });
    env.conversations.set('conv-dev', conversations.get('conv-dev')!);
    const id = await answered(env.store);

    await expect(env.deliverer.deliver(id)).resolves.toBe('delivered');

    expect(tab.controllers.inputController.sendMessage).toHaveBeenCalledTimes(1);
    expect(tab.controllers.inputController.sendMessage.mock.calls[0][0].content).toBe(
      `${inboxMarker(id)} User's answer/choice to your question "Which retry policy?":\nChosen: Retry 3x`,
    );
    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'delivered', attempts: 1 });
    expect(env.host.activateView).not.toHaveBeenCalled();
  });

  it('uses the tab another view has the conversation in', async () => {
    const env = await setup();
    const other = fakeManager(env.conversations, [fakeTab(env.conversations, 'conv-dev')]);
    // Not found by the scan of views (it is a view this window does not list),
    // only by the cross-view lookup the chat uses to mount a conversation once.
    env.host.findConversationAcrossViews = () => ({ view: { getTabManager: () => other }, tabId: 'tab-conv-dev' });
    env.views.push({ getTabManager: () => other });
    const id = await answered(env.store);

    await expect(env.deliverer.deliver(id)).resolves.toBe('delivered');

    expect(other.tabs[0].controllers.inputController.sendMessage).toHaveBeenCalledTimes(1);
    expect(env.manager.openForInbox).not.toHaveBeenCalled();
  });

  it('reopens a closed conversation in an unfocused tab, loads it, then sends', async () => {
    const env = await setup();
    env.conversations.get('conv-dev')!.messages.push({ role: 'user', content: 'earlier work' });
    const id = await answered(env.store);

    await expect(env.deliverer.deliver(id)).resolves.toBe('delivered');

    expect(env.host.activateView).toHaveBeenCalledTimes(1);
    expect(env.manager.openForInbox).toHaveBeenCalledWith('conv-dev');
    const tab = env.manager.tabs[0];
    // Bound before the send, so the turn continues the provider's session.
    expect(tab.controllers.conversationController.switchTo).toHaveBeenCalledWith('conv-dev');
    expect(tab.controllers.conversationController.switchTo.mock.invocationCallOrder[0])
      .toBeLessThan(tab.controllers.inputController.sendMessage.mock.invocationCallOrder[0]);
    expect(markerCount(env.conversations.get('conv-dev')!.messages, id)).toBe(1);
  });

  it('waits for a revealed chat view to restore its tabs, and uses a restored tab rather than mounting a second', async () => {
    // Revealing a chat view that Obsidian had not loaded yet starts its
    // restore; the conversation may be one of the tabs it brings back, and a
    // conversation is mounted once.
    const env = await setup();
    let restore: () => void = () => undefined;
    env.host.activateView.mockImplementation(async () => {
      restore = () => { env.manager.tabs.push(fakeTab(env.conversations, 'conv-dev', { bound: false })); };
    });
    env.host.whenChatViewsReady = async () => { restore(); };
    const id = await answered(env.store);

    await expect(env.deliverer.deliver(id)).resolves.toBe('delivered');

    expect(env.manager.openForInbox).not.toHaveBeenCalled();
    expect(env.manager.tabs).toHaveLength(1);
  });

  it('loads a chat view Obsidian deferred and sends to the tab it restores, rather than mounting the conversation a second time', async () => {
    // A second chat view in the background is deferred: Obsidian has not
    // loaded it, so it is not among the views and its tabs are not open yet.
    // The conversation is one of the tabs it would bring back (§2: a
    // conversation is mounted once).
    const env = await setup();
    const deferredManager = fakeManager(env.conversations);
    env.host.loadChatViews.mockImplementation(async () => {
      if (env.views.length > 1) return;
      deferredManager.tabs.push(fakeTab(env.conversations, 'conv-dev', { bound: false }));
      env.views.push({ getTabManager: () => deferredManager });
    });
    const id = await answered(env.store);

    await expect(env.deliverer.deliver(id)).resolves.toBe('delivered');

    expect(env.manager.openForInbox).not.toHaveBeenCalled();
    expect(deferredManager.openForInbox).not.toHaveBeenCalled();
    expect(env.manager.tabs).toHaveLength(0);
    const [restored] = deferredManager.tabs;
    expect(restored.controllers.inputController.sendMessage).toHaveBeenCalledTimes(1);
    expect(markerCount(env.conversations.get('conv-dev')!.messages, id)).toBe(1);
  });

  it('does not load the deferred chat views when the conversation is already open', async () => {
    const conversations: Conversations = new Map([['conv-dev', { messages: [] }]]);
    const tab = fakeTab(conversations, 'conv-dev');
    const env = await setup({ tabs: [tab] });
    env.conversations.set('conv-dev', conversations.get('conv-dev')!);
    const id = await answered(env.store);

    await expect(env.deliverer.deliver(id)).resolves.toBe('delivered');

    expect(env.host.loadChatViews).not.toHaveBeenCalled();
  });

  it('binds an open tab that was restored but never shown before sending to it', async () => {
    const conversations: Conversations = new Map([['conv-dev', { messages: [] }]]);
    const tab = fakeTab(conversations, 'conv-dev', { bound: false });
    const env = await setup({ tabs: [tab] });
    env.conversations.set('conv-dev', conversations.get('conv-dev')!);
    const id = await answered(env.store);

    await expect(env.deliverer.deliver(id)).resolves.toBe('delivered');

    expect(tab.controllers.conversationController.switchTo).toHaveBeenCalledWith('conv-dev');
    expect(env.manager.openForInbox).not.toHaveBeenCalled();
  });

  it('skips the delivery when the conversation was deleted, sending nothing', async () => {
    const env = await setup({ conversations: [] });
    const id = await answered(env.store);

    await expect(env.deliverer.deliver(id)).resolves.toBe('skipped');

    expect(env.store.get(id)).toMatchObject({ status: 'answered', delivery: { state: 'skipped' } });
    expect(env.manager.openForInbox).not.toHaveBeenCalled();
  });

  it('fails with the reason in words when the provider is turned off, and the answer waits', async () => {
    const env = await setup();
    env.enabled.delete('claude');
    const id = await answered(env.store);

    await expect(env.deliverer.deliver(id)).resolves.toBe('failed');

    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'failed', lastError: 'provider-off' });
    expect(env.store.get(id)?.answer).toMatchObject({ optionId: 'a' });
    expect(env.manager.openForInbox).not.toHaveBeenCalled();
  });

  it('fails when no tab can be opened for it', async () => {
    const env = await setup();
    env.manager.openForInbox.mockResolvedValue(null);
    const id = await answered(env.store);

    await expect(env.deliverer.deliver(id)).resolves.toBe('failed');

    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'failed', lastError: 'no-tab' });
  });

  it('keeps the answer for a Retry when an opening of the conversation did not end within its limit (T-105)', async () => {
    const env = await setup();
    // `openForInbox` gave up waiting for an opening or mounting under way.
    env.manager.openForInbox.mockResolvedValueOnce(null);
    const id = await answered(env.store);

    await expect(env.deliverer.deliver(id)).resolves.toBe('failed');
    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'failed', lastError: 'no-tab' });
    expect(env.store.get(id)?.answer).toBeDefined();

    // Retry, once the tab can be had.
    await expect(env.deliverer.deliver(id)).resolves.toBe('delivered');
    expect(env.manager.openForInbox).toHaveBeenCalledTimes(2);
  });

  it('writes the attempt before the send', async () => {
    const env = await setup();
    const id = await answered(env.store);
    let stateAtSend: string | undefined;
    env.manager.openForInbox.mockImplementation(async (conversationId: string) => {
      const tab = fakeTab(env.conversations, conversationId);
      const send = tab.controllers.inputController.sendMessage.getMockImplementation()!;
      tab.controllers.inputController.sendMessage.mockImplementation(async options => {
        stateAtSend = env.store.get(id)?.delivery?.state;
        return send(options);
      });
      env.manager.tabs.push(tab);
      return tab;
    });

    await env.deliverer.deliver(id);

    expect(stateAtSend).toBe('delivering');
  });

  it('delivers a dismissal, so the thread stops waiting', async () => {
    const env = await setup();
    const registered = await env.store.register({ kind: 'task', question: 'Sign in' }, origin, TODAY);
    if (!registered.ok) throw new Error(registered.message);
    await env.store.dismiss(registered.id);

    await expect(env.deliverer.deliver(registered.id)).resolves.toBe('delivered');

    expect(env.conversations.get('conv-dev')!.messages[0].content).toContain('this is not needed');
  });

  it('does nothing for an open item or one already delivered', async () => {
    const env = await setup();
    const registered = await env.store.register({ kind: 'task', question: 'Sign in' }, origin, TODAY);
    if (!registered.ok) throw new Error(registered.message);

    await expect(env.deliverer.deliver(registered.id)).resolves.toBe('none');

    const id = await answered(env.store);
    await env.deliverer.deliver(id);
    await expect(env.deliverer.deliver(id)).resolves.toBe('delivered');
    expect(markerCount(env.conversations.get('conv-dev')!.messages, id)).toBe(1);
  });
});

describe('one more try once the opening it waited for ends (T-109)', () => {
  type Env = Awaited<ReturnType<typeof setup>>;

  /** `openForInbox` gave up at its limit; the opening it waited for ends when `end` is called. */
  function stalledOpening(env: Env) {
    let end: (opened: boolean) => void = () => undefined;
    const ended = new Promise<boolean>(resolve => { end = resolve; });
    env.manager.openForInbox.mockResolvedValueOnce(null);
    const whenOpeningEnds = jest.fn(() => ended);
    env.manager.whenOpeningEnds = whenOpeningEnds;
    return {
      whenOpeningEnds,
      /** The opening ends, with the conversation's tab in the view when it gave one. */
      end: (opened: boolean) => {
        if (opened) env.manager.tabs.push(fakeTab(env.conversations, 'conv-dev'));
        end(opened);
      },
    };
  }

  const settle = () => new Promise(resolve => setTimeout(resolve, 20));

  it('delivers on its own, once, when the tab it gave up waiting for is mounted', async () => {
    const env = await setup();
    const opening = stalledOpening(env);
    const id = await answered(env.store);

    await expect(env.deliverer.deliver(id)).resolves.toBe('failed');
    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'failed', lastError: 'no-tab' });

    opening.end(true);
    await settle();

    expect(env.store.get(id)?.delivery?.state).toBe('delivered');
    expect(markerCount(env.conversations.get('conv-dev')!.messages, id)).toBe(1);
    expect(env.manager.tabs[0].controllers.inputController.sendMessage).toHaveBeenCalledTimes(1);
    expect(opening.whenOpeningEnds).toHaveBeenCalledTimes(1);
    expect(opening.whenOpeningEnds).toHaveBeenCalledWith('conv-dev');
  });

  it('sends once when a person presses Retry as it tries again', async () => {
    const env = await setup();
    const opening = stalledOpening(env);
    const id = await answered(env.store);
    await env.deliverer.deliver(id);

    // The opening ends and the person presses Retry in the same moment.
    opening.end(true);
    const retry = env.deliverer.deliver(id);
    await expect(retry).resolves.toBe('delivered');
    await settle();

    expect(env.store.get(id)?.delivery?.state).toBe('delivered');
    expect(markerCount(env.conversations.get('conv-dev')!.messages, id)).toBe(1);
    expect(env.manager.tabs[0].controllers.inputController.sendMessage).toHaveBeenCalledTimes(1);
  });

  it('sends once when a person presses Retry just before it tries again', async () => {
    const env = await setup();
    const opening = stalledOpening(env);
    const id = await answered(env.store);
    await env.deliverer.deliver(id);

    const retry = env.deliverer.deliver(id);
    opening.end(true);
    await retry;
    await settle();

    expect(markerCount(env.conversations.get('conv-dev')!.messages, id)).toBe(1);
    expect(env.manager.tabs[0].controllers.inputController.sendMessage).toHaveBeenCalledTimes(1);
  });

  it('sends once when the start-up pass delivers it as it tries again', async () => {
    const env = await setup();
    const opening = stalledOpening(env);
    const id = await answered(env.store);
    await env.deliverer.deliver(id);

    opening.end(true);
    await env.deliverer.deliverWaiting();
    await settle();

    expect(env.store.get(id)?.delivery?.state).toBe('delivered');
    expect(markerCount(env.conversations.get('conv-dev')!.messages, id)).toBe(1);
  });

  it('leaves it failed for a person when the mounting gave no tab', async () => {
    const env = await setup();
    const opening = stalledOpening(env);
    const id = await answered(env.store);
    await env.deliverer.deliver(id);
    const tries = env.manager.openForInbox.mock.calls.length;

    opening.end(false);
    await settle();

    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'failed', lastError: 'no-tab' });
    expect(env.manager.openForInbox).toHaveBeenCalledTimes(tries);
    expect(opening.whenOpeningEnds).toHaveBeenCalledTimes(1);
  });

  it('tries again once only: a second no-tab is left for a person', async () => {
    const env = await setup();
    const opening = stalledOpening(env);
    const id = await answered(env.store);
    await env.deliverer.deliver(id);
    // The tab the opening gave is closed before the one more try looks for it,
    // and that try gives up as the first did.
    env.manager.openForInbox.mockResolvedValueOnce(null);
    opening.end(true);
    env.manager.tabs.length = 0;
    await settle();

    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'failed', lastError: 'no-tab' });
    expect(env.manager.openForInbox).toHaveBeenCalledTimes(2);
    expect(opening.whenOpeningEnds).toHaveBeenCalledTimes(1);

    // A person's Retry still delivers it.
    await expect(env.deliverer.deliver(id)).resolves.toBe('delivered');
  });

  it('does not try again for an item a person delivered meanwhile', async () => {
    const env = await setup();
    const opening = stalledOpening(env);
    const id = await answered(env.store);
    await env.deliverer.deliver(id);
    // Delivered by a person's Retry meanwhile.
    env.manager.tabs.push(fakeTab(env.conversations, 'conv-dev'));
    await env.deliverer.deliver(id);

    opening.end(true);
    await settle();

    expect(markerCount(env.conversations.get('conv-dev')!.messages, id)).toBe(1);
  });

  it('does not try again once disposed', async () => {
    const env = await setup();
    const opening = stalledOpening(env);
    const id = await answered(env.store);
    await env.deliverer.deliver(id);

    env.deliverer.dispose();
    opening.end(true);
    await settle();

    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'failed', lastError: 'no-tab' });
    expect(env.manager.tabs[0].controllers.inputController.sendMessage).not.toHaveBeenCalled();
  });
});

describe('never twice (§6.3)', () => {
  it('collapses two deliveries of one item started together into one send', async () => {
    const env = await setup();
    const id = await answered(env.store);

    const [first, second] = await Promise.all([env.deliverer.deliver(id), env.deliverer.deliver(id)]);

    expect(first).toBe('delivered');
    expect(second).toBe('delivered');
    expect(env.manager.openForInbox).toHaveBeenCalledTimes(1);
    expect(markerCount(env.conversations.get('conv-dev')!.messages, id)).toBe(1);
  });

  it('mounts a closed conversation once when answers to two of its items are delivered together', async () => {
    // A conversation is mounted once (§2). Two items of one thread answered in
    // quick succession each look for its tab; neither must find the other's
    // mount still on its way and open a second.
    const env = await setup();
    const opening = env.manager.openForInbox.getMockImplementation()!;
    // Opening a stored conversation reads it first, as `TabManager.createTab` does.
    env.manager.openForInbox.mockImplementation(async (conversationId: string) => {
      await env.host.getConversationById(conversationId);
      return opening(conversationId);
    });
    const first = await answered(env.store, 'Which retry policy?');
    const second = await answered(env.store, 'Which log level?');

    const outcomes = await Promise.all([env.deliverer.deliver(first), env.deliverer.deliver(second)]);

    expect(outcomes).toEqual(['delivered', 'delivered']);
    expect(env.manager.openForInbox).toHaveBeenCalledTimes(1);
    expect(env.manager.tabs).toHaveLength(1);
    const tab = env.manager.tabs[0];
    expect(markerCount(tab.state.messages, first)).toBe(1);
    expect(markerCount(tab.state.messages, second)).toBe(1);
    expect(markerCount(env.conversations.get('conv-dev')!.messages, first)).toBe(1);
    expect(markerCount(env.conversations.get('conv-dev')!.messages, second)).toBe(1);
  });

  it('does not send again when the marker is already in the transcript', async () => {
    const env = await setup();
    const id = await answered(env.store);
    env.conversations.get('conv-dev')!.messages.push({ role: 'user', content: `${inboxMarker(id)} …` });

    await expect(env.deliverer.deliver(id)).resolves.toBe('delivered');

    expect(env.manager.tabs[0].controllers.inputController.sendMessage).not.toHaveBeenCalled();
  });
});

describe('a thread that is working (§6.4)', () => {
  it('queues the answer, stays "delivering" while queued, and is delivered when the turn takes it', async () => {
    const conversations: Conversations = new Map([['conv-dev', { messages: [] }]]);
    const tab = fakeTab(conversations, 'conv-dev');
    tab.state.isStreaming = true;
    const env = await setup({ tabs: [tab] });
    env.conversations.set('conv-dev', conversations.get('conv-dev')!);
    const id = await answered(env.store);

    const delivering = env.deliverer.deliver(id);
    await waitFor(() => tab.state.queue.items.length === 1);
    await new Promise(resolve => setTimeout(resolve, 10));
    expect(env.store.get(id)?.delivery?.state).toBe('delivering');

    // The turn ends and the queue drains: the message goes in as its own turn.
    tab.state.isStreaming = false;
    const queued = tab.state.queue.items.shift()!;
    tab.state.messages.push({ role: 'user', content: queued.content });

    await expect(delivering).resolves.toBe('delivered');
  });

  it('fails if the tab is closed while the answer is still queued', async () => {
    const conversations: Conversations = new Map([['conv-dev', { messages: [] }]]);
    const tab = fakeTab(conversations, 'conv-dev');
    tab.state.isStreaming = true;
    const env = await setup({ tabs: [tab] });
    const id = await answered(env.store);

    const delivering = env.deliverer.deliver(id);
    await waitFor(() => tab.state.queue.items.length === 1);
    env.manager.tabs.splice(0, 1);

    await expect(delivering).resolves.toBe('failed');
    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'failed', lastError: 'closed' });
  });

  // T-032 / T-033: the queue the answer waits in is paused
  // (InputController.pauseQueue). Nothing drains it until a person presses
  // Resume, the tab stays open and the answer stays queued, so the watch goes
  // on. The delivery stays `delivering` — it is neither failed nor sent twice —
  // and the deliverer says it waits behind the pause, for the row to say so.
  describe('behind a paused queue', () => {
    /** Queues the answer behind a working turn and returns what the test drives. */
    async function queuedBehindTurn() {
      const conversations: Conversations = new Map([['conv-dev', { messages: [] }]]);
      const tab = fakeTab(conversations, 'conv-dev');
      tab.state.isStreaming = true;
      const env = await setup({ tabs: [tab] });
      const id = await answered(env.store);
      const delivering = env.deliverer.deliver(id);
      await waitFor(() => tab.state.queue.items.length === 1);
      return { env, tab, id, delivering };
    }

    /** What InputController leaves when it holds the queue: paused, idle, the answer still in it. */
    function pause(tab: FakeTab, reason: 'failed' | 'cancelled'): void {
      tab.state.queue.isPaused = true;
      tab.state.queue.pauseReason = reason;
      tab.state.isStreaming = false;
    }

    it.each([
      ['the turn before it failed', 'failed'],
      ['the person pressed Stop', 'cancelled'],
    ] as const)('says it waits when %s', async (_path, reason) => {
      const { env, tab, id, delivering } = await queuedBehindTurn();
      expect(env.deliverer.waitsInPausedQueue(id)).toBe(false);

      pause(tab, reason);
      await waitFor(() => env.deliverer.waitsInPausedQueue(id));
      expect(env.host.onPausedQueueChange).toHaveBeenCalled();
      expect(env.store.get(id)?.delivery?.state).toBe('delivering');

      env.deliverer.dispose();
      await delivering;
    });

    it('says it waits when its own turn failed while starting and it was put back first', async () => {
      const { env, tab, id, delivering } = await queuedBehindTurn();
      // The queue takes it: the answer's turn begins …
      const taken = tab.state.queue.items.shift()!;
      await new Promise(resolve => setTimeout(resolve, 5));
      // … and fails before the message is written; it goes back to the head, held.
      tab.state.queue.items.unshift(taken);
      pause(tab, 'failed');

      await waitFor(() => env.deliverer.waitsInPausedQueue(id));
      expect(env.store.get(id)?.delivery?.state).toBe('delivering');

      env.deliverer.dispose();
      await delivering;
    });

    it('is delivered once, as before, when the person resumes the queue', async () => {
      const { env, tab, id, delivering } = await queuedBehindTurn();
      pause(tab, 'failed');
      await waitFor(() => env.deliverer.waitsInPausedQueue(id));

      // Resume: the queue drains and the message goes in as its own turn.
      tab.state.queue.isPaused = false;
      tab.state.queue.pauseReason = null;
      const queued = tab.state.queue.items.shift()!;
      tab.state.messages.push({ role: 'user', content: queued.content });

      await expect(delivering).resolves.toBe('delivered');
      expect(env.deliverer.waitsInPausedQueue(id)).toBe(false);
      expect(markerCount(tab.state.messages, id)).toBe(1);
      expect(tab.controllers.inputController.sendMessage).toHaveBeenCalledTimes(1);
    });

    it('fails as not taken when the person removes it from the paused queue', async () => {
      const { env, tab, id, delivering } = await queuedBehindTurn();
      pause(tab, 'cancelled');
      await waitFor(() => env.deliverer.waitsInPausedQueue(id));

      tab.state.queue.items.length = 0;

      await expect(delivering).resolves.toBe('failed');
      expect(env.store.get(id)?.delivery?.lastError).toBe('not-taken');
      expect(env.deliverer.waitsInPausedQueue(id)).toBe(false);
    });

    it('is not Retried into a second copy while it waits', async () => {
      const { env, tab, id, delivering } = await queuedBehindTurn();
      pause(tab, 'failed');
      await waitFor(() => env.deliverer.waitsInPausedQueue(id));

      // A second deliver (start-up pass, a click) shares the one under way.
      expect(env.deliverer.deliver(id)).toBe(delivering);
      expect(tab.controllers.inputController.sendMessage).toHaveBeenCalledTimes(1);

      env.deliverer.dispose();
      await delivering;
    });
  });

  it('fails if the queued answer is removed without being sent', async () => {
    const conversations: Conversations = new Map([['conv-dev', { messages: [] }]]);
    const tab = fakeTab(conversations, 'conv-dev');
    tab.state.isStreaming = true;
    const env = await setup({ tabs: [tab] });
    const id = await answered(env.store);

    const delivering = env.deliverer.deliver(id);
    await waitFor(() => tab.state.queue.items.length === 1);
    tab.state.queue.items.length = 0;
    tab.state.isStreaming = false;

    await expect(delivering).resolves.toBe('failed');
    expect(env.store.get(id)?.delivery?.lastError).toBe('not-taken');
  });

  it('records the kind when the send throws, and gives what the error said to the debug log', async () => {
    const conversations: Conversations = new Map([['conv-dev', { messages: [] }]]);
    const tab = fakeTab(conversations, 'conv-dev');
    tab.controllers.inputController.sendMessage.mockRejectedValue(new Error('runtime refused'));
    const env = await setup({ tabs: [tab] });
    const id = await answered(env.store);

    await expect(env.deliverer.deliver(id)).resolves.toBe('failed');
    expect(env.store.get(id)?.delivery?.lastError).toBe('send-failed');
    expect(env.host.reportError).toHaveBeenCalledWith(id, 'send-failed', new Error('runtime refused'));
  });
});

describe('after a restart (§6.3)', () => {
  async function interrupted() {
    const env = await setup();
    const id = await answered(env.store);
    await env.store.beginDelivery(id);
    return { env, id };
  }

  it('finds the marker of a send a restart cut off, and marks it delivered without sending', async () => {
    const { env, id } = await interrupted();
    env.conversations.get('conv-dev')!.messages.push({ role: 'user', content: `${inboxMarker(id)} …` });

    await env.deliverer.deliverWaiting();

    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'delivered', attempts: 1 });
    expect(env.manager.openForInbox).not.toHaveBeenCalled();
  });

  it('sends again when a complete transcript does not have it', async () => {
    const { env, id } = await interrupted();

    await env.deliverer.deliverWaiting();

    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'delivered', attempts: 2 });
    expect(markerCount(env.conversations.get('conv-dev')!.messages, id)).toBe(1);
  });

  it('does not guess toward a second send when the transcript could not be read', async () => {
    const { env, id } = await interrupted();
    env.host.getHistoryHydration = () => ({ outcome: 'partial' });

    await env.deliverer.deliverWaiting();

    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'failed', lastError: 'unreadable' });
    expect(env.manager.openForInbox).not.toHaveBeenCalled();
  });

  it('leaves an answer it could not read for a person: the next start does not send it, Retry does', async () => {
    const { env, id } = await interrupted();
    env.host.getHistoryHydration = () => ({ outcome: 'partial' });
    await env.deliverer.deliverWaiting();
    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'failed', attempts: 1, lastError: 'unreadable' });

    // The next start: a new deliverer over the same store, the transcript still not read.
    const restarted = new InboxDeliverer(env.host, { pollMs: 1 });
    await restarted.deliverWaiting();

    expect(env.manager.openForInbox).not.toHaveBeenCalled();
    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'failed', attempts: 1, lastError: 'unreadable' });

    // The person read the thread and pressed Retry.
    await expect(restarted.deliver(id)).resolves.toBe('delivered');
    expect(env.manager.openForInbox).toHaveBeenCalledTimes(1);
    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'delivered', attempts: 2 });
    expect(markerCount(env.conversations.get('conv-dev')!.messages, id)).toBe(1);
  });

  it('reads an unreadable failure written in the earlier, sentence form the same way', async () => {
    const env = await setup();
    const id = await answered(env.store);
    await env.store.beginDelivery(id);
    await env.store.markDeliveryFailed(id, LEGACY_UNREADABLE as InboxDeliveryError);

    await env.deliverer.deliverWaiting();

    expect(env.manager.openForInbox).not.toHaveBeenCalled();
    expect(env.store.get(id)?.delivery?.state).toBe('failed');
  });

  it('retries a failed delivery once per start, and leaves a held answer for the person (§6.6)', async () => {
    const env = await setup();
    const failedId = await answered(env.store, 'First?');
    const heldId = await answered(env.store, 'Second?');
    await env.store.beginDelivery(failedId);
    await env.store.markDeliveryFailed(failedId, 'closed');

    await env.deliverer.deliverWaiting();

    expect(env.store.get(failedId)?.delivery?.state).toBe('delivered');
    expect(env.store.get(heldId)?.delivery).toMatchObject({ state: 'pending', held: true, attempts: 0 });
    expect(markerCount(env.conversations.get('conv-dev')!.messages, heldId)).toBe(0);
    expect(env.manager.openForInbox).toHaveBeenCalledTimes(1);
  });

  it('leaves for a person what the shared retry rules leave to one: a provider turned off, a fifth failure', async () => {
    const env = await setup();
    const offId = await answered(env.store, 'First?');
    const fifthId = await answered(env.store, 'Second?');
    await env.store.beginDelivery(offId);
    await env.store.markDeliveryFailed(offId, 'provider-off');
    for (let attempt = 0; attempt < 5; attempt += 1) {
      await env.store.beginDelivery(fifthId);
      await env.store.markDeliveryFailed(fifthId, 'closed');
    }

    await env.deliverer.deliverWaiting();

    expect(env.manager.openForInbox).not.toHaveBeenCalled();
    expect(env.store.get(offId)?.delivery).toMatchObject({ state: 'failed', attempts: 1, lastError: 'provider-off' });
    expect(env.store.get(fifthId)?.delivery).toMatchObject({ state: 'failed', attempts: 5, lastError: 'closed' });

    // Retry sends it.
    await expect(env.deliverer.deliver(offId)).resolves.toBe('delivered');
    expect(env.store.get(offId)?.delivery).toMatchObject({ state: 'delivered', attempts: 2 });
  });
});

describe('sending a thread\'s answers together (§6.6)', () => {
  const qa: InboxOrigin = { conversationId: 'conv-qa', providerId: 'claude', threadTitle: 'QA' };

  async function threeHeld() {
    const env = await setup({ conversations: ['conv-dev', 'conv-qa'] });
    const first = await answered(env.store, 'Which retry policy?');
    const second = await answered(env.store, 'Which log level?');
    const other = await answered(env.store, 'Ship it?', qa);
    return { env, first, second, other };
  }

  function sends(env: Awaited<ReturnType<typeof setup>>): string[] {
    return env.manager.tabs.flatMap(tab => tab.controllers.inputController.sendMessage.mock.calls.map(call => call[0].content));
  }

  async function task(env: Awaited<ReturnType<typeof setup>>): Promise<string> {
    const registered = await env.store.register({ kind: 'task', question: 'Tag the release' }, origin, TODAY);
    if (!registered.ok) throw new Error(registered.message);
    return registered.id;
  }

  it('sends the thread\'s held answers as one message, and each is delivered', async () => {
    const { env, first, second, other } = await threeHeld();

    await env.deliverer.sendHeld('conv-dev');

    expect(sends(env)).toHaveLength(1);
    expect(sends(env)[0]).toBe([
      '[Grimoire inbox] User\'s answers to your questions (2):',
      `1. ${inboxMarker(first)} "Which retry policy?" — Chosen: Retry 3x`,
      `2. ${inboxMarker(second)} "Which log level?" — Chosen: Retry 3x`,
    ].join('\n'));
    for (const id of [first, second]) {
      expect(env.store.get(id)?.delivery).toMatchObject({ state: 'delivered', attempts: 1 });
      expect(env.store.get(id)?.delivery?.held).toBeUndefined();
    }
    // Another thread's held answer is not part of it.
    expect(env.store.get(other)?.delivery).toMatchObject({ state: 'pending', held: true });
    expect(env.manager.openForInbox).toHaveBeenCalledTimes(1);
  });

  it('says every answer of the one message waits, when the queue it waits in is paused (T-033)', async () => {
    const { env, first, second } = await threeHeld();
    const conversations: Conversations = new Map([['conv-dev', { messages: [] }]]);
    const tab = fakeTab(conversations, 'conv-dev');
    tab.state.isStreaming = true;
    env.manager.tabs.push(tab);

    const sending = env.deliverer.sendHeld('conv-dev');
    await waitFor(() => tab.state.queue.items.length === 1);
    tab.state.queue.isPaused = true;
    tab.state.queue.pauseReason = 'failed';
    tab.state.isStreaming = false;

    await waitFor(() => env.deliverer.waitsInPausedQueue(first) && env.deliverer.waitsInPausedQueue(second));
    for (const id of [first, second]) expect(env.store.get(id)?.delivery?.state).toBe('delivering');

    // Resume: the one message goes in, and both are delivered.
    tab.state.queue.isPaused = false;
    tab.state.messages.push({ role: 'user', content: tab.state.queue.items.shift()!.content });
    await sending;
    for (const id of [first, second]) {
      expect(env.store.get(id)?.delivery?.state).toBe('delivered');
      expect(env.deliverer.waitsInPausedQueue(id)).toBe(false);
    }
    expect(sends(env)).toHaveLength(1);
  });

  it('sends one held answer alone with Send now, as the one-answer message', async () => {
    const { env, first, second } = await threeHeld();

    await expect(env.deliverer.deliver(second)).resolves.toBe('delivered');

    expect(sends(env)).toHaveLength(1);
    expect(sends(env)[0].startsWith(`${inboxMarker(second)} User's answer/choice`)).toBe(true);
    expect(env.store.get(first)?.delivery).toMatchObject({ state: 'pending', held: true });
  });

  it('sends nothing while the thread still has an open item, and everything held once it has none', async () => {
    const env = await setup();
    const first = await answered(env.store, 'Which retry policy?');
    const open = await task(env);

    await env.deliverer.sendHeldIfAllAnswered('conv-dev');
    expect(env.manager.openForInbox).not.toHaveBeenCalled();
    expect(env.store.get(first)?.delivery).toMatchObject({ state: 'pending', held: true });

    await env.store.answer(open, { text: 'done' });
    await env.deliverer.sendHeldIfAllAnswered('conv-dev');

    expect(sends(env)).toHaveLength(1);
    expect(env.store.get(first)?.delivery?.state).toBe('delivered');
    expect(env.store.get(open)?.delivery?.state).toBe('delivered');
  });

  it('sends when the thread withdrew its last open item', async () => {
    const env = await setup();
    const first = await answered(env.store, 'Which retry policy?');
    const open = await task(env);
    await env.store.withdraw(open, 'conv-dev');

    await env.deliverer.sendHeldIfAllAnswered('conv-dev');

    expect(sends(env)).toHaveLength(1);
    expect(env.store.get(first)?.delivery?.state).toBe('delivered');
  });

  it('does nothing when nothing is held', async () => {
    const env = await setup();

    await env.deliverer.sendHeld('conv-dev');
    await env.deliverer.sendHeldIfAllAnswered('conv-dev');

    expect(env.manager.openForInbox).not.toHaveBeenCalled();
    expect(env.host.activateView).not.toHaveBeenCalled();
  });

  it('shares the batch with a Send now of one of its answers that races it: one message', async () => {
    const { env, first, second } = await threeHeld();

    await Promise.all([env.deliverer.sendHeld('conv-dev'), env.deliverer.deliver(first)]);

    expect(sends(env)).toHaveLength(1);
    expect(markerCount(env.conversations.get('conv-dev')!.messages, first)).toBe(1);
    expect(markerCount(env.conversations.get('conv-dev')!.messages, second)).toBe(1);
  });

  it('marks every answer of a batch that failed, each to be retried on its own', async () => {
    const conversations: Conversations = new Map([['conv-dev', { messages: [] }]]);
    const tab = fakeTab(conversations, 'conv-dev');
    tab.controllers.inputController.sendMessage.mockRejectedValue(new Error('runtime refused'));
    const env = await setup({ tabs: [tab] });
    env.conversations.set('conv-dev', conversations.get('conv-dev')!);
    const first = await answered(env.store, 'Which retry policy?');
    const second = await answered(env.store, 'Which log level?');

    await env.deliverer.sendHeld('conv-dev');

    expect(tab.controllers.inputController.sendMessage).toHaveBeenCalledTimes(1);
    expect(env.store.get(first)?.delivery).toMatchObject({ state: 'failed', lastError: 'send-failed' });
    expect(env.store.get(second)?.delivery).toMatchObject({ state: 'failed', lastError: 'send-failed' });
  });

  it('marks delivered without sending an answer whose marker is already in the transcript, and sends the rest', async () => {
    const env = await setup();
    const first = await answered(env.store, 'Which retry policy?');
    const second = await answered(env.store, 'Which log level?');
    env.conversations.get('conv-dev')!.messages.push({ role: 'user', content: `${inboxMarker(first)} …` });

    await env.deliverer.sendHeld('conv-dev');

    expect(sends(env)).toHaveLength(1);
    expect(sends(env)[0].startsWith(`${inboxMarker(second)} User's answer/choice`)).toBe(true);
    expect(env.store.get(first)?.delivery?.state).toBe('delivered');
    expect(env.store.get(second)?.delivery?.state).toBe('delivered');
  });

  it('a reload after the batch landed sends nothing again', async () => {
    const { env, first, second } = await threeHeld();
    await env.deliverer.sendHeld('conv-dev');

    const restarted = new InboxDeliverer(env.host, { pollMs: 1 });
    await restarted.deliverWaiting();

    expect(sends(env)).toHaveLength(1);
    expect(markerCount(env.conversations.get('conv-dev')!.messages, first)).toBe(1);
    expect(markerCount(env.conversations.get('conv-dev')!.messages, second)).toBe(1);
  });

  describe('a batch a restart cut off', () => {
    async function cutOff() {
      const env = await setup();
      const first = await answered(env.store, 'Which retry policy?');
      const second = await answered(env.store, 'Which log level?');
      await env.store.beginDelivery(first);
      await env.store.beginDelivery(second);
      return { env, first, second };
    }

    it('is settled for each answer by its own marker: found in the one message, nothing is sent', async () => {
      const { env, first, second } = await cutOff();
      env.conversations.get('conv-dev')!.messages.push({
        role: 'user',
        content: inboxBatchMessage([env.store.get(first)!, env.store.get(second)!]),
      });

      await env.deliverer.deliverWaiting();

      expect(env.store.get(first)?.delivery).toMatchObject({ state: 'delivered', attempts: 1 });
      expect(env.store.get(second)?.delivery).toMatchObject({ state: 'delivered', attempts: 1 });
      expect(env.manager.openForInbox).not.toHaveBeenCalled();
    });

    it('is sent again, answer by answer, when the transcript does not have it', async () => {
      const { env, first, second } = await cutOff();

      await env.deliverer.deliverWaiting();

      expect(env.store.get(first)?.delivery).toMatchObject({ state: 'delivered', attempts: 2 });
      expect(env.store.get(second)?.delivery).toMatchObject({ state: 'delivered', attempts: 2 });
      expect(markerCount(env.conversations.get('conv-dev')!.messages, first)).toBe(1);
      expect(markerCount(env.conversations.get('conv-dev')!.messages, second)).toBe(1);
    });
  });
});

async function waitFor(condition: () => boolean): Promise<void> {
  for (let i = 0; i < 200; i += 1) {
    if (condition()) return;
    await new Promise(resolve => setTimeout(resolve, 1));
  }
  throw new Error('condition not met');
}

describe('asking the thread back about an open item (§6.7)', () => {
  async function open(env: Awaited<ReturnType<typeof setup>>, question = 'Which retry policy?'): Promise<string> {
    const registered = await env.store.register(
      { kind: 'decision', question, options: [{ label: 'Retry 3x' }, { label: 'Never' }] },
      origin,
      TODAY,
    );
    if (!registered.ok) throw new Error(registered.message);
    return registered.id;
  }

  function sends(env: Awaited<ReturnType<typeof setup>>): string[] {
    return env.manager.tabs.flatMap(tab => tab.controllers.inputController.sendMessage.mock.calls.map(call => call[0].content));
  }

  it('sends the question at once, alone, keeps it on the item, and the item stays open', async () => {
    const env = await setup();
    const id = await open(env);

    await expect(env.deliverer.askBack(id, '  What does "Never" mean?  ')).resolves.toEqual({ ok: true });

    expect(sends(env)).toEqual([inboxAskBackMessage(env.store.get(id)!, 'What does "Never" mean?')]);
    expect(env.store.get(id)).toMatchObject({
      status: 'open',
      clarifications: [{ by: 'person', text: 'What does "Never" mean?' }],
    });
    expect(env.store.get(id)?.delivery).toBeUndefined();
  });

  it('does not take what is held for the thread along, nor send it', async () => {
    const env = await setup();
    const held = await answered(env.store, 'Which log level?');
    const id = await open(env);

    await env.deliverer.askBack(id, 'Why?');

    expect(sends(env)).toHaveLength(1);
    expect(sends(env)[0]).not.toContain(inboxMarker(held));
    expect(env.store.get(held)?.delivery).toMatchObject({ state: 'pending', held: true });
  });

  it('is not taken for the answer: the answer that follows it is still sent (§6.3)', async () => {
    const env = await setup();
    const id = await open(env);
    await env.deliverer.askBack(id, 'Why?');
    await env.store.answer(id, { optionId: 'b' });

    await expect(env.deliverer.deliver(id)).resolves.toBe('delivered');

    expect(sends(env)).toHaveLength(2);
    expect(sends(env)[1]).toContain('User\'s answer/choice');
  });

  it('is not taken for the answer after a restart either', async () => {
    const env = await setup();
    const id = await open(env);
    await env.deliverer.askBack(id, 'Why?');
    await env.store.answer(id, { optionId: 'b' });
    await env.store.beginDelivery(id);

    await env.deliverer.deliverWaiting();

    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'delivered', attempts: 2 });
    expect(sends(env)).toHaveLength(2);
  });

  it('refuses, sending and keeping nothing, when it cannot reach the thread or there is nothing to ask', async () => {
    const env = await setup();
    const id = await open(env);
    const done = await answered(env.store, 'Which log level?');

    await expect(env.deliverer.askBack(id, '   ')).resolves.toEqual({ ok: false, reason: 'invalid' });
    await expect(env.deliverer.askBack(done, 'Why?')).resolves.toEqual({ ok: false, reason: 'not-open' });
    await expect(env.deliverer.askBack('missing', 'Why?')).resolves.toEqual({ ok: false, reason: 'not-open' });
    env.enabled.delete('claude');
    await expect(env.deliverer.askBack(id, 'Why?')).resolves.toEqual({ ok: false, reason: 'provider-off' });
    env.enabled.add('claude');
    env.conversations.delete('conv-dev');
    await expect(env.deliverer.askBack(id, 'Why?')).resolves.toEqual({ ok: false, reason: 'gone' });

    expect(sends(env)).toEqual([]);
    expect(env.store.get(id)?.clarifications).toBeUndefined();
  });

  it('goes into the queue of a working thread like any message, and the item stays open', async () => {
    const conversations: Conversations = new Map([['conv-dev', { messages: [] }]]);
    const tab = fakeTab(conversations, 'conv-dev');
    tab.state.isStreaming = true;
    const env = await setup({ tabs: [tab] });
    const id = await open(env);

    await expect(env.deliverer.askBack(id, 'Why?')).resolves.toEqual({ ok: true });

    expect(tab.state.queue.items.map(item => item.content)).toEqual([inboxAskBackMessage(env.store.get(id)!, 'Why?')]);
    expect(env.store.get(id)?.status).toBe('open');
  });
});
