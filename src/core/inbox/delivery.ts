import { INBOX_DELIVERY_ERRORS, type InboxDeliveryError, type InboxItem } from './types';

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

/** What one entry of a message that carries several answers says after its question (§6.6). */
function batchEntryReply(item: InboxItem): string {
  if (item.status === 'withdrawn') return 'not needed. You may stop waiting for it.';
  const written = item.answer?.text ? [`Written: ${item.answer.text}`] : [];
  if (item.kind === 'task') return ['the task is done.', ...written].join('; ');
  const option = item.options?.find(candidate => candidate.id === item.answer?.optionId);
  return [...(option ? [`Chosen: ${option.label}`] : []), ...written].join('; ');
}

/**
 * Several answers to one thread, as one message (§6.6). Each entry keeps its
 * item's marker, so each is found in the transcript on its own (§6.3); the
 * header names no item. One answer is the §6.1 message.
 */
export function inboxBatchMessage(items: readonly InboxItem[]): string {
  if (items.length === 1) return inboxDeliveryMessage(items[0]);
  const entries = items.map((item, index) => {
    const entry = `${index + 1}. ${inboxMarker(item.id)} ${quoted(item.question)} — ${batchEntryReply(item)}`;
    // Lines after the first are indented, so the numbering stays readable.
    return entry.split('\n').join('\n   ');
  });
  return [`[Grimoire inbox] User's answers to your questions (${items.length}):`, ...entries].join('\n');
}

/** What follows the marker in a question the person asks back (§6.7). Not an answer. */
const ASK_BACK_LEAD = ' Question from the person about your question ';

/**
 * The person's question about an open item, to the thread that asked it
 * (§6.7). It starts with the item's marker so the thread knows which item, and
 * says the item is still open, so the thread does not take it for the answer.
 */
export function inboxAskBackMessage(item: InboxItem, question: string): string {
  return [
    `${inboxMarker(item.id)}${ASK_BACK_LEAD}${quoted(item.question)}: ${question}`,
    'The item is still open. Reply with clarify_human_request; the answer comes later as before.',
  ].join('\n');
}

/**
 * Whether the text carries the item's answer (or dismissal): the marker, not as
 * the head of a question asked back. A question asked back carries the same
 * marker and must not be taken for the answer, or the answer that follows it
 * would be counted delivered and never sent (§6.3, §6.7).
 */
export function textCarriesInboxAnswer(text: string | undefined, id: string): boolean {
  if (!text) return false;
  const marker = inboxMarker(id);
  for (let at = text.indexOf(marker); at >= 0; at = text.indexOf(marker, at + marker.length)) {
    if (!text.startsWith(ASK_BACK_LEAD, at + marker.length)) return true;
  }
  return false;
}

/** The part of a chat message the search reads; any transcript's messages fit it. */
export interface InboxTranscriptMessage {
  readonly role: string;
  readonly content?: string;
  readonly displayContent?: string;
}

/**
 * Whether a user message in the transcript carries the item's marker — as an
 * answer: a question asked back about it does not count (§6.7).
 *
 * Both what was sent and what was shown are read: a provider may wrap the text
 * it sends in context, and the transcript may keep either.
 */
export function transcriptHasInboxMarker(messages: readonly InboxTranscriptMessage[], id: string): boolean {
  return messages.some(message => message.role === 'user'
    && (textCarriesInboxAnswer(message.content, id) || textCarriesInboxAnswer(message.displayContent, id)));
}

/**
 * The sentences the first build of step 3 recorded, before reasons were codes.
 * Read so a record it wrote is shown in the person's language and, above all,
 * an unreadable one is still left for a person (§6.3).
 */
const SENTENCE_ERRORS: readonly (readonly [string, InboxDeliveryError])[] = [
  ['The tab was closed before the answer went in.', 'closed'],
  ['The thread did not take the message.', 'not-taken'],
  ['The conversation could not be opened in a tab.', 'no-tab'],
  ['The conversation could not be loaded into its tab.', 'not-bound'],
  ['The tab cannot take messages.', 'no-input'],
  ['A send was cut off by a restart, and the conversation could not be read', 'unreadable'],
  ['Interrupted by a restart.', 'interrupted'],
];

const CODES: ReadonlySet<string> = new Set(INBOX_DELIVERY_ERRORS);

/**
 * The code a recorded reason stands for, or null for a reason this build does
 * not know (an older sentence, an outside writer's text), which is shown as it is.
 */
export function inboxDeliveryErrorCode(lastError: string | undefined): InboxDeliveryError | null {
  if (lastError === undefined) return null;
  if (CODES.has(lastError)) return lastError as InboxDeliveryError;
  const sentence = SENTENCE_ERRORS.find(([start]) => lastError.startsWith(start));
  if (sentence) return sentence[1];
  if (lastError.endsWith(' is turned off in settings.')) return 'provider-off';
  return null;
}

/**
 * A failed delivery that waits for a person rather than the next start: the
 * send may have arrived, and the transcript could not tell (§6.3). Retry sends it.
 */
export function inboxDeliveryWaitsForPerson(item: InboxItem): boolean {
  return item.delivery?.state === 'failed' && inboxDeliveryErrorCode(item.delivery.lastError) === 'unreadable';
}
