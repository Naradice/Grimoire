import { summarizeChildInbox } from '@/core/inbox/inboxStatus';
import type { InboxEntry, InboxItem } from '@/core/inbox/types';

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
});
