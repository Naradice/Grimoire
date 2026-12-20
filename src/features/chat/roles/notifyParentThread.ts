import { isRegisteredManagedThread } from '@/app/execution/core/coreManagedThread';

import { getThreadRoleName } from '../../../core/context/threadRole';
import { coreThreadId } from '../../../core/next/CoreExecutionBackend';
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
 *
 * The notice quotes each child's last reply: a parent has no other way to read a
 * child that was given no file to report in. A child whose turn failed is said to
 * have failed, with the reason: told it finished, a parent reads a half-done or
 * empty report as the result.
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

/** The most quoted of one reply, and of all the replies in one notice. */
const REPLY_CHARS = 4000;
const NOTICE_CHARS = 12_000;
const FAILURE_CHARS = 500;
/**
 * What Core puts between the messages of one turn, whose prose it keeps as one
 * string (`scripts/next-dev-claude-worker.mjs`, `core/src/provider.rs`).
 */
const MESSAGE_BREAK = '\u001e';

interface FinishedChild {
  readonly title: string;
  /** What it said last in the turn that finished; empty where it said nothing. */
  readonly reply: string;
  /** Why its turn failed, on one line; absent where it did not. */
  readonly failure?: string;
  /** Called once the parent has been sent the notice. */
  readonly told?: () => void;
}

/**
 * Finished children not yet told, per parent conversation: each child's title,
 * by the child, so that closing one forgets it and not another of that title.
 */
const pending = new Map<string, Map<string, FinishedChild>>();
const timers = new Map<string, number>();
/** Parents whose tab is being bound before the notice goes; a second flush waits for it. */
const binding = new Set<string>();
/**
 * Tabs whose loading was given up on at the limit but has not returned. A
 * second loading of the same tab would run beside the first; the first, when it
 * returns bound, brings the call back here instead.
 */
const loadingLate = new WeakSet<TabData>();

function findParent(plugin: GrimoirePlugin, parentConversationId: string): TabData | null {
  for (const view of plugin.getAllViews()) {
    const parent = view.getTabManager()?.getAllTabs().find(tab => (
      (tab.state.currentConversationId ?? tab.conversationId) === parentConversationId
    ));
    if (parent) return parent;
  }
  return null;
}

/**
 * Whether a view has a tab for the parent or is opening one (§2), as
 * `TabManager.holdsConversation` reads it. A notice for a parent no view holds
 * is dropped; one being opened again keeps it for the tab it gets.
 */
function isParentHeld(plugin: GrimoirePlugin, parentConversationId: string): boolean {
  return plugin.getAllViews().some(view => view.getTabManager()?.holdsConversation(parentConversationId) ?? false);
}

/**
 * Parents kept for a view opening them again, waiting for that tab to be
 * mounted, per plugin: a plugin unloaded with a mounting that never returned
 * takes its entries with it.
 */
const awaitingMountByPlugin = new WeakMap<object, Set<string>>();

function awaitingMountOf(plugin: object): Set<string> {
  let awaiting = awaitingMountByPlugin.get(plugin);
  if (!awaiting) {
    awaiting = new Set();
    awaitingMountByPlugin.set(plugin, awaiting);
  }
  return awaiting;
}

/**
 * Keeps the notice for a parent a view is opening again, and tries again once
 * that tab is mounted, rather than at the next child finishing or turn ending.
 * Dropped when no view holds the parent.
 */
function keepForReopenedParent(plugin: GrimoirePlugin, parentConversationId: string): void {
  if (!isParentHeld(plugin, parentConversationId)) {
    pending.delete(parentConversationId);
    return;
  }
  const awaitingMount = awaitingMountOf(plugin);
  if (awaitingMount.has(parentConversationId)) return;
  const mounted = plugin.getAllViews()
    .map(view => view.getTabManager()?.whenMounted(parentConversationId) ?? null)
    .find(candidate => candidate !== null);
  if (!mounted) return;
  awaitingMount.add(parentConversationId);
  void mounted.then(() => {
    awaitingMount.delete(parentConversationId);
    if (pending.has(parentConversationId)) scheduleFlush(plugin, parentConversationId);
  });
}

/** The closing text of the last turn, without the narration before its tools. */
function lastReply(child: TabData): string {
  const messages = child.state?.messages ?? [];
  const last = messages[messages.length - 1];
  if (last?.role !== 'assistant') return '';
  const closing = [...(last.contentBlocks ?? [])].reverse()
    .find(block => block.type === 'text' && block.content.trim());
  const text = closing?.type === 'text' ? closing.content : last.content;
  return text.split(MESSAGE_BREAK).map(part => part.trim()).filter(Boolean).pop() ?? '';
}

/** Quoted line by line, so a reply cannot pass for the notice or the person. */
function quoted(child: FinishedChild, limit: number): string {
  const cut = child.reply.length > limit;
  const lines = (cut ? child.reply.slice(0, limit) : child.reply)
    .split('\n').map(line => `> ${line}`).join('\n');
  return `\n\nLast reply of "${child.title}":\n${lines}`
    + (cut ? `\n(cut here; the rest is in the thread's tab)` : '');
}

/** Quoted, as a reply is: the wording is the provider's. */
function failureLine(child: FinishedChild): string {
  return `\n\n"${child.title}" failed:\n> ${child.failure}`;
}

function noticeText(children: readonly FinishedChild[]): string {
  const titles = [...new Set(children.map(child => child.title))];
  const replied = children.filter(child => child.reply);
  const limit = Math.min(REPLY_CHARS, Math.floor(NOTICE_CHARS / Math.max(replied.length, 1)));
  const replies = replied.map(child => quoted(child, limit)).join('');
  const named = titles.map(title => `"${title}"`).join(', ');
  const failed = children.filter(child => child.failure);
  const failures = failed.map(failureLine).join('');
  if (titles.length === 1) {
    return failed.length > 0
      ? `${GRIMOIRE_NOTICE_PREFIX}The thread ${named} that you started failed: its turn ended with an error `
        + `and its work may be incomplete.${failures}${replies}`
      : `${GRIMOIRE_NOTICE_PREFIX}The thread ${named} that you started has finished its turn. `
        + `Read its report before relying on it.${replies}`;
  }
  return failed.length > 0
    ? `${GRIMOIRE_NOTICE_PREFIX}These threads that you started have stopped: ${named}. `
      + `Some failed, and their work may be incomplete. Read their reports before relying on them.`
      + `${failures}${replies}`
    : `${GRIMOIRE_NOTICE_PREFIX}These threads that you started have finished their turns: ${named}. `
      + `Read their reports before relying on them.${replies}`;
}

function flush(plugin: GrimoirePlugin, parentConversationId: string): void {
  timers.delete(parentConversationId);
  // The flush binding this parent sends what gathered meanwhile.
  if (binding.has(parentConversationId)) return;
  const titles = pending.get(parentConversationId);
  if (!titles || titles.size === 0) return;
  const parent = findParent(plugin, parentConversationId);
  if (!parent) {
    // Being opened again: kept for the next chance, once its tab is there.
    keepForReopenedParent(plugin, parentConversationId);
    return;
  }
  // Told when it stops: stopping brings the call back here.
  if (parent.state.isStreaming) return;
  // Its loading given up on is still running: when it binds, it calls back here.
  if (loadingLate.has(parent)) return;
  if (parent.state.currentConversationId === parentConversationId) {
    send(parentConversationId, parent);
    return;
  }
  // Restored at start and never shown, the tab has not loaded its conversation,
  // and a notice sent from it would start a new one without the parent's
  // session. It is loaded first, as an inbox answer's tab is, without showing it.
  binding.add(parentConversationId);
  const onLateBound = () => {
    // Loaded after the limit: send now rather than at the next chance. The usual
    // rules decide, so a tab closed or reopened meanwhile is not sent into.
    if (pending.has(parentConversationId)) scheduleFlush(plugin, parentConversationId);
  };
  void bindWithin(parent, parentConversationId, BIND_WAIT_MS, onLateBound).then(bound => {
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
      // No view holds the parent: dropped, as for a parent closed before the flush.
      keepForReopenedParent(plugin, parentConversationId);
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

/**
 * Binds the tab, or gives up after `waitMs`. A loading that returns later is not
 * waited for; until it returns the tab is not loaded again, and if it binds,
 * `onLateBound` is called.
 */
function bindWithin(
  parent: TabData,
  conversationId: string,
  waitMs: number,
  onLateBound: () => void,
): Promise<BoundWithin> {
  return new Promise(resolve => {
    let gaveUp = false;
    const timer = window.setTimeout(() => {
      gaveUp = true;
      loadingLate.add(parent);
      resolve({ ok: false, timedOut: true });
    }, waitMs);
    void bindTabToConversation(parent, conversationId).then(bound => {
      if (!gaveUp) {
        window.clearTimeout(timer);
        resolve(bound);
        return;
      }
      loadingLate.delete(parent);
      if (bound.ok) onLateBound();
    });
  });
}

/** Tells Core what the plugin's own path just did, where it records that beside its own decisions. */
function shadow(plugin: GrimoirePlugin, child: TabData, event: 'ended' | 'notified'): void {
  const id = child.state?.currentConversationId ?? child.conversationId;
  if (!id) return;
  const childThreadId = coreThreadId({ kind: 'conversation', ownerId: id });
  plugin.reportShadow?.(child.providerId, event === 'ended'
    ? { event, childThreadId, ok: !child.state?.turnFailure }
    : { event, childThreadId });
}

function send(parentConversationId: string, parent: TabData): void {
  const titles = pending.get(parentConversationId);
  pending.delete(parentConversationId);
  if (!titles || titles.size === 0) return;
  void parent.controllers.inputController?.sendMessage({ content: noticeText([...titles.values()]) })
    .catch(() => undefined);
  for (const child of titles.values()) child.told?.();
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
  const childId = child.state?.currentConversationId ?? child.conversationId;
  // The turn that just ended was Core's run of a Core task: Core tells the requester.
  const asked = [...(child.state?.messages ?? [])].reverse().find(message => message.role === 'user');
  if (asked && child.coreOwnedTurns?.has(asked.id)) return;
  const report = () => {
    // A thread that serves a Core task is Core's to report: it wakes the requester itself.
    if (childId && isRegisteredManagedThread(childId) && plugin.isCoreTaskThread) {
      void plugin.isCoreTaskThread(childId, asked?.timestamp).then(managed => {
        if (!managed) gatherFinished(plugin, child, parentConversationId, title);
      });
      return;
    }
    gatherFinished(plugin, child, parentConversationId, title);
  };
  // A turn that ended only to wait is not the end of the work: the turn it is woken for reports.
  if (childId && plugin.isCoreThreadWaiting) {
    void plugin.isCoreThreadWaiting(childId).then(waiting => {
      if (!waiting) report();
    });
    return;
  }
  report();
}

function gatherFinished(
  plugin: GrimoirePlugin,
  child: TabData,
  parentConversationId: string,
  title: string,
): void {
  const titles = pending.get(parentConversationId) ?? new Map<string, FinishedChild>();
  const failure = child.state?.turnFailure?.replace(/\s+/g, ' ').trim().slice(0, FAILURE_CHARS);
  titles.set(childKey(child, title), {
    title, reply: lastReply(child), ...(failure ? { failure } : {}),
    told: () => shadow(plugin, child, 'notified'),
  });
  shadow(plugin, child, 'ended');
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
