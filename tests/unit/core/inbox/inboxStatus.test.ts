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
    expect(result.cursor).toBe(NOW - 1000);
  });

  it('answers in one line when nothing changed since the cursor', () => {
    const result = summarizeChildInbox([entry('i1', NOW - 3000)], 'conv-pm', NOW - 1000, NOW);

    expect(result).toEqual({ text: `No change since ${NOW - 1000}.`, cursor: NOW - 1000 });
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

    it('with a cursor gives only what was said after it', () => {
      const result = summarizeChildInbox(
        [entry('i1', NOW - 1000, { clarifications: talk })],
        'conv-pm',
        NOW - 2000,
        NOW,
      );
      const talkLines = result.text.split('\n').filter(line => line.startsWith('  '));
      expect(talkLines).toEqual([expect.stringContaining('thread explained')]);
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
  });
});
