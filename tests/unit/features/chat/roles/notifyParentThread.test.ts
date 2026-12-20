import {
  forgetFinishedChild,
  notifyAfterTurnEnded,
  notifyParentOfFinishedChild,
} from '@/features/chat/roles/notifyParentThread';

jest.mock('@/app/execution/core/coreManagedThread', () => ({
  isRegisteredManagedThread: (id: string) => id.startsWith('conv-managed'),
}));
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
  /** The open tabs; a test closes or reopens the parent by changing it. */
  const tabs: unknown[] = options.parentOpen === false ? [] : [parent];
  /** Conversations a view is opening again, before their tab is there. */
  const mounting = new Set<string>();
  const holds = (tab: unknown, id: string) => {
    const held = tab as { conversationId: string; state: { currentConversationId: string | null } };
    return (held.state.currentConversationId ?? held.conversationId) === id;
  };
  /** Ends the opening of a conversation `mounting` has; until then its mounting does not return. */
  const mounted = new Map<string, () => void>();
  const whenMounted = (id: string) => (mounting.has(id)
    ? new Promise<void>(resolve => { mounted.set(id, resolve); })
    : null);
  const manager = {
    getAllTabs: () => tabs,
    holdsConversation: (id: string) => mounting.has(id) || tabs.some(tab => holds(tab, id)),
    whenMounted,
  };
  const recordDebugLog = jest.fn();
  const plugin = { getAllViews: () => [{ getTabManager: () => manager }], recordDebugLog };
  const child = (title: string, parentId: string | undefined = conversationId) => ({
    title,
    role: { notePath: 'Roles/Developer.md', ...(parentId ? { parent: { conversationId: parentId } } : {}) },
  });
  return { plugin, parent, tabs, mounting, mounted, sendMessage, switchTo, boundAtSend, recordDebugLog, child, conversationId };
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

  it('leaves it to Core when the child ended its task in the turn the plugin ran', async () => {
    const { plugin, sendMessage, child } = setup();
    // Core's answer: a task that ended since the turn was asked still counts; one that ended earlier does not.
    const isCoreTaskThread = jest.fn(async (_id: string, turnAskedAt?: number) => turnAskedAt === 1000);
    const worker = (askedAt: number) => ({
      ...child('Developer'),
      conversationId: 'conv-managed-1',
      state: { messages: [{ id: 'u1', role: 'user', content: 'answer', timestamp: askedAt }] },
    });

    notifyParentOfFinishedChild({ ...plugin, isCoreTaskThread } as never, worker(1000) as never);
    await jest.advanceTimersByTimeAsync(5000);
    expect(sendMessage).not.toHaveBeenCalled();

    notifyParentOfFinishedChild({ ...plugin, isCoreTaskThread } as never, worker(2000) as never);
    await jest.advanceTimersByTimeAsync(5000);
    expect(sendMessage).toHaveBeenCalledTimes(1);
  });

  it('says nothing while the child only waits, and reports the turn that ends its work', async () => {
    const { plugin, sendMessage, child } = setup();
    let waiting = true;
    const isCoreThreadWaiting = async () => waiting;
    const worker = { ...child('Developer'), conversationId: 'conv-waiting-1' };

    notifyParentOfFinishedChild({ ...plugin, isCoreThreadWaiting } as never, worker as never);
    await jest.advanceTimersByTimeAsync(5000);
    expect(sendMessage).not.toHaveBeenCalled();

    waiting = false;
    notifyParentOfFinishedChild({ ...plugin, isCoreThreadWaiting } as never, worker as never);
    await jest.advanceTimersByTimeAsync(5000);
    expect(sendMessage).toHaveBeenCalledTimes(1);
  });

  it('says a child failed and why, not that it finished', () => {
    const { plugin, sendMessage, child } = setup();
    const failed = { ...child('T-001 QA'), state: { turnFailure: 'Usage limit.\nTry again later.', messages: [] } };

    notifyParentOfFinishedChild(plugin as never, failed as never);
    jest.advanceTimersByTime(2000);

    const { content } = sendMessage.mock.calls[0][0];
    expect(content).toContain('The thread "T-001 QA" that you started failed');
    expect(content).toContain('> Usage limit. Try again later.');
    expect(content).not.toContain('finished its turn');
  });

  it('tells apart the failed one among several children', () => {
    const { plugin, sendMessage, child } = setup();

    notifyParentOfFinishedChild(plugin as never, child('A') as never);
    notifyParentOfFinishedChild(plugin as never, { ...child('B'), state: { turnFailure: 'Boom.' } } as never);
    jest.advanceTimersByTime(2000);

    const { content } = sendMessage.mock.calls[0][0];
    expect(content).not.toContain('have finished their turns');
    expect(content).toContain('"B" failed');
    expect(content).not.toContain('"A" failed');
  });

  const replying = (title: string, ...messages: object[]) => ({
    title,
    role: { notePath: 'Roles/Developer.md', parent: { conversationId: 'conv-parent' } },
    state: { currentConversationId: `conv-${title}`, messages },
  });

  it('quotes what the child said last, not what it said while working', () => {
    const { plugin, sendMessage, conversationId } = setup();
    const child = replying('T-001',
      { role: 'user', content: 'Go' },
      {
        role: 'assistant',
        content: 'Looking.Developer started OK',
        contentBlocks: [
          { type: 'text', content: 'Looking.' },
          { type: 'tool_use', toolId: 't' },
          { type: 'text', content: 'Developer started\nOK' },
        ],
      });
    child.role.parent.conversationId = conversationId;

    notifyParentOfFinishedChild(plugin as never, child as never);
    jest.advanceTimersByTime(2000);

    const { content } = sendMessage.mock.calls[0][0];
    expect(content).toContain('> Developer started\n> OK');
    expect(content).not.toContain('Looking.');
  });

  it('quotes only the last message where Core sent the turn as one text', () => {
    const { plugin, sendMessage, conversationId } = setup();
    const whole = "I'll start.\n\n\u001e\n\nNow the tests.\n\n\u001e\n\nOutcome: fixed";
    const child = replying('T-001',
      { role: 'user', content: 'Go' },
      { role: 'assistant', content: whole, contentBlocks: [{ type: 'text', content: whole }] });
    child.role.parent.conversationId = conversationId;

    notifyParentOfFinishedChild(plugin as never, child as never);
    jest.advanceTimersByTime(2000);

    const { content } = sendMessage.mock.calls[0][0];
    expect(content).toContain('> Outcome: fixed');
    expect(content).not.toContain("I'll start");
    expect(content).not.toContain('Now the tests');
  });

  it('cuts a long reply and says so, and quotes none from before the last message', () => {
    const { plugin, sendMessage, conversationId } = setup();
    const long = replying('long', { role: 'assistant', content: 'x'.repeat(9000) });
    const silent = replying('silent',
      { role: 'assistant', content: 'an earlier answer' },
      { role: 'user', content: 'again' });
    for (const child of [long, silent]) child.role.parent.conversationId = conversationId;

    notifyParentOfFinishedChild(plugin as never, long as never);
    notifyParentOfFinishedChild(plugin as never, silent as never);
    jest.advanceTimersByTime(2000);

    const { content } = sendMessage.mock.calls[0][0];
    expect(content.length).toBeLessThan(5000);
    expect(content).toContain('cut here');
    expect(content).not.toContain('an earlier answer');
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

  describe('while the parent tab is being bound', () => {
    /** A parent restored and never shown, whose loading the test finishes with `release`. */
    function setupHeld() {
      const held: { release: () => void } = { release: () => undefined };
      const made = setup({
        parentUnbound: true,
        switchTo: (id: string) => new Promise<void>(resolve => {
          held.release = () => {
            made.parent.state.currentConversationId = id;
            resolve();
          };
        }),
      });
      return { ...made, held };
    }

    it('says nothing when the finished child is closed meanwhile', async () => {
      const { plugin, sendMessage, child, held } = setupHeld();
      // A child tab has an id, which closing it forgets the notice by.
      const finished = { ...child('T-001'), id: 'tab-child-1' };

      notifyParentOfFinishedChild(plugin as never, finished as never);
      await jest.advanceTimersByTimeAsync(2000);
      forgetFinishedChild(finished as never);
      held.release();
      await jest.advanceTimersByTimeAsync(5000);

      expect(sendMessage).not.toHaveBeenCalled();
    });

    it('says nothing when the parent tab is closed meanwhile', async () => {
      const { plugin, tabs, sendMessage, child, held } = setupHeld();

      notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
      await jest.advanceTimersByTimeAsync(2000);
      tabs.length = 0;
      held.release();
      await jest.advanceTimersByTimeAsync(5000);

      expect(sendMessage).not.toHaveBeenCalled();
    });

    it('waits for the parent\'s own turn to end when it starts one meanwhile', async () => {
      const { plugin, parent, sendMessage, child, held } = setupHeld();

      notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
      await jest.advanceTimersByTimeAsync(2000);
      parent.state.isStreaming = true;
      held.release();
      await jest.advanceTimersByTimeAsync(5000);
      expect(sendMessage).not.toHaveBeenCalled();

      parent.state.isStreaming = false;
      notifyAfterTurnEnded(plugin as never, parent as never);
      await jest.advanceTimersByTimeAsync(2000);

      expect(sendMessage).toHaveBeenCalledTimes(1);
      expect(sendMessage.mock.calls[0][0].content).toContain('"T-001"');
    });

    it('keeps the notice when loading returns without binding the tab', async () => {
      const { plugin, parent, sendMessage, switchTo, recordDebugLog, child, conversationId } = setup({
        parentUnbound: true,
        switchTo: async () => undefined,
      });

      notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
      await jest.advanceTimersByTimeAsync(2000);

      expect(switchTo).toHaveBeenCalledTimes(1);
      expect(sendMessage).not.toHaveBeenCalled();
      expect(recordDebugLog).toHaveBeenCalledWith(expect.objectContaining({
        event: 'threads.parentNoticeNotBound',
        level: 'warn',
      }));

      switchTo.mockImplementation(async (id: string) => {
        parent.state.currentConversationId = id;
      });
      notifyParentOfFinishedChild(plugin as never, child('T-002') as never);
      await jest.advanceTimersByTimeAsync(2000);

      expect(sendMessage).toHaveBeenCalledTimes(1);
      expect(sendMessage.mock.calls[0][0].content).toContain('"T-001", "T-002"');
      expect(parent.state.currentConversationId).toBe(conversationId);
    });

    it('gives up on loading that does not return, keeps the notice, and tries again once it has returned', async () => {
      const held: { release: () => void } = { release: () => undefined };
      const { plugin, parent, sendMessage, switchTo, recordDebugLog, child, conversationId } = setup({
        parentUnbound: true,
        // Returns, much later, without binding the tab.
        switchTo: () => new Promise<void>(resolve => {
          held.release = resolve;
        }),
      });

      notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
      await jest.advanceTimersByTimeAsync(2000);
      expect(recordDebugLog).not.toHaveBeenCalled();
      await jest.advanceTimersByTimeAsync(60_000);

      expect(sendMessage).not.toHaveBeenCalled();
      expect(recordDebugLog).toHaveBeenCalledWith(expect.objectContaining({
        event: 'threads.parentNoticeNotBound',
        level: 'warn',
      }));

      // The loading given up on is still running: the tab is not loaded a second time beside it.
      notifyParentOfFinishedChild(plugin as never, child('T-002') as never);
      await jest.advanceTimersByTimeAsync(2000);
      expect(switchTo).toHaveBeenCalledTimes(1);
      expect(sendMessage).not.toHaveBeenCalled();

      // Once it has returned, the next chance loads it again.
      held.release();
      await jest.advanceTimersByTimeAsync(0);
      switchTo.mockImplementation(async (id: string) => {
        parent.state.currentConversationId = id;
      });
      notifyParentOfFinishedChild(plugin as never, child('T-003') as never);
      await jest.advanceTimersByTimeAsync(2000);

      expect(switchTo).toHaveBeenCalledTimes(2);
      expect(sendMessage).toHaveBeenCalledTimes(1);
      expect(sendMessage.mock.calls[0][0].content).toContain('"T-001", "T-002", "T-003"');
      expect(parent.state.currentConversationId).toBe(conversationId);
    });

    it('sends into the tab open for the parent now, when its tab was closed and reopened meanwhile', async () => {
      const { plugin, tabs, sendMessage, child, conversationId, held } = setupHeld();

      notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
      await jest.advanceTimersByTimeAsync(2000);

      // Closed and opened again on the same conversation: a new tab, already loaded.
      const reopenedSend = jest.fn(async (_options: { content: string }) => undefined);
      const reopened = {
        id: 'tab-parent-reopened',
        conversationId,
        state: {
          currentConversationId: conversationId as string | null,
          isStreaming: false,
          isSwitchingConversation: false,
          isCreatingConversation: false,
        },
        controllers: {
          inputController: { sendMessage: reopenedSend },
          conversationController: { switchTo: jest.fn(async () => undefined) },
        },
      };
      tabs.splice(0, tabs.length, reopened);
      held.release();
      await jest.advanceTimersByTimeAsync(5000);

      expect(sendMessage).not.toHaveBeenCalled();
      expect(reopenedSend).toHaveBeenCalledTimes(1);
      expect(reopenedSend.mock.calls[0][0].content).toContain('"T-001"');
    });
  });

  describe('when loading the parent returns after the limit', () => {
    it('sends at once when the late loading binds the tab, and only once', async () => {
      const { plugin, sendMessage, switchTo, boundAtSend, child, conversationId, held } = setupLate();

      notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
      await jest.advanceTimersByTimeAsync(2000 + 60_000);
      expect(sendMessage).not.toHaveBeenCalled();

      // No child finishes and no turn ends: the late binding itself is the chance.
      held.release();
      await jest.advanceTimersByTimeAsync(2000);

      expect(sendMessage).toHaveBeenCalledTimes(1);
      expect(sendMessage.mock.calls[0][0].content).toContain('"T-001"');
      expect(boundAtSend).toEqual([conversationId]);
      expect(switchTo).toHaveBeenCalledTimes(1);

      await jest.advanceTimersByTimeAsync(10 * 60_000);
      expect(sendMessage).toHaveBeenCalledTimes(1);
    });

    it('does not load the same tab again while the loading it gave up on still runs', async () => {
      const { plugin, sendMessage, switchTo, child, held } = setupLate();

      notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
      await jest.advanceTimersByTimeAsync(2000 + 60_000);
      notifyParentOfFinishedChild(plugin as never, child('T-002') as never);
      await jest.advanceTimersByTimeAsync(2000);

      expect(switchTo).toHaveBeenCalledTimes(1);
      expect(sendMessage).not.toHaveBeenCalled();

      held.release();
      await jest.advanceTimersByTimeAsync(5000);

      expect(sendMessage).toHaveBeenCalledTimes(1);
      expect(sendMessage.mock.calls[0][0].content).toContain('"T-001", "T-002"');
    });

    it('does not send into the old tab when the parent was reopened in another tab meanwhile', async () => {
      const { plugin, tabs, sendMessage, child, conversationId, held } = setupLate();

      notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
      await jest.advanceTimersByTimeAsync(2000 + 60_000);

      const reopenedSend = jest.fn(async (_options: { content: string }) => undefined);
      tabs.splice(0, tabs.length, {
        id: 'tab-parent-reopened',
        conversationId,
        state: {
          currentConversationId: conversationId as string | null,
          isStreaming: false,
          isSwitchingConversation: false,
          isCreatingConversation: false,
        },
        controllers: {
          inputController: { sendMessage: reopenedSend },
          conversationController: { switchTo: jest.fn(async () => undefined) },
        },
      });
      notifyParentOfFinishedChild(plugin as never, child('T-002') as never);
      await jest.advanceTimersByTimeAsync(2000);
      expect(reopenedSend).toHaveBeenCalledTimes(1);

      held.release();
      await jest.advanceTimersByTimeAsync(5000);

      expect(sendMessage).not.toHaveBeenCalled();
      expect(reopenedSend).toHaveBeenCalledTimes(1);
    });

    it('drops the notice when the parent tab was closed by the time the loading is given up', async () => {
      const { plugin, tabs, parent, sendMessage, child, conversationId } = setup({
        parentUnbound: true,
        switchTo: () => new Promise<void>(() => undefined),
      });

      notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
      await jest.advanceTimersByTimeAsync(2000);
      tabs.length = 0;
      await jest.advanceTimersByTimeAsync(60_000);

      // The parent is opened again later, already loaded, and a turn of it ends:
      // the notice for a parent that was closed is not kept for it.
      parent.state.currentConversationId = conversationId;
      tabs.push(parent);
      notifyAfterTurnEnded(plugin as never, parent as never);
      await jest.advanceTimersByTimeAsync(5000);

      expect(sendMessage).not.toHaveBeenCalled();
    });

    it('keeps the notice when the parent tab was closed but a view is opening the parent again', async () => {
      const { plugin, tabs, parent, mounting, sendMessage, child, conversationId } = setup({
        parentUnbound: true,
        switchTo: () => new Promise<void>(() => undefined),
      });

      notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
      await jest.advanceTimersByTimeAsync(2000);
      tabs.length = 0;
      mounting.add(conversationId);
      await jest.advanceTimersByTimeAsync(60_000);

      // Opened again, loaded, and a turn of it ends: the notice kept goes out.
      mounting.delete(conversationId);
      const reopenedSend = jest.fn(async (_options: { content: string }) => undefined);
      tabs.push({
        ...parent,
        id: 'tab-reopened',
        state: { ...parent.state, currentConversationId: conversationId },
        controllers: { ...parent.controllers, inputController: { sendMessage: reopenedSend } },
      });
      notifyAfterTurnEnded(plugin as never, tabs[0] as never);
      await jest.advanceTimersByTimeAsync(5000);

      expect(sendMessage).not.toHaveBeenCalled();
      expect(reopenedSend).toHaveBeenCalledTimes(1);
    });
  });

  it('keeps the notice when the parent tab is gone but a view is opening the parent again', async () => {
    const { plugin, tabs, parent, mounting, sendMessage, child, conversationId } = setup({ parentOpen: false });
    mounting.add(conversationId);

    notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
    await jest.advanceTimersByTimeAsync(2000);
    expect(sendMessage).not.toHaveBeenCalled();

    mounting.delete(conversationId);
    tabs.push(parent);
    notifyAfterTurnEnded(plugin as never, parent as never);
    await jest.advanceTimersByTimeAsync(5000);

    expect(sendMessage).toHaveBeenCalledTimes(1);
  });

  it('sends the notice kept for a parent being opened again once its tab is mounted', async () => {
    const { plugin, tabs, parent, mounting, mounted, sendMessage, child, conversationId } = setup({ parentOpen: false });
    mounting.add(conversationId);

    notifyParentOfFinishedChild(plugin as never, child('T-001') as never);
    await jest.advanceTimersByTimeAsync(2000);
    expect(sendMessage).not.toHaveBeenCalled();

    // Mounted: no turn of it has to end for the notice to go.
    mounting.delete(conversationId);
    tabs.push(parent);
    mounted.get(conversationId)?.();
    await jest.advanceTimersByTimeAsync(5000);

    expect(sendMessage).toHaveBeenCalledTimes(1);
  });

  /** A parent restored and never shown, whose loading outlasts the limit until `release`. */
  function setupLate() {
    const held: { release: () => void } = { release: () => undefined };
    const made = setup({
      parentUnbound: true,
      switchTo: (id: string) => new Promise<void>(resolve => {
        held.release = () => {
          made.parent.state.currentConversationId = id;
          resolve();
        };
      }),
    });
    return { ...made, held };
  }
});
