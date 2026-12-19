import type { CoreTaskThread } from '@/core/next/CoreHttpClient';

/** What Core names a task's thread: a chat's thread, so that a chat of that id is the thread. */
const THREAD_PREFIX = 'chat-conversation-';
const CONVERSATION_PREFIX = 'conv-a2a-';

/** The chat that shows a thread Core made for a task, or `null` for any other thread. */
export function taskConversationId(threadId: string): string | null {
  return threadId.startsWith(`${THREAD_PREFIX}${CONVERSATION_PREFIX}`)
    ? threadId.slice(THREAD_PREFIX.length)
    : null;
}

/** Whether Core made this chat's thread itself, and so already knows who it is. */
export function isTaskConversation(conversationId: string): boolean {
  return conversationId.startsWith(CONVERSATION_PREFIX);
}

export interface CoreTaskTabsHost {
  hasConversation(conversationId: string): boolean;
  /** Makes the chat of a task, where there is none. `false` where its provider is not one of ours. */
  createConversation(conversationId: string, task: CoreTaskThread): Promise<boolean>;
  /** Opens the chat's tab behind the one in front. `false` where no chat view is open. */
  open(conversationId: string): Promise<boolean>;
}

/**
 * Gives each delegated task a tab, so that what it does can be watched and stopped. A tab is opened
 * once per run: closed by the person it stays closed until the task runs again.
 */
export class CoreTaskTabs {
  private readonly shown = new Set<string>();

  constructor(private readonly host: CoreTaskTabsHost) {}

  async update(threads: readonly CoreTaskThread[]): Promise<void> {
    for (const task of threads) {
      const conversationId = taskConversationId(task.threadId);
      if (!conversationId || this.shown.has(task.runId)) continue;
      if (!this.host.hasConversation(conversationId)
        && !await this.host.createConversation(conversationId, task)) continue;
      if (await this.host.open(conversationId)) this.shown.add(task.runId);
    }
  }
}
