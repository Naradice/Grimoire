/**
 * @jest-environment jsdom
 */

import type { InboxEntry, InboxItem } from '@/core/inbox/types';
import { renderInboxWaiting, waitingLineFor } from '@/features/chat/inbox/inboxWaiting';
import { setLocale } from '@/i18n/i18n';

beforeAll(() => {
  const proto = HTMLElement.prototype as unknown as Record<string, unknown>;
  proto.setText ??= function setText(this: HTMLElement, text: string) { this.textContent = text; };
  proto.toggleClass ??= function toggleClass(this: HTMLElement, cls: string, on: boolean) {
    this.classList.toggle(cls, on);
  };
});

function entry(id: string, extra: Partial<InboxItem> = {}): InboxEntry {
  const item: InboxItem = {
    id,
    kind: 'decision',
    status: 'open',
    title: id,
    question: `Question ${id}?`,
    allowFreeform: true,
    createdAt: 0,
    origin: { conversationId: 'mine', providerId: 'claude', threadTitle: 'Dev' },
    ...extra,
  };
  return { item, updatedAt: item.createdAt };
}

describe('the waiting line in a thread', () => {
  beforeEach(() => setLocale('en'));

  it('names the oldest open question this conversation asked', () => {
    expect(waitingLineFor([
      entry('later', { createdAt: 5 }),
      entry('first', { createdAt: 1 }),
      entry('other', { createdAt: 0, origin: { conversationId: 'theirs', providerId: 'claude', threadTitle: 'x' } }),
    ], 'mine')).toBe('Waiting for the person: Question first? (+1 more)');

    expect(waitingLineFor([entry('one')], 'mine')).toBe('Waiting for the person: Question one?');
  });

  it('is cleared once the item is answered or withdrawn', () => {
    expect(waitingLineFor([
      entry('a', { status: 'answered' }),
      entry('b', { status: 'withdrawn' }),
    ], 'mine')).toBeNull();
    expect(waitingLineFor([entry('a')], null)).toBeNull();
  });

  it('shows the line, and hides it when there is none', () => {
    const el = document.createElement('div');
    el.classList.add('grimoire-hidden');

    renderInboxWaiting(el, 'Waiting for the person: X?');
    expect(el.classList.contains('grimoire-hidden')).toBe(false);
    expect(el.textContent).toBe('Waiting for the person: X?');

    renderInboxWaiting(el, null);
    expect(el.classList.contains('grimoire-hidden')).toBe(true);
    expect(el.textContent).toBe('');
  });
});
