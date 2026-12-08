import type { InboxStatusOutcome } from './askHuman';
import { isInboxItemFinished } from './transitions';
import type { InboxClarification, InboxEntry, InboxItem } from './types';
import { shortenText } from './validation';

export const INBOX_STATUS_MAX_LINES = 30;
const QUESTION_CHARS = 80;
const ANSWER_CHARS = 120;
const CLARIFICATION_CHARS = 120;
/** The most of an item's talk one reply carries; the rest is counted. */
const CLARIFICATION_LINES = 4;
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

/** `2026-12-08T15:40Z`: minutes are enough to place a question against an answer. */
function minuteOf(at: number): string {
  return `${new Date(at).toISOString().slice(0, 16)}Z`;
}

/**
 * Whether a parent whose cursor is `since` has not been shown this talk.
 * At the cursor's own millisecond it counts as new: the store writes one
 * change at a time, so a write that ended in that millisecond can be
 * followed by an explanation timed in it. Said twice is better than lost.
 */
function isTalkNew(entry: InboxClarification, since: number | undefined): boolean {
  return since === undefined || entry.at >= since;
}

/**
 * Where a page of `selected` (sorted by `updatedAt`) ends. At most 30 items,
 * cut only between milliseconds: the next call asks for what is strictly
 * newer than the cursor. And never where an item left for the next page has
 * talk said after `since` but before the cursor: the next page shows talk
 * from its own cursor on, so that talk would be lost. The page is shortened
 * to the last end that keeps both; if none does, it grows to the first.
 */
function pageEnd(selected: readonly InboxEntry[], since: number | undefined): number {
  const fits = (end: number): boolean => {
    if (end >= selected.length) return true;
    const cursor = selected[end - 1].updatedAt;
    if (selected[end].updatedAt === cursor) return false;
    return selected.slice(end).every(entry => !(entry.item.clarifications ?? [])
      .some(said => isTalkNew(said, since) && said.at < cursor));
  };
  const cut = Math.min(selected.length, INBOX_STATUS_MAX_LINES);
  for (let end = cut; end > 0; end -= 1) {
    if (fits(end)) return end;
  }
  let end = cut + 1;
  while (!fits(end)) end += 1;
  return end;
}

/**
 * The person's questions back and the thread's explanations said after
 * `since` (all of them without a cursor), indented under the item's line:
 * who, when, the text on one line (§6.7). Only the last few; the rest counted.
 */
function talkLines(item: InboxItem, since: number | undefined): string[] {
  const said = (item.clarifications ?? []).filter(entry => isTalkNew(entry, since));
  if (said.length === 0) return [];
  const shown = said.slice(-CLARIFICATION_LINES);
  const earlier = said.length - shown.length;
  return [
    ...(earlier > 0 ? [`  (${earlier} earlier)`] : []),
    ...shown.map((entry: InboxClarification) => `  ${entry.by === 'person' ? 'person asked' : 'thread explained'} ${
      minuteOf(entry.at)}: ${shortenText(entry.text, CLARIFICATION_CHARS)}`),
  ];
}

/**
 * What a parent's direct children asked and were answered, changed after
 * `since` (§4.5b).
 *
 * The cursor is the newest `updatedAt` shown. A page holds at most 30 items
 * and is cut where nothing is lost: not inside a millisecond, and not before
 * an item whose talk the next page would no longer show (`pageEnd`).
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

  const end = pageEnd(selected, since);
  const page = selected.slice(0, end);

  const cursor = page[page.length - 1].updatedAt;
  const lines = page.flatMap(entry => [lineFor(entry.item), ...talkLines(entry.item, since)]);
  const more = selected.length - page.length;
  if (more > 0) {
    lines.push(`${more} more; call again with cursor ${cursor}.`);
  }
  return { text: lines.join('\n'), cursor };
}
