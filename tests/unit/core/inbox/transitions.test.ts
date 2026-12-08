import {
  addInboxClarification,
  answerInboxItem,
  beginInboxDelivery,
  failInboxDelivery,
  finishInboxDelivery,
  inboxItemAwaitsDelivery,
  isInboxItemExpired,
  orphanInboxItem,
  skipInboxDelivery,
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
    expect(result.ok && result.item.delivery).toBeUndefined();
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

describe('delivery (§3.3, §6.3)', () => {
  function answered(): InboxItem {
    const result = answerInboxItem(decision(), { optionId: 'a' }, T0);
    if (!result.ok) throw new Error('expected ok');
    return result.item;
  }

  it('an answer or a dismissal awaits delivery; an open or withdrawn item does not', () => {
    const dismissed = withdrawInboxItem(decision(), 'person', T0);
    const withdrawn = withdrawInboxItem(decision(), 'thread', T0);
    if (!dismissed.ok || !withdrawn.ok) throw new Error('expected ok');

    expect(inboxItemAwaitsDelivery(answered())).toBe(true);
    expect(inboxItemAwaitsDelivery(dismissed.item)).toBe(true);
    expect(inboxItemAwaitsDelivery(decision())).toBe(false);
    expect(inboxItemAwaitsDelivery(withdrawn.item)).toBe(false);
  });

  it('records the attempt before the send: delivering, one more attempt, no old error', () => {
    const failed = { ...answered(), delivery: { state: 'failed' as const, attempts: 1, lastAttemptAt: T0, lastError: 'x', deliveredAt: 0 } };

    const result = beginInboxDelivery(failed, T0 + 9);

    expect(result).toMatchObject({ ok: true, item: { delivery: { state: 'delivering', attempts: 2, lastAttemptAt: T0 + 9 } } });
    expect(result.ok && result.item.delivery?.lastError).toBeUndefined();
  });

  it('will not begin a delivery that is already under way or finished', () => {
    const delivering = beginInboxDelivery(answered(), T0);
    if (!delivering.ok) throw new Error('expected ok');
    const delivered = finishInboxDelivery(delivering.item, T0 + 1);
    if (!delivered.ok) throw new Error('expected ok');

    expect(beginInboxDelivery(delivering.item, T0 + 2)).toMatchObject({ ok: false, reason: 'not-open' });
    expect(beginInboxDelivery(delivered.item, T0 + 2)).toMatchObject({ ok: false, reason: 'not-open' });
    expect(beginInboxDelivery(decision(), T0 + 2)).toMatchObject({ ok: false, reason: 'not-open' });
  });

  it('marks delivered with the time, and a failure with its reason', () => {
    const delivering = beginInboxDelivery(answered(), T0);
    if (!delivering.ok) throw new Error('expected ok');

    expect(finishInboxDelivery(delivering.item, T0 + 5)).toMatchObject({
      ok: true,
      item: { delivery: { state: 'delivered', deliveredAt: T0 + 5, attempts: 1 } },
    });
    expect(failInboxDelivery(delivering.item, 'closed')).toMatchObject({
      ok: true,
      item: { delivery: { state: 'failed', lastError: 'closed', attempts: 1 } },
    });
  });

  it('a found marker settles a pending delivery too, and a failure never overwrites a delivery', () => {
    const delivered = finishInboxDelivery(answered(), T0 + 5);
    if (!delivered.ok) throw new Error('expected ok');

    expect(delivered.item.delivery?.state).toBe('delivered');
    expect(failInboxDelivery(delivered.item, 'closed')).toMatchObject({ ok: false, reason: 'not-open' });
    expect(finishInboxDelivery(delivered.item, T0 + 9)).toMatchObject({ ok: true, item: delivered.item });
  });

  it('skips a delivery whose conversation is gone, keeping the answer', () => {
    const result = skipInboxDelivery(answered());

    expect(result).toMatchObject({ ok: true, item: { status: 'answered', answer: { optionId: 'a' }, delivery: { state: 'skipped' } } });
    expect(skipInboxDelivery(decision())).toMatchObject({ ok: false, reason: 'not-open' });
  });

  it('orphaning skips an answer that had not reached the thread, and leaves a delivered one alone', () => {
    const delivered = finishInboxDelivery(answered(), T0 + 5);
    if (!delivered.ok) throw new Error('expected ok');

    expect(orphanInboxItem(answered())).toMatchObject({ status: 'answered', delivery: { state: 'skipped' } });
    expect(orphanInboxItem(delivered.item)).toBe(delivered.item);
  });

  describe('clarifications (B2, §6.7)', () => {
    it('the person\'s question and the thread\'s answer are added, and the item stays open', () => {
      const asked = addInboxClarification(decision(), 'person', '  What does "Never" mean?  ', T0 + 1);
      expect(asked.ok).toBe(true);
      if (!asked.ok) return;
      expect(asked.item).toMatchObject({
        status: 'open',
        clarifications: [{ by: 'person', text: 'What does "Never" mean?', at: T0 + 1 }],
      });
      expect(asked.item.delivery).toBeUndefined();

      const told = addInboxClarification(asked.item, 'thread', 'No retry at all.', T0 + 2);
      expect(told.ok && told.item).toMatchObject({
        status: 'open',
        clarifications: [
          { by: 'person', text: 'What does "Never" mean?', at: T0 + 1 },
          { by: 'thread', text: 'No retry at all.', at: T0 + 2 },
        ],
      });
    });

    it('refuses on an item that is no longer open, and on empty or too long text', () => {
      const done = answerInboxItem(decision(), { optionId: 'a' }, T0);
      if (!done.ok) throw new Error(done.message);

      expect(addInboxClarification(done.item, 'thread', 'late', T0)).toMatchObject({ ok: false, reason: 'not-open' });
      expect(addInboxClarification(decision(), 'thread', '   ', T0)).toMatchObject({ ok: false, reason: 'invalid' });
      expect(addInboxClarification(decision(), 'thread', 'x'.repeat(2001), T0))
        .toMatchObject({ ok: false, reason: 'invalid' });
    });

    it('stops at 20 entries, so one item cannot grow without end', () => {
      let item = decision();
      for (let index = 0; index < 20; index += 1) {
        const next = addInboxClarification(item, index % 2 ? 'thread' : 'person', `entry ${index}`, T0 + index);
        if (!next.ok) throw new Error(next.message);
        item = next.item;
      }

      expect(addInboxClarification(item, 'person', 'one more', T0)).toMatchObject({ ok: false, reason: 'invalid' });
    });
  });
});
