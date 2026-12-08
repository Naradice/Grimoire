import { ThreadsView } from '@/features/chat/ThreadsView';

/**
 * Opening a thread from the list shows the chat view that has its tab. With two
 * chat views (say one in each sidebar), `activateView()` reveals the first; a
 * thread whose tab is in the second was switched to out of sight (T-069).
 */
describe('ThreadsView - opening a thread', () => {
  function chatView(leafId: string, tabIds: string[]) {
    const manager = {
      getAllTabs: () => tabIds.map(id => ({ id })),
      switchToTab: jest.fn(async () => undefined),
    };
    return { leaf: { id: leafId }, getTabManager: () => manager, manager };
  }

  function setup(views: ReturnType<typeof chatView>[]) {
    const revealLeaf = jest.fn(async () => undefined);
    const plugin = {
      app: { workspace: { revealLeaf } },
      getAllViews: () => views,
      activateView: jest.fn(async () => undefined),
    };
    const view = new ThreadsView({} as never, plugin as never);
    const openThread = (tabId: string): Promise<void> =>
      (view as unknown as { openThread(id: string): Promise<void> }).openThread(tabId);
    return { plugin, revealLeaf, openThread };
  }

  it('reveals the second chat view when the thread is there, not the first', async () => {
    const first = chatView('leaf-1', ['tab-a']);
    const second = chatView('leaf-2', ['tab-b']);
    const { plugin, revealLeaf, openThread } = setup([first, second]);

    await openThread('tab-b');

    expect(revealLeaf).toHaveBeenCalledWith(second.leaf);
    expect(revealLeaf).not.toHaveBeenCalledWith(first.leaf);
    expect(plugin.activateView).not.toHaveBeenCalled();
    expect(second.manager.switchToTab).toHaveBeenCalledWith('tab-b');
    expect(first.manager.switchToTab).not.toHaveBeenCalled();
  });

  it('reveals the first chat view when the thread is there', async () => {
    const first = chatView('leaf-1', ['tab-a']);
    const second = chatView('leaf-2', ['tab-b']);
    const { revealLeaf, openThread } = setup([first, second]);

    await openThread('tab-a');

    expect(revealLeaf).toHaveBeenCalledWith(first.leaf);
    expect(first.manager.switchToTab).toHaveBeenCalledWith('tab-a');
    expect(second.manager.switchToTab).not.toHaveBeenCalled();
  });

  it('only shows the chat view when no view has the tab any more', async () => {
    const first = chatView('leaf-1', ['tab-a']);
    const { plugin, revealLeaf, openThread } = setup([first]);

    await openThread('tab-gone');

    expect(plugin.activateView).toHaveBeenCalledTimes(1);
    expect(revealLeaf).not.toHaveBeenCalled();
    expect(first.manager.switchToTab).not.toHaveBeenCalled();
  });
});
