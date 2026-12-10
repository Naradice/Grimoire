import {
  inboxAskBackMessage,
  inboxDeliveryErrorCode,
  inboxDeliveryMessage,
  inboxDeliveryWaitsForPerson,
  inboxMarker,
  transcriptHasInboxMarker,
} from '@/core/inbox/delivery';
import { answerInboxItem, withdrawInboxItem } from '@/core/inbox/transitions';
import type { InboxItem } from '@/core/inbox/types';

function item(overrides: Partial<InboxItem> = {}): InboxItem {
  return {
    id: 'item-1',
    kind: 'decision',
    status: 'open',
    title: 'Retry policy',
    question: 'Which retry policy?',
    options: [{ id: 'a', label: 'Retry 3x' }, { id: 'b', label: 'Never' }],
    allowFreeform: true,
    createdAt: 1,
    origin: { conversationId: 'conv-1', providerId: 'claude', threadTitle: 'Dev' },
    ...overrides,
  };
}

function answered(source: InboxItem, answer: { optionId?: string; text?: string }): InboxItem {
  const result = answerInboxItem(source, answer, 2);
  if (!result.ok) throw new Error(result.message);
  return result.item;
}

describe('the delivered message (docs/inbox-design.md §6.1)', () => {
  it('names whose reply it is, the question, the chosen label and the written text', () => {
    expect(inboxDeliveryMessage(answered(item(), { optionId: 'a', text: 'and log each retry' }))).toBe(
      '[Grimoire inbox item-1] User\'s answer/choice to your question "Which retry policy?":\n'
      + 'Chosen: Retry 3x\n'
      + 'Written: and log each retry',
    );
  });

  it('has only the lines there is something for', () => {
    expect(inboxDeliveryMessage(answered(item(), { optionId: 'b' }))).toBe(
      '[Grimoire inbox item-1] User\'s answer/choice to your question "Which retry policy?":\nChosen: Never',
    );
    expect(inboxDeliveryMessage(answered(item({ options: [] }), { text: 'Use 5' }))).toBe(
      '[Grimoire inbox item-1] User\'s answer/choice to your question "Which retry policy?":\nWritten: Use 5',
    );
  });

  it('reports a task as done, with the note when there is one', () => {
    const task = item({ kind: 'task', question: 'Sign in to the dashboard', options: undefined, allowFreeform: false });

    expect(inboxDeliveryMessage(answered(task, {}))).toBe(
      '[Grimoire inbox item-1] User\'s report on your task "Sign in to the dashboard": the task is done.',
    );
    expect(inboxDeliveryMessage(answered(task, { text: 'used the shared account' }))).toBe(
      '[Grimoire inbox item-1] User\'s report on your task "Sign in to the dashboard": the task is done.\n'
      + 'Written: used the shared account',
    );
  });

  it('tells a dismissal as not needed, so the thread stops waiting', () => {
    const dismissed = withdrawInboxItem(item(), 'person', 2);
    if (!dismissed.ok) throw new Error('expected ok');

    expect(inboxDeliveryMessage(dismissed.item)).toBe(
      '[Grimoire inbox item-1] User\'s reply to your question "Which retry policy?": '
      + 'this is not needed. You may stop waiting for it.',
    );
  });

  it('claims no authority: nothing in it approves an action, for an answer, a task or a dismissal (§10)', () => {
    const task = item({ kind: 'task', question: 'Sign in to the dashboard', options: undefined, allowFreeform: false });
    const dismissed = withdrawInboxItem(item(), 'person', 2);
    if (!dismissed.ok) throw new Error('expected ok');
    // What the person wrote is theirs and is passed on as it is; the words
    // checked are the ones Grimoire puts around it.
    const texts = [
      inboxDeliveryMessage(answered(item(), { optionId: 'a', text: 'ok' })),
      inboxDeliveryMessage(answered(task, {})),
      inboxDeliveryMessage(answered(task, { text: 'ok' })),
      inboxDeliveryMessage(dismissed.item),
    ];

    for (const text of texts) {
      expect(text).not.toMatch(/approv|authori[sz]|permi(?:ssion|t)|allow|consent|go ahead|green.?light/i);
    }
  });
});

describe('finding the marker in a transcript (§6.3)', () => {
  it('finds a user message carrying the marker, in what was sent or what was shown', () => {
    expect(inboxMarker('item-1')).toBe('[Grimoire inbox item-1]');
    expect(transcriptHasInboxMarker([
      { role: 'assistant', content: 'earlier' },
      { role: 'user', content: '<context/>\n[Grimoire inbox item-1] User\'s answer…' },
    ], 'item-1')).toBe(true);
    expect(transcriptHasInboxMarker([
      { role: 'user', content: 'composed by the provider', displayContent: '[Grimoire inbox item-1] …' },
    ], 'item-1')).toBe(true);
  });

  it('does not count an assistant quoting it, or another item\'s marker', () => {
    expect(transcriptHasInboxMarker([
      { role: 'assistant', content: 'I will wait for [Grimoire inbox item-1]' },
      { role: 'user', content: '[Grimoire inbox item-10] …' },
    ], 'item-1')).toBe(false);
  });
});

describe('the recorded reason of a failed delivery', () => {
  it('is a code, and a reason recorded as a sentence by the first build reads as the same code', () => {
    expect(inboxDeliveryErrorCode('unreadable')).toBe('unreadable');
    expect(inboxDeliveryErrorCode(undefined)).toBeNull();
    expect(inboxDeliveryErrorCode('The tab was closed before the answer went in.')).toBe('closed');
    expect(inboxDeliveryErrorCode('The conversation could not be loaded into its tab. boom')).toBe('not-bound');
    expect(inboxDeliveryErrorCode('Claude is turned off in settings.')).toBe('provider-off');
    expect(inboxDeliveryErrorCode('Interrupted by a restart.')).toBe('interrupted');
    expect(inboxDeliveryErrorCode(
      'A send was cut off by a restart, and the conversation could not be read to see whether it arrived. '
      + 'Retry only if it did not.',
    )).toBe('unreadable');
    expect(inboxDeliveryErrorCode('runtime refused')).toBeNull();
  });

  it('leaves an unreadable failure for a person, and sends the others again', () => {
    const failed = (lastError: string): InboxItem => item({
      status: 'answered',
      answer: { optionId: 'a', answeredAt: 2 },
      delivery: { state: 'failed', attempts: 1, lastAttemptAt: 2, lastError, deliveredAt: 0 },
    });

    expect(inboxDeliveryWaitsForPerson(failed('unreadable'))).toBe(true);
    expect(inboxDeliveryWaitsForPerson(failed('closed'))).toBe(false);
    expect(inboxDeliveryWaitsForPerson(failed('runtime refused'))).toBe(false);
  });

  it('by the shared retry rules, also leaves a provider turned off and a fifth failed attempt for a person', () => {
    const failed = (lastError: string, attempts: number): InboxItem => item({
      status: 'answered',
      answer: { optionId: 'a', answeredAt: 2 },
      delivery: { state: 'failed', attempts, lastAttemptAt: 2, lastError, deliveredAt: 0 },
    });

    expect(inboxDeliveryWaitsForPerson(failed('provider-off', 1))).toBe(true);
    expect(inboxDeliveryWaitsForPerson(failed('Claude is turned off in settings.', 1))).toBe(true);
    expect(inboxDeliveryWaitsForPerson(failed('closed', 4))).toBe(false);
    expect(inboxDeliveryWaitsForPerson(failed('closed', 5))).toBe(true);
    expect(inboxDeliveryWaitsForPerson(item())).toBe(false);
  });

  it('reads only its own codes, not names an object happens to have', () => {
    expect(inboxDeliveryErrorCode('constructor')).toBeNull();
    expect(inboxDeliveryErrorCode('toString')).toBeNull();
    expect(inboxDeliveryErrorCode('valueOf')).toBeNull();
    expect(inboxDeliveryErrorCode('hasOwnProperty')).toBeNull();
    expect(inboxDeliveryErrorCode('__proto__')).toBeNull();
  });

  describe('asking back (B2, §6.7)', () => {
    it('says whose question it is, about which question, and that the item is still open', () => {
      expect(inboxAskBackMessage(item(), 'What does "Never" mean?')).toBe([
        '[Grimoire inbox item-1] Question from the person about your question "Which retry policy?": '
          + 'What does "Never" mean?',
        'The item is still open. Reply with clarify_human_request; the answer comes later as before.',
      ].join('\n'));
    });

    it('is not read as the answer: a later answer is still sent (§6.3)', () => {
      const asked = inboxAskBackMessage(item(), 'Why?');

      expect(transcriptHasInboxMarker([{ role: 'user', content: asked }], 'item-1')).toBe(false);
      expect(transcriptHasInboxMarker([{ role: 'user', content: '<ctx/>', displayContent: asked }], 'item-1'))
        .toBe(false);
      expect(transcriptHasInboxMarker([
        { role: 'user', content: asked },
        { role: 'user', content: inboxDeliveryMessage(answered(item(), { optionId: 'a' })) },
      ], 'item-1')).toBe(true);
    });
  });
});
