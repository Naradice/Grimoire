import * as http from 'node:http';
import type { AddressInfo } from 'node:net';

import { createDurableInMemoryVaultAdapter } from '@test/helpers/inMemoryVaultAdapter';

import { VaultDurableStorage } from '@/app/storage/VaultDurableStorage';
import { WordstationHumanSessionStore } from '@/core/inbox/wordstationHumanSession';
import { WordstationInboxStore } from '@/core/inbox/WordstationInboxStore';

const ADAPTER = 'ws_adp_adapter';
const HUMAN = 'ws_ses_human';

interface Seen {
  method: string;
  path: string;
  auth?: string;
  body?: Record<string, unknown>;
}

const item = {
  id: 'itm_1',
  type: 'decision',
  title: 'Pick',
  question: 'Which one?',
  detail: null,
  links: [],
  options: [{ id: 'a', label: 'A' }],
  allowFreeform: true,
  source: { system: 'grimoire', key: 'k', ref: { conversationId: 'c1' }, displayName: 'Thread' },
  deliverTo: { mode: 'adapter', idempotencyGuarantee: 'best-effort' },
  status: 'open',
  statusReason: null,
  withdrawnBy: null,
  revision: 3,
  seq: 1,
  dueAt: null,
  createdAt: '2026-12-14T00:00:00.000Z',
  updatedAt: '2026-12-14T00:00:00.000Z',
};

describe('wordstation: what the person does from Grimoire', () => {
  let server: http.Server;
  let baseUrl: string;
  let seen: Seen[];
  let scopes: string[];
  let issued: string;
  let actionStatus: number;
  let secrets: Map<string, string>;
  let sessions: WordstationHumanSessionStore;
  let store: WordstationInboxStore | null;

  beforeEach(async () => {
    seen = [];
    scopes = ['items:read', 'answers:write'];
    actionStatus = 201;
    issued = ADAPTER;
    server = http.createServer((req, res) => {
      const chunks: Buffer[] = [];
      req.on('data', (chunk: Buffer) => chunks.push(chunk));
      req.on('end', () => {
        const path = new URL(req.url ?? '/', 'http://x').pathname;
        const raw = Buffer.concat(chunks).toString('utf8');
        seen.push({
          method: req.method ?? '',
          path,
          auth: req.headers.authorization,
          ...(raw ? { body: JSON.parse(raw) as Record<string, unknown> } : {}),
        });
        let status = 200;
        let data: unknown = {};
        if (path === '/api/v1/auth/pair') data = { token: HUMAN, ...(issued ? { adapterToken: issued } : {}) };
        else if (path === '/api/v1/me') data = { scopes };
        else if (path === '/api/v1/items') {
          data = { items: [{ item, answerSummary: null, deliverySummary: null }], nextCursor: null };
        } else if (path === '/api/v1/deliveries/pending') data = { deliveries: [] };
        else if (path === '/api/v1/items/itm_1') data = { item, answers: [], deliveries: [] };
        else if (path.endsWith('/answers') || path.endsWith('/withdraw')) {
          status = actionStatus;
          if (status >= 400) data = { error: { code: 'X', message: 'refused' } };
        }
        res.writeHead(status, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify(data));
      });
    });
    await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
    baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
    secrets = new Map();
    sessions = new WordstationHumanSessionStore({
      getSecret: id => secrets.get(id) ?? null,
      setSecret: (id, value) => { secrets.set(id, value); },
    });
    store = null;
  });

  afterEach(async () => {
    store?.dispose();
    await new Promise(resolve => server.close(resolve));
  });

  async function loadStore(): Promise<WordstationInboxStore> {
    store = new WordstationInboxStore(
      new VaultDurableStorage(createDurableInMemoryVaultAdapter()),
      { baseUrl, token: ADAPTER, getHumanToken: () => sessions.getToken(baseUrl), autoConnectSse: false },
    );
    await store.load();
    return store;
  }

  const actions = (): Seen[] => seen.filter(r => r.path.endsWith('/answers') || r.path.endsWith('/withdraw'));

  it('refuses without a pairing and never tries the adapter token', async () => {
    const inbox = await loadStore();

    const result = await inbox.answer('itm_1', { optionId: 'a' });

    expect(result).toMatchObject({ ok: false, message: expect.stringContaining('Connect Grimoire') });
    expect(actions()).toEqual([]);
  });

  it('answers and dismisses with the person session, at the revision shown', async () => {
    await expect(sessions.pair(baseUrl, 'code1234', 'Grimoire')).resolves.toEqual({ ok: true });
    const inbox = await loadStore();

    await expect(inbox.answer('itm_1', { optionId: 'a', text: ' why ' })).resolves.toMatchObject({ ok: true });
    await expect(inbox.dismiss('itm_1')).resolves.toMatchObject({ ok: true });

    expect(actions()).toEqual([
      expect.objectContaining({
        path: '/api/v1/items/itm_1/answers',
        auth: `Bearer ${HUMAN}`,
        body: { optionId: 'a', text: 'why', expectedRevision: 3 },
      }),
      expect.objectContaining({
        path: '/api/v1/items/itm_1/withdraw',
        auth: `Bearer ${HUMAN}`,
        body: { by: 'person', expectedRevision: 3 },
      }),
    ]);
    // The session is for those two writes only.
    expect(seen.filter(r => r.path === '/api/v1/items').every(r => r.auth === `Bearer ${ADAPTER}`)).toBe(true);
  });

  it('asks for a new pairing when the session has ended, without marking the inbox disconnected', async () => {
    await sessions.pair(baseUrl, 'code1234', 'Grimoire');
    const inbox = await loadStore();
    actionStatus = 401;

    await expect(inbox.answer('itm_1', { optionId: 'a' }))
      .resolves.toMatchObject({ ok: false, message: expect.stringContaining('Connect Grimoire') });
    expect(inbox.connectionStatus().state).toBe('connected');
  });

  it('reports an item that changed underneath the person', async () => {
    await sessions.pair(baseUrl, 'code1234', 'Grimoire');
    const inbox = await loadStore();
    actionStatus = 409;

    await expect(inbox.answer('itm_1', { optionId: 'a' }))
      .resolves.toMatchObject({ ok: false, reason: 'not-open' });
  });

  it('keeps the adapter token the code yields, apart from the person session', async () => {
    await sessions.pair(baseUrl, 'code1234', 'Grimoire');

    expect(secrets.get('grimoire-wordstation-adapter-token')).toBe(ADAPTER);
    expect(sessions.getToken(baseUrl)).toBe(HUMAN);
  });

  it.each([
    ['yields no adapter token', ['items:read', 'answers:write'], ''],
    ['can manage devices', ['answers:write', 'sessions:manage'], ADAPTER],
  ])('keeps nothing from a code that %s', async (_name, granted, adapterToken) => {
    scopes = granted;
    issued = adapterToken;

    await expect(sessions.pair(baseUrl, 'code1234', 'Grimoire'))
      .resolves.toMatchObject({ ok: false, reason: 'wrong-code' });

    expect([...secrets.values()].join('')).toBe('');
    expect(seen.some(r => r.path === '/api/v1/auth/logout')).toBe(true);
  });

  it('uses a session only with the server it was paired with, and forgets it on unpair', async () => {
    await sessions.pair(baseUrl, 'code1234', 'Grimoire');

    expect(sessions.getToken('http://127.0.0.1:1')).toBe('');

    await sessions.unpair();
    expect([...secrets.values()].join('')).toBe('');
    expect(seen.filter(r => r.path === '/api/v1/auth/logout').map(r => r.auth))
      .toEqual([`Bearer ${HUMAN}`, `Bearer ${ADAPTER}`]);
  });
});
