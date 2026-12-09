import { inboxBatchMessage, inboxDeliveryMessage, inboxMarker, transcriptHasInboxMarker } from '@/core/inbox/delivery';
import { heldInboxItems, inboxDeliveryIsHeld, threadHasOpenInboxItems } from '@/core/inbox/held';
import { decodeInboxItem } from '@/core/inbox/schema';
import {
  answerInboxItem,
  beginInboxDelivery,
  failInboxDelivery,
  inboxItemAwaitsDelivery,
  withdrawInboxItem,
} from '@/core/inbox/transitions';
import type { InboxItem } from '@/core/inbox/types';

/** `docs/inbox-design.md` §6.6: a thread's answers are held, then sent together. */

const T0 = Date.UTC(2026, 11, 8);

function decision(overrides: Partial<InboxItem> = {}): InboxItem {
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
    ...overrides,
  };
}

function ok(result: ReturnType<typeof answerInboxItem>): InboxItem {
  if (!result.ok) throw new Error(result.message);
  return result.item;
}

describe('a held answer (§6.6)', () => {
  it('an answer is saved held: pending, and not sent yet', () => {
    const item = ok(answerInboxItem(decision(), { optionId: 'a' }, T0 + 1));

    expect(item.delivery).toEqual({ state: 'pending', attempts: 0, lastAttemptAt: 0, deliveredAt: 0, held: true });
    expect(inboxDeliveryIsHeld(item)).toBe(true);
    // Still an answer waiting for delivery: it is listed, and never ages out.
    expect(inboxItemAwaitsDelivery(item)).toBe(true);
  });

  it('a person\'s dismissal is held too; a thread\'s withdraw has nothing to send', () => {
    expect(inboxDeliveryIsHeld(ok(withdrawInboxItem(decision(), 'person', T0 + 1)))).toBe(true);
    expect(inboxDeliveryIsHeld(ok(withdrawInboxItem(decision(), 'thread', T0 + 1)))).toBe(false);
  });

  it('beginning the delivery clears held in the same write', () => {
    const held = ok(answerInboxItem(decision(), { optionId: 'a' }, T0 + 1));
    const begun = ok(beginInboxDelivery(held, T0 + 2));

    expect(begun.delivery).toEqual({ state: 'delivering', attempts: 1, lastAttemptAt: T0 + 2, deliveredAt: 0 });
    expect(inboxDeliveryIsHeld(begun)).toBe(false);
    // A failure after that is a failure, not a held answer again.
    expect(inboxDeliveryIsHeld(ok(failInboxDelivery(begun, 'closed')))).toBe(false);
  });

  it('a pending answer without the flag (an earlier build\'s record) is not held', () => {
    const item = decision({
      status: 'answered',
      answer: { optionId: 'a', answeredAt: T0 },
      delivery: { state: 'pending', attempts: 0, lastAttemptAt: 0, deliveredAt: 0 },
    });

    expect(inboxDeliveryIsHeld(item)).toBe(false);
  });

  it('reads held back from the record, and only `true` counts', () => {
    const base = {
      ...decision({ status: 'answered', answer: { optionId: 'a', answeredAt: T0 } }),
    };
    const held = decodeInboxItem({
      ...base,
      delivery: { state: 'pending', attempts: 0, lastAttemptAt: 0, deliveredAt: 0, held: true },
    });
    const notHeld = decodeInboxItem({
      ...base,
      delivery: { state: 'pending', attempts: 0, lastAttemptAt: 0, deliveredAt: 0, held: 'yes' },
    });

    expect(held.delivery?.held).toBe(true);
    expect(notHeld.delivery && 'held' in notHeld.delivery).toBe(false);
  });
});

describe('a thread\'s held answers and open items (§6.6)', () => {
  const items: InboxItem[] = [
    ok(answerInboxItem(decision({ id: 'a1', createdAt: T0 + 2 }), { optionId: 'a' }, T0 + 20)),
    ok(answerInboxItem(decision({ id: 'a2', createdAt: T0 + 1 }), { optionId: 'b' }, T0 + 10)),
    decision({ id: 'open-1' }),
    ok(answerInboxItem(decision({ id: 'other', origin: { conversationId: 'conv-2', providerId: 'claude', threadTitle: 'QA' } }), { optionId: 'a' }, T0)),
    decision({
      id: 'old',
      status: 'answered',
      answer: { optionId: 'a', answeredAt: T0 },
      delivery: { state: 'failed', attempts: 1, lastAttemptAt: T0, deliveredAt: 0, lastError: 'closed' },
    }),
  ];

  it('lists only the held answers of that thread, in the order they were answered', () => {
    expect(heldInboxItems(items, 'conv-1').map(item => item.id)).toEqual(['a2', 'a1']);
    expect(heldInboxItems(items, 'conv-2').map(item => item.id)).toEqual(['other']);
  });

  it('knows whether the thread still has an open item', () => {
    expect(threadHasOpenInboxItems(items, 'conv-1')).toBe(true);
    expect(threadHasOpenInboxItems(items, 'conv-1', 'open-1')).toBe(false);
    expect(threadHasOpenInboxItems(items, 'conv-2')).toBe(false);
  });

  it('still counts another open item when the one just answered is left out (T-115)', () => {
    const two = [...items, decision({ id: 'open-2' })];
    expect(threadHasOpenInboxItems(two, 'conv-1', 'open-1')).toBe(true);
    expect(threadHasOpenInboxItems(two, 'conv-1', 'open-2')).toBe(true);
  });
});

describe('the message that carries several answers (§6.6)', () => {
  const choice = ok(answerInboxItem(decision({ id: 'id1', question: 'Q1' }), { optionId: 'a' }, T0));
  const written = ok(answerInboxItem(decision({ id: 'id2', question: 'Q2' }), { text: 'Use the\nsecond one' }, T0));
  const both = ok(answerInboxItem(decision({ id: 'id5', question: 'Q5' }), { optionId: 'b', text: 'and log it' }, T0));
  const task = ok(answerInboxItem(
    decision({ id: 'id3', kind: 'task', question: 'Q3', options: undefined }),
    {},
    T0,
  ));
  const dismissed = ok(withdrawInboxItem(decision({ id: 'id4', question: 'Q4' }), 'person', T0));

  it('is one header and one numbered entry per answer, each with its own marker', () => {
    expect(inboxBatchMessage([choice, written, task, dismissed, both])).toBe([
      '[Grimoire inbox] User\'s answers to your questions (5):',
      '1. [Grimoire inbox id1] "Q1" — Chosen: Retry 3x',
      '2. [Grimoire inbox id2] "Q2" — Written: Use the',
      '   second one',
      '3. [Grimoire inbox id3] "Q3" — the task is done.',
      '4. [Grimoire inbox id4] "Q4" — not needed. You may stop waiting for it.',
      '5. [Grimoire inbox id5] "Q5" — Chosen: Never; Written: and log it',
    ].join('\n'));
  });

  it('is found in a transcript by each item\'s marker, and the header matches no item', () => {
    const content = inboxBatchMessage([choice, written]);
    const transcript = [{ role: 'user', content }];

    expect(transcriptHasInboxMarker(transcript, 'id1')).toBe(true);
    expect(transcriptHasInboxMarker(transcript, 'id2')).toBe(true);
    expect(transcriptHasInboxMarker(transcript, 'id3')).toBe(false);
    expect(content.startsWith(inboxMarker('id1'))).toBe(false);
  });

  it('is the one-answer message of §6.1 when there is one answer', () => {
    expect(inboxBatchMessage([choice])).toBe(inboxDeliveryMessage(choice));
  });
});
