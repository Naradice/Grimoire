/**
 * @jest-environment jsdom
 */

import type { InboxEntry, InboxItem } from '@/core/inbox/types';
import { InboxPanel, type InboxPanelDeps, type InboxProblem } from '@/features/chat/inbox/InboxPanel';
import { setLocale } from '@/i18n/i18n';

const TODAY = '2026-12-07';

/** The parts of Obsidian's element API the panel uses that `tests/setupWindow.ts` does not add. */
beforeAll(() => {
  const proto = HTMLElement.prototype as unknown as Record<string, unknown>;
  proto.empty ??= function empty(this: HTMLElement) { this.replaceChildren(); };
  proto.setText ??= function setText(this: HTMLElement, text: string) { this.textContent = text; };
  proto.addClass ??= function addClass(this: HTMLElement, ...cls: string[]) { this.classList.add(...cls); };
  proto.toggleClass ??= function toggleClass(this: HTMLElement, cls: string, on: boolean) {
    this.classList.toggle(cls, on);
  };
});

function item(id: string, extra: Partial<InboxItem> = {}): InboxItem {
  return {
    id,
    kind: 'decision',
    status: 'open',
    title: id,
    question: `Question ${id}?`,
    options: [
      { id: 'a', label: 'Retry 3×', description: 'Cheap', recommended: true },
      { id: 'b', label: 'Fail fast' },
    ],
    allowFreeform: true,
    createdAt: 0,
    origin: { conversationId: 'c', providerId: 'claude', threadTitle: 'PM · agent-bridge' },
    ...extra,
  };
}

function setup(entries: InboxEntry[], overrides: Partial<InboxPanelDeps> = {}) {
  const rootEl = document.createElement('div');
  document.body.appendChild(rootEl);
  let current = entries;
  let problems: InboxProblem[] = [];
  const deps: InboxPanelDeps = {
    rootEl,
    getEntries: () => current,
    getProblems: () => problems,
    dismissProblems: jest.fn(() => { problems = []; }),
    isReady: () => true,
    isEnabled: () => true,
    today: () => TODAY,
    projectLabel: id => ({ p1: 'Alpha' } as Record<string, string>)[id],
    vaultLabel: () => 'Vault',
    answer: jest.fn(async (id, answer) => {
      current = current.map(entry => entry.item.id === id
        ? {
          updatedAt: 99,
          item: {
            ...entry.item,
            status: 'answered' as const,
            answer: { ...answer, answeredAt: 99 },
            delivery: { state: 'pending' as const, attempts: 0, lastAttemptAt: 0, deliveredAt: 0 },
          },
        }
        : entry);
      panel.update();
      return { ok: true as const };
    }),
    dismiss: jest.fn(async () => ({ ok: true as const })),
    retry: jest.fn(async () => ({ ok: true as const })),
    sendNow: jest.fn(async () => ({ ok: true as const })),
    sendHeld: jest.fn(async () => ({ ok: true as const })),
    askBack: jest.fn(async () => ({ ok: true as const })),
    openLink: jest.fn(),
    linkExists: link => link.startsWith('Notes/'),
    renderMarkdown: (markdown, el) => { el.textContent = markdown; },
    seen: new Map<string, number>(),
    now: () => 1000,
    // Before every item the tests make, so each one came after the start.
    startedAt: -1,
    ...overrides,
  };
  const panel = new InboxPanel(deps);
  panel.update();
  return {
    rootEl,
    deps,
    panel,
    setEntries(next: InboxEntry[]) { current = next; panel.update(); },
    setProblems(next: InboxProblem[]) { problems = next; panel.update(); },
  };
}

const entry = (value: InboxItem): InboxEntry => ({ item: value, updatedAt: value.createdAt });

function header(rootEl: HTMLElement, id: string): HTMLButtonElement {
  return rootEl.querySelector<HTMLButtonElement>(`[data-item-id="${id}"] .grimoire-inbox-row-header`)!;
}

function key(target: Element, keyName: string, init: KeyboardEventInit = {}): void {
  target.dispatchEvent(new KeyboardEvent('keydown', { key: keyName, bubbles: true, cancelable: true, ...init }));
}

const flush = () => new Promise(resolve => setTimeout(resolve, 0));

describe('InboxPanel', () => {
  describe('delivery (docs/inbox-design.md §5.3, §6.5)', () => {
    const delivery = (state: 'delivering' | 'delivered' | 'failed', extra: Record<string, unknown> = {}) => ({
      state, attempts: 1, lastAttemptAt: 5, deliveredAt: state === 'delivered' ? 6 : 0, ...extra,
    });
    const answeredItem = (id: string, value: ReturnType<typeof delivery>) => item(id, {
      status: 'answered',
      answer: { optionId: 'a', answeredAt: 5 },
      delivery: value,
    });

    it('says where the answer stands in words: sending, sent', () => {
      const { rootEl } = setup([
        entry(answeredItem('sending', delivery('delivering'))),
      ]);
      expect(rootEl.querySelector('[data-item-id="sending"] .grimoire-inbox-row-meta')?.textContent)
        .toContain('Sending to PM · agent-bridge');
      expect(rootEl.querySelector('[data-item-id="sending"] button')).toBeNull();
    });

    it('says an answer waits in a paused queue, and goes on Resume, without quieting the row (T-033)', () => {
      const { rootEl } = setup([
        entry(answeredItem('paused', delivery('delivering'))),
        entry(answeredItem('moving', delivery('delivering'))),
      ], { waitsInPausedQueue: id => id === 'paused' });
      const paused = rootEl.querySelector('[data-item-id="paused"]')!;
      const moving = rootEl.querySelector('[data-item-id="moving"]')!;

      expect(paused.getAttribute('data-state')).toBe('waitingPaused');
      expect(paused.querySelector('.grimoire-inbox-row-meta')?.textContent)
        .toContain('Waiting in PM · agent-bridge\'s paused queue (sent on Resume)');
      // The person has to press Resume in the thread, so the row is not quieted.
      expect(paused.classList.contains('is-awaiting-delivery')).toBe(false);
      // Nothing to press here: no Retry, which would queue a second copy.
      expect(paused.querySelector('button')).toBeNull();
      expect(moving.querySelector('.grimoire-inbox-row-meta')?.textContent).toContain('Sending to PM · agent-bridge');
      expect(moving.classList.contains('is-awaiting-delivery')).toBe(true);
    });

    it('shows a failed delivery with its reason and a Retry button in words, which retries', async () => {
      const { rootEl, deps } = setup([
        entry(answeredItem('failed', delivery('failed', { lastError: 'provider-off' }))),
      ], { providerName: id => (id === 'claude' ? 'Claude' : id) });
      const row = rootEl.querySelector('[data-item-id="failed"]')!;

      expect(row.querySelector('.grimoire-inbox-row-meta')?.textContent).toContain('Could not deliver to PM · agent-bridge');
      expect(row.querySelector('.grimoire-inbox-row-error')?.textContent).toBe('Why: Claude is turned off in settings.');
      const retry = row.querySelector<HTMLButtonElement>('button.grimoire-inbox-retry')!;
      expect(retry.textContent).toBe('Retry');
      expect(retry.getAttribute('aria-label')).toBe('Retry sending to PM · agent-bridge');
      expect(retry.classList.contains('grimoire-primary-action')).toBe(false);

      retry.click();
      await flush();

      expect(deps.retry).toHaveBeenCalledWith('failed');
    });

    it('says the reason in the language the person reads, and reads a reason recorded as a sentence', () => {
      const { rootEl } = setup([
        entry(answeredItem('coded', delivery('failed', { lastError: 'unreadable' }))),
        entry(answeredItem('older', delivery('failed', { lastError: 'The tab was closed before the answer went in.' }))),
        entry(answeredItem('unknown', delivery('failed', { lastError: 'Something an outside writer said.' }))),
      ]);
      const reason = (id: string) => rootEl.querySelector(`[data-item-id="${id}"] .grimoire-inbox-row-error`)?.textContent;
      expect(reason('coded')).toContain('Grimoire will not send it again on its own');
      expect(reason('older')).toBe('Why: The tab was closed before the answer went in.');
      expect(reason('unknown')).toBe('Why: Something an outside writer said.');

      setLocale('ja');
      try {
        const ja = setup([entry(answeredItem('coded', delivery('failed', { lastError: 'closed' })))]);
        expect(ja.rootEl.querySelector('[data-item-id="coded"] .grimoire-inbox-row-error')?.textContent)
          .toBe('理由：答えが入る前にタブが閉じられました。');
      } finally {
        setLocale('en');
      }
    });

    it('keeps focus on Retry when another item changes under it', () => {
      const failed = entry(answeredItem('failed', delivery('failed', { lastError: 'x' })));
      const { rootEl, setEntries } = setup([failed]);
      rootEl.querySelector<HTMLButtonElement>('button.grimoire-inbox-retry')!.focus();

      setEntries([failed, entry(item('new'))]);

      expect(document.activeElement).toBe(rootEl.querySelector('button.grimoire-inbox-retry'));
    });

    it('quiets a row that only waits for the thread, and keeps a row that needs the person as it was', () => {
      const pendingDelivery = { state: 'pending' as const, attempts: 0, lastAttemptAt: 0, deliveredAt: 0 };
      const { rootEl } = setup([
        entry(item('open')),
        entry(item('saved', { status: 'answered', answer: { optionId: 'a', answeredAt: 5 }, delivery: pendingDelivery })),
        entry(item('dismissed', { status: 'withdrawn', withdrawn: { at: 5, by: 'person' }, delivery: pendingDelivery })),
        entry(answeredItem('sending', delivery('delivering'))),
        entry(answeredItem('failed', delivery('failed', { lastError: 'closed' }))),
      ]);
      const quiet = (id: string) => rootEl.querySelector(`[data-item-id="${id}"]`)?.classList.contains('is-awaiting-delivery');

      expect(quiet('saved')).toBe(true);
      expect(quiet('dismissed')).toBe(true);
      expect(quiet('sending')).toBe(true);
      expect(quiet('open')).toBe(false);
      expect(quiet('failed')).toBe(false);
      // Still in the list, still saying where it stands, in the same words.
      expect(rootEl.querySelector('[data-item-id="saved"] .grimoire-inbox-row-meta')?.textContent)
        .toContain('Waiting to be sent to PM · agent-bridge');
      expect(rootEl.querySelector('[data-item-id="failed"] button.grimoire-inbox-retry')).not.toBeNull();
      expect(rootEl.querySelector('.grimoire-inbox-toggle')).toBeNull();
    });

    it('quiets an answer as soon as it is sent, and lets it stand out again when its delivery fails', async () => {
      const { rootEl, setEntries } = setup([entry(item('q'))]);
      header(rootEl, 'q').click();
      rootEl.querySelectorAll<HTMLButtonElement>('.grimoire-inbox-card button[role="radio"]')[0].click();
      rootEl.querySelector<HTMLButtonElement>('.grimoire-inbox-card button.grimoire-primary-action')!.click();
      await flush();

      expect(rootEl.querySelector('[data-item-id="q"]')?.classList.contains('is-awaiting-delivery')).toBe(true);

      setEntries([entry(answeredItem('q', delivery('failed', { lastError: 'closed' })))]);

      expect(rootEl.querySelector('[data-item-id="q"]')?.classList.contains('is-awaiting-delivery')).toBe(false);
    });

    it('offers no Retry where nothing failed', () => {
      const { rootEl } = setup([entry(answeredItem('sent', delivery('delivered')))]);

      expect(rootEl.querySelector('button.grimoire-inbox-retry')).toBeNull();
    });
  });

  describe('held answers (docs/inbox-design.md §6.6)', () => {
    const held = { state: 'pending' as const, attempts: 0, lastAttemptAt: 0, deliveredAt: 0, held: true as const };
    const dev = { conversationId: 'dev', providerId: 'claude', threadTitle: 'Developer' };
    const heldItem = (id: string, origin = dev) => item(id, {
      status: 'answered',
      answer: { optionId: 'a', answeredAt: 5 },
      delivery: held,
      origin,
    });

    it('says a held answer is not sent yet, quieted, with Send now in words', async () => {
      const { rootEl, deps } = setup([entry(heldItem('h1')), entry(item('open', { origin: dev }))]);
      const row = rootEl.querySelector('[data-item-id="h1"]')!;

      expect(row.classList.contains('is-awaiting-delivery')).toBe(true);
      expect(row.querySelector('.grimoire-inbox-row-meta')?.textContent).toContain('Not sent yet to Developer');
      const now = row.querySelector<HTMLButtonElement>('button.grimoire-inbox-send-now')!;
      expect(now.textContent).toBe('Send now');
      expect(now.getAttribute('aria-label')).toBe('Send this answer to Developer now');
      // Never the filled action: the person already gave the answer once.
      expect(now.classList.contains('grimoire-primary-action')).toBe(false);

      now.click();
      await flush();

      expect(deps.sendNow).toHaveBeenCalledWith('h1');
    });

    it('offers Send N beside each thread with held answers, which sends that thread\'s answers', async () => {
      const qa = { conversationId: 'qa', providerId: 'claude', threadTitle: 'QA' };
      const { rootEl, deps } = setup([entry(heldItem('h1')), entry(heldItem('h2')), entry(heldItem('q1', qa)), entry(item('open', { origin: dev }))]);
      const bars = [...rootEl.querySelectorAll<HTMLElement>('.grimoire-inbox-held')];

      expect(bars.map(bar => bar.querySelector('.grimoire-inbox-held-label')?.textContent)).toEqual([
        'Developer: 2 not sent yet',
        'QA: 1 not sent yet',
      ]);
      const send = bars[0].querySelector<HTMLButtonElement>('button.grimoire-inbox-send-held')!;
      expect(send.textContent).toBe('Send 2');
      expect(send.getAttribute('aria-label')).toBe('Send the answers held for Developer, together (2)');

      send.click();
      await flush();

      expect(deps.sendHeld).toHaveBeenCalledWith('dev');
    });

    it('offers neither where nothing is held', () => {
      const { rootEl } = setup([entry(item('open'))]);

      expect(rootEl.querySelector('.grimoire-inbox-held')).toBeNull();
      expect(rootEl.querySelector('button.grimoire-inbox-send-now')).toBeNull();
    });

    it('keeps focus on Send now when another item changes under it', () => {
      const one = entry(heldItem('h1'));
      const { rootEl, setEntries } = setup([one, entry(item('open', { origin: dev }))]);
      rootEl.querySelector<HTMLButtonElement>('button.grimoire-inbox-send-now')!.focus();

      setEntries([one, entry(item('open', { origin: dev })), entry(item('new'))]);

      expect(document.activeElement).toBe(rootEl.querySelector('button.grimoire-inbox-send-now'));
    });
  });

  beforeEach(() => {
    setLocale('en');
    document.body.innerHTML = '';
  });

  describe('asking the thread back (docs/inbox-design.md §6.7)', () => {
    function openAsk(rootEl: HTMLElement, id = 'one'): HTMLTextAreaElement {
      header(rootEl, id).click();
      rootEl.querySelector<HTMLButtonElement>('.grimoire-inbox-card button.grimoire-inbox-ask-back')!.click();
      return rootEl.querySelector<HTMLTextAreaElement>('textarea.grimoire-inbox-ask-field')!;
    }

    it('opens a labelled field in the card, and keeps one filled action', () => {
      const { rootEl } = setup([entry(item('one'))]);
      const field = openAsk(rootEl);

      expect(rootEl.querySelector(`label[for="${field.id}"]`)?.textContent).toBe('Your question to PM · agent-bridge');
      expect(rootEl.ownerDocument.activeElement).toBe(field);
      expect(rootEl.querySelector('button.grimoire-inbox-ask-back')?.getAttribute('aria-expanded')).toBe('true');
      expect(rootEl.querySelectorAll('.grimoire-inbox-card .grimoire-primary-action')).toHaveLength(1);
    });

    it('sends the question with Mod+Enter, keeps digits and Enter as text, and leaves the item open', async () => {
      const askBack = jest.fn(async () => ({ ok: true as const }));
      const { rootEl, deps } = setup([entry(item('one'))], { askBack });
      const field = openAsk(rootEl);
      key(field, '2');
      key(field, 'Enter');
      field.value = 'What does fail fast mean?';
      field.dispatchEvent(new Event('input'));

      expect(rootEl.querySelector('.grimoire-inbox-opt[aria-checked="true"]')).toBeNull();
      expect(deps.answer).not.toHaveBeenCalled();
      key(field, 'Enter', { ctrlKey: true });
      await flush();

      expect(askBack).toHaveBeenCalledWith('one', 'What does fail fast mean?');
      expect(deps.answer).not.toHaveBeenCalled();
      // The card stays open for the answer; the field closes and focus goes back to Ask back.
      expect(rootEl.querySelector('.grimoire-inbox-card')).not.toBeNull();
      expect(rootEl.querySelector('textarea.grimoire-inbox-ask-field')).toBeNull();
      expect(rootEl.ownerDocument.activeElement).toBe(rootEl.querySelector('button.grimoire-inbox-ask-back'));
    });

    it('keeps the question and says why when it could not be sent', async () => {
      const askBack = jest.fn(async () => ({ ok: false as const, message: 'The conversation is gone.' }));
      const { rootEl } = setup([entry(item('one'))], { askBack });
      const field = openAsk(rootEl);
      field.value = 'Why?';
      field.dispatchEvent(new Event('input'));
      rootEl.querySelector<HTMLButtonElement>('button.grimoire-inbox-ask-send')!.click();
      await flush();

      const kept = rootEl.querySelector<HTMLTextAreaElement>('textarea.grimoire-inbox-ask-field')!;
      expect(kept.value).toBe('Why?');
      expect(rootEl.querySelector('.grimoire-inbox-ask [role="alert"]')?.textContent)
        .toBe('The question was not sent: The conversation is gone.');
    });

    it('does not send an empty question', () => {
      const askBack = jest.fn(async () => ({ ok: true as const }));
      const { rootEl } = setup([entry(item('one'))], { askBack });
      openAsk(rootEl);
      rootEl.querySelector<HTMLButtonElement>('button.grimoire-inbox-ask-send')!.click();

      expect(askBack).not.toHaveBeenCalled();
      expect(rootEl.querySelector('.grimoire-inbox-ask [role="alert"]')?.textContent)
        .toBe('The question was not sent: Write a question of at most 2000 characters.');
    });

    it('closes the field on Escape without closing the card', () => {
      const { rootEl } = setup([entry(item('one'))]);
      const field = openAsk(rootEl);
      key(field, 'Escape');

      expect(rootEl.querySelector('.grimoire-inbox-card')).not.toBeNull();
      expect(rootEl.querySelector('textarea.grimoire-inbox-ask-field')).toBeNull();
      expect(rootEl.ownerDocument.activeElement).toBe(rootEl.querySelector('button.grimoire-inbox-ask-back'));
    });

    it('shows the questions and explanations in the card, and on the row what came last', () => {
      const asked = item('one', { clarifications: [{ by: 'person', text: 'What is fail fast?', at: 1 }] });
      const { rootEl, setEntries } = setup([entry(asked)]);

      expect(rootEl.querySelector('[data-item-id="one"] .grimoire-inbox-row-meta')?.textContent)
        .toContain('You asked the thread');

      setEntries([entry({
        ...asked,
        clarifications: [...asked.clarifications!, { by: 'thread', text: 'It stops at the first error.', at: 2 }],
      })]);
      expect(rootEl.querySelector('[data-item-id="one"] .grimoire-inbox-row-meta')?.textContent)
        .toContain('Explanation added');

      header(rootEl, 'one').click();
      const said = [...rootEl.querySelectorAll('.grimoire-inbox-clarification')]
        .map(el => [el.getAttribute('data-by'), el.textContent]);
      expect(said).toEqual([
        ['person', 'You askedWhat is fail fast?'],
        ['thread', 'PM · agent-bridge addedIt stops at the first error.'],
      ]);
    });

    it('carries focus and the caret in the question field over a redraw', () => {
      const { rootEl, panel } = setup([entry(item('one'))]);
      const field = openAsk(rootEl);
      field.value = 'Why not';
      field.dispatchEvent(new Event('input'));
      field.setSelectionRange(3, 3);

      panel.update();

      const again = rootEl.querySelector<HTMLTextAreaElement>('textarea.grimoire-inbox-ask-field')!;
      expect(rootEl.ownerDocument.activeElement).toBe(again);
      expect(again.value).toBe('Why not');
      expect(again.selectionStart).toBe(3);
    });
  });

  it('builds every control from a button or a textarea', () => {
    const { rootEl } = setup([entry(item('one')), entry(item('two', { kind: 'task', options: undefined, allowFreeform: false }))]);
    header(rootEl, 'one').click();

    const roleButtons = [...rootEl.querySelectorAll('[role="button"]')];
    expect(roleButtons).toEqual([]);
    const controls = [...rootEl.querySelectorAll('button, textarea, input, select, a')];
    expect(controls.length).toBeGreaterThan(4);
    expect(controls.filter(control => !['BUTTON', 'TEXTAREA'].includes(control.tagName))).toEqual([]);
    // A button inside a form would submit it; every one here says what it is.
    expect([...rootEl.querySelectorAll('button')].filter(button => button.type !== 'button')).toEqual([]);
    const textarea = rootEl.querySelector('textarea')!;
    expect(rootEl.querySelector(`label[for="${textarea.id}"]`)?.textContent).toBe('Or write an answer');
  });

  it('names each row by its kind and question, and draws the kind as a word', () => {
    const { rootEl } = setup([entry(item('one', { dueAt: '2026-12-01' }))]);

    expect(header(rootEl, 'one').getAttribute('aria-label')).toBe('New. Decision: Question one?');
    const meta = rootEl.querySelector('[data-item-id="one"] .grimoire-inbox-row-meta')!.textContent;
    expect(meta).toBe('Decision · PM · agent-bridge · Overdue since 2026-12-01');
  });

  it('counts what waits in a live region, in the heading and in each lane', () => {
    const { rootEl, setEntries } = setup([
      entry(item('one')),
      entry(item('two', { origin: { ...item('x').origin, projectId: 'p1' } })),
    ]);
    const count = rootEl.querySelector('.grimoire-inbox-count')!;

    expect(count.getAttribute('aria-live')).toBe('polite');
    expect(count.textContent).toBe('2 unanswered · 2 new');
    expect([...rootEl.querySelectorAll('.grimoire-inbox-lane-heading')].map(el => el.textContent))
      .toEqual(['Vault1 open', 'Alpha1 open']);

    setEntries([entry(item('one'))]);
    expect(rootEl.querySelector('.grimoire-inbox-count')).toBe(count);
    expect(count.textContent).toBe('1 unanswered · 1 new');

    header(rootEl, 'one').click();
    expect(count.textContent).toBe('1 unanswered');
  });

  it('right after the start says nothing is new, then counts what comes after it (T-083)', () => {
    const { rootEl, setEntries } = setup([entry(item('one')), entry(item('two'))], { startedAt: 100 });
    const count = rootEl.querySelector('.grimoire-inbox-count')!;
    const isUnread = (id: string) => rootEl.querySelector(`[data-item-id="${id}"]`)!.classList.contains('is-unread');

    // There before the start: the rows keep their dot, the heading has no "new".
    expect(count.textContent).toBe('2 unanswered');
    expect(isUnread('one')).toBe(true);

    setEntries([entry(item('one')), entry(item('two')), entry(item('three', { createdAt: 200 }))]);
    expect(count.textContent).toBe('3 unanswered · 1 new');

    setEntries([
      entry(item('one', { clarifications: [{ by: 'thread', text: 'B skips the retry.', at: 300 }] })),
      entry(item('two')),
      entry(item('three', { createdAt: 200 })),
    ]);
    expect(count.textContent).toBe('3 unanswered · 2 new');
  });

  it('opens a row in place, as a labelled group of choices, and moves focus to the first choice', () => {
    const { rootEl } = setup([entry(item('one'))]);

    header(rootEl, 'one').click();

    const card = rootEl.querySelector('.grimoire-inbox-card')!;
    expect(card.getAttribute('role')).toBe('group');
    expect(document.getElementById(card.getAttribute('aria-labelledby')!)?.textContent).toBe('Question one?');
    expect(header(rootEl, 'one').getAttribute('aria-expanded')).toBe('true');
    const group = card.querySelector('[role="radiogroup"]')!;
    const choices = [...group.querySelectorAll<HTMLButtonElement>('button[role="radio"]')];
    expect(choices.map(choice => choice.getAttribute('aria-checked'))).toEqual(['false', 'false']);
    expect(choices[0].textContent).toContain('Recommended');
    expect(choices[0].querySelector('.grimoire-inbox-opt-key')?.textContent).toBe('1');
    expect(document.activeElement).toBe(choices[0]);
    expect(card.querySelector('.grimoire-inbox-hints')?.textContent).toBe('↑↓ navigate · 1–6 choose · ⏎ send · esc close');
  });

  it('chooses by number and by arrow, and sends on Enter', async () => {
    const { rootEl, deps } = setup([entry(item('one')), entry(item('two', { createdAt: 1 }))]);
    header(rootEl, 'one').click();
    const choices = () => [...rootEl.querySelectorAll<HTMLButtonElement>('.grimoire-inbox-card button[role="radio"]')];

    key(document.activeElement!, '2');
    expect(choices().map(choice => choice.getAttribute('aria-checked'))).toEqual(['false', 'true']);
    key(document.activeElement!, 'ArrowUp');
    expect(choices().map(choice => choice.getAttribute('aria-checked'))).toEqual(['true', 'false']);
    expect(document.activeElement).toBe(choices()[0]);
    expect(deps.answer).not.toHaveBeenCalled();

    key(document.activeElement!, 'Enter');
    await flush();

    expect(deps.answer).toHaveBeenCalledWith('one', { optionId: 'a' });
    // Focus goes to the next open row, never to the body.
    expect(document.activeElement).toBe(header(rootEl, 'two'));
  });

  it.each([
    ['first', 'one', 'two'],
    ['middle', 'two', 'three'],
    ['last', 'three', null],
  ])('after answering the %s open row, focus moves forward, never back to the top', async (_where, answered, next) => {
    const { rootEl, deps } = setup([
      entry(item('one')),
      entry(item('two', { createdAt: 1 })),
      entry(item('three', { createdAt: 2 })),
    ]);
    header(rootEl, answered).click();

    key(document.activeElement!, 'Enter');
    await flush();

    expect(deps.answer).toHaveBeenCalledWith(answered, { optionId: 'a' });
    expect(document.activeElement).toBe(next ? header(rootEl, next) : rootEl.querySelector('.grimoire-inbox-heading'));
  });

  it('keeps focus, caret and draft in the field when another item changes while typing', () => {
    const one = entry(item('one'));
    const { rootEl, setEntries } = setup([one]);
    header(rootEl, 'one').click();
    const textarea = rootEl.querySelector('textarea')!;
    textarea.focus();
    textarea.value = 'half typed';
    textarea.dispatchEvent(new Event('input'));
    textarea.setSelectionRange(4, 4);

    // Another thread asks something: the store changes and the view redraws.
    setEntries([one, entry(item('two', { createdAt: 1 }))]);

    const redrawn = rootEl.querySelector('textarea')!;
    expect(redrawn).not.toBe(textarea);
    expect(document.activeElement).toBe(redrawn);
    expect(redrawn.value).toBe('half typed');
    expect([redrawn.selectionStart, redrawn.selectionEnd]).toEqual([4, 4]);
  });

  it('keeps focus on the same choice when the view redraws', () => {
    const one = entry(item('one'));
    const { rootEl, setEntries } = setup([one]);
    header(rootEl, 'one').click();
    key(document.activeElement!, '2');

    setEntries([one, entry(item('two', { createdAt: 1 }))]);

    const choices = [...rootEl.querySelectorAll<HTMLButtonElement>('.grimoire-inbox-card button[role="radio"]')];
    expect(document.activeElement).toBe(choices[1]);
    expect(choices[1].getAttribute('aria-checked')).toBe('true');
  });

  it('keeps focus on a row that stays, and on the heading when the focused row goes', () => {
    const one = entry(item('one'));
    const two = entry(item('two', { createdAt: 1 }));
    const { rootEl, setEntries } = setup([one, two]);
    header(rootEl, 'two').focus();

    setEntries([one, two, entry(item('three', { createdAt: 2 }))]);
    expect(document.activeElement).toBe(header(rootEl, 'two'));

    setEntries([one]);
    expect(document.activeElement).toBe(rootEl.querySelector('.grimoire-inbox-heading'));
  });

  it('does not take focus when it was outside the view', () => {
    const outside = document.createElement('input');
    document.body.appendChild(outside);
    const { setEntries } = setup([entry(item('one'))]);
    outside.focus();

    setEntries([entry(item('one')), entry(item('two', { createdAt: 1 }))]);

    expect(document.activeElement).toBe(outside);
  });

  it('shows Mod+Enter in the key hints while the text field has focus', () => {
    const { rootEl } = setup([entry(item('one'))]);
    header(rootEl, 'one').click();
    const hints = () => rootEl.querySelector('.grimoire-inbox-hints')!.textContent;
    expect(hints()).toBe('↑↓ navigate · 1–6 choose · ⏎ send · esc close');

    rootEl.querySelector('textarea')!.focus();
    // The test mock says macOS.
    expect(hints()).toBe('⌘⏎ send · ⏎ new line · esc close');

    rootEl.querySelector<HTMLButtonElement>('.grimoire-inbox-card button[role="radio"]')!.focus();
    expect(hints()).toBe('↑↓ navigate · 1–6 choose · ⏎ send · esc close');
  });

  it('does not send when a choice is pressed with the mouse', () => {
    const { rootEl, deps } = setup([entry(item('one'))]);
    header(rootEl, 'one').click();

    rootEl.querySelectorAll<HTMLButtonElement>('.grimoire-inbox-card button[role="radio"]')[1].click();

    expect(deps.answer).not.toHaveBeenCalled();
    expect(rootEl.querySelectorAll('.grimoire-inbox-card button[role="radio"]')[1].getAttribute('aria-checked')).toBe('true');
  });

  it('sends a choice together with a written note, and then says the answer is waiting to go to the thread', async () => {
    const { rootEl, deps } = setup([entry(item('one'))]);
    header(rootEl, 'one').click();
    rootEl.querySelectorAll<HTMLButtonElement>('.grimoire-inbox-card button[role="radio"]')[1].click();
    const textarea = rootEl.querySelector('textarea')!;
    textarea.value = 'but log it';
    textarea.dispatchEvent(new Event('input'));

    rootEl.querySelector<HTMLButtonElement>('.grimoire-inbox-card button.grimoire-primary-action')!.click();
    await flush();

    expect(deps.answer).toHaveBeenCalledWith('one', { optionId: 'b', text: 'but log it' });
    const row = rootEl.querySelector('[data-item-id="one"]')!;
    expect(row.querySelector('.grimoire-inbox-row-meta')?.textContent).toContain('Waiting to be sent to PM · agent-bridge');
    expect(row.querySelector('.grimoire-inbox-row-answer')?.textContent).toBe('Chosen: Fail fast · Written: but log it');
    // No open row is left, so focus lands on the heading.
    expect(document.activeElement).toBe(rootEl.querySelector('.grimoire-inbox-heading'));
  });

  it('sends from the text field with Mod+Enter and keeps typed digits as text', async () => {
    const { rootEl, deps } = setup([entry(item('one', { options: [], allowFreeform: true }))]);
    header(rootEl, 'one').click();
    const textarea = rootEl.querySelector('textarea')!;
    expect(document.activeElement).toBe(textarea);

    key(textarea, '1');
    textarea.value = 'Use 3 retries';
    textarea.dispatchEvent(new Event('input'));
    key(textarea, 'Enter');
    expect(deps.answer).not.toHaveBeenCalled();
    key(textarea, 'Enter', { ctrlKey: true });
    await flush();

    expect(deps.answer).toHaveBeenCalledWith('one', { text: 'Use 3 retries' });
    expect(rootEl.querySelector('label')).toBeNull();
  });

  it('asks for a choice or text instead of sending nothing', () => {
    const { rootEl, deps } = setup([entry(item('one'))]);
    header(rootEl, 'one').click();

    rootEl.querySelector<HTMLButtonElement>('.grimoire-inbox-card button.grimoire-primary-action')!.click();

    expect(deps.answer).not.toHaveBeenCalled();
    expect(rootEl.querySelector('.grimoire-inbox-error')?.textContent).toBe('Choose an option or write an answer.');
  });

  it('keeps the card and the draft when saving fails, and says why', async () => {
    const { rootEl } = setup([entry(item('one'))], {
      answer: jest.fn(async () => ({ ok: false as const, message: 'disk full' })),
    });
    header(rootEl, 'one').click();
    const textarea = rootEl.querySelector('textarea')!;
    textarea.value = 'later';
    textarea.dispatchEvent(new Event('input'));

    rootEl.querySelector<HTMLButtonElement>('.grimoire-inbox-card button.grimoire-primary-action')!.click();
    await flush();

    expect(rootEl.querySelector('.grimoire-inbox-error')?.textContent).toBe('The answer was not saved: disk full');
    expect(rootEl.querySelector('textarea')?.value).toBe('later');
    expect(rootEl.querySelector<HTMLButtonElement>('button.grimoire-primary-action')?.disabled).toBe(false);
  });

  it('offers one filled action, and "Not needed" as a plain button that dismisses', async () => {
    const { rootEl, deps } = setup([entry(item('one'))]);
    header(rootEl, 'one').click();

    const filled = rootEl.querySelectorAll('.grimoire-inbox-card .grimoire-primary-action, .grimoire-inbox-card .mod-cta');
    expect(filled).toHaveLength(1);
    expect(filled[0].textContent).toBe('Send answer');
    const dismiss = rootEl.querySelector<HTMLButtonElement>('.grimoire-inbox-card .grimoire-inbox-dismiss')!;
    expect(dismiss.textContent).toBe('Not needed');
    dismiss.click();
    await flush();

    expect(deps.dismiss).toHaveBeenCalledWith('one');
  });

  it('draws a task with its note field and Mark done', async () => {
    const { rootEl, deps } = setup([entry(item('one', { kind: 'task', options: undefined, allowFreeform: false }))]);
    header(rootEl, 'one').click();

    expect(rootEl.querySelector('[role="radiogroup"]')).toBeNull();
    const textarea = rootEl.querySelector('textarea')!;
    expect(rootEl.querySelector(`label[for="${textarea.id}"]`)?.textContent).toBe('Note (optional)');
    // Focus starts in the note, where Enter is a new line.
    expect(document.activeElement).toBe(textarea);
    expect(rootEl.querySelector('.grimoire-inbox-hints')?.textContent).toBe('⌘⏎ mark done · ⏎ new line · esc close');
    rootEl.querySelector<HTMLButtonElement>('button.grimoire-primary-action')!.focus();
    expect(rootEl.querySelector('.grimoire-inbox-hints')?.textContent).toBe('⏎ mark done · esc close');
    rootEl.querySelector<HTMLButtonElement>('button.grimoire-primary-action')!.click();
    await flush();

    expect(deps.answer).toHaveBeenCalledWith('one', {});
  });

  it('closes on Escape and gives focus back to the row', () => {
    const { rootEl } = setup([entry(item('one'))]);
    header(rootEl, 'one').click();

    key(document.activeElement!, 'Escape');

    expect(rootEl.querySelector('.grimoire-inbox-card')).toBeNull();
    expect(document.activeElement).toBe(header(rootEl, 'one'));
    expect(header(rootEl, 'one').getAttribute('aria-expanded')).toBe('false');
  });

  it('marks a row read once it has been opened, in memory', () => {
    const { rootEl, deps } = setup([entry(item('one'))]);
    expect(rootEl.querySelector('[data-item-id="one"]')?.classList.contains('is-unread')).toBe(true);

    header(rootEl, 'one').click();

    expect(deps.seen.has('one')).toBe(true);
    expect(rootEl.querySelector('[data-item-id="one"]')?.classList.contains('is-unread')).toBe(false);
  });

  it('opens linked notes, and draws a link that no longer resolves as plain text', () => {
    const { rootEl, deps } = setup([entry(item('one', { detail: '**why**', links: ['Notes/a.md#Heading', 'Gone/b.md'] }))]);
    header(rootEl, 'one').click();

    expect(rootEl.querySelector('.grimoire-inbox-detail')?.textContent).toBe('**why**');
    const links = [...rootEl.querySelectorAll('.grimoire-inbox-link')];
    expect(links.map(link => link.tagName)).toEqual(['BUTTON', 'SPAN']);
    (links[0] as HTMLButtonElement).click();
    expect(deps.openLink).toHaveBeenCalledWith('Notes/a.md#Heading');
  });

  it('keeps finished items behind one button', () => {
    const { rootEl } = setup([
      entry(item('open')),
      entry(item('gone', { status: 'withdrawn', withdrawn: { at: 1, by: 'thread' } })),
    ]);
    expect(rootEl.querySelector('[data-item-id="gone"]')).toBeNull();

    const toggle = rootEl.querySelector<HTMLButtonElement>('.grimoire-inbox-toggle')!;
    expect(toggle.textContent).toBe('Show 1 finished');
    expect(toggle.getAttribute('aria-pressed')).toBe('false');
    toggle.click();

    expect(rootEl.querySelector('[data-item-id="gone"] .grimoire-inbox-row-meta')?.textContent)
      .toContain('Withdrawn by the thread');
    // A finished row is not a control: there is nothing left to do with it.
    expect(rootEl.querySelector('[data-item-id="gone"] button')).toBeNull();
  });

  it('reports unreadable and set-aside files once, until dismissed', () => {
    const { rootEl, deps, setProblems } = setup([]);
    setProblems([
      { path: '.grimoire/inbox/x.json', reason: 'future' },
      { path: '.grimoire/inbox-quarantine/y.json', reason: 'quarantined' },
    ]);

    const report = rootEl.querySelector('.grimoire-inbox-problems')!;
    expect(report.getAttribute('role')).toBe('status');
    expect(report.textContent).toContain('2 inbox file(s) need a look');
    expect(report.textContent).toContain('.grimoire/inbox/x.json: written by a newer Grimoire, left alone');
    expect(report.textContent).toContain('.grimoire/inbox-quarantine/y.json: empty, moved aside');
    report.querySelector<HTMLButtonElement>('button')!.click();

    expect(deps.dismissProblems).toHaveBeenCalled();
    expect(rootEl.querySelector('.grimoire-inbox-problems')).toBeNull();
  });

  it('says when nothing waits, when the inbox is off, and when it could not be read', () => {
    const empty = setup([]);
    expect(empty.rootEl.querySelector('.grimoire-inbox-note')?.textContent).toBe('Nothing is waiting for you.');

    const off = setup([entry(item('one'))], { isEnabled: () => false });
    expect(off.rootEl.querySelector('.grimoire-inbox-note')?.textContent).toContain('Human inbox is turned off');
    expect(off.rootEl.querySelector('[data-item-id="one"]')).not.toBeNull();

    const broken = setup([], { isReady: () => false });
    expect(broken.rootEl.querySelector('.grimoire-inbox-note')?.textContent).toContain('could not be read');
  });

  it('shows permanently failed registrations separately from open items and wires Retry and Discard buttons', async () => {
    const retryFailedRegistration = jest.fn(async () => ({ ok: true as const }));
    const discardFailedRegistration = jest.fn(async () => ({ ok: true as const }));
    const { rootEl } = setup([], {
      getFailedRegistrations: () => [{
        id: 'pending_4xx_1',
        question: 'Approve production deploy?',
        threadTitle: 'Developer · T-005',
        errorCode: 'VALIDATION_ERROR',
        errorMessage: 'Invalid item payload',
        failedAt: 1700000005555,
      }],
      retryFailedRegistration,
      discardFailedRegistration,
    });

    // Not rendered as a normal open row
    expect(rootEl.querySelector('[data-item-id="pending_4xx_1"]')).toBeNull();
    expect(rootEl.querySelector('.grimoire-inbox-note')).toBeNull();

    const block = rootEl.querySelector('.grimoire-inbox-failed-registrations')!;
    expect(block).not.toBeNull();
    expect(block.getAttribute('role')).toBe('status');
    expect(block.textContent).toContain('Approve production deploy?');
    expect(block.textContent).toContain('VALIDATION_ERROR: Invalid item payload');

    const retryBtn = block.querySelector<HTMLButtonElement>('button.grimoire-inbox-failed-reg-retry')!;
    const discardBtn = block.querySelector<HTMLButtonElement>('button.grimoire-inbox-failed-reg-discard')!;
    expect(retryBtn.getAttribute('aria-label')).toContain('Approve production deploy?');
    expect(discardBtn.getAttribute('aria-label')).toContain('Approve production deploy?');

    retryBtn.click();
    await flush();
    expect(retryFailedRegistration).toHaveBeenCalledWith('pending_4xx_1');

    discardBtn.click();
    await flush();
    expect(discardFailedRegistration).toHaveBeenCalledWith('pending_4xx_1');
  });

  describe('an explanation makes the row unread (docs/inbox-design.md §6.7, T-078)', () => {
    const asked = item('one', { clarifications: [{ by: 'person', text: 'What is fail fast?', at: 900 }] });
    const explained = {
      ...asked,
      clarifications: [...asked.clarifications!, { by: 'thread' as const, text: 'It stops at the first error.', at: 2000 }],
    };
    const isUnread = (rootEl: HTMLElement) => rootEl.querySelector('[data-item-id="one"]')!.classList.contains('is-unread');

    it('marks the row unread and counts it when the thread explains, and read again once opened', () => {
      const { rootEl, deps, setEntries } = setup([entry(asked)], { seen: new Map([['one', 950]]), now: () => 3000 });
      expect(isUnread(rootEl)).toBe(false);

      setEntries([entry(explained)]);

      expect(isUnread(rootEl)).toBe(true);
      expect(rootEl.querySelector('.grimoire-inbox-count')?.textContent).toBe('1 unanswered · 1 new');
      expect(header(rootEl, 'one').getAttribute('aria-label')).toMatch(/^New\./);

      header(rootEl, 'one').click();

      expect(deps.seen.get('one')).toBe(3000);
      expect(isUnread(rootEl)).toBe(false);
      expect(rootEl.querySelector('.grimoire-inbox-count')?.textContent).toBe('1 unanswered');
    });

    it('does not mark the row unread for the person\'s own question', () => {
      const { rootEl, setEntries } = setup([entry(item('one'))], { seen: new Map([['one', 500]]) });
      setEntries([entry(asked)]);
      expect(isUnread(rootEl)).toBe(false);
      expect(rootEl.querySelector('.grimoire-inbox-count')?.textContent).toBe('1 unanswered');
    });

    it('marks an open card read again when the person works in it', () => {
      const { rootEl, deps, setEntries } = setup([entry(asked)], { now: () => 1000 });
      header(rootEl, 'one').click();
      setEntries([entry(explained)]);
      expect(isUnread(rootEl)).toBe(true);
      expect(rootEl.querySelector('.grimoire-inbox-card')).not.toBeNull();

      // Focus put back by the redraw is not reading; moving within the card is.
      deps.now = () => 3000;
      rootEl.querySelectorAll<HTMLElement>('.grimoire-inbox-card button[role="radio"]')[1].focus();

      expect(deps.seen.get('one')).toBe(3000);
      expect(isUnread(rootEl)).toBe(false);
      expect(rootEl.querySelector('.grimoire-inbox-card')).not.toBeNull();
    });

    it('marks an open card read when the person closes it from its header (T-083)', () => {
      const { rootEl, deps, setEntries } = setup([entry(asked)], { now: () => 1000 });
      header(rootEl, 'one').click();
      setEntries([entry(explained)]);
      expect(isUnread(rootEl)).toBe(true);

      deps.now = () => 3000;
      header(rootEl, 'one').click();

      expect(rootEl.querySelector('.grimoire-inbox-card')).toBeNull();
      expect(deps.seen.get('one')).toBe(3000);
      expect(isUnread(rootEl)).toBe(false);
      expect(rootEl.querySelector('.grimoire-inbox-count')?.textContent).toBe('1 unanswered');
    });

    it('leaves held answers and Send N as they were (§6.6)', () => {
      const dev = { conversationId: 'dev', providerId: 'claude', threadTitle: 'Developer' };
      const heldAnswer = item('h1', {
        status: 'answered',
        answer: { optionId: 'a', answeredAt: 5 },
        delivery: { state: 'pending', attempts: 0, lastAttemptAt: 0, deliveredAt: 0, held: true },
        origin: dev,
      });
      const { rootEl, deps, setEntries } = setup([entry(heldAnswer), entry({ ...asked, origin: dev })], { seen: new Map([['one', 950]]) });
      setEntries([entry(heldAnswer), entry({ ...explained, origin: dev })]);

      expect(rootEl.querySelector('.grimoire-inbox-held-label')?.textContent).toBe('Developer: 1 not sent yet');
      expect(rootEl.querySelector('[data-item-id="h1"] button.grimoire-inbox-send-now')).not.toBeNull();
      expect(deps.sendHeld).not.toHaveBeenCalled();
      expect(deps.sendNow).not.toHaveBeenCalled();
    });
  });

  describe('wordstation connection banner and manual switch to built-in (D3)', () => {
    beforeEach(() => setLocale('en'));

    it('renders the disconnected banner with URL, reason, pending count, and both actions', () => {
      const switchToLocalBackend = jest.fn(async () => ({ ok: true as const }));
      const reconnectBackend = jest.fn(async () => ({ ok: true as const }));
      const { rootEl } = setup([], {
        getConnectionStatus: () => ({
          backend: 'wordstation',
          state: 'disconnected',
          targetUrl: 'http://127.0.0.1:3840',
          reason: 'connect ECONNREFUSED 127.0.0.1:3840',
          pendingOutboxCount: 2,
        }),
        reconnectBackend,
        switchToLocalBackend,
      });

      const banner = rootEl.querySelector('.grimoire-inbox-connection-banner');
      expect(banner).not.toBeNull();
      expect(banner?.textContent).toContain('Wordstation inbox disconnected');
      expect(banner?.textContent).toContain('http://127.0.0.1:3840');
      expect(banner?.textContent).toContain('connect ECONNREFUSED 127.0.0.1:3840');
      expect(banner?.textContent).toContain('2 unsent item(s) waiting in queue');
      expect(banner?.textContent).toContain('does not automatically sync');
      expect(rootEl.querySelector('button.grimoire-inbox-connection-reconnect')).not.toBeNull();
      expect(rootEl.querySelector('button.grimoire-inbox-connection-switch-local')).not.toBeNull();
      // Never switches automatically when disconnected.
      expect(switchToLocalBackend).not.toHaveBeenCalled();
      expect(reconnectBackend).not.toHaveBeenCalled();
    });

    it('hides the banner when connected, connecting, or using the built-in local backend', () => {
      const connected = setup([], {
        getConnectionStatus: () => ({
          backend: 'wordstation',
          state: 'connected',
          targetUrl: 'http://127.0.0.1:3840',
        }),
      });
      expect(connected.rootEl.querySelector('.grimoire-inbox-connection-banner')).toBeNull();

      const local = setup([], {
        getConnectionStatus: () => ({
          backend: 'local',
          state: 'connected',
        }),
      });
      expect(local.rootEl.querySelector('.grimoire-inbox-connection-banner')).toBeNull();

      const absent = setup([]);
      expect(absent.rootEl.querySelector('.grimoire-inbox-connection-banner')).toBeNull();
    });

    it('prevents double-click on Reconnect and displays failure reason without switching backend', async () => {
      let resolveReconnect!: (res: { ok: true } | { ok: false; message: string }) => void;
      const reconnectBackend = jest.fn(
        () => new Promise<{ ok: true } | { ok: false; message: string }>(resolve => {
          resolveReconnect = resolve;
        }),
      );
      const switchToLocalBackend = jest.fn(async () => ({ ok: true as const }));
      const { rootEl } = setup([], {
        getConnectionStatus: () => ({
          backend: 'wordstation',
          state: 'disconnected',
          targetUrl: 'http://127.0.0.1:3840',
          reason: 'Server down',
        }),
        reconnectBackend,
        switchToLocalBackend,
      });

      const btn = rootEl.querySelector<HTMLButtonElement>('button.grimoire-inbox-connection-reconnect')!;
      btn.click();
      // Second click while in flight is ignored and both buttons are disabled.
      const btnAfterFirstClick = rootEl.querySelector<HTMLButtonElement>('button.grimoire-inbox-connection-reconnect')!;
      const switchBtnWhileBusy = rootEl.querySelector<HTMLButtonElement>('button.grimoire-inbox-connection-switch-local')!;
      expect(btnAfterFirstClick.disabled).toBe(true);
      expect(switchBtnWhileBusy.disabled).toBe(true);
      btnAfterFirstClick.click();
      expect(reconnectBackend).toHaveBeenCalledTimes(1);

      resolveReconnect({ ok: false, message: 'Still unreachable' });
      await flush();

      expect(rootEl.querySelector('.grimoire-inbox-connection-banner .grimoire-inbox-error')?.textContent)
        .toBe('Still unreachable');
      expect(switchToLocalBackend).not.toHaveBeenCalled();
    });

    it('calls switchToLocalBackend on explicit click, prevents double-click, and shows switched notice', async () => {
      let backend: 'wordstation' | 'local' = 'wordstation';
      let resolveSwitch!: () => void;
      const switchToLocalBackend = jest.fn(async () => {
        await new Promise<void>(resolve => { resolveSwitch = resolve; });
        backend = 'local';
        return { ok: true as const };
      });
      const { rootEl } = setup([], {
        getConnectionStatus: () => (backend === 'wordstation'
          ? {
            backend: 'wordstation',
            state: 'disconnected',
            targetUrl: 'http://127.0.0.1:3840',
            reason: 'Server down',
          }
          : null),
        reconnectBackend: jest.fn(async () => ({ ok: true as const })),
        switchToLocalBackend,
      });

      const switchBtn = rootEl.querySelector<HTMLButtonElement>('button.grimoire-inbox-connection-switch-local')!;
      switchBtn.click();
      const switchBtnBusy = rootEl.querySelector<HTMLButtonElement>('button.grimoire-inbox-connection-switch-local')!;
      expect(switchBtnBusy.disabled).toBe(true);
      switchBtnBusy.click();
      expect(switchToLocalBackend).toHaveBeenCalledTimes(1);

      resolveSwitch();
      await flush();

      expect(rootEl.querySelector('.grimoire-inbox-connection-banner')).toBeNull();
      const notice = rootEl.querySelector('.grimoire-inbox-switched-notice');
      expect(notice?.textContent).toContain('Switched back to the built-in inbox');
      expect(notice?.textContent).toContain('not synced automatically');

      rootEl.querySelector<HTMLButtonElement>('button.grimoire-inbox-switched-dismiss')!.click();
      expect(rootEl.querySelector('.grimoire-inbox-switched-notice')).toBeNull();
    });

    it('clears stale manual reconnect error once the connection recovers', async () => {
      let state: 'disconnected' | 'connected' = 'disconnected';
      const { panel, rootEl } = setup([], {
        getConnectionStatus: () => ({
          backend: 'wordstation',
          state,
          targetUrl: 'http://127.0.0.1:3840',
          ...(state === 'disconnected' ? { reason: 'Server down' } : {}),
        }),
        reconnectBackend: jest.fn(async () => ({ ok: false as const, message: 'Still unreachable' })),
        switchToLocalBackend: jest.fn(async () => ({ ok: true as const })),
      });

      rootEl.querySelector<HTMLButtonElement>('button.grimoire-inbox-connection-reconnect')!.click();
      await flush();
      expect(rootEl.querySelector('.grimoire-inbox-connection-banner .grimoire-inbox-error')?.textContent)
        .toBe('Still unreachable');

      // Connection recovers (e.g. via automatic SSE reconnect).
      state = 'connected';
      panel.update();
      expect(rootEl.querySelector('.grimoire-inbox-connection-banner')).toBeNull();

      // Disconnects again later: the previous manual reconnect error must not reappear.
      state = 'disconnected';
      panel.update();
      expect(rootEl.querySelector('.grimoire-inbox-connection-banner')).not.toBeNull();
      expect(rootEl.querySelector('.grimoire-inbox-connection-banner .grimoire-inbox-error')).toBeNull();
    });

    it('sanitizes query parameters and fragments from the disconnected banner targetUrl', () => {
      const { rootEl } = setup([], {
        getConnectionStatus: () => ({
          backend: 'wordstation',
          state: 'disconnected',
          targetUrl: 'http://127.0.0.1:3840/?api_key=secret_query_val#secret_hash_val',
          reason: 'Wordstation server URL must not contain query parameters or fragments.',
        }),
      });

      const urlEl = rootEl.querySelector('.grimoire-inbox-connection-url');
      expect(urlEl).not.toBeNull();
      const text = urlEl?.textContent ?? '';
      expect(text).toContain('http://127.0.0.1:3840');
      expect(text).not.toContain('secret_query_val');
      expect(text).not.toContain('secret_hash_val');
      expect(text).not.toContain('api_key');
      expect(text).not.toContain('?');
      expect(text).not.toContain('#');
    });
  });
});
