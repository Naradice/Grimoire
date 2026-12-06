import {
  notifyAfterTurnEnded,
  notifyParentOfFinishedChild,
} from '@/features/chat/roles/notifyParentThread';

jest.mock('@/features/chat/tabs/Tab', () => ({
  getTabTitle: (tab: { title?: string }) => tab.title ?? '',
}));

let nextParent = 0;

function setup(options: { parentOpen?: boolean; parentStreaming?: boolean } = {}) {
  const conversationId = `conv-parent-${nextParent++}`;
  const sendMessage = jest.fn(async (_options: { content: string }) => undefined);
  const parent = {
    id: 'tab-parent',
    conversationId,
    state: { currentConversationId: conversationId, isStreaming: options.parentStreaming === true },
    controllers: { inputController: { sendMessage } },
  };
  const manager = { getAllTabs: () => (options.parentOpen === false ? [] : [parent]) };
  const plugin = { getAllViews: () => [{ getTabManager: () => manager }] };
  const child = (title: string, parentId: string | undefined = conversationId) => ({
    title,
    role: { notePath: 'Roles/Developer.md', ...(parentId ? { parent: { conversationId: parentId } } : {}) },
  });
  return { plugin, parent, sendMessage, child };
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
});
