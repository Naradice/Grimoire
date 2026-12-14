import type { ThreadCloseArgs, ThreadCloseOutcome } from '../../../core/threads/threadClose';
import type GrimoirePlugin from '../../../main';
import { getTabTitle } from '../tabs/Tab';
import type { TabData } from '../tabs/types';
import { conversationOf, findChildThread } from './findChildThread';
import { forgetFinishedChild } from './notifyParentThread';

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
 * cut a turn short or drop what it was about to send. An answer on its way in
 * counts as work too: between reopening the tab and the turn starting, the
 * child looks idle, and closing it then fails the delivery. So does a tab
 * still loading its conversation.
 *
 * The tab the person is looking at is not closed under them. One they have not
 * read yet may be: the parent closes it after reading the report.
 */

type TitleOf = (tab: TabData) => string;

interface ClosingManager {
  getAllTabs(): TabData[];
  closeTab(tabId: string, force?: boolean, stillClosable?: () => boolean): Promise<boolean>;
  isWorkingInBackground(tabId: string): boolean;
  getActiveTabId(): string | null;
}

function openInboxItemsOf(plugin: GrimoirePlugin, conversationId: string | null): number {
  const store = plugin.inbox;
  if (!conversationId || !store?.isReady()) return 0;
  return store.entries().filter(entry => (
    entry.item.status === 'open' && entry.item.origin.conversationId === conversationId
  )).length;
}

/**
 * An answer is being delivered, or is waiting to be: either reopens the tab and
 * sends, and fails if the tab goes in between. A held answer waits for the
 * person, not the tab, so it does not count.
 */
function hasAnswerOnTheWay(plugin: GrimoirePlugin, conversationId: string | null): boolean {
  const store = plugin.inbox;
  if (!conversationId || !store?.isReady()) return false;
  return store.entries().some(({ item }) => {
    if (item.origin.conversationId !== conversationId) return false;
    const delivery = item.delivery;
    return delivery?.state === 'delivering' || (delivery?.state === 'pending' && delivery.held !== true);
  });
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

  const found = findChildThread<ClosingManager>(plugin, parentConversationId, wanted, titleOf, 'closed from here');
  if (!found.ok) return found;
  const { tab, manager } = found;
  const title = titleOf(tab);
  const isWorking = (): boolean => (
    tab.state.isStreaming
    || tab.state.queue.size > 0
    || tab.state.isSwitchingConversation === true
    || manager.isWorkingInBackground(tab.id)
    || hasAnswerOnTheWay(plugin, conversationOf(tab))
  );
  const working: ThreadCloseOutcome = {
    ok: false,
    reason: 'working',
    message: `"${title}" is still working. Close it after it finishes.`,
  };
  const isShown = (): boolean => manager.getActiveTabId() === tab.id;
  const shown: ThreadCloseOutcome = {
    ok: false,
    reason: 'shown',
    message: `"${title}" is the tab the person is looking at; it stays open.`,
  };
  if (isWorking()) return working;
  if (isShown()) return shown;

  const openInboxItems = openInboxItemsOf(plugin, conversationOf(tab));
  // Never forced, and asked again after the save: work that starts, or the
  // person opening the tab, while the conversation is being saved keeps it open.
  let refusal: ThreadCloseOutcome | null = null;
  const stillClosable = (): boolean => {
    refusal = isWorking() ? working : isShown() ? shown : null;
    return refusal === null;
  };
  if (!await manager.closeTab(tab.id, false, stillClosable)) {
    if (refusal) return refusal;
    if (!manager.getAllTabs().some(candidate => candidate.id === tab.id)) {
      return { ok: false, reason: 'not-found', message: `"${title}" is closed already.` };
    }
    return {
      ok: false,
      reason: 'unavailable',
      message: `"${title}" was not closed: it is working, or it is the only tab of its project.`,
    };
  }
  forgetFinishedChild(tab);
  return { ok: true, title, openInboxItems };
}
