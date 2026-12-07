import type { InboxItem } from './types';

/**
 * What an answer says when it reaches the thread that asked
 * (`docs/inbox-design.md` §6.1), and how a transcript is searched for it (§6.3).
 *
 * The message states facts — whose reply it is, what was asked, what was
 * chosen or written — and instructs nothing. It is not, by itself, authority
 * for an irreversible action (§10), so it carries no word that would read as
 * one.
 */

/** The idempotency key of a delivery: the item id is its nonce. */
export function inboxMarker(id: string): string {
  return `[Grimoire inbox ${id}]`;
}

function quoted(text: string): string {
  return `"${text}"`;
}

export function inboxDeliveryMessage(item: InboxItem): string {
  const marker = inboxMarker(item.id);
  if (item.status === 'withdrawn') {
    return `${marker} User's reply to your question ${quoted(item.question)}: `
      + 'this is not needed. You may stop waiting for it.';
  }
  const written = item.answer?.text ? [`Written: ${item.answer.text}`] : [];
  if (item.kind === 'task') {
    return [
      `${marker} User's report on your task ${quoted(item.question)}: the task is done.`,
      ...written,
    ].join('\n');
  }
  const option = item.options?.find(candidate => candidate.id === item.answer?.optionId);
  return [
    `${marker} User's answer/choice to your question ${quoted(item.question)}:`,
    ...(option ? [`Chosen: ${option.label}`] : []),
    ...written,
  ].join('\n');
}

/** The part of a chat message the search reads; any transcript's messages fit it. */
export interface InboxTranscriptMessage {
  readonly role: string;
  readonly content?: string;
  readonly displayContent?: string;
}

/**
 * Whether a user message in the transcript carries the item's marker.
 *
 * Both what was sent and what was shown are read: a provider may wrap the text
 * it sends in context, and the transcript may keep either.
 */
export function transcriptHasInboxMarker(messages: readonly InboxTranscriptMessage[], id: string): boolean {
  const marker = inboxMarker(id);
  return messages.some(message => message.role === 'user'
    && ((message.content?.includes(marker) ?? false) || (message.displayContent?.includes(marker) ?? false)));
}
