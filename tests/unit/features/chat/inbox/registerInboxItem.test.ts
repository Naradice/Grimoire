import { createDurableInMemoryVaultAdapter } from '@test/helpers/inMemoryVaultAdapter';

import { VaultDurableStorage } from '@/app/storage/VaultDurableStorage';
import { InboxStore } from '@/core/inbox/InboxStore';
import {
  childInboxReaderFor,
  humanAskerFor,
  inboxOriginOf,
} from '@/features/chat/inbox/registerInboxItem';

async function setup(options: { enabled?: boolean; role?: unknown; loaded?: boolean } = {}) {
  const adapter = createDurableInMemoryVaultAdapter();
  const inbox = new InboxStore(new VaultDurableStorage(adapter));
  if (options.loaded !== false) await inbox.load();
  const plugin = {
    settings: { ...(options.enabled === undefined ? {} : { humanInboxEnabled: options.enabled }) },
    inbox,
    getConversationSync: (id: string) => (id === 'conv-dev' ? { id, title: 'Developer · T-004' } : null),
  };
  const tab = {
    id: 'tab-1',
    providerId: 'claude',
    projectId: 'project-1',
    conversationId: 'conv-dev',
    state: { currentConversationId: 'conv-dev' },
    ...(options.role === undefined ? {} : { role: options.role }),
  };
  return { plugin, tab, inbox, adapter };
}

describe('the host half of ask_human', () => {
  it('records the origin of the asking thread, with its parent from role.parent', async () => {
    const { plugin, tab } = await setup({
      role: { notePath: 'Roles/Developer.md', parent: { conversationId: 'conv-pm' } },
    });

    expect(inboxOriginOf(plugin as never, tab as never)).toEqual({
      conversationId: 'conv-dev',
      providerId: 'claude',
      projectId: 'project-1',
      threadTitle: 'Developer · T-004',
      roleNotePath: 'Roles/Developer.md',
      parentConversationId: 'conv-pm',
    });
  });

  it('leaves the parent out when no thread started this one', async () => {
    const { plugin, tab } = await setup({ role: { notePath: 'Roles/PM.md' } });

    const origin = inboxOriginOf(plugin as never, tab as never);

    expect(origin).not.toHaveProperty('parentConversationId');
    expect(origin).toMatchObject({ roleNotePath: 'Roles/PM.md' });
  });

  it('is offered to every thread while the setting is on (the default), role or not', async () => {
    const { plugin, tab } = await setup();
    expect(humanAskerFor(plugin as never, tab as never)).not.toBeNull();

    const off = await setup({ enabled: false });
    expect(humanAskerFor(off.plugin as never, off.tab as never)).toBeNull();
  });

  it('registers an item from the tab into the store with the tab as its origin', async () => {
    const { plugin, tab, inbox } = await setup({
      role: { notePath: 'Roles/Developer.md', parent: { conversationId: 'conv-pm' } },
    });
    const asker = humanAskerFor(plugin as never, tab as never)!;

    const outcome = await asker.ask({ kind: 'task', question: 'Log in to the dashboard' });

    expect(outcome).toMatchObject({ ok: true, duplicate: false });
    expect(inbox.entries()[0].item.origin).toMatchObject({ conversationId: 'conv-dev', parentConversationId: 'conv-pm' });
    await expect(asker.withdraw(outcome.ok ? outcome.id : '')).resolves.toMatchObject({ ok: true });
  });

  it('lets what is held for the thread go once it withdraws an item (docs/inbox-design.md §6.6)', async () => {
    const { plugin, tab } = await setup();
    const sendHeld = jest.fn(async () => undefined);
    const host = { ...plugin, sendHeldInboxAnswersIfAllAnswered: sendHeld };
    const asker = humanAskerFor(host as never, tab as never)!;
    const outcome = await asker.ask({ kind: 'task', question: 'Log in to the dashboard' });

    await asker.withdraw('no-such-item');
    expect(sendHeld).not.toHaveBeenCalled();

    await asker.withdraw(outcome.ok ? outcome.id : '');
    expect(sendHeld).toHaveBeenCalledWith('conv-dev');
  });

  it('adds the thread\'s explanation to its own open item, which stays open (§6.7)', async () => {
    const { plugin, tab, inbox } = await setup();
    const sendHeld = jest.fn(async () => undefined);
    const asker = humanAskerFor({ ...plugin, sendHeldInboxAnswersIfAllAnswered: sendHeld } as never, tab as never)!;
    const outcome = await asker.ask({ kind: 'decision', question: 'Which?', options: [{ label: 'A' }, { label: 'B' }] });
    const id = outcome.ok ? outcome.id : '';

    await expect(asker.clarify(id, 'B skips the retry.')).resolves.toEqual({ ok: true, id });

    expect(inbox.get(id)).toMatchObject({ status: 'open', clarifications: [{ by: 'thread', text: 'B skips the retry.' }] });
    // Nothing closed, so nothing held is sent.
    expect(sendHeld).not.toHaveBeenCalled();
  });

  it('keeps what is held for the thread held when it explains another item (§6.6, T-078)', async () => {
    const { plugin, tab, inbox } = await setup();
    const sendHeld = jest.fn(async () => undefined);
    const asker = humanAskerFor({ ...plugin, sendHeldInboxAnswersIfAllAnswered: sendHeld } as never, tab as never)!;
    const first = await asker.ask({ kind: 'task', question: 'Log in to the dashboard' });
    const second = await asker.ask({ kind: 'decision', question: 'Which?', options: [{ label: 'A' }, { label: 'B' }] });
    const heldId = first.ok ? first.id : '';
    const openId = second.ok ? second.id : '';
    await inbox.answer(heldId, { text: 'done' });

    await asker.clarify(openId, 'B skips the retry.');

    expect(inbox.get(heldId)?.delivery).toMatchObject({ state: 'pending', held: true });
    expect(sendHeld).not.toHaveBeenCalled();
  });

  it('refuses as unavailable while the store has not loaded', async () => {
    const { plugin, tab } = await setup({ loaded: false });

    await expect(humanAskerFor(plugin as never, tab as never)!.ask({ kind: 'task', question: 'x' }))
      .resolves.toMatchObject({ ok: false, reason: 'unavailable' });
  });

  it('offers inbox_status only to a thread with a role note, and only while the setting is on', async () => {
    const none = await setup();
    expect(childInboxReaderFor(none.plugin as never, none.tab as never)).toBeNull();

    const pm = await setup({ role: { notePath: 'Roles/PM.md' } });
    const reader = childInboxReaderFor(pm.plugin as never, pm.tab as never);
    expect(reader).not.toBeNull();
    await expect(reader!(undefined)).resolves.toMatchObject({ text: expect.any(String) });

    const off = await setup({ enabled: false, role: { notePath: 'Roles/PM.md' } });
    expect(childInboxReaderFor(off.plugin as never, off.tab as never)).toBeNull();
  });
});
