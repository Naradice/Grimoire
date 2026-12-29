import type {
  ProviderPlanUsageWindow,
} from '../../../core/providers/types';
import { formatPlanResetLabel, resolvePlanResetDate, UNKNOWN_PLAN_RESET } from '../../../providers/shared/planUsageReset';
import type {
  ProviderPlanUsage,
  ProviderPlanUsageContext,
  ProviderPlanUsageProvider,
} from '../../../providers/shared/providerHostContracts';
import { isRecord } from '../../../utils/records';
import { getCodexProviderSettings } from '../settings';

interface ParsedWindow {
  label: string;
  pct: number;
  reset: string;
  resetAt?: number;
}

const DEFAULT_CODEX_PLAN = 'ChatGPT Pro';
/** The limit the plan's own windows belong to, unless a full answer names another. */
const DEFAULT_LIMIT_ID = 'codex';
type RateLimitsReader = () => Promise<unknown>;
/** What Core was told, oldest first. */
type CoreRateLimitsReader = () => Promise<readonly unknown[]>;

export class CodexPlanUsageStore implements ProviderPlanUsageProvider {
  private usage: ProviderPlanUsage | null = null;
  private planLimitId = DEFAULT_LIMIT_ID;
  private rateLimitsReader: RateLimitsReader | null = null;
  private coreReader: CoreRateLimitsReader | null = null;

  isAvailable(settings: Record<string, unknown>): boolean {
    return getCodexProviderSettings(settings).enabled;
  }

  /** `partial` is an `updated` notice: a window it leaves out still stands. */
  updateFromRateLimits(payload: unknown, options: { partial?: boolean } = {}): boolean {
    const parsed = parseCodexRateLimits(payload);
    if (!parsed) {
      return false;
    }
    const limitId = readLimitId(payload) ?? (options.partial ? this.planLimitId : DEFAULT_LIMIT_ID);
    if (!options.partial) {
      this.planLimitId = limitId;
    } else if (limitId !== this.planLimitId) {
      // Another limit of the account has windows of the same length; they are not the plan's.
      return false;
    }
    const usage = options.partial ? mergeCodexUsage(this.usage, parsed) : parsed;

    const changed = !hasSameCodexUsage(this.usage, usage);
    this.usage = {
      ...usage,
      updatedAt: Date.now(),
    };
    return changed;
  }

  getCachedUsage(_context: ProviderPlanUsageContext): ProviderPlanUsage | null {
    return this.usage;
  }

  async refreshUsage(context: ProviderPlanUsageContext): Promise<ProviderPlanUsage | null> {
    // Where Core runs the chat there is no local daemon to ask.
    if (this.coreReader) {
      try {
        for (const payload of await this.coreReader()) this.updateFromRateLimits(payload);
      } catch {
        // An older Core has no usage to give; keep the last good value.
      }
      return this.getCachedUsage(context);
    }
    if (!this.rateLimitsReader) {
      context.plugin.recordDebugLog?.({
        data: {
          providerId: context.providerId,
          reason: 'missing_rate_limits_reader',
        },
        event: 'reader.missing',
        level: 'debug',
        scope: 'codex.usage',
      });
      return this.getCachedUsage(context);
    }

    try {
      const changed = this.updateFromRateLimits(await this.rateLimitsReader());
      const usage = this.getCachedUsage(context);
      context.plugin.recordDebugLog?.({
        data: {
          changed,
          providerId: context.providerId,
          ...summarizeCodexUsage(usage),
        },
        event: usage ? 'rateLimits.parsed' : 'rateLimits.empty',
        level: usage ? 'info' : 'debug',
        scope: 'codex.usage',
      });
    } catch (error) {
      context.plugin.recordDebugLog?.({
        data: {
          providerId: context.providerId,
        },
        error,
        event: 'rateLimits.failed',
        level: 'warn',
        scope: 'codex.usage',
      });
      // Keep the last good value; a failed refresh should not blank the meter.
    }
    return this.getCachedUsage(context);
  }

  setRateLimitsReader(reader: RateLimitsReader | null): void {
    this.rateLimitsReader = reader;
  }

  setCoreRateLimitsReader(reader: CoreRateLimitsReader | null): void {
    this.coreReader = reader;
  }

  /**
   * Drops a reader that has outlived its connection.
   *
   * Identity-checked rather than unconditional: this store is process-wide and
   * the reader is rebound per connection, so a composition tearing down must
   * not clear a reader some later connection has already installed.
   */
  clearRateLimitsReader(reader: RateLimitsReader): void {
    if (this.rateLimitsReader === reader) {
      this.rateLimitsReader = null;
    }
  }

  reset(): void {
    this.usage = null;
    this.planLimitId = DEFAULT_LIMIT_ID;
    this.rateLimitsReader = null;
    this.coreReader = null;
  }
}

export const codexPlanUsageStore = new CodexPlanUsageStore();

function mergeCodexUsage(current: ProviderPlanUsage | null, update: ProviderPlanUsage): ProviderPlanUsage {
  const changed = update.windows ?? [];
  const known = current?.windows ?? [];
  const merged = known.map((window) => {
    const next = changed.find(candidate => candidate.label === window.label);
    if (!next) return window;
    // A notice may give the new share alone.
    return next.reset === UNKNOWN_PLAN_RESET
      ? { ...next, reset: window.reset, ...(window.resetAt !== undefined ? { resetAt: window.resetAt } : {}) }
      : next;
  });
  const added = changed.filter(window => !known.some(candidate => candidate.label === window.label));
  return { ...update, windows: [...merged, ...added] };
}

function hasSameCodexUsage(current: ProviderPlanUsage | null, next: ProviderPlanUsage): boolean {
  return current?.plan === next.plan
    && JSON.stringify(current.windows) === JSON.stringify(next.windows);
}

function summarizeCodexUsage(usage: ProviderPlanUsage | null): Record<string, unknown> {
  if (!usage) {
    return { usageKind: 'none' };
  }

  return {
    hasSpend: typeof usage.spend === 'string' && usage.spend.trim().length > 0,
    plan: usage.plan,
    usageKind: usage.windows?.length && usage.spend ? 'hybrid' : usage.windows?.length ? 'quota' : 'spend',
    ...(usage.windows?.length ? {
      windowCount: usage.windows.length,
      windows: usage.windows.map(window => ({
        label: window.label,
        pct: window.pct,
        ...(window.pctKnown === false ? { pctKnown: false } : {}),
        reset: window.reset,
        ...(window.resetAt !== undefined ? { resetAt: window.resetAt } : {}),
      })),
    } : {}),
  };
}

function parseCodexRateLimits(payload: unknown): ProviderPlanUsage | null {
  const root = isRecord(payload) ? payload : {};
  const source = root.rateLimits ?? root.limits ?? payload;
  const windows = extractWindowCandidates(source)
    .map(parseWindowCandidate)
    .filter((window): window is ParsedWindow => Boolean(window))
    .map(normalizeParsedWindow);

  if (windows.length === 0) {
    return null;
  }

  return {
    plan: readString(root, ['plan', 'planName', 'tier', 'accountPlan']) ?? DEFAULT_CODEX_PLAN,
    windows,
  };
}

function readLimitId(payload: unknown): string | null {
  const limits = isRecord(payload) ? payload.rateLimits : null;
  return isRecord(limits) ? readString(limits, ['limitId']) : null;
}

function extractWindowCandidates(source: unknown): Array<{ key?: string; value: unknown }> {
  if (Array.isArray(source)) {
    return (source as unknown[]).map(value => ({ value }));
  }

  if (!isRecord(source)) {
    return [];
  }

  if (hasWindowMetric(source)) {
    return [{ value: source }];
  }

  return Object.entries(source)
    .map(([key, value]) => ({ key, value }))
    .filter(candidate => isRecord(candidate.value) && hasWindowMetric(candidate.value));
}

function parseWindowCandidate(candidate: { key?: string; value: unknown }): ParsedWindow | null {
  if (!isRecord(candidate.value)) {
    return null;
  }

  const windowDurationMins = readNumber(candidate.value, ['windowDurationMins', 'windowDurationMinutes', 'durationMins']);
  const label = normalizeWindowLabel(
    readString(candidate.value, ['label', 'window', 'name', 'type'])
      ?? candidate.key
      ?? '',
    windowDurationMins,
  );
  if (!label) {
    return null;
  }

  const pct = readPct(candidate.value);
  const resetValue = readResetValue(candidate.value);
  const reset = formatPlanResetLabel(resetValue) ?? UNKNOWN_PLAN_RESET;
  if (pct === null) {
    return null;
  }

  const resetAt = resolvePlanResetDate(resetValue);

  return { label, pct, reset, ...(resetAt ? { resetAt: resetAt.getTime() } : {}) };
}

function normalizeParsedWindow(window: ParsedWindow): ProviderPlanUsageWindow {
  return {
    label: window.label,
    pct: clampPct(window.pct),
    reset: window.reset,
    ...(window.resetAt !== undefined ? { resetAt: window.resetAt } : {}),
  };
}

function hasWindowMetric(value: Record<string, unknown>): boolean {
  return readNumber(value, ['pct', 'percent', 'usedPercent', 'usagePercent', 'consumedPct']) !== null
    || (
      readNumber(value, ['limit', 'total', 'size', 'quota']) !== null
      && (
        readNumber(value, ['remaining', 'remainingRequests', 'remainingTokens']) !== null
        || readNumber(value, ['used', 'consumed', 'current']) !== null
      )
    );
}

function readPct(record: Record<string, unknown>): number | null {
  const explicitPct = readNumber(record, ['pct', 'percent', 'usedPercent', 'usagePercent', 'consumedPct']);
  if (explicitPct !== null) {
    // Codex counts in whole percent, so 1 is one percent and not all of it.
    return explicitPct;
  }

  const limit = readNumber(record, ['limit', 'total', 'size', 'quota']);
  if (limit === null || limit <= 0) {
    return null;
  }

  const used = readNumber(record, ['used', 'consumed', 'current']);
  if (used !== null) {
    return (used / limit) * 100;
  }

  const remaining = readNumber(record, ['remaining', 'remainingRequests', 'remainingTokens']);
  if (remaining !== null) {
    return (1 - remaining / limit) * 100;
  }

  return null;
}

function readResetValue(record: Record<string, unknown>): unknown {
  return readValue(record, ['reset', 'resets', 'resetAt', 'resetsAt', 'resetTime', 'resetLabel', 'resetAfter']);
}

function normalizeWindowLabel(value: string, windowDurationMins?: number | null): string | null {
  if (typeof windowDurationMins === 'number' && Number.isFinite(windowDurationMins)) {
    if (windowDurationMins === 300) {
      return '5-hr';
    }
    if (windowDurationMins === 10080) {
      return 'Weekly';
    }
    if (windowDurationMins === 1440) {
      return 'Daily';
    }
  }

  const label = value.trim();
  if (!label) {
    return null;
  }
  const normalized = label.toLowerCase().replace(/[_-]+/g, ' ');
  if (/weekly|week/.test(normalized)) {
    return 'Weekly';
  }
  if (/daily|day/.test(normalized)) {
    return 'Daily';
  }
  if (/five\s*hour|5\s*h|5\s*hour/.test(normalized)) {
    return '5-hr';
  }
  return label;
}


function clampPct(pct: number): number {
  if (!Number.isFinite(pct)) {
    return 0;
  }
  return Math.max(0, Math.min(100, Math.round(pct)));
}

function readString(record: Record<string, unknown>, keys: string[]): string | null {
  const value = readValue(record, keys);
  return typeof value === 'string' && value.trim() ? value.trim() : null;
}

function readNumber(record: Record<string, unknown>, keys: string[]): number | null {
  const value = readValue(record, keys);
  if (typeof value === 'number' && Number.isFinite(value)) {
    return value;
  }
  if (typeof value === 'string' && value.trim()) {
    const parsed = Number(value);
    return Number.isFinite(parsed) ? parsed : null;
  }
  return null;
}

function readValue(record: Record<string, unknown>, keys: string[]): unknown {
  for (const key of keys) {
    if (key in record) {
      return record[key];
    }
  }
  return null;
}

