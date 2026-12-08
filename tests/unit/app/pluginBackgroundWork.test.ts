import '@/providers';

import GrimoirePlugin from '@/main';

/** The plugin keeps each conversation's background work and tells every view's tabs of it. */
function setup() {
  const plugin = new GrimoirePlugin({ workspace: { getLeavesOfType: () => [] } } as never, {} as never);
  const tabManagers = [{ backgroundWorkChanged: jest.fn() }, { backgroundWorkChanged: jest.fn() }];
  jest.spyOn(plugin, 'getAllViews').mockReturnValue(
    tabManagers.map(tabManager => ({ getTabManager: () => tabManager })) as never,
  );
  return { plugin, tabManagers };
}

test('keeps the count and whether part of it is a reply, as one state', () => {
  const { plugin } = setup();
  expect(plugin.getBackgroundWork('conv-a')).toEqual({ count: 0, answering: false });

  plugin.setBackgroundWork('conv-a', 2, true);
  plugin.setBackgroundWork('conv-b', 1);

  expect(plugin.getBackgroundWork('conv-a')).toEqual({ count: 2, answering: true });
  expect(plugin.getBackgroundWork('conv-b')).toEqual({ count: 1, answering: false });
  expect(plugin.getBackgroundWork(null)).toEqual({ count: 0, answering: false });
});

test('forgets a conversation whose work is gone', () => {
  const { plugin } = setup();
  plugin.setBackgroundWork('conv-a', 1, true);
  plugin.setBackgroundWork('conv-a', 0);

  expect(plugin.getBackgroundWork('conv-a')).toEqual({ count: 0, answering: false });
  expect((plugin as any).backgroundWork.size).toBe(0);
});

test('tells the tabs of every view, the count 0 included', () => {
  const { plugin, tabManagers } = setup();
  plugin.setBackgroundWork('conv-a', 1, true);
  plugin.setBackgroundWork('conv-a', 0);

  for (const tabManager of tabManagers) {
    expect(tabManager.backgroundWorkChanged.mock.calls).toEqual([
      ['conv-a', 1, true],
      ['conv-a', 0, false],
    ]);
  }
});
