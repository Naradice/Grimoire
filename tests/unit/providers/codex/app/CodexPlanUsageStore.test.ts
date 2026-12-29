import { CodexPlanUsageStore } from '@/providers/codex/app/CodexPlanUsageStore';

describe('CodexPlanUsageStore', () => {
  const later = Math.floor(Date.now() / 1000) + 3600;
  const windowsOf = (store: CodexPlanUsageStore) =>
    store.getCachedUsage({ plugin: {} as any, providerId: 'codex', settings: {} })?.windows?.map(({ label, pct }) => [label, pct]);

  it('reads one percent as one percent', () => {
    const store = new CodexPlanUsageStore();
    store.updateFromRateLimits({
      rateLimits: { primary: { usedPercent: 1, windowDurationMins: 300, resetsAt: later } },
    });

    expect(windowsOf(store)).toEqual([['5-hr', 1]]);
  });

  it('keeps a window that gives no reset time', () => {
    const store = new CodexPlanUsageStore();
    store.updateFromRateLimits({
      rateLimits: { primary: { usedPercent: 100, windowDurationMins: 300, resetsAt: null } },
    });

    expect(store.getCachedUsage({ plugin: {} as any, providerId: 'codex', settings: {} })?.windows)
      .toEqual([{ label: '5-hr', pct: 100, reset: 'unknown' }]);
  });

  it('keeps the windows a partial update leaves out, and drops those a full answer lacks', () => {
    const store = new CodexPlanUsageStore();
    const five = (usedPercent: number) => ({ usedPercent, windowDurationMins: 300, resetsAt: later });
    const weekly = { usedPercent: 92, windowDurationMins: 10080, resetsAt: later };
    store.updateFromRateLimits({ rateLimits: { primary: five(10), secondary: weekly } });

    store.updateFromRateLimits({ rateLimits: { primary: five(12), secondary: null } }, { partial: true });
    expect(windowsOf(store)).toEqual([['5-hr', 12], ['Weekly', 92]]);

    store.updateFromRateLimits({ rateLimits: { primary: five(13) } });
    expect(windowsOf(store)).toEqual([['5-hr', 13]]);
  });

  it("does not take another limit's notice for the plan's own windows", () => {
    const store = new CodexPlanUsageStore();
    const limit = (limitId: string | null, usedPercent: number) =>
      ({ rateLimits: { limitId, primary: { usedPercent, windowDurationMins: 300, resetsAt: later } } });

    // Also before a full answer has named the plan's limit.
    expect(store.updateFromRateLimits(limit('codex_other', 100), { partial: true })).toBe(false);
    expect(windowsOf(store)).toBeUndefined();

    store.updateFromRateLimits(limit('codex', 10));
    expect(store.updateFromRateLimits(limit('codex_other', 100), { partial: true })).toBe(false);
    expect(windowsOf(store)).toEqual([['5-hr', 10]]);

    store.updateFromRateLimits(limit('codex', 12), { partial: true });
    expect(windowsOf(store)).toEqual([['5-hr', 12]]);
    store.updateFromRateLimits(limit(null, 13), { partial: true });
    expect(windowsOf(store)).toEqual([['5-hr', 13]]);

    // The full answer says which limit is the plan's.
    store.updateFromRateLimits(limit('premium', 20));
    store.updateFromRateLimits(limit('codex', 90), { partial: true });
    store.updateFromRateLimits(limit('premium', 21), { partial: true });
    expect(windowsOf(store)).toEqual([['5-hr', 21]]);
  });

  it("shows nothing where Core knows only another limit's windows", () => {
    const store = new CodexPlanUsageStore();
    store.updateFromRateLimits({
      rateLimits: {},
      rateLimitsByLimitId: { extra: { limitId: 'extra', primary: { usedPercent: 100, windowDurationMins: 300, resetsAt: later } } },
    });

    expect(windowsOf(store)).toBeUndefined();
  });

  it('returns no usage until account rate-limit windows arrive', () => {
    const store = new CodexPlanUsageStore();

    expect(store.getCachedUsage({
      plugin: {} as any,
      providerId: 'codex',
      settings: {},
    })).toBeNull();
  });

  it('maps account rate-limit windows into provider plan usage', () => {
    const store = new CodexPlanUsageStore();

    const changed = store.updateFromRateLimits({
      plan: 'ChatGPT Pro',
      rateLimits: {
        fiveHour: {
          label: '5-hour',
          remaining: 76,
          limit: 100,
          reset: '4:05p',
        },
        weekly: {
          remaining: 12,
          limit: 100,
          reset: 'Mon',
        },
      },
    });

    expect(changed).toBe(true);
    expect(store.getCachedUsage({
      plugin: {} as any,
      providerId: 'codex',
      settings: {},
    })).toEqual({
      plan: 'ChatGPT Pro',
      updatedAt: expect.any(Number),
      windows: [
        { label: '5-hr', pct: 24, reset: '4:05p' },
        { label: 'Weekly', pct: 88, reset: 'Mon' },
      ],
    });
  });

  it('maps Codex app-server account/rateLimits/read payload into plan usage', () => {
    const store = new CodexPlanUsageStore();

    const changed = store.updateFromRateLimits({
      rateLimits: {
        limitId: 'codex',
        primary: {
          usedPercent: 5,
          windowDurationMins: 300,
          resetsAt: 1780791597,
        },
        secondary: {
          usedPercent: 61,
          windowDurationMins: 10080,
          resetsAt: 1781195795,
        },
        planType: 'prolite',
      },
    });

    expect(changed).toBe(true);
    expect(store.getCachedUsage({
      plugin: {} as any,
      providerId: 'codex',
      settings: {},
    })).toEqual({
      plan: 'ChatGPT Pro',
      updatedAt: expect.any(Number),
      windows: [
        { label: '5-hr', pct: 5, reset: expect.any(String), resetAt: expect.any(Number) },
        { label: 'Weekly', pct: 61, reset: expect.any(String), resetAt: expect.any(Number) },
      ],
    });
  });

  it('records when the rate-limit snapshot was last refreshed', () => {
    jest.useFakeTimers().setSystemTime(new Date(2026, 6, 11, 19, 55).getTime());
    try {
      const store = new CodexPlanUsageStore();

      store.updateFromRateLimits({
        rateLimits: {
          primary: { usedPercent: 5, windowDurationMins: 300, resetsAt: '12:55 AM' },
        },
      });

      expect(store.getCachedUsage({
        plugin: {} as any,
        providerId: 'codex',
        settings: {},
      })).toMatchObject({
        updatedAt: new Date(2026, 6, 11, 19, 55).getTime(),
      });
    } finally {
      jest.useRealTimers();
    }
  });

  it('formats numeric reset timestamps with the user local time format for same-day windows', () => {
    jest.useFakeTimers().setSystemTime(new Date(2026, 5, 7, 13, 9).getTime());
    try {
      const store = new CodexPlanUsageStore();
      const localResetDate = new Date(2026, 5, 7, 17, 0);
      const localResetAt = Math.floor(localResetDate.getTime() / 1000);
      const expectedReset = new Intl.DateTimeFormat(undefined, {
        hour: 'numeric',
        minute: '2-digit',
      }).format(localResetDate);

      store.updateFromRateLimits({
        rateLimits: {
          primary: {
            usedPercent: 9,
            windowDurationMins: 300,
            resetsAt: localResetAt,
          },
        },
      });

      expect(store.getCachedUsage({
        plugin: {} as any,
        providerId: 'codex',
        settings: {},
      })).toEqual({
        plan: 'ChatGPT Pro',
        updatedAt: expect.any(Number),
        windows: [
          { label: '5-hr', pct: 9, reset: expectedReset, resetAt: localResetAt * 1000 },
        ],
      });
    } finally {
      jest.useRealTimers();
    }
  });

  it('refreshes usage through a registered rate-limit reader', async () => {
    const store = new CodexPlanUsageStore();
    store.setRateLimitsReader(jest.fn().mockResolvedValue({
      rateLimits: {
        primary: { usedPercent: 8, windowDurationMins: 300, resetsAt: '4:05p' },
      },
    }));

    await expect(store.refreshUsage({
      plugin: {} as any,
      providerId: 'codex',
      settings: {},
    })).resolves.toEqual({
      plan: 'ChatGPT Pro',
      updatedAt: expect.any(Number),
      windows: [
        { label: '5-hr', pct: 8, reset: '4:05p' },
      ],
    });
  });

  it('keeps the cached value when a rate-limit payload is empty', () => {
    const store = new CodexPlanUsageStore();

    store.updateFromRateLimits({
      planName: 'ChatGPT Pro',
      rateLimits: [
        { window: '5h', pct: 31, resetAt: '3:20p' },
      ],
    });

    const changed = store.updateFromRateLimits({ rateLimits: {} });

    expect(changed).toBe(false);
    expect(store.getCachedUsage({
      plugin: {} as any,
      providerId: 'codex',
      settings: {},
    })).toEqual({
      plan: 'ChatGPT Pro',
      updatedAt: expect.any(Number),
      windows: [
        { label: '5-hr', pct: 31, reset: '3:20p' },
      ],
    });
  });
});
