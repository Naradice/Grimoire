import { closeChildThread } from '@/features/chat/roles/closeChildThread';

interface FakeTab {
  id: string;
  title: string;
  conversationId: string | null;
  role?: { notePath: string; parent?: { conversationId: string } };
  state: { currentConversationId: string | null; isStreaming: boolean; queue: { size: number } };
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
  inbox?: { conversationId: string; status: string }[];
  closeResult?: boolean;
} = {}) {
  const parent = tab('tab-parent', 'conv-parent', { role: { notePath: 'Roles/PM.md' } });
  const tabs = [parent, ...(options.tabs ?? [child('tab-child', 'conv-child', { title: 'T-001' })])];
  const closeTab = jest.fn(async (tabId: string) => {
    if (options.closeResult === false) return false;
    tabs.splice(tabs.findIndex(candidate => candidate.id === tabId), 1);
    return true;
  });
  const manager = {
    getAllTabs: () => tabs,
    closeTab,
    isWorkingInBackground: (tabId: string) => (options.background ?? []).includes(tabId),
  };
  const deleteConversation = jest.fn();
  const plugin = {
    deleteConversation,
    getAllViews: () => [{ getTabManager: () => manager }],
    inbox: {
      isReady: () => true,
      entries: () => (options.inbox ?? []).map(item => ({
        item: { status: item.status, origin: { conversationId: item.conversationId } },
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
    expect(context.closeTab).toHaveBeenCalledWith('tab-child', false);
    // Only the tab: the conversation stays, to be opened again.
    expect(context.deleteConversation).not.toHaveBeenCalled();
  });

  it('finds a child by its title', async () => {
    const context = setup();

    expect(await close(context, ' t-001 ')).toMatchObject({ ok: true });
    expect(context.closeTab).toHaveBeenCalledWith('tab-child', false);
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
