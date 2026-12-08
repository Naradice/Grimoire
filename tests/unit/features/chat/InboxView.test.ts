import { inboxSendActions } from '@/features/chat/InboxView';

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
});
