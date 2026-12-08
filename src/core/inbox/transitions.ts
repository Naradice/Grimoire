import type { InboxDelivery, InboxDeliveryError, InboxItem } from './types';
import { INBOX_LIMITS } from './validation';

/** Terminal items are kept this long after they end (§3.6). */
export const INBOX_RETENTION_MS = 30 * 24 * 60 * 60 * 1000;

export type InboxTransition =
  | { readonly ok: true; readonly item: InboxItem }
  | { readonly ok: false; readonly reason: 'not-open' | 'invalid'; readonly message: string };

/** What the person saves waits for them to send it, or for the thread's last open item (§6.6). */
function heldDelivery(): InboxDelivery {
  return { state: 'pending', attempts: 0, lastAttemptAt: 0, deliveredAt: 0, held: true };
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
      ...(by === 'person' ? { delivery: heldDelivery() } : {}),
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
      delivery: heldDelivery(),
    },
  };
}

/**
 * The person asked the thread about an open item, or the thread explained it
 * (§6.7). Nothing is answered: the item stays open and has no delivery.
 */
export function addInboxClarification(
  item: InboxItem,
  by: 'person' | 'thread',
  text: string,
  at: number,
): InboxTransition {
  if (item.status !== 'open') return notOpen(item);
  const said = text.trim();
  if (!said) return { ok: false, reason: 'invalid', message: 'The text is empty.' };
  if (said.length > INBOX_LIMITS.clarification) {
    return { ok: false, reason: 'invalid', message: `The text is longer than ${INBOX_LIMITS.clarification} characters.` };
  }
  const earlier = item.clarifications ?? [];
  if (earlier.length >= INBOX_LIMITS.clarifications) {
    return {
      ok: false,
      reason: 'invalid',
      message: `Inbox item ${item.id} already has ${INBOX_LIMITS.clarifications} questions and explanations.`,
    };
  }
  return { ok: true, item: { ...item, clarifications: [...earlier, { by, text: said, at }] } };
}

/**
 * The origin conversation was deleted. An open item can no longer be answered
 * to anyone; an answer or a dismissal that had not reached it never will, so
 * its delivery is skipped and the answer stays on the item (§3.3).
 */
export function orphanInboxItem(item: InboxItem): InboxItem {
  if (item.status === 'open') return { ...item, status: 'orphaned' };
  const skipped = skipInboxDelivery(item);
  return skipped.ok ? skipped.item : item;
}

/** An answer or a dismissal whose delivery has not finished: pending, delivering or failed. */
export function inboxItemAwaitsDelivery(item: InboxItem): boolean {
  const state = item.delivery?.state;
  return state === 'pending' || state === 'delivering' || state === 'failed';
}

function notDeliverable(item: InboxItem): InboxTransition {
  return {
    ok: false,
    reason: 'not-open',
    message: `Inbox item ${item.id} has no delivery to make (${item.delivery?.state ?? item.status}).`,
  };
}

/**
 * The attempt is written before the send (§6.3 step 2), so a restart in the
 * middle finds `delivering` and checks the transcript rather than guessing.
 * Only a pending or failed delivery begins: one under way belongs to whoever
 * began it. Beginning a held answer is sending it, so `held` is gone (§6.6).
 */
export function beginInboxDelivery(item: InboxItem, at: number): InboxTransition {
  const delivery = item.delivery;
  if (!delivery || (delivery.state !== 'pending' && delivery.state !== 'failed')) return notDeliverable(item);
  return {
    ok: true,
    item: {
      ...item,
      delivery: {
        state: 'delivering',
        attempts: delivery.attempts + 1,
        lastAttemptAt: at,
        deliveredAt: 0,
      },
    },
  };
}

/**
 * The message is in the conversation. Settles any unfinished delivery, because
 * the transcript is the arbiter (§6.3): a marker found there means delivered,
 * whatever the record said. Already delivered changes nothing.
 */
export function finishInboxDelivery(item: InboxItem, at: number): InboxTransition {
  if (item.delivery?.state === 'delivered') return { ok: true, item };
  if (!inboxItemAwaitsDelivery(item)) return notDeliverable(item);
  const { lastError: _lastError, ...delivery } = item.delivery!;
  return { ok: true, item: { ...item, delivery: { ...delivery, state: 'delivered', deliveredAt: at } } };
}

/** The attempt did not land. Never written over a delivery that finished. */
export function failInboxDelivery(item: InboxItem, error: InboxDeliveryError): InboxTransition {
  if (!inboxItemAwaitsDelivery(item)) return notDeliverable(item);
  return { ok: true, item: { ...item, delivery: { ...item.delivery!, state: 'failed', lastError: error } } };
}

/** The origin conversation is gone: nothing is sent, and the answer stays on the item. */
export function skipInboxDelivery(item: InboxItem): InboxTransition {
  if (!inboxItemAwaitsDelivery(item)) return notDeliverable(item);
  const { lastError: _lastError, ...delivery } = item.delivery!;
  return { ok: true, item: { ...item, delivery: { ...delivery, state: 'skipped' } } };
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
