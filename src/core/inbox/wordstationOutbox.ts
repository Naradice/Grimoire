import { GRIMOIRE_STORAGE_PATH } from '../bootstrap/StoragePaths';
import type { DurableStorage } from '../persistence/DurableStorage';
import type { InboxItem, InboxOrigin, UnreadableInboxRecord } from './types';
import { normalizeQuestion } from './validation';
import type { WordstationCreateItemRequest } from './wordstationProtocol';

export const INBOX_REMOTE_OUTBOX_PATH = `${GRIMOIRE_STORAGE_PATH}/inbox-remote-outbox.json`;
export const INBOX_REMOTE_OUTBOX_QUARANTINE_DIR = `${GRIMOIRE_STORAGE_PATH}/inbox-quarantine`;

export type WordstationOutboxState = 'pending' | 'failed';

export interface WordstationOutboxEntry {
  readonly localId: string;
  readonly idempotencyKey: string;
  readonly payload: WordstationCreateItemRequest;
  readonly origin: InboxOrigin;
  readonly createdAt: number;
  readonly attempts: number;
  readonly state?: WordstationOutboxState;
  readonly lastErrorCode?: string;
  readonly lastErrorMessage?: string;
  readonly failedAt?: number;
}

interface OutboxFileFormat {
  readonly version: 1;
  readonly entries: readonly WordstationOutboxEntry[];
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function isNonEmptyString(value: unknown): value is string {
  return typeof value === 'string' && value.trim().length > 0;
}

function isOptionalString(value: unknown): boolean {
  return value === undefined || typeof value === 'string';
}

function isOptionalNullableString(value: unknown): boolean {
  return value === undefined || value === null || typeof value === 'string';
}

function isValidOrigin(value: unknown): boolean {
  if (!isRecord(value)) return false;
  return isNonEmptyString(value.conversationId)
    && isNonEmptyString(value.providerId)
    && typeof value.threadTitle === 'string'
    && isOptionalString(value.projectId)
    && isOptionalString(value.roleNotePath)
    && isOptionalString(value.parentConversationId);
}

function isValidOption(value: unknown): boolean {
  if (!isRecord(value)) return false;
  return isNonEmptyString(value.id)
    && isNonEmptyString(value.label)
    && isOptionalString(value.description)
    && (value.style === undefined || value.style === 'default' || value.style === 'primary' || value.style === 'danger');
}

function isValidLink(value: unknown): boolean {
  if (!isRecord(value)) return false;
  return (value.kind === 'url' || value.kind === 'obsidian-note')
    && isNonEmptyString(value.label)
    && isNonEmptyString(value.href)
    && isOptionalString(value.vault)
    && isOptionalString(value.file)
    && isOptionalString(value.heading);
}

function isValidSource(value: unknown): boolean {
  if (!isRecord(value)) return false;
  return isNonEmptyString(value.system)
    && isNonEmptyString(value.key)
    && isNonEmptyString(value.displayName)
    && isRecord(value.ref)
    && isOptionalString(value.url)
    && isOptionalString(value.parentRef);
}

function isValidDeliverTo(value: unknown): boolean {
  if (!isRecord(value)) return false;
  const validMode = value.mode === 'adapter' || value.mode === 'none';
  const validAdapter = value.mode === 'adapter'
    ? isNonEmptyString(value.adapter)
    : isOptionalString(value.adapter);
  const validTarget = value.target === undefined || isRecord(value.target);
  const validGuarantee = value.idempotencyGuarantee === 'guaranteed'
    || value.idempotencyGuarantee === 'best-effort'
    || value.idempotencyGuarantee === 'none';
  return validMode && validAdapter && validTarget && validGuarantee;
}

function isValidPayload(value: unknown): boolean {
  if (!isRecord(value)) return false;
  return (value.type === 'decision' || value.type === 'task')
    && isNonEmptyString(value.question)
    && typeof value.allowFreeform === 'boolean'
    && isOptionalString(value.title)
    && isOptionalNullableString(value.detail)
    && isOptionalNullableString(value.dueAt)
    && (value.dangerLevel === undefined || value.dangerLevel === 'normal' || value.dangerLevel === 'high')
    && (value.options === undefined || (Array.isArray(value.options) && value.options.every(isValidOption)))
    && (value.links === undefined || (Array.isArray(value.links) && value.links.every(isValidLink)))
    && isValidSource(value.source)
    && isValidDeliverTo(value.deliverTo);
}

function isOutboxEntry(value: unknown): value is WordstationOutboxEntry {
  if (!isRecord(value)) return false;
  const validState = value.state === undefined
    || value.state === 'pending'
    || value.state === 'failed';
  return isNonEmptyString(value.localId)
    && isNonEmptyString(value.idempotencyKey)
    && typeof value.createdAt === 'number'
    && Number.isFinite(value.createdAt)
    && typeof value.attempts === 'number'
    && Number.isInteger(value.attempts)
    && value.attempts >= 0
    && validState
    && isOptionalString(value.lastErrorCode)
    && isOptionalString(value.lastErrorMessage)
    && (value.failedAt === undefined || (typeof value.failedAt === 'number' && Number.isFinite(value.failedAt)))
    && isValidOrigin(value.origin)
    && isValidPayload(value.payload);
}

/**
 * Local durable outbox for `ask_human` registrations while wordstation is unreachable.
 *
 * Stored in `.grimoire/inbox-remote-outbox.json`, strictly separate from `.grimoire/inbox/*.json`
 * so switching to wordstation never writes to the local inbox directory.
 *
 * Corrupt outbox files or partially invalid entries are never silently dropped:
 * the raw original content is quarantined under `.grimoire/inbox-quarantine/` and
 * surfaced via `unreadable()`.
 */
export class WordstationOutbox {
  private items: WordstationOutboxEntry[] = [];
  private unreadableRecords: UnreadableInboxRecord[] = [];
  private readonly now: () => number;

  constructor(private readonly storage: DurableStorage, now: () => number = Date.now) {
    this.now = now;
  }

  async load(): Promise<void> {
    this.items = [];
    this.unreadableRecords = [];
    const raw = await this.storage.read(INBOX_REMOTE_OUTBOX_PATH);
    if (raw === null) return;

    let parsed: unknown;
    try {
      parsed = JSON.parse(raw);
    } catch {
      await this.quarantineRaw('remote-outbox', 'corrupt', raw);
      await this.storage.remove(INBOX_REMOTE_OUTBOX_PATH);
      return;
    }

    if (!parsed || typeof parsed !== 'object' || !Array.isArray((parsed as { entries?: unknown }).entries)) {
      await this.quarantineRaw('remote-outbox', 'corrupt', raw);
      await this.storage.remove(INBOX_REMOTE_OUTBOX_PATH);
      return;
    }

    const rawEntries = (parsed as { entries: unknown[] }).entries;
    const valid: WordstationOutboxEntry[] = [];
    let invalidCount = 0;
    for (const candidate of rawEntries) {
      if (isOutboxEntry(candidate)) {
        valid.push(candidate);
      } else {
        invalidCount += 1;
      }
    }

    this.items = valid;
    if (invalidCount > 0) {
      await this.quarantineRaw('remote-outbox-partial', 'partial', raw);
      await this.persist();
    }
  }

  entries(): readonly WordstationOutboxEntry[] {
    return [...this.items];
  }

  /** Entries eligible for automatic retry (excludes permanent 4xx failures). */
  pendingEntries(): readonly WordstationOutboxEntry[] {
    return this.items.filter(entry => entry.state !== 'failed');
  }

  /** Entries that failed with a permanent 4xx error and await explicit retry or discard. */
  failedEntries(): readonly WordstationOutboxEntry[] {
    return this.items.filter(entry => entry.state === 'failed');
  }

  unreadable(): UnreadableInboxRecord[] {
    return [...this.unreadableRecords];
  }

  findDuplicate(conversationId: string, question: string): WordstationOutboxEntry | undefined {
    const normalized = normalizeQuestion(question);
    return this.items.find(entry => (
      entry.origin.conversationId === conversationId
      && normalizeQuestion(entry.payload.question) === normalized
    ));
  }

  async add(entry: WordstationOutboxEntry): Promise<void> {
    this.items = [...this.items, entry];
    await this.persist();
  }

  async remove(localId: string): Promise<void> {
    const next = this.items.filter(entry => entry.localId !== localId);
    if (next.length === this.items.length) return;
    this.items = next;
    await this.persist();
  }

  async update(entry: WordstationOutboxEntry): Promise<void> {
    this.items = this.items.map(existing => (existing.localId === entry.localId ? entry : existing));
    await this.persist();
  }

  /** Resets a permanently failed entry back to `'pending'` for explicit user retry. */
  async retryFailed(localId: string): Promise<boolean> {
    const target = this.items.find(entry => entry.localId === localId && entry.state === 'failed');
    if (!target) return false;
    const {
      lastErrorCode: _code,
      lastErrorMessage: _msg,
      failedAt: _failedAt,
      ...rest
    } = target;
    await this.update({ ...rest, state: 'pending' });
    return true;
  }

  toInboxItem(entry: WordstationOutboxEntry): InboxItem {
    const options = entry.payload.options?.map(option => ({
      id: option.id,
      label: option.label,
      ...(option.description ? { description: option.description } : {}),
      ...(option.style === 'primary' ? { recommended: true } : {}),
    }));
    const links = entry.payload.links?.map(link => (
      link.kind === 'obsidian-note' && link.file
        ? (link.heading ? `${link.file}#${link.heading}` : link.file)
        : link.href
    ));
    return {
      id: entry.localId,
      kind: entry.payload.type,
      status: 'open',
      title: entry.payload.title,
      question: entry.payload.question,
      ...(entry.payload.detail ? { detail: entry.payload.detail } : {}),
      ...(options && options.length > 0 ? { options } : {}),
      allowFreeform: entry.payload.allowFreeform,
      ...(links && links.length > 0 ? { links } : {}),
      ...(entry.payload.dueAt ? { dueAt: entry.payload.dueAt } : {}),
      createdAt: entry.createdAt,
      origin: entry.origin,
    };
  }

  private async quarantineRaw(id: string, kind: 'corrupt' | 'partial', raw: string): Promise<void> {
    const quarantinePath = `${INBOX_REMOTE_OUTBOX_QUARANTINE_DIR}/remote-outbox-${kind}-${this.now()}.json`;
    await this.storage.writeAtomic(quarantinePath, raw);
    this.unreadableRecords.push({
      id,
      reason: 'corrupt',
      path: quarantinePath,
    });
  }

  private async persist(): Promise<void> {
    if (this.items.length === 0) {
      await this.storage.remove(INBOX_REMOTE_OUTBOX_PATH);
      return;
    }
    const content: OutboxFileFormat = {
      version: 1,
      entries: this.items,
    };
    await this.storage.writeAtomic(INBOX_REMOTE_OUTBOX_PATH, `${JSON.stringify(content, null, 2)}\n`);
  }
}
