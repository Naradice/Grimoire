import { t } from '../../../i18n/i18n';

export interface InboxNoticeHost {
  readonly settings: { readonly humanInboxNotice?: boolean };
  isInboxViewVisible(): boolean;
  notify(text: string): void;
}

/**
 * One non-blocking notice when a thread registers an item and the Inbox view
 * is not in sight (`docs/inbox-design.md` §5.2). Off unless the person turned
 * it on: a notice per item from a fleet of threads is the noise the view
 * exists to avoid.
 */
export function noticeNewInboxItem(host: InboxNoticeHost, item: { readonly question: string }): void {
  if (host.settings.humanInboxNotice !== true) return;
  if (host.isInboxViewVisible()) return;
  host.notify(t('chat.ui.inbox.newItemNotice', { question: item.question }));
}
