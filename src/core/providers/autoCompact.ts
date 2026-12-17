import { isRecord } from '../../utils/records';

/**
 * The providers whose CLI compacts a conversation by itself and takes the size it does
 * so at. Others are left out rather than shown a setting that would do nothing.
 */
export const AUTO_COMPACT_PROVIDER_IDS: readonly string[] = ['claude', 'codex'];

/** Claude Code accepts a window only between these; Codex takes any size above the floor. */
const CLAUDE_WINDOW = { min: 100_000, max: 1_000_000 } as const;

/** The size a person chose for a provider, or `undefined` to leave the CLI's own default. */
export function getAutoCompactTokens(
  settings: Record<string, unknown>,
  providerId: string,
): number | undefined {
  if (!AUTO_COMPACT_PROVIDER_IDS.includes(providerId)) return undefined;
  const chosen = isRecord(settings.autoCompactTokens) ? settings.autoCompactTokens[providerId] : undefined;
  if (typeof chosen !== 'number' || !Number.isFinite(chosen) || chosen <= 0) return undefined;
  const tokens = Math.round(chosen);
  return providerId === 'claude'
    ? Math.min(CLAUDE_WINDOW.max, Math.max(CLAUDE_WINDOW.min, tokens))
    : tokens;
}
