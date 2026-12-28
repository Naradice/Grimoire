import * as http from 'node:http';
import type { AddressInfo } from 'node:net';

import { createDurableInMemoryVaultAdapter } from '@test/helpers/inMemoryVaultAdapter';

import { VaultDurableStorage } from '@/app/storage/VaultDurableStorage';
import { inboxMarker } from '@/core/inbox/delivery';
import { INBOX_PATH, InboxStore } from '@/core/inbox/InboxStore';
import type { InboxOrigin } from '@/core/inbox/types';
import { testWordstationConnection } from '@/core/inbox/wordstationClient';
import { WordstationInboxStore, type WordstationInboxStoreOptions } from '@/core/inbox/WordstationInboxStore';
import {
  INBOX_REMOTE_OUTBOX_PATH,
  INBOX_REMOTE_OUTBOX_QUARANTINE_DIR,
} from '@/core/inbox/wordstationOutbox';
import type {
  WordstationAnswerSummary,
  WordstationCreateItemRequest,
  WordstationDeliverySummary,
  WordstationItem,
} from '@/core/inbox/wordstationProtocol';
import {
  InboxDeliverer,
  type InboxDeliveryHost,
  type InboxDeliveryTab,
} from '@/features/chat/inbox/deliverInboxAnswer';

const TODAY = '2026-12-09';
const ADAPTER_TOKEN = 'ws_adp_test_token_secret_value';

const ORIGIN: InboxOrigin = {
  conversationId: 'conv-dev-1',
  providerId: 'claude',
  projectId: 'proj-1',
  threadTitle: 'Developer · T-005',
  roleNotePath: 'roles/dev.md',
  parentConversationId: 'conv-pm-1',
};

interface MockServerRecord {
  item: WordstationItem;
  answers: WordstationAnswerSummary[];
  deliveries: WordstationDeliverySummary[];
}

interface RecordedRequest {
  method: string;
  url: string;
  authorization?: string;
  idempotencyKey?: string;
  lastEventId?: string;
  body?: unknown;
}

class MockWordstationServer {
  private server: http.Server;
  private sseClients = new Set<http.ServerResponse>();
  private records = new Map<string, MockServerRecord>();
  private deliveries = new Map<string, { itemId: string; delivery: WordstationDeliverySummary; leaseOwner: string | null }>();
  private idempotencyCache = new Map<string, { status: number; body: unknown }>();
  private seq = 0;
  private eventId = 0;
  private nextItemNum = 1;
  private nextDeliveryNum = 1;
  public instanceId = 'inst-1';
  public forceResyncOnNextHello = false;
  public failNextPostsWith500 = 0;
  public failNextPostsWith400 = 0;
  public failNextDeliveryResultWith500 = 0;
  public failNextOrphanWith500 = 0;
  public failNextListWith500 = 0;
  public failItemDetailWith500 = false;
  public echoAuthInError = false;
  public requests: RecordedRequest[] = [];
  public baseUrl = '';

  constructor() {
    this.server = http.createServer((req, res) => {
      void this.handle(req, res);
    });
  }

  async start(): Promise<string> {
    await new Promise<void>(resolve => {
      this.server.listen(0, '127.0.0.1', () => resolve());
    });
    const addr = this.server.address() as AddressInfo;
    this.baseUrl = `http://127.0.0.1:${addr.port}`;
    return this.baseUrl;
  }

  async close(): Promise<void> {
    this.disconnectAllSse();
    await new Promise<void>(resolve => {
      this.server.close(() => resolve());
    });
  }

  disconnectAllSse(): void {
    for (const res of this.sseClients) {
      res.end();
    }
    this.sseClients.clear();
  }

  seedAnswerAndDelivery(
    itemId: string,
    answer: { optionId?: string; text?: string },
    emitSse = true,
  ): string {
    const rec = this.records.get(itemId);
    if (!rec) throw new Error(`Missing item ${itemId}`);
    const nowIso = new Date().toISOString();
    const ans: WordstationAnswerSummary = {
      id: `ans_${this.nextDeliveryNum}`,
      optionId: answer.optionId ?? null,
      text: answer.text ?? null,
      answeredBy: 'usr_owner',
      createdAt: nowIso,
    };
    rec.answers.push(ans);
    rec.item = {
      ...rec.item,
      status: 'answered',
      revision: rec.item.revision + 1,
      seq: ++this.seq,
      updatedAt: nowIso,
    };
    const deliveryId = `dlv_${this.nextDeliveryNum++}`;
    const delivery: WordstationDeliverySummary = {
      id: deliveryId,
      itemId,
      state: 'pending',
      retryPolicy: 'auto',
      waitsForPerson: false,
      attemptCount: 0,
      lastErrorCode: null,
      lastAttemptAt: null,
      deliveredAt: null,
      updatedAt: nowIso,
    };
    rec.deliveries.push(delivery);
    this.deliveries.set(deliveryId, { itemId, delivery, leaseOwner: null });

    if (emitSse) {
      this.emitSse('delivery.ready', {
        deliveryId,
        itemId,
        adapter: 'grimoire',
        triggerKind: 'answer',
      });
    }
    return deliveryId;
  }

  seedPersonDismiss(itemId: string, emitSse = true): string {
    const rec = this.records.get(itemId);
    if (!rec) throw new Error(`Missing item ${itemId}`);
    const nowIso = new Date().toISOString();
    rec.item = {
      ...rec.item,
      status: 'withdrawn',
      withdrawnBy: 'person',
      revision: rec.item.revision + 1,
      seq: ++this.seq,
      updatedAt: nowIso,
    };
    const deliveryId = `dlv_${this.nextDeliveryNum++}`;
    const delivery: WordstationDeliverySummary = {
      id: deliveryId,
      itemId,
      state: 'pending',
      retryPolicy: 'auto',
      waitsForPerson: false,
      attemptCount: 0,
      lastErrorCode: null,
      lastAttemptAt: null,
      deliveredAt: null,
      updatedAt: nowIso,
    };
    rec.deliveries.push(delivery);
    this.deliveries.set(deliveryId, { itemId, delivery, leaseOwner: null });

    if (emitSse) {
      this.emitSse('delivery.ready', {
        deliveryId,
        itemId,
        adapter: 'grimoire',
        triggerKind: 'person_dismiss',
      });
    }
    return deliveryId;
  }

  getRecord(itemId: string): MockServerRecord | undefined {
    return this.records.get(itemId);
  }

  getDelivery(deliveryId: string): WordstationDeliverySummary | undefined {
    return this.deliveries.get(deliveryId)?.delivery;
  }

  itemCount(): number {
    return this.records.size;
  }

  sseClientCount(): number {
    return this.sseClients.size;
  }

  emitSse(event: string, data: unknown): void {
    const id = ++this.eventId;
    const frame = `id: ${id}\nevent: ${event}\ndata: ${JSON.stringify(data)}\n\n`;
    for (const res of this.sseClients) {
      res.write(frame);
    }
  }

  private async readJson(req: http.IncomingMessage): Promise<unknown> {
    const chunks: Buffer[] = [];
    for await (const chunk of req) {
      chunks.push(typeof chunk === 'string' ? Buffer.from(chunk, 'utf8') : chunk);
    }
    const raw = Buffer.concat(chunks).toString('utf8');
    return raw.length > 0 ? JSON.parse(raw) : undefined;
  }

  private async handle(req: http.IncomingMessage, res: http.ServerResponse): Promise<void> {
    const url = new URL(req.url ?? '/', this.baseUrl);
    const method = req.method ?? 'GET';
    const auth = req.headers.authorization;
    const idemKey = typeof req.headers['idempotency-key'] === 'string' ? req.headers['idempotency-key'] : undefined;
    const lastEventId = typeof req.headers['last-event-id'] === 'string' ? req.headers['last-event-id'] : undefined;

    if (auth !== `Bearer ${ADAPTER_TOKEN}`) {
      res.writeHead(401, { 'Content-Type': 'application/json' });
      const message = this.echoAuthInError ? `Bad token ${auth ?? ''}` : 'Bad token';
      res.end(JSON.stringify({ error: { code: 'UNAUTHORIZED', message } }));
      return;
    }

    if (method === 'GET' && url.pathname === '/api/v1/events') {
      this.requests.push({ method, url: req.url ?? '', authorization: auth, lastEventId });
      res.writeHead(200, {
        'Content-Type': 'text/event-stream; charset=utf-8',
        'Cache-Control': 'no-cache',
        Connection: 'keep-alive',
      });
      this.sseClients.add(res);
      const lastInstanceId = url.searchParams.get('lastInstanceId');
      const resyncRequired = this.forceResyncOnNextHello
        || (lastInstanceId !== null && lastInstanceId !== this.instanceId);
      this.forceResyncOnNextHello = false;
      res.write(`event: hello\ndata: ${JSON.stringify({
        instanceId: this.instanceId,
        latestEventId: this.eventId,
        resyncRequired,
      })}\n\n`);
      req.on('close', () => {
        this.sseClients.delete(res);
      });
      return;
    }

    const body = method === 'POST' ? await this.readJson(req) : undefined;
    this.requests.push({ method, url: req.url ?? '', authorization: auth, idempotencyKey: idemKey, body });

    if (method === 'POST' && url.pathname === '/api/v1/items') {
      if (this.failNextPostsWith500 > 0) {
        this.failNextPostsWith500 -= 1;
        res.writeHead(500, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { code: 'INTERNAL_ERROR', message: 'Temporary outage' } }));
        return;
      }
      if (this.failNextPostsWith400 > 0) {
        this.failNextPostsWith400 -= 1;
        res.writeHead(400, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { code: 'VALIDATION_ERROR', message: 'Invalid item payload' } }));
        return;
      }
      if (!idemKey) {
        res.writeHead(400, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { code: 'VALIDATION_ERROR', message: 'Missing Idempotency-Key' } }));
        return;
      }
      const cacheKey = `POST:/api/v1/items:${idemKey}`;
      const cached = this.idempotencyCache.get(cacheKey);
      if (cached) {
        res.writeHead(cached.status, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify(cached.body));
        return;
      }

      const input = body as WordstationCreateItemRequest;
      // One item per source key, whoever registers it, as the server's unique index has it.
      const existing = [...this.records.values()].find(rec => rec.item.source.key === input.source.key);
      if (existing) {
        const open = existing.item.status === 'open';
        res.writeHead(open ? 200 : 409, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify(open
          ? { item: existing.item, deduplicated: true }
          : { error: { code: 'SOURCE_KEY_ALREADY_CLOSED', message: 'Use a new source.key.' } }));
        return;
      }
      const nowIso = new Date().toISOString();
      const itemId = `itm_${this.nextItemNum++}`;
      const item: WordstationItem = {
        id: itemId,
        type: input.type,
        title: input.title,
        question: input.question,
        detail: input.detail ?? null,
        links: input.links ?? [],
        options: input.options ?? [],
        allowFreeform: input.allowFreeform,
        source: input.source,
        deliverTo: input.deliverTo,
        status: 'open',
        statusReason: null,
        withdrawnBy: null,
        revision: 1,
        seq: ++this.seq,
        dueAt: input.dueAt ?? null,
        createdAt: nowIso,
        updatedAt: nowIso,
      };
      this.records.set(itemId, { item, answers: [], deliveries: [] });
      const responseBody = { item, deduplicated: false };
      this.idempotencyCache.set(cacheKey, { status: 201, body: responseBody });
      res.writeHead(201, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify(responseBody));
      return;
    }

    if (method === 'GET' && url.pathname === '/api/v1/items') {
      if (this.failNextListWith500 > 0) {
        this.failNextListWith500 -= 1;
        res.writeHead(500, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { code: 'INTERNAL_ERROR', message: 'List unavailable' } }));
        return;
      }
      const state = url.searchParams.get('deliveryState');
      const from = Number(url.searchParams.get('cursor') ?? 0);
      const limit = Number(url.searchParams.get('limit') ?? 50);
      const items = [...this.records.values()].map(rec => ({
        item: rec.item,
        answerSummary: rec.answers.length > 0 ? rec.answers[rec.answers.length - 1] : null,
        deliverySummary: rec.deliveries.length > 0 ? rec.deliveries[rec.deliveries.length - 1] : null,
      })).filter(entry => !state || entry.deliverySummary?.state === state);
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({
        items: items.slice(from, from + limit),
        nextCursor: from + limit < items.length ? String(from + limit) : null,
      }));
      return;
    }

    if (method === 'GET' && url.pathname === '/api/v1/items/child-status') {
      const parentRef = url.searchParams.get('parentRef');
      const sinceSeq = url.searchParams.get('sinceSeq');
      const minSeq = sinceSeq ? Number.parseInt(sinceSeq, 10) : 0;
      const matching = [...this.records.values()]
        .filter(rec => rec.item.source.parentRef === parentRef && rec.item.seq > minSeq)
        .map(rec => ({
          id: rec.item.id,
          sourceKey: rec.item.source.key,
          title: rec.item.title,
          status: rec.item.status,
          withdrawnBy: rec.item.withdrawnBy,
          revision: rec.item.revision,
          seq: rec.item.seq,
          updatedAt: rec.item.updatedAt,
          latestDeliveryState: rec.deliveries.length > 0 ? rec.deliveries[rec.deliveries.length - 1].state : null,
        }));
      const nextSeq = matching.length > 0 ? matching[matching.length - 1].seq : minSeq;
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ items: matching, nextSeq }));
      return;
    }

    const detailMatch = /^\/api\/v1\/items\/([^/]+)$/.exec(url.pathname);
    if (method === 'GET' && detailMatch) {
      if (this.failItemDetailWith500) {
        res.writeHead(500, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { code: 'INTERNAL', message: 'Detail failed' } }));
        return;
      }
      const rec = this.records.get(decodeURIComponent(detailMatch[1]));
      if (!rec) {
        res.writeHead(404, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { code: 'NOT_FOUND', message: 'Not found' } }));
        return;
      }
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ item: rec.item, answers: rec.answers, deliveries: rec.deliveries }));
      return;
    }

    const withdrawMatch = /^\/api\/v1\/items\/([^/]+)\/withdraw$/.exec(url.pathname);
    if (method === 'POST' && withdrawMatch) {
      const rec = this.records.get(decodeURIComponent(withdrawMatch[1]));
      if (!rec) {
        res.writeHead(404, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { code: 'NOT_FOUND', message: 'Not found' } }));
        return;
      }
      rec.item = {
        ...rec.item,
        status: 'withdrawn',
        withdrawnBy: 'source',
        revision: rec.item.revision + 1,
        seq: ++this.seq,
        updatedAt: new Date().toISOString(),
      };
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ item: rec.item, delivery: null }));
      return;
    }

    const orphanMatch = /^\/api\/v1\/items\/([^/]+)\/orphan$/.exec(url.pathname);
    if (method === 'POST' && orphanMatch) {
      if (this.failNextOrphanWith500 > 0) {
        this.failNextOrphanWith500 -= 1;
        res.writeHead(500, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { code: 'INTERNAL_ERROR', message: 'Orphan failed' } }));
        return;
      }
      const rec = this.records.get(decodeURIComponent(orphanMatch[1]));
      if (!rec) {
        res.writeHead(404, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { code: 'NOT_FOUND', message: 'Not found' } }));
        return;
      }
      rec.item = {
        ...rec.item,
        status: 'orphaned',
        statusReason: 'target_missing',
        revision: rec.item.revision + 1,
        seq: ++this.seq,
        updatedAt: new Date().toISOString(),
      };
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ item: rec.item }));
      return;
    }

    if (method === 'GET' && url.pathname === '/api/v1/deliveries/pending') {
      const pending = [...this.deliveries.values()]
        .map(entry => entry.delivery)
        .filter(delivery => delivery.state === 'pending')
        .slice(0, Number(url.searchParams.get('limit') ?? 50));
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ deliveries: pending }));
      return;
    }

    const beginMatch = /^\/api\/v1\/deliveries\/([^/]+)\/begin$/.exec(url.pathname);
    if (method === 'POST' && beginMatch) {
      const entry = this.deliveries.get(decodeURIComponent(beginMatch[1]));
      if (!entry) {
        res.writeHead(404, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { code: 'NOT_FOUND', message: 'Not found' } }));
        return;
      }
      const input = body as { leaseOwner: string };
      entry.leaseOwner = input.leaseOwner;
      entry.delivery = {
        ...entry.delivery,
        state: 'delivering',
        attemptCount: entry.delivery.attemptCount + 1,
        lastAttemptAt: new Date().toISOString(),
        updatedAt: new Date().toISOString(),
      };
      const rec = this.records.get(entry.itemId);
      if (rec) {
        rec.deliveries = rec.deliveries.map(d => (d.id === entry.delivery.id ? entry.delivery : d));
      }
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ delivery: entry.delivery }));
      return;
    }

    const resultMatch = /^\/api\/v1\/deliveries\/([^/]+)\/result$/.exec(url.pathname);
    if (method === 'POST' && resultMatch) {
      if (this.failNextDeliveryResultWith500 > 0) {
        this.failNextDeliveryResultWith500 -= 1;
        res.writeHead(500, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { code: 'INTERNAL_ERROR', message: 'Result report failed' } }));
        return;
      }
      const entry = this.deliveries.get(decodeURIComponent(resultMatch[1]));
      if (!entry) {
        res.writeHead(404, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { code: 'NOT_FOUND', message: 'Not found' } }));
        return;
      }
      const input = body as { leaseOwner: string; outcome: 'delivered' | 'failed' | 'skipped'; errorCode?: string };
      if (entry.delivery.state !== 'delivering' || entry.leaseOwner !== input.leaseOwner) {
        res.writeHead(409, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { code: 'DELIVERY_INVALID_STATE', message: 'Not leased' } }));
        return;
      }
      entry.leaseOwner = null;
      entry.delivery = {
        ...entry.delivery,
        state: input.outcome,
        lastErrorCode: input.errorCode ?? null,
        deliveredAt: input.outcome === 'delivered' ? new Date().toISOString() : entry.delivery.deliveredAt,
        updatedAt: new Date().toISOString(),
      };
      const rec = this.records.get(entry.itemId);
      if (rec) {
        rec.deliveries = rec.deliveries.map(d => (d.id === entry.delivery.id ? entry.delivery : d));
      }
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ delivery: entry.delivery }));
      return;
    }

    res.writeHead(404, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ error: { code: 'NOT_FOUND', message: 'Unknown route' } }));
  }
}

async function waitFor(predicate: () => boolean, timeoutMs = 3_000): Promise<void> {
  const start = Date.now();
  while (!predicate()) {
    if (Date.now() - start > timeoutMs) {
      throw new Error('Timed out waiting for condition');
    }
    await new Promise(resolve => setTimeout(resolve, 20));
  }
}

function createFakeTab(conversationId: string, initialMessages: Array<{ role: string; content: string }> = []): {
  tab: InboxDeliveryTab;
  sentMessages: string[];
} {
  const messages = [...initialMessages];
  const sentMessages: string[] = [];
  const tab: InboxDeliveryTab = {
    id: `tab-${conversationId}`,
    conversationId,
    state: {
      currentConversationId: conversationId,
      messages,
      queue: { items: [] },
      isStreaming: false,
      isSwitchingConversation: false,
      isCreatingConversation: false,
    },
    controllers: {
      inputController: {
        sendMessage: async ({ content }) => {
          sentMessages.push(content);
          messages.push({ role: 'user', content });
        },
      },
      conversationController: {
        switchTo: async () => undefined,
      },
    },
  };
  return { tab, sentMessages };
}

/** A vault that has the conversation the tests ask from. */
function openStore(storage: VaultDurableStorage, options: WordstationInboxStoreOptions): WordstationInboxStore {
  return new WordstationInboxStore(storage, {
    conversationIds: () => new Set([ORIGIN.conversationId]), ...options,
  });
}

function createDelivererFor(
  store: WordstationInboxStore,
  options: {
    tab?: InboxDeliveryTab | null;
    conversationExists?: boolean;
    providerEnabled?: boolean;
  } = {},
): InboxDeliverer {
  const host: InboxDeliveryHost = {
    inbox: store,
    getAllViews: () => (options.tab
      ? [{
        getTabManager: () => ({
          getAllTabs: () => [options.tab!],
          openForInbox: async () => options.tab!,
        }),
      }]
      : []),
    findConversationAcrossViews: () => null,
    getConversationById: async () => (options.conversationExists === false
      ? null
      : { messages: options.tab?.state.messages ?? [] }),
    getHistoryHydration: () => ({ outcome: 'complete' }),
    activateView: async () => undefined,
    whenChatViewsReady: async () => undefined,
    loadChatViews: async () => undefined,
    isProviderEnabled: () => options.providerEnabled !== false,
  };
  return new InboxDeliverer(host, { pollMs: 10 });
}

describe('WordstationInboxStore', () => {
  let server: MockWordstationServer;

  beforeEach(async () => {
    server = new MockWordstationServer();
    await server.start();
  });

  afterEach(async () => {
    await server.close();
  });

  it('registers ask_human via POST /api/v1/items with source/deliverTo/links and never writes .grimoire/inbox/', async () => {
    const adapter = createDurableInMemoryVaultAdapter();
    const storage = new VaultDurableStorage(adapter);
    const store = openStore(storage, {
      baseUrl: server.baseUrl,
      token: ADAPTER_TOKEN,
      vaultName: 'notebooks',
      autoConnectSse: false,
    });
    try {
      await store.load();
      const outcome = await store.register({
        kind: 'decision',
        title: 'Choose transport',
        question: 'Use SSE for delivery?',
        options: [{ label: 'Yes', recommended: true }, { label: 'No' }],
        links: ['Development/plan.md#M2'],
      }, ORIGIN, TODAY);

      expect(outcome).toMatchObject({ ok: true, id: 'itm_1', duplicate: false });
      const postReq = server.requests.find(r => r.method === 'POST' && r.url === '/api/v1/items');
      expect(postReq?.authorization).toBe(`Bearer ${ADAPTER_TOKEN}`);
      expect(postReq?.idempotencyKey).toMatch(/^grimoire-reg-/);
      const body = postReq?.body as WordstationCreateItemRequest;
      expect(body.source.system).toBe('grimoire');
      expect(body.source.parentRef).toBe('conv-pm-1');
      expect(body.deliverTo).toMatchObject({
        mode: 'adapter',
        adapter: 'grimoire',
        idempotencyGuarantee: 'guaranteed',
      });
      expect(body.links?.[0]).toMatchObject({
        kind: 'obsidian-note',
        vault: 'notebooks',
        file: 'Development/plan.md',
        heading: 'M2',
      });

      // Never writes to `.grimoire/inbox/*.json`
      const localInboxFiles = [...adapter.files.keys()].filter(k => k.startsWith(`${INBOX_PATH}/`));
      expect(localInboxFiles).toEqual([]);
    } finally {
      store.dispose();
    }
  });

  it('queues registrations to .grimoire/inbox-remote-outbox.json when server fails and flushes with identical Idempotency-Key', async () => {
    const adapter = createDurableInMemoryVaultAdapter();
    const storage = new VaultDurableStorage(adapter);
    server.failNextPostsWith500 = 1;

    const store = openStore(storage, {
      baseUrl: server.baseUrl,
      token: ADAPTER_TOKEN,
      vaultName: 'notebooks',
      autoConnectSse: false,
      outboxRetryMs: 60_000,
    });
    try {
      await store.load();
      const outcome = await store.register({
        kind: 'task',
        question: 'Approve release tag',
      }, ORIGIN, TODAY);

      expect(outcome.ok).toBe(true);
      expect(adapter.files.has(INBOX_REMOTE_OUTBOX_PATH)).toBe(true);
      expect([...adapter.files.keys()].filter(k => k.startsWith(`${INBOX_PATH}/`))).toEqual([]);

      const firstPost = server.requests.find(r => r.method === 'POST' && r.url === '/api/v1/items');
      const firstIdemKey = firstPost?.idempotencyKey;
      expect(firstIdemKey).toBeTruthy();

      // Server is now healthy; flushing outbox resends with the exact same Idempotency-Key.
      await store.flushOutbox();
      expect(adapter.files.has(INBOX_REMOTE_OUTBOX_PATH)).toBe(false);
      expect(server.itemCount()).toBe(1);

      const postRequests = server.requests.filter(r => r.method === 'POST' && r.url === '/api/v1/items');
      expect(postRequests).toHaveLength(2);
      expect(postRequests[1].idempotencyKey).toBe(firstIdemKey);

      // Flushing again does nothing and creates no duplicate.
      await store.flushOutbox();
      expect(server.itemCount()).toBe(1);
    } finally {
      store.dispose();
    }
  });

  it('receives SSE delivery.ready -> begin -> injects answer -> reports result(delivered) without waitsForPerson', async () => {
    const adapter = createDurableInMemoryVaultAdapter();
    const storage = new VaultDurableStorage(adapter);
    const store = openStore(storage, {
      baseUrl: server.baseUrl,
      token: ADAPTER_TOKEN,
      vaultName: 'notebooks',
      sseInitialReconnectMs: 50,
    });
    const { tab, sentMessages } = createFakeTab(ORIGIN.conversationId);
    const deliverer = createDelivererFor(store, { tab });
    store.onDeliveryReady(itemId => {
      void deliverer.deliver(itemId);
    });

    try {
      await store.load();
      await waitFor(() => server.sseClientCount() === 1);

      const reg = await store.register({
        kind: 'decision',
        question: 'Pick color',
        options: [{ label: 'Blue' }, { label: 'Green' }],
      }, ORIGIN, TODAY);
      expect(reg.ok).toBe(true);
      if (!reg.ok) return;

      const deliveryId = server.seedAnswerAndDelivery(reg.id, { optionId: 'a', text: 'Definitely blue' }, true);

      await waitFor(() => server.getDelivery(deliveryId)?.state === 'delivered');

      expect(sentMessages).toHaveLength(1);
      expect(sentMessages[0]).toContain(inboxMarker(reg.id));
      expect(sentMessages[0]).toContain('Chosen: Blue');
      expect(sentMessages[0]).toContain('Written: Definitely blue');

      const resultReq = server.requests.find(r => r.url === `/api/v1/deliveries/${deliveryId}/result`);
      expect(resultReq?.body).toMatchObject({ outcome: 'delivered' });
      expect('waitsForPerson' in (resultReq?.body as Record<string, unknown>)).toBe(false);
    } finally {
      deliverer.dispose();
      store.dispose();
    }
  });

  it('delivers person_dismiss via SSE delivery.ready and reports delivered', async () => {
    const adapter = createDurableInMemoryVaultAdapter();
    const storage = new VaultDurableStorage(adapter);
    const store = openStore(storage, {
      baseUrl: server.baseUrl,
      token: ADAPTER_TOKEN,
    });
    const { tab, sentMessages } = createFakeTab(ORIGIN.conversationId);
    const deliverer = createDelivererFor(store, { tab });
    store.onDeliveryReady(itemId => {
      void deliverer.deliver(itemId);
    });

    try {
      await store.load();
      await waitFor(() => server.sseClientCount() === 1);

      const reg = await store.register({ kind: 'task', question: 'Dismiss me' }, ORIGIN, TODAY);
      expect(reg.ok).toBe(true);
      if (!reg.ok) return;

      const deliveryId = server.seedPersonDismiss(reg.id, true);
      await waitFor(() => server.getDelivery(deliveryId)?.state === 'delivered');

      expect(sentMessages).toHaveLength(1);
      expect(sentMessages[0]).toContain(inboxMarker(reg.id));
      expect(sentMessages[0]).toContain('not needed');
    } finally {
      deliverer.dispose();
      store.dispose();
    }
  });

  it('reports skipped + orphan when the origin conversation has been deleted', async () => {
    const adapter = createDurableInMemoryVaultAdapter();
    const storage = new VaultDurableStorage(adapter);
    const store = openStore(storage, {
      baseUrl: server.baseUrl,
      token: ADAPTER_TOKEN,
      autoConnectSse: false,
    });
    const deliverer = createDelivererFor(store, { tab: null, conversationExists: false });

    try {
      await store.load();
      const reg = await store.register({ kind: 'task', question: 'Gone thread' }, ORIGIN, TODAY);
      expect(reg.ok).toBe(true);
      if (!reg.ok) return;

      const deliveryId = server.seedAnswerAndDelivery(reg.id, { text: 'Done' }, false);
      await store.resync();

      const outcome = await deliverer.deliver(reg.id);
      expect(outcome).toBe('skipped');
      expect(server.getDelivery(deliveryId)?.state).toBe('skipped');
      expect(server.getRecord(reg.id)?.item.status).toBe('orphaned');

      const orphanReq = server.requests.find(r => r.url === `/api/v1/items/${reg.id}/orphan`);
      expect(orphanReq?.body).toEqual({ reason: 'target_missing' });
    } finally {
      deliverer.dispose();
      store.dispose();
    }
  });

  describe('lists only the items of its own vault', () => {
    const storeFor = (vaultName: string, vaultId?: string, extra: Partial<WordstationInboxStoreOptions> = {}) =>
      new WordstationInboxStore(new VaultDurableStorage(createDurableInMemoryVaultAdapter()), {
        baseUrl: server.baseUrl, token: ADAPTER_TOKEN, vaultName, vaultId, autoConnectSse: false, ...extra,
      });
    const questions = (store: WordstationInboxStore) => store.entries().map(entry => entry.item.question);

    it.each([
      ['another vault', ['notebooks', 'pc-1'], ['work', 'pc-1b'], []],
      ['a vault of the same name on another computer', ['notebooks', 'pc-1'], ['notebooks', 'pc-2'], []],
      ['the same vault, renamed since', ['notebooks', 'pc-1'], ['notes', 'pc-1'], ['Run this']],
      ['an older build of the same name', ['notebooks', undefined], ['notebooks', 'pc-1'], ['Run this']],
      ['an older build of another name', ['work', undefined], ['notebooks', 'pc-1'], []],
    ] as const)('registered by %s', async (_name, by, here, expected) => {
      const owner = storeFor(by[0], by[1]);
      const store = storeFor(here[0], here[1]);
      try {
        await owner.load();
        const reg = await owner.register({ kind: 'task', question: 'Run this' }, ORIGIN, TODAY);
        expect(questions(owner)).toEqual(['Run this']);
        await store.load();
        expect(questions(store)).toEqual(expected);
        expect(reg.ok && store.deliversHere(reg.id)).toBe(expected.length > 0);
      } finally {
        owner.dispose();
        store.dispose();
      }
    });

    it('takes an item that names no vault by its conversation', async () => {
      const unnamed = openStore(new VaultDurableStorage(createDurableInMemoryVaultAdapter()), {
        baseUrl: server.baseUrl, token: ADAPTER_TOKEN, autoConnectSse: false,
      });
      const here = storeFor('notebooks', 'pc-1', { conversationIds: () => new Set([ORIGIN.conversationId]) });
      const elsewhere = storeFor('notebooks', 'pc-2', { conversationIds: () => new Set(['another']) });
      try {
        await unnamed.load();
        await unnamed.register({ kind: 'task', question: 'Run this' }, ORIGIN, TODAY);
        await here.load();
        await elsewhere.load();
        expect(questions(here)).toEqual(['Run this']);
        expect(questions(elsewhere)).toEqual([]);
      } finally {
        for (const store of [unnamed, here, elsewhere]) store.dispose();
      }
    });

    it('delivers the answer to an item that names no vault only where its conversation is', async () => {
      const unnamed = storeFor('', undefined, { vaultName: undefined });
      const here = storeFor('notebooks', 'pc-1', { conversationIds: () => new Set([ORIGIN.conversationId]) });
      const elsewhere = storeFor('notebooks', 'pc-2', { conversationIds: () => new Set(['another']) });
      const unsure = storeFor('notebooks', 'pc-3');
      const { tab } = createFakeTab(ORIGIN.conversationId);
      const deliverer = createDelivererFor(here, { tab });
      const others = [elsewhere, unsure].map(store => ({
        store, deliverer: createDelivererFor(store, { tab: null, conversationExists: false }),
      }));
      try {
        await unnamed.load();
        const reg = await unnamed.register({ kind: 'task', question: 'Run this' }, ORIGIN, TODAY);
        if (!reg.ok) throw new Error(reg.message);
        const deliveryId = server.seedAnswerAndDelivery(reg.id, { text: 'Done' }, false);

        // The others hear of it first.
        for (const other of others) {
          await other.store.load();
          expect(await other.deliverer.deliver(reg.id)).toBe('pending');
          expect(await other.store.skipDelivery(reg.id)).toMatchObject({ ok: false });
        }
        expect(server.getDelivery(deliveryId)?.state).toBe('pending');
        expect(server.getRecord(reg.id)?.item.status).toBe('answered');

        await here.load();
        expect(await deliverer.deliver(reg.id)).toBe('delivered');
      } finally {
        deliverer.dispose();
        others.forEach(other => other.deliverer.dispose());
        for (const store of [unnamed, here, elsewhere, unsure]) store.dispose();
      }
    });

    it('keeps the same question of a synced conversation apart on each computer, and one on a retry', async () => {
      const ask = (store: WordstationInboxStore) =>
        store.register({ kind: 'task', question: 'Run this' }, ORIGIN, TODAY);
      const stores = [storeFor('notebooks', 'pc-1'), storeFor('notebooks', 'pc-2')];
      const again = storeFor('notebooks', 'pc-1');
      try {
        for (const store of stores) await store.load();
        const [one, two] = [await ask(stores[0]), await ask(stores[1])];
        if (!one.ok || !two.ok) throw new Error('not registered');
        expect(two.id).not.toBe(one.id);
        expect(stores.map(questions)).toEqual([['Run this'], ['Run this']]);

        // The same owner, before it has read its items back.
        server.failNextListWith500 = 1;
        await again.load();
        expect(await ask(again)).toMatchObject({ ok: true, id: one.id, duplicate: true });
      } finally {
        for (const store of [...stores, again]) store.dispose();
      }
    });

    it('finds its own answer behind more abandoned ones than the server lists', async () => {
      const abandoned = storeFor('notebooks', 'gone');
      const store = storeFor('notebooks', 'pc-1');
      const ready: string[] = [];
      store.onDeliveryReady(id => { if (store.deliversHere(id)) ready.push(id); });
      try {
        await abandoned.load();
        await store.load();
        for (let index = 0; index < 205; index += 1) {
          const reg = await abandoned.register(
            { kind: 'task', question: `Old ${index}` }, { ...ORIGIN, conversationId: `old-${index}` }, TODAY);
          if (!reg.ok) throw new Error(reg.message);
          server.seedAnswerAndDelivery(reg.id, { text: 'Done' }, false);
          // It learns that they are answered, or it reaches its limit of open ones.
          if (index % 40 === 39) await abandoned.resync();
        }
        const own = await store.register({ kind: 'task', question: 'New' }, ORIGIN, TODAY);
        if (!own.ok) throw new Error(own.message);
        server.seedAnswerAndDelivery(own.id, { text: 'Done' }, false);
        await store.resync();
        expect(ready).toEqual([own.id]);
        expect(await store.beginDelivery(own.id)).toMatchObject({ ok: true });
      } finally {
        abandoned.dispose();
        store.dispose();
      }
    });

    it('leaves the answer to an item Core raised to Core', async () => {
      const store = storeFor('notebooks', 'pc-1');
      try {
        await store.load();
        const reg = await store.register({ kind: 'task', question: 'Task needs you' }, ORIGIN, TODAY);
        if (!reg.ok) throw new Error(reg.message);
        const record = server.getRecord(reg.id)!;
        record.item = { ...record.item, deliverTo: { ...record.item.deliverTo, adapter: 'grimoire-core' } };
        const deliveryId = server.seedAnswerAndDelivery(reg.id, { text: 'Yes' }, false);
        await store.resync();
        expect(questions(store)).toEqual(['Task needs you']);
        expect(store.deliversHere(reg.id)).toBe(false);
        expect(await store.skipDelivery(reg.id)).toMatchObject({ ok: false });
        expect(server.getDelivery(deliveryId)?.state).toBe('pending');
      } finally {
        store.dispose();
      }
    });

    it('announces a new item only in its own vault', async () => {
      const owner = storeFor('notebooks', 'pc-1');
      const watching = ['pc-1', 'pc-2']
        .map(id => storeFor('notebooks', id, { autoConnectSse: true, sseInitialReconnectMs: 50 }));
      const told: string[][] = [[], []];
      watching.forEach((store, index) => store.onRegistered(item => told[index].push(item.question)));
      try {
        await owner.load();
        for (const store of watching) await store.load();
        await waitFor(() => server.sseClientCount() === 2);
        const reg = await owner.register({ kind: 'task', question: 'Run this' }, ORIGIN, TODAY);
        if (!reg.ok) throw new Error(reg.message);
        server.emitSse('item.registered', { itemId: reg.id });
        await waitFor(() => watching.every(store => store.get(reg.id) !== undefined));
        expect(told).toEqual([['Run this'], []]);
      } finally {
        for (const store of [owner, ...watching]) store.dispose();
      }
    });
  });

  it.each(['sse', 'resync'] as const)('leaves an answer for another vault to that vault (%s)', async via => {
    const storeFor = (vaultName: string) => openStore(
      new VaultDurableStorage(createDurableInMemoryVaultAdapter()),
      {
        baseUrl: server.baseUrl,
        token: ADAPTER_TOKEN,
        vaultName,
        ...(via === 'sse' ? { sseInitialReconnectMs: 50 } : { autoConnectSse: false }),
      },
    );
    const owner = storeFor('notebooks');
    const other = storeFor('vault');
    const { tab, sentMessages } = createFakeTab(ORIGIN.conversationId);
    const ownerDeliverer = createDelivererFor(owner, { tab });
    const otherDeliverer = createDelivererFor(other, { tab: null, conversationExists: false });
    const otherOutcomes: Array<Promise<string>> = [];
    other.onDeliveryReady(itemId => { otherOutcomes.push(otherDeliverer.deliver(itemId)); });

    try {
      await owner.load();
      await other.load();
      if (via === 'sse') await waitFor(() => server.sseClientCount() === 2);
      const reg = await owner.register({ kind: 'task', question: 'Two computers' }, ORIGIN, TODAY);
      expect(reg.ok).toBe(true);
      if (!reg.ok) return;

      // The other vault hears of it first, and alone.
      const deliveryId = server.seedAnswerAndDelivery(reg.id, { text: 'Done' }, via === 'sse');
      if (via === 'resync') await other.resync();
      await waitFor(() => otherOutcomes.length > 0);
      expect(await Promise.all(otherOutcomes)).toEqual(['pending']);
      await otherDeliverer.deliverWaiting();
      expect(await other.beginDelivery(reg.id)).toMatchObject({ ok: false });
      expect(await other.skipDelivery(reg.id)).toMatchObject({ ok: false });
      expect(await other.markDeliveryFailed(reg.id, 'provider-off')).toMatchObject({ ok: false });
      await other.orphanConversation(ORIGIN.conversationId);
      expect(server.getDelivery(deliveryId)?.state).toBe('pending');
      expect(server.getRecord(reg.id)?.item.status).toBe('answered');

      await owner.resync();
      expect(await ownerDeliverer.deliver(reg.id)).toBe('delivered');
      expect(sentMessages).toHaveLength(1);
      expect(server.getDelivery(deliveryId)?.state).toBe('delivered');
    } finally {
      ownerDeliverer.dispose();
      otherDeliverer.dispose();
      owner.dispose();
      other.dispose();
    }
  });

  it.each([
    ['read on demand', false],
    ['unreadable', true],
  ] as const)('never skips or orphans an uncached item of another vault (%s)', async (_name, unreadable) => {
    const storeFor = (vaultName: string) => openStore(
      new VaultDurableStorage(createDurableInMemoryVaultAdapter()),
      { baseUrl: server.baseUrl, token: ADAPTER_TOKEN, vaultName, autoConnectSse: false },
    );
    const owner = storeFor('notebooks');
    const other = storeFor('vault');
    const { tab } = createFakeTab(ORIGIN.conversationId);
    const deliverer = createDelivererFor(owner, { tab });
    try {
      await owner.load();
      await other.load();
      const reg = await owner.register({ kind: 'task', question: 'Not read yet' }, ORIGIN, TODAY);
      expect(reg.ok).toBe(true);
      if (!reg.ok) return;
      const deliveryId = server.seedAnswerAndDelivery(reg.id, { text: 'Done' }, false);
      expect(other.get(reg.id)).toBeUndefined();
      expect(other.deliversHere(reg.id)).toBe(false);

      server.failItemDetailWith500 = unreadable;
      const from = server.requests.length;
      expect(await other.skipDelivery(reg.id)).toMatchObject({ ok: false, reason: 'unavailable' });
      expect(await other.markDeliveryFailed(reg.id, 'provider-off')).toMatchObject({ ok: false });
      expect(await other.markDelivered(reg.id)).toMatchObject({ ok: false });
      expect(await other.beginDelivery(reg.id)).toMatchObject({ ok: false });
      expect(server.requests.slice(from).filter(r => r.method === 'POST')).toEqual([]);
      server.failItemDetailWith500 = false;

      await owner.resync();
      expect(await deliverer.deliver(reg.id)).toBe('delivered');
      expect(server.getDelivery(deliveryId)?.state).toBe('delivered');
    } finally {
      deliverer.dispose();
      owner.dispose();
      other.dispose();
    }
  });

  it('reports failed with mapped errorCode when provider is disabled', async () => {
    const adapter = createDurableInMemoryVaultAdapter();
    const storage = new VaultDurableStorage(adapter);
    const store = openStore(storage, {
      baseUrl: server.baseUrl,
      token: ADAPTER_TOKEN,
      autoConnectSse: false,
    });
    const { tab } = createFakeTab(ORIGIN.conversationId);
    const deliverer = createDelivererFor(store, { tab, providerEnabled: false });

    try {
      await store.load();
      const reg = await store.register({ kind: 'task', question: 'Provider off' }, ORIGIN, TODAY);
      expect(reg.ok).toBe(true);
      if (!reg.ok) return;

      const deliveryId = server.seedAnswerAndDelivery(reg.id, { text: 'Done' }, false);
      await store.resync();

      const outcome = await deliverer.deliver(reg.id);
      expect(outcome).toBe('failed');
      expect(server.getDelivery(deliveryId)?.state).toBe('failed');
      expect(server.getDelivery(deliveryId)?.lastErrorCode).toBe('provider_disabled');

      const resultReq = server.requests.find(r => r.url === `/api/v1/deliveries/${deliveryId}/result`);
      expect('waitsForPerson' in (resultReq?.body as Record<string, unknown>)).toBe(false);
    } finally {
      deliverer.dispose();
      store.dispose();
    }
  });

  it('prevents duplicate injection when [Grimoire inbox <id>] is already in the transcript', async () => {
    const adapter = createDurableInMemoryVaultAdapter();
    const storage = new VaultDurableStorage(adapter);
    const store = openStore(storage, {
      baseUrl: server.baseUrl,
      token: ADAPTER_TOKEN,
      autoConnectSse: false,
    });

    try {
      await store.load();
      const reg = await store.register({ kind: 'task', question: 'Already delivered' }, ORIGIN, TODAY);
      expect(reg.ok).toBe(true);
      if (!reg.ok) return;

      const deliveryId = server.seedAnswerAndDelivery(reg.id, { text: 'Done' }, false);
      await store.resync();

      const { tab, sentMessages } = createFakeTab(ORIGIN.conversationId, [{
        role: 'user',
        content: `${inboxMarker(reg.id)} User's report on your task "Already delivered": the task is done.`,
      }]);
      const deliverer = createDelivererFor(store, { tab });
      try {
        const outcome = await deliverer.deliver(reg.id);
        expect(outcome).toBe('delivered');
        expect(sentMessages).toHaveLength(0);
        expect(server.getDelivery(deliveryId)?.state).toBe('delivered');
      } finally {
        deliverer.dispose();
      }
    } finally {
      store.dispose();
    }
  });

  it('reconnects after SSE disconnect, handles resyncRequired: true, and recovers pending deliveries', async () => {
    const adapter = createDurableInMemoryVaultAdapter();
    const storage = new VaultDurableStorage(adapter);
    const store = openStore(storage, {
      baseUrl: server.baseUrl,
      token: ADAPTER_TOKEN,
      sseInitialReconnectMs: 40,
      sseMaxReconnectMs: 200,
    });
    const { tab, sentMessages } = createFakeTab(ORIGIN.conversationId);
    const deliverer = createDelivererFor(store, { tab });
    store.onDeliveryReady(itemId => {
      void deliverer.deliver(itemId);
    });

    try {
      await store.load();
      await waitFor(() => server.sseClientCount() === 1);

      const reg = await store.register({ kind: 'task', question: 'Survive disconnect' }, ORIGIN, TODAY);
      expect(reg.ok).toBe(true);
      if (!reg.ok) return;

      // Simulate server restart / instance change while disconnected.
      server.disconnectAllSse();
      server.instanceId = 'inst-2';
      server.forceResyncOnNextHello = true;
      const deliveryId = server.seedAnswerAndDelivery(reg.id, { text: 'Answered while offline' }, false);

      await waitFor(() => server.getDelivery(deliveryId)?.state === 'delivered');
      expect(sentMessages).toHaveLength(1);
      expect(sentMessages[0]).toContain(inboxMarker(reg.id));

      const reconnectSseReq = server.requests.filter(r => r.url.startsWith('/api/v1/events'))[1];
      expect(reconnectSseReq?.url).toContain('lastInstanceId=inst-1');
    } finally {
      deliverer.dispose();
      store.dispose();
    }
  });

  it('supports withdraw, childStatus, and safe switching between local and wordstation without dual-writing', async () => {
    const adapter = createDurableInMemoryVaultAdapter();
    const storage = new VaultDurableStorage(adapter);

    // 1. Wordstation mode: register, childStatus, withdraw -> never touches .grimoire/inbox/
    const remote = openStore(storage, {
      baseUrl: server.baseUrl,
      token: ADAPTER_TOKEN,
      autoConnectSse: false,
    });
    await remote.load();
    const remoteReg = await remote.register({ kind: 'task', question: 'Remote task' }, ORIGIN, TODAY);
    expect(remoteReg.ok).toBe(true);
    if (!remoteReg.ok) return;

    const childStatus = await remote.childStatus('conv-pm-1', undefined);
    expect(childStatus.text).toContain(remoteReg.id);
    expect(Number(childStatus.cursor)).toBeGreaterThan(0);

    const wd = await remote.withdraw(remoteReg.id, ORIGIN.conversationId);
    expect(wd).toEqual({ ok: true, id: remoteReg.id });
    expect([...adapter.files.keys()].filter(k => k.startsWith(`${INBOX_PATH}/`))).toEqual([]);
    remote.dispose();

    // 2. Switch back to local mode: writes to .grimoire/inbox/ and does not hit wordstation
    const reqCountBeforeLocal = server.requests.length;
    const local = new InboxStore(storage);
    await local.load();
    const localReg = await local.register({ kind: 'task', question: 'Local task' }, ORIGIN, TODAY);
    expect(localReg.ok).toBe(true);
    expect([...adapter.files.keys()].filter(k => k.startsWith(`${INBOX_PATH}/`)).length).toBe(1);
    expect(server.requests.length).toBe(reqCountBeforeLocal);
  });

  it('quarantines corrupt outbox JSON and reports it via unreadable()', async () => {
    const rawCorrupt = '{not valid json!!!';
    const adapter = createDurableInMemoryVaultAdapter({
      [INBOX_REMOTE_OUTBOX_PATH]: rawCorrupt,
    });
    const storage = new VaultDurableStorage(adapter);
    const store = openStore(storage, {
      baseUrl: server.baseUrl,
      token: ADAPTER_TOKEN,
      autoConnectSse: false,
      now: () => 1700000000000,
    });
    try {
      await store.load();
      const unreadable = store.unreadable();
      expect(unreadable).toHaveLength(1);
      expect(unreadable[0]).toEqual({
        id: 'remote-outbox',
        reason: 'corrupt',
        path: `${INBOX_REMOTE_OUTBOX_QUARANTINE_DIR}/remote-outbox-corrupt-1700000000000.json`,
      });
      expect(adapter.files.get(unreadable[0].path)).toBe(rawCorrupt);
      expect(adapter.files.has(INBOX_REMOTE_OUTBOX_PATH)).toBe(false);
    } finally {
      store.dispose();
    }
  });

  it('recovers valid outbox entries while quarantining partial invalid entries into unreadable()', async () => {
    const validEntry = {
      localId: 'pending_valid_1',
      idempotencyKey: 'grimoire-reg-valid-1',
      payload: {
        type: 'task',
        title: 'Valid task',
        question: 'Valid task question',
        allowFreeform: true,
        source: {
          system: 'grimoire',
          key: 'grimoire:conv-dev-1:abc',
          displayName: 'Dev',
          ref: { conversationId: 'conv-dev-1', providerId: 'claude' },
        },
        deliverTo: {
          mode: 'adapter',
          adapter: 'grimoire',
          target: { conversationId: 'conv-dev-1', providerId: 'claude' },
          idempotencyGuarantee: 'guaranteed',
        },
        dangerLevel: 'normal',
      },
      origin: ORIGIN,
      createdAt: 1700000000000,
      attempts: 1,
    };
    const rawPartial = JSON.stringify({
      version: 1,
      entries: [validEntry, { broken: true }],
    });
    const adapter = createDurableInMemoryVaultAdapter({
      [INBOX_REMOTE_OUTBOX_PATH]: rawPartial,
    });
    const storage = new VaultDurableStorage(adapter);
    // Keep server failing so validEntry stays in outbox and we can inspect recovery
    server.failNextPostsWith500 = 1;
    const store = openStore(storage, {
      baseUrl: server.baseUrl,
      token: ADAPTER_TOKEN,
      autoConnectSse: false,
      now: () => 1700000001234,
    });
    try {
      await store.load();
      expect(store.get('pending_valid_1')).toBeDefined();
      const unreadable = store.unreadable();
      expect(unreadable).toHaveLength(1);
      expect(unreadable[0]).toEqual({
        id: 'remote-outbox-partial',
        reason: 'corrupt',
        path: `${INBOX_REMOTE_OUTBOX_QUARANTINE_DIR}/remote-outbox-partial-1700000001234.json`,
      });
      expect(adapter.files.get(unreadable[0].path)).toBe(rawPartial);
    } finally {
      store.dispose();
    }
  });

  it('rejects nested-corrupt outbox entries with empty payload/partial origin, quarantines them, and allows subsequent register()', async () => {
    const rawNestedCorrupt = JSON.stringify({
      version: 1,
      entries: [{
        localId: 'pending_nested_corrupt',
        idempotencyKey: 'grimoire-reg-nested-corrupt',
        createdAt: 1700000000000,
        attempts: 1,
        payload: {},
        origin: { conversationId: 'conv-1' },
      }],
    });
    const adapter = createDurableInMemoryVaultAdapter({
      [INBOX_REMOTE_OUTBOX_PATH]: rawNestedCorrupt,
    });
    const storage = new VaultDurableStorage(adapter);
    const store = openStore(storage, {
      baseUrl: server.baseUrl,
      token: ADAPTER_TOKEN,
      autoConnectSse: false,
      now: () => 1700000002222,
    });
    try {
      await store.load();
      expect(store.entries()).toHaveLength(0);
      const unreadable = store.unreadable();
      expect(unreadable).toHaveLength(1);
      expect(unreadable[0]).toEqual({
        id: 'remote-outbox-partial',
        reason: 'corrupt',
        path: `${INBOX_REMOTE_OUTBOX_QUARANTINE_DIR}/remote-outbox-partial-1700000002222.json`,
      });
      expect(adapter.files.get(unreadable[0].path)).toBe(rawNestedCorrupt);
      expect(adapter.files.has(INBOX_REMOTE_OUTBOX_PATH)).toBe(false);

      // Registering a new item from the same conversation conv-1 must succeed without throwing
      const reg = await store.register(
        { kind: 'task', question: 'Follow-up after nested corruption' },
        { conversationId: 'conv-1', providerId: 'claude', threadTitle: 'Conv 1' },
        TODAY,
      );
      expect(reg).toMatchObject({ ok: true, id: 'itm_1', duplicate: false });
    } finally {
      store.dispose();
    }
  });

  it('rejects and quarantines outbox entries with missing title, missing dangerLevel, or null detail/dueAt', async () => {
    const basePayload = {
      type: 'task',
      title: 'Valid title',
      question: 'Valid question',
      allowFreeform: true,
      source: {
        system: 'grimoire',
        key: 'grimoire:conv-dev-1:abc',
        displayName: 'Dev',
        ref: { conversationId: 'conv-dev-1', providerId: 'claude' },
      },
      deliverTo: {
        mode: 'adapter',
        adapter: 'grimoire',
        target: { conversationId: 'conv-dev-1', providerId: 'claude' },
        idempotencyGuarantee: 'guaranteed',
      },
      dangerLevel: 'normal',
    };
    const makeEntry = (id: string, payload: Record<string, unknown>) => ({
      localId: id,
      idempotencyKey: `grimoire-reg-${id}`,
      createdAt: 1700000000000,
      attempts: 1,
      origin: ORIGIN,
      payload,
    });
    const { title: _noTitle, ...withoutTitle } = basePayload;
    const { dangerLevel: _noDanger, ...withoutDangerLevel } = basePayload;
    const rawInvalid = JSON.stringify({
      version: 1,
      entries: [
        makeEntry('missing-title', withoutTitle),
        makeEntry('missing-danger', withoutDangerLevel),
        makeEntry('null-detail', { ...basePayload, detail: null }),
        makeEntry('null-dueAt', { ...basePayload, dueAt: null }),
      ],
    });
    const adapter = createDurableInMemoryVaultAdapter({
      [INBOX_REMOTE_OUTBOX_PATH]: rawInvalid,
    });
    const storage = new VaultDurableStorage(adapter);
    const store = openStore(storage, {
      baseUrl: server.baseUrl,
      token: ADAPTER_TOKEN,
      autoConnectSse: false,
      now: () => 1700000003333,
    });
    try {
      await store.load();
      expect(store.entries()).toHaveLength(0);
      const unreadable = store.unreadable();
      expect(unreadable).toHaveLength(1);
      expect(unreadable[0]).toEqual({
        id: 'remote-outbox-partial',
        reason: 'corrupt',
        path: `${INBOX_REMOTE_OUTBOX_QUARANTINE_DIR}/remote-outbox-partial-1700000003333.json`,
      });
      expect(adapter.files.get(unreadable[0].path)).toBe(rawInvalid);
      expect(adapter.files.has(INBOX_REMOTE_OUTBOX_PATH)).toBe(false);
    } finally {
      store.dispose();
    }
  });

  it('retains permanent 4xx outbox entries as failed instead of deleting them and supports explicit retry/discard', async () => {
    const adapter = createDurableInMemoryVaultAdapter();
    const storage = new VaultDurableStorage(adapter);
    // Initial register hits 500 -> queued to outbox
    server.failNextPostsWith500 = 1;

    const store = openStore(storage, {
      baseUrl: server.baseUrl,
      token: ADAPTER_TOKEN,
      autoConnectSse: false,
      outboxRetryMs: 60_000,
      now: () => 1700000005555,
    });
    try {
      await store.load();
      const reg = await store.register({ kind: 'task', question: 'Permanent 4xx test' }, ORIGIN, TODAY);
      expect(reg.ok).toBe(true);
      if (!reg.ok) return;

      // Flush receives 400 VALIDATION_ERROR -> must NOT be deleted
      server.failNextPostsWith400 = 1;
      await store.flushOutbox();

      expect(adapter.files.has(INBOX_REMOTE_OUTBOX_PATH)).toBe(true);
      const failed = store.failedOutboxEntries();
      expect(failed).toHaveLength(1);
      expect(failed[0]).toMatchObject({
        localId: reg.id,
        state: 'failed',
        lastErrorCode: 'VALIDATION_ERROR',
        lastErrorMessage: 'Invalid item payload',
        failedAt: 1700000005555,
      });
      // Permanently failed entries are NOT mixed into normal open items; they are surfaced via failedRegistrations()
      expect(store.get(reg.id)).toBeUndefined();
      expect(store.entries()).toHaveLength(0);
      expect(store.failedRegistrations()).toEqual([{
        id: reg.id,
        question: 'Permanent 4xx test',
        threadTitle: ORIGIN.threadTitle,
        errorCode: 'VALIDATION_ERROR',
        errorMessage: 'Invalid item payload',
        failedAt: 1700000005555,
      }]);

      // Automatic flushOutbox skips permanently failed entries
      const postCountBefore = server.requests.filter(r => r.method === 'POST' && r.url === '/api/v1/items').length;
      await store.flushOutbox();
      expect(server.requests.filter(r => r.method === 'POST' && r.url === '/api/v1/items').length).toBe(postCountBefore);

      // Explicit retry resets to pending and succeeds when server accepts it
      const retried = await store.retryFailedRegistration(reg.id);
      expect(retried).toBe(true);
      expect(store.failedOutboxEntries()).toHaveLength(0);
      expect(store.failedRegistrations()).toHaveLength(0);
      expect(adapter.files.has(INBOX_REMOTE_OUTBOX_PATH)).toBe(false);
      expect(server.itemCount()).toBe(1);
    } finally {
      store.dispose();
    }
  });

  it('decouples skipDelivery delivery-result failure from orphan success (never forges skipped)', async () => {
    const adapter = createDurableInMemoryVaultAdapter();
    const storage = new VaultDurableStorage(adapter);
    const store = openStore(storage, {
      baseUrl: server.baseUrl,
      token: ADAPTER_TOKEN,
      autoConnectSse: false,
    });
    try {
      await store.load();
      const reg = await store.register({ kind: 'task', question: 'Partial skip A' }, ORIGIN, TODAY);
      expect(reg.ok).toBe(true);
      if (!reg.ok) return;

      const deliveryId = server.seedAnswerAndDelivery(reg.id, { text: 'Done' }, false);
      await store.resync();

      // (a) /deliveries/:id/result fails with 500, /items/:id/orphan succeeds with 200
      server.failNextDeliveryResultWith500 = 1;
      const result = await store.skipDelivery(reg.id);
      expect(result.ok).toBe(false);
      expect(server.getRecord(reg.id)?.item.status).toBe('orphaned');
      expect(server.getDelivery(deliveryId)?.state).toBe('delivering');
      // Local cache reflects orphaned item, but NEVER forged delivery.state === 'skipped'
      expect(store.get(reg.id)?.status).toBe('orphaned');
      expect(store.get(reg.id)?.delivery?.state).not.toBe('skipped');
    } finally {
      store.dispose();
    }
  });

  it('decouples skipDelivery delivery-result success from orphan failure (never forges orphaned)', async () => {
    const adapter = createDurableInMemoryVaultAdapter();
    const storage = new VaultDurableStorage(adapter);
    const store = openStore(storage, {
      baseUrl: server.baseUrl,
      token: ADAPTER_TOKEN,
      autoConnectSse: false,
    });
    try {
      await store.load();
      const reg = await store.register({ kind: 'task', question: 'Partial skip B' }, ORIGIN, TODAY);
      expect(reg.ok).toBe(true);
      if (!reg.ok) return;

      const deliveryId = server.seedAnswerAndDelivery(reg.id, { text: 'Done' }, false);
      await store.resync();

      // (b) /deliveries/:id/result succeeds with 200, /items/:id/orphan fails with 500
      server.failNextOrphanWith500 = 1;
      const result = await store.skipDelivery(reg.id);
      expect(result.ok).toBe(false);
      expect(server.getDelivery(deliveryId)?.state).toBe('skipped');
      expect(server.getRecord(reg.id)?.item.status).toBe('answered');
      // Local cache reflects skipped delivery, but NEVER forged item.status === 'orphaned'
      expect(store.get(reg.id)?.delivery?.state).toBe('skipped');
      expect(store.get(reg.id)?.status).toBe('answered');
    } finally {
      store.dispose();
    }
  });

  describe('connection status transitions and testWordstationConnection', () => {
    it('tracks initial resync failure -> disconnected and reconnect() -> connected with onChange notifications', async () => {
      const adapter = createDurableInMemoryVaultAdapter();
      const storage = new VaultDurableStorage(adapter);
      server.failNextListWith500 = 1;

      const store = openStore(storage, {
        baseUrl: server.baseUrl,
        token: ADAPTER_TOKEN,
        autoConnectSse: false,
      });
      const states: string[] = [];
      store.onChange(() => {
        states.push(store.connectionStatus().state);
      });

      try {
        expect(store.connectionStatus().state).toBe('connecting');
        await store.load();

        const afterLoad = store.connectionStatus();
        expect(afterLoad.backend).toBe('wordstation');
        expect(afterLoad.state).toBe('disconnected');
        expect(afterLoad.targetUrl).toBe(server.baseUrl);
        expect(afterLoad.errorCode).toBe('INTERNAL_ERROR');
        expect(afterLoad.reason).toContain('List unavailable');
        expect(states).toContain('disconnected');

        const afterReconnect = await store.reconnect();
        expect(afterReconnect.state).toBe('connected');
        expect(afterReconnect.reason).toBeUndefined();
        expect(afterReconnect.errorCode).toBeUndefined();
        expect(states[states.length - 1]).toBe('connected');
      } finally {
        store.dispose();
      }
    });

    it('transitions to disconnected on SSE disconnect and back to connected after SSE reconnects', async () => {
      const adapter = createDurableInMemoryVaultAdapter();
      const storage = new VaultDurableStorage(adapter);
      const store = openStore(storage, {
        baseUrl: server.baseUrl,
        token: ADAPTER_TOKEN,
        autoConnectSse: true,
        sseInitialReconnectMs: 40,
        sseMaxReconnectMs: 80,
      });
      const observedStates: string[] = [];
      store.onChange(() => {
        observedStates.push(store.connectionStatus().state);
      });

      try {
        await store.load();
        await new Promise(resolve => setTimeout(resolve, 60));
        expect(store.connectionStatus().state).toBe('connected');

        server.disconnectAllSse();
        await new Promise(resolve => setTimeout(resolve, 20));
        expect(observedStates).toContain('disconnected');

        // Wait for automatic SSE reconnect + hello resync.
        await new Promise(resolve => setTimeout(resolve, 160));
        expect(store.connectionStatus().state).toBe('connected');
      } finally {
        store.dispose();
      }
    });

    it('marks disconnected on auth error without leaking the adapter token in status reason', async () => {
      const adapter = createDurableInMemoryVaultAdapter();
      const storage = new VaultDurableStorage(adapter);
      const wrongSecret = 'ws_adp_wrong_super_secret_token_999';
      server.echoAuthInError = true;

      const store = openStore(storage, {
        baseUrl: server.baseUrl,
        token: wrongSecret,
        autoConnectSse: false,
      });
      try {
        await store.load();
        const status = store.connectionStatus();
        expect(status.state).toBe('disconnected');
        expect(status.errorCode).toBe('UNAUTHORIZED');
        expect(status.reason).toBeDefined();
        expect(status.reason).not.toContain(wrongSecret);
      } finally {
        store.dispose();
      }
    });

    it('reports pending outbox count in connectionStatus while server is unreachable', async () => {
      const adapter = createDurableInMemoryVaultAdapter();
      const storage = new VaultDurableStorage(adapter);
      const store = openStore(storage, {
        baseUrl: server.baseUrl,
        token: ADAPTER_TOKEN,
        autoConnectSse: false,
        outboxRetryMs: 60_000,
      });
      try {
        await store.load();
        expect(store.connectionStatus().state).toBe('connected');
        expect(store.connectionStatus().pendingOutboxCount).toBe(0);

        server.failNextPostsWith500 = 1;
        const reg = await store.register({ kind: 'task', question: 'Queued while offline' }, ORIGIN, TODAY);
        expect(reg.ok).toBe(true);

        const status = store.connectionStatus();
        expect(status.state).toBe('disconnected');
        expect(status.pendingOutboxCount).toBe(1);
      } finally {
        store.dispose();
      }
    });

    it('testWordstationConnection verifies success, auth failure (without leaking token), and invalid URL', async () => {
      const ok = await testWordstationConnection({
        baseUrl: server.baseUrl,
        token: ADAPTER_TOKEN,
      });
      expect(ok).toEqual({ ok: true, targetUrl: server.baseUrl });

      const wrongSecret = 'ws_adp_secret_must_not_leak_123';
      server.echoAuthInError = true;
      const badAuth = await testWordstationConnection({
        baseUrl: server.baseUrl,
        token: wrongSecret,
      });
      expect(badAuth).toMatchObject({ ok: false, code: 'UNAUTHORIZED' });
      expect((badAuth as { message?: string }).message).not.toContain(wrongSecret);

      const insecure = await testWordstationConnection({
        baseUrl: 'http://example.com:3840',
        token: ADAPTER_TOKEN,
      });
      expect(insecure).toMatchObject({ ok: false, code: 'INSECURE_URL' });
    });

    it('rejects embedded URL credentials and omits them from connectionStatus targetUrl and reason', async () => {
      const adapter = createDurableInMemoryVaultAdapter();
      const storage = new VaultDurableStorage(adapter);
      const store = openStore(storage, {
        baseUrl: 'https://alice:supersecret@wordstation.example.com/',
        token: ADAPTER_TOKEN,
        autoConnectSse: false,
      });
      try {
        expect(store.connectionStatus().targetUrl).toBe('https://wordstation.example.com');
        expect(store.connectionStatus().targetUrl).not.toContain('alice');
        expect(store.connectionStatus().targetUrl).not.toContain('supersecret');

        await store.load();
        const status = store.connectionStatus();
        expect(status.state).toBe('disconnected');
        expect(status.errorCode).toBe('INVALID_URL');
        expect(status.targetUrl).toBe('https://wordstation.example.com');
        expect(status.reason).toBeDefined();
        expect(status.reason).not.toContain('alice');
        expect(status.reason).not.toContain('supersecret');
      } finally {
        store.dispose();
      }
    });

    it('rejects URL query parameters and fragments and strips them from connectionStatus targetUrl', async () => {
      const adapter = createDurableInMemoryVaultAdapter();
      const storage = new VaultDurableStorage(adapter);
      const store = openStore(storage, {
        baseUrl: 'http://127.0.0.1:3840/?api_key=secret_query_param#secret_fragment',
        token: ADAPTER_TOKEN,
        autoConnectSse: false,
      });
      try {
        expect(store.connectionStatus().targetUrl).toBe('http://127.0.0.1:3840');
        expect(store.connectionStatus().targetUrl).not.toContain('secret_query_param');
        expect(store.connectionStatus().targetUrl).not.toContain('secret_fragment');

        await store.load();
        const status = store.connectionStatus();
        expect(status.state).toBe('disconnected');
        expect(status.errorCode).toBe('INVALID_URL');
        expect(status.targetUrl).toBe('http://127.0.0.1:3840');
        expect(status.reason).toBeDefined();
        expect(status.reason).not.toContain('secret_query_param');
        expect(status.reason).not.toContain('secret_fragment');
      } finally {
        store.dispose();
      }
    });

    it('suppresses notifications after dispose() even when async load/resync finishes later', async () => {
      const adapter = createDurableInMemoryVaultAdapter();
      const storage = new VaultDurableStorage(adapter);
      const store = openStore(storage, {
        baseUrl: server.baseUrl,
        token: ADAPTER_TOKEN,
        autoConnectSse: false,
      });

      const onChange = jest.fn();
      const onRegistered = jest.fn();
      const onDeliveryReady = jest.fn();
      store.onChange(onChange);
      store.onRegistered(onRegistered);
      store.onDeliveryReady(onDeliveryReady);

      const loadPromise = store.load();
      store.dispose();
      await loadPromise;

      expect(onChange).not.toHaveBeenCalled();
      expect(onRegistered).not.toHaveBeenCalled();
      expect(onDeliveryReady).not.toHaveBeenCalled();
    });
  });
});
