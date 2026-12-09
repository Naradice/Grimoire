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

/**
 * Why a delivery failed, as recorded. A code, so the row can say it in the
 * person's language (`chat.ui.inbox.deliveryError.*`); never a sentence or a
 * transcript.
 *
 * - `unreadable`: a send a restart cut off, in a conversation that could not
 *   be read to see whether it arrived. Only a person sends it again (§6.3).
 * - `interrupted`: a send a restart cut off, not in a transcript that loaded
 *   completely; sent again at once.
 */
export const INBOX_DELIVERY_ERRORS = [
  'closed',
  'not-taken',
  'no-tab',
  'not-bound',
  'no-input',
  'provider-off',
  'send-failed',
  'unreadable',
  'interrupted',
] as const;

export type InboxDeliveryError = typeof INBOX_DELIVERY_ERRORS[number];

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
  /**
   * An `InboxDeliveryError` code. Read as a plain string: a record written
   * before the codes holds a sentence, and `inboxDeliveryErrorCode` reads both.
   */
  readonly lastError?: string;
  readonly deliveredAt: number;
  /**
   * The person has not sent it yet (§6.6): a pending answer that waits for
   * *Send*, *Send now*, or the thread's last open item to close. Absent once
   * a delivery begins. A build that does not know it reads a plain `pending`.
   */
  readonly held?: true;
}

export interface InboxWithdrawal {
  readonly at: number;
  readonly by: 'thread' | 'person';
}

/**
 * One turn of a talk about an open item, before it is answered (§6.7): the
 * person asks the thread about it, the thread explains. The item stays open.
 * Plain text from the person; markdown from the thread, like `detail`.
 */
export interface InboxClarification {
  readonly by: 'person' | 'thread';
  readonly text: string;
  readonly at: number;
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
  /**
   * The person's questions about the item and the thread's answers, in order
   * (§6.7). Absent until the first. A build that does not know it drops it on
   * its next write of the item.
   */
  readonly clarifications?: readonly InboxClarification[];
}

/** An item and when its record last changed (the envelope's `updatedAt`). */
export interface InboxEntry {
  readonly item: InboxItem;
  readonly updatedAt: number;
  /**
   * The record's revision. `inbox_status` puts it in its cursor to tell an
   * item already shown at the cursor's millisecond from one changed again in
   * that same millisecond (T-090). Absent, the item's id alone is used.
   */
  readonly revision?: number;
}

/** A record this build will not act on, listed with its path rather than dropped. */
export interface UnreadableInboxRecord {
  readonly id: string;
  readonly reason: 'future' | 'corrupt';
  readonly path: string;
}
