import type { InboxItem } from './types';

/**
 * Answers the person saved and has not sent yet (`docs/inbox-design.md` §6.6).
 *
 * A thread's answers are held so that they reach it as one message, waking it
 * once. They leave when the person sends them, sends one now, or when the
 * thread's last open item closes; never on their own at start.
 */

/** Saved by the person and not sent yet. */
export function inboxDeliveryIsHeld(item: InboxItem): boolean {
  return item.status !== 'open' && item.delivery?.state === 'pending' && item.delivery.held === true;
}

/** The thread's held answers, in the order the person gave them. */
export function heldInboxItems(items: readonly InboxItem[], conversationId: string): InboxItem[] {
  return items
    .filter(item => item.origin.conversationId === conversationId && inboxDeliveryIsHeld(item))
    .sort((a, b) => heldAt(a) - heldAt(b));
}

/** Whether the thread still waits on the person for something it asked. */
export function threadHasOpenInboxItems(
  items: readonly InboxItem[],
  conversationId: string,
  excludingItemId?: string,
): boolean {
  return items.some(item => (
    item.status === 'open' &&
    item.origin.conversationId === conversationId &&
    item.id !== excludingItemId
  ));
}

function heldAt(item: InboxItem): number {
  return item.answer?.answeredAt ?? item.withdrawn?.at ?? item.createdAt;
}
