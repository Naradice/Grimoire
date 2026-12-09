/**
 * The neutral ports behind the inbox tools, the way `threadSpawn.ts` is behind
 * `start_thread`: a provider's tool adapter calls these and knows nothing of
 * the plugin, the tab or the store.
 */

/** What a thread passes to `ask_human` (§4.2). Checked by `validateAskHumanArgs`. */
export interface AskHumanArgs {
  readonly kind: string;
  readonly question: string;
  readonly detail?: string;
  readonly options?: readonly {
    readonly label: string;
    readonly description?: string;
    readonly recommended?: boolean;
  }[];
  readonly allowFreeform?: boolean;
  readonly links?: readonly string[];
  /** `YYYY-MM-DD`, not in the past. */
  readonly due?: string;
  readonly title?: string;
}

/** §4.4. A duplicate is not a refusal: it returns the item already open. */
export type AskHumanRefusal = 'invalid' | 'limit-thread' | 'limit-vault' | 'unavailable';

export type AskHumanOutcome =
  | {
    readonly ok: true;
    readonly id: string;
    readonly title: string;
    /** True when the same question was already open from this conversation. */
    readonly duplicate: boolean;
    readonly options: readonly { readonly id: string; readonly label: string }[];
  }
  | { readonly ok: false; readonly reason: AskHumanRefusal; readonly message: string };

export type WithdrawHumanRequestRefusal = 'not-found' | 'not-yours' | 'not-open' | 'unavailable';

export type WithdrawHumanRequestOutcome =
  | { readonly ok: true; readonly id: string }
  | { readonly ok: false; readonly reason: WithdrawHumanRequestRefusal; readonly message: string };

export type ClarifyHumanRequestRefusal = WithdrawHumanRequestRefusal | 'invalid';

/** §6.7: what `clarify_human_request` did. The item stays open either way. */
export type ClarifyHumanRequestOutcome =
  | { readonly ok: true; readonly id: string }
  | { readonly ok: false; readonly reason: ClarifyHumanRequestRefusal; readonly message: string };

/** Registers, explains and retracts items for the thread that is calling. */
export interface HumanAsker {
  ask(args: AskHumanArgs): Promise<AskHumanOutcome>;
  withdraw(id: string): Promise<WithdrawHumanRequestOutcome>;
  /** Adds an explanation to an open item, after the person asked about it (§6.7). */
  clarify(id: string, detail: string): Promise<ClarifyHumanRequestOutcome>;
}

/** What `inbox_status` returns: compact lines, and the cursor for the next call (§4.5b). */
export interface InboxStatusOutcome {
  readonly text: string;
  /**
   * Opaque to the caller: pass it back as it is. `<ms>;<id>@<revision>,…[;<id>=<n>@<mark>,…]`,
   * the newest change shown, what was already shown at that millisecond
   * (T-090), and how much talk of each item was shown, with a short hash of
   * all the talk shown (T-094, T-098, T-101, T-102) — kept only for items
   * not yet finished, so it grows with those alone (T-104). A bare number or a
   * cursor without the last part from an older build is still read; talk
   * with no count that still matches (none, no hash, T-098's mark) is all
   * shown again, never picked by time (T-102).
   */
  readonly cursor: string;
}

/** A cursor as a caller may pass it back: this build's string, an older build's number, or none. */
export type InboxStatusCursorInput = string | number | undefined;

/**
 * Reads what the calling thread's direct children asked and were answered,
 * changed after `since`. Has no effect on any item.
 */
export type ChildInboxReader = (since: InboxStatusCursorInput) => Promise<InboxStatusOutcome>;
