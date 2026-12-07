import type { AskHumanArgs, AskHumanRefusal } from './askHuman';
import type { InboxItem, InboxOrigin } from './types';
import { INBOX_LIMITS, normalizeQuestion, validateAskHumanArgs } from './validation';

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

/**
 * Decides what one `ask_human` call does, without touching storage.
 *
 * The order is deliberate: a duplicate is answered with the item already open
 * even when the conversation is at its limit, because the thread asking again
 * is not asking for more.
 */
export function planInboxRegistration(input: InboxRegistrationInput): InboxRegistrationPlan {
  const validation = validateAskHumanArgs(input.args, input.today);
  if (!validation.ok) {
    return { kind: 'refuse', reason: 'invalid', message: validation.message };
  }
  const value = validation.value;

  const open = input.existing.filter(item => item.status === 'open');
  const fromThisConversation = open.filter(item => item.origin.conversationId === input.origin.conversationId);
  const normalized = normalizeQuestion(value.question);
  const duplicate = fromThisConversation.find(item => normalizeQuestion(item.question) === normalized);
  if (duplicate) {
    return { kind: 'duplicate', item: duplicate };
  }

  if (fromThisConversation.length >= INBOX_LIMITS.openPerConversation) {
    return {
      kind: 'refuse',
      reason: 'limit-thread',
      message: `This conversation already has ${INBOX_LIMITS.openPerConversation} open inbox items. `
        + 'Wait for answers, or withdraw one you no longer need with withdraw_human_request.',
    };
  }
  if (open.length >= INBOX_LIMITS.openPerVault) {
    return {
      kind: 'refuse',
      reason: 'limit-vault',
      message: `The inbox is full (${INBOX_LIMITS.openPerVault} open items in this vault); `
        + 'tell the person in your reply instead.',
    };
  }

  return {
    kind: 'create',
    item: {
      id: input.newId(),
      kind: value.kind,
      status: 'open',
      title: value.title,
      question: value.question,
      ...(value.detail ? { detail: value.detail } : {}),
      ...(value.options ? { options: value.options } : {}),
      allowFreeform: value.allowFreeform,
      ...(value.links ? { links: value.links } : {}),
      ...(value.dueAt ? { dueAt: value.dueAt } : {}),
      createdAt: input.now,
      origin: input.origin,
    },
  };
}
