import {
  addClarification,
  answerItem,
  awaitsDelivery,
  beginDelivery,
  confirmDeliveredByEvidence,
  failDelivery,
  GRIMOIRE_TO_COMMON_ERROR,
  type InboxRecord,
  isRecordFinished,
  orphanItem,
  retryDelivery,
  skipDelivery,
  type Transition,
  withdrawItem,
} from '@naradice/inbox';

import { fromCommonRecord, isoTime, toCommonRecord } from './commonRecord';
import type { InboxDeliveryError, InboxItem } from './types';

/** Terminal items are kept this long after they end (§3.6). */
export const INBOX_RETENTION_MS = 30 * 24 * 60 * 60 * 1000;

export type InboxTransition =
  | { readonly ok: true; readonly item: InboxItem }
  | { readonly ok: false; readonly reason: 'not-open' | 'invalid'; readonly message: string };

/**
 * How an item moves: the shared rules (`@naradice/inbox`) decide, on the
 * common shape, and the result is written back in Grimoire's file shape.
 *
 * What the person saves is held (§6.6): it waits for them to send it, or for
 * the thread's last open item. A transition that changes nothing returns the
 * same item, so the store writes nothing.
 */
const HOLD = { hold: true } as const;

function settle(item: InboxItem, record: InboxRecord, result: Transition): InboxTransition {
  if (!result.ok) {
    return { ok: false, reason: result.reason === 'invalid' ? 'invalid' : 'not-open', message: result.message };
  }
  if (result.value === record) return { ok: true, item };
  return { ok: true, item: fromCommonRecord(result.value) };
}

function apply(item: InboxItem, rule: (record: InboxRecord) => Transition): InboxTransition {
  const record = toCommonRecord(item);
  return settle(item, record, rule(record));
}

/**
 * Withdraws an open item.
 *
 * A thread that withdraws needs to hear nothing back. A person who dismisses
 * ("not needed") is answering, in effect, so the dismissal waits for delivery
 * the way an answer does — the thread must not wait for ever (§3.2).
 */
export function withdrawInboxItem(item: InboxItem, by: 'thread' | 'person', at: number): InboxTransition {
  return apply(item, record => withdrawItem(record, by === 'thread' ? 'source' : 'person', isoTime(at), HOLD));
}

/** Records the person's answer; it waits for delivery (§6.3 step 1). */
export function answerInboxItem(
  item: InboxItem,
  answer: { readonly optionId?: string; readonly text?: string },
  at: number,
): InboxTransition {
  return apply(item, record => answerItem(record, answer, isoTime(at), HOLD));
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
  return apply(item, record => addClarification(record, by, text, isoTime(at)));
}

/**
 * The origin conversation was deleted. An open item can no longer be answered
 * to anyone; an answer or a dismissal that had not reached it never will, so
 * its delivery is skipped and the answer stays on the item (§3.3).
 */
export function orphanInboxItem(item: InboxItem): InboxItem {
  const result = apply(item, record => orphanItem(record, isoTime(item.createdAt)));
  return result.ok ? result.item : item;
}

/** An answer or a dismissal whose delivery has not finished: pending, delivering or failed. */
export function inboxItemAwaitsDelivery(item: InboxItem): boolean {
  return awaitsDelivery(toCommonRecord(item));
}

/**
 * The attempt is written before the send (§6.3 step 2), so a restart in the
 * middle finds `delivering` and checks the transcript rather than guessing.
 * Only a pending or failed delivery begins: one under way belongs to whoever
 * began it. A failed one is sent again (the rules' *retry*), and the old
 * reason is not kept on the attempt. Beginning a held answer is sending it,
 * so `held` is gone (§6.6).
 */
export function beginInboxDelivery(item: InboxItem, at: number): InboxTransition {
  const now = isoTime(at);
  return apply(item, record => {
    const pending = record.delivery?.state === 'failed' ? retryDelivery(record, now) : { ok: true as const, value: record };
    if (!pending.ok) return pending;
    const begun = beginDelivery(pending.value, now);
    if (!begun.ok || !begun.value.delivery) return begun;
    return { ok: true, value: { ...begun.value, delivery: { ...begun.value.delivery, lastErrorCode: null, lastErrorMessage: null } } };
  });
}

/**
 * The message is in the conversation. Settles any unfinished delivery, because
 * the transcript is the arbiter (§6.3): a marker found there means delivered,
 * whatever the record said. Already delivered changes nothing.
 */
export function finishInboxDelivery(item: InboxItem, at: number): InboxTransition {
  return apply(item, record => confirmDeliveredByEvidence(record, isoTime(at)));
}

/**
 * The attempt did not land. Never written over a delivery that finished. A
 * delivery that fails before it began (pending, or failed again) is read as
 * the attempt it stands for, so the rules decide the same way.
 */
export function failInboxDelivery(item: InboxItem, error: InboxDeliveryError): InboxTransition {
  const failure = { errorCode: GRIMOIRE_TO_COMMON_ERROR[error] ?? error };
  return apply(item, record => {
    const delivery = record.delivery;
    if (!delivery || delivery.state === 'delivering' || !awaitsDelivery(record)) {
      return failDelivery(record, failure, delivery?.lastAttemptAt ?? isoTime(item.createdAt));
    }
    const attempt: InboxRecord = { ...record, delivery: { ...delivery, state: 'delivering' } };
    return failDelivery(attempt, failure, delivery.lastAttemptAt ?? isoTime(item.createdAt));
  });
}

/** The origin conversation is gone: nothing is sent, and the answer stays on the item. */
export function skipInboxDelivery(item: InboxItem): InboxTransition {
  return apply(item, record => skipDelivery(record, isoTime(item.createdAt)));
}

/**
 * Whether an item has finished: nothing more will happen to it on its own.
 *
 * An answer or a dismissal is finished once delivered or skipped; one still
 * pending, delivering or failed is not — a failed delivery is something a
 * person must see, so it never ages out.
 */
export function isInboxItemFinished(item: InboxItem): boolean {
  return isRecordFinished(toCommonRecord(item));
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
