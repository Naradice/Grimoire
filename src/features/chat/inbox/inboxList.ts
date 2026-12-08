import { inboxDeliveryErrorCode } from '../../../core/inbox/delivery';
import type { InboxDeliveryError, InboxEntry, InboxItem } from '../../../core/inbox/types';
import type { TranslationKey } from '../../../i18n/types';

/**
 * What the Inbox view draws, decided without the DOM (`docs/inbox-design.md` §5.2).
 *
 * The view is the person's TODO list: open items first, in the order they are
 * due, split into a lane per project. What is finished collapses behind one
 * button, so the list holds what still needs the person.
 */

/** Where an item stands, as the row says it in words. */
export type InboxRowState =
  | 'open'
  | 'overdue'
  | 'saved'
  | 'dismissed'
  | 'sending'
  | 'sent'
  | 'failed'
  | 'skipped'
  | 'withdrawn'
  | 'orphaned';

export const INBOX_ROW_STATE_LABELS: Record<InboxRowState, TranslationKey> = {
  open: 'chat.ui.inbox.state.open',
  overdue: 'chat.ui.inbox.state.overdue',
  saved: 'chat.ui.inbox.state.saved',
  dismissed: 'chat.ui.inbox.state.dismissed',
  sending: 'chat.ui.inbox.state.sending',
  sent: 'chat.ui.inbox.state.sent',
  failed: 'chat.ui.inbox.state.failed',
  skipped: 'chat.ui.inbox.state.skipped',
  withdrawn: 'chat.ui.inbox.state.withdrawn',
  orphaned: 'chat.ui.inbox.state.orphaned',
};

/** Why a delivery failed, in words: the record keeps the kind, the row says it in the person's language. */
export const INBOX_DELIVERY_ERROR_LABELS: Record<InboxDeliveryError, TranslationKey> = {
  'closed': 'chat.ui.inbox.deliveryError.closed',
  'not-taken': 'chat.ui.inbox.deliveryError.notTaken',
  'no-tab': 'chat.ui.inbox.deliveryError.noTab',
  'not-bound': 'chat.ui.inbox.deliveryError.notBound',
  'no-input': 'chat.ui.inbox.deliveryError.noInput',
  'provider-off': 'chat.ui.inbox.deliveryError.providerOff',
  'send-failed': 'chat.ui.inbox.deliveryError.sendFailed',
  'unreadable': 'chat.ui.inbox.deliveryError.unreadable',
  'interrupted': 'chat.ui.inbox.deliveryError.interrupted',
};

/**
 * The reason a failed delivery's row shows: the words for a known kind, or a
 * reason this build does not know (an outside writer's text) as it is.
 */
export function inboxDeliveryErrorReason(
  item: InboxItem,
  providerName: (providerId: string) => string,
): { readonly key: TranslationKey; readonly params: Record<string, string> } | { readonly text: string } | null {
  const recorded = item.delivery?.lastError;
  if (!recorded) return null;
  const code = inboxDeliveryErrorCode(recorded);
  if (!code) return { text: recorded };
  return { key: INBOX_DELIVERY_ERROR_LABELS[code], params: { provider: providerName(item.origin.providerId) } };
}

/** A due date before today. Dates are `YYYY-MM-DD`, so they compare as text. */
export function isInboxItemOverdue(item: InboxItem, today: string): boolean {
  return item.status === 'open' && item.dueAt !== undefined && item.dueAt < today;
}

export function inboxRowState(item: InboxItem, today: string): InboxRowState {
  if (item.status === 'open') return isInboxItemOverdue(item, today) ? 'overdue' : 'open';
  if (item.status === 'orphaned') return 'orphaned';
  if (item.status === 'withdrawn' && item.withdrawn?.by !== 'person') return 'withdrawn';
  switch (item.delivery?.state) {
    case 'delivering': return 'sending';
    case 'delivered': return 'sent';
    case 'failed': return 'failed';
    case 'skipped': return 'skipped';
    default: return item.status === 'withdrawn' ? 'dismissed' : 'saved';
  }
}

/**
 * Whether the item is in the list rather than behind "show all".
 *
 * Open, or answered (or dismissed) and not yet known to have reached the
 * thread: the person must be able to see that what they sent has not landed,
 * and a failed delivery is never hidden (§6.5).
 */
export function isInboxItemListed(item: InboxItem): boolean {
  if (item.status === 'open') return true;
  const state = item.delivery?.state;
  return state === 'pending' || state === 'delivering' || state === 'failed';
}

/**
 * Whether the person is done with the item and only the thread has yet to get
 * it: answered (or dismissed) and on its way, not failed. The row stays in the
 * list, quieted, so it reads as "nothing left for you" (D4, 2026-12-08). An
 * open item and a failed delivery still need the person and are never quieted.
 */
export function isInboxItemAwaitingDelivery(item: InboxItem): boolean {
  if (item.status === 'open') return false;
  const state = item.delivery?.state;
  return state === 'pending' || state === 'delivering';
}

/** How many items wait for the person: the count the headings and the header button show. */
export function countUnanswered(items: readonly InboxItem[]): number {
  return items.filter(item => item.status === 'open').length;
}

/** How many items "show all" would add. */
export function countCollapsed(items: readonly InboxItem[]): number {
  return items.filter(item => !isInboxItemListed(item)).length;
}

/** Open items by due date (undated last), then by when they were asked. */
function compareOpen(a: InboxItem, b: InboxItem): number {
  if (a.dueAt !== b.dueAt) {
    if (a.dueAt === undefined) return 1;
    if (b.dueAt === undefined) return -1;
    return a.dueAt < b.dueAt ? -1 : 1;
  }
  return a.createdAt - b.createdAt;
}

/** Rank of an entry in a lane: open, then listed, then collapsed. */
function rank(item: InboxItem): number {
  if (item.status === 'open') return 0;
  return isInboxItemListed(item) ? 1 : 2;
}

function compareEntries(a: InboxEntry, b: InboxEntry): number {
  const byRank = rank(a.item) - rank(b.item);
  if (byRank !== 0) return byRank;
  if (rank(a.item) === 0) return compareOpen(a.item, b.item);
  // What changed last is what the person did last.
  return b.updatedAt - a.updatedAt;
}

export interface InboxLane {
  /** The project, or null for the vault's own scope. */
  readonly projectId: string | null;
  readonly label: string;
  readonly openCount: number;
  readonly items: readonly InboxItem[];
}

export interface InboxLaneOptions {
  readonly showAll: boolean;
  readonly today: string;
  /** A project's name, or undefined when the project no longer exists. */
  readonly projectLabel: (projectId: string) => string | undefined;
  readonly vaultLabel: string;
}

/**
 * The lanes to draw. A lane with nothing in view is not drawn; the lane that
 * holds the most pressing item comes first.
 */
export function buildInboxLanes(entries: readonly InboxEntry[], options: InboxLaneOptions): InboxLane[] {
  const visible = entries
    .filter(entry => options.showAll || isInboxItemListed(entry.item))
    .sort(compareEntries);
  const lanes = new Map<string | null, InboxItem[]>();
  for (const { item } of visible) {
    const key = item.origin.projectId ?? null;
    lanes.set(key, [...(lanes.get(key) ?? []), item]);
  }
  // `visible` is sorted, so a lane's first item is its most pressing, and the
  // order in which lanes first appear is the order of their first items.
  return [...lanes].map(([projectId, items]) => ({
    projectId,
    label: projectId === null ? options.vaultLabel : options.projectLabel(projectId) ?? projectId,
    openCount: countUnanswered(items),
    items,
  }));
}
