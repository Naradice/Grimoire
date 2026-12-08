import { randomUUID } from 'node:crypto';

import { GRIMOIRE_STORAGE_PATH } from '../bootstrap/StoragePaths';
import type { DurableStorage } from '../persistence/DurableStorage';
import {
  getVersionedRecordPath,
  RevisionConflictError,
  VersionedRepository,
} from '../persistence/VersionedRepository';
import type {
  AskHumanArgs,
  AskHumanOutcome,
  ClarifyHumanRequestOutcome,
  InboxStatusCursorInput,
  InboxStatusOutcome,
  WithdrawHumanRequestOutcome,
} from './askHuman';
import { summarizeChildInbox } from './inboxStatus';
import { planInboxRegistration } from './registration';
import { INBOX_RECORD_SCHEMA } from './schema';
import {
  addInboxClarification,
  answerInboxItem,
  beginInboxDelivery,
  failInboxDelivery,
  finishInboxDelivery,
  type InboxTransition,
  isInboxItemExpired,
  isInboxItemFinished,
  orphanInboxItem,
  skipInboxDelivery,
  withdrawInboxItem,
} from './transitions';
import type { InboxDeliveryError, InboxEntry, InboxItem, InboxOrigin, UnreadableInboxRecord } from './types';

export const INBOX_PATH = `${GRIMOIRE_STORAGE_PATH}/inbox`;

/** How many times a change re-reads a record another writer changed under it. */
const CONFLICT_ATTEMPTS = 3;

interface CachedEntry {
  readonly item: InboxItem;
  readonly revision: number;
  readonly updatedAt: number;
}

export interface InboxStoreOptions {
  readonly now?: () => number;
  readonly newId?: () => string;
}

type ChangeResult =
  | { readonly ok: true; readonly item: InboxItem }
  | { readonly ok: false; readonly reason: 'not-found' | 'not-open' | 'invalid' | 'unavailable'; readonly message: string };

/**
 * The human inbox's records: one versioned file per item in `.grimoire/inbox/`.
 *
 * Reads every record once at load and keeps them in memory, because the tools
 * ask about all of them (limits, duplicates, a parent's children) on every
 * call. Writes go through `VersionedRepository`, so each one is atomic and is
 * checked against the revision it was decided on: an answer and a thread's
 * withdraw cannot clobber each other, and a change that lost a race is decided
 * again against what is there now.
 *
 * A record this build cannot read — a newer schema, or one that does not
 * decode — is listed with its path and never written, answered or deleted.
 */
export class InboxStore {
  private readonly repository: VersionedRepository<InboxItem>;
  private readonly now: () => number;
  private readonly newId: () => string;
  private readonly cache = new Map<string, CachedEntry>();
  private unreadableRecords: UnreadableInboxRecord[] = [];
  private loaded = false;
  private readonly listeners = new Set<() => void>();
  private readonly registrationListeners = new Set<(item: InboxItem) => void>();
  /**
   * This store's writes, one at a time. Registrations so that two together
   * count each other against the limits; changes so that no other write lands
   * between a change's time (an explanation's `at`) and its own `updatedAt`,
   * which `inbox_status` compares against a cursor (T-083).
   */
  private writeQueue: Promise<unknown> = Promise.resolve();

  constructor(storage: DurableStorage, options: InboxStoreOptions = {}) {
    this.repository = new VersionedRepository<InboxItem>({
      storage,
      namespace: INBOX_PATH,
      schema: INBOX_RECORD_SCHEMA,
      ...(options.now ? { now: options.now } : {}),
    });
    this.now = options.now ?? Date.now;
    this.newId = options.newId ?? randomUUID;
  }

  /** Reads every record. Empty files must have been set aside before this (§3.4). */
  async load(): Promise<void> {
    this.cache.clear();
    const unreadable: UnreadableInboxRecord[] = [];
    for (const id of await this.repository.listRecordIds()) {
      const result = await this.repository.read(id);
      if (result.kind === 'current' || result.kind === 'migrated') {
        this.cache.set(id, {
          item: result.record.payload,
          revision: result.record.revision,
          updatedAt: result.record.updatedAt,
        });
      } else if (result.kind === 'future' || result.kind === 'corrupt') {
        unreadable.push({ id, reason: result.kind, path: getVersionedRecordPath(INBOX_PATH, id) });
      }
    }
    this.unreadableRecords = unreadable;
    this.loaded = true;
  }

  isReady(): boolean {
    return this.loaded;
  }

  entries(): InboxEntry[] {
    return [...this.cache.values()].map(entry => ({
      item: entry.item,
      updatedAt: entry.updatedAt,
      revision: entry.revision,
    }));
  }

  unreadable(): UnreadableInboxRecord[] {
    return [...this.unreadableRecords];
  }

  /** The item as this store last read or wrote it. */
  get(id: string): InboxItem | undefined {
    return this.cache.get(id)?.item;
  }

  /** Called once for each new item a thread registers; never for a duplicate. Returns the unsubscribe. */
  onRegistered(listener: (item: InboxItem) => void): () => void {
    this.registrationListeners.add(listener);
    return () => this.registrationListeners.delete(listener);
  }

  /** Called after any item changes. Returns the unsubscribe. */
  onChange(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  /** The host half of `ask_human`: validation, limits, the duplicate rule, then one new file. */
  register(args: AskHumanArgs, origin: InboxOrigin, today: string): Promise<AskHumanOutcome> {
    return this.inTurn(() => this.registerNow(args, origin, today));
  }

  private inTurn<T>(write: () => Promise<T>): Promise<T> {
    const run = this.writeQueue.then(write);
    this.writeQueue = run.catch(() => undefined);
    return run;
  }

  /** `withdraw_human_request`: only an open item of the calling conversation. */
  async withdraw(id: string, conversationId: string): Promise<WithdrawHumanRequestOutcome> {
    const refused = this.refuseThreadChange(id, conversationId);
    if (refused) return refused;
    const result = await this.change(id, item => (
      item.origin.conversationId === conversationId
        ? withdrawInboxItem(item, 'thread', this.now())
        : { ok: false, reason: 'not-open', message: `Inbox item ${id} was registered by another conversation; nothing changed.` }
    ));
    if (result.ok) return { ok: true, id };
    return {
      ok: false,
      reason: result.reason === 'invalid' ? 'not-open' : result.reason,
      message: result.message,
    };
  }

  /**
   * `clarify_human_request`: the thread explains an open item of its own,
   * after the person asked about it (§6.7). The item stays open.
   */
  async clarify(id: string, conversationId: string, detail: string): Promise<ClarifyHumanRequestOutcome> {
    const refused = this.refuseThreadChange(id, conversationId);
    if (refused) return refused;
    const result = await this.change(id, item => (
      item.origin.conversationId === conversationId
        ? addInboxClarification(item, 'thread', detail, this.now())
        : { ok: false, reason: 'not-open', message: `Inbox item ${id} was registered by another conversation; nothing changed.` }
    ));
    if (result.ok) return { ok: true, id };
    return { ok: false, reason: result.reason, message: result.message };
  }

  /**
   * The person's question about an open item, kept on it once it has been
   * handed to the thread (§6.7). Answers nothing: the item stays open.
   */
  async recordAskBack(id: string, question: string): Promise<ChangeResult> {
    return this.change(id, item => addInboxClarification(item, 'person', question, this.now()));
  }

  /** The person's answer, from the Inbox view. It waits for delivery (§6.3 step 1). */
  async answer(
    id: string,
    answer: { readonly optionId?: string; readonly text?: string },
  ): Promise<ChangeResult> {
    return this.change(id, item => answerInboxItem(item, answer, this.now()));
  }

  /**
   * The person's "not needed". Unlike a thread's withdraw, the thread is told:
   * the dismissal waits for delivery as an answer does (§3.2).
   */
  async dismiss(id: string): Promise<ChangeResult> {
    return this.change(id, item => withdrawInboxItem(item, 'person', this.now()));
  }

  /** §6.3 step 2: written before the send. Refused unless the delivery is pending or failed. */
  async beginDelivery(id: string): Promise<ChangeResult> {
    return this.change(id, item => beginInboxDelivery(item, this.now()));
  }

  /** The message is in the conversation (§6.3 step 3). */
  async markDelivered(id: string): Promise<ChangeResult> {
    return this.change(id, item => finishInboxDelivery(item, this.now()));
  }

  /** The attempt did not land (§6.3 step 4). `error` is the kind, a code; the row puts it in words. */
  async markDeliveryFailed(id: string, error: InboxDeliveryError): Promise<ChangeResult> {
    return this.change(id, item => failInboxDelivery(item, error));
  }

  /** The origin conversation is gone: nothing is sent, the answer stays (§3.3). */
  async skipDelivery(id: string): Promise<ChangeResult> {
    return this.change(id, item => skipInboxDelivery(item));
  }

  /**
   * The origin conversation was deleted: its open items become orphaned, an
   * answer that had not reached it has its delivery skipped (the answer stays,
   * for a person to see), and its finished items are removed at once (§3.6).
   */
  async orphanConversation(conversationId: string): Promise<void> {
    if (!this.loaded) return;
    for (const [id, entry] of [...this.cache]) {
      if (entry.item.origin.conversationId !== conversationId) continue;
      if (isInboxItemFinished(entry.item)) {
        await this.removeEntry(id, entry);
      } else {
        await this.change(id, item => ({ ok: true, item: orphanInboxItem(item) }));
      }
    }
  }

  /** Deletes items that ended more than 30 days ago. Run once at start. Returns the ids removed. */
  async sweep(): Promise<string[]> {
    if (!this.loaded) return [];
    const now = this.now();
    const removed: string[] = [];
    for (const [id, entry] of [...this.cache]) {
      if (!isInboxItemExpired(entry.item, entry.updatedAt, now)) continue;
      if (await this.removeEntry(id, entry)) removed.push(id);
    }
    return removed;
  }

  /** What `inbox_status` reports to the parent `parentConversationId`. */
  childStatus(parentConversationId: string, since: InboxStatusCursorInput): InboxStatusOutcome {
    return summarizeChildInbox(this.entries(), parentConversationId, since, this.now());
  }

  /**
   * Why a thread may not change the item, before reading it: the store is not
   * ready, the record is one this build will not write, or another
   * conversation registered it. Null when it may try.
   */
  private refuseThreadChange(
    id: string,
    conversationId: string,
  ): { ok: false; reason: 'unavailable' | 'not-yours'; message: string } | null {
    if (!this.loaded) return unavailable();
    const unreadable = this.unreadableRecords.find(record => record.id === id);
    if (unreadable) {
      return {
        ok: false,
        reason: 'unavailable',
        message: unreadable.reason === 'future'
          ? `Inbox item ${id} was written by a newer Grimoire; this build will not change it.`
          : `Inbox item ${id} cannot be read; nothing changed.`,
      };
    }
    const cached = this.cache.get(id);
    if (cached && cached.item.origin.conversationId !== conversationId) {
      return {
        ok: false,
        reason: 'not-yours',
        message: `Inbox item ${id} was registered by another conversation; nothing changed.`,
      };
    }
    return null;
  }

  private async registerNow(args: AskHumanArgs, origin: InboxOrigin, today: string): Promise<AskHumanOutcome> {
    if (!this.loaded) return unavailable();
    const plan = planInboxRegistration({
      args,
      origin,
      existing: [...this.cache.values()].map(entry => entry.item),
      now: this.now(),
      today,
      newId: this.newId,
    });
    if (plan.kind === 'refuse') {
      return { ok: false, reason: plan.reason, message: plan.message };
    }
    if (plan.kind === 'duplicate') {
      return registered(plan.item, true);
    }
    try {
      const record = await this.repository.save(plan.item.id, plan.item, null);
      this.cache.set(plan.item.id, {
        item: record.payload,
        revision: record.revision,
        updatedAt: record.updatedAt,
      });
    } catch (error) {
      return {
        ok: false,
        reason: 'unavailable',
        message: `The inbox could not save the item (${errorText(error)}). Try again later, or ask in your reply.`,
      };
    }
    this.notify();
    this.notifyRegistered(plan.item);
    return registered(plan.item, false);
  }

  /**
   * Applies a transition to the record as it is on disk now.
   *
   * Decided against a fresh read, written with that read's revision, and
   * decided again if another writer got in between: the transition may then
   * refuse, which is the point — a withdraw that lost to an answer must not
   * overwrite it.
   */
  private change(id: string, transition: (item: InboxItem) => InboxTransition): Promise<ChangeResult> {
    return this.inTurn(() => this.changeNow(id, transition));
  }

  private async changeNow(id: string, transition: (item: InboxItem) => InboxTransition): Promise<ChangeResult> {
    if (!this.loaded) return { ok: false, reason: 'unavailable', message: 'The inbox is not ready yet.' };
    for (let attempt = 0; attempt < CONFLICT_ATTEMPTS; attempt += 1) {
      const current = await this.repository.read(id);
      if (current.kind === 'absent') {
        this.cache.delete(id);
        return { ok: false, reason: 'not-found', message: `There is no inbox item ${id}.` };
      }
      if (current.kind === 'future' || current.kind === 'corrupt') {
        return { ok: false, reason: 'unavailable', message: `Inbox item ${id} cannot be changed by this build.` };
      }
      this.cache.set(id, {
        item: current.record.payload,
        revision: current.record.revision,
        updatedAt: current.record.updatedAt,
      });
      const decided = transition(current.record.payload);
      if (!decided.ok) return decided;
      // A transition that changed nothing writes nothing: a rewrite would move
      // `updatedAt`, which retention counts from and `inbox_status` reports.
      if (decided.item === current.record.payload) return decided;
      try {
        const record = await this.repository.save(id, decided.item, current.record.revision);
        this.cache.set(id, { item: record.payload, revision: record.revision, updatedAt: record.updatedAt });
        this.notify();
        return { ok: true, item: record.payload };
      } catch (error) {
        if (error instanceof RevisionConflictError) continue;
        return { ok: false, reason: 'unavailable', message: `The inbox could not save the change (${errorText(error)}).` };
      }
    }
    return { ok: false, reason: 'unavailable', message: `Inbox item ${id} kept changing; nothing changed.` };
  }

  private async removeEntry(id: string, entry: CachedEntry): Promise<boolean> {
    try {
      await this.repository.remove(id, entry.revision);
    } catch {
      // Changed or unreadable since it was read: leave it for the next start.
      return false;
    }
    this.cache.delete(id);
    this.notify();
    return true;
  }

  private notifyRegistered(item: InboxItem): void {
    for (const listener of this.registrationListeners) {
      try {
        listener(item);
      } catch {
        // A listener that throws must not undo a registration that landed.
      }
    }
  }

  private notify(): void {
    for (const listener of this.listeners) {
      try {
        listener();
      } catch {
        // A listener that throws must not undo a write that landed.
      }
    }
  }
}

function registered(item: InboxItem, duplicate: boolean): AskHumanOutcome {
  return {
    ok: true,
    id: item.id,
    title: item.title,
    duplicate,
    options: (item.options ?? []).map(option => ({ id: option.id, label: option.label })),
  };
}

function unavailable(): { ok: false; reason: 'unavailable'; message: string } {
  return {
    ok: false,
    reason: 'unavailable',
    message: 'The inbox is not ready yet. Try again later, or ask the person in your reply.',
  };
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
