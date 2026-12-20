import '@/providers';

import { providerCatalog } from '@/core/providers/ProviderCatalog';
import { delegateModelChoices, describeChildModels, resolveChildModel } from '@/features/chat/roles/resolveChildModel';
import { getBlankTabModelOptions, resolveBlankTabModel } from '@/features/chat/tabs/tabSettings';

function setup(workspace: Record<string, unknown> = {}, onCore = true) {
  const settings = {
    settingsProvider: 'claude',
    model: 'sonnet',
    effortLevel: 'high',
    thinkingBudget: 'off',
    serviceTier: 'default',
    permissionMode: 'normal',
    providerConfigs: { claude: { enabled: true }, codex: { enabled: true } },
    contextEngine: { projectWorkspaces: [{ id: 'project-1', ...workspace }] },
  };
  const getApplicationRuntimeOrNull = () => ({ runsOnCore: () => onCore });
  return { plugin: { settings, getApplicationRuntimeOrNull } as never, settings };
}

function modelsOf(settings: Record<string, unknown>, providerId: string): string[] {
  return getBlankTabModelOptions(settings)
    .filter(option => option.providerId === providerId)
    .map(option => option.value);
}

const ask = (overrides: Record<string, unknown> = {}) => ({
  parentProviderId: 'claude' as const,
  projectId: null as string | null,
  ...overrides,
});

describe('choosing the provider and model of a child thread', () => {
  it('uses the saved model of a provider asked for by id', () => {
    const { plugin, settings } = setup();
    expect(providerCatalog().isEnabled(settings, 'codex')).toBe(true);

    const choice = resolveChildModel(plugin, ask({ provider: 'Codex' }));

    expect(choice).toMatchObject({
      ok: true, providerId: 'codex', draftModel: resolveBlankTabModel(plugin, 'codex'),
    });
  });

  it('takes a model of the parent provider without changing the saved settings', () => {
    const { plugin, settings } = setup();
    const before = JSON.stringify(settings);
    const model = modelsOf(settings, 'claude').find(value => value !== 'sonnet') as string;

    const choice = resolveChildModel(plugin, ask({ model }));

    expect(choice).toMatchObject({
      ok: true, providerId: 'claude', draftModel: model, draftSettings: { model },
    });
    expect(JSON.stringify(settings)).toBe(before);
  });

  it('lists the enabled providers when the one asked for is not among them', () => {
    const choice = resolveChildModel(setup().plugin, ask({ provider: 'nope' }));

    expect(choice).toMatchObject({ ok: false, message: expect.stringMatching(/Enabled providers: (claude, codex|codex, claude)/) });
  });

  it('lists the provider models when the model is not one of them', () => {
    const { plugin, settings } = setup();
    const codexModel = modelsOf(settings, 'codex')[0];

    const choice = resolveChildModel(plugin, ask({ model: codexModel }));

    expect(choice).toMatchObject({ ok: false, message: expect.stringContaining('sonnet') });
  });

  it('takes the id an alias stands for, and opens the thread on that alias', () => {
    const { plugin, settings } = setup();
    const discovered = (id: string) => ({
      id, displayName: id, resolvedModel: 'claude-opus-9', source: 'sdk',
    });
    Object.assign(settings.providerConfigs.claude, {
      discoveredModels: [discovered('default'), discovered('opus')],
    });

    expect(resolveChildModel(plugin, ask({ model: 'claude-opus-9' })))
      .toMatchObject({ ok: true, draftModel: 'opus' });
    expect(resolveChildModel(plugin, ask({ model: 'claude-opus-1' })))
      .toMatchObject({ ok: false, message: expect.stringContaining('opus (claude-opus-9)') });
  });

  it('pins a reasoning level of the model without saving it', () => {
    const { plugin, settings } = setup();
    const before = JSON.stringify(settings);

    const choice = resolveChildModel(plugin, ask({ model: 'opus', reasoning: 'low' }));

    expect(choice).toMatchObject({ ok: true, reasoning: 'low', draftSettings: { effortLevel: 'low' } });
    expect(JSON.stringify(settings)).toBe(before);
  });

  it('lists the levels when the model has no such one', () => {
    expect(resolveChildModel(setup().plugin, ask({ model: 'opus', reasoning: 'huge' })))
      .toMatchObject({ ok: false, message: expect.stringContaining('low') });
  });

  it('refuses a reasoning level that would not reach the CLI', () => {
    expect(resolveChildModel(setup({}, false).plugin, ask({ reasoning: 'low' })))
      .toMatchObject({ ok: false, message: expect.stringContaining('Core') });
  });

  it('refuses a choice the project setting would override', () => {
    const pinned = setup({ providerId: 'claude' });

    expect(resolveChildModel(pinned.plugin, ask({ provider: 'codex', projectId: 'project-1' })))
      .toMatchObject({ ok: false, message: expect.stringContaining('project') });
    expect(resolveChildModel(setup({ model: 'sonnet' }).plugin, ask({ model: 'opus', projectId: 'project-1' })))
      .toMatchObject({ ok: false, message: expect.stringContaining('project') });
  });
});

describe('listing what a child thread may run on', () => {
  const parent = { providerId: 'claude' as const, projectId: null };

  it('lists every enabled provider with its models and, on Core, their levels', () => {
    const { plugin, settings } = setup();
    const before = JSON.stringify(settings);

    const text = describeChildModels(plugin, parent);

    expect(text).toContain('provider "claude" (');
    expect(text).toContain('provider "codex" (');
    for (const model of [...modelsOf(settings, 'claude'), ...modelsOf(settings, 'codex')]) {
      expect(text).toContain(`- ${model}`);
    }
    expect(text).toContain('[default]');
    expect(text).toMatch(/- opus.*reasoning: .*low/);
    expect(JSON.stringify(settings)).toBe(before);
  });

  it('leaves the levels out where they would not reach the CLI', () => {
    expect(describeChildModels(setup({}, false).plugin, parent)).not.toContain('reasoning:');
  });

  it('says what the project of the thread fixes', () => {
    const { plugin } = setup({ model: 'sonnet' });

    expect(describeChildModels(plugin, { ...parent, projectId: 'project-1' }))
      .toContain('project fixes the model "sonnet"');
  });
});

describe('the choices published for a delegated task', () => {
  const of = (plugin: never, providerId: string, projectId: string | null = null) =>
    delegateModelChoices(plugin, projectId).find(one => one.providerId === providerId);

  it('offers every enabled provider with what `start_thread` would accept, saving nothing', () => {
    const { plugin, settings } = setup();
    const before = JSON.stringify(settings);

    for (const providerId of ['claude', 'codex']) {
      const models = of(plugin, providerId)!.models;
      expect(models.map(model => model.id)).toEqual(modelsOf(settings, providerId));
      expect(models.filter(model => model.usual).map(model => model.id))
        .toEqual([resolveBlankTabModel(plugin, providerId as 'claude')]);
    }
    expect(of(plugin, 'claude')!.models.find(model => model.id === 'opus')!.reasoning).toContain('low');
    expect(JSON.stringify(settings)).toBe(before);
  });

  it('offers no level where one would not reach the CLI', () => {
    const models = of(setup({}, false).plugin, 'claude')!.models;

    expect(models.flatMap(model => model.reasoning)).toEqual([]);
  });

  it('offers only what the project of the thread fixes', () => {
    const byProvider = setup({ providerId: 'codex' }).plugin;
    expect(delegateModelChoices(byProvider, 'project-1').map(one => one.providerId)).toEqual(['codex']);

    const byModel = setup({ model: 'opus' }).plugin;
    expect(of(byModel, 'claude', 'project-1')!.models.map(model => model.id)).toEqual(['opus']);
    expect(of(byModel, 'codex', 'project-1')!.models).toEqual([]);
  });
});
