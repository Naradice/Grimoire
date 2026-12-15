import type { ProviderUsageSnapshot, ProviderUsageWindow } from '../providers/ProviderModule';

/** Model families a window can be limited to, as its label names them. */
const FAMILY_WINDOWS = ['opus', 'sonnet'];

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
