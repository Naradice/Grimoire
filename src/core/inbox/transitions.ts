import type { InboxDelivery, InboxItem } from './types';

/** Terminal items are kept this long after they end (§3.6). */
export const INBOX_RETENTION_MS = 30 * 24 * 60 * 60 * 1000;

export type InboxTransition =
  | { readonly ok: true; readonly item: InboxItem }
  | { readonly ok: false; readonly reason: 'not-open' | 'invalid'; readonly message: string };

function pendingDelivery(): InboxDelivery {
  return { state: 'pending', attempts: 0, lastAttemptAt: 0, deliveredAt: 0 };
}

function notOpen(item: InboxItem): InboxTransition {
  return {
    ok: false,
    reason: 'not-open',
    message: `Inbox item ${item.id} is ${item.status}, no longer open; nothing changed.`,
  };
}

/**
 * Withdraws an open item.
 *
 * A thread that withdraws needs to hear nothing back. A person who dismisses
 * ("not needed") is answering, in effect, so the dismissal waits for delivery
 * the way an answer does — the thread must not wait for ever (§3.2).
 */
export function withdrawInboxItem(item: InboxItem, by: 'thread' | 'person', at: number): InboxTransition {
  if (item.status !== 'open') return notOpen(item);
  return {
    ok: true,
    item: {
      ...item,
      status: 'withdrawn',
      withdrawn: { at, by },
      ...(by === 'person' ? { delivery: pendingDelivery() } : {}),
    },
  };
}

/** Records the person's answer; it waits for delivery (§6.3 step 1). */
export function answerInboxItem(
  item: InboxItem,
  answer: { readonly optionId?: string; readonly text?: string },
  at: number,
): InboxTransition {
  if (item.status !== 'open') return notOpen(item);
  const text = answer.text?.trim() || undefined;
  const optionId = answer.optionId || undefined;
  if (item.kind === 'decision') {
    if (optionId && !item.options?.some(option => option.id === optionId)) {
      return { ok: false, reason: 'invalid', message: `Inbox item ${item.id} has no option "${optionId}".` };
    }
    if (text && !item.allowFreeform) {
      return { ok: false, reason: 'invalid', message: `Inbox item ${item.id} does not take a written answer.` };
    }
    if (!optionId && !text) {
      return { ok: false, reason: 'invalid', message: 'An answer needs a chosen option or written text.' };
    }
  } else if (optionId) {
    return { ok: false, reason: 'invalid', message: 'A task has no options to choose.' };
  }
  return {
    ok: true,
    item: {
      ...item,
      status: 'answered',
      answer: { ...(optionId ? { optionId } : {}), ...(text ? { text } : {}), answeredAt: at },
      delivery: pendingDelivery(),
    },
  };
}

/** The origin conversation was deleted: an open item can no longer be answered to anyone. */
export function orphanInboxItem(item: InboxItem): InboxItem {
  return item.status === 'open' ? { ...item, status: 'orphaned' } : item;
}

/**
 * Whether an item has finished: nothing more will happen to it on its own.
 *
 * An answer or a dismissal is finished once delivered or skipped; one still
 * pending, delivering or failed is not — a failed delivery is something a
 * person must see, so it never ages out.
 */
export function isInboxItemFinished(item: InboxItem): boolean {
  if (item.status === 'open') return false;
  if (item.status === 'orphaned') return true;
  if (!item.delivery) return item.status === 'withdrawn';
  return item.delivery.state === 'delivered' || item.delivery.state === 'skipped';
}

/**
 * Whether retention removes the item now.
 *
 * `updatedAt` is when the record last changed. A finished item does not change
 * again, so that is when it ended.
 */
export function isInboxItemExpired(item: InboxItem, updatedAt: number, now: number): boolean {
  return isInboxItemFinished(item) && now - updatedAt >= INBOX_RETENTION_MS;
}
