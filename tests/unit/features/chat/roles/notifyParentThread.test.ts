import {
  notifyAfterTurnEnded,
  notifyParentOfFinishedChild,
} from '@/features/chat/roles/notifyParentThread';

jest.mock('@/features/chat/tabs/Tab', () => ({
  getTabTitle: (tab: { title?: string }) => tab.title ?? '',
}));

let nextParent = 0;

function setup(options: {
  parentOpen?: boolean;
  parentStreaming?: boolean;
  /** Restored at start and never shown: the tab holds the id, its state does not. */
  parentUnbound?: boolean;
  /** What loading the conversation into the tab does; it binds by default. */
  switchTo?: (id: string) => Promise<void>;
} = {}) {
  const conversationId = `conv-parent-${nextParent++}`;
  const state = {
    currentConversationId: options.parentUnbound ? null as string | null : conversationId,
    isStreaming: options.parentStreaming === true,
    isSwitchingConversation: false,
    isCreatingConversation: false,
  };
  /** The conversation the tab was bound to when each notice went out. */
  const boundAtSend: (string | null)[] = [];
  const sendMessage = jest.fn(async (_options: { content: string }) => {
    boundAtSend.push(state.currentConversationId);
  });
  const switchTo = jest.fn(options.switchTo ?? (async (id: string) => {
    state.currentConversationId = id;
  }));
  const parent = {
    id: 'tab-parent',
    conversationId,
    state,
    controllers: { inputController: { sendMessage }, conversationController: { switchTo } },
  };
  const manager = { getAllTabs: () => (options.parentOpen === false ? [] : [parent]) };
  const recordDebugLog = jest.fn();
  const plugin = { getAllViews: () => [{ getTabManager: () => manager }], recordDebugLog };
  const child = (title: string, parentId: string | undefined = conversationId) => ({
    title,
    role: { notePath: 'Roles/Developer.md', ...(parentId ? { parent: { conversationId: parentId } } : {}) },
  });
  return { plugin, parent, sendMessage, switchTo, boundAtSend, recordDebugLog, child, conversationId };
}

describe('telling a parent its children finished', () => {
  beforeEach(() => jest.useFakeTimers());
  afterEach(() => jest.useRealTimers());

  it('sends the parent a message naming the child, after a short wait', () => {
    const { plugin, sendMessage, child } = setup();

    notifyParentOfFinishedChild(plugin as never, child('T-001 Developer') as never);
    expect(sendMessage).not.toHaveBeenCalled();
    jest.advanceTimersByTime(2000);

    expect(sendMessage).toHaveBeenCalledTimes(1);
    expect(sendMessage).toHaveBeenCalledWith({
      content: expect.stringContaining('"T-001 Developer"'),
    });
  });

  it('tells children that end together in one message', () => {
    const { plugin, sendMessage, child } = setup();

    notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
    jest.advanceTimersByTime(500);
    notifyParentOfFinishedChild(plugin as never, child('T-002') as never);
    notifyParentOfFinishedChild(plugin as never, child('T-002') as never);
    jest.advanceTimersByTime(2000);

    expect(sendMessage).toHaveBeenCalledTimes(1);
    const { content } = sendMessage.mock.calls[0][0];
    expect(content).toContain('"T-001", "T-002"');
    expect(content.match(/T-002/g)).toHaveLength(1);
  });

  it('holds the notice while the parent is working, and sends it once it stops', () => {
    const { plugin, parent, sendMessage, child } = setup({ parentStreaming: true });

    notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
    notifyParentOfFinishedChild(plugin as never, child('T-002') as never);
    jest.advanceTimersByTime(5000);
    expect(sendMessage).not.toHaveBeenCalled();

    parent.state.isStreaming = false;
    notifyAfterTurnEnded(plugin as never, parent as never);
    jest.advanceTimersByTime(2000);

    expect(sendMessage).toHaveBeenCalledTimes(1);
    expect(sendMessage.mock.calls[0][0].content).toContain('"T-001", "T-002"');
  });

  it('has nothing to say when a thread stops and no child finished', () => {
    const { plugin, parent, sendMessage } = setup();

    notifyAfterTurnEnded(plugin as never, parent as never);
    jest.advanceTimersByTime(5000);

    expect(sendMessage).not.toHaveBeenCalled();
  });

  it('says nothing for a thread nobody started', () => {
    const { plugin, sendMessage, child } = setup();

    notifyParentOfFinishedChild(plugin as never, child('T-001', '') as never);
    jest.advanceTimersByTime(5000);

    expect(sendMessage).not.toHaveBeenCalled();
  });

  it('says nothing when the parent tab is gone', () => {
    const { plugin, sendMessage, child } = setup({ parentOpen: false });

    notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
    jest.advanceTimersByTime(5000);

    expect(sendMessage).not.toHaveBeenCalled();
  });

  it('loads the conversation into a parent tab restored and never shown, then sends into it', async () => {
    const { plugin, sendMessage, switchTo, boundAtSend, child, conversationId } = setup({ parentUnbound: true });

    notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
    await jest.advanceTimersByTimeAsync(2000);

    expect(switchTo).toHaveBeenCalledWith(conversationId);
    expect(sendMessage).toHaveBeenCalledTimes(1);
    // Sent from a tab holding the parent's conversation, so the turn continues its session.
    expect(boundAtSend).toEqual([conversationId]);
  });

  it('does not load a parent tab that already has its conversation', async () => {
    const { plugin, sendMessage, switchTo, child } = setup();

    notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
    await jest.advanceTimersByTimeAsync(2000);

    expect(switchTo).not.toHaveBeenCalled();
    expect(sendMessage).toHaveBeenCalledTimes(1);
  });

  it('keeps the notice when the parent tab cannot be bound, and sends it at the next chance', async () => {
    let failing = true;
    const { plugin, parent, sendMessage, boundAtSend, recordDebugLog, child, conversationId } = setup({
      parentUnbound: true,
      switchTo: async (id: string) => {
        if (failing) throw new Error('could not load');
        parent.state.currentConversationId = id;
      },
    });

    notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
    await jest.advanceTimersByTimeAsync(2000);

    expect(sendMessage).not.toHaveBeenCalled();
    expect(recordDebugLog).toHaveBeenCalledWith(expect.objectContaining({
      event: 'threads.parentNoticeNotBound',
      level: 'warn',
    }));

    failing = false;
    notifyParentOfFinishedChild(plugin as never, child('T-002') as never);
    await jest.advanceTimersByTimeAsync(2000);

    expect(sendMessage).toHaveBeenCalledTimes(1);
    expect(sendMessage.mock.calls[0][0].content).toContain('"T-001", "T-002"');
    expect(boundAtSend).toEqual([conversationId]);
  });

  it('sends once when another child finishes while the parent tab is being bound', async () => {
    let release: () => void = () => undefined;
    const { plugin, parent, sendMessage, child } = setup({
      parentUnbound: true,
      switchTo: (id: string) => new Promise<void>(resolve => {
        release = () => {
          parent.state.currentConversationId = id;
          resolve();
        };
      }),
    });

    notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
    await jest.advanceTimersByTimeAsync(2000);
    notifyParentOfFinishedChild(plugin as never, child('T-002') as never);
    await jest.advanceTimersByTimeAsync(2000);
    expect(sendMessage).not.toHaveBeenCalled();

    release();
    await jest.advanceTimersByTimeAsync(2000);

    expect(sendMessage).toHaveBeenCalledTimes(1);
    expect(sendMessage.mock.calls[0][0].content).toContain('"T-001", "T-002"');
  });
});
