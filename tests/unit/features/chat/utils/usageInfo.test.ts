import { calculateUsagePercentage, carryReportedContextWindow, recalculateUsageForModel } from '@/features/chat/utils/usageInfo';
import { DEFAULT_CODEX_PRIMARY_MODEL } from '@/providers/codex/types/models';

describe('usageInfo', () => {
  describe('calculateUsagePercentage', () => {
    it('rounds to the nearest integer and clamps to 0-100', () => {
      expect(calculateUsagePercentage(13623, 100000)).toBe(14);
      expect(calculateUsagePercentage(500000, 200000)).toBe(100);
      expect(calculateUsagePercentage(500, 0)).toBe(0);
    });
  });

  describe('recalculateUsageForModel', () => {
    it('preserves an authoritative context window for the same model', () => {
      const usage = {
        model: DEFAULT_CODEX_PRIMARY_MODEL,
        inputTokens: 1000,
        cacheCreationInputTokens: 0,
        cacheReadInputTokens: 0,
        contextWindow: 258400,
        contextWindowIsAuthoritative: true,
        contextTokens: 129200,
        percentage: 50,
      };

      expect(recalculateUsageForModel(usage, DEFAULT_CODEX_PRIMARY_MODEL, 200000)).toEqual({
        ...usage,
        model: DEFAULT_CODEX_PRIMARY_MODEL,
        contextWindow: 258400,
        contextWindowIsAuthoritative: true,
        percentage: 50,
      });
    });

    it('falls back to the UI context window when the model changes', () => {
      const usage = {
        model: DEFAULT_CODEX_PRIMARY_MODEL,
        inputTokens: 1000,
        cacheCreationInputTokens: 0,
        cacheReadInputTokens: 0,
        contextWindow: 258400,
        contextWindowIsAuthoritative: true,
        contextTokens: 100000,
        percentage: 39,
      };

      expect(recalculateUsageForModel(usage, 'gpt-5.4-mini', 200000)).toEqual({
        ...usage,
        model: 'gpt-5.4-mini',
        contextWindow: 200000,
        contextWindowIsAuthoritative: false,
        percentage: 50,
      });
    });
  });
});

describe('carryReportedContextWindow', () => {
  const reported = {
    model: 'default', inputTokens: 1, contextTokens: 188_000, contextWindow: 1_000_000,
    contextWindowIsAuthoritative: true, percentage: 19,
  };
  const guessed = { model: 'default', inputTokens: 1, contextTokens: 190_000, contextWindow: 200_000, percentage: 95 };

  it('keeps the window the provider reported for the next turn of that model', () => {
    expect(carryReportedContextWindow(reported, guessed))
      .toMatchObject({ contextWindow: 1_000_000, contextWindowIsAuthoritative: true, percentage: 19 });
  });

  it('lets another model, or a newly reported window, speak for itself', () => {
    expect(carryReportedContextWindow(reported, { ...guessed, model: 'haiku' })).toMatchObject({ contextWindow: 200_000 });
    expect(carryReportedContextWindow(reported, { ...guessed, contextWindowIsAuthoritative: true }))
      .toMatchObject({ contextWindow: 200_000 });
    expect(carryReportedContextWindow(null, guessed)).toBe(guessed);
  });
});
