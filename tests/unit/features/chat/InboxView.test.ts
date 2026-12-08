import { inboxAskBackAction, inboxSendActions } from '@/features/chat/InboxView';
import { setLocale } from '@/i18n/i18n';

/** A promise and the function that resolves it. */
function deferred(): { promise: Promise<void>; resolve: () => void } {
  let resolve!: () => void;
  const promise = new Promise<void>(done => { resolve = done; });
  return { promise, resolve };
}

async function isSettled(promise: Promise<unknown>): Promise<boolean> {
  let settled = false;
  void promise.then(() => { settled = true; });
  await new Promise(resolve => setTimeout(resolve, 0));
  return settled;
}

describe('the Inbox view\'s Send now and Send N (docs/inbox-design.md §6.6)', () => {
  // The panel keeps the button disabled until the action resolves. An action
  // that resolved at once left it enabled while the answer was on its way.
  it('resolve when the delivery does, not before', async () => {
    const one = deferred();
    const held = deferred();
    const plugin = {
      deliverInboxItem: jest.fn(() => one.promise),
      sendHeldInboxAnswers: jest.fn(() => held.promise),
    };
    const actions = inboxSendActions(plugin);

    const now = actions.sendNow('item-1');
    const all = actions.sendHeld('conv-dev');

    expect(plugin.deliverInboxItem).toHaveBeenCalledWith('item-1');
    expect(plugin.sendHeldInboxAnswers).toHaveBeenCalledWith('conv-dev');
    expect(await isSettled(now)).toBe(false);
    expect(await isSettled(all)).toBe(false);

    one.resolve();
    held.resolve();
    await expect(now).resolves.toEqual({ ok: true });
    await expect(all).resolves.toEqual({ ok: true });
  });

  // Neither rejects today (main.ts catches); one that did must still give the
  // button back rather than end as an unhandled rejection (QA T-038).
  it('resolve with the reason when the delivery rejects', async () => {
    const plugin = {
      deliverInboxItem: jest.fn(() => Promise.reject(new Error('gone wrong'))),
      sendHeldInboxAnswers: jest.fn(() => Promise.reject(new Error('also wrong'))),
    };
    const actions = inboxSendActions(plugin);

    await expect(actions.sendNow('item-1')).resolves.toEqual({ ok: false, message: 'gone wrong' });
    await expect(actions.sendHeld('conv-dev')).resolves.toEqual({ ok: false, message: 'also wrong' });
  });
});

describe('the Inbox view\'s Ask back (docs/inbox-design.md §6.7)', () => {
  beforeEach(() => setLocale('en'));

  it('says in words why a question did not go, naming the provider when it is off', async () => {
    const outcomes = [
      { ok: true as const },
      { ok: false as const, reason: 'gone' as const },
      { ok: false as const, reason: 'provider-off' as const },
      { ok: false as const, reason: 'no-tab' as const },
    ];
    const plugin = {
      askBackInboxItem: jest.fn(async () => outcomes.shift()!),
      inbox: { get: () => ({ origin: { providerId: 'claude' } }) },
    };
    const { askBack } = inboxAskBackAction(plugin as never, id => (id === 'claude' ? 'Claude' : id));

    await expect(askBack('item-1', 'Why?')).resolves.toEqual({ ok: true });
    expect(plugin.askBackInboxItem).toHaveBeenCalledWith('item-1', 'Why?');
    await expect(askBack('item-1', 'Why?')).resolves.toEqual({ ok: false, message: 'The conversation is gone.' });
    await expect(askBack('item-1', 'Why?')).resolves.toEqual({ ok: false, message: 'Claude is turned off in settings.' });
    await expect(askBack('item-1', 'Why?'))
      .resolves.toEqual({ ok: false, message: 'The conversation could not be opened in a tab.' });
  });
});
