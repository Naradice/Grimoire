import {
  ASK_LIMITS,
  normalizeQuestion,
  shortenText,
  validateAskHumanArgs as validateCommonAskHumanArgs,
} from '@naradice/inbox';

import type { AskHumanArgs } from './askHuman';
import type { InboxItemKind, InboxOption } from './types';

export { normalizeQuestion, shortenText };

/** The limits `docs/inbox-design.md` §4.2 and §4.4 set: the shared `ask_human` limits. */
export const INBOX_LIMITS = {
  question: ASK_LIMITS.question,
  detail: ASK_LIMITS.detail,
  minOptions: ASK_LIMITS.minOptions,
  maxOptions: ASK_LIMITS.maxOptions,
  optionLabel: ASK_LIMITS.optionLabel,
  optionDescription: ASK_LIMITS.optionDescription,
  links: ASK_LIMITS.links,
  /** Row label; a longer one is shortened, not refused. */
  title: ASK_LIMITS.title,
  /** One question or explanation about an open item (§6.7). */
  clarification: ASK_LIMITS.clarification,
  /** Questions and explanations on one item, together. */
  clarifications: ASK_LIMITS.clarifications,
  openPerConversation: ASK_LIMITS.openPerThread,
  openPerVault: ASK_LIMITS.openTotal,
} as const;

/** The arguments as they will be stored. */
export interface ValidatedAsk {
  readonly kind: InboxItemKind;
  readonly title: string;
  readonly question: string;
  readonly detail?: string;
  readonly options?: readonly InboxOption[];
  readonly allowFreeform: boolean;
  readonly links?: readonly string[];
  readonly dueAt?: string;
}

export type AskHumanValidation =
  | { readonly ok: true; readonly value: ValidatedAsk }
  | { readonly ok: false; readonly message: string };

/**
 * Whether a written answer is allowed when the thread did not say. Grimoire
 * keeps its own default — a decision yes, a task no — so what a thread asked
 * for looks and is stored as before; the shared rules would say yes for both.
 */
function grimoireAllowFreeform(args: AskHumanArgs): boolean | undefined {
  if (args.allowFreeform !== undefined) return args.allowFreeform;
  return args.kind === 'decision' || args.kind === 'task' ? args.kind === 'decision' : undefined;
}

/**
 * Checks what a thread passed to `ask_human`, naming the field and the rule
 * when something is wrong (§4.4 `invalid`). The shared rules decide.
 *
 * `today` is the person's local date, `YYYY-MM-DD`: a due date is a day on
 * their calendar, not an instant.
 */
export function validateAskHumanArgs(args: AskHumanArgs, today: string): AskHumanValidation {
  const checked = validateCommonAskHumanArgs({ ...args, allowFreeform: grimoireAllowFreeform(args) }, today);
  if (!checked.ok) return { ok: false, message: checked.message };
  const value = checked.value;
  return {
    ok: true,
    value: {
      kind: value.type,
      title: value.title,
      question: value.question,
      ...(value.detail !== null ? { detail: value.detail } : {}),
      ...(value.options.length > 0
        ? {
          options: value.options.map(option => ({
            id: option.id,
            label: option.label,
            ...(option.description !== null ? { description: option.description } : {}),
            ...(option.style === 'primary' ? { recommended: true } : {}),
          })),
        }
        : {}),
      allowFreeform: value.allowFreeform,
      ...(value.links.length > 0 ? { links: value.links } : {}),
      ...(value.dueAt !== null ? { dueAt: value.dueAt } : {}),
    },
  };
}
