import { summarizeChildInbox } from '@/core/inbox/inboxStatus';
import type { InboxClarification, InboxEntry, InboxItem } from '@/core/inbox/types';

const HOUR = 60 * 60 * 1000;
const NOW = Date.UTC(2026, 11, 7, 12);

function entry(
  id: string,
  updatedAt: number,
  overrides: Partial<InboxItem> = {},
  parentConversationId: string | null = 'conv-pm',
): InboxEntry {
  return {
    updatedAt,
    item: {
      id,
      kind: 'decision',
      status: 'open',
      title: `Title ${id}`,
      question: `Question ${id}?`,
      options: [{ id: 'a', label: 'Yes' }, { id: 'b', label: 'No' }],
      allowFreeform: true,
      createdAt: updatedAt,
      origin: {
        conversationId: `conv-dev-${id}`,
        providerId: 'claude',
        threadTitle: `Dev ${id}`,
        ...(parentConversationId ? { parentConversationId } : {}),
      },
      ...overrides,
    },
  };
}

describe('summarizeChildInbox', () => {
  it('lists only the items of the caller\'s direct children', () => {
    const result = summarizeChildInbox([
      entry('mine', NOW - 1000),
      entry('other', NOW - 1000, {}, 'conv-other-pm'),
      entry('orphan', NOW - 1000, {}, null),
    ], 'conv-pm', undefined, NOW);

    expect(result.text).toContain('mine');
    expect(result.text).not.toContain('other');
    expect(result.text).not.toContain('orphan');
  });

  it('writes one compact line per item: id, thread, kind, status, question, answer, due, delivery', () => {
    const result = summarizeChildInbox([
      entry('i1', NOW - 1000, {
        status: 'answered',
        dueAt: '2026-12-12',
        answer: { optionId: 'b', text: 'not now', answeredAt: NOW - 1000 },
        delivery: { state: 'pending', attempts: 0, lastAttemptAt: 0, deliveredAt: 0 },
        detail: 'SECRET DETAIL THAT STAYS WITH THE CHILD',
      }),
    ], 'conv-pm', undefined, NOW);

    const line = result.text.split('\n').find(text => text.startsWith('i1'));
    expect(line).toBe('i1 · Dev i1 · decision · answered · Question i1? · answer: No; not now · due 2026-12-12 · delivery pending');
    expect(result.text).not.toContain('SECRET');
  });

  it('shortens the question to 80 and the answer to 120 characters', () => {
    const result = summarizeChildInbox([
      entry('i1', NOW - 1000, {
        question: 'q'.repeat(200),
        status: 'answered',
        allowFreeform: true,
        answer: { text: 'a'.repeat(300), answeredAt: NOW },
      }),
    ], 'conv-pm', undefined, NOW);

    const line = result.text.split('\n').find(text => text.startsWith('i1'))!;
    expect(line).toContain(`${'q'.repeat(79)}…`);
    expect(line).not.toContain('q'.repeat(80));
    expect(line).toContain(`${'a'.repeat(119)}…`);
    expect(line).not.toContain('a'.repeat(120));
  });

  it('without a cursor lists what is unfinished and what finished in the last 24 hours', () => {
    const delivered = { state: 'delivered' as const, attempts: 1, lastAttemptAt: 0, deliveredAt: 0 };
    const result = summarizeChildInbox([
      entry('open-old', NOW - 100 * HOUR),
      entry('done-recent', NOW - 2 * HOUR, { status: 'answered', delivery: delivered, answer: { optionId: 'a', answeredAt: 0 } }),
      entry('done-old', NOW - 48 * HOUR, { status: 'answered', delivery: delivered, answer: { optionId: 'a', answeredAt: 0 } }),
    ], 'conv-pm', undefined, NOW);

    expect(result.text).toContain('open-old');
    expect(result.text).toContain('done-recent');
    expect(result.text).not.toContain('done-old');
  });

  it('with a cursor returns only what changed after it, and the newest change as the next cursor', () => {
    const entries = [entry('before', NOW - 3000), entry('after', NOW - 1000)];

    const result = summarizeChildInbox(entries, 'conv-pm', NOW - 2000, NOW);

    expect(result.text).toContain('after');
    expect(result.text).not.toContain('before');
    expect(result.cursor).toBe(`${NOW - 1000};after`);
  });

  it('answers in one line when nothing changed since the cursor', () => {
    const result = summarizeChildInbox([entry('i1', NOW - 3000)], 'conv-pm', NOW - 1000, NOW);

    expect(result).toEqual({ text: `No change since ${NOW - 1000}.`, cursor: `${NOW - 1000};` });
  });

  describe('changes in the cursor\'s own millisecond (T-090)', () => {
    const AT = NOW - 1000;
    const said = (text: string, at: number): InboxClarification => ({ by: 'thread', text, at });

    it('shows an item changed again in the millisecond of the cursor, and only that one', () => {
      const before = [{ ...entry('i1', AT), revision: 1 }, { ...entry('i2', AT), revision: 1 }];
      const first = summarizeChildInbox(before, 'conv-pm', AT - 1, NOW);
      expect(first.cursor).toBe(`${AT};i1@1,i2@1`);

      const after = [
        { ...entry('i1', AT, { clarifications: [said('B skips the retry.', AT)] }), revision: 2 },
        { ...entry('i2', AT), revision: 1 },
      ];
      const second = summarizeChildInbox(after, 'conv-pm', first.cursor, NOW);

      expect(second.text).toContain('B skips the retry.');
      expect(second.text).not.toMatch(/^i2 /m);
      expect(second.cursor).toMatch(new RegExp(`^${AT};i1@2,i2@1;i1=1@[0-9a-f]{12}$`));
      expect(summarizeChildInbox(after, 'conv-pm', second.cursor, NOW).text).toBe(`No change since ${AT}.`);
    });

    it('shows an item first written in the millisecond of the cursor', () => {
      const first = summarizeChildInbox([{ ...entry('i1', AT), revision: 1 }], 'conv-pm', AT - 1, NOW);

      const second = summarizeChildInbox(
        [{ ...entry('i1', AT), revision: 1 }, { ...entry('i2', AT), revision: 1 }],
        'conv-pm',
        first.cursor,
        NOW,
      );

      expect(second.text).toMatch(/^i2 /m);
      expect(second.text).not.toMatch(/^i1 /m);
    });

    it('reads an older build\'s bare number, showing that millisecond again rather than losing it', () => {
      const entries = [{ ...entry('i1', AT), revision: 1 }, { ...entry('i0', AT - 5), revision: 1 }];

      for (const since of [AT, String(AT)]) {
        const result = summarizeChildInbox(entries, 'conv-pm', since, NOW);
        expect(result.text).toMatch(/^i1 /m);
        expect(result.text).not.toMatch(/^i0 /m);
        expect(result.cursor).toBe(`${AT};i1@1`);
      }
    });

    it('treats a cursor it cannot read as none', () => {
      const result = summarizeChildInbox([{ ...entry('i1', AT), revision: 1 }], 'conv-pm', 'not a cursor', NOW);

      expect(result.text).toMatch(/^i1 /m);
    });
  });

  describe('talk already shown is not shown again (T-094)', () => {
    const T = NOW - 1000;
    const said = (text: string, at: number): InboxClarification => ({ by: 'thread', text, at });
    const talkOf = (text: string): string[] => text.split('\n').filter(line => line.startsWith('  '));
    const A = said('A was explained.', T);
    const B = said('B was explained.', T + 1);

    /** A cursor from before `t` shows A and moves to `t`. */
    function shownA(): string {
      const first = summarizeChildInbox([{ ...entry('i1', T, { clarifications: [A] }), revision: 1 }], 'conv-pm', T - 10, NOW);
      expect(talkOf(first.text)).toEqual([expect.stringContaining('A was explained.')]);
      return first.cursor;
    }

    it('shows only the new talk B when it is added after the cursor', () => {
      const cursor = shownA();
      const later = [{ ...entry('i1', T + 1, { clarifications: [A, B] }), revision: 2 }];

      const second = summarizeChildInbox(later, 'conv-pm', cursor, NOW);

      expect(talkOf(second.text)).toEqual([expect.stringContaining('B was explained.')]);
      expect(summarizeChildInbox(later, 'conv-pm', second.cursor, NOW).text).toBe(`No change since ${T + 1}.`);
    });

    it('shows no talk when only the status changed after the cursor', () => {
      const cursor = shownA();
      const later = [{
        ...entry('i1', T + 1, { clarifications: [A], status: 'answered', answer: { optionId: 'a', answeredAt: T + 1 } }),
        revision: 2,
      }];

      const second = summarizeChildInbox(later, 'conv-pm', cursor, NOW);

      expect(second.text).toMatch(/^i1 .* answered /m);
      expect(talkOf(second.text)).toEqual([]);
    });

    it('shows only the new talk said in the same millisecond as the talk already shown', () => {
      const cursor = shownA();
      const again = said('More in the same millisecond.', T);
      const later = [{ ...entry('i1', T, { clarifications: [A, again] }), revision: 2 }];

      const second = summarizeChildInbox(later, 'conv-pm', cursor, NOW);

      expect(talkOf(second.text)).toEqual([expect.stringContaining('More in the same millisecond.')]);
    });

    it('still shows talk of an item shown on an earlier page once it changes later', () => {
      // i1 is shown on the first call; a later page carries it again with new talk.
      const cursor = shownA();
      const others = Array.from({ length: 3 }, (_, index) => ({ ...entry(`o${index}`, T + 1 + index), revision: 1 }));
      const later = [...others, { ...entry('i1', T + 10, { clarifications: [A, B] }), revision: 2 }];

      const second = summarizeChildInbox(later, 'conv-pm', cursor, NOW);

      expect(talkOf(second.text)).toEqual([expect.stringContaining('B was explained.')]);
    });

    // T-102: talk without a count is shown in full again, so the count is no
    // longer dropped once the cursor has moved past the talk (it was, to keep
    // the cursor short). An item changed later then repeats none of it.
    it('keeps the count after the cursor has moved past the talk, so a later change repeats nothing (T-102)', () => {
      const cursor = shownA();
      const later = [
        { ...entry('i1', T, { clarifications: [A] }), revision: 1 },
        { ...entry('i2', T + 50), revision: 1 },
      ];

      const second = summarizeChildInbox(later, 'conv-pm', cursor, NOW);

      expect(second.cursor).toMatch(new RegExp(`^${T + 50};i2@1;i1=1@[0-9a-f]{12}$`));
      const answered = [{
        ...entry('i1', T + 60, { clarifications: [A], status: 'answered', answer: { optionId: 'a', answeredAt: T + 60 } }),
        revision: 2,
      }];
      const third = summarizeChildInbox(answered, 'conv-pm', second.cursor, NOW);
      expect(third.text).toMatch(/^i1 .* answered /m);
      expect(talkOf(third.text)).toEqual([]);
    });
  });

  // T-104: a finished item (delivered, skipped, withdrawn, orphaned) does not
  // change again, so its count is dropped once the cursor has passed it. The
  // cursor then grows only with the children still in progress that have talk.
  describe('the cursor drops the counts of finished items (T-104)', () => {
    const T = NOW - 100_000;
    const said = (by: 'person' | 'thread', text: string, at: number): InboxClarification => ({ by, text, at });
    const talkOf = (text: string): string[] => text.split('\n').filter(line => line.startsWith('  '));
    const talkPart = (cursor: string): string[] => (cursor.split(';')[2] ?? '').split(',').filter(part => part.length > 0);
    const delivered = (at: number): Partial<InboxItem> => ({
      status: 'answered',
      answer: { optionId: 'a', answeredAt: at },
      delivery: { state: 'delivered', attempts: 1, lastAttemptAt: at, deliveredAt: at },
    });

    /** Calls until "No change", returning every reply's text and the last cursor. */
    function drain(entries: readonly InboxEntry[], since: string | number): { texts: string[]; cursor: string } {
      const texts: string[] = [];
      let cursor = since;
      for (let call = 0; call < 20; call += 1) {
        const result = summarizeChildInbox(entries, 'conv-pm', cursor, NOW);
        cursor = result.cursor;
        if (result.text.startsWith('No change')) return { texts, cursor };
        texts.push(result.text);
      }
      throw new Error('did not settle');
    }

    it('keeps counts only for the children still in progress that have talk', () => {
      // 100 children, 30 with talk; 25 of those are delivered, 5 still open.
      const entries: InboxEntry[] = Array.from({ length: 100 }, (_, index) => {
        const id = `c${String(index).padStart(3, '0')}`;
        const at = T + index;
        if (index >= 30) return { ...entry(id, at), revision: 1 };
        const talk = [said('person', `why ${id}`, at), said('thread', `because ${id}`, at)];
        return { ...entry(id, at, { clarifications: talk, ...(index < 25 ? delivered(at) : {}) }), revision: 2 };
      });

      const { texts, cursor } = drain(entries, T - 1);

      expect(texts.join('\n')).toContain('because c000');
      expect(talkPart(cursor).map(part => part.split('=')[0])).toEqual(['c025', 'c026', 'c027', 'c028', 'c029']);
    });

    it('shows each piece of talk once through ask back → explain → answer → deliver, then nothing', () => {
      const ask = said('person', 'Which one?', T + 1);
      const explain = said('thread', 'The first.', T + 2);
      const steps: InboxEntry[] = [
        { ...entry('i1', T), revision: 1 },
        { ...entry('i1', T + 1, { clarifications: [ask] }), revision: 2 },
        { ...entry('i1', T + 2, { clarifications: [ask, explain] }), revision: 3 },
        {
          ...entry('i1', T + 3, {
            clarifications: [ask, explain],
            status: 'answered',
            answer: { optionId: 'a', answeredAt: T + 3 },
            delivery: { state: 'pending', attempts: 0, lastAttemptAt: 0, deliveredAt: 0 },
          }),
          revision: 4,
        },
        { ...entry('i1', T + 4, { clarifications: [ask, explain], ...delivered(T + 4) }), revision: 5 },
      ];

      let cursor: string | number = T - 1;
      const talk: string[] = [];
      for (const step of steps) {
        const { texts, cursor: next } = drain([step, { ...entry('o1', T - 50), revision: 1 }], cursor);
        talk.push(...texts.flatMap(talkOf));
        cursor = next;
      }

      expect(talk).toEqual([expect.stringContaining('Which one?'), expect.stringContaining('The first.')]);
      expect(talkPart(String(cursor))).toEqual([]);
      const last = steps[steps.length - 1];
      expect(summarizeChildInbox([last], 'conv-pm', cursor, NOW).text).toBe(`No change since ${T + 4}.`);
    });

    it.each([
      ['skipped', { status: 'answered', answer: { optionId: 'a', answeredAt: T + 5 }, delivery: { state: 'skipped', attempts: 0, lastAttemptAt: 0, deliveredAt: 0 } }],
      ['withdrawn', { status: 'withdrawn' }],
      ['orphaned', { status: 'orphaned' }],
    ] as const)('drops the count once a %s item is shown, repeating none of its talk', (_name, finish) => {
      const ask = said('person', 'Which one?', T + 1);
      const open = [{ ...entry('i1', T + 1, { clarifications: [ask] }), revision: 1 }];
      const first = drain(open, T);
      expect(talkPart(first.cursor)).toHaveLength(1);

      const done = [{ ...entry('i1', T + 5, { clarifications: [ask], ...(finish as Partial<InboxItem>) }), revision: 2 }];
      const second = drain(done, first.cursor);

      expect(second.texts).toHaveLength(1);
      expect(talkOf(second.texts[0])).toEqual([]);
      expect(talkPart(second.cursor)).toEqual([]);
    });

    it('keeps the count of a finished item the page cut leaves for the next page, so it repeats nothing', () => {
      const ask = said('person', 'Which one?', T);
      const first = drain([{ ...entry('i1', T, { clarifications: [ask] }), revision: 1 }], T - 1);

      const others = Array.from({ length: 40 }, (_, index) => ({ ...entry(`o${String(index).padStart(2, '0')}`, T + 1 + index), revision: 1 }));
      const later = [...others, { ...entry('i1', T + 100, { clarifications: [ask], ...delivered(T + 100) }), revision: 2 }];
      const page1 = summarizeChildInbox(later, 'conv-pm', first.cursor, NOW);
      expect(page1.text).toMatch(/more; call again/);
      expect(talkPart(page1.cursor)).toHaveLength(1);
      const rest = drain(later, page1.cursor);

      expect([page1.text, ...rest.texts].join('\n')).toMatch(/^i1 .* delivery delivered$/m);
      expect([page1.text, ...rest.texts].flatMap(talkOf)).toEqual([]);
      expect(talkPart(rest.cursor)).toEqual([]);
    });

    it('shows all the talk again when a dropped item changes later: repeated, never lost', () => {
      const ask = said('person', 'Which one?', T);
      const done = { ...entry('i1', T, { clarifications: [ask], ...delivered(T) }), revision: 1 };
      const first = drain([done], T - 1);
      expect(talkPart(first.cursor)).toEqual([]);

      const replaced = [{ ...entry('i1', T + 10, { clarifications: [ask, said('thread', 'From the other copy.', T + 9)], ...delivered(T) }), revision: 2 }];
      const second = drain(replaced, first.cursor);

      expect(second.texts.flatMap(talkOf)).toEqual([expect.stringContaining('Which one?'), expect.stringContaining('From the other copy.')]);
    });
  });

  describe('talk replaced by another device\'s copy of the item (T-098)', () => {
    const T = NOW - 1000;
    const thread = (text: string, at: number): InboxClarification => ({ by: 'thread', text, at });
    const person = (text: string, at: number): InboxClarification => ({ by: 'person', text, at });
    const talkOf = (text: string): string[] => text.split('\n').filter(line => line.startsWith('  '));
    const A = thread('A was explained.', T);

    function shownA(): string {
      const first = summarizeChildInbox([{ ...entry('i1', T, { clarifications: [A] }), revision: 1 }], 'conv-pm', T - 10, NOW);
      expect(first.cursor).toMatch(new RegExp(`^${T};i1@1;i1=1@[0-9a-f]{12}$`));
      return first.cursor;
    }

    it('shows B when the talk [A] is replaced by [B] (same length)', () => {
      const cursor = shownA();
      const B = person('B was asked back.', T + 5);
      const replaced = [{ ...entry('i1', T + 5, { clarifications: [B] }), revision: 2 }];

      const second = summarizeChildInbox(replaced, 'conv-pm', cursor, NOW);

      expect(talkOf(second.text)).toEqual([expect.stringContaining('B was asked back.')]);
    });

    it('shows B and C when the talk [A] is replaced by [B, C] (longer)', () => {
      const cursor = shownA();
      const B = person('B was asked back.', T + 5);
      const C = thread('C was explained.', T + 5);
      const replaced = [{ ...entry('i1', T + 5, { clarifications: [B, C] }), revision: 3 }];

      const second = summarizeChildInbox(replaced, 'conv-pm', cursor, NOW);

      expect(talkOf(second.text)).toEqual([
        expect.stringContaining('B was asked back.'),
        expect.stringContaining('C was explained.'),
      ]);
    });

    it('tells talk apart by who said it, even in the same millisecond', () => {
      const cursor = shownA();
      const B = person('B was asked back.', T);
      const replaced = [{ ...entry('i1', T + 5, { clarifications: [B] }), revision: 2 }];

      const second = summarizeChildInbox(replaced, 'conv-pm', cursor, NOW);

      expect(talkOf(second.text)).toEqual([expect.stringContaining('B was asked back.')]);
    });

    it('shows X when an earlier talk is replaced and the last talk shown stays the same ([A, B] → [X, B], T-101)', () => {
      const B = person('B was asked back.', T + 1);
      const first = summarizeChildInbox([{ ...entry('i1', T + 1, { clarifications: [A, B] }), revision: 1 }], 'conv-pm', T - 10, NOW);
      expect(talkOf(first.text)).toHaveLength(2);
      // Talk is appended in time order, so X sits between the cursor (T + 1) and B.
      const X = thread('X was explained instead.', T + 1);
      const replaced = [{ ...entry('i1', T + 5, { clarifications: [X, B] }), revision: 2 }];

      const second = summarizeChildInbox(replaced, 'conv-pm', first.cursor, NOW);

      expect(talkOf(second.text)).toEqual(expect.arrayContaining([expect.stringContaining('X was explained instead.')]));
      expect(first.cursor).toContain(';i1=2@');
    });

    it('shows X even when it is timed before the cursor, once the mark no longer matches ([A, B] → [X, B], T-102)', () => {
      const B = person('B was asked back.', T + 1);
      const first = summarizeChildInbox([{ ...entry('i1', T + 1, { clarifications: [A, B] }), revision: 1 }], 'conv-pm', T - 10, NOW);
      expect(first.cursor).toContain(';i1=2@');
      // Another device's copy: X was said before the cursor (T + 1), so time alone would miss it.
      const X = thread('X was explained instead, earlier.', T - 5);
      const replaced = [{ ...entry('i1', T + 5, { clarifications: [X, B] }), revision: 2 }];

      const second = summarizeChildInbox(replaced, 'conv-pm', first.cursor, NOW);

      expect(talkOf(second.text)).toEqual([
        expect.stringContaining('X was explained instead, earlier.'),
        expect.stringContaining('B was asked back.'),
      ]);
    });

    it('shows the new text when the last talk shown is replaced by another said at the same millisecond by the same side (T-101)', () => {
      const cursor = shownA();
      const other = thread('Another explanation at the same millisecond.', T);
      const replaced = [{ ...entry('i1', T + 5, { clarifications: [other] }), revision: 2 }];

      const second = summarizeChildInbox(replaced, 'conv-pm', cursor, NOW);

      expect(talkOf(second.text)).toEqual([expect.stringContaining('Another explanation at the same millisecond.')]);
    });

    it('shows all the talk when the count has the mark of T-098 (`<at><p|t>`), repeating rather than losing', () => {
      const later = [{ ...entry('i1', T + 1, { clarifications: [A, thread('B was explained.', T + 1)] }), revision: 2 }];

      const second = summarizeChildInbox(later, 'conv-pm', `${T};i1@1;i1=1@${T}t`, NOW);

      expect(talkOf(second.text)).toEqual([
        expect.stringContaining('A was explained.'),
        expect.stringContaining('B was explained.'),
      ]);
      expect(second.cursor).toMatch(new RegExp(`^${T + 1};i1@2;i1=2@[0-9a-f]{12}$`));
    });

    it('shows all the talk when the count has no mark (the form before T-098), repeating rather than losing', () => {
      const later = [{ ...entry('i1', T + 1, { clarifications: [A, thread('B was explained.', T + 1)] }), revision: 2 }];

      const second = summarizeChildInbox(later, 'conv-pm', `${T};i1@1;i1=1`, NOW);

      expect(talkOf(second.text)).toEqual([
        expect.stringContaining('A was explained.'),
        expect.stringContaining('B was explained.'),
      ]);
    });

    it('shows all the talk when the count is longer than the talk (T-102)', () => {
      const shorter = [{ ...entry('i1', T + 1, { clarifications: [A] }), revision: 2 }];

      const second = summarizeChildInbox(shorter, 'conv-pm', `${T};i1@1;i1=3@0123456789ab`, NOW);

      expect(talkOf(second.text)).toEqual([expect.stringContaining('A was explained.')]);
    });

    it('keeps to 4 lines and "(N earlier)" when all the talk is shown again (T-102)', () => {
      const many = Array.from({ length: 20 }, (_, index) => thread(`said ${index}`, T - 100 + index));
      const replaced = [{ ...entry('i1', T + 5, { clarifications: many }), revision: 2 }];

      const second = summarizeChildInbox(replaced, 'conv-pm', `${T};i1@1;i1=2@0123456789ab`, NOW);

      const lines = talkOf(second.text);
      expect(lines[0]).toBe('  (16 earlier)');
      expect(lines.slice(1).map(line => line.split(': ')[1])).toEqual(['said 16', 'said 17', 'said 18', 'said 19']);
    });
  });

  it('stops at 30 lines and gives a cursor that continues where it stopped', () => {
    const entries = Array.from({ length: 45 }, (_, index) => entry(`i${String(index).padStart(2, '0')}`, NOW - 100_000 + index));

    const first = summarizeChildInbox(entries, 'conv-pm', 0, NOW);
    const firstLines = first.text.split('\n').filter(line => /^i\d\d /.test(line));
    expect(firstLines).toHaveLength(30);
    expect(first.text).toMatch(/15 more; call again with cursor/);

    const second = summarizeChildInbox(entries, 'conv-pm', first.cursor, NOW);
    const secondLines = second.text.split('\n').filter(line => /^i\d\d /.test(line));
    expect(secondLines).toHaveLength(15);
    expect(new Set([...firstLines, ...secondLines].map(line => line.slice(0, 3))).size).toBe(45);
  });

  it('does not lose items that changed in the same millisecond at the cut', () => {
    const entries = [
      ...Array.from({ length: 29 }, (_, index) => entry(`a${String(index).padStart(2, '0')}`, NOW - 1000 + index)),
      entry('b01', NOW - 500),
      entry('b02', NOW - 500),
    ];

    const first = summarizeChildInbox(entries, 'conv-pm', 0, NOW);
    const second = summarizeChildInbox(entries, 'conv-pm', first.cursor, NOW);

    const seen = `${first.text}\n${second.text}`;
    expect(seen).toContain('b01');
    expect(seen).toContain('b02');
  });

  describe('questions asked back and explanations (§6.7, T-078)', () => {
    const talk = [
      { by: 'person' as const, text: 'What does B mean?', at: NOW - 3000 },
      { by: 'thread' as const, text: 'B skips the retry.\nIt fails at once.', at: NOW - 1000 },
    ];

    it('lists the talk under the item: who, when, and the text on one line', () => {
      const result = summarizeChildInbox([entry('i1', NOW - 1000, { clarifications: talk })], 'conv-pm', undefined, NOW);
      const lines = result.text.split('\n');
      const at = lines.findIndex(line => line.startsWith('i1 '));
      expect(lines.slice(at + 1)).toEqual([
        `  person asked ${new Date(NOW - 3000).toISOString().slice(0, 16)}Z: What does B mean?`,
        `  thread explained ${new Date(NOW - 1000).toISOString().slice(0, 16)}Z: B skips the retry. It fails at once.`,
      ]);
    });

    // T-102: a cursor without a count for the item cannot tell what of its
    // talk was shown, so all of it is shown (it used to be picked by time,
    // which misses talk replaced with one timed before the cursor).
    it('with a cursor that counts none of the item\'s talk, gives all of it', () => {
      const result = summarizeChildInbox(
        [entry('i1', NOW - 1000, { clarifications: talk })],
        'conv-pm',
        NOW - 2000,
        NOW,
      );
      const talkLines = result.text.split('\n').filter(line => line.startsWith('  '));
      expect(talkLines).toEqual([expect.stringContaining('person asked'), expect.stringContaining('thread explained')]);
    });

    it('shortens a long text to 120 characters', () => {
      const long = [{ by: 'thread' as const, text: 'x'.repeat(500), at: NOW - 1000 }];
      const result = summarizeChildInbox([entry('i1', NOW - 1000, { clarifications: long })], 'conv-pm', undefined, NOW);
      const said = result.text.split('\n').find(line => line.startsWith('  thread'))!;
      expect(said.split(': ')[1]).toHaveLength(120);
      expect(said.endsWith('…')).toBe(true);
    });

    it('without a cursor keeps only the last 4, and says how many came before', () => {
      const many = Array.from({ length: 6 }, (_, index): InboxClarification => ({
        by: index % 2 === 0 ? 'person' : 'thread',
        text: `said ${index}`,
        at: NOW - 10_000 + index,
      }));
      const result = summarizeChildInbox([entry('i1', NOW - 1000, { clarifications: many })], 'conv-pm', undefined, NOW);
      const talkLines = result.text.split('\n').filter(line => line.startsWith('  '));
      expect(talkLines[0]).toBe('  (2 earlier)');
      expect(talkLines.slice(1).map(line => line.split(': ')[1])).toEqual(['said 2', 'said 3', 'said 4', 'said 5']);
    });

    it('adds no line for an item with no talk', () => {
      const result = summarizeChildInbox([entry('i1', NOW - 1000)], 'conv-pm', undefined, NOW);
      expect(result.text.split('\n').filter(line => line.startsWith('  '))).toEqual([]);
    });

    it('shortens full-width text by characters, each one counted once (T-083)', () => {
      const long = [{ by: 'thread' as const, text: 'あ'.repeat(300), at: NOW - 1000 }];
      const result = summarizeChildInbox([entry('i1', NOW - 1000, { clarifications: long })], 'conv-pm', undefined, NOW);
      const said = result.text.split('\n').find(line => line.startsWith('  thread'))!.split(': ')[1];
      expect(said).toBe(`${'あ'.repeat(119)}…`);
    });

    it('does not mix in the talk of another parent\'s children (T-083)', () => {
      const result = summarizeChildInbox([
        entry('mine', NOW - 1000, { clarifications: [{ by: 'thread', text: 'for my PM', at: NOW - 1000 }] }),
        entry('theirs', NOW - 1000, { clarifications: [{ by: 'thread', text: 'for another PM', at: NOW - 1000 }] }, 'conv-other-pm'),
      ], 'conv-pm', undefined, NOW);
      expect(result.text).toContain('for my PM');
      expect(result.text).not.toContain('for another PM');
      expect(result.text).not.toContain('theirs');
    });

    it('keeps the talk of an item the cut leaves for the next page (T-083)', () => {
      // i40 was explained before the first page's cursor, then changed again,
      // so it sorts onto the second page: one of the pages must carry the talk.
      const entries = Array.from({ length: 40 }, (_, index) => entry(`i${String(index).padStart(2, '0')}`, NOW - 100_000 + index));
      entries.push(entry('i40', NOW - 50_000, {
        clarifications: [{ by: 'thread', text: 'said before the cut', at: NOW - 100_000 + 5 }],
      }));

      const first = summarizeChildInbox(entries, 'conv-pm', NOW - 200_000, NOW);
      const second = summarizeChildInbox(entries, 'conv-pm', first.cursor, NOW);
      const both = `${first.text}\n${second.text}`;

      expect(both).toContain('said before the cut');
      const shown = both.split('\n').filter(line => /^i\d\d /.test(line)).map(line => line.slice(0, 3));
      expect(new Set(shown).size).toBe(41);
    });

    it('keeps the talk on a cut page when there is no cursor yet (T-083)', () => {
      const entries = Array.from({ length: 40 }, (_, index) => entry(`i${String(index).padStart(2, '0')}`, NOW - 100_000 + index));
      entries.push(entry('i40', NOW - 50_000, {
        clarifications: [{ by: 'thread', text: 'said long ago', at: NOW - 3 * HOUR }],
      }));

      const first = summarizeChildInbox(entries, 'conv-pm', undefined, NOW);
      const second = summarizeChildInbox(entries, 'conv-pm', first.cursor, NOW);

      expect(`${first.text}\n${second.text}`).toContain('said long ago');
    });
  });
});
