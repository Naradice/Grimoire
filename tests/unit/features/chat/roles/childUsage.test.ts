import '@/providers';

import { describeProviderUsage, readEnabledPlans } from '@/features/chat/roles/childUsage';

const window = (observedAt: number) => ({
  window: '5h', remaining: 40, floor: 30, resetsAt: null, observedAt,
});

function setup(core: unknown, onCore = ['claude', 'codex']) {
  const refresh = jest.fn(async () => ({
    plan: 'P', windows: [{ label: '5-hr', pct: 25, reset: '3:20p' }], updatedAt: 1,
  }));
  const plugin = {
    settings: {
      settingsProvider: 'claude',
      providerConfigs: { claude: { enabled: true }, codex: { enabled: true } },
    },
    getApplicationRuntimeOrNull: () => ({
      runsOnCore: (id: string) => onCore.includes(id),
      corePlanUsage: async () => core,
      workspaceFor: async () => ({ usage: { refresh } }),
    }),
  };
  return { plugin: plugin as never, refresh };
}

describe('the plans shown to a thread choosing where to start another', () => {
  it('shows what Core read, and asks the plugin only about what Core does not know', async () => {
    const { plugin, refresh } = setup({ mode: 'display', plans: { codex: { windows: [window(5)] } } });

    const plans = await readEnabledPlans(plugin);

    expect(plans.get('codex')).toMatch(/^5h 40% left \(floor 30%/);
    expect(plans.get('claude')).toMatch(/^5-hr 75% left \(no floor/);
    expect(refresh).toHaveBeenCalledTimes(1);
  });

  it('says a floor that could not be read', async () => {
    const { plugin } = setup({
      mode: 'display', plans: { codex: { windows: [window(5)] } }, settingsProblem: 'usage.json: bad',
    });

    expect((await readEnabledPlans(plugin)).get('codex')).toContain('floors may be missing (usage.json: bad)');
  });

  it('says unknown, and stops nothing, where Core is older or cannot be asked', async () => {
    for (const core of [{ mode: undefined, plans: undefined }, null]) {
      const plans = await readEnabledPlans(setup(core).plugin);
      expect(plans.get('codex')).toMatch(/^left unknown \(Grimoire Core/);
    }
  });

  it('is as it was where Core has it turned off', async () => {
    const plans = await readEnabledPlans(setup({ mode: 'off' }).plugin);

    expect(plans.get('codex')).toBe('5-hr 25% used, resets 3:20p');
  });

  it('leaves the words of a refusal as they were', async () => {
    await expect(describeProviderUsage(setup({ mode: 'display', plans: {} }).plugin))
      .resolves.toContain('codex: 5-hr 25% used, resets 3:20p');
  });
});
