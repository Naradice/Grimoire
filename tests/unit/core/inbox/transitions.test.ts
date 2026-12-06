import {
  answerInboxItem,
  isInboxItemExpired,
  orphanInboxItem,
  withdrawInboxItem,
} from '@/core/inbox/transitions';
import type { InboxItem } from '@/core/inbox/types';

const DAY = 24 * 60 * 60 * 1000;
const T0 = Date.UTC(2026, 11, 7);

function decision(): InboxItem {
  return {
    id: 'item-1',
    kind: 'decision',
    status: 'open',
    title: 'Retry policy',
    question: 'Which retry policy?',
    options: [{ id: 'a', label: 'Retry 3x' }, { id: 'b', label: 'Never' }],
    allowFreeform: true,
    createdAt: T0,
    origin: { conversationId: 'conv-1', providerId: 'claude', threadTitle: 'Dev' },
  };
}

describe('inbox item transitions', () => {
  it('a thread withdraws an open item, and nothing is delivered for it', () => {
    const result = withdrawInboxItem(decision(), 'thread', T0 + 5);

    expect(result).toEqual({
      ok: true,
      item: expect.objectContaining({ status: 'withdrawn', withdrawn: { at: T0 + 5, by: 'thread' } }),
    });
    if (result.ok) expect(result.item.delivery).toBeUndefined();
  });

  it('a person dismissing an item leaves a dismissal waiting to be delivered', () => {
    const result = withdrawInboxItem(decision(), 'person', T0 + 5);

    expect(result).toMatchObject({
      ok: true,
      item: { status: 'withdrawn', withdrawn: { by: 'person' }, delivery: { state: 'pending', attempts: 0 } },
    });
  });

  it('refuses to withdraw an item that is no longer open', () => {
    const answered = answerInboxItem(decision(), { optionId: 'a' }, T0 + 1);
    if (!answered.ok) throw new Error('expected ok');

    expect(withdrawInboxItem(answered.item, 'thread', T0 + 2)).toMatchObject({ ok: false, reason: 'not-open' });
  });

  it('answers with an option or text, and the answer waits for delivery', () => {
    expect(answerInboxItem(decision(), { optionId: 'b', text: 'and log it' }, T0 + 1)).toMatchObject({
      ok: true,
      item: {
        status: 'answered',
        answer: { optionId: 'b', text: 'and log it', answeredAt: T0 + 1 },
        delivery: { state: 'pending', attempts: 0 },
      },
    });
    expect(answerInboxItem(decision(), { optionId: 'z' }, T0)).toMatchObject({ ok: false, reason: 'invalid' });
    expect(answerInboxItem(decision(), {}, T0)).toMatchObject({ ok: false, reason: 'invalid' });
    expect(answerInboxItem({ ...decision(), allowFreeform: false }, { text: 'free' }, T0))
      .toMatchObject({ ok: false, reason: 'invalid' });
  });

  it('marks an open item orphaned and leaves a terminal one alone', () => {
    expect(orphanInboxItem(decision())).toMatchObject({ status: 'orphaned' });
    const withdrawn = withdrawInboxItem(decision(), 'thread', T0);
    if (!withdrawn.ok) throw new Error('expected ok');
    expect(orphanInboxItem(withdrawn.item)).toBe(withdrawn.item);
  });
});

describe('retention', () => {
  it('keeps an open item for ever', () => {
    expect(isInboxItemExpired(decision(), T0, T0 + 400 * DAY)).toBe(false);
  });

  it('removes a delivered or skipped item 30 days after it ended', () => {
    const answered = answerInboxItem(decision(), { optionId: 'a' }, T0);
    if (!answered.ok) throw new Error('expected ok');
    const delivered = { ...answered.item, delivery: { ...answered.item.delivery!, state: 'delivered' as const } };
    const skipped = { ...answered.item, delivery: { ...answered.item.delivery!, state: 'skipped' as const } };

    expect(isInboxItemExpired(delivered, T0, T0 + 30 * DAY - 1)).toBe(false);
    expect(isInboxItemExpired(delivered, T0, T0 + 30 * DAY)).toBe(true);
    expect(isInboxItemExpired(skipped, T0, T0 + 31 * DAY)).toBe(true);
  });

  it('never removes an answer that has not reached the thread, or a failed delivery', () => {
    const answered = answerInboxItem(decision(), { optionId: 'a' }, T0);
    if (!answered.ok) throw new Error('expected ok');
    const failed = { ...answered.item, delivery: { ...answered.item.delivery!, state: 'failed' as const } };

    expect(isInboxItemExpired(answered.item, T0, T0 + 400 * DAY)).toBe(false);
    expect(isInboxItemExpired(failed, T0, T0 + 400 * DAY)).toBe(false);
  });

  it('removes an item the thread withdrew 30 days later', () => {
    const withdrawn = withdrawInboxItem(decision(), 'thread', T0);
    if (!withdrawn.ok) throw new Error('expected ok');

    expect(isInboxItemExpired(withdrawn.item, T0, T0 + 30 * DAY)).toBe(true);
  });
});
