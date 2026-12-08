import { GRIMOIRE_STORAGE_PATH } from '../bootstrap/StoragePaths';
import type { DurableStorage } from '../persistence/DurableStorage';
import type { InboxItem, InboxOrigin } from './types';
import { normalizeQuestion } from './validation';
import type { WordstationCreateItemRequest } from './wordstationProtocol';

export const INBOX_REMOTE_OUTBOX_PATH = `${GRIMOIRE_STORAGE_PATH}/inbox-remote-outbox.json`;

export interface WordstationOutboxEntry {
  readonly localId: string;
  readonly idempotencyKey: string;
  readonly payload: WordstationCreateItemRequest;
  readonly origin: InboxOrigin;
  readonly createdAt: number;
  readonly attempts: number;
}

interface OutboxFileFormat {
  readonly version: 1;
  readonly entries: readonly WordstationOutboxEntry[];
}

function isOutboxEntry(value: unknown): value is WordstationOutboxEntry {
  if (!value || typeof value !== 'object') return false;
  const record = value as Record<string, unknown>;
  return typeof record.localId === 'string'
    && typeof record.idempotencyKey === 'string'
    && typeof record.createdAt === 'number'
    && typeof record.attempts === 'number'
    && record.payload !== null
    && typeof record.payload === 'object'
    && record.origin !== null
    && typeof record.origin === 'object';
}

/**
 * Local durable outbox for `ask_human` registrations while wordstation is unreachable.
 *
 * Stored in `.grimoire/inbox-remote-outbox.json`, strictly separate from `.grimoire/inbox/*.json`
 * so switching to wordstation never writes to the local inbox directory.
 */
export class WordstationOutbox {
  private items: WordstationOutboxEntry[] = [];

  constructor(private readonly storage: DurableStorage) {}

  async load(): Promise<void> {
    this.items = [];
    const raw = await this.storage.read(INBOX_REMOTE_OUTBOX_PATH);
    if (raw === null) return;
    try {
      const parsed: unknown = JSON.parse(raw);
      if (parsed && typeof parsed === 'object' && Array.isArray((parsed as { entries?: unknown }).entries)) {
        this.items = (parsed as { entries: unknown[] }).entries.filter(isOutboxEntry);
      }
    } catch {
      // Corrupt outbox file: start empty rather than blocking inbox startup.
      this.items = [];
    }
  }

  entries(): readonly WordstationOutboxEntry[] {
    return [...this.items];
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
