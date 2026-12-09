import { createDurableInMemoryVaultAdapter } from '@test/helpers/inMemoryVaultAdapter';

import { VaultDurableStorage } from '@/app/storage/VaultDurableStorage';
import { inboxMarker } from '@/core/inbox/delivery';
import { InboxStore } from '@/core/inbox/InboxStore';
import {
  InboxDeliverer,
  type InboxDeliveryHost,
  type InboxDeliveryTab,
} from '@/features/chat/inbox/deliverInboxAnswer';
import { humanAskerFor } from '@/features/chat/inbox/registerInboxItem';

/**
 * docs/inbox-design.md §9 step 3, the integration check: with a fake runtime,
 * register → close the tab → answer → the tab reopens unfocused and the
 * transcript has exactly one `[Grimoire inbox <id>]` message → reload the
 * plugin → no second send.
 *
 * What is real: the inbox store on a vault adapter (reloaded from the same
 * files), the host half of `ask_human`, and delivery. What is fake: the chat
 * side — views, tab managers and a runtime that writes each turn it is given
 * into the conversation, as the coordinator does once a question is durable.
 */

interface Message { role: 'user' | 'assistant'; content: string }

/** The vault's conversations and every turn the fake runtime ran. */
class FakeRuntime {
  readonly conversations = new Map<string, { providerId: string; title: string; messages: Message[] }>();
  readonly turns: { conversationId: string; content: string }[] = [];

  turn(conversationId: string, content: string): Message[] {
    this.turns.push({ conversationId, content });
    const conversation = this.conversations.get(conversationId)!;
    conversation.messages.push({ role: 'user', content }, { role: 'assistant', content: 'Understood.' });
    return conversation.messages;
  }
}

interface FakeTab extends InboxDeliveryTab {
  conversationId: string | null;
  state: InboxDeliveryTab['state'] & { currentConversationId: string | null; messages: Message[] };
}

/** One chat view: its tabs, which one is in front, and the options each was opened with. */
class FakeChatView {
  readonly tabs: FakeTab[] = [];
  activeTabId: string | null = null;
  readonly opened: { conversationId: string; options: unknown }[] = [];
  restoring: Promise<void> = Promise.resolve();

  constructor(private readonly runtime: FakeRuntime) {}

  getTabManager() {
    return {
      getAllTabs: () => this.tabs,
      // As `TabManager.openForInbox` does: a tab of its own, not shown.
      openForInbox: async (conversationId: string) => {
        const options = { activate: false, bypassTabLimit: true };
        this.opened.push({ conversationId, options });
        return this.open(conversationId, { bound: false, activate: options.activate });
      },
    };
  }

  /** A tab on a conversation; unbound until loaded, the way an unfocused tab is. */
  open(conversationId: string, options: { bound: boolean; activate: boolean }): FakeTab {
    const runtime = this.runtime;
    const tab: FakeTab = {
      id: `tab-${this.tabs.length + 1}`,
      conversationId,
      state: {
        currentConversationId: options.bound ? conversationId : null,
        messages: options.bound ? [...runtime.conversations.get(conversationId)!.messages] : [],
        queue: { items: [] },
        isStreaming: false,
        isSwitchingConversation: false,
        isCreatingConversation: false,
      },
      controllers: {
        inputController: {
          sendMessage: async ({ content }) => {
            // A send from a tab not bound to its conversation would have
            // started a new provider session: fail loudly if it happens.
            if (tab.state.currentConversationId !== conversationId) throw new Error('sent from an unbound tab');
            tab.state.messages = [...runtime.turn(conversationId, content)];
          },
        },
        conversationController: {
          switchTo: async (id: string) => {
            tab.state.currentConversationId = id;
            tab.state.messages = [...runtime.conversations.get(id)!.messages];
          },
        },
      },
    };
    this.tabs.push(tab);
    if (options.activate) this.activeTabId = tab.id;
    return tab;
  }

  close(tab: FakeTab): void {
    this.tabs.splice(this.tabs.indexOf(tab), 1);
  }
}

/** One load of the plugin: a store read from the vault, a chat view, delivery. */
async function loadPlugin(adapter: ReturnType<typeof createDurableInMemoryVaultAdapter>, runtime: FakeRuntime) {
  const inbox = new InboxStore(new VaultDurableStorage(adapter));
  await inbox.load();
  const view = new FakeChatView(runtime);
  const views = [view];
  const host: InboxDeliveryHost = {
    inbox,
    getAllViews: () => views,
    findConversationAcrossViews: () => null,
    getConversationById: async id => runtime.conversations.get(id) ?? null,
    getHistoryHydration: () => ({ outcome: 'complete' }),
    activateView: async () => undefined,
    whenChatViewsReady: () => view.restoring,
    loadChatViews: () => view.restoring,
    isProviderEnabled: () => true,
  };
  const plugin = {
    settings: { humanInboxEnabled: true },
    inbox,
    getConversationSync: (id: string) => runtime.conversations.get(id) ?? null,
  };
  return { inbox, view, deliverer: new InboxDeliverer(host, { pollMs: 1 }), plugin };
}

function markers(messages: readonly Message[], id: string): number {
  return messages.filter(message => message.role === 'user' && message.content.includes(inboxMarker(id))).length;
}

describe('delivering to a closed thread, across a reload', () => {
  it('reopens the thread unfocused, puts the answer in once, and does not send it again after a reload', async () => {
    const adapter = createDurableInMemoryVaultAdapter();
    const runtime = new FakeRuntime();
    runtime.conversations.set('conv-dev', {
      providerId: 'claude',
      title: 'Developer · T-007',
      messages: [{ role: 'user', content: 'Build step 3' }, { role: 'assistant', content: 'On it.' }],
    });

    // First load. The person is reading another chat; the Developer's tab is open behind it.
    const first = await loadPlugin(adapter, runtime);
    runtime.conversations.set('conv-other', { providerId: 'claude', title: 'Other', messages: [] });
    const other = first.view.open('conv-other', { bound: true, activate: true });
    const developer = first.view.open('conv-dev', { bound: true, activate: false });

    // Register, through the tool's host half, from the Developer's tab.
    const asker = humanAskerFor(first.plugin as never, {
      id: developer.id,
      providerId: 'claude',
      conversationId: 'conv-dev',
      state: { currentConversationId: 'conv-dev' },
    })!;
    const asked = await asker.ask({
      kind: 'decision',
      question: 'Which retry policy?',
      options: [{ label: 'Retry 3x', recommended: true }, { label: 'Never' }],
    });
    if (!asked.ok) throw new Error(asked.message);
    const id = asked.id;

    // Close the tab, then answer from the Inbox view (what it calls: save, then deliver).
    first.view.close(developer);
    await first.inbox.answer(id, { optionId: 'a', text: 'and log each retry' });
    await expect(first.deliverer.deliver(id)).resolves.toBe('delivered');

    // Reopened, unfocused: the person's tab is still in front.
    expect(first.view.opened).toEqual([{ conversationId: 'conv-dev', options: { activate: false, bypassTabLimit: true } }]);
    expect(first.view.activeTabId).toBe(other.id);
    const resumed = first.view.tabs.find(tab => tab.conversationId === 'conv-dev')!;
    expect(resumed.state.currentConversationId).toBe('conv-dev');
    // Exactly one answer, in the conversation the question came from, after its history.
    const transcript = runtime.conversations.get('conv-dev')!.messages;
    expect(markers(transcript, id)).toBe(1);
    expect(transcript[0]).toEqual({ role: 'user', content: 'Build step 3' });
    expect(transcript[2].content).toBe(
      `${inboxMarker(id)} User's answer/choice to your question "Which retry policy?":\n`
      + 'Chosen: Retry 3x\nWritten: and log each retry',
    );
    expect(first.inbox.get(id)?.delivery).toMatchObject({ state: 'delivered', attempts: 1 });

    // Reload: a new store from the same files, a fresh chat view, the start-up pass.
    first.deliverer.dispose();
    const second = await loadPlugin(adapter, runtime);
    second.view.open('conv-dev', { bound: false, activate: true });
    const turnsBefore = runtime.turns.length;

    await second.deliverer.deliverWaiting();
    await second.deliverer.deliver(id);

    expect(runtime.turns).toHaveLength(turnsBefore);
    expect(markers(runtime.conversations.get('conv-dev')!.messages, id)).toBe(1);
    expect(second.inbox.get(id)?.delivery).toMatchObject({ state: 'delivered', attempts: 1 });
  });

  it('settles a send that a reload cut off from the transcript, without sending it twice', async () => {
    const adapter = createDurableInMemoryVaultAdapter();
    const runtime = new FakeRuntime();
    runtime.conversations.set('conv-dev', { providerId: 'claude', title: 'Developer', messages: [] });
    const first = await loadPlugin(adapter, runtime);
    const asker = humanAskerFor(first.plugin as never, {
      id: 'tab-1', providerId: 'claude', conversationId: 'conv-dev', state: { currentConversationId: 'conv-dev' },
    })!;
    const asked = await asker.ask({ kind: 'task', question: 'Sign in to the dashboard' });
    if (!asked.ok) throw new Error(asked.message);
    await first.inbox.answer(asked.id, {});
    // The attempt was written and the message landed, and then the plugin
    // stopped before "delivered" was written.
    await first.inbox.beginDelivery(asked.id);
    runtime.turn('conv-dev', `${inboxMarker(asked.id)} User's report on your task "Sign in to the dashboard": the task is done.`);

    const second = await loadPlugin(adapter, runtime);
    expect(second.inbox.get(asked.id)?.delivery?.state).toBe('delivering');
    await second.deliverer.deliverWaiting();

    expect(runtime.turns).toHaveLength(1);
    expect(second.inbox.get(asked.id)?.delivery).toMatchObject({ state: 'delivered', attempts: 1 });
  });
  it('holds two answers across a reload without sending them, then sends them as one message, once (§6.6)', async () => {
    const adapter = createDurableInMemoryVaultAdapter();
    const runtime = new FakeRuntime();
    runtime.conversations.set('conv-dev', { providerId: 'claude', title: 'Developer', messages: [] });
    const first = await loadPlugin(adapter, runtime);
    const asker = humanAskerFor(first.plugin as never, {
      id: 'tab-1', providerId: 'claude', conversationId: 'conv-dev', state: { currentConversationId: 'conv-dev' },
    })!;
    const one = await asker.ask({ kind: 'decision', question: 'Which retry policy?', options: [{ label: 'Retry 3x' }, { label: 'Never' }] });
    const two = await asker.ask({ kind: 'task', question: 'Sign in to the dashboard' });
    const three = await asker.ask({ kind: 'task', question: 'Tag the release' });
    if (!one.ok || !two.ok || !three.ok) throw new Error('not registered');
    await first.inbox.answer(one.id, { optionId: 'a' });
    await first.inbox.answer(two.id, {});
    // One item is still open: nothing goes on its own.
    await first.deliverer.sendHeldIfAllAnswered('conv-dev');
    expect(runtime.turns).toHaveLength(0);

    // Reload: the start-up pass does not send what the person has not sent.
    first.deliverer.dispose();
    const second = await loadPlugin(adapter, runtime);
    await second.deliverer.deliverWaiting();
    expect(runtime.turns).toHaveLength(0);
    expect(second.inbox.get(one.id)?.delivery).toMatchObject({ state: 'pending', held: true });

    // The last open item is answered: everything held goes, as one message.
    await second.inbox.answer(three.id, { text: 'v2.1.0' });
    await second.deliverer.sendHeldIfAllAnswered('conv-dev');

    expect(runtime.turns).toHaveLength(1);
    const transcript = runtime.conversations.get('conv-dev')!.messages;
    for (const id of [one.id, two.id, three.id]) {
      expect(markers(transcript, id)).toBe(1);
      expect(second.inbox.get(id)?.delivery).toMatchObject({ state: 'delivered', attempts: 1 });
    }

    // And another reload sends nothing again.
    second.deliverer.dispose();
    const third = await loadPlugin(adapter, runtime);
    await third.deliverer.deliverWaiting();
    await third.deliverer.sendHeldIfAllAnswered('conv-dev');
    expect(runtime.turns).toHaveLength(1);
  });
});
