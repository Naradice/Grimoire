import { decodeInboxItem } from '@/core/inbox/schema';

function payload(delivery: Record<string, unknown>): Record<string, unknown> {
  return {
    id: 'item-1',
    kind: 'decision',
    status: 'answered',
    title: 'Retry policy',
    question: 'Which retry policy?',
    options: [{ id: 'a', label: 'Retry 3x', recommended: true }, { id: 'b', label: 'Never' }],
    allowFreeform: true,
    createdAt: 1,
    origin: { conversationId: 'conv-1', providerId: 'claude', threadTitle: 'Dev' },
    answer: { optionId: 'a', answeredAt: 2 },
    delivery,
  };
}

describe('reading an inbox record with the shared reader', () => {
  it('reads the file shape as it is', () => {
    const delivery = { state: 'failed', attempts: 2, lastAttemptAt: 3, lastError: 'closed', deliveredAt: 0 };

    expect(decodeInboxItem(payload(delivery))).toEqual(payload(delivery));
  });

  it('drops what it does not know and keeps a held answer as held', () => {
    const read = decodeInboxItem({
      ...payload({ state: 'pending', attempts: 0, lastAttemptAt: 0, deliveredAt: 0, held: true }),
      unknownField: 'x',
    });

    expect(read).not.toHaveProperty('unknownField');
    expect(read.delivery).toEqual({ state: 'pending', attempts: 0, lastAttemptAt: 0, deliveredAt: 0, held: true });
  });

  it('refuses, rather than guesses, a record that does not fit: it is listed as unreadable', () => {
    expect(() => decodeInboxItem({ id: 'x' })).toThrow('missing or malformed');
    expect(() => decodeInboxItem(payload({ state: 'failed', attempts: 2.5, lastAttemptAt: 3, deliveredAt: 0 })))
      .toThrow('delivery.attempts');
    expect(() => decodeInboxItem(payload({ state: 'failed', attempts: 1, lastAttemptAt: 8.64e15, deliveredAt: 0 })))
      .toThrow('no date');
  });
});
