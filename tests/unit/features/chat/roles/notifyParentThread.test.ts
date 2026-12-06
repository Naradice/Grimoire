import { notifyParentOfFinishedChild } from '@/features/chat/roles/notifyParentThread';

jest.mock('@/features/chat/tabs/Tab', () => ({
  getTabTitle: (tab: { title?: string }) => tab.title ?? '',
}));

function setup(parentOpen = true) {
  const sendMessage = jest.fn(async () => undefined);
  const parent = {
    id: 'tab-parent',
    conversationId: 'conv-parent',
    state: { currentConversationId: 'conv-parent' },
    controllers: { inputController: { sendMessage } },
  };
  const manager = { getAllTabs: () => (parentOpen ? [parent] : []) };
  const plugin = { getAllViews: () => [{ getTabManager: () => manager }] };
  return { plugin, sendMessage };
}

const child = (parent?: string) => ({
  title: 'T-001 Developer',
  role: { notePath: 'Roles/Developer.md', ...(parent ? { parent: { conversationId: parent } } : {}) },
});

describe('telling a parent its child finished', () => {
  it('sends the parent a message naming the child', () => {
    const { plugin, sendMessage } = setup();

    notifyParentOfFinishedChild(plugin as never, child('conv-parent') as never);

    expect(sendMessage).toHaveBeenCalledWith({
      content: expect.stringContaining('"T-001 Developer"'),
    });
  });

  it('says nothing for a thread nobody started', () => {
    const { plugin, sendMessage } = setup();

    notifyParentOfFinishedChild(plugin as never, child() as never);

    expect(sendMessage).not.toHaveBeenCalled();
  });

  it('says nothing when the parent tab is gone', () => {
    const { plugin, sendMessage } = setup(false);

    notifyParentOfFinishedChild(plugin as never, child('conv-parent') as never);

    expect(sendMessage).not.toHaveBeenCalled();
  });
});
