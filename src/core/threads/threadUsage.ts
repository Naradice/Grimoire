import type { ProviderUsageSnapshot, ProviderUsageWindow } from '../providers/ProviderModule';

/** Model families a window can be limited to, as its label names them. */
const FAMILY_WINDOWS = ['opus', 'sonnet'];

/** Groups of models that share a plan's windows: how a window's label and a model's id name them. */
const MODEL_GROUPS = [
  { label: /^gemini\b/, model: /gemini/ },
  { label: /^claude\/gpt\b/, model: /claude|gpt/ },
];

/** Whether the window belongs to a group the model is known not to be in. */
function isOfAnotherGroup(label: string, model: string): boolean {
  const own = MODEL_GROUPS.find(group => group.model.test(model));
  const window = MODEL_GROUPS.find(group => group.label.test(label));
  return own !== undefined && window !== undefined && own !== window;
}

/** A window that still says something: its share is known and it has not reset. */
function isCurrent(window: ProviderUsageWindow, now: number): boolean {
  return window.pctKnown !== false && (window.resetAt === undefined || window.resetAt > now);
}

/**
 * The window that keeps a thread from starting on this model, or null where there
 * is room. Usage nobody has reported counts as room: refusing on silence would
 * keep a provider from ever being run, and so from ever reporting.
 */
export function findExhaustedWindow(
  usage: ProviderUsageSnapshot | null,
  maxUsage: number,
  model: string,
  now: number,
): ProviderUsageWindow | null {
  const id = model.toLowerCase();
  return usage?.windows?.find((window) => {
    const label = window.label.toLowerCase();
    // Overage is what is paid beyond the plan, not the plan.
    if (label === 'overage' || !isCurrent(window, now) || window.pct < maxUsage) return false;
    if (isOfAnotherGroup(label, id)) return false;
    const family = FAMILY_WINDOWS.find(name => label.includes(name));
    return !family || id.includes(family);
  }) ?? null;
}

export function describeUsageWindow(window: ProviderUsageWindow): string {
  return `${window.label} ${window.pct}% used, resets ${window.reset}`;
}

export function describeUsage(usage: ProviderUsageSnapshot | null, now: number): string {
  const known = usage?.windows?.filter(window => isCurrent(window, now)) ?? [];
  return known.map(describeUsageWindow).join('; ') || 'unknown';
}

/** A plan as Grimoire Core read it. Times are epoch milliseconds. */
export interface CorePlanUsage {
  readonly windows: readonly {
    /** The models that share the window, where the plan has several such groups. */
    readonly group?: string;
    readonly window: string;
    /** Percent left; null where the provider did not say. */
    readonly remaining: number | null;
    /** Percent the person wants left, at or below which the window is below its floor. */
    readonly floor: number | null;
    readonly resetsAt: number | null;
    readonly observedAt: number;
  }[];
  /** Why the last read failed; the windows are then of an earlier one. */
  readonly failure?: string;
}

const LEFT_UNKNOWN = 'left unknown';

function stamp(ms: number): string {
  const date = new Date(ms);
  const two = (value: number) => String(value).padStart(2, '0');
  return `${date.getFullYear()}-${two(date.getMonth() + 1)}-${two(date.getDate())} ${two(date.getHours())}:${two(date.getMinutes())}`;
}

function describeLeft(window: {
  readonly name: string;
  readonly left: number | null;
  readonly floor: number | null;
  readonly resetAt?: number | null;
  readonly reset?: string;
  readonly readAt?: number;
}, now: number): string {
  const passed = typeof window.resetAt === 'number' && window.resetAt <= now;
  // What was left before a reset says nothing about after it.
  const below = window.left !== null && !passed && window.floor !== null && window.left <= window.floor;
  const left = window.left === null || passed ? LEFT_UNKNOWN : `${window.left}% left${below ? ' (BELOW FLOOR)' : ''}`;
  const label = window.reset && window.reset !== 'unknown' ? window.reset : null;
  const reset = typeof window.resetAt === 'number'
    ? passed ? `reset ${stamp(window.resetAt)} has passed` : `resets ${stamp(window.resetAt)}`
    : label ? `resets ${label}` : 'reset time unknown';
  const floor = window.floor === null ? 'no floor' : `floor ${window.floor}%`;
  const read = window.readAt === undefined ? 'read at an unknown time' : `as of ${stamp(window.readAt)}`;
  return `${window.name} ${left} (${floor}, ${reset}, ${read})`;
}

/** What is left of a plan Core read, for the thread choosing where to start another. */
export function describeCorePlan(plan: CorePlanUsage, now: number): string {
  const windows = plan.windows.map(window => describeLeft({
    name: window.group ? `${window.group} ${window.window}` : window.window,
    left: window.remaining,
    floor: window.floor,
    resetAt: window.resetsAt,
    readAt: window.observedAt,
  }, now)).join('; ') || LEFT_UNKNOWN;
  return plan.failure ? `${windows}; last read failed: ${plan.failure}` : windows;
}

/** The same of a plan only the plugin knows, for which no floor can be set. */
export function describeUsageLeft(usage: ProviderUsageSnapshot | null, now: number): string {
  return usage?.windows?.map(window => describeLeft({
    name: window.label,
    left: window.pctKnown === false ? null : Math.max(0, 100 - window.pct),
    floor: null,
    resetAt: window.resetAt,
    reset: window.reset,
    readAt: usage.updatedAt,
  }, now)).join('; ') || LEFT_UNKNOWN;
}
