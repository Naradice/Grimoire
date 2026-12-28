import { createHash } from 'node:crypto';

import type { InboxStatusCursorInput, InboxStatusOutcome } from './askHuman';
import type {
  InboxAnswer,
  InboxDelivery,
  InboxDeliveryError,
  InboxDeliveryState,
  InboxItem,
  InboxItemKind,
  InboxItemStatus,
  InboxOption,
  InboxOrigin,
} from './types';
import { normalizeQuestion, shortenText, type ValidatedAsk } from './validation';

/**
 * Wire types and pure mappers for the wordstation HTTP/SSE API (`/api/v1`).
 *
 * Kept strictly in `src/core/inbox/` and provider-neutral. Never logs or echoes
 * adapter tokens.
 */

/** Where wordstation listens unless it is told otherwise. */
export const DEFAULT_WORDSTATION_URL = 'http://127.0.0.1:3841';

export interface WordstationLink {
  readonly kind: 'url' | 'obsidian-note';
  readonly label: string;
  readonly href: string;
  readonly vault?: string;
  readonly file?: string;
  readonly heading?: string;
}

export interface WordstationOption {
  readonly id: string;
  readonly label: string;
  readonly description?: string;
  readonly style?: 'default' | 'primary' | 'danger';
}

export interface WordstationSource {
  readonly system: string;
  readonly key: string;
  readonly ref: Record<string, unknown>;
  readonly displayName: string;
  readonly url?: string;
  readonly parentRef?: string;
}

export interface WordstationDeliveryTarget {
  readonly mode: 'adapter' | 'none';
  readonly adapter?: string;
  readonly target?: Record<string, unknown>;
  readonly idempotencyGuarantee: 'guaranteed' | 'best-effort' | 'none';
}

export interface WordstationCreateItemRequest {
  readonly type: 'decision' | 'task';
  readonly title: string;
  readonly question: string;
  readonly detail?: string;
  readonly links?: readonly WordstationLink[];
  readonly options?: readonly WordstationOption[];
  readonly allowFreeform: boolean;
  readonly source: WordstationSource;
  readonly deliverTo: WordstationDeliveryTarget;
  readonly dangerLevel: 'normal' | 'high';
  readonly dueAt?: string;
}

export interface WordstationItem {
  readonly id: string;
  readonly type: string;
  readonly title: string;
  readonly question: string;
  readonly detail: string | null;
  readonly links: readonly WordstationLink[];
  readonly options: readonly WordstationOption[];
  readonly allowFreeform: boolean;
  readonly source: WordstationSource;
  readonly deliverTo: WordstationDeliveryTarget;
  readonly status: string;
  readonly statusReason: string | null;
  readonly withdrawnBy: 'source' | 'person' | 'system' | null;
  readonly revision: number;
  readonly seq: number;
  readonly dueAt: string | null;
  readonly createdAt: string;
  readonly updatedAt: string;
}

export interface WordstationAnswerSummary {
  readonly id: string;
  readonly optionId: string | null;
  readonly text: string | null;
  readonly answeredBy?: string;
  readonly createdAt: string;
}

export interface WordstationDeliverySummary {
  readonly id: string;
  readonly itemId?: string;
  readonly state: InboxDeliveryState;
  readonly retryPolicy?: 'auto' | 'manual_only';
  readonly waitsForPerson?: boolean;
  readonly attemptCount: number;
  readonly nextRetryAt?: string | null;
  readonly lastErrorCode: string | null;
  readonly lastAttemptAt?: string | null;
  readonly deliveredAt?: string | null;
  readonly updatedAt: string;
}

export interface WordstationItemListEntry {
  readonly item: WordstationItem;
  readonly answerSummary: WordstationAnswerSummary | null;
  readonly deliverySummary: WordstationDeliverySummary | null;
}

export interface WordstationItemDetailResponse {
  readonly item: WordstationItem;
  readonly answers: readonly WordstationAnswerSummary[];
  readonly deliveries: readonly WordstationDeliverySummary[];
}

export interface WordstationPendingDeliveriesResponse {
  readonly deliveries: readonly WordstationDeliverySummary[];
}

export interface WordstationChildStatusItem {
  readonly id: string;
  readonly sourceKey: string;
  readonly title: string;
  readonly status: string;
  readonly withdrawnBy: string | null;
  readonly revision: number;
  readonly seq: number;
  readonly updatedAt: string;
  readonly latestDeliveryState: string | null;
}

export interface WordstationChildStatusResponse {
  readonly items: readonly WordstationChildStatusItem[];
  readonly nextSeq: number;
}

export interface WordstationHelloEvent {
  readonly instanceId: string;
  readonly latestEventId: number;
  readonly resyncRequired: boolean;
}

export interface WordstationItemEvent {
  readonly itemId: string;
  readonly status?: string;
  readonly withdrawnBy?: string | null;
  readonly seq?: number;
}

export interface WordstationDeliveryEvent {
  readonly deliveryId: string;
  readonly itemId: string;
  readonly adapter?: string;
  readonly triggerKind?: string;
  readonly state?: string;
  readonly waitsForPerson?: boolean;
  readonly lastErrorCode?: string | null;
}

/**
 * Deterministic source.key for a vault's Grimoire conversation + normalized question. The server
 * keeps one item per key, whoever registers it, and a synced vault has the same conversations on
 * every computer: without `vaultId` one computer's question would answer to another's item.
 */
export function deriveSourceKey(
  conversationId: string,
  question: string,
  vaultId: string | undefined,
  suffix?: string,
): string {
  const hash = createHash('sha256')
    .update(`${conversationId}\0${normalizeQuestion(question)}${vaultId ? `\0${vaultId}` : ''}`, 'utf8')
    .digest('hex')
    .slice(0, 16);
  return suffix ? `grimoire:${conversationId}:${hash}:${suffix}` : `grimoire:${conversationId}:${hash}`;
}

/** Converts a vault-relative link (`path/to/note.md#Heading`) to a wordstation `obsidian-note` link. */
export function mapVaultLinkToWordstation(rawLink: string, vaultName?: string): WordstationLink {
  const hashIndex = rawLink.indexOf('#');
  const file = hashIndex >= 0 ? rawLink.slice(0, hashIndex) : rawLink;
  const heading = hashIndex >= 0 ? rawLink.slice(hashIndex + 1) || undefined : undefined;
  const segments = file.split('/').filter(Boolean);
  const baseName = segments.length > 0 ? segments[segments.length - 1] : file;
  const label = heading ? `${baseName}#${heading}` : baseName;
  const params: string[] = [];
  if (vaultName) params.push(`vault=${encodeURIComponent(vaultName)}`);
  params.push(`file=${encodeURIComponent(file)}`);
  if (heading) params.push(`heading=${encodeURIComponent(heading)}`);
  return {
    kind: 'obsidian-note',
    label: label.slice(0, 200),
    href: `obsidian://open?${params.join('&')}`,
    ...(vaultName ? { vault: vaultName } : {}),
    file,
    ...(heading ? { heading } : {}),
  };
}

/** Builds a strict wordstation `POST /api/v1/items` body from validated `ask_human` inputs. */
export function buildWordstationCreateItemPayload(
  value: ValidatedAsk,
  origin: InboxOrigin,
  sourceKey: string,
  vaultName?: string,
  vaultId?: string,
): WordstationCreateItemRequest {
  const ref: Record<string, unknown> = {
    conversationId: origin.conversationId,
    providerId: origin.providerId,
    ...(origin.projectId ? { projectId: origin.projectId } : {}),
    ...(origin.roleNotePath ? { roleNotePath: origin.roleNotePath } : {}),
    ...(vaultName ? { vaultName } : {}),
    ...(vaultId ? { vaultId } : {}),
  };
  const target: Record<string, unknown> = {
    conversationId: origin.conversationId,
    providerId: origin.providerId,
    ...(origin.projectId ? { projectId: origin.projectId } : {}),
    ...(origin.roleNotePath ? { roleNotePath: origin.roleNotePath } : {}),
    ...(vaultName ? { vaultName } : {}),
    ...(vaultId ? { vaultId } : {}),
  };

  return {
    type: value.kind,
    title: value.title.slice(0, 120),
    question: value.question,
    ...(value.detail ? { detail: value.detail } : {}),
    ...(value.links && value.links.length > 0
      ? { links: value.links.map(link => mapVaultLinkToWordstation(link, vaultName)) }
      : {}),
    ...(value.options && value.options.length > 0
      ? {
        options: value.options.map(option => ({
          id: option.id,
          label: option.label,
          ...(option.description ? { description: option.description } : {}),
          ...(option.recommended ? { style: 'primary' as const } : {}),
        })),
      }
      : {}),
    allowFreeform: value.allowFreeform,
    source: {
      system: 'grimoire',
      key: sourceKey,
      ...(origin.parentConversationId ? { parentRef: origin.parentConversationId } : {}),
      displayName: origin.threadTitle.slice(0, 200),
      ref,
    },
    deliverTo: {
      mode: 'adapter',
      adapter: 'grimoire',
      target,
      idempotencyGuarantee: 'guaranteed',
    },
    dangerLevel: 'normal',
    ...(value.dueAt ? { dueAt: value.dueAt } : {}),
  };
}

function asOptionalString(value: unknown): string | undefined {
  return typeof value === 'string' && value.length > 0 ? value : undefined;
}

function parseIsoMs(value: string | null | undefined, fallback = 0): number {
  if (!value) return fallback;
  const parsed = Date.parse(value);
  return Number.isNaN(parsed) ? fallback : parsed;
}

function mapStatus(status: string): InboxItemStatus {
  if (status === 'open' || status === 'answered' || status === 'withdrawn' || status === 'orphaned') {
    return status;
  }
  // `stale` and any future unknown statuses are treated as non-open (`withdrawn`) without crashing.
  return 'withdrawn';
}

function mapKind(type: string): InboxItemKind {
  return type === 'task' ? 'task' : 'decision';
}

function mapWordstationLinkToVault(link: WordstationLink): string {
  if (link.kind === 'obsidian-note' && link.file) {
    return link.heading ? `${link.file}#${link.heading}` : link.file;
  }
  return link.href;
}

export interface WordstationItemVault {
  readonly name?: string;
  /** One vault on one computer. Absent from an item an older build registered. */
  readonly id?: string;
}

/** The vault an item's answer goes to; undefined when the registration did not say. */
export function wordstationItemVault(wsItem: WordstationItem): WordstationItemVault | undefined {
  const read = (key: string) =>
    asOptionalString(wsItem.deliverTo.target?.[key]) ?? asOptionalString(wsItem.source.ref?.[key]);
  const name = read('vaultName');
  const id = read('vaultId');
  return name || id ? { ...(name ? { name } : {}), ...(id ? { id } : {}) } : undefined;
}

/** Converts a wordstation item + optional latest answer & delivery into Grimoire's `InboxItem`. */
export function mapWordstationItemToInboxItem(
  wsItem: WordstationItem,
  answerSummary: WordstationAnswerSummary | null,
  deliverySummary: WordstationDeliverySummary | null,
): InboxItem {
  const ref = wsItem.source.ref ?? {};
  const target = wsItem.deliverTo.target ?? {};
  const conversationId = asOptionalString(ref.conversationId) ?? asOptionalString(target.conversationId) ?? '';
  const providerId = asOptionalString(ref.providerId) ?? asOptionalString(target.providerId) ?? '';
  const projectId = asOptionalString(ref.projectId) ?? asOptionalString(target.projectId);
  const roleNotePath = asOptionalString(ref.roleNotePath) ?? asOptionalString(target.roleNotePath);
  const parentConversationId = asOptionalString(wsItem.source.parentRef);

  const origin: InboxOrigin = {
    conversationId,
    providerId,
    ...(projectId ? { projectId } : {}),
    threadTitle: wsItem.source.displayName || 'Chat',
    ...(roleNotePath ? { roleNotePath } : {}),
    ...(parentConversationId ? { parentConversationId } : {}),
  };

  const options: InboxOption[] | undefined = wsItem.options.length > 0
    ? wsItem.options.map(option => ({
      id: option.id,
      label: option.label,
      ...(option.description ? { description: option.description } : {}),
      ...(option.style === 'primary' ? { recommended: true } : {}),
    }))
    : undefined;

  const links = wsItem.links.length > 0
    ? wsItem.links.map(mapWordstationLinkToVault)
    : undefined;

  const answer: InboxAnswer | undefined = answerSummary
    ? {
      ...(answerSummary.optionId ? { optionId: answerSummary.optionId } : {}),
      ...(answerSummary.text ? { text: answerSummary.text } : {}),
      answeredAt: parseIsoMs(answerSummary.createdAt),
    }
    : undefined;

  const delivery: InboxDelivery | undefined = deliverySummary
    ? {
      state: deliverySummary.state,
      attempts: deliverySummary.attemptCount,
      lastAttemptAt: parseIsoMs(deliverySummary.lastAttemptAt ?? deliverySummary.updatedAt),
      ...(deliverySummary.lastErrorCode ? { lastError: mapWordstationErrorCodeToGrimoire(deliverySummary.lastErrorCode) } : {}),
      deliveredAt: parseIsoMs(deliverySummary.deliveredAt),
    }
    : undefined;

  const status = mapStatus(wsItem.status);
  const withdrawn = status === 'withdrawn'
    ? {
      at: parseIsoMs(wsItem.updatedAt),
      by: wsItem.withdrawnBy === 'person' ? 'person' as const : 'thread' as const,
    }
    : undefined;

  return {
    id: wsItem.id,
    kind: mapKind(wsItem.type),
    status,
    title: wsItem.title,
    question: wsItem.question,
    ...(wsItem.detail ? { detail: wsItem.detail } : {}),
    ...(options ? { options } : {}),
    allowFreeform: wsItem.allowFreeform,
    ...(links ? { links } : {}),
    ...(wsItem.dueAt ? { dueAt: wsItem.dueAt } : {}),
    createdAt: parseIsoMs(wsItem.createdAt),
    origin,
    ...(answer ? { answer } : {}),
    ...(delivery ? { delivery } : {}),
    ...(withdrawn ? { withdrawn } : {}),
  };
}

/** Maps Grimoire's `InboxDeliveryError` codes to wordstation's server-recognized error codes. */
export function mapGrimoireErrorCodeToWordstation(error: InboxDeliveryError): string {
  switch (error) {
    case 'provider-off':
      return 'provider_disabled';
    case 'unreadable':
      return 'unreadable';
    case 'send-failed':
      return 'transport_error';
    default:
      return error;
  }
}

/** Maps wordstation error codes back to Grimoire codes for display in `InboxPanel`. */
export function mapWordstationErrorCodeToGrimoire(code: string): string {
  switch (code) {
    case 'provider_disabled':
      return 'provider-off';
    case 'transport_error':
      return 'send-failed';
    default:
      return code;
  }
}

/** Formats wordstation `GET /api/v1/items/child-status` response as `InboxStatusOutcome`. */
export function formatWordstationChildStatus(
  response: WordstationChildStatusResponse,
  since: InboxStatusCursorInput,
): InboxStatusOutcome {
  if (response.items.length === 0) {
    if (since !== undefined) {
      const fallbackCursor = response.nextSeq > 0 ? String(response.nextSeq) : String(since);
      return { text: `No change since ${since}.`, cursor: fallbackCursor };
    }
    return { text: 'No inbox items from your threads.', cursor: String(response.nextSeq) };
  }
  const lines = response.items.map(item => [
    item.id,
    shortenText(item.title, 80),
    item.status,
    ...(item.latestDeliveryState ? [`delivery ${item.latestDeliveryState}`] : []),
  ].join(' · '));
  return {
    text: lines.join('\n'),
    cursor: String(response.nextSeq),
  };
}

/** Strips adapter tokens, Bearer headers, and URL-embedded credentials from an error string. */
export function redactWordstationSecret(text: string, token: string): string {
  let sanitized = text
    .replace(/Bearer\s+\S+/gi, 'Bearer [REDACTED]')
    .replace(/(:\/\/)([^/\s?#@]+)@/g, '$1[REDACTED]@');
  if (token.length > 0) {
    sanitized = sanitized.split(token).join('[REDACTED]');
  }
  return sanitized;
}
