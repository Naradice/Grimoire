import { createDurableInMemoryVaultAdapter } from '@test/helpers/inMemoryVaultAdapter';

import { VaultDurableStorage } from '@/app/storage/VaultDurableStorage';
import { inboxMarker } from '@/core/inbox/delivery';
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
    queue: { items: { content: string }[] };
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
  const manager: InboxDeliveryTabManager & { tabs: FakeTab[]; createTab: jest.Mock } = {
    tabs,
    getAllTabs: () => manager.tabs,
    createTab: jest.fn(async (conversationId: string) => {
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
  const host: InboxDeliveryHost & { activateView: jest.Mock; loadChatViews: jest.Mock; reportError: jest.Mock } = {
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
  };
  const deliverer = new InboxDeliverer(host, { pollMs: 1 });
  return { adapter, store, conversations, manager, views, host, enabled, deliverer };
}

const origin: InboxOrigin = { conversationId: 'conv-dev', providerId: 'claude', threadTitle: 'Developer' };

async function answered(store: InboxStore, question = 'Which retry policy?'): Promise<string> {
  const registered = await store.register(
    { kind: 'decision', question, options: [{ label: 'Retry 3x' }, { label: 'Never' }] },
    origin,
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
    expect(env.manager.createTab).not.toHaveBeenCalled();
  });

  it('reopens a closed conversation in an unfocused tab, loads it, then sends', async () => {
    const env = await setup();
    env.conversations.get('conv-dev')!.messages.push({ role: 'user', content: 'earlier work' });
    const id = await answered(env.store);

    await expect(env.deliverer.deliver(id)).resolves.toBe('delivered');

    expect(env.host.activateView).toHaveBeenCalledTimes(1);
    expect(env.manager.createTab).toHaveBeenCalledWith('conv-dev', undefined, { activate: false, bypassTabLimit: true });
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

    expect(env.manager.createTab).not.toHaveBeenCalled();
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

    expect(env.manager.createTab).not.toHaveBeenCalled();
    expect(deferredManager.createTab).not.toHaveBeenCalled();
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
    expect(env.manager.createTab).not.toHaveBeenCalled();
  });

  it('skips the delivery when the conversation was deleted, sending nothing', async () => {
    const env = await setup({ conversations: [] });
    const id = await answered(env.store);

    await expect(env.deliverer.deliver(id)).resolves.toBe('skipped');

    expect(env.store.get(id)).toMatchObject({ status: 'answered', delivery: { state: 'skipped' } });
    expect(env.manager.createTab).not.toHaveBeenCalled();
  });

  it('fails with the reason in words when the provider is turned off, and the answer waits', async () => {
    const env = await setup();
    env.enabled.delete('claude');
    const id = await answered(env.store);

    await expect(env.deliverer.deliver(id)).resolves.toBe('failed');

    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'failed', lastError: 'provider-off' });
    expect(env.store.get(id)?.answer).toMatchObject({ optionId: 'a' });
    expect(env.manager.createTab).not.toHaveBeenCalled();
  });

  it('fails when no tab can be opened for it', async () => {
    const env = await setup();
    env.manager.createTab.mockResolvedValue(null);
    const id = await answered(env.store);

    await expect(env.deliverer.deliver(id)).resolves.toBe('failed');

    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'failed', lastError: 'no-tab' });
  });

  it('writes the attempt before the send', async () => {
    const env = await setup();
    const id = await answered(env.store);
    let stateAtSend: string | undefined;
    env.manager.createTab.mockImplementation(async (conversationId: string) => {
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

describe('never twice (§6.3)', () => {
  it('collapses two deliveries of one item started together into one send', async () => {
    const env = await setup();
    const id = await answered(env.store);

    const [first, second] = await Promise.all([env.deliverer.deliver(id), env.deliverer.deliver(id)]);

    expect(first).toBe('delivered');
    expect(second).toBe('delivered');
    expect(env.manager.createTab).toHaveBeenCalledTimes(1);
    expect(markerCount(env.conversations.get('conv-dev')!.messages, id)).toBe(1);
  });

  it('mounts a closed conversation once when answers to two of its items are delivered together', async () => {
    // A conversation is mounted once (§2). Two items of one thread answered in
    // quick succession each look for its tab; neither must find the other's
    // mount still on its way and open a second.
    const env = await setup();
    const opening = env.manager.createTab.getMockImplementation()!;
    // Opening a stored conversation reads it first, as `TabManager.createTab` does.
    env.manager.createTab.mockImplementation(async (conversationId: string) => {
      await env.host.getConversationById(conversationId);
      return opening(conversationId);
    });
    const first = await answered(env.store, 'Which retry policy?');
    const second = await answered(env.store, 'Which log level?');

    const outcomes = await Promise.all([env.deliverer.deliver(first), env.deliverer.deliver(second)]);

    expect(outcomes).toEqual(['delivered', 'delivered']);
    expect(env.manager.createTab).toHaveBeenCalledTimes(1);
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
    expect(env.manager.createTab).not.toHaveBeenCalled();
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
    expect(env.manager.createTab).not.toHaveBeenCalled();
  });

  it('leaves an answer it could not read for a person: the next start does not send it, Retry does', async () => {
    const { env, id } = await interrupted();
    env.host.getHistoryHydration = () => ({ outcome: 'partial' });
    await env.deliverer.deliverWaiting();
    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'failed', attempts: 1, lastError: 'unreadable' });

    // The next start: a new deliverer over the same store, the transcript still not read.
    const restarted = new InboxDeliverer(env.host, { pollMs: 1 });
    await restarted.deliverWaiting();

    expect(env.manager.createTab).not.toHaveBeenCalled();
    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'failed', attempts: 1, lastError: 'unreadable' });

    // The person read the thread and pressed Retry.
    await expect(restarted.deliver(id)).resolves.toBe('delivered');
    expect(env.manager.createTab).toHaveBeenCalledTimes(1);
    expect(env.store.get(id)?.delivery).toMatchObject({ state: 'delivered', attempts: 2 });
    expect(markerCount(env.conversations.get('conv-dev')!.messages, id)).toBe(1);
  });

  it('reads an unreadable failure written in the earlier, sentence form the same way', async () => {
    const env = await setup();
    const id = await answered(env.store);
    await env.store.beginDelivery(id);
    await env.store.markDeliveryFailed(id, LEGACY_UNREADABLE as InboxDeliveryError);

    await env.deliverer.deliverWaiting();

    expect(env.manager.createTab).not.toHaveBeenCalled();
    expect(env.store.get(id)?.delivery?.state).toBe('failed');
  });

  it('retries a failed delivery once per start, and a pending one', async () => {
    const env = await setup();
    const failedId = await answered(env.store, 'First?');
    const pendingId = await answered(env.store, 'Second?');
    await env.store.beginDelivery(failedId);
    await env.store.markDeliveryFailed(failedId, 'closed');

    await env.deliverer.deliverWaiting();

    expect(env.store.get(failedId)?.delivery?.state).toBe('delivered');
    expect(env.store.get(pendingId)?.delivery?.state).toBe('delivered');
    expect(env.manager.createTab).toHaveBeenCalledTimes(1);
  });
});

async function waitFor(condition: () => boolean): Promise<void> {
  for (let i = 0; i < 200; i += 1) {
    if (condition()) return;
    await new Promise(resolve => setTimeout(resolve, 1));
  }
  throw new Error('condition not met');
}
