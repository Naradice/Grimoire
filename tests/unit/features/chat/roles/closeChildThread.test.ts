import { closeChildThread } from '@/features/chat/roles/closeChildThread';
import { notifyParentOfFinishedChild } from '@/features/chat/roles/notifyParentThread';

jest.mock('@/features/chat/tabs/Tab', () => ({
  getTabTitle: (tab: { title?: string }) => tab.title ?? '',
}));

interface FakeTab {
  id: string;
  title: string;
  conversationId: string | null;
  role?: { notePath: string; parent?: { conversationId: string } };
  state: {
    currentConversationId: string | null;
    isStreaming: boolean;
    queue: { size: number };
    isSwitchingConversation?: boolean;
  };
  hasUnread?: boolean;
}

interface FakeInboxItem {
  conversationId: string;
  status: string;
  delivery?: { state: string; held?: true };
}

function tab(id: string, conversationId: string, extra: Partial<FakeTab> = {}): FakeTab {
  return {
    id,
    title: id,
    conversationId,
    state: { currentConversationId: conversationId, isStreaming: false, queue: { size: 0 } },
    ...extra,
  };
}

function child(id: string, conversationId: string, extra: Partial<FakeTab> = {}): FakeTab {
  return tab(id, conversationId, {
    role: { notePath: 'Roles/Developer.md', parent: { conversationId: 'conv-parent' } },
    ...extra,
  });
}

function setup(options: {
  tabs?: FakeTab[];
  background?: string[];
  inbox?: FakeInboxItem[];
  closeResult?: boolean;
  activeTabId?: string;
  save?: () => Promise<void>;
} = {}) {
  const parent = tab('tab-parent', 'conv-parent', { role: { notePath: 'Roles/PM.md' } });
  const tabs = [parent, ...(options.tabs ?? [child('tab-child', 'conv-child', { title: 'T-001' })])];
  // Like TabManager.closeTab: save first, then ask again before the tab goes.
  const closeTab = jest.fn(async (tabId: string, _force?: boolean, stillClosable?: () => boolean) => {
    if (options.closeResult === false) return false;
    await options.save?.();
    if (stillClosable && !stillClosable()) return false;
    tabs.splice(tabs.findIndex(candidate => candidate.id === tabId), 1);
    return true;
  });
  const manager = {
    getAllTabs: () => tabs,
    closeTab,
    isWorkingInBackground: (tabId: string) => (options.background ?? []).includes(tabId),
    getActiveTabId: () => options.activeTabId ?? 'tab-parent',
  };
  const deleteConversation = jest.fn();
  const plugin = {
    deleteConversation,
    getAllViews: () => [{ getTabManager: () => manager }],
    inbox: {
      isReady: () => true,
      entries: () => (options.inbox ?? []).map(item => ({
        item: {
          status: item.status,
          origin: { conversationId: item.conversationId },
          ...(item.delivery ? { delivery: { attempts: 0, lastAttemptAt: 0, deliveredAt: 0, ...item.delivery } } : {}),
        },
        updatedAt: 0,
      })),
    },
  };
  return { plugin, parent, closeTab, deleteConversation, titleOf: (candidate: FakeTab) => candidate.title };
}

async function close(context: ReturnType<typeof setup>, thread: string) {
  return closeChildThread(context.plugin as never, context.parent as never, { thread }, context.titleOf as never);
}

describe('closing a thread this one started', () => {
  it('closes an idle child by the id start_thread returned, without force', async () => {
    const context = setup();

    const outcome = await close(context, 'conv-child');

    expect(outcome).toEqual({ ok: true, title: 'T-001', openInboxItems: 0 });
    expect(context.closeTab).toHaveBeenCalledWith('tab-child', false, expect.any(Function));
    // Only the tab: the conversation stays, to be opened again.
    expect(context.deleteConversation).not.toHaveBeenCalled();
  });

  it('finds a child by its title', async () => {
    const context = setup();

    expect(await close(context, ' t-001 ')).toMatchObject({ ok: true });
    expect(context.closeTab).toHaveBeenCalledWith('tab-child', false, expect.any(Function));
  });

  it('refuses a thread it did not start', async () => {
    const context = setup({ tabs: [tab('tab-other', 'conv-other', { title: 'Other' })] });

    const outcome = await close(context, 'conv-other');

    expect(outcome).toMatchObject({ ok: false, reason: 'not-yours' });
    expect(context.closeTab).not.toHaveBeenCalled();
  });

  it('refuses itself', async () => {
    const context = setup();

    expect(await close(context, 'conv-parent')).toMatchObject({ ok: false, reason: 'not-yours' });
  });

  it('says so when no open thread matches', async () => {
    const context = setup();

    expect(await close(context, 'conv-gone')).toMatchObject({ ok: false, reason: 'not-found' });
  });

  it('refuses a title two children share, naming their ids', async () => {
    const context = setup({
      tabs: [child('tab-a', 'conv-a', { title: 'Dev' }), child('tab-b', 'conv-b', { title: 'Dev' })],
    });

    const outcome = await close(context, 'Dev');

    expect(outcome).toMatchObject({ ok: false, reason: 'ambiguous' });
    expect(outcome.ok === false && outcome.message).toContain('conv-a');
    expect(outcome.ok === false && outcome.message).toContain('conv-b');
    expect(context.closeTab).not.toHaveBeenCalled();
  });

  it.each([
    ['streaming', child('tab-child', 'conv-child', {
      state: { currentConversationId: 'conv-child', isStreaming: true, queue: { size: 0 } },
    }), []],
    ['holding a queued message', child('tab-child', 'conv-child', {
      state: { currentConversationId: 'conv-child', isStreaming: false, queue: { size: 1 } },
    }), []],
    ['working in the background', child('tab-child', 'conv-child'), ['tab-child']],
  ])('refuses a child that is %s', async (_label, working, background) => {
    const context = setup({ tabs: [working], background });

    const outcome = await close(context, 'conv-child');

    expect(outcome).toMatchObject({ ok: false, reason: 'working' });
    expect(context.closeTab).not.toHaveBeenCalled();
  });

  it.each([
    ['starts a turn', (working: FakeTab) => { working.state.isStreaming = true; }],
    ['queues a message', (working: FakeTab) => { working.state.queue.size = 1; }],
    ['starts background work', (_working: FakeTab, options: { background: string[] }) => {
      options.background.push('tab-child');
    }],
    ['gets an answer delivered', (_working: FakeTab, options: { inbox: FakeInboxItem[] }) => {
      options.inbox.push({ conversationId: 'conv-child', status: 'answered', delivery: { state: 'delivering' } });
    }],
  ])('keeps a child that %s while its conversation is being saved', async (_label, startWork) => {
    let finishSave: () => void = () => undefined;
    const working = child('tab-child', 'conv-child', { title: 'T-001' });
    const options = {
      tabs: [working],
      background: [] as string[],
      inbox: [] as FakeInboxItem[],
      save: () => new Promise<void>(resolve => { finishSave = resolve; }),
    };
    const context = setup(options);

    const closing = close(context, 'conv-child');
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(context.closeTab).toHaveBeenCalled();
    startWork(working, options);
    finishSave();

    expect(await closing).toMatchObject({ ok: false, reason: 'working' });
    expect(context.plugin.getAllViews()[0].getTabManager().getAllTabs()).toContain(working);
  });

  it('closes a child with open inbox items and says the answers will reopen it', async () => {
    const context = setup({
      inbox: [
        { conversationId: 'conv-child', status: 'open' },
        { conversationId: 'conv-child', status: 'answered' },
        { conversationId: 'conv-other', status: 'open' },
      ],
    });

    const outcome = await close(context, 'conv-child');

    expect(outcome).toEqual({ ok: true, title: 'T-001', openInboxItems: 1 });
    expect(context.closeTab).toHaveBeenCalled();
  });

  it.each([
    ['an answer being delivered', { state: 'delivering' }],
    ['an answer waiting to be delivered', { state: 'pending' }],
  ])('refuses a child with %s, which would fail if its tab went', async (_label, delivery) => {
    const context = setup({ inbox: [{ conversationId: 'conv-child', status: 'answered', delivery }] });

    const outcome = await close(context, 'conv-child');

    expect(outcome).toMatchObject({ ok: false, reason: 'working' });
    expect(context.closeTab).not.toHaveBeenCalled();
  });

  it('closes a child whose answers are held for the person to send', async () => {
    const context = setup({
      inbox: [
        { conversationId: 'conv-child', status: 'answered', delivery: { state: 'pending', held: true } },
        { conversationId: 'conv-child', status: 'answered', delivery: { state: 'delivered' } },
        { conversationId: 'conv-other', status: 'answered', delivery: { state: 'delivering' } },
      ],
    });

    expect(await close(context, 'conv-child')).toMatchObject({ ok: true });
    expect(context.closeTab).toHaveBeenCalled();
  });

  it('refuses a child still loading its conversation', async () => {
    const context = setup({
      tabs: [child('tab-child', 'conv-child', {
        state: { currentConversationId: 'conv-child', isStreaming: false, queue: { size: 0 }, isSwitchingConversation: true },
      })],
    });

    expect(await close(context, 'conv-child')).toMatchObject({ ok: false, reason: 'working' });
    expect(context.closeTab).not.toHaveBeenCalled();
  });

  it('refuses the tab the person is looking at', async () => {
    const context = setup({ activeTabId: 'tab-child' });

    const outcome = await close(context, 'conv-child');

    expect(outcome).toMatchObject({ ok: false, reason: 'shown' });
    expect(context.closeTab).not.toHaveBeenCalled();
  });

  it('closes a child the person has not read yet', async () => {
    const context = setup({ tabs: [child('tab-child', 'conv-child', { title: 'T-001', hasUnread: true })] });

    expect(await close(context, 'conv-child')).toMatchObject({ ok: true });
  });

  it('refuses a grandchild: only the direct parent may close a thread', async () => {
    const grandchild = tab('tab-grandchild', 'conv-grandchild', {
      title: 'T-002',
      role: { notePath: 'Roles/QA.md', parent: { conversationId: 'conv-child' } },
    });
    const context = setup({ tabs: [child('tab-child', 'conv-child', { title: 'T-001' }), grandchild] });

    expect(await close(context, 'conv-grandchild')).toMatchObject({ ok: false, reason: 'not-yours' });
    expect(await close(context, 'T-002')).toMatchObject({ ok: false, reason: 'not-yours' });
    expect(context.closeTab).not.toHaveBeenCalled();
  });

  it('drops the closed child from the finished notice the parent has not had yet', async () => {
    jest.useFakeTimers();
    try {
      const context = setup({
        tabs: [child('tab-child', 'conv-child', { title: 'T-001' }), child('tab-other', 'conv-other', { title: 'T-003' })],
      });
      const sendMessage = jest.fn(async (_options: { content: string }) => undefined);
      Object.assign(context.parent, { controllers: { inputController: { sendMessage } } });
      const [, closing, other] = context.plugin.getAllViews()[0].getTabManager().getAllTabs();
      notifyParentOfFinishedChild(context.plugin as never, closing as never);
      notifyParentOfFinishedChild(context.plugin as never, other as never);

      expect(await close(context, 'conv-child')).toMatchObject({ ok: true });
      jest.advanceTimersByTime(5000);

      expect(sendMessage).toHaveBeenCalledTimes(1);
      expect(sendMessage.mock.calls[0][0].content).toContain('"T-003"');
      expect(sendMessage.mock.calls[0][0].content).not.toContain('T-001');
    } finally {
      jest.useRealTimers();
    }
  });

  it('reports a tab the manager would not close', async () => {
    const context = setup({ closeResult: false });

    expect(await close(context, 'conv-child')).toMatchObject({ ok: false, reason: 'unavailable' });
  });

  it('needs a conversation of its own to know its children', async () => {
    const context = setup();
    context.parent.state.currentConversationId = null;
    context.parent.conversationId = null;

    expect(await close(context, 'conv-child')).toMatchObject({ ok: false, reason: 'unavailable' });
  });
});
