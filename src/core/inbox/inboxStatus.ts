import type { InboxStatusOutcome } from './askHuman';
import { isInboxItemFinished } from './transitions';
import type { InboxEntry, InboxItem } from './types';
import { shortenText } from './validation';

export const INBOX_STATUS_MAX_LINES = 30;
const QUESTION_CHARS = 80;
const ANSWER_CHARS = 120;
/** Without a cursor, finished items this recent are still shown. */
const RECENT_MS = 24 * 60 * 60 * 1000;

function answerText(item: InboxItem): string | null {
  if (!item.answer) return null;
  const chosen = item.answer.optionId
    ? item.options?.find(option => option.id === item.answer?.optionId)?.label ?? item.answer.optionId
    : null;
  const parts = [chosen, item.answer.text].filter((part): part is string => !!part);
  return parts.length > 0 ? shortenText(parts.join('; '), ANSWER_CHARS) : null;
}

/** `id · thread · kind · status · question · answer · due · delivery`, leaving out what is absent. */
function lineFor(item: InboxItem): string {
  const answer = answerText(item);
  return [
    item.id,
    item.origin.threadTitle,
    item.kind,
    item.status,
    shortenText(item.question, QUESTION_CHARS),
    ...(answer ? [`answer: ${answer}`] : []),
    ...(item.dueAt ? [`due ${item.dueAt}`] : []),
    ...(item.delivery ? [`delivery ${item.delivery.state}`] : []),
  ].join(' · ');
}

/**
 * What a parent's direct children asked and were answered, changed after
 * `since` (§4.5b).
 *
 * The cursor is the newest `updatedAt` shown. A page cut at 30 lines never
 * splits items that changed in the same millisecond, because the next call
 * asks for what is strictly newer than the cursor: the page is shortened to
 * the last whole millisecond, or — if one millisecond alone fills it — grown
 * to hold all of it.
 */
export function summarizeChildInbox(
  entries: readonly InboxEntry[],
  parentConversationId: string,
  since: number | undefined,
  now: number,
): InboxStatusOutcome {
  const children = entries.filter(entry => entry.item.origin.parentConversationId === parentConversationId);
  const selected = children
    .filter(entry => (since === undefined
      ? !isInboxItemFinished(entry.item) || now - entry.updatedAt < RECENT_MS
      : entry.updatedAt > since))
    .sort((left, right) => left.updatedAt - right.updatedAt || left.item.id.localeCompare(right.item.id));

  if (selected.length === 0) {
    if (since !== undefined) return { text: `No change since ${since}.`, cursor: since };
    const newest = children.reduce((max, entry) => Math.max(max, entry.updatedAt), 0);
    return { text: 'No inbox items from your threads.', cursor: newest };
  }

  let page = selected;
  if (selected.length > INBOX_STATUS_MAX_LINES) {
    let end = INBOX_STATUS_MAX_LINES;
    const cutAt = selected[end - 1].updatedAt;
    if (selected[end].updatedAt === cutAt) {
      let start = end - 1;
      while (start > 0 && selected[start - 1].updatedAt === cutAt) start -= 1;
      if (start > 0) {
        end = start;
      } else {
        while (end < selected.length && selected[end].updatedAt === cutAt) end += 1;
      }
    }
    page = selected.slice(0, end);
  }

  const cursor = page[page.length - 1].updatedAt;
  const lines = page.map(entry => lineFor(entry.item));
  const more = selected.length - page.length;
  if (more > 0) {
    lines.push(`${more} more; call again with cursor ${cursor}.`);
  }
  return { text: lines.join('\n'), cursor };
}
