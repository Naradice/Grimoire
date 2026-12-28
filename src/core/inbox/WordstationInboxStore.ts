import { createHash, randomUUID } from 'node:crypto';

import type { DurableStorage } from '../persistence/DurableStorage';
import type {
  AskHumanArgs,
  AskHumanOutcome,
  ClarifyHumanRequestOutcome,
  InboxStatusCursorInput,
  InboxStatusOutcome,
  WithdrawHumanRequestOutcome,
} from './askHuman';
import type {
  FailedInboxRegistration,
  InboxBackend,
  InboxChangeResult,
  InboxConnectionState,
  InboxConnectionStatus,
} from './InboxBackend';
import { summarizeChildInbox } from './inboxStatus';
import type {
  InboxDeliveryError,
  InboxEntry,
  InboxItem,
  InboxOrigin,
  UnreadableInboxRecord,
} from './types';
import { INBOX_LIMITS, normalizeQuestion, validateAskHumanArgs } from './validation';
import {
  sanitizeWordstationDisplayUrl,
  WordstationHttpClient,
  type WordstationHttpResult,
  type WordstationRequestOptions,
  WordstationSseClient,
  type WordstationSseDisconnectReason,
  type WordstationSseMessage,
} from './wordstationClient';
import { WordstationOutbox, type WordstationOutboxEntry } from './wordstationOutbox';
import {
  buildWordstationCreateItemPayload,
  deriveSourceKey,
  formatWordstationChildStatus,
  mapGrimoireErrorCodeToWordstation,
  mapWordstationErrorCodeToGrimoire,
  mapWordstationItemToInboxItem,
  redactWordstationSecret,
  type WordstationChildStatusResponse,
  type WordstationDeliveryEvent,
  type WordstationDeliverySummary,
  type WordstationHelloEvent,
  type WordstationItem,
  type WordstationItemDetailResponse,
  type WordstationItemEvent,
  type WordstationItemListEntry,
  type WordstationItemVault,
  wordstationItemVault,
  type WordstationPendingDeliveriesResponse,
} from './wordstationProtocol';

export interface WordstationInboxStoreOptions {
  readonly baseUrl: string;
  readonly token: string;
  /**
   * The person's paired session, read at each use so that pairing takes effect
   * without a reload. Used by `answer` and `dismiss` only.
   */
  readonly getHumanToken?: () => string;
  readonly vaultName?: string;
  /** This vault on this computer, which its name alone does not tell from a copy elsewhere. */
  readonly vaultId?: string;
  /** The conversations of this vault, by every id an item may give, for items that name no vault. */
  readonly conversationIds?: () => ReadonlySet<string>;
  readonly leaseOwner?: string;
  readonly now?: () => number;
  readonly newId?: () => string;
  readonly requestTimeoutMs?: number;
  readonly outboxRetryMs?: number;
  readonly sseInitialReconnectMs?: number;
  readonly sseMaxReconnectMs?: number;
  readonly autoConnectSse?: boolean;
}

interface CachedRemoteEntry {
  readonly item: InboxItem;
  readonly updatedAt: number;
  readonly revision: number;
  /** The vault the answer goes to, when the item names one. */
  readonly vault?: WordstationItemVault;
  /** Who delivers the answer: this plugin, or Core for an item it raised itself. */
  readonly adapter?: string;
}

interface DeliveryLeaseState {
  readonly deliveryId: string;
  readonly leased: boolean;
}

const DEFAULT_OUTBOX_RETRY_MS = 15_000;
const DEFAULT_LEASE_SECONDS = 60;
const ADAPTER = 'grimoire';
/** The most waiting deliveries the server lists. It has no way to ask for those after them. */
const PENDING_LIMIT = 200;

function parseJsonObject<T>(raw: string): T | null {
  try {
    const parsed: unknown = JSON.parse(raw);
    if (parsed && typeof parsed === 'object') {
      return parsed as T;
    }
  } catch {
    // ignore malformed SSE JSON
  }
  return null;
}

function parseIsoMs(iso: string | undefined, fallback: number): number {
  if (!iso) return fallback;
  const parsed = Date.parse(iso);
  return Number.isNaN(parsed) ? fallback : parsed;
}

function registeredOutcome(item: InboxItem, duplicate: boolean): AskHumanOutcome {
  return {
    ok: true,
    id: item.id,
    title: item.title,
    duplicate,
    options: (item.options ?? []).map(option => ({ id: option.id, label: option.label })),
  };
}

function otherVaultResult(id: string): InboxChangeResult {
  return { ok: false, reason: 'unavailable', message: `Inbox item ${id} belongs to another vault, which delivers it.` };
}

const PAIRING_NEEDED_MESSAGE =
  'Connect Grimoire to wordstation to answer here (Grimoire settings, "Connection code"), '
  + 'or answer in the wordstation web UI.';

/**
 * Remote `InboxBackend` connected to a wordstation server over HTTP + SSE.
 *
 * Never writes to `.grimoire/inbox/*.json`; offline registrations are queued in
 * `.grimoire/inbox-remote-outbox.json` and flushed with the same `Idempotency-Key`
 * once the server becomes reachable again.
 */
export class WordstationInboxStore implements InboxBackend {
  private readonly http: WordstationHttpClient;
  private readonly outbox: WordstationOutbox;
  private readonly sse: WordstationSseClient | null;
  private readonly baseUrl: string;
  private readonly token: string;
  private readonly getHumanToken: () => string;
  private readonly requestTimeoutMs: number | undefined;
  private readonly vaultName?: string;
  private readonly vaultId?: string;
  private readonly conversationIds?: () => ReadonlySet<string>;
  private readonly leaseOwner: string;
  private readonly now: () => number;
  private readonly newId: () => string;
  private readonly outboxRetryMs: number;

  private readonly cache = new Map<string, CachedRemoteEntry>();
  private readonly deliveryByItemId = new Map<string, DeliveryLeaseState>();
  private readonly listeners = new Set<() => void>();
  private readonly registrationListeners = new Set<(item: InboxItem) => void>();
  private readonly deliveryReadyListeners = new Set<(itemId: string) => void>();

  private loaded = false;
  private disposed = false;
  private needsReconnectResync = false;
  private connectionState: InboxConnectionState = 'connecting';
  private connectionReason: string | undefined;
  private connectionErrorCode: string | undefined;
  private connectionUpdatedAt: number;
  private registrationQueue: Promise<unknown> = Promise.resolve();
  private outboxFlushPromise: Promise<void> | null = null;
  private resyncPromise: Promise<void> | null = null;
  private outboxRetryTimer: number | null = null;

  constructor(storage: DurableStorage, options: WordstationInboxStoreOptions) {
    this.now = options.now ?? Date.now;
    this.newId = options.newId ?? randomUUID;
    this.baseUrl = sanitizeWordstationDisplayUrl(options.baseUrl);
    this.token = options.token;
    this.getHumanToken = options.getHumanToken ?? (() => '');
    this.requestTimeoutMs = options.requestTimeoutMs;
    this.vaultName = options.vaultName;
    this.vaultId = options.vaultId;
    this.conversationIds = options.conversationIds;
    this.leaseOwner = options.leaseOwner ?? `grimoire-${this.newId().slice(0, 8)}`;
    this.outboxRetryMs = options.outboxRetryMs ?? DEFAULT_OUTBOX_RETRY_MS;
    this.connectionUpdatedAt = this.now();

    this.http = new WordstationHttpClient({
      baseUrl: options.baseUrl,
      token: options.token,
      ...(options.requestTimeoutMs !== undefined ? { timeoutMs: options.requestTimeoutMs } : {}),
    });
    this.outbox = new WordstationOutbox(storage, this.now);
    this.sse = options.autoConnectSse === false
      ? null
      : new WordstationSseClient({
        baseUrl: options.baseUrl,
        token: options.token,
        adapter: ADAPTER,
        ...(options.sseInitialReconnectMs !== undefined ? { initialReconnectMs: options.sseInitialReconnectMs } : {}),
        ...(options.sseMaxReconnectMs !== undefined ? { maxReconnectMs: options.sseMaxReconnectMs } : {}),
        onEvent: message => {
          void this.handleSseEvent(message);
        },
        onDisconnect: (reason?: WordstationSseDisconnectReason) => {
          this.needsReconnectResync = true;
          if (!this.disposed) {
            this.setConnectionState('disconnected', reason ?? {
              code: 'SSE_DISCONNECTED',
              message: 'Disconnected from wordstation event stream.',
            });
          }
        },
      });
  }

  async load(): Promise<void> {
    await this.outbox.load();
    if (this.disposed) return;
    this.loaded = true;
    await this.resync();
    if (!this.disposed) {
      this.sse?.start();
      this.scheduleOutboxRetryIfNeeded();
    }
  }

  isReady(): boolean {
    return this.loaded;
  }

  connectionStatus(): InboxConnectionStatus {
    return {
      backend: 'wordstation',
      state: this.connectionState,
      targetUrl: this.baseUrl,
      ...(this.connectionReason ? { reason: this.connectionReason } : {}),
      ...(this.connectionErrorCode ? { errorCode: this.connectionErrorCode } : {}),
      pendingOutboxCount: this.outbox.pendingEntries().length,
      updatedAt: this.connectionUpdatedAt,
    };
  }

  /** Manually attempts to reconnect and resynchronize without changing backend settings. */
  async reconnect(): Promise<InboxConnectionStatus> {
    if (this.disposed) {
      return this.connectionStatus();
    }
    this.setConnectionState('connecting');
    await this.resync();
    if (!this.disposed && this.connectionState === 'connected') {
      this.sse?.reconnectNow();
    }
    return this.connectionStatus();
  }

  /**
   * This vault's items only. The server is shared with other vaults and computers, and an item of
   * theirs read here asks for something, a command to run perhaps, in the wrong place. The
   * wordstation web UI lists them all.
   */
  entries(): InboxEntry[] {
    const result: InboxEntry[] = [];
    let conversations: ReadonlySet<string> | undefined;
    for (const entry of this.cache.values()) {
      if (!this.isOwn(entry, () => conversations ??= this.conversationIds?.())) continue;
      result.push({ item: entry.item, updatedAt: entry.updatedAt });
    }
    // Only pending (retrying) outbox items appear as open items; permanent 4xx
    // failures are surfaced separately via `failedRegistrations()`.
    for (const pending of this.outbox.pendingEntries()) {
      result.push({
        item: this.outbox.toInboxItem(pending),
        updatedAt: pending.createdAt,
      });
    }
    return result;
  }

  unreadable(): UnreadableInboxRecord[] {
    return this.outbox.unreadable();
  }

  /** Outbox registrations that failed permanently (4xx) and await explicit retry or discard. */
  failedOutboxEntries(): readonly WordstationOutboxEntry[] {
    return this.outbox.failedEntries();
  }

  failedRegistrations(): readonly FailedInboxRegistration[] {
    return this.outbox.failedEntries().map(entry => ({
      id: entry.localId,
      question: entry.payload.question,
      threadTitle: entry.origin.threadTitle,
      ...(entry.lastErrorCode ? { errorCode: entry.lastErrorCode } : {}),
      ...(entry.lastErrorMessage ? { errorMessage: entry.lastErrorMessage } : {}),
      failedAt: entry.failedAt ?? entry.createdAt,
    }));
  }

  /** Explicitly retries a permanently failed outbox entry. */
  async retryOutboxEntry(localId: string): Promise<boolean> {
    const reset = await this.outbox.retryFailed(localId);
    if (!reset) return false;
    this.notify();
    await this.flushOutbox();
    return true;
  }

  retryFailedRegistration(id: string): Promise<boolean> {
    return this.retryOutboxEntry(id);
  }

  /** Explicitly discards an outbox entry (e.g. a permanently failed registration). */
  async discardOutboxEntry(localId: string): Promise<void> {
    await this.outbox.remove(localId);
    this.notify();
  }

  discardFailedRegistration(id: string): Promise<void> {
    return this.discardOutboxEntry(id);
  }

  get(id: string): InboxItem | undefined {
    const cached = this.cache.get(id);
    if (cached) return cached.item;
    const pending = this.outbox.pendingEntries().find(entry => entry.localId === id);
    return pending ? this.outbox.toInboxItem(pending) : undefined;
  }

  onRegistered(listener: (item: InboxItem) => void): () => void {
    this.registrationListeners.add(listener);
    return () => this.registrationListeners.delete(listener);
  }

  onChange(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  onDeliveryReady(listener: (itemId: string) => void): () => void {
    this.deliveryReadyListeners.add(listener);
    return () => this.deliveryReadyListeners.delete(listener);
  }

  dispose(): void {
    this.disposed = true;
    this.sse?.dispose();
    if (this.outboxRetryTimer !== null) {
      window.clearTimeout(this.outboxRetryTimer);
      this.outboxRetryTimer = null;
    }
  }

  register(args: AskHumanArgs, origin: InboxOrigin, today: string): Promise<AskHumanOutcome> {
    const run = this.registrationQueue.then(() => this.registerNow(args, origin, today));
    this.registrationQueue = run.catch(() => undefined);
    return run;
  }

  async withdraw(id: string, conversationId: string): Promise<WithdrawHumanRequestOutcome> {
    if (!this.loaded) {
      return { ok: false, reason: 'unavailable', message: 'The inbox is not ready yet.' };
    }

    const pending = this.outbox.entries().find(entry => entry.localId === id);
    if (pending) {
      if (pending.origin.conversationId !== conversationId) {
        return {
          ok: false,
          reason: 'not-yours',
          message: `Inbox item ${id} was registered by another conversation; nothing changed.`,
        };
      }
      await this.outbox.remove(id);
      this.notify();
      return { ok: true, id };
    }

    const cached = this.cache.get(id);
    if (cached && cached.item.origin.conversationId !== conversationId) {
      return {
        ok: false,
        reason: 'not-yours',
        message: `Inbox item ${id} was registered by another conversation; nothing changed.`,
      };
    }

    const res = await this.request<{ item: WordstationItem }>(
      'POST',
      `/api/v1/items/${encodeURIComponent(id)}/withdraw`,
      {
        idempotencyKey: `grimoire-wd-${id}-${this.newId().slice(0, 8)}`,
        body: { by: 'source', reason: 'withdrawn_by_source' },
      },
    );
    if (!res.ok) {
      if (res.status === 404) return { ok: false, reason: 'not-found', message: res.message };
      if (res.status === 403) return { ok: false, reason: 'not-yours', message: res.message };
      if (res.status === 409) return { ok: false, reason: 'not-open', message: res.message };
      return { ok: false, reason: 'unavailable', message: res.message };
    }

    this.storeServerItem(res.data.item, null, null);
    this.notify();
    return { ok: true, id };
  }

  clarify(_id: string, _conversationId: string, _detail: string): Promise<ClarifyHumanRequestOutcome> {
    return Promise.resolve({
      ok: false,
      reason: 'unavailable',
      message: 'Clarifications are not supported when using the wordstation inbox backend.',
    });
  }

  recordAskBack(_id: string, _question: string): Promise<InboxChangeResult> {
    return Promise.resolve({
      ok: false,
      reason: 'unavailable',
      message: 'Ask-back clarifications are not supported when using the wordstation inbox backend.',
    });
  }

  answer(id: string, answer: { readonly optionId?: string; readonly text?: string }): Promise<InboxChangeResult> {
    const text = answer.text?.trim();
    const body = {
      ...(answer.optionId ? { optionId: answer.optionId } : {}),
      ...(text ? { text } : {}),
    };
    return this.actAsPerson(id, 'answers', body);
  }

  dismiss(id: string): Promise<InboxChangeResult> {
    return this.actAsPerson(id, 'withdraw', { by: 'person' });
  }

  private isOwn(
    entry: CachedRemoteEntry,
    conversations: () => ReadonlySet<string> | undefined = () => this.conversationIds?.(),
  ): boolean {
    if (entry.vault) return this.isThisVault(entry.vault);
    // Registered by an older build: it is here when its conversation is. Not known is not here.
    return conversations()?.has(entry.item.origin.conversationId) ?? false;
  }

  private isThisVault(vault: WordstationItemVault): boolean {
    // The id outlives a rename, and tells apart two computers' vaults of one name.
    if (vault.id && this.vaultId) return vault.id === this.vaultId;
    return vault.name !== undefined && vault.name === this.vaultName;
  }

  /**
   * Every vault connected to the server hears of every Grimoire delivery. One
   * for another vault is left alone: its conversation is not here, which would
   * otherwise read as deleted, and the answer would be skipped for good. So
   * only an item listed here is delivered here, and one not read yet is
   * nobody's until it is. An answer to Core is Core's to take.
   */
  deliversHere(id: string): boolean {
    const entry = this.cache.get(id);
    return entry !== undefined && (entry.adapter ?? ADAPTER) === ADAPTER && this.isOwn(entry);
  }

  async beginDelivery(id: string): Promise<InboxChangeResult> {
    if (!this.loaded) {
      return { ok: false, reason: 'unavailable', message: 'The inbox is not ready yet.' };
    }
    const refused = await this.refuseUnlessHere(id);
    if (refused) return refused;
    const deliveryId = await this.resolveDeliveryId(id);
    if (!deliveryId) {
      return { ok: false, reason: 'not-found', message: `No pending delivery found for inbox item ${id}.` };
    }

    const res = await this.request<{ delivery: WordstationDeliverySummary }>(
      'POST',
      `/api/v1/deliveries/${encodeURIComponent(deliveryId)}/begin`,
      {
        body: {
          leaseOwner: this.leaseOwner,
          leaseSeconds: DEFAULT_LEASE_SECONDS,
        },
      },
    );
    if (!res.ok) {
      if (res.status === 404) return { ok: false, reason: 'not-found', message: res.message };
      if (res.status === 409) return { ok: false, reason: 'not-open', message: res.message };
      return { ok: false, reason: 'unavailable', message: res.message };
    }

    this.deliveryByItemId.set(id, { deliveryId, leased: true });
    const updated = this.applyDeliverySummary(id, res.data.delivery);
    this.notify();
    if (!updated) {
      return { ok: false, reason: 'not-found', message: `There is no inbox item ${id}.` };
    }
    return { ok: true, item: updated };
  }

  async markDelivered(id: string): Promise<InboxChangeResult> {
    return this.reportDeliveryOutcome(id, 'delivered');
  }

  async markDeliveryFailed(id: string, error: InboxDeliveryError): Promise<InboxChangeResult> {
    return this.reportDeliveryOutcome(id, 'failed', mapGrimoireErrorCodeToWordstation(error));
  }

  async skipDelivery(id: string): Promise<InboxChangeResult> {
    const refused = await this.refuseUnlessHere(id);
    if (refused) return refused;
    const deliveryResult = await this.reportDeliveryOutcome(id, 'skipped', 'target_missing');
    // Orphaning is final, so the owner is checked again after the wait.
    const refusedNow = await this.refuseUnlessHere(id);
    if (refusedNow) return refusedNow;
    const orphanRes = await this.request<{ item: WordstationItem }>(
      'POST',
      `/api/v1/items/${encodeURIComponent(id)}/orphan`,
      {
        idempotencyKey: `grimoire-orphan-${id}-${this.newId().slice(0, 8)}`,
        body: { reason: 'target_missing' },
      },
    );

    if (orphanRes.ok) {
      // Reflect server's `orphaned` item state without forging `delivery.state`
      // if `reportDeliveryOutcome` did not succeed.
      const existing = this.cache.get(id);
      const updatedBase = mapWordstationItemToInboxItem(
        orphanRes.data.item,
        existing?.item.answer
          ? {
            id: 'cached',
            optionId: existing.item.answer.optionId ?? null,
            text: existing.item.answer.text ?? null,
            createdAt: new Date(existing.item.answer.answeredAt).toISOString(),
          }
          : null,
        null,
      );
      const merged: InboxItem = {
        ...updatedBase,
        ...(existing?.item.delivery ? { delivery: existing.item.delivery } : {}),
      };
      this.cache.set(id, {
        ...existing,
        item: merged,
        updatedAt: parseIsoMs(orphanRes.data.item.updatedAt, this.now()),
        revision: orphanRes.data.item.revision,
      });
      this.notify();

      if (!deliveryResult.ok) {
        return deliveryResult;
      }
      return { ok: true, item: merged };
    }

    if (!deliveryResult.ok) {
      return deliveryResult;
    }

    const reason = orphanRes.status === 404
      ? 'not-found'
      : orphanRes.status === 409
        ? 'not-open'
        : 'unavailable';
    return {
      ok: false,
      reason,
      message: orphanRes.message,
    };
  }

  async orphanConversation(conversationId: string): Promise<void> {
    if (!this.loaded) return;

    // Remove any offline queued items belonging to the deleted conversation.
    for (const pending of this.outbox.entries()) {
      if (pending.origin.conversationId === conversationId) {
        await this.outbox.remove(pending.localId);
      }
    }

    // The conversation was this vault's until now, which is all an item that names no vault can show.
    const targets = [...this.cache.values()].filter(entry => (
      entry.item.origin.conversationId === conversationId
      && (!entry.vault || this.isThisVault(entry.vault))
      && (entry.item.status === 'open' || entry.item.status === 'answered')
    ));
    for (const entry of targets) {
      const res = await this.request<{ item: WordstationItem }>(
        'POST',
        `/api/v1/items/${encodeURIComponent(entry.item.id)}/orphan`,
        {
          idempotencyKey: `grimoire-orphan-${entry.item.id}-${this.newId().slice(0, 8)}`,
          body: { reason: 'target_missing' },
        },
      );
      if (res.ok) {
        this.storeServerItem(res.data.item, null, null);
      }
    }
    if (targets.length > 0) {
      this.notify();
    }
  }

  sweep(): Promise<string[]> {
    // Retention is owned by the wordstation server.
    return Promise.resolve([]);
  }

  async childStatus(parentConversationId: string, since: InboxStatusCursorInput): Promise<InboxStatusOutcome> {
    const params = new URLSearchParams({
      sourceSystem: 'grimoire',
      parentRef: parentConversationId,
      limit: '30',
    });
    if (since !== undefined) {
      const parsedSeq = typeof since === 'number'
        ? since
        : /^\d+$/.test(since.trim())
          ? Number.parseInt(since.trim(), 10)
          : undefined;
      if (parsedSeq !== undefined && Number.isFinite(parsedSeq)) {
        params.set('sinceSeq', String(parsedSeq));
      }
    }
    const res = await this.request<WordstationChildStatusResponse>(
      'GET',
      `/api/v1/items/child-status?${params.toString()}`,
    );
    if (res.ok) {
      return formatWordstationChildStatus(res.data, since);
    }
    // Fallback to local cache when the server is temporarily unreachable.
    return summarizeChildInbox(this.entries(), parentConversationId, since, this.now());
  }

  /** Flushes offline-queued registrations to wordstation using their persisted `Idempotency-Key`. */
  async flushOutbox(): Promise<void> {
    if (this.outboxFlushPromise) return this.outboxFlushPromise;
    this.outboxFlushPromise = this.flushOutboxNow().finally(() => {
      this.outboxFlushPromise = null;
    });
    return this.outboxFlushPromise;
  }

  /** Re-synchronizes all Grimoire items and pending deliveries from wordstation. */
  async resync(): Promise<void> {
    if (this.resyncPromise) return this.resyncPromise;
    this.resyncPromise = this.resyncNow().finally(() => {
      this.resyncPromise = null;
    });
    return this.resyncPromise;
  }

  private async registerNow(args: AskHumanArgs, origin: InboxOrigin, today: string): Promise<AskHumanOutcome> {
    if (!this.loaded) {
      return {
        ok: false,
        reason: 'unavailable',
        message: 'The inbox is not ready yet. Try again later, or ask the person in your reply.',
      };
    }

    const validation = validateAskHumanArgs(args, today);
    if (!validation.ok) {
      return { ok: false, reason: 'invalid', message: validation.message };
    }
    const value = validation.value;

    const allOpen = this.entries()
      .map(entry => entry.item)
      .filter(item => item.status === 'open');
    const fromThisConversation = allOpen.filter(item => item.origin.conversationId === origin.conversationId);
    const normalized = normalizeQuestion(value.question);
    const duplicate = fromThisConversation.find(item => normalizeQuestion(item.question) === normalized);
    if (duplicate) {
      return registeredOutcome(duplicate, true);
    }
    if (fromThisConversation.length >= INBOX_LIMITS.openPerConversation) {
      return {
        ok: false,
        reason: 'limit-thread',
        message: `This conversation already has ${INBOX_LIMITS.openPerConversation} open inbox items. `
          + 'Wait for answers, or withdraw one you no longer need with withdraw_human_request.',
      };
    }
    if (allOpen.length >= INBOX_LIMITS.openPerVault) {
      return {
        ok: false,
        reason: 'limit-vault',
        message: `The inbox is full (${INBOX_LIMITS.openPerVault} open items in this vault); `
          + 'tell the person in your reply instead.',
      };
    }

    let sourceKey = deriveSourceKey(origin.conversationId, value.question, this.vaultId);
    let payload = buildWordstationCreateItemPayload(value, origin, sourceKey, this.vaultName, this.vaultId);
    let idempotencyKey = `grimoire-reg-${this.newId()}`;

    let res = await this.request<{ item: WordstationItem; deduplicated: boolean }>(
      'POST',
      '/api/v1/items',
      { idempotencyKey, body: payload },
    );

    // If an earlier item with the same deterministic key is already closed, re-key once.
    if (!res.ok && res.status === 409 && res.code === 'SOURCE_KEY_ALREADY_CLOSED') {
      sourceKey = deriveSourceKey(origin.conversationId, value.question, this.vaultId, this.newId().slice(0, 8));
      payload = buildWordstationCreateItemPayload(value, origin, sourceKey, this.vaultName, this.vaultId);
      idempotencyKey = `grimoire-reg-${this.newId()}`;
      res = await this.request<{ item: WordstationItem; deduplicated: boolean }>(
        'POST',
        '/api/v1/items',
        { idempotencyKey, body: payload },
      );
    }

    if (res.ok) {
      const item = this.storeServerItem(res.data.item, null, null);
      this.notify();
      if (!res.data.deduplicated) {
        this.notifyRegistered(item);
      }
      return registeredOutcome(item, res.data.deduplicated);
    }

    if (res.retryable) {
      const entry: WordstationOutboxEntry = {
        localId: `pending_${this.newId()}`,
        idempotencyKey,
        payload,
        origin,
        createdAt: this.now(),
        attempts: 1,
      };
      await this.outbox.add(entry);
      const localItem = this.outbox.toInboxItem(entry);
      this.scheduleOutboxRetryIfNeeded();
      this.notify();
      this.notifyRegistered(localItem);
      return registeredOutcome(localItem, false);
    }

    return {
      ok: false,
      reason: 'unavailable',
      message: `The inbox server rejected the item (${res.message}). Try again later, or ask in your reply.`,
    };
  }

  private async flushOutboxNow(): Promise<void> {
    const queued = this.outbox.pendingEntries();
    if (queued.length === 0) return;

    let changed = false;
    for (const entry of queued) {
      if (this.disposed) return;
      const res = await this.request<{ item: WordstationItem; deduplicated: boolean }>(
        'POST',
        '/api/v1/items',
        {
          idempotencyKey: entry.idempotencyKey,
          body: entry.payload,
        },
      );
      if (res.ok) {
        await this.outbox.remove(entry.localId);
        this.storeServerItem(res.data.item, null, null);
        changed = true;
      } else if (!res.retryable && res.status !== 401 && res.status !== 403) {
        // Permanent 4xx payload error: preserve entry as failed so the user can inspect,
        // retry, or explicitly discard it — never silently delete it.
        await this.outbox.update({
          ...entry,
          attempts: entry.attempts + 1,
          state: 'failed',
          lastErrorCode: res.code,
          lastErrorMessage: res.message,
          failedAt: this.now(),
        });
        changed = true;
      } else {
        await this.outbox.update({ ...entry, attempts: entry.attempts + 1, state: 'pending' });
        // Server still unreachable or auth needs fixing: stop flushing for this cycle.
        break;
      }
    }

    if (changed) {
      this.notify();
    }
    this.scheduleOutboxRetryIfNeeded();
  }

  private scheduleOutboxRetryIfNeeded(): void {
    if (this.disposed || this.outboxRetryTimer !== null) return;
    if (this.outbox.pendingEntries().length === 0) return;
    this.outboxRetryTimer = window.setTimeout(() => {
      this.outboxRetryTimer = null;
      void this.flushOutbox();
    }, this.outboxRetryMs);
  }

  private async resyncNow(): Promise<void> {
    await this.flushOutbox();
    if (this.disposed) return;

    const fetchedItems: WordstationItemListEntry[] = [];
    let cursor: string | null = null;
    for (let page = 0; page < 20; page += 1) {
      const params = new URLSearchParams({
        sourceSystem: 'grimoire',
        limit: '200',
      });
      if (cursor) params.set('cursor', cursor);
      const listRes = await this.request<{ items: WordstationItemListEntry[]; nextCursor: string | null }>(
        'GET',
        `/api/v1/items?${params.toString()}`,
      );
      if (this.disposed) return;
      if (!listRes.ok) {
        // Server unreachable or incompatible; keep current cache.
        this.setConnectionState('disconnected', { code: listRes.code, message: listRes.message });
        return;
      }
      fetchedItems.push(...listRes.data.items);
      cursor = listRes.data.nextCursor;
      if (!cursor) break;
    }

    this.cache.clear();
    for (const entry of fetchedItems) {
      this.storeServerItem(entry.item, entry.answerSummary, entry.deliverySummary);
    }

    const pendingRes = await this.request<WordstationPendingDeliveriesResponse>(
      'GET',
      `/api/v1/deliveries/pending?adapter=${ADAPTER}&includeFailedAutoRetryable=true&limit=${PENDING_LIMIT}`,
    );
    if (this.disposed) return;
    const pendingItemIds: string[] = [];
    if (pendingRes.ok) {
      for (const delivery of pendingRes.data.deliveries) {
        if (!delivery.itemId) continue;
        this.deliveryByItemId.set(delivery.itemId, {
          deliveryId: delivery.id,
          leased: false,
        });
        if (!this.cache.has(delivery.itemId)) {
          await this.refreshItemDetail(delivery.itemId);
          if (this.disposed) return;
        } else {
          this.applyDeliverySummary(delivery.itemId, delivery);
        }
        pendingItemIds.push(delivery.itemId);
      }
      if (pendingRes.data.deliveries.length >= PENDING_LIMIT) {
        const listed = new Set(pendingItemIds);
        pendingItemIds.push(...(await this.ownWaitingItems()).filter(id => !listed.has(id)));
      }
    }

    if (this.disposed) return;
    this.notify();
    for (const itemId of pendingItemIds) {
      if (this.disposed) return;
      this.notifyDeliveryReady(itemId);
    }
  }

  /**
   * This vault's items whose answer waits, found through the items, which are
   * listed to the end. The deliveries themselves are listed oldest first and
   * cut off, so enough answers that nobody takes, for a computer no longer in
   * use, would hide every newer one.
   */
  private async ownWaitingItems(): Promise<string[]> {
    const found: string[] = [];
    for (const state of ['pending', 'failed'] as const) {
      let cursor: string | null = null;
      do {
        const params = new URLSearchParams({ sourceSystem: 'grimoire', deliveryState: state, limit: '200' });
        if (cursor) params.set('cursor', cursor);
        const res: WordstationHttpResult<{ items: WordstationItemListEntry[]; nextCursor: string | null }> =
          await this.request('GET', `/api/v1/items?${params.toString()}`);
        if (this.disposed || !res.ok) return found;
        for (const { item, answerSummary, deliverySummary } of res.data.items) {
          this.storeServerItem(item, answerSummary, deliverySummary);
          if (!this.deliversHere(item.id)) continue;
          if (state === 'failed' && !await this.isRetryDue(item.id)) continue;
          found.push(item.id);
        }
        cursor = res.data.nextCursor;
      } while (cursor);
    }
    return found;
  }

  /** The server's own rule for a failed delivery it lists as waiting. */
  private async isRetryDue(itemId: string): Promise<boolean> {
    const res = await this.request<WordstationItemDetailResponse>('GET', `/api/v1/items/${encodeURIComponent(itemId)}`);
    const delivery = res.ok ? res.data.deliveries[res.data.deliveries.length - 1] : undefined;
    return delivery?.state === 'failed'
      && delivery.retryPolicy === 'auto'
      && !delivery.waitsForPerson
      && !!delivery.nextRetryAt
      && Date.parse(delivery.nextRetryAt) <= this.now();
  }

  private async handleSseEvent(message: WordstationSseMessage): Promise<void> {
    if (this.disposed) return;

    if (message.event === 'hello') {
      const hello = parseJsonObject<WordstationHelloEvent>(message.data);
      if (!hello) return;
      if (typeof hello.instanceId === 'string') {
        this.sse?.setLastInstanceId(hello.instanceId);
      }
      if (hello.resyncRequired || this.needsReconnectResync) {
        this.needsReconnectResync = false;
        await this.resync();
      } else {
        this.setConnectionState('connected');
        await this.flushOutbox();
      }
      return;
    }

    if (message.event === 'delivery.ready') {
      const payload = parseJsonObject<WordstationDeliveryEvent>(message.data);
      if (!payload || typeof payload.itemId !== 'string') return;
      if (typeof payload.deliveryId === 'string') {
        this.deliveryByItemId.set(payload.itemId, {
          deliveryId: payload.deliveryId,
          leased: false,
        });
      }
      await this.refreshItemDetail(payload.itemId);
      if (this.disposed) return;
      this.notify();
      this.notifyDeliveryReady(payload.itemId);
      return;
    }

    if (message.event === 'item.registered') {
      const payload = parseJsonObject<WordstationItemEvent>(message.data);
      if (!payload || typeof payload.itemId !== 'string') return;
      const existed = this.cache.has(payload.itemId);
      const item = await this.refreshItemDetail(payload.itemId);
      if (this.disposed) return;
      this.notify();
      const entry = this.cache.get(payload.itemId);
      if (item && !existed && entry && this.isOwn(entry)) {
        this.notifyRegistered(item);
      }
      return;
    }

    if (
      message.event === 'item.updated'
      || message.event === 'answer.created'
      || message.event === 'delivery.updated'
    ) {
      const payload = parseJsonObject<WordstationItemEvent>(message.data);
      if (!payload || typeof payload.itemId !== 'string') return;
      await this.refreshItemDetail(payload.itemId);
      if (this.disposed) return;
      this.notify();
    }
  }

  private async refreshItemDetail(itemId: string): Promise<InboxItem | null> {
    const res = await this.request<WordstationItemDetailResponse>(
      'GET',
      `/api/v1/items/${encodeURIComponent(itemId)}`,
    );
    if (!res.ok) return null;
    const latestAnswer = res.data.answers.length > 0
      ? res.data.answers[res.data.answers.length - 1]
      : null;
    const latestDelivery = res.data.deliveries.length > 0
      ? res.data.deliveries[res.data.deliveries.length - 1]
      : null;
    return this.storeServerItem(res.data.item, latestAnswer, latestDelivery);
  }

  private storeServerItem(
    wsItem: WordstationItem,
    answerSummary: WordstationItemListEntry['answerSummary'],
    deliverySummary: WordstationDeliverySummary | null,
  ): InboxItem {
    const item = mapWordstationItemToInboxItem(wsItem, answerSummary, deliverySummary);
    const vault = wordstationItemVault(wsItem);
    this.cache.set(item.id, {
      item,
      ...(vault ? { vault } : {}),
      ...(wsItem.deliverTo.adapter ? { adapter: wsItem.deliverTo.adapter } : {}),
      updatedAt: parseIsoMs(wsItem.updatedAt, this.now()),
      revision: wsItem.revision,
    });
    if (deliverySummary) {
      const existing = this.deliveryByItemId.get(item.id);
      this.deliveryByItemId.set(item.id, {
        deliveryId: deliverySummary.id,
        leased: existing?.deliveryId === deliverySummary.id ? existing.leased : false,
      });
    }
    return item;
  }

  private applyDeliverySummary(itemId: string, summary: WordstationDeliverySummary): InboxItem | null {
    const cached = this.cache.get(itemId);
    if (!cached) return null;
    const updatedItem: InboxItem = {
      ...cached.item,
      delivery: {
        state: summary.state,
        attempts: summary.attemptCount,
        lastAttemptAt: parseIsoMs(summary.lastAttemptAt ?? summary.updatedAt, this.now()),
        ...(summary.lastErrorCode ? { lastError: mapWordstationErrorCodeToGrimoire(summary.lastErrorCode) } : {}),
        deliveredAt: parseIsoMs(summary.deliveredAt ?? undefined, 0),
      },
    };
    this.cache.set(itemId, {
      ...cached,
      item: updatedItem,
      updatedAt: parseIsoMs(summary.updatedAt, this.now()),
    });
    return updatedItem;
  }

  /**
   * Null when this vault may change the item's delivery. An item not in the
   * cache is read first; one that cannot be read is refused, since whose it is
   * is not known.
   */
  private async refuseUnlessHere(id: string): Promise<InboxChangeResult | null> {
    if (!this.cache.has(id) && !await this.refreshItemDetail(id)) {
      return { ok: false, reason: 'unavailable', message: `Inbox item ${id} could not be read; nothing changed.` };
    }
    return this.deliversHere(id) ? null : otherVaultResult(id);
  }

  private async resolveDeliveryId(itemId: string): Promise<string | null> {
    const known = this.deliveryByItemId.get(itemId);
    if (known) return known.deliveryId;
    await this.refreshItemDetail(itemId);
    return this.deliveryByItemId.get(itemId)?.deliveryId ?? null;
  }

  private async reportDeliveryOutcome(
    itemId: string,
    outcome: 'delivered' | 'failed' | 'skipped',
    errorCode?: string,
  ): Promise<InboxChangeResult> {
    if (!this.loaded) {
      return { ok: false, reason: 'unavailable', message: 'The inbox is not ready yet.' };
    }
    const refused = await this.refuseUnlessHere(itemId);
    if (refused) return refused;
    let meta = this.deliveryByItemId.get(itemId);
    if (!meta) {
      const deliveryId = await this.resolveDeliveryId(itemId);
      if (!deliveryId) {
        return { ok: false, reason: 'not-found', message: `No delivery found for inbox item ${itemId}.` };
      }
      meta = this.deliveryByItemId.get(itemId);
    }
    if (!meta) {
      return { ok: false, reason: 'not-found', message: `No delivery found for inbox item ${itemId}.` };
    }

    // Wordstation requires a delivery lease before reporting a result.
    // Acquire the lease now if `InboxDeliverer` settled early (e.g. marker already
    // in transcript, conversation deleted, or provider disabled before `beginDelivery`).
    if (!meta.leased) {
      const begun = await this.beginDelivery(itemId);
      if (!begun.ok) {
        return begun;
      }
    }

    const body: Record<string, unknown> = {
      leaseOwner: this.leaseOwner,
      outcome,
      ...(errorCode ? { errorCode } : {}),
    };
    const res = await this.request<{ delivery: WordstationDeliverySummary }>(
      'POST',
      `/api/v1/deliveries/${encodeURIComponent(meta.deliveryId)}/result`,
      {
        idempotencyKey: `grimoire-dlv-${meta.deliveryId}-${outcome}-${this.newId().slice(0, 8)}`,
        body,
      },
    );
    this.deliveryByItemId.set(itemId, { deliveryId: meta.deliveryId, leased: false });
    if (!res.ok) {
      if (res.status === 404) return { ok: false, reason: 'not-found', message: res.message };
      if (res.status === 409) return { ok: false, reason: 'not-open', message: res.message };
      return { ok: false, reason: 'unavailable', message: res.message };
    }

    const updated = this.applyDeliverySummary(itemId, res.data.delivery);
    this.notify();
    if (!updated) {
      return { ok: false, reason: 'not-found', message: `There is no inbox item ${itemId}.` };
    }
    return { ok: true, item: updated };
  }

  /**
   * Writes what the person did in the Inbox view, with the person's session and
   * never the adapter token. The revision is the one the person was looking at,
   * so an item that changed underneath them is refused rather than answered.
   * High-danger items are never confirmed from here: the server refuses them
   * without `dangerConfirmed`, and they are decided in the web UI.
   */
  private async actAsPerson(
    id: string,
    action: 'answers' | 'withdraw',
    body: Record<string, unknown>,
  ): Promise<InboxChangeResult> {
    if (!this.loaded) {
      return { ok: false, reason: 'unavailable', message: 'The inbox is not ready yet.' };
    }
    const cached = this.cache.get(id);
    if (!cached) {
      return this.get(id)
        ? { ok: false, reason: 'unavailable', message: 'This item has not reached the wordstation server yet.' }
        : { ok: false, reason: 'not-found', message: `There is no inbox item ${id}.` };
    }
    const token = this.getHumanToken();
    if (!token) {
      return { ok: false, reason: 'unavailable', message: PAIRING_NEEDED_MESSAGE };
    }

    const payload = { ...body, expectedRevision: cached.revision };
    const digest = createHash('sha256').update(JSON.stringify(payload), 'utf8').digest('hex').slice(0, 16);
    const res = await new WordstationHttpClient({
      baseUrl: this.baseUrl,
      token,
      ...(this.requestTimeoutMs !== undefined ? { timeoutMs: this.requestTimeoutMs } : {}),
    }).request<unknown>('POST', `/api/v1/items/${encodeURIComponent(id)}/${action}`, {
      // The same act on the same revision is the same request, so a retry after
      // a lost response does not answer twice.
      idempotencyKey: `grimoire-person-${action}-${id}-${digest}`,
      body: payload,
    });

    if (!res.ok) {
      if (res.status === 401) {
        return { ok: false, reason: 'unavailable', message: PAIRING_NEEDED_MESSAGE };
      }
      if (res.status === 409) {
        await this.refreshItemDetail(id);
        this.notify();
        return { ok: false, reason: 'not-open', message: res.message };
      }
      return {
        ok: false,
        reason: res.status === 404 ? 'not-found' : 'unavailable',
        message: res.message,
      };
    }

    const item = await this.refreshItemDetail(id);
    this.notify();
    return { ok: true, item: item ?? cached.item };
  }

  private async request<T>(
    method: 'GET' | 'POST',
    path: string,
    options?: WordstationRequestOptions,
  ): Promise<WordstationHttpResult<T>> {
    const res = await this.http.request<T>(method, path, options);
    this.observeHttpResult(res);
    return res;
  }

  private observeHttpResult(res: WordstationHttpResult<unknown>): void {
    if (this.disposed) return;
    if (res.ok) {
      this.setConnectionState('connected');
      return;
    }
    const isConnectionFailure = res.retryable
      || res.status === 401
      || res.status === 403
      || res.code === 'INVALID_URL'
      || res.code === 'INSECURE_URL';
    if (isConnectionFailure) {
      this.setConnectionState('disconnected', { code: res.code, message: res.message });
    }
  }

  private setConnectionState(
    state: InboxConnectionState,
    error?: { readonly code?: string; readonly message?: string },
  ): void {
    if (this.disposed) return;
    const nextReason = state === 'disconnected' && error?.message
      ? redactWordstationSecret(error.message, this.token)
      : undefined;
    const nextCode = state === 'disconnected' ? error?.code : undefined;
    if (
      this.connectionState === state
      && this.connectionReason === nextReason
      && this.connectionErrorCode === nextCode
    ) {
      return;
    }
    this.connectionState = state;
    this.connectionReason = nextReason;
    this.connectionErrorCode = nextCode;
    this.connectionUpdatedAt = this.now();
    this.notify();
  }

  private notifyRegistered(item: InboxItem): void {
    if (this.disposed) return;
    for (const listener of this.registrationListeners) {
      try {
        listener(item);
      } catch {
        // ignore listener failure
      }
    }
  }

  private notifyDeliveryReady(itemId: string): void {
    if (this.disposed) return;
    for (const listener of this.deliveryReadyListeners) {
      try {
        listener(itemId);
      } catch {
        // ignore listener failure
      }
    }
  }

  private notify(): void {
    if (this.disposed) return;
    for (const listener of this.listeners) {
      try {
        listener();
      } catch {
        // ignore listener failure
      }
    }
  }
}
