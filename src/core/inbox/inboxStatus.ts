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
 * The talk of `item` a parent whose cursor is `cursor` has not been shown.
 * Talk is only ever appended (`addInboxClarification`), so when the cursor
 * counts how much of this item's talk was shown, the rest is new (T-094).
 * The count is trusted only while the talk it counted is still in place: the
 * first `n` entries must still hash to the mark the cursor kept (`talkMark`).
 * Another device's copy of the item (a sync conflict) can replace any of the
 * talk, not only its last entry, and with talk timed before the cursor
 * (T-098, T-101, T-102).
 * Otherwise — no count, one that no longer matches, or one longer than the
 * talk — all of the talk is shown again, never picked by time: replaced talk
 * can be older than the cursor (T-102). Said twice is better than lost.
 */
function newTalk(item: InboxItem, cursor: InboxCursor | undefined): readonly InboxClarification[] {
  const all = item.clarifications ?? [];
  if (cursor === undefined) return all;
  const shown = cursor.talk.get(item.id);
  if (shown !== undefined && countStillHolds(all, shown)) return all.slice(shown.count);
  return all;
}

/** Hex digits of a talk mark: 48 bits, so two different talks share one only by a rare chance. */
const TALK_MARK = /^[0-9a-f]{12}$/;

/**
 * A short hash of `talk` — every entry's time, side and text, in order — as
 * 12 hex digits (cyrb53, cut to 48 bits). Not for secrecy: it only tells one
 * talk from another, so a chance match costs at worst one talk not shown.
 * Plain arithmetic, so it runs the same anywhere, synchronously (T-101).
 */
function talkMark(talk: readonly InboxClarification[]): string {
  const text = JSON.stringify(talk.map(said => [said.at, said.by, said.text]));
  let h1 = 0xdeadbeef;
  let h2 = 0x41c6ce57;
  for (let index = 0; index < text.length; index += 1) {
    const code = text.charCodeAt(index);
    h1 = Math.imul(h1 ^ code, 2654435761);
    h2 = Math.imul(h2 ^ code, 1597334677);
  }
  h1 = Math.imul(h1 ^ (h1 >>> 16), 2246822507) ^ Math.imul(h2 ^ (h2 >>> 13), 3266489909);
  h2 = Math.imul(h2 ^ (h2 >>> 16), 2246822507) ^ Math.imul(h1 ^ (h1 >>> 13), 3266489909);
  return ((h2 >>> 0) & 0xffff).toString(16).padStart(4, '0') + (h1 >>> 0).toString(16).padStart(8, '0');
}

/** Whether `all` still begins with exactly the talk `shown` counted. */
function countStillHolds(all: readonly InboxClarification[], shown: ShownTalk): boolean {
  return shown.count >= 1 && shown.count <= all.length && talkMark(all.slice(0, shown.count)) === shown.mark;
}

/**
 * Where a page of `selected` (sorted by `updatedAt`) ends. At most 30 items,
 * cut only between milliseconds: the next call asks for what is strictly
 * newer than the cursor. The page is shortened to the last end that keeps
 * that; if none does, it grows to the first. Talk needs no care at the cut:
 * it is never picked by time, and an item left for the next page keeps the
 * count it had (`newTalk`, T-102).
 */
function pageEnd(selected: readonly InboxEntry[]): number {
  const fits = (end: number): boolean => end >= selected.length || selected[end].updatedAt !== selected[end - 1].updatedAt;
  const cut = Math.min(selected.length, INBOX_STATUS_MAX_LINES);
  for (let end = cut; end > 0; end -= 1) {
    if (fits(end)) return end;
  }
  let end = cut + 1;
  while (!fits(end)) end += 1;
  return end;
}

/**
 * The person's questions back and the thread's explanations not yet shown
 * to the cursor (all of them without a cursor, `newTalk`), indented under the item's line:
 * who, when, the text on one line (§6.7). Only the last few; the rest counted.
 */
function talkLines(item: InboxItem, since: InboxCursor | undefined): string[] {
  const said = newTalk(item, since);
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
 *
 * `talk` counts, per item, how much of its talk was shown, with a hash of
 * all of that talk (`id=n@<12 hex>`, `talkMark`), so an item changed again
 * later does not repeat it (T-094, T-098, T-101). Talk without a count is
 * shown in full again, so the count is kept for every child whose talk was
 * shown, as long as it still matches (T-102), and until the child is finished
 * and passed (T-104, `cursorAt`). Written as
 * `<ms>;<id@revision,…>;<id=n@hash,…>`; the last part is left out when empty.
 */
interface InboxCursor {
  readonly at: number;
  readonly seen: ReadonlySet<string> | null;
  readonly talk: ReadonlyMap<string, ShownTalk>;
}

interface ShownTalk {
  readonly count: number;
  readonly mark: string;
}

function seenMark(entry: InboxEntry): string {
  return entry.revision === undefined ? entry.item.id : `${entry.item.id}@${entry.revision}`;
}

/** Reads a cursor back. One it cannot read is treated as none: everything is shown, nothing lost. */
function parseCursor(since: InboxStatusCursorInput): InboxCursor | undefined {
  if (since === undefined) return undefined;
  const none = new Map<string, ShownTalk>();
  if (typeof since === 'number') return Number.isFinite(since) ? { at: since, seen: null, talk: none } : undefined;
  const [timeText, marksText, talkText] = since.split(';');
  const timePart = timeText.trim();
  if (!/^\d+$/.test(timePart)) return undefined;
  const at = Number(timePart);
  if (marksText === undefined) return { at, seen: null, talk: none };
  const list = (text: string | undefined): string[] => (text ?? '').split(',').map(part => part.trim()).filter(part => part.length > 0);
  const talk = new Map<string, ShownTalk>();
  for (const part of list(talkText)) {
    const split = part.lastIndexOf('=');
    const shown = /^(\d+)@(.+)$/.exec(part.slice(split + 1));
    // A part it cannot read (one without a mark, before T-098, or with the
    // `<at><p|t>` mark of T-098) is left out: that item's talk is then shown
    // in full, repeated rather than lost.
    if (split > 0 && shown && TALK_MARK.test(shown[2])) talk.set(part.slice(0, split), { count: Number(shown[1]), mark: shown[2] });
  }
  return { at, seen: new Set(list(marksText)), talk };
}

/**
 * The cursor after a reply whose newest change is `at`: every child at that
 * millisecond counts as seen; `shownTalk` is how much talk of each item the
 * parent has now been shown, kept while it still matches the item's talk.
 *
 * The count of a finished item (`isInboxItemFinished`) the cursor has passed
 * (`updatedAt <= at`) is dropped: it was shown finished, and a finished item
 * does not change again, so the count is never needed in the usual flow. The
 * cursor then grows only with the children still in progress that have talk.
 * One left for the next page keeps its count until that page shows it. If a
 * dropped item changes after all (another device's copy), its talk is shown
 * in full again: repeated, never lost (T-104).
 */
function cursorAt(children: readonly InboxEntry[], at: number, shownTalk: ReadonlyMap<string, ShownTalk>): string {
  const marks = children.filter(entry => entry.updatedAt === at).map(seenMark).sort();
  const talk = children
    .flatMap(entry => {
      if (entry.updatedAt <= at && isInboxItemFinished(entry.item)) return [];
      const shown = shownTalk.get(entry.item.id);
      const all = entry.item.clarifications ?? [];
      const keep = shown !== undefined && countStillHolds(all, shown);
      return keep ? [`${entry.item.id}=${shown.count}@${shown.mark}`] : [];
    })
    .sort();
  return `${at};${marks.join(',')}${talk.length > 0 ? `;${talk.join(',')}` : ''}`;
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
 * nothing is lost: not inside a millisecond (`pageEnd`).
 */
export function summarizeChildInbox(
  entries: readonly InboxEntry[],
  parentConversationId: string,
  since: InboxStatusCursorInput,
  now: number,
): InboxStatusOutcome {
  const children = entries.filter(entry => entry.item.origin.parentConversationId === parentConversationId);
  const cursorIn = parseCursor(since);
  const selected = children
    .filter(entry => (cursorIn === undefined
      ? !isInboxItemFinished(entry.item) || now - entry.updatedAt < RECENT_MS
      : isChangedAfter(entry, cursorIn)))
    .sort((left, right) => left.updatedAt - right.updatedAt || left.item.id.localeCompare(right.item.id));

  if (selected.length === 0) {
    if (cursorIn !== undefined) {
      return { text: `No change since ${cursorIn.at}.`, cursor: cursorAt(children, cursorIn.at, cursorIn.talk) };
    }
    const newest = children.reduce((max, entry) => Math.max(max, entry.updatedAt), 0);
    return { text: 'No inbox items from your threads.', cursor: cursorAt(children, newest, new Map()) };
  }

  const end = pageEnd(selected);
  const page = selected.slice(0, end);

  // Everything of a shown item's talk counts as shown, the "(N earlier)" too.
  const shownTalk = new Map(cursorIn?.talk ?? []);
  for (const entry of page) {
    const all = entry.item.clarifications ?? [];
    if (all.length > 0) shownTalk.set(entry.item.id, { count: all.length, mark: talkMark(all) });
    else shownTalk.delete(entry.item.id);
  }
  const cursor = cursorAt(children, page[page.length - 1].updatedAt, shownTalk);
  const lines = page.flatMap(entry => [lineFor(entry.item), ...talkLines(entry.item, cursorIn)]);
  const more = selected.length - page.length;
  if (more > 0) {
    lines.push(`${more} more; call again with cursor ${cursor}.`);
  }
  return { text: lines.join('\n'), cursor };
}
