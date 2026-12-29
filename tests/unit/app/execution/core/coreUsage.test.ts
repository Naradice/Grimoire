import { CoreChatExecution } from '@/app/execution/core/CoreChatExecution';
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

  it('names the plans Core read by the ids of the plugin', async () => {
    const plan = { windows: [] };
    const answers = [{ mode: 'display', plans: { 'acp-agy': plan, codex: plan, other: plan } }, { providers: {} }];
    const core = Object.assign(Object.create(CoreChatExecution.prototype) as object, {
      options: {
        connection: async () => ({ baseUrl: 'http://127.0.0.1:1', token: 't' }),
        client: () => ({ getPlanUsage: async () => answers.shift() }),
      },
    }) as unknown as CoreChatExecution;

    await expect(core.planUsage()).resolves.toEqual({ mode: 'display', plans: { antigravity: plan, codex: plan } });
    await expect(core.planUsage()).resolves.not.toHaveProperty('plans');
  });

  it('keeps a Claude window that gives no reset time', async () => {
    const store = new ClaudePlanUsageStore();
    store.setCoreRateLimitsReader(async () => [
      { rateLimitType: 'five_hour', status: 'rejected' },
      { unifiedWindows: { seven_day: { utilization: 0.2 } } },
    ]);

    expect((await store.refreshUsage(context))?.windows).toEqual([
      { label: '5-hr', pct: 100, reset: 'unknown' }, { label: 'Weekly', pct: 20, reset: 'unknown' },
    ]);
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
