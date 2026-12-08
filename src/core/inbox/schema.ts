import type { RecordSchema } from '../persistence/VersionedRecord';
import {
  INBOX_SCHEMA_VERSION,
  type InboxAnswer,
  type InboxClarification,
  type InboxDelivery,
  type InboxItem,
  type InboxOption,
  type InboxOrigin,
  type InboxWithdrawal,
} from './types';

const KINDS = new Set(['decision', 'task']);
const STATUSES = new Set(['open', 'answered', 'withdrawn', 'orphaned']);
const DELIVERY_STATES = new Set(['pending', 'delivering', 'delivered', 'failed', 'skipped']);

type Fields = Record<string, unknown>;

function fail(field: string): never {
  throw new Error(`Inbox item field "${field}" is missing or malformed.`);
}

function object(value: unknown, field: string): Fields {
  if (!value || typeof value !== 'object' || Array.isArray(value)) fail(field);
  return value as Fields;
}

function string(value: unknown, field: string): string {
  if (typeof value !== 'string') fail(field);
  return value;
}

function optionalString(value: unknown, field: string): string | undefined {
  return value === undefined ? undefined : string(value, field);
}

function number(value: unknown, field: string): number {
  if (typeof value !== 'number' || !Number.isFinite(value)) fail(field);
  return value;
}

function oneOf<T extends string>(value: unknown, allowed: Set<string>, field: string): T {
  if (typeof value !== 'string' || !allowed.has(value)) fail(field);
  return value as T;
}

function decodeOption(value: unknown): InboxOption {
  const fields = object(value, 'options[]');
  const description = optionalString(fields.description, 'options[].description');
  return {
    id: string(fields.id, 'options[].id'),
    label: string(fields.label, 'options[].label'),
    ...(description !== undefined ? { description } : {}),
    ...(fields.recommended === true ? { recommended: true } : {}),
  };
}

function decodeOrigin(value: unknown): InboxOrigin {
  const fields = object(value, 'origin');
  const projectId = optionalString(fields.projectId, 'origin.projectId');
  const roleNotePath = optionalString(fields.roleNotePath, 'origin.roleNotePath');
  const parentConversationId = optionalString(fields.parentConversationId, 'origin.parentConversationId');
  return {
    conversationId: string(fields.conversationId, 'origin.conversationId'),
    providerId: string(fields.providerId, 'origin.providerId'),
    ...(projectId !== undefined ? { projectId } : {}),
    threadTitle: string(fields.threadTitle, 'origin.threadTitle'),
    ...(roleNotePath !== undefined ? { roleNotePath } : {}),
    ...(parentConversationId !== undefined ? { parentConversationId } : {}),
  };
}

function decodeAnswer(value: unknown): InboxAnswer {
  const fields = object(value, 'answer');
  const optionId = optionalString(fields.optionId, 'answer.optionId');
  const text = optionalString(fields.text, 'answer.text');
  return {
    ...(optionId !== undefined ? { optionId } : {}),
    ...(text !== undefined ? { text } : {}),
    answeredAt: number(fields.answeredAt, 'answer.answeredAt'),
  };
}

function decodeDelivery(value: unknown): InboxDelivery {
  const fields = object(value, 'delivery');
  const lastError = optionalString(fields.lastError, 'delivery.lastError');
  return {
    state: oneOf(fields.state, DELIVERY_STATES, 'delivery.state'),
    attempts: number(fields.attempts, 'delivery.attempts'),
    lastAttemptAt: number(fields.lastAttemptAt, 'delivery.lastAttemptAt'),
    ...(lastError !== undefined ? { lastError } : {}),
    deliveredAt: number(fields.deliveredAt, 'delivery.deliveredAt'),
    ...(fields.held === true ? { held: true as const } : {}),
  };
}

function decodeWithdrawal(value: unknown): InboxWithdrawal {
  const fields = object(value, 'withdrawn');
  const by = fields.by;
  if (by !== 'thread' && by !== 'person') fail('withdrawn.by');
  return { at: number(fields.at, 'withdrawn.at'), by };
}

function decodeClarification(value: unknown): InboxClarification {
  const fields = object(value, 'clarifications[]');
  const by = fields.by;
  if (by !== 'person' && by !== 'thread') fail('clarifications[].by');
  return {
    by,
    text: string(fields.text, 'clarifications[].text'),
    at: number(fields.at, 'clarifications[].at'),
  };
}

function stringArray(value: unknown, field: string): string[] {
  if (!Array.isArray(value)) fail(field);
  return value.map(entry => string(entry, `${field}[]`));
}

/**
 * Reads a payload into an item, or throws. A record that does not decode is
 * listed as unreadable and left where it is (§3.6), never repaired by guess.
 */
export function decodeInboxItem(payload: unknown): InboxItem {
  const fields = object(payload, 'payload');
  const detail = optionalString(fields.detail, 'detail');
  const dueAt = optionalString(fields.dueAt, 'dueAt');
  if (typeof fields.allowFreeform !== 'boolean') fail('allowFreeform');
  return {
    id: string(fields.id, 'id'),
    kind: oneOf(fields.kind, KINDS, 'kind'),
    status: oneOf(fields.status, STATUSES, 'status'),
    title: string(fields.title, 'title'),
    question: string(fields.question, 'question'),
    ...(detail !== undefined ? { detail } : {}),
    ...(fields.options !== undefined
      ? {
        options: Array.isArray(fields.options) ? fields.options.map(decodeOption) : fail('options'),
      }
      : {}),
    allowFreeform: fields.allowFreeform,
    ...(fields.links !== undefined ? { links: stringArray(fields.links, 'links') } : {}),
    ...(dueAt !== undefined ? { dueAt } : {}),
    createdAt: number(fields.createdAt, 'createdAt'),
    origin: decodeOrigin(fields.origin),
    ...(fields.answer !== undefined ? { answer: decodeAnswer(fields.answer) } : {}),
    ...(fields.delivery !== undefined ? { delivery: decodeDelivery(fields.delivery) } : {}),
    ...(fields.withdrawn !== undefined ? { withdrawn: decodeWithdrawal(fields.withdrawn) } : {}),
    ...(fields.clarifications !== undefined
      ? {
        clarifications: Array.isArray(fields.clarifications)
          ? fields.clarifications.map(decodeClarification)
          : fail('clarifications'),
      }
      : {}),
  };
}

export const INBOX_RECORD_SCHEMA: RecordSchema<InboxItem> = {
  currentVersion: INBOX_SCHEMA_VERSION,
  decode: decodeInboxItem,
};
