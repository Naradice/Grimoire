import type { ThreadCloseArgs, ThreadCloseOutcome } from '../../../core/threads/threadClose';
import type GrimoirePlugin from '../../../main';
import { getTabTitle } from '../tabs/Tab';
import type { TabData } from '../tabs/types';

/**
 * Closes a thread that the asking thread started, once it has nothing left to do.
 *
 * Only the tab goes. The conversation is saved as the tab closes and stays where
 * it is, so the person can open it again from the Threads view or the history.
 * A child that still has inbox items open may be closed: an answer is delivered
 * by reopening the conversation in a background tab (`docs/inbox-design.md`
 * §6.2), so nothing waits on the tab being there.
 *
 * A child that is working is not closed: one streaming, holding a queued
 * message, or with background work its session still counts. Closing it would
 * cut a turn short or drop what it was about to send.
 */

type TitleOf = (tab: TabData) => string;

interface ClosingManager {
  getAllTabs(): TabData[];
  closeTab(tabId: string, force?: boolean): Promise<boolean>;
  isWorkingInBackground(tabId: string): boolean;
}

function conversationOf(tab: TabData): string | null {
  return tab.state.currentConversationId ?? tab.conversationId;
}

function openInboxItemsOf(plugin: GrimoirePlugin, conversationId: string | null): number {
  const store = plugin.inbox;
  if (!conversationId || !store?.isReady()) return 0;
  return store.entries().filter(entry => (
    entry.item.status === 'open' && entry.item.origin.conversationId === conversationId
  )).length;
}

export async function closeChildThread(
  plugin: GrimoirePlugin,
  parent: TabData,
  args: ThreadCloseArgs,
  titleOf: TitleOf = tab => getTabTitle(tab, plugin),
): Promise<ThreadCloseOutcome> {
  const parentConversationId = conversationOf(parent);
  if (!parentConversationId) {
    return { ok: false, reason: 'unavailable', message: 'This thread has no conversation yet, so it has no threads to close.' };
  }
  const wanted = args.thread.trim();
  if (!wanted) {
    return { ok: false, reason: 'not-found', message: 'Name the thread to close: its id or its title.' };
  }

  const open: { tab: TabData; manager: ClosingManager }[] = [];
  for (const view of plugin.getAllViews()) {
    const manager: ClosingManager | null = view.getTabManager();
    if (!manager) continue;
    for (const tab of manager.getAllTabs()) open.push({ tab, manager });
  }

  const byId = open.filter(({ tab }) => conversationOf(tab) === wanted || tab.id === wanted);
  const lowered = wanted.toLowerCase();
  const matches = byId.length > 0
    ? byId
    : open.filter(({ tab }) => titleOf(tab).trim().toLowerCase() === lowered);
  const children = matches.filter(({ tab }) => tab.role?.parent?.conversationId === parentConversationId);

  if (children.length === 0) {
    return matches.length > 0
      ? { ok: false, reason: 'not-yours', message: `"${wanted}" is not a thread this one started; only those can be closed from here.` }
      : { ok: false, reason: 'not-found', message: `No open thread matches "${wanted}". It may be closed already.` };
  }
  if (children.length > 1) {
    const ids = children.map(({ tab }) => conversationOf(tab) ?? tab.id).join(', ');
    return { ok: false, reason: 'ambiguous', message: `Several threads are titled "${wanted}". Name one by id: ${ids}.` };
  }

  const [{ tab, manager }] = children;
  const title = titleOf(tab);
  if (tab.state.isStreaming || tab.state.queue.size > 0 || manager.isWorkingInBackground(tab.id)) {
    return { ok: false, reason: 'working', message: `"${title}" is still working. Close it after it finishes.` };
  }

  const openInboxItems = openInboxItemsOf(plugin, conversationOf(tab));
  // Never forced: a tab that started streaming since the check above stays open.
  if (!await manager.closeTab(tab.id, false)) {
    return {
      ok: false,
      reason: 'unavailable',
      message: `"${title}" was not closed: it is working, or it is the only tab of its project.`,
    };
  }
  return { ok: true, title, openInboxItems };
}
