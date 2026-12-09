import { createDurableInMemoryVaultAdapter } from '@test/helpers/inMemoryVaultAdapter';

import { VaultDurableStorage } from '@/app/storage/VaultDurableStorage';
import { INBOX_PATH, InboxStore } from '@/core/inbox/InboxStore';
import type { InboxOrigin } from '@/core/inbox/types';
import type { DurableStorage } from '@/core/persistence/DurableStorage';

const DAY = 24 * 60 * 60 * 1000;
const T0 = Date.UTC(2026, 11, 7, 3);
const TODAY = '2026-12-07';

const origin: InboxOrigin = {
  conversationId: 'conv-dev',
  providerId: 'claude',
  threadTitle: 'Developer · T-004',
  parentConversationId: 'conv-pm',
};

function setup(files: Record<string, string> = {}) {
  const adapter = createDurableInMemoryVaultAdapter(files);
  const storage = new VaultDurableStorage(adapter);
  let clock = T0;
  let ids = 0;
  const store = new InboxStore(storage, { now: () => clock, newId: () => `item-${ids++}` });
  return {
    adapter,
    storage,
    store,
    advance(ms: number) { clock += ms; },
    second: () => new InboxStore(storage, { now: () => clock, newId: () => `other-${ids++}` }),
  };
}

function path(id: string): string {
  return `${INBOX_PATH}/${id}.json`;
}

describe('InboxStore', () => {
  it('refuses as unavailable before it has been loaded', async () => {
    const { store } = setup();

    await expect(store.register({ kind: 'task', question: 'Log in' }, origin, TODAY))
      .resolves.toMatchObject({ ok: false, reason: 'unavailable' });
  });

  it('writes one enveloped file per item', async () => {
    const { store, adapter } = setup();
    await store.load();

    const outcome = await store.register(
      { kind: 'decision', question: 'Which retry policy?', options: [{ label: 'A' }, { label: 'B' }] },
      origin,
      TODAY,
    );

    expect(outcome).toMatchObject({ ok: true, id: 'item-0', duplicate: false });
    const record = JSON.parse(adapter.files.get(path('item-0'))!);
    expect(record).toMatchObject({
      schemaVersion: 1,
      recordId: 'item-0',
      revision: 1,
      updatedAt: T0,
      payload: {
        id: 'item-0',
        kind: 'decision',
        status: 'open',
        question: 'Which retry policy?',
        options: [{ id: 'a', label: 'A' }, { id: 'b', label: 'B' }],
        origin,
      },
    });
  });

  it('reads back what an earlier start wrote', async () => {
    const first = setup();
    await first.store.load();
    await first.store.register({ kind: 'task', question: 'Log in' }, origin, TODAY);

    const reopened = first.second();
    await reopened.load();

    expect(reopened.entries().map(entry => entry.item.question)).toEqual(['Log in']);
  });

  it('returns the existing id for a duplicate question and writes nothing new', async () => {
    const { store, adapter } = setup();
    await store.load();
    await store.register({ kind: 'task', question: 'Log in' }, origin, TODAY);

    const again = await store.register({ kind: 'task', question: '  log IN ' }, origin, TODAY);

    expect(again).toMatchObject({ ok: true, id: 'item-0', duplicate: true });
    expect([...adapter.files.keys()].filter(key => key.startsWith(INBOX_PATH))).toEqual([path('item-0')]);
  });

  it('counts registrations that arrive together against the limit', async () => {
    const { store } = setup();
    await store.load();

    const outcomes = await Promise.all(Array.from({ length: 12 }, (_, index) => (
      store.register({ kind: 'task', question: `Task ${index}` }, origin, TODAY)
    )));

    expect(outcomes.filter(outcome => outcome.ok)).toHaveLength(10);
    expect(outcomes.filter(outcome => !outcome.ok && outcome.reason === 'limit-thread')).toHaveLength(2);
  });

  describe('withdraw', () => {
    it('withdraws an open item of the calling conversation', async () => {
      const { store, adapter } = setup();
      await store.load();
      await store.register({ kind: 'task', question: 'Log in' }, origin, TODAY);

      await expect(store.withdraw('item-0', 'conv-dev')).resolves.toEqual({ ok: true, id: 'item-0' });

      const record = JSON.parse(adapter.files.get(path('item-0'))!);
      expect(record).toMatchObject({ revision: 2, payload: { status: 'withdrawn', withdrawn: { by: 'thread' } } });
    });

    it('changes nothing for another conversation\'s item or an unknown id', async () => {
      const { store, adapter } = setup();
      await store.load();
      await store.register({ kind: 'task', question: 'Log in' }, origin, TODAY);
      const before = adapter.files.get(path('item-0'));

      await expect(store.withdraw('item-0', 'conv-someone-else')).resolves.toMatchObject({ ok: false, reason: 'not-yours' });
      await expect(store.withdraw('missing', 'conv-dev')).resolves.toMatchObject({ ok: false, reason: 'not-found' });
      expect(adapter.files.get(path('item-0'))).toBe(before);
    });

    it('does not clobber an answer written by another writer since the store last read', async () => {
      const { store, adapter, second } = setup();
      await store.load();
      await store.register({ kind: 'task', question: 'Log in' }, origin, TODAY);

      // Another writer (a second store over the same files) answers it.
      const other = second();
      await other.load();
      await expect(other.answer('item-0', { text: 'done' })).resolves.toMatchObject({ ok: true });

      await expect(store.withdraw('item-0', 'conv-dev')).resolves.toMatchObject({ ok: false, reason: 'not-open' });
      const record = JSON.parse(adapter.files.get(path('item-0'))!);
      expect(record).toMatchObject({ revision: 2, payload: { status: 'answered', answer: { text: 'done' } } });
    });

    it('re-reads and decides again when a write lands between its read and its write', async () => {
      const { storage, adapter } = setup();
      let interfere: (() => Promise<void>) | null = null;
      const racing: DurableStorage = {
        read: path => storage.read(path),
        writeAtomic: (path, content) => storage.writeAtomic(path, content),
        remove: path => storage.remove(path),
        list: prefix => storage.list(prefix),
        compareAndSwap: async (path, expected, next) => {
          if (interfere) {
            const run = interfere;
            interfere = null;
            await run();
          }
          return storage.compareAndSwap(path, expected, next);
        },
      };
      const store = new InboxStore(racing, { now: () => T0, newId: () => 'item-0' });
      await store.load();
      await store.register({ kind: 'task', question: 'Log in' }, origin, TODAY);

      const other = new InboxStore(storage, { now: () => T0 + 1, newId: () => 'unused' });
      await other.load();
      interfere = async () => { await other.answer('item-0', { text: 'done meanwhile' }); };

      await expect(store.withdraw('item-0', 'conv-dev')).resolves.toMatchObject({ ok: false, reason: 'not-open' });
      expect(JSON.parse(adapter.files.get(path('item-0'))!)).toMatchObject({
        payload: { status: 'answered', answer: { text: 'done meanwhile' } },
      });
    });
  });

  describe('records this build cannot read', () => {
    const future = JSON.stringify({
      schemaVersion: 2,
      recordId: 'item-future',
      revision: 1,
      updatedAt: T0,
      payload: { id: 'item-future', something: 'new' },
    });

    it('lists a newer version as unreadable and never writes to it', async () => {
      const { store, adapter } = setup({ [path('item-future')]: future });
      await store.load();

      expect(store.entries()).toEqual([]);
      expect(store.unreadable()).toEqual([{ id: 'item-future', reason: 'future', path: path('item-future') }]);
      await expect(store.withdraw('item-future', 'conv-dev')).resolves.toMatchObject({ ok: false, reason: 'unavailable' });
      await store.sweep();
      expect(adapter.files.get(path('item-future'))).toBe(future);
    });

    it('lists a record that fails validation as unreadable and leaves it where it is', async () => {
      const broken = JSON.stringify({ schemaVersion: 1, recordId: 'item-bad', revision: 1, updatedAt: T0, payload: { id: 'item-bad' } });
      const { store, adapter } = setup({ [path('item-bad')]: broken });
      await store.load();

      expect(store.unreadable()).toEqual([expect.objectContaining({ id: 'item-bad', reason: 'corrupt' })]);
      expect(adapter.files.get(path('item-bad'))).toBe(broken);
      // The store still takes new items.
      await expect(store.register({ kind: 'task', question: 'Log in' }, origin, TODAY)).resolves.toMatchObject({ ok: true });
    });
  });

  describe('retention', () => {
    it('deletes items that ended more than 30 days ago and keeps the rest', async () => {
      const env = setup();
      await env.store.load();
      await env.store.register({ kind: 'task', question: 'Withdrawn' }, origin, TODAY);
      await env.store.register({ kind: 'task', question: 'Still open' }, origin, TODAY);
      await env.store.register({ kind: 'task', question: 'Answered, not sent' }, origin, TODAY);
      await env.store.withdraw('item-0', 'conv-dev');
      await env.store.answer('item-2', { text: 'ok' });

      env.advance(31 * DAY);
      const reopened = env.second();
      await reopened.load();
      const removed = await reopened.sweep();

      expect(removed).toEqual(['item-0']);
      expect(env.adapter.files.has(path('item-0'))).toBe(false);
      expect(reopened.entries().map(entry => entry.item.id).sort()).toEqual(['item-1', 'item-2']);
    });
  });

  describe('a deleted conversation', () => {
    it('marks its open items orphaned and removes its finished ones at once', async () => {
      const { store, adapter } = setup();
      await store.load();
      await store.register({ kind: 'task', question: 'Open one' }, origin, TODAY);
      await store.register({ kind: 'task', question: 'Withdrawn one' }, origin, TODAY);
      await store.register({ kind: 'task', question: 'Someone else' }, { ...origin, conversationId: 'conv-other' }, TODAY);
      await store.withdraw('item-1', 'conv-dev');

      await store.orphanConversation('conv-dev');

      expect(JSON.parse(adapter.files.get(path('item-0'))!)).toMatchObject({ payload: { status: 'orphaned' } });
      expect(adapter.files.has(path('item-1'))).toBe(false);
      expect(JSON.parse(adapter.files.get(path('item-2'))!)).toMatchObject({ payload: { status: 'open' } });
    });

    /*
     * The store's memory said open, the disk said answered: someone answered it
     * in between. Orphaning changes nothing about an answered item, so the
     * record must not be rewritten — a rewrite moves `updatedAt`, which is both
     * where retention counts from and what `inbox_status` reports as changed.
     */
    it('does not rewrite an item that is no longer open when it re-reads it', async () => {
      const env = setup();
      await env.store.load();
      await env.store.register({ kind: 'task', question: 'Log in' }, origin, TODAY);
      const other = env.second();
      await other.load();
      env.advance(1000);
      await other.answer('item-0', { text: 'done' });
      // Delivered as well, so there is nothing left for orphaning to change.
      await other.beginDelivery('item-0');
      await other.markDelivered('item-0');
      const before = env.adapter.files.get(path('item-0'));
      env.advance(1000);
      const listener = jest.fn();
      env.store.onChange(listener);

      await env.store.orphanConversation('conv-dev');

      expect(env.adapter.files.get(path('item-0'))).toBe(before);
      expect(JSON.parse(before!)).toMatchObject({ revision: 4, payload: { status: 'answered', delivery: { state: 'delivered' } } });
      expect(listener).not.toHaveBeenCalled();
      expect(env.store.entries()[0]).toMatchObject({ item: { status: 'answered' }, updatedAt: T0 + 1000 });
    });

    it('skips the delivery of an answer that had not reached it, and keeps the answer', async () => {
      const { store, adapter } = setup();
      await store.load();
      await store.register({ kind: 'task', question: 'Answered, not sent' }, origin, TODAY);
      await store.register({ kind: 'task', question: 'Sending failed' }, origin, TODAY);
      await store.answer('item-0', { text: 'done' });
      await store.answer('item-1', {});
      await store.beginDelivery('item-1');
      await store.markDeliveryFailed('item-1', 'closed');

      await store.orphanConversation('conv-dev');

      expect(JSON.parse(adapter.files.get(path('item-0'))!)).toMatchObject({
        payload: { status: 'answered', answer: { text: 'done' }, delivery: { state: 'skipped' } },
      });
      expect(JSON.parse(adapter.files.get(path('item-1'))!)).toMatchObject({
        payload: { delivery: { state: 'skipped', attempts: 1 } },
      });
    });
  });

  describe('delivery', () => {
    async function answeredItem() {
      const env = setup();
      await env.store.load();
      await env.store.register({ kind: 'task', question: 'Log in' }, origin, TODAY);
      await env.store.answer('item-0', { text: 'done' });
      return env;
    }

    it('writes the attempt before the send, then the outcome', async () => {
      const { store, adapter, advance } = await answeredItem();

      advance(10);
      await expect(store.beginDelivery('item-0')).resolves.toMatchObject({ ok: true });
      expect(JSON.parse(adapter.files.get(path('item-0'))!)).toMatchObject({
        payload: { delivery: { state: 'delivering', attempts: 1, lastAttemptAt: T0 + 10 } },
      });

      advance(10);
      await store.markDelivered('item-0');
      expect(store.get('item-0')).toMatchObject({ delivery: { state: 'delivered', deliveredAt: T0 + 20 } });
    });

    it('refuses a second begin while one is under way', async () => {
      const { store } = await answeredItem();

      await store.beginDelivery('item-0');

      await expect(store.beginDelivery('item-0')).resolves.toMatchObject({ ok: false, reason: 'not-open' });
    });

    it('records a failure with its reason, and a retry may begin again', async () => {
      const { store } = await answeredItem();
      await store.beginDelivery('item-0');

      await store.markDeliveryFailed('item-0', 'provider-off');
      expect(store.get('item-0')).toMatchObject({
        delivery: { state: 'failed', lastError: 'provider-off' },
      });

      await expect(store.beginDelivery('item-0')).resolves.toMatchObject({
        ok: true,
        item: { delivery: { state: 'delivering', attempts: 2 } },
      });
    });

    it('skips a delivery whose conversation is gone', async () => {
      const { store } = await answeredItem();

      await store.skipDelivery('item-0');

      expect(store.get('item-0')).toMatchObject({ status: 'answered', delivery: { state: 'skipped' } });
    });
  });

  it('tells registration listeners about a new item, and not about a duplicate', async () => {
    const { store } = setup();
    await store.load();
    const registered = jest.fn();
    store.onRegistered(registered);

    await store.register({ kind: 'task', question: 'Log in' }, origin, TODAY);
    await store.register({ kind: 'task', question: 'Log in' }, origin, TODAY);

    expect(registered).toHaveBeenCalledTimes(1);
    expect(registered).toHaveBeenCalledWith(expect.objectContaining({ id: 'item-0', question: 'Log in' }));
  });

  describe('the person', () => {
    it('answers an open item, which then waits for delivery', async () => {
      const { store, adapter } = setup();
      await store.load();
      await store.register(
        { kind: 'decision', question: 'Which?', options: [{ label: 'A' }, { label: 'B' }] },
        origin,
        TODAY,
      );

      const result = await store.answer('item-0', { optionId: 'b', text: 'and soon' });

      expect(result).toMatchObject({ ok: true });
      expect(JSON.parse(adapter.files.get(path('item-0'))!)).toMatchObject({
        revision: 2,
        payload: {
          status: 'answered',
          answer: { optionId: 'b', text: 'and soon', answeredAt: T0 },
          delivery: { state: 'pending', attempts: 0 },
        },
      });
    });

    it('dismisses an open item as not needed, to be told to the thread', async () => {
      const { store, adapter } = setup();
      await store.load();
      await store.register({ kind: 'task', question: 'Log in' }, origin, TODAY);

      const result = await store.dismiss('item-0');

      expect(result).toMatchObject({ ok: true });
      expect(JSON.parse(adapter.files.get(path('item-0'))!)).toMatchObject({
        payload: { status: 'withdrawn', withdrawn: { by: 'person', at: T0 }, delivery: { state: 'pending' } },
      });
    });

    it('cannot dismiss an item that was answered meanwhile', async () => {
      const env = setup();
      await env.store.load();
      await env.store.register({ kind: 'task', question: 'Log in' }, origin, TODAY);
      const other = env.second();
      await other.load();
      await other.answer('item-0', { text: 'done' });

      const result = await env.store.dismiss('item-0');

      expect(result).toMatchObject({ ok: false, reason: 'not-open' });
      expect(JSON.parse(env.adapter.files.get(path('item-0'))!)).toMatchObject({ payload: { status: 'answered' } });
    });
  });

  describe('clarifications (B2, §6.7)', () => {
    async function asked() {
      const env = setup();
      await env.store.load();
      await env.store.register(
        { kind: 'decision', question: 'Which?', options: [{ label: 'A' }, { label: 'B' }] },
        origin,
        TODAY,
      );
      return env;
    }

    it('keeps the person\'s question on the item, which stays open', async () => {
      const { store, adapter } = await asked();

      await expect(store.recordAskBack('item-0', 'What is B?')).resolves.toMatchObject({ ok: true });

      expect(JSON.parse(adapter.files.get(path('item-0'))!)).toMatchObject({
        revision: 2,
        payload: { status: 'open', clarifications: [{ by: 'person', text: 'What is B?', at: T0 }] },
      });
      expect(JSON.parse(adapter.files.get(path('item-0'))!).payload.delivery).toBeUndefined();
    });

    it('adds the thread\'s explanation, only to an open item of the calling conversation', async () => {
      const { store, adapter } = await asked();

      await expect(store.clarify('item-0', 'conv-dev', 'B skips the retry.')).resolves.toEqual({ ok: true, id: 'item-0' });
      await expect(store.clarify('item-0', 'conv-other', 'mine?')).resolves.toMatchObject({ ok: false, reason: 'not-yours' });
      await expect(store.clarify('missing', 'conv-dev', 'x')).resolves.toMatchObject({ ok: false, reason: 'not-found' });
      await expect(store.clarify('item-0', 'conv-dev', ' ')).resolves.toMatchObject({ ok: false, reason: 'invalid' });

      expect(JSON.parse(adapter.files.get(path('item-0'))!)).toMatchObject({
        payload: { status: 'open', clarifications: [{ by: 'thread', text: 'B skips the retry.' }] },
      });

      await store.answer('item-0', { optionId: 'b' });
      await expect(store.clarify('item-0', 'conv-dev', 'late')).resolves.toMatchObject({ ok: false, reason: 'not-open' });
    });

    it('does not let another item\'s write fall between an explanation and its save (T-083)', async () => {
      // Every clock read is a later millisecond. Without one line of writes,
      // the other item's save could land after the explanation's time and
      // before its own write; a parent whose cursor was that save would then
      // never be shown the explanation.
      const adapter = createDurableInMemoryVaultAdapter({});
      const storage = new VaultDurableStorage(adapter);
      let clock = T0;
      let ids = 0;
      const store = new InboxStore(storage, { now: () => (clock += 1), newId: () => `item-${ids++}` });
      await store.load();
      await store.register({ kind: 'decision', question: 'A?', options: [{ label: 'A' }, { label: 'B' }] }, origin, TODAY);
      await store.register({ kind: 'decision', question: 'B?', options: [{ label: 'A' }, { label: 'B' }] }, origin, TODAY);

      await Promise.all([
        store.answer('item-1', { optionId: 'a' }),
        store.clarify('item-0', 'conv-dev', 'B skips the retry.'),
      ]);

      const entries = store.entries();
      const other = entries.find(entry => entry.item.id === 'item-1')!;
      const explained = entries.find(entry => entry.item.id === 'item-0')!;
      expect(explained.updatedAt).toBeGreaterThan(other.updatedAt);
      expect(store.childStatus('conv-pm', other.updatedAt).text).toContain('B skips the retry.');
    });

    it('shows an explanation saved in the same millisecond as the cursor it follows (T-090)', async () => {
      // The clock does not move: the parent's cursor and the explanation's
      // save share one millisecond. The next call must still return the talk.
      const { store } = await asked();
      const first = store.childStatus('conv-pm', undefined);

      await store.clarify('item-0', 'conv-dev', 'B skips the retry.');
      const second = store.childStatus('conv-pm', first.cursor);

      expect(second.text).toContain('B skips the retry.');
      // And nothing new after that: the same millisecond is not shown again.
      expect(store.childStatus('conv-pm', second.cursor).text).toMatch(/^No change since/);
    });

    it('does not repeat talk already shown when the item changes after the cursor (T-094)', async () => {
      const { store, advance } = await asked();
      await store.clarify('item-0', 'conv-dev', 'A: B skips the retry.');
      const first = store.childStatus('conv-pm', `${T0 - 1};`);
      expect(first.text).toContain('A: B skips the retry.');

      advance(1);
      await store.clarify('item-0', 'conv-dev', 'B: it fails at once.');
      const second = store.childStatus('conv-pm', first.cursor);
      expect(second.text).toContain('B: it fails at once.');
      expect(second.text).not.toContain('A: B skips the retry.');

      advance(1);
      await store.answer('item-0', { optionId: 'b' });
      const third = store.childStatus('conv-pm', second.cursor);
      expect(third.text).toMatch(/answered/);
      expect(third.text).not.toContain('skips the retry');
      expect(third.text).not.toContain('fails at once');
    });

    it('reads the clarifications back at the next start', async () => {
      const env = await asked();
      await env.store.recordAskBack('item-0', 'What is B?');
      await env.store.clarify('item-0', 'conv-dev', 'B skips the retry.');

      const reopened = env.second();
      await reopened.load();

      expect(reopened.get('item-0')?.clarifications).toEqual([
        { by: 'person', text: 'What is B?', at: T0 },
        { by: 'thread', text: 'B skips the retry.', at: T0 },
      ]);
    });
  });

  describe('children', () => {
    it('summarises the items whose origin names the caller as parent', async () => {
      const { store } = setup();
      await store.load();
      await store.register({ kind: 'task', question: 'From my child' }, origin, TODAY);
      await store.register({ kind: 'task', question: 'From a stranger' }, { ...origin, conversationId: 'c2', parentConversationId: 'conv-x' }, TODAY);

      const status = store.childStatus('conv-pm', undefined);

      expect(status.text).toContain('From my child');
      expect(status.text).not.toContain('From a stranger');
      expect(status.cursor).toBe(`${T0};item-0@1`);
    });
  });

  it('tells listeners when an item changes', async () => {
    const { store } = setup();
    await store.load();
    const listener = jest.fn();
    store.onChange(listener);

    await store.register({ kind: 'task', question: 'Log in' }, origin, TODAY);
    await store.withdraw('item-0', 'conv-dev');

    expect(listener).toHaveBeenCalledTimes(2);
  });
});
