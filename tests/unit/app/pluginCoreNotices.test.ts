import '@/providers';

import { Notice } from 'obsidian';

import { CoreHttpClient } from '@/core/next/CoreHttpClient';
import GrimoirePlugin from '@/main';

jest.mock('@/core/next/CoreHttpClient', () => ({
  ...jest.requireActual('@/core/next/CoreHttpClient'),
  CoreHttpClient: jest.fn(),
}));

/** What Core cannot ask a person is said in Obsidian, and only there. */
test('says once that a task needs a look, however often Core reports it', async () => {
  const alerts = [{ id: 'task-0123456789abcdef', taskId: 'task-0123456789abcdef', reason: 'dispatch_rejected' }];
  (CoreHttpClient as jest.Mock).mockImplementation(() => ({
    getThreadsWithNotices: async () => ({ threadIds: [], approvals: [], taskThreads: [], alerts }),
    getA2aStatus: async () => ({ blocked: [] }),
  }));
  const plugin = new GrimoirePlugin({ workspace: { getLeavesOfType: () => [] } } as never, {} as never);
  Object.assign(plugin, { settings: { inboxBackend: 'local' }, readCoreConnection: async () => ({}) });
  jest.spyOn(plugin, 'getAllViews').mockReturnValue([]);
  jest.spyOn(plugin, 'getConversationList').mockReturnValue([]);
  (Notice as unknown as jest.Mock).mockClear();

  await (plugin as any).lookForCoreNotices();
  await (plugin as any).lookForCoreNotices();

  expect((Notice as unknown as jest.Mock).mock.calls).toEqual([
    [expect.stringContaining('task-0123456789'), 0],
  ]);
});
