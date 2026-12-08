/**
 * Closing a thread this one started, once it has nothing left to do.
 *
 * Closing is the tab only: the conversation stays on disk and can be opened
 * again from the Threads view or the history, and an inbox answer for it
 * reopens it (`docs/inbox-design.md` §6.2).
 */
export interface ThreadCloseArgs {
  /** The id `start_thread` returned, or the thread's tab title. */
  readonly thread: string;
}

export type ThreadCloseRefusal = 'not-found' | 'not-yours' | 'ambiguous' | 'working' | 'shown' | 'unavailable';

export type ThreadCloseOutcome =
  | { readonly ok: true; readonly title: string; readonly openInboxItems: number }
  | { readonly ok: false; readonly reason: ThreadCloseRefusal; readonly message: string };

/** Asks the host to close a child of the thread that is calling. */
export type ThreadCloser = (args: ThreadCloseArgs) => Promise<ThreadCloseOutcome>;
