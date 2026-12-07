/**
 * The human inbox: questions and tasks a thread registered for a person.
 *
 * One record per item under `.grimoire/inbox/`, in the versioned envelope the
 * session store uses. The shape is the one `docs/inbox-design.md` §3.1 fixes,
 * because it is also the contract an outside writer would have to honour.
 */

export const INBOX_SCHEMA_VERSION = 1;

/** `decision`: the person chooses or writes an answer. `task`: the person does something. */
export type InboxItemKind = 'decision' | 'task';

/** `answered`, `withdrawn` and `orphaned` are terminal for the item (§3.2). */
export type InboxItemStatus = 'open' | 'answered' | 'withdrawn' | 'orphaned';

/** Delivery of an answer or a dismissal to the origin conversation (§3.3). */
export type InboxDeliveryState = 'pending' | 'delivering' | 'delivered' | 'failed' | 'skipped';

export interface InboxOption {
  /** Assigned by Grimoire: `a`, `b`, … */
  readonly id: string;
  readonly label: string;
  readonly description?: string;
  readonly recommended?: boolean;
}

/** The conversation that registered the item. The answer goes back there. */
export interface InboxOrigin {
  readonly conversationId: string;
  readonly providerId: string;
  /** Absent for the vault's own scope. */
  readonly projectId?: string;
  /** A snapshot, so a row can be drawn without the tab or the conversation. */
  readonly threadTitle: string;
  readonly roleNotePath?: string;
  /** The thread that started the origin, when one did; a snapshot at registration. */
  readonly parentConversationId?: string;
}

export interface InboxAnswer {
  readonly optionId?: string;
  readonly text?: string;
  readonly answeredAt: number;
}

export interface InboxDelivery {
  readonly state: InboxDeliveryState;
  readonly attempts: number;
  readonly lastAttemptAt: number;
  /** A short code or sentence, never a transcript. */
  readonly lastError?: string;
  readonly deliveredAt: number;
}

export interface InboxWithdrawal {
  readonly at: number;
  readonly by: 'thread' | 'person';
}

export interface InboxItem {
  readonly id: string;
  readonly kind: InboxItemKind;
  readonly status: InboxItemStatus;
  /** Short label for the row; the question, shortened, when the thread gave none. */
  readonly title: string;
  readonly question: string;
  /** Markdown, rendered by Obsidian. Everything else is plain text. */
  readonly detail?: string;
  readonly options?: readonly InboxOption[];
  readonly allowFreeform: boolean;
  /** Vault-relative paths, each with an optional `#heading`. */
  readonly links?: readonly string[];
  /** `YYYY-MM-DD`, only when the thread gave one. */
  readonly dueAt?: string;
  readonly createdAt: number;
  readonly origin: InboxOrigin;
  readonly answer?: InboxAnswer;
  /** Present only for an answered item or one the person dismissed. */
  readonly delivery?: InboxDelivery;
  readonly withdrawn?: InboxWithdrawal;
}

/** An item and when its record last changed (the envelope's `updatedAt`). */
export interface InboxEntry {
  readonly item: InboxItem;
  readonly updatedAt: number;
}

/** A record this build will not act on, listed with its path rather than dropped. */
export interface UnreadableInboxRecord {
  readonly id: string;
  readonly reason: 'future' | 'corrupt';
  readonly path: string;
}
