import { readProviderUsage } from '@/features/chat/roles/childUsage';
import { resolveChildModel } from '@/features/chat/roles/resolveChildModel';
import { resetSpawnBudget, spawnChildThread } from '@/features/chat/roles/spawnChildThread';
import { startCoreChildTurn } from '@/features/chat/roles/startCoreChild';

jest.mock('@/features/chat/roles/startCoreChild', () => ({ startCoreChildTurn: jest.fn() }));
jest.mock('@/features/chat/roles/resolveChildModel', () => ({ resolveChildModel: jest.fn() }));
jest.mock('@/features/chat/tabs/tabSettings', () => ({ resolveBlankTabModel: () => 'sonnet' }));
jest.mock('@/features/chat/roles/childUsage', () => ({
  readProviderUsage: jest.fn(),
  describeProviderUsage: jest.fn(async () => 'codex: Weekly 10% used'),
}));

const PM_NOTE = '---\nspawn:\n  - role: Roles/Developer.md\n    max: 1\n---\n# PM';

let pmNote = PM_NOTE;

beforeEach(() => {
  pmNote = PM_NOTE;
  resetSpawnBudget('conv-parent');
  jest.mocked(resolveChildModel).mockReset();
});

function setup(options: { files?: string[]; childStreaming?: boolean } = {}) {
  const files = new Set(options.files ?? ['Roles/PM.md', 'Roles/Developer.md']);
  const sendMessage = jest.fn(async () => undefined);
  const child = {
    id: 'tab-child',
    state: { currentConversationId: 'conv-child' as string | null, isStreaming: false },
    conversationId: null,
    controllers: { inputController: { sendMessage } },
  };
  const parent = {
    id: 'tab-parent',
    providerId: 'claude',
    projectId: 'project-1',
    conversationId: 'conv-parent',
    role: { notePath: 'Roles/PM.md' },
    state: { currentConversationId: 'conv-parent', isStreaming: true },
  };
  const working = {
    id: 'tab-working',
    role: { notePath: 'Roles/Developer.md', parent: { conversationId: 'conv-parent' } },
    state: { isStreaming: options.childStreaming === true },
  };
  const createTab = jest.fn(async () => child);
  const manager = { getAllTabs: () => [parent, working], createTab };
  const plugin = {
    settings: {
      contextEngine: {
        activeProjectWorkspaceId: null,
        projectWorkspaces: [{ id: 'project-fin', workingFolder: 'Development/finance' }],
      },
    },
    app: {
      vault: {
        getFileByPath: (path: string) => (files.has(path) ? { path } : null),
        cachedRead: async (file: { path: string }) => (file.path === 'Roles/PM.md' ? pmNote : '# Dev'),
      },
    },
    getAllViews: () => [{ getTabManager: () => manager }],
    getApplicationRuntimeOrNull: jest.fn((): unknown => null),
  };
  return { plugin, parent, createTab, sendMessage };
}

describe('starting a thread below another', () => {
  it('opens a background tab with the role and the parent, and sends the first message', async () => {
    const { plugin, parent, createTab, sendMessage } = setup();

    const outcome = await spawnChildThread(plugin as never, parent as never, {
      role: 'Roles/Developer', message: ' Build it ', title: 'T-001',
    });

    expect(outcome).toEqual({ ok: true, threadId: 'conv-child', title: 'T-001' });
    expect(createTab).toHaveBeenCalledWith(null, undefined, expect.objectContaining({
      activate: false,
      bypassTabLimit: true,
      projectId: 'project-1',
      titleOverride: 'T-001',
      role: { notePath: 'Roles/Developer.md', parent: { conversationId: 'conv-parent' } },
    }));
    // Marked as an agent's, so that nothing meant for a person is said of it.
    expect(sendMessage).toHaveBeenCalledWith({ content: 'Build it', fromAgent: true });
  });

  it('keeps the parent provider and leaves the model alone when neither is asked for', async () => {
    const { plugin, parent, createTab } = setup();

    await spawnChildThread(plugin as never, parent as never, { role: 'Roles/Developer', message: 'Go' });

    expect(resolveChildModel).not.toHaveBeenCalled();
    expect(createTab).toHaveBeenCalledWith(null, undefined, expect.objectContaining({ providerId: 'claude' }));
    const [, , options] = createTab.mock.calls[0] as unknown as [null, undefined, Record<string, unknown>];
    expect(options).not.toHaveProperty('draftModel');
    expect(options).not.toHaveProperty('draftSettings');
  });

  it('opens the thread on the provider and model asked for without saving them', async () => {
    jest.mocked(resolveChildModel).mockReturnValue({
      ok: true, providerId: 'codex', draftModel: 'gpt-x', draftSettings: { model: 'gpt-x' },
    });
    const { plugin, parent, createTab } = setup();

    await spawnChildThread(plugin as never, parent as never, {
      role: 'Roles/Developer', message: 'Go', provider: 'codex', model: 'gpt-x',
    });

    expect(createTab).toHaveBeenCalledWith(null, undefined, expect.objectContaining({
      providerId: 'codex',
      draftModel: 'gpt-x',
      draftSettings: { model: 'gpt-x' },
      keepSavedSettings: true,
    }));
  });

  it('starts nothing when the provider or model cannot be used', async () => {
    jest.mocked(resolveChildModel).mockReturnValue({ ok: false, message: 'No such model.' });
    const { plugin, parent, createTab } = setup();

    const outcome = await spawnChildThread(plugin as never, parent as never, {
      role: 'Roles/Developer', message: 'Go', model: 'nope',
    });

    expect(outcome).toEqual({ ok: false, reason: 'unavailable', message: 'No such model.' });
    expect(createTab).not.toHaveBeenCalled();
  });

  it('starts the thread in the project of the folder it is given', async () => {
    const { plugin, parent, createTab } = setup();

    const outcome = await spawnChildThread(plugin as never, parent as never, {
      role: 'Roles/Developer.md', message: 'Go', folder: 'Development\\finance',
    });

    expect(outcome).toMatchObject({ ok: true });
    expect(createTab).toHaveBeenCalledWith(null, undefined, expect.objectContaining({
      projectId: 'project-fin',
    }));
  });

  it('refuses a folder that has no project tab, naming those that do', async () => {
    const { plugin, parent, createTab } = setup();

    const outcome = await spawnChildThread(plugin as never, parent as never, {
      role: 'Roles/Developer.md', message: 'Go', folder: 'Development/other',
    });

    expect(outcome).toMatchObject({ ok: false, reason: 'unavailable' });
    expect(outcome.ok === false && outcome.message).toContain('Development/finance');
    expect(createTab).not.toHaveBeenCalled();
  });

  it('refuses once the thread has started its budget, until a person writes to it', async () => {
    pmNote = '---\nspawn:\n  - role: Roles/Developer.md\n    max: 5\nspawn_budget: 2\n---\n# PM';
    const { plugin, parent, createTab } = setup();
    const start = () => spawnChildThread(plugin as never, parent as never, {
      role: 'Roles/Developer.md', message: 'Go',
    });

    await start();
    await start();
    expect(await start()).toMatchObject({ ok: false, reason: 'budget' });
    expect(createTab).toHaveBeenCalledTimes(2);

    resetSpawnBudget('conv-parent');
    expect(await start()).toMatchObject({ ok: true });
  });

  it('refuses at the role\'s limit without opening anything', async () => {
    const { plugin, parent, createTab } = setup({ childStreaming: true });

    const outcome = await spawnChildThread(plugin as never, parent as never, {
      role: 'Roles/Developer.md', message: 'Build it',
    });

    expect(outcome).toMatchObject({ ok: false, reason: 'limit' });
    expect(createTab).not.toHaveBeenCalled();
  });

  it('counts a start that has not begun streaming yet', async () => {
    const { plugin, parent } = setup();

    const [first, second] = await Promise.all([
      spawnChildThread(plugin as never, parent as never, { role: 'Roles/Developer.md', message: 'A' }),
      spawnChildThread(plugin as never, parent as never, { role: 'Roles/Developer.md', message: 'B' }),
    ]);

    expect([first.ok, second.ok].sort()).toEqual([false, true]);
  });

  it('refuses a role the parent\'s note does not list, and a role note that is missing', async () => {
    const { plugin, parent } = setup({ files: ['Roles/PM.md', 'Roles/QA.md'] });

    await expect(spawnChildThread(plugin as never, parent as never, { role: 'Roles/QA.md', message: 'x' }))
      .resolves.toMatchObject({ ok: false, reason: 'not-allowed' });
    await expect(spawnChildThread(plugin as never, parent as never, { role: 'Roles/Developer.md', message: 'x' }))
      .resolves.toMatchObject({ ok: false, reason: 'role-missing' });
  });

  it('is not available to a thread with no role', async () => {
    const { plugin, parent } = setup();
    delete (parent as { role?: unknown }).role;

    await expect(spawnChildThread(plugin as never, parent as never, { role: 'Roles/Developer.md', message: 'x' }))
      .resolves.toMatchObject({ ok: false, reason: 'not-allowed' });
  });

  describe('where the role caps plan usage', () => {
    const full = { plan: 'P', windows: [{ label: '5-hr', pct: 97, reset: '3:20p' }] };

    beforeEach(() => {
      pmNote = PM_NOTE.replace('---\n# PM', 'spawn_max_usage: 90\n---\n# PM');
      jest.mocked(readProviderUsage).mockReset();
    });

    it('starts nothing on a provider that has reached it, and says what else there is', async () => {
      jest.mocked(readProviderUsage).mockResolvedValue(full);
      const { plugin, parent, createTab } = setup();

      const outcome = await spawnChildThread(plugin as never, parent as never, {
        role: 'Roles/Developer', message: 'Go',
      });

      expect(readProviderUsage).toHaveBeenCalledWith(plugin, 'claude');
      expect(outcome).toMatchObject({ ok: false, reason: 'usage' });
      expect((outcome as { message: string }).message).toContain('5-hr 97% used');
      expect((outcome as { message: string }).message).toContain('codex: Weekly 10% used');
      expect(createTab).not.toHaveBeenCalled();
    });

    it('starts the thread while there is room or nothing is known', async () => {
      jest.mocked(readProviderUsage).mockResolvedValue(null);
      const { plugin, parent } = setup();

      await expect(spawnChildThread(plugin as never, parent as never, {
        role: 'Roles/Developer', message: 'Go',
      })).resolves.toMatchObject({ ok: true });
    });
  });
});

describe('where Core holds new work back for a short plan', () => {
  const gated = (action: 'warn' | 'refuse') => {
    const base = setup();
    const corePlanGate = jest.fn(async () => ({ action, message: 'the claude plan is at or below its floor' }));
    base.plugin.getApplicationRuntimeOrNull.mockReturnValue({ corePlanGate });
    return { ...base, corePlanGate };
  };
  const ask = { role: 'Roles/Developer', message: 'Go' };

  it('starts nothing for a thread the plugin would run itself', async () => {
    const { plugin, parent, createTab, sendMessage, corePlanGate } = gated('refuse');

    await expect(spawnChildThread(plugin as never, parent as never, ask)).resolves.toEqual({
      ok: false, reason: 'usage', message: 'No thread was started: the claude plan is at or below its floor.',
    });
    expect(corePlanGate).toHaveBeenCalledWith('claude', 'sonnet');
    expect(createTab).not.toHaveBeenCalled();
    expect(sendMessage).not.toHaveBeenCalled();
  });

  it('starts it and says so where Core only warns', async () => {
    const { plugin, parent } = gated('warn');

    await expect(spawnChildThread(plugin as never, parent as never, ask)).resolves.toMatchObject({
      ok: true, warning: 'Plan warning: the claude plan is at or below its floor.',
    });
  });
});

describe('starting a thread where Core runs it', () => {
  function managed() {
    const base = setup();
    const plugin = Object.assign(base.plugin, {
      coreThreadMode: jest.fn(async () => ({ enabled: true, shadow: false })),
      createConversation: jest.fn(async () => ({ id: 'conv-child' })),
      updateConversation: jest.fn(async () => undefined),
      deleteConversation: jest.fn(async () => undefined),
    });
    const closeTab = jest.fn(async () => true);
    Object.assign(plugin.getAllViews()[0].getTabManager(), { closeTab });
    return { ...base, plugin, closeTab };
  }

  beforeEach(() => jest.mocked(startCoreChildTurn).mockReset());

  it('has Core run the first message and sends nothing from the plugin', async () => {
    jest.mocked(startCoreChildTurn).mockResolvedValue({ ok: true });
    const { plugin, parent, createTab, sendMessage } = managed();

    const outcome = await spawnChildThread(plugin as never, parent as never, {
      role: 'Roles/Developer', message: 'Build it', title: 'T-001',
    });

    expect(outcome).toEqual({ ok: true, threadId: 'conv-child', title: 'T-001' });
    expect(createTab).toHaveBeenCalledWith('conv-child', undefined, expect.objectContaining({ activate: false }));
    expect(startCoreChildTurn).toHaveBeenCalledWith(plugin, expect.anything(), expect.objectContaining({
      parentConversationId: 'conv-parent', conversationId: 'conv-child', message: 'Build it',
    }));
    expect(sendMessage).not.toHaveBeenCalled();
  });

  it('passes on the warning Core started the thread with', async () => {
    jest.mocked(startCoreChildTurn).mockResolvedValue({ ok: true, warning: 'Plan warning: short.' });
    const { plugin, parent } = managed();

    await expect(spawnChildThread(plugin as never, parent as never, { role: 'Roles/Developer', message: 'Go' }))
      .resolves.toMatchObject({ ok: true, warning: 'Plan warning: short.' });
  });

  it('leaves no tab or conversation behind where Core refuses', async () => {
    jest.mocked(startCoreChildTurn).mockResolvedValue({ ok: false, reason: 'budget', message: 'Stop.' });
    const { plugin, parent, closeTab } = managed();

    const outcome = await spawnChildThread(plugin as never, parent as never, {
      role: 'Roles/Developer', message: 'Build it',
    });

    expect(outcome).toEqual({ ok: false, reason: 'budget', message: 'Stop.' });
    expect(closeTab).toHaveBeenCalledWith('tab-child', true);
    expect(plugin.deleteConversation).toHaveBeenCalledWith('conv-child');
  });

  it('passes on that Core has no scheduler, leaving no empty tab', async () => {
    const message = 'Nothing was started: Core\'s scheduler is off, so no thread or task would run.';
    jest.mocked(startCoreChildTurn).mockResolvedValue({ ok: false, reason: 'unavailable', message });
    const { plugin, parent, closeTab, sendMessage } = managed();

    await expect(spawnChildThread(plugin as never, parent as never, {
      role: 'Roles/Developer', message: 'Build it',
    })).resolves.toEqual({ ok: false, reason: 'unavailable', message });

    expect(closeTab).toHaveBeenCalledWith('tab-child', true);
    expect(plugin.deleteConversation).toHaveBeenCalledWith('conv-child');
    expect(sendMessage).not.toHaveBeenCalled();
  });
});
