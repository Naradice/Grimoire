import { ClaudePlanUsageStore } from '@/providers/claude/app/ClaudePlanUsageStore';
import { CodexPlanUsageStore } from '@/providers/codex/app/CodexPlanUsageStore';

const context = { plugin: {}, providerId: 'claude', settings: {} } as never;
const later = Math.floor(Date.now() / 1000) + 3600;

describe('plan usage told by Grimoire Core', () => {
  it('fills the Claude windows from what Claude reported to Core', async () => {
    const store = new ClaudePlanUsageStore();
    store.setCoreRateLimitsReader(async () => [
      { rateLimitType: 'five_hour', utilization: 0.5, resetsAt: later },
      { rateLimitType: 'five_hour', utilization: 0.9, resetsAt: later },
    ]);

    const usage = await store.refreshUsage(context);

    expect(usage?.windows).toMatchObject([{ label: '5-hr', pct: 90 }]);
  });

  it('keeps what it had when Core cannot be asked', async () => {
    const store = new ClaudePlanUsageStore();
    store.setCoreRateLimitsReader(async () => { throw new Error('404'); });

    await expect(store.refreshUsage(context)).resolves.toBeNull();
  });

  it('prefers Core over a local Codex daemon', async () => {
    const store = new CodexPlanUsageStore();
    const local = jest.fn(async () => null);
    store.setRateLimitsReader(local);
    store.setCoreRateLimitsReader(async () => [
      { rateLimits: { primary: { usedPercent: 40, windowDurationMins: 300, resetsAt: later } } },
    ]);

    const usage = await store.refreshUsage(context);

    expect(usage?.windows).toMatchObject([{ label: '5-hr', pct: 40 }]);
    expect(local).not.toHaveBeenCalled();
  });
});
