import type { ThreadSendArgs, ThreadSendOutcome, ThreadSendRefusal } from '../../../core/threads/threadSend';
import { normalizeRolePath } from '../../../core/threads/threadSpawn';
import type GrimoirePlugin from '../../../main';
import { bindTabToConversation } from '../tabs/bindTabToConversation';
import { getTabTitle } from '../tabs/Tab';
import type { TabData } from '../tabs/types';
import { conversationOf, findChildThread } from './findChildThread';
import { GRIMOIRE_NOTICE_PREFIX } from './grimoireNotice';
import { admitChildTurn, threadWithoutApprovalsRefusal } from './spawnChildThread';
import { startCoreChildTurn } from './startCoreChild';

/**
 * Sends a follow-up into a child's own conversation, so a review's findings
 * reach the thread that did the work instead of a new one that has to read it
 * all again.
 *
 * It is a turn the parent starts, so it is held to what a start is: the parent's
 * role must still allow the child's, no more than `max` of that role work at
 * once, and it spends from `spawn_budget`. Without that two agents could pass
 * work back and forth with nobody watching.
 *
 * A child that is working is not written to: the message would queue behind a
 * turn whose outcome the parent has not seen. A closed child is not reopened.
 *
 * The message goes in as a Grimoire notice, so the child can tell it is not the
 * person, and it does not refill the child's own allowance.
 */

interface SendingManager {
  getAllTabs(): TabData[];
  isWorkingInBackground(tabId: string): boolean;
}

/** What Core refused a follow-up with, where it is a reason this tool has. */
function coreRefusal(reason: string): ThreadSendRefusal {
  return reason === 'usage' || reason === 'budget' || reason === 'limit' || reason === 'not-allowed'
    ? reason
    : 'unavailable';
}

/** Children with a message on its way: between loading the tab and the turn starting it looks idle. */
const sending = new Set<string>();

export async function sendToChildThread(
  plugin: GrimoirePlugin,
  parent: TabData,
  args: ThreadSendArgs,
  titleOf: (tab: TabData) => string = tab => getTabTitle(tab, plugin),
): Promise<ThreadSendOutcome> {
  const parentConversationId = conversationOf(parent);
  const parentNotePath = parent.role?.notePath;
  if (!parentConversationId || !parentNotePath) {
    return { ok: false, reason: 'unavailable', message: 'This thread has no conversation or role yet, so it has no threads to write to.' };
  }
  const wanted = args.thread.trim();
  if (!wanted) return { ok: false, reason: 'not-found', message: 'Name the thread: its id or its title.' };
  const message = args.message.trim();
  if (!message) return { ok: false, reason: 'unavailable', message: 'The message for the thread is empty.' };

  const found = findChildThread<SendingManager>(plugin, parentConversationId, wanted, titleOf, 'written to from here');
  if (!found.ok) return found;
  const { tab, manager } = found;
  const title = titleOf(tab);
  const childConversationId = conversationOf(tab);
  const rolePath = tab.role?.notePath;
  if (!childConversationId || !rolePath) {
    return { ok: false, reason: 'unavailable', message: `"${title}" has no conversation or role to continue.` };
  }

  const isWorking = (): boolean => (
    tab.state.isStreaming
    || tab.state.queue.size > 0
    || tab.state.isSwitchingConversation === true
    || tab.state.isCreatingConversation === true
    || manager.isWorkingInBackground(tab.id)
  );
  const working: ThreadSendOutcome = {
    ok: false,
    reason: 'working',
    message: `"${title}" is still working. Send this after it finishes.`,
  };
  if (sending.has(childConversationId) || isWorking()) return working;
  // Asked again after each wait: a person or a notice may have moved the tab meanwhile.
  const changed = (): ThreadSendOutcome | null => {
    if (!manager.getAllTabs().includes(tab)) {
      return { ok: false, reason: 'unavailable', message: `"${title}" was closed, so nothing was sent.` };
    }
    if (conversationOf(tab) !== childConversationId) {
      return { ok: false, reason: 'unavailable', message: `The tab of "${title}" shows another conversation now, so nothing was sent.` };
    }
    return isWorking() ? working : null;
  };

  sending.add(childConversationId);
  try {
    const admitted = await admitChildTurn(plugin, parentConversationId, parentNotePath, rolePath);
    if (!admitted.ok) return admitted;
    try {
      const bound = await bindTabToConversation(tab, childConversationId);
      const input = tab.controllers.inputController;
      if (!bound.ok || !input || !manager.getAllTabs().includes(tab)) {
        return { ok: false, reason: 'unavailable', message: `"${title}" could not be loaded, so nothing was sent.` };
      }
      if (isWorking()) return working;
      const followUp = `${GRIMOIRE_NOTICE_PREFIX}A follow-up from the thread that started you (an agent, not the person):\n\n${message}`;
      const core = await plugin.coreThreadMode?.(parent.providerId, tab.providerId);
      const moved = changed();
      if (moved) return moved;
      const refused = core?.enabled ? null : threadWithoutApprovalsRefusal(plugin, tab.providerId);
      if (refused) return refused;
      if (core?.enabled) {
        const conversation = plugin.getConversationSync(childConversationId);
        const started = await startCoreChildTurn(plugin, tab, {
          parentConversationId,
          conversationId: childConversationId,
          providerId: tab.providerId,
          rolePath: normalizeRolePath(rolePath),
          title,
          message: followUp,
          model: conversation?.model,
          reasoning: conversation?.reasoning,
        }).catch(() => ({ ok: false as const, reason: 'unavailable', message: 'Core could not be reached.' }));
        return started.ok
          ? { ok: true, title, ...(started.warning ? { warning: started.warning } : {}) }
          : { ok: false, reason: coreRefusal(started.reason), message: started.message };
      }
      const gate = await plugin.getApplicationRuntimeOrNull()?.corePlanGate(
        tab.providerId, plugin.getConversationSync(childConversationId)?.model,
      ) ?? null;
      const movedSince = changed();
      if (movedSince) return movedSince;
      if (gate?.action === 'refuse') return { ok: false, reason: 'usage', message: `Nothing was sent: ${gate.message}.` };
      admitted.spend();
      void input.sendMessage({ content: followUp }).catch(() => undefined);
      return { ok: true, title, ...(gate ? { warning: `Plan warning: ${gate.message}.` } : {}) };
    } finally {
      admitted.release();
    }
  } finally {
    sending.delete(childConversationId);
  }
}
