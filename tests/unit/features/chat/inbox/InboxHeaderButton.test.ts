/**
 * @jest-environment jsdom
 */

import { InboxHeaderButton } from '@/features/chat/inbox/InboxHeaderButton';
import { setLocale } from '@/i18n/i18n';

beforeAll(() => {
  const proto = HTMLElement.prototype as unknown as Record<string, unknown>;
  proto.addClass ??= function addClass(this: HTMLElement, ...cls: string[]) { this.classList.add(...cls); };
});

describe('InboxHeaderButton', () => {
  beforeEach(() => setLocale('en'));

  it('is hidden while nothing waits, and names the count when something does', () => {
    const parent = document.createElement('div');
    const button = new InboxHeaderButton(parent, jest.fn());

    expect(button.el.hidden).toBe(true);
    button.update(3, true);

    expect(button.el.hidden).toBe(false);
    expect(button.el.getAttribute('aria-label')).toBe('Inbox: 3 unanswered');
    expect(button.el.querySelector('.grimoire-inbox-btn-count')?.textContent).toBe('3');
  });

  it('counts answers not sent yet with the unanswered ones, and says both (docs/inbox-design.md §6.6)', () => {
    const button = new InboxHeaderButton(document.createElement('div'), jest.fn());

    button.update(0, true, 2);

    expect(button.el.hidden).toBe(false);
    expect(button.el.querySelector('.grimoire-inbox-btn-count')?.textContent).toBe('2');
    expect(button.el.getAttribute('aria-label')).toBe('Inbox: 0 unanswered, 2 not sent yet');

    button.update(1, true, 2);
    expect(button.el.querySelector('.grimoire-inbox-btn-count')?.textContent).toBe('3');
  });

  it('is hidden while the inbox is turned off', () => {
    const button = new InboxHeaderButton(document.createElement('div'), jest.fn());

    button.update(3, false);

    expect(button.el.hidden).toBe(true);
  });

  it('opens the inbox by mouse and by keyboard', () => {
    const onOpen = jest.fn();
    const button = new InboxHeaderButton(document.createElement('div'), onOpen);
    button.update(1, true);

    button.el.click();
    button.el.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));

    expect(onOpen).toHaveBeenCalledTimes(2);
    expect(button.el.getAttribute('role')).toBe('button');
    expect(button.el.getAttribute('tabindex')).toBe('0');
  });

  it('sits before the control it is given', () => {
    const parent = document.createElement('div');
    const history = parent.appendChild(document.createElement('div'));

    const button = new InboxHeaderButton(parent, jest.fn(), history);

    expect(parent.firstElementChild).toBe(button.el);
  });
});
