import type {
  AskHumanArgs,
  AskHumanOutcome,
  ClarifyHumanRequestOutcome,
  InboxStatusCursorInput,
  InboxStatusOutcome,
  WithdrawHumanRequestOutcome,
} from './askHuman';
import type {
  InboxDeliveryError,
  InboxEntry,
  InboxItem,
  InboxOrigin,
  UnreadableInboxRecord,
} from './types';

export type InboxChangeResult =
  | { readonly ok: true; readonly item: InboxItem }
  | { readonly ok: false; readonly reason: 'not-found' | 'not-open' | 'invalid' | 'unavailable'; readonly message: string };

/** Connection state for remote inbox backends (e.g. wordstation). */
export type InboxConnectionState = 'connected' | 'connecting' | 'disconnected';

/** Snapshot of a remote inbox backend's current connection state. */
export interface InboxConnectionStatus {
  readonly backend: 'local' | 'wordstation';
  readonly state: InboxConnectionState;
  readonly targetUrl?: string;
  readonly reason?: string;
  readonly errorCode?: string;
  readonly pendingOutboxCount?: number;
  readonly updatedAt?: number;
}

/** An outbound registration that failed permanently (e.g. 4xx) and needs explicit retry or discard. */
export interface FailedInboxRegistration {
  readonly id: string;
  readonly question: string;
  readonly threadTitle: string;
  readonly errorCode?: string;
  readonly errorMessage?: string;
  readonly failedAt: number;
}

/**
 * Storage-neutral port for the human inbox.
 *
 * Implemented by both the local vault-file store (`InboxStore`, `.grimoire/inbox/*.json`)
 * and the remote wordstation adapter (`WordstationInboxStore`). Callers in `src/features/`
 * and `src/main.ts` depend only on this interface so storage backends can be swapped
 * without touching chat delivery, tool adapters, or UI components.
 */
export interface InboxBackend {
  load(): Promise<void>;
  isReady(): boolean;
  entries(): InboxEntry[];
  unreadable(): UnreadableInboxRecord[];
  get(id: string): InboxItem | undefined;

  onRegistered(listener: (item: InboxItem) => void): () => void;
  onChange(listener: () => void): () => void;
  /** Optional push hook for remote backends that receive delivery-ready events (e.g. SSE). */
  onDeliveryReady?(listener: (itemId: string) => void): () => void;

  register(args: AskHumanArgs, origin: InboxOrigin, today: string): Promise<AskHumanOutcome>;
  withdraw(id: string, conversationId: string): Promise<WithdrawHumanRequestOutcome>;
  clarify(id: string, conversationId: string, detail: string): Promise<ClarifyHumanRequestOutcome>;
  recordAskBack(id: string, question: string): Promise<InboxChangeResult>;
  answer(
    id: string,
    answer: { readonly optionId?: string; readonly text?: string },
  ): Promise<InboxChangeResult>;
  dismiss(id: string): Promise<InboxChangeResult>;

  /**
   * Whether this vault is the one to deliver the item's answer. A shared
   * backend also lists items other vaults registered; their conversations are
   * not here, and only their own vault may deliver, fail or skip them. Absent:
   * every item is this vault's.
   */
  deliversHere?(id: string): boolean;
  beginDelivery(id: string): Promise<InboxChangeResult>;
  markDelivered(id: string): Promise<InboxChangeResult>;
  markDeliveryFailed(id: string, error: InboxDeliveryError): Promise<InboxChangeResult>;
  skipDelivery(id: string): Promise<InboxChangeResult>;

  orphanConversation(conversationId: string): Promise<void>;
  sweep(): Promise<string[]>;
  childStatus(parentConversationId: string, since: InboxStatusCursorInput): InboxStatusOutcome | Promise<InboxStatusOutcome>;

  /** Permanently failed outbound registrations awaiting explicit user retry or discard. */
  failedRegistrations?(): readonly FailedInboxRegistration[];
  /** Explicitly retries a permanently failed outbound registration. */
  retryFailedRegistration?(id: string): Promise<boolean>;
  /** Explicitly discards a permanently failed outbound registration. */
  discardFailedRegistration?(id: string): Promise<void>;

  /** Optional connection status for remote inbox backends. */
  connectionStatus?(): InboxConnectionStatus;
  /** Optional manual reconnect/resync trigger for remote inbox backends. */
  reconnect?(): Promise<InboxConnectionStatus>;

  /** Releases timers and network connections on plugin unload or backend switch. */
  dispose?(): void;
}
