import type { AskHumanArgs } from './askHuman';
import type { InboxItemKind, InboxOption } from './types';

/** The limits `docs/inbox-design.md` §4.2 and §4.4 set. */
export const INBOX_LIMITS = {
  question: 300,
  detail: 2000,
  minOptions: 2,
  maxOptions: 6,
  optionLabel: 80,
  optionDescription: 300,
  links: 8,
  /** Row label; a longer one is shortened, not refused. */
  title: 80,
  /** One question or explanation about an open item (§6.7). */
  clarification: 2000,
  /** Questions and explanations on one item, together. */
  clarifications: 20,
  openPerConversation: 10,
  openPerVault: 50,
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

const OPTION_IDS = 'abcdefghijklmnopqrstuvwxyz';
const DATE_PATTERN = /^(\d{4})-(\d{2})-(\d{2})$/;

/** The same question asked twice reads the same here: case and white space do not count. */
export function normalizeQuestion(question: string): string {
  return question.normalize('NFKC').trim().replace(/\s+/g, ' ').toLowerCase();
}

export function shortenText(text: string, limit: number): string {
  const flat = text.replace(/\s+/g, ' ').trim();
  return flat.length > limit ? `${flat.slice(0, limit - 1)}…` : flat;
}

function invalid(message: string): AskHumanValidation {
  return { ok: false, message };
}

/** A vault-relative path with an optional `#heading`: no drive, no root, no `..`. */
function isVaultRelativeLink(link: string): boolean {
  const path = link.split('#')[0].replace(/\\/g, '/');
  if (!path.trim()) return false;
  if (path.startsWith('/') || /^[A-Za-z]:/.test(path) || /^[a-z][a-z0-9+.-]*:\/\//i.test(path)) return false;
  return !path.split('/').some(segment => segment === '..');
}

function isCalendarDate(value: string): boolean {
  const match = DATE_PATTERN.exec(value);
  if (!match) return false;
  const [year, month, day] = [Number(match[1]), Number(match[2]), Number(match[3])];
  const date = new Date(Date.UTC(year, month - 1, day));
  return date.getUTCFullYear() === year && date.getUTCMonth() === month - 1 && date.getUTCDate() === day;
}

/**
 * Checks what a thread passed to `ask_human`, naming the field and the rule
 * when something is wrong (§4.4 `invalid`).
 *
 * `today` is the person's local date, `YYYY-MM-DD`: a due date is a day on
 * their calendar, not an instant.
 */
export function validateAskHumanArgs(args: AskHumanArgs, today: string): AskHumanValidation {
  const kind = args.kind;
  if (kind !== 'decision' && kind !== 'task') {
    return invalid('`kind` must be "decision" or "task".');
  }

  const question = typeof args.question === 'string' ? args.question.trim() : '';
  if (question.length < 1 || question.length > INBOX_LIMITS.question) {
    return invalid(`\`question\` must be 1–${INBOX_LIMITS.question} characters.`);
  }

  let detail: string | undefined;
  if (args.detail !== undefined) {
    detail = args.detail.trim();
    if (detail.length > INBOX_LIMITS.detail) {
      return invalid(`\`detail\` must be at most ${INBOX_LIMITS.detail} characters.`);
    }
    if (!detail) detail = undefined;
  }

  const allowFreeform = args.allowFreeform ?? kind === 'decision';
  const rawOptions = args.options ?? [];
  let options: InboxOption[] | undefined;
  if (kind === 'task') {
    if (rawOptions.length > 0) {
      return invalid('`options` are not allowed on a task: a task is marked done, not chosen.');
    }
  } else if (rawOptions.length > 0 || !allowFreeform) {
    if (rawOptions.length < INBOX_LIMITS.minOptions || rawOptions.length > INBOX_LIMITS.maxOptions) {
      return invalid(
        `\`options\` must have ${INBOX_LIMITS.minOptions}–${INBOX_LIMITS.maxOptions} entries for a decision, `
        + 'or none when `allowFreeform` is true.',
      );
    }
    if (rawOptions.filter(option => option.recommended === true).length > 1) {
      return invalid('At most one option may be `recommended`.');
    }
    options = [];
    for (const [index, option] of rawOptions.entries()) {
      const label = typeof option.label === 'string' ? option.label.trim() : '';
      if (label.length < 1 || label.length > INBOX_LIMITS.optionLabel) {
        return invalid(`Each option \`label\` must be 1–${INBOX_LIMITS.optionLabel} characters.`);
      }
      const description = option.description?.trim();
      if (description && description.length > INBOX_LIMITS.optionDescription) {
        return invalid(`Each option \`description\` must be at most ${INBOX_LIMITS.optionDescription} characters.`);
      }
      options.push({
        id: OPTION_IDS[index],
        label,
        ...(description ? { description } : {}),
        ...(option.recommended === true ? { recommended: true } : {}),
      });
    }
  }

  let links: string[] | undefined;
  if (args.links !== undefined && args.links.length > 0) {
    if (args.links.length > INBOX_LIMITS.links) {
      return invalid(`\`links\` may hold at most ${INBOX_LIMITS.links} vault paths.`);
    }
    links = [];
    for (const link of args.links) {
      const trimmed = typeof link === 'string' ? link.trim() : '';
      if (!isVaultRelativeLink(trimmed)) {
        return invalid('`links` must be vault-relative paths, optionally with `#heading`; no absolute paths or `..`.');
      }
      links.push(trimmed);
    }
  }

  let dueAt: string | undefined;
  if (args.due !== undefined && args.due.trim() !== '') {
    const due = args.due.trim();
    if (!isCalendarDate(due)) {
      return invalid('`due` must be a date written YYYY-MM-DD.');
    }
    if (due < today) {
      return invalid(`\`due\` is in the past (today is ${today}).`);
    }
    dueAt = due;
  }

  const title = shortenText(args.title?.trim() || question, INBOX_LIMITS.title);

  return {
    ok: true,
    value: {
      kind,
      title,
      question,
      ...(detail ? { detail } : {}),
      ...(options ? { options } : {}),
      allowFreeform,
      ...(links ? { links } : {}),
      ...(dueAt ? { dueAt } : {}),
    },
  };
}
