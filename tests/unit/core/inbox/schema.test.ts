import { fromCommonRecord, toCommonRecord } from '@/core/inbox/commonRecord';
import { inboxDeliveryErrorCode, inboxDeliveryWaitsForPerson } from '@/core/inbox/delivery';
import { inboxDeliveryIsHeld } from '@/core/inbox/held';
import { decodeInboxItem } from '@/core/inbox/schema';
import {
  beginInboxDelivery,
  failInboxDelivery,
  finishInboxDelivery,
  inboxItemAwaitsDelivery,
  isInboxItemFinished,
  orphanInboxItem,
  skipInboxDelivery,
} from '@/core/inbox/transitions';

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

  it.each(['constructor', 'toString', 'valueOf', 'hasOwnProperty', '__proto__'])(
    'round-trips legacy lastError "%s" through decode, predicates, transitions, and JSON without throwing',
    (lastError) => {
      const raw = JSON.stringify(payload({ state: 'failed', attempts: 1, lastAttemptAt: 3, lastError, deliveredAt: 0 }));

      const decoded = decodeInboxItem(JSON.parse(raw));
      expect(decoded.delivery?.lastError).toBe(lastError);

      // Predicates and error-code lookup treat prototype property names as ordinary unknown strings.
      expect(inboxItemAwaitsDelivery(decoded)).toBe(true);
      expect(inboxDeliveryWaitsForPerson(decoded)).toBe(false);
      expect(inboxDeliveryIsHeld(decoded)).toBe(false);
      expect(isInboxItemFinished(decoded)).toBe(false);
      expect(inboxDeliveryErrorCode(decoded.delivery?.lastError)).toBeNull();

      // State transitions succeed without throwing on prototype-named lastError.
      const begun = beginInboxDelivery(decoded, 10);
      expect(begun).toMatchObject({ ok: true, item: { delivery: { state: 'delivering', attempts: 2, lastAttemptAt: 10 } } });
      expect(finishInboxDelivery(decoded, 10)).toMatchObject({ ok: true, item: { delivery: { state: 'delivered', deliveredAt: 10 } } });
      expect(skipInboxDelivery(decoded)).toMatchObject({ ok: true, item: { delivery: { state: 'skipped' } } });
      expect(orphanInboxItem(decoded)).toMatchObject({ status: 'answered', delivery: { state: 'skipped' } });
      expect(failInboxDelivery(decoded, 'closed')).toMatchObject({ ok: true, item: { delivery: { state: 'failed', lastError: 'closed' } } });

      // Common-record encode → JSON write-back → re-decode preserves the original string verbatim.
      const encoded = fromCommonRecord(toCommonRecord(decoded));
      const redecoded = decodeInboxItem(JSON.parse(JSON.stringify(encoded)));
      expect(redecoded.delivery?.lastError).toBe(lastError);
      expect(redecoded).toEqual(decoded);
    },
  );
});
