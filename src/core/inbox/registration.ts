import { planRegistration } from '@naradice/inbox';

import type { AskHumanArgs, AskHumanRefusal } from './askHuman';
import { fromCommonRecord, isoTime, toCommonRecord } from './commonRecord';
import type { InboxItem, InboxOrigin } from './types';
import { INBOX_LIMITS, validateAskHumanArgs } from './validation';

export interface InboxRegistrationInput {
  readonly args: AskHumanArgs;
  readonly origin: InboxOrigin;
  /** Every item the store can read. */
  readonly existing: readonly InboxItem[];
  readonly now: number;
  /** The person's local date, `YYYY-MM-DD`. */
  readonly today: string;
  readonly newId: () => string;
}

export type InboxRegistrationPlan =
  | { readonly kind: 'create'; readonly item: InboxItem }
  | { readonly kind: 'duplicate'; readonly item: InboxItem }
  | { readonly kind: 'refuse'; readonly reason: AskHumanRefusal; readonly message: string };

const ORIGIN_REF_KEYS = ['conversationId', 'providerId', 'projectId', 'roleNotePath'] as const;

/**
 * Decides what one `ask_human` call does, without touching storage, by the
 * shared rules (`@naradice/inbox` `planRegistration`).
 *
 * The order is deliberate: a duplicate is answered with the item already open
 * even when the conversation is at its limit, because the thread asking again
 * is not asking for more.
 */
export function planInboxRegistration(input: InboxRegistrationInput): InboxRegistrationPlan {
  // Grimoire's defaults (a task takes no written answer unless asked) go in
  // first; the shared plan then checks the same arguments again.
  const validation = validateAskHumanArgs(input.args, input.today);
  if (!validation.ok) {
    return { kind: 'refuse', reason: 'invalid', message: validation.message };
  }

  const ref: Record<string, unknown> = {};
  for (const key of ORIGIN_REF_KEYS) {
    if (input.origin[key] !== undefined) ref[key] = input.origin[key];
  }
  const byId = new Map(input.existing.map(item => [item.id, item]));
  const plan = planRegistration({
    args: { ...input.args, allowFreeform: validation.value.allowFreeform },
    source: {
      system: 'grimoire',
      key: `grimoire-origin:${input.origin.conversationId}`,
      ref,
      displayName: input.origin.threadTitle,
      parentRef: input.origin.parentConversationId ?? null,
    },
    deliverTo: { mode: 'adapter', adapter: 'grimoire', target: { ...ref }, idempotencyGuarantee: 'guaranteed' },
    existing: input.existing.map(toCommonRecord),
    now: isoTime(input.now),
    today: input.today,
    newId: input.newId,
  });

  if (plan.kind === 'refuse') {
    if (plan.reason === 'limit-total') {
      return {
        kind: 'refuse',
        reason: 'limit-vault',
        message: `The inbox is full (${INBOX_LIMITS.openPerVault} open items in this vault); `
          + 'tell the person in your reply instead.',
      };
    }
    return { kind: 'refuse', reason: plan.reason, message: plan.message };
  }
  if (plan.kind === 'duplicate') {
    return { kind: 'duplicate', item: byId.get(plan.record.item.id) ?? fromCommonRecord(plan.record) };
  }
  // The origin is kept as the thread gave it (an empty `projectId` too).
  return { kind: 'create', item: { ...fromCommonRecord(plan.record), origin: input.origin } };
}
