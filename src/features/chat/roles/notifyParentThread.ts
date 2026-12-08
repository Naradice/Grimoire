import { getThreadRoleName } from '../../../core/context/threadRole';
import type GrimoirePlugin from '../../../main';
import { type BindOutcome, bindTabToConversation } from '../tabs/bindTabToConversation';
import { getTabTitle } from '../tabs/Tab';
import type { TabData } from '../tabs/types';
import { GRIMOIRE_NOTICE_PREFIX } from './grimoireNotice';

/**
 * Tells a thread that threads it started have finished their turns.
 *
 * Starting a child returns at once, so without this the parent has no way to
 * learn the child is done other than being asked by the person. The notice goes
 * in as an ordinary message, which is how an idle parent gets to act on the
 * result.
 *
 * Children rarely finish one at a time, and a notice for each would be a turn
 * for each: the parent would answer the first, then the second, then the third,
 * each time with less of the picture. So finished children are collected and
 * told as one. A short wait gathers those that end together; a parent that is
 * itself working is told only when it stops, rather than having notices queue up
 * behind its turn.
 */
const GATHER_MS = 1500;

/**
 * How long loading a parent's conversation into its tab may take before the
 * notice stops waiting for it. Loading reads the transcript, which for a long
 * thread can take a while; this is only the limit for one that never returns,
 * which would otherwise hold the parent as binding and stop every notice to it.
 * The same limit `TabManager` gives a recall that never comes.
 */
const BIND_WAIT_MS = 60_000;

/**
 * Finished children not yet told, per parent conversation: each child's title,
 * by the child, so that closing one forgets it and not another of that title.
 */
const pending = new Map<string, Map<string, string>>();
const timers = new Map<string, number>();
/** Parents whose tab is being bound before the notice goes; a second flush waits for it. */
const binding = new Set<string>();

function findParent(plugin: GrimoirePlugin, parentConversationId: string): TabData | null {
  for (const view of plugin.getAllViews()) {
    const parent = view.getTabManager()?.getAllTabs().find(tab => (
      (tab.state.currentConversationId ?? tab.conversationId) === parentConversationId
    ));
    if (parent) return parent;
  }
  return null;
}

function noticeText(titles: readonly string[]): string {
  const named = titles.map(title => `"${title}"`).join(', ');
  return titles.length === 1
    ? `${GRIMOIRE_NOTICE_PREFIX}The thread ${named} that you started has finished its turn. `
      + 'Read its report before relying on it.'
    : `${GRIMOIRE_NOTICE_PREFIX}These threads that you started have finished their turns: ${named}. `
      + 'Read their reports before relying on them.';
}

function flush(plugin: GrimoirePlugin, parentConversationId: string): void {
  timers.delete(parentConversationId);
  // The flush binding this parent sends what gathered meanwhile.
  if (binding.has(parentConversationId)) return;
  const titles = pending.get(parentConversationId);
  if (!titles || titles.size === 0) return;
  const parent = findParent(plugin, parentConversationId);
  if (!parent) {
    pending.delete(parentConversationId);
    return;
  }
  // Told when it stops: stopping brings the call back here.
  if (parent.state.isStreaming) return;
  if (parent.state.currentConversationId === parentConversationId) {
    send(parentConversationId, parent);
    return;
  }
  // Restored at start and never shown, the tab has not loaded its conversation,
  // and a notice sent from it would start a new one without the parent's
  // session. It is loaded first, as an inbox answer's tab is, without showing it.
  binding.add(parentConversationId);
  void bindWithin(parent, parentConversationId, BIND_WAIT_MS).then(bound => {
    binding.delete(parentConversationId);
    if (!bound.ok) {
      // Kept: the next child to finish, or the parent's next turn ending, tries again.
      plugin.recordDebugLog?.({
        data: { parentConversationId, ...(bound.timedOut ? { timedOutMs: BIND_WAIT_MS } : {}) },
        event: 'threads.parentNoticeNotBound',
        level: 'warn',
        scope: 'threads',
        ...(bound.error !== undefined ? { error: bound.error } : {}),
      });
      return;
    }
    // The tab open for the parent now: the one bound may have been closed and
    // the conversation opened again in another while it loaded.
    const current = findParent(plugin, parentConversationId);
    if (!current || current.state.isStreaming || current.state.currentConversationId !== parentConversationId) {
      // Closed, set working, or reopened unloaded while it loaded: the usual rules decide.
      scheduleFlush(plugin, parentConversationId);
      return;
    }
    send(parentConversationId, current);
  });
}

type BoundWithin = BindOutcome & { readonly timedOut?: true };

/** Binds the tab, or gives up after `waitMs`; a loading that returns later is not waited for. */
function bindWithin(parent: TabData, conversationId: string, waitMs: number): Promise<BoundWithin> {
  return new Promise(resolve => {
    const timer = window.setTimeout(() => resolve({ ok: false, timedOut: true }), waitMs);
    void bindTabToConversation(parent, conversationId).then(bound => {
      window.clearTimeout(timer);
      resolve(bound);
    });
  });
}

function send(parentConversationId: string, parent: TabData): void {
  const titles = pending.get(parentConversationId);
  pending.delete(parentConversationId);
  if (!titles || titles.size === 0) return;
  void parent.controllers.inputController?.sendMessage({ content: noticeText([...new Set(titles.values())]) })
    .catch(() => undefined);
}

function scheduleFlush(plugin: GrimoirePlugin, parentConversationId: string): void {
  const earlier = timers.get(parentConversationId);
  if (earlier !== undefined) window.clearTimeout(earlier);
  timers.set(
    parentConversationId,
    window.setTimeout(() => flush(plugin, parentConversationId), GATHER_MS),
  );
}

function childKey(child: TabData, title: string): string {
  return child.state?.currentConversationId ?? child.conversationId ?? child.id ?? title;
}

export function notifyParentOfFinishedChild(plugin: GrimoirePlugin, child: TabData): void {
  const parentConversationId = child.role?.parent?.conversationId;
  if (!parentConversationId) return;
  const title = getTabTitle(child, plugin) || getThreadRoleName(child.role ?? {});
  const titles = pending.get(parentConversationId) ?? new Map<string, string>();
  titles.set(childKey(child, title), title);
  pending.set(parentConversationId, titles);
  scheduleFlush(plugin, parentConversationId);
}

/**
 * A child was closed: its parent is not told it finished. The parent closed it,
 * so it knows; a notice after the close would cost it a turn for nothing.
 */
export function forgetFinishedChild(child: TabData): void {
  const parentConversationId = child.role?.parent?.conversationId;
  const titles = parentConversationId ? pending.get(parentConversationId) : undefined;
  if (!parentConversationId || !titles) return;
  for (const key of [child.state?.currentConversationId, child.conversationId, child.id]) {
    if (key) titles.delete(key);
  }
  if (titles.size > 0) return;
  pending.delete(parentConversationId);
  const timer = timers.get(parentConversationId);
  if (timer !== undefined) window.clearTimeout(timer);
  timers.delete(parentConversationId);
}

/** A thread stopped working: tells it what finished while it was busy. */
export function notifyAfterTurnEnded(plugin: GrimoirePlugin, tab: TabData): void {
  const conversationId = tab.state.currentConversationId ?? tab.conversationId;
  if (conversationId && pending.has(conversationId)) scheduleFlush(plugin, conversationId);
}
