import { heldRecords, isHeld, threadHasOpenItems } from '@naradice/inbox';

import { toCommonRecord } from './commonRecord';
import type { InboxItem } from './types';

/**
 * Answers the person saved and has not sent yet (`docs/inbox-design.md` §6.6),
 * by the shared rules (`@naradice/inbox`).
 *
 * A thread's answers are held so that they reach it as one message, waking it
 * once. They leave when the person sends them, sends one now, or when the
 * thread's last open item closes; never on their own at start.
 */

/** Saved by the person and not sent yet. */
export function inboxDeliveryIsHeld(item: InboxItem): boolean {
  return isHeld(toCommonRecord(item));
}

/** The thread's held answers, in the order the person gave them. */
export function heldInboxItems(items: readonly InboxItem[], conversationId: string): InboxItem[] {
  const byId = new Map(items.map(item => [item.id, item]));
  return heldRecords(items.map(toCommonRecord), conversationId)
    .map(record => byId.get(record.item.id))
    .filter((item): item is InboxItem => item !== undefined);
}

/** Whether the thread still waits on the person for something it asked. */
export function threadHasOpenInboxItems(
  items: readonly InboxItem[],
  conversationId: string,
  excludingItemId?: string,
): boolean {
  return threadHasOpenItems(items.map(toCommonRecord), conversationId, excludingItemId);
}
