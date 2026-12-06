import { getThreadRoleName } from '../../../core/context/threadRole';
import type GrimoirePlugin from '../../../main';
import { getTabTitle } from '../tabs/Tab';
import type { TabData } from '../tabs/types';
import { GRIMOIRE_NOTICE_PREFIX } from './grimoireNotice';

/**
 * Tells a thread that a thread it started has finished its turn.
 *
 * Starting a child returns at once, so without this the parent has no way to
 * learn the child is done other than being asked by the person. The notice goes
 * in as an ordinary message: a parent that is still working queues it, and an
 * idle one takes it as a turn, which is how it gets to act on the result.
 */
export function notifyParentOfFinishedChild(plugin: GrimoirePlugin, child: TabData): void {
  const parentConversationId = child.role?.parent?.conversationId;
  if (!parentConversationId) return;

  for (const view of plugin.getAllViews()) {
    const manager = view.getTabManager();
    const parent = manager?.getAllTabs().find(tab => (
      (tab.state.currentConversationId ?? tab.conversationId) === parentConversationId
    ));
    if (!parent) continue;
    const title = getTabTitle(child, plugin) || getThreadRoleName(child.role ?? {});
    void parent.controllers.inputController?.sendMessage({
      content: `${GRIMOIRE_NOTICE_PREFIX}The thread "${title}" that you started has finished its turn. `
        + 'Read its report before relying on it.',
    }).catch(() => undefined);
    return;
  }
}
