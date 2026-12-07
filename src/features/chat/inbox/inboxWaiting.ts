import type { InboxEntry } from '../../../core/inbox/types';
import { t } from '../../../i18n/i18n';

/**
 * One line in a thread's column while it waits on the person, so a tab left
 * open shows why it went quiet (`docs/inbox-design.md` §12, "settled after
 * the second pass"). A presentation of the items, nothing stored: it clears
 * when they are answered or withdrawn.
 */
export function waitingLineFor(entries: readonly InboxEntry[], conversationId: string | null): string | null {
  if (!conversationId) return null;
  const open = entries
    .map(entry => entry.item)
    .filter(item => item.status === 'open' && item.origin.conversationId === conversationId)
    .sort((a, b) => a.createdAt - b.createdAt);
  const first = open[0];
  if (!first) return null;
  return open.length === 1
    ? t('chat.ui.inbox.waiting', { question: first.question })
    : t('chat.ui.inbox.waitingMore', { question: first.question, count: open.length - 1 });
}

export function renderInboxWaiting(el: HTMLElement, line: string | null): void {
  el.setText(line ?? '');
  el.toggleClass('grimoire-hidden', line === null);
}
