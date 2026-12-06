import type { AskHumanArgs } from '@/core/inbox/askHuman';
import { planInboxRegistration } from '@/core/inbox/registration';
import type { InboxItem, InboxOrigin } from '@/core/inbox/types';

const NOW = Date.UTC(2026, 11, 7, 0, 0, 0);
const TODAY = '2026-12-07';

const origin: InboxOrigin = {
  conversationId: 'conv-dev',
  providerId: 'claude',
  threadTitle: 'Developer · T-004',
};

function args(question: string): AskHumanArgs {
  return { kind: 'task', question };
}

function openItem(id: string, question: string, conversationId = 'conv-dev'): InboxItem {
  return {
    id,
    kind: 'task',
    status: 'open',
    title: question,
    question,
    allowFreeform: false,
    createdAt: NOW - 1000,
    origin: { ...origin, conversationId },
  };
}

function plan(question: string, existing: InboxItem[]) {
  let next = 0;
  return planInboxRegistration({
    args: args(question),
    origin,
    existing,
    now: NOW,
    today: TODAY,
    newId: () => `new-${next++}`,
  });
}

describe('planInboxRegistration', () => {
  it('creates an open item that carries its origin', () => {
    const result = plan('Log in to the dashboard', []);

    expect(result).toEqual({
      kind: 'create',
      item: expect.objectContaining({
        id: 'new-0',
        status: 'open',
        question: 'Log in to the dashboard',
        createdAt: NOW,
        origin,
      }),
    });
  });

  it('refuses invalid arguments as invalid', () => {
    expect(plan('', [])).toMatchObject({ kind: 'refuse', reason: 'invalid' });
  });

  it('returns the existing item for the same open question from the same conversation', () => {
    const existing = openItem('item-1', 'Log in to  the Dashboard');

    expect(plan('log in to the dashboard', [existing])).toEqual({ kind: 'duplicate', item: existing });
  });

  it('does not treat the same question from another conversation, or an answered one, as a duplicate', () => {
    const other = openItem('item-1', 'Log in to the dashboard', 'conv-other');
    const answered = { ...openItem('item-2', 'Log in to the dashboard'), status: 'answered' as const };

    expect(plan('Log in to the dashboard', [other, answered])).toMatchObject({ kind: 'create' });
  });

  it('refuses an eleventh open item from one conversation', () => {
    const ten = Array.from({ length: 10 }, (_, index) => openItem(`item-${index}`, `Question ${index}`));

    expect(plan('One more', ten)).toMatchObject({ kind: 'refuse', reason: 'limit-thread' });
    // Answered items do not count against the limit.
    const nineOpen = [...ten.slice(0, 9), { ...ten[9], status: 'answered' as const }];
    expect(plan('One more', nineOpen)).toMatchObject({ kind: 'create' });
  });

  it('refuses the fifty-first open item in the vault', () => {
    const fifty = Array.from({ length: 50 }, (_, index) => openItem(`item-${index}`, `Q ${index}`, `conv-${index}`));

    const result = plan('One more', fifty);
    expect(result).toMatchObject({ kind: 'refuse', reason: 'limit-vault' });
    if (result.kind === 'refuse') expect(result.message).toMatch(/tell the person in your reply/);
  });

  it('still returns a duplicate when the conversation is at its limit', () => {
    const ten = Array.from({ length: 10 }, (_, index) => openItem(`item-${index}`, `Question ${index}`));

    expect(plan('question 3', ten)).toMatchObject({ kind: 'duplicate', item: { id: 'item-3' } });
  });
});
