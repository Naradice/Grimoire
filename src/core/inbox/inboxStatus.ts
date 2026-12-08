import type { InboxStatusCursorInput, InboxStatusOutcome } from './askHuman';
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
 * Where a parent's last reply ended: the newest `updatedAt` it showed, and
 * the items (`id@revision`) it had seen at that millisecond. Two writes can
 * share a millisecond, so the time alone cannot tell an item shown at the
 * cursor from one changed again in it (T-090). `seen` is null for an older
 * build's bare number: every item at that millisecond is shown again, said
 * twice rather than lost.
 */
interface InboxCursor {
  readonly at: number;
  readonly seen: ReadonlySet<string> | null;
}

function seenMark(entry: InboxEntry): string {
  return entry.revision === undefined ? entry.item.id : `${entry.item.id}@${entry.revision}`;
}

/** Reads a cursor back. One it cannot read is treated as none: everything is shown, nothing lost. */
function parseCursor(since: InboxStatusCursorInput): InboxCursor | undefined {
  if (since === undefined) return undefined;
  if (typeof since === 'number') return Number.isFinite(since) ? { at: since, seen: null } : undefined;
  const split = since.indexOf(';');
  const timePart = (split < 0 ? since : since.slice(0, split)).trim();
  if (!/^\d+$/.test(timePart)) return undefined;
  const at = Number(timePart);
  if (split < 0) return { at, seen: null };
  const marks = since.slice(split + 1).split(',').map(mark => mark.trim()).filter(mark => mark.length > 0);
  return { at, seen: new Set(marks) };
}

/** The cursor after a reply whose newest change is `at`: every child at that millisecond counts as seen. */
function cursorAt(children: readonly InboxEntry[], at: number): string {
  const marks = children.filter(entry => entry.updatedAt === at).map(seenMark).sort();
  return `${at};${marks.join(',')}`;
}

function isChangedAfter(entry: InboxEntry, cursor: InboxCursor): boolean {
  if (entry.updatedAt !== cursor.at) return entry.updatedAt > cursor.at;
  return cursor.seen === null || !cursor.seen.has(seenMark(entry));
}

/**
 * What a parent's direct children asked and were answered, changed after
 * `since` (§4.5b).
 *
 * The cursor is the newest `updatedAt` shown and what had been seen at that
 * millisecond (`InboxCursor`). A page holds at most 30 items and is cut where
 * nothing is lost: not inside a millisecond, and not before an item whose
 * talk the next page would no longer show (`pageEnd`).
 */
export function summarizeChildInbox(
  entries: readonly InboxEntry[],
  parentConversationId: string,
  since: InboxStatusCursorInput,
  now: number,
): InboxStatusOutcome {
  const children = entries.filter(entry => entry.item.origin.parentConversationId === parentConversationId);
  const cursorIn = parseCursor(since);
  const sinceAt = cursorIn?.at;
  const selected = children
    .filter(entry => (cursorIn === undefined
      ? !isInboxItemFinished(entry.item) || now - entry.updatedAt < RECENT_MS
      : isChangedAfter(entry, cursorIn)))
    .sort((left, right) => left.updatedAt - right.updatedAt || left.item.id.localeCompare(right.item.id));

  if (selected.length === 0) {
    if (cursorIn !== undefined) return { text: `No change since ${cursorIn.at}.`, cursor: cursorAt(children, cursorIn.at) };
    const newest = children.reduce((max, entry) => Math.max(max, entry.updatedAt), 0);
    return { text: 'No inbox items from your threads.', cursor: cursorAt(children, newest) };
  }

  const end = pageEnd(selected, sinceAt);
  const page = selected.slice(0, end);

  const cursor = cursorAt(children, page[page.length - 1].updatedAt);
  const lines = page.flatMap(entry => [lineFor(entry.item), ...talkLines(entry.item, sinceAt)]);
  const more = selected.length - page.length;
  if (more > 0) {
    lines.push(`${more} more; call again with cursor ${cursor}.`);
  }
  return { text: lines.join('\n'), cursor };
}
