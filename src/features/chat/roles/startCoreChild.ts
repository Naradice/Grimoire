import { getThreadRoleName } from '../../../core/context/threadRole';
import type { ProviderId } from '../../../core/types/provider';
import type GrimoirePlugin from '../../../main';
import { childInboxReaderFor, humanAskerFor, inboxOriginOf } from '../inbox/registerInboxItem';
import type { TabData } from '../tabs/types';

/**
 * A child thread's turn where Core runs it: the plugin says how the thread is to be run and keeps
 * the chat that shows it. Core starts the run; the chat draws it as it arrives.
 */
export async function startCoreChildTurn(
  plugin: GrimoirePlugin,
  child: TabData,
  turn: {
    readonly parentConversationId: string;
    readonly conversationId: string;
    readonly providerId: ProviderId;
    readonly rolePath: string;
    readonly title: string;
    readonly message: string;
    readonly model: string | undefined;
    readonly reasoning: string | undefined;
  },
): Promise<{ readonly ok: true; readonly warning?: string }
  | { readonly ok: false; readonly reason: string; readonly message: string }> {
  const humanAsker = humanAskerFor(plugin, child);
  const childInboxReader = childInboxReaderFor(plugin, child);
  return plugin.startCoreChild(turn.providerId, {
    parentConversationId: turn.parentConversationId,
    conversationId: turn.conversationId,
    rolePath: turn.rolePath,
    title: turn.title || getThreadRoleName({ notePath: turn.rolePath }),
    message: turn.message,
    projectId: child.projectId ?? undefined,
    model: turn.model,
    reasoning: turn.reasoning,
    capabilities: humanAsker || childInboxReader
      ? { ...(humanAsker ? { humanAsker } : {}), ...(childInboxReader ? { childInboxReader } : {}) }
      : undefined,
    origin: inboxOriginOf(plugin, child) ?? undefined,
    operationId: `spawn-${turn.conversationId}-${Date.now().toString(36)}`,
  });
}
