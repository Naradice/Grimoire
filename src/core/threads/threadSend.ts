/**
 * A follow-up from a thread to one it started: what a review found, or the next
 * step, sent into the child's own conversation so it keeps what it has learnt.
 */
export interface ThreadSendArgs {
  /** The id `start_thread` returned, or the thread's tab title. */
  readonly thread: string;
  readonly message: string;
}

export type ThreadSendRefusal =
  | 'not-found' | 'not-yours' | 'ambiguous' | 'working' | 'not-allowed' | 'limit' | 'budget' | 'usage' | 'unavailable';

export type ThreadSendOutcome =
  | { readonly ok: true; readonly title: string; readonly warning?: string }
  | { readonly ok: false; readonly reason: ThreadSendRefusal; readonly message: string };

/** Asks the host to send a message to a child of the thread that is calling. */
export type ThreadSender = (args: ThreadSendArgs) => Promise<ThreadSendOutcome>;
