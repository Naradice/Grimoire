import { getThreadRoleName } from '../../../core/context/threadRole';
import type {
  AskHumanOutcome,
  ChildInboxReader,
  ClarifyHumanRequestOutcome,
  HumanAsker,
  WithdrawHumanRequestOutcome,
} from '../../../core/inbox/askHuman';
import type { InboxBackend } from '../../../core/inbox/InboxBackend';
import type { InboxOrigin } from '../../../core/inbox/types';
import type GrimoirePlugin from '../../../main';
import type { TabData } from '../tabs/types';

/**
 * The host half of the inbox tools: it knows which tab is asking, and turns
 * that into the origin an item records (`docs/inbox-design.md` §4.1, §7.2).
 * Providers only ever see the neutral `HumanAsker` and `ChildInboxReader`.
 */

type InboxHostPlugin = Pick<GrimoirePlugin, 'settings' | 'getConversationSync'> & {
  readonly inbox?: InboxBackend | null;
  /** Sends what is held for the thread when nothing of it is open any more (§6.6). */
  sendHeldInboxAnswersIfAllAnswered?(conversationId: string): Promise<void>;
};

type InboxHostTab = Pick<TabData, 'id' | 'providerId' | 'conversationId' | 'role'> & {
  readonly projectId?: string | null;
  readonly titleOverride?: string | null;
  readonly state: { readonly currentConversationId?: string | null };
};

/** The person's calendar date, which is what a due date is written against. */
export function localDateString(now: Date = new Date()): string {
  const pad = (value: number) => String(value).padStart(2, '0');
  return `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
}

function inboxEnabled(plugin: InboxHostPlugin): boolean {
  return plugin.settings.humanInboxEnabled !== false;
}

function conversationIdOf(tab: InboxHostTab): string | null {
  return tab.state.currentConversationId ?? tab.conversationId ?? null;
}

function threadTitleOf(plugin: InboxHostPlugin, tab: InboxHostTab, conversationId: string): string {
  if (tab.titleOverride) return tab.titleOverride;
  const conversation = plugin.getConversationSync(conversationId);
  if (conversation?.title) return conversation.title;
  return tab.role?.notePath ? getThreadRoleName(tab.role) : 'Chat';
}

/**
 * Where an item from this tab comes from, or null while the tab has no
 * conversation yet. The parent is a snapshot of `role.parent`, absent when no
 * thread started this one.
 */
export function inboxOriginOf(plugin: InboxHostPlugin, tab: InboxHostTab): InboxOrigin | null {
  const conversationId = conversationIdOf(tab);
  if (!conversationId) return null;
  const parentConversationId = tab.role?.parent?.conversationId;
  return {
    conversationId,
    providerId: tab.providerId,
    ...(tab.projectId ? { projectId: tab.projectId } : {}),
    threadTitle: threadTitleOf(plugin, tab, conversationId),
    ...(tab.role?.notePath ? { roleNotePath: tab.role.notePath } : {}),
    ...(parentConversationId ? { parentConversationId } : {}),
  };
}

function noConversation(): { ok: false; reason: 'unavailable'; message: string } {
  return {
    ok: false,
    reason: 'unavailable',
    message: 'This chat has no saved conversation yet, so an answer would have nowhere to go. Ask in your reply.',
  };
}

function storeMissing(): { ok: false; reason: 'unavailable'; message: string } {
  return { ok: false, reason: 'unavailable', message: 'The inbox is not available. Ask the person in your reply.' };
}

/** `ask_human` for this tab, or null while the Human inbox setting is off. */
export function humanAskerFor(plugin: InboxHostPlugin, tab: InboxHostTab): HumanAsker | null {
  if (!inboxEnabled(plugin)) return null;
  return {
    ask: async (args): Promise<AskHumanOutcome> => {
      const store = plugin.inbox;
      if (!store) return storeMissing();
      const origin = inboxOriginOf(plugin, tab);
      if (!origin) return noConversation();
      return store.register(args, origin, localDateString());
    },
    withdraw: async (id): Promise<WithdrawHumanRequestOutcome> => {
      const store = plugin.inbox;
      if (!store) return storeMissing();
      const conversationId = conversationIdOf(tab);
      if (!conversationId) return noConversation();
      const outcome = await store.withdraw(id, conversationId);
      // Withdrawing the last open item leaves the thread waiting on nothing but
      // what is held for it: that goes now (§6.6). Not awaited: the tool answers at once.
      if (outcome.ok) void plugin.sendHeldInboxAnswersIfAllAnswered?.(conversationId);
      return outcome;
    },
    // An explanation closes nothing, so nothing held goes with it (§6.7).
    clarify: async (id, detail): Promise<ClarifyHumanRequestOutcome> => {
      const store = plugin.inbox;
      if (!store) return storeMissing();
      const conversationId = conversationIdOf(tab);
      if (!conversationId) return noConversation();
      return store.clarify(id, conversationId, detail);
    },
  };
}

/**
 * `inbox_status` for this tab: only where it may start others (a role note,
 * the condition `start_thread` is offered under) and the inbox is on. A thread
 * with no children would pay for the tool's description on every turn and
 * read nothing.
 */
export function childInboxReaderFor(plugin: InboxHostPlugin, tab: InboxHostTab): ChildInboxReader | null {
  if (!inboxEnabled(plugin) || !tab.role?.notePath) return null;
  return async since => {
    const store = plugin.inbox;
    const conversationId = conversationIdOf(tab);
    if (!store?.isReady() || !conversationId) {
      return { text: 'The inbox is not available yet.', cursor: since === undefined ? '0' : String(since) };
    }
    return store.childStatus(conversationId, since);
  };
}
