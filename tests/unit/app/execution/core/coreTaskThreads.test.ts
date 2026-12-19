import { CoreTaskTabs, taskConversationId } from '@/app/execution/core/coreTaskThreads';
import type { CoreTaskThread } from '@/core/next/CoreHttpClient';

const task = (runId: string, threadId = 'chat-conversation-conv-a2a-abc'): CoreTaskThread => ({
  threadId,
  runId,
  providerId: 'claude',
  name: 'QA',
  rolePath: 'roles/QA.md',
  parentThreadId: 'chat-conversation-conv-1',
  brief: 'check it',
});

function hostWith(open: boolean) {
  const chats = new Set<string>();
  return {
    hasConversation: jest.fn((id: string) => chats.has(id)),
    createConversation: jest.fn(async (id: string) => !!chats.add(id)),
    open: jest.fn(async () => open),
  };
}

describe('CoreTaskTabs', () => {
  it('makes the chat of a task once and opens it once per run', async () => {
    const host = hostWith(true);
    const tabs = new CoreTaskTabs(host);

    await tabs.update([task('run-1')]);
    await tabs.update([task('run-1')]);
    await tabs.update([task('run-2')]);

    expect(host.createConversation).toHaveBeenCalledTimes(1);
    expect(host.createConversation).toHaveBeenCalledWith('conv-a2a-abc', expect.anything());
    expect(host.open).toHaveBeenCalledTimes(2);
  });

  it('asks again while no chat view is open', async () => {
    const host = hostWith(false);
    const tabs = new CoreTaskTabs(host);

    await tabs.update([task('run-1')]);
    await tabs.update([task('run-1')]);

    expect(host.open).toHaveBeenCalledTimes(2);
  });

  it('leaves alone a thread that is not a task of Core\'s own', async () => {
    const host = hostWith(true);

    await new CoreTaskTabs(host).update([task('run-1', 'a2a-agent-1')]);

    expect(taskConversationId('chat-conversation-conv-1')).toBeNull();
    expect(host.createConversation).not.toHaveBeenCalled();
    expect(host.open).not.toHaveBeenCalled();
  });
});
